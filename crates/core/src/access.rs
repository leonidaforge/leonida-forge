//! Unified archive access.
//!
//! Every public archive operation goes through one strategy:
//!
//! 1. When an executable is supplied, the native table of contents is
//!    resolved and authenticated first.
//! 2. When no executable is supplied, native resolution is not attempted.
//! 3. When native resolution fails, or no executable was supplied, entries are
//!    recovered by scanning the data area for zlib streams.
//!
//! The two sources are different kinds of evidence. A recovered entry was
//! never in the archive's table of contents as far as this build can tell, so
//! [`Archive::mode`], [`ArchiveEntry::provenance`] and
//! [`ArchiveEntry::completeness`] keep that distinction explicit. Nothing here
//! treats a successful decompression as authenticity.
//!
//! An [`Archive`] holds everything one command needs about one archive: the
//! bytes, the access mode, the native table when it authenticated, the
//! recovery index when it did not, and the reason for a fallback. The
//! executable is resolved once by the caller into an [`ExecutableContext`] and
//! shared through nested traversal; it is opened read only and never executed.

use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use lforge_binary::Source;
use lforge_binary::pe::ExecutableView;
use lforge_rage9::rpf::metadata::provider::RecognizedSource;
use lforge_rage9::rpf::metadata::transform::Algorithm;
use lforge_rage9::rpf::metadata::verify::{
    OpenReport, VerifyOutcome, VerifyReport, open_authenticated,
};
use lforge_rage9::rpf::metadata::{
    Companion, CompanionStatus, Entry as NativeEntry, Error, Metadata, Payload, Stored,
};
use lforge_rage9::rpf::names::{Builtin, Key, Lut, MountPrefix, Resolver, StringTable, Types};
use lforge_rage9::rpf::{self, Index, Origin, Progress};

use crate::resource::{EntryId, ResourcePath};

/// The largest table-of-contents area one archive access reads.
pub const MAX_METADATA: u64 = 256 * 1024 * 1024;
/// Bytes copied per step while spooling a nested archive.
const COPY_BUFFER: usize = 1024 * 1024;
/// A chunk stored with this method is a zlib stream, so the entry is not
/// contiguous.
const ZLIB_METHOD: u8 = 3;

/// How the entries of one archive were obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The archive's own, authenticated table of contents.
    Native,
    /// Entries recovered by scanning the data area.
    Recovery,
}

impl Mode {
    /// `native` or `recovery`, for machine-readable output.
    pub fn code(self) -> &'static str {
        match self {
            Mode::Native => "native",
            Mode::Recovery => "recovery",
        }
    }

    /// The access mode as a person reads it.
    pub fn text(self) -> &'static str {
        match self {
            Mode::Native => "Native TOC",
            Mode::Recovery => "Recovery",
        }
    }

    pub fn is_native(self) -> bool {
        self == Mode::Native
    }
}

/// Why native table-of-contents access was not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackKind {
    /// The caller supplied no executable, so native access was not attempted.
    NoExecutable,
    /// The executable could not be opened or read.
    ExecutableUnusable,
    /// The executable did not authenticate the stored metadata.
    Authentication,
    /// The stored metadata does not parse or validate.
    MalformedMetadata,
}

impl FallbackKind {
    pub fn code(self) -> &'static str {
        match self {
            FallbackKind::NoExecutable => "no_executable",
            FallbackKind::ExecutableUnusable => "executable_unusable",
            FallbackKind::Authentication => "authentication_failed",
            FallbackKind::MalformedMetadata => "native_metadata_failed",
        }
    }

    /// One sentence, for a person.
    pub fn text(self) -> &'static str {
        match self {
            FallbackKind::NoExecutable => "No executable supplied",
            FallbackKind::ExecutableUnusable => "Executable cannot be used",
            FallbackKind::Authentication => "Native TOC authentication failed",
            FallbackKind::MalformedMetadata => "Native TOC parsing or validation failed",
        }
    }
}

/// Why an archive is read through recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fallback {
    pub kind: FallbackKind,
    /// The specific failure, as the decoder reported it.
    pub reason: String,
}

impl Fallback {
    fn no_executable() -> Self {
        Self {
            kind: FallbackKind::NoExecutable,
            reason: "no executable was supplied, so the table of contents was not read".to_string(),
        }
    }

    fn of(kind: FallbackKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
        }
    }
}

/// Why an archive could not be accessed at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessError {
    /// The archive could not be opened or is not a readable RPF9 archive.
    Archive(String),
    /// The supplied executable cannot be used, so nothing was attempted.
    Executable(String),
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccessError::Archive(reason) => f.write_str(reason),
            AccessError::Executable(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for AccessError {}

/// A local executable, opened once and shared for the whole invocation.
///
/// Only the static metadata it carries is read. The file is never modified and
/// never executed.
#[derive(Debug)]
pub struct ExecutableContext {
    path: PathBuf,
    view: ExecutableView,
}

impl ExecutableContext {
    pub fn open(path: &Path) -> Result<Self, AccessError> {
        let view = ExecutableView::open(path).map_err(|err| {
            AccessError::Executable(format!("cannot read {}: {err}", path.display()))
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            view,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn view(&self) -> &ExecutableView {
        &self.view
    }
}

/// How the native table of contents was obtained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authentication {
    /// The archive has no processing pass, so its stored metadata is the table
    /// the engine reads.
    NotApplicable,
    /// The signature verified and the processing steps decoded the metadata.
    Authenticated(VerifyReport),
}

impl Authentication {
    pub fn status(&self) -> &'static str {
        match self {
            Self::NotApplicable => "not_applicable",
            Self::Authenticated(_) => "authenticated",
        }
    }

    pub fn report(&self) -> Option<&VerifyReport> {
        match self {
            Self::NotApplicable => None,
            Self::Authenticated(report) => Some(report),
        }
    }
}

/// An opened archive and the native table of contents the engine would read.
pub struct Opened {
    pub source: Source,
    pub metadata: Metadata,
    pub authentication: Authentication,
    /// Present when the executable authenticated the metadata; it can build
    /// payload-transform blocks.
    pub stream: Option<RecognizedSource>,
}

/// One name table that was read, and what became of it.
#[derive(Debug, Clone)]
pub struct NameTableSource {
    pub path: PathBuf,
    pub kind: &'static str,
    pub namespace: Option<&'static str>,
    pub entries: usize,
    pub verified: usize,
    pub added: usize,
}

/// The local name tables of one archive and the built-in ones. A local table
/// is an explicit name file, or `<archive>.names.txt` next to the archive when
/// none is given.
///
/// A metadata name file declares its own hash domain and is not an archive name
/// table, so it is kept apart in [`NameTables::schema`] and never merged into
/// [`NameTables::table`].
#[derive(Debug, Clone)]
pub struct NameTables {
    /// Local entries first, then the built-in ones.
    pub table: StringTable,
    /// Entries `table` holds from the local files.
    pub local: usize,
    pub sources: Vec<NameTableSource>,
    pub sidecar: bool,
    pub builtin: Builtin,
    /// Metadata name files read from the same arguments, in the order given.
    pub schema: Vec<(PathBuf, lforge_rage9::schema::Catalog)>,
}

fn sidecar_path(archive: &Path) -> PathBuf {
    let mut name = archive.file_name().unwrap_or_default().to_os_string();
    name.push(".names.txt");
    archive.with_file_name(name)
}

fn is_lut(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    String::from_utf8_lossy(bytes)
        .trim_start()
        .starts_with("# leonida-forge-lut:")
}

fn read_bounded(path: &Path) -> Result<(Vec<u8>, bool), String> {
    let limit =
        lforge_rage9::rpf::names::table::MAX_BYTES.max(lforge_rage9::rpf::names::lut::MAX_BYTES);
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let truncated = bytes.len() as u64 > limit;
    if truncated {
        bytes.truncate(limit as usize);
    }
    Ok((bytes, truncated))
}

/// Reads the local tables, then merges the built-in LUTs. The table next to an
/// archive must be a `.names.txt` candidate table; a LUT there is refused.
pub fn load_name_tables(archive: &Path, files: &[PathBuf]) -> Result<NameTables, String> {
    let (paths, sidecar) = if files.is_empty() {
        let path = sidecar_path(archive);
        if path.is_file() {
            (vec![path], true)
        } else {
            (Vec::new(), false)
        }
    } else {
        (files.to_vec(), false)
    };
    let mut table = StringTable::default();
    let mut sources = Vec::new();
    let mut schema = Vec::new();
    for path in paths {
        let (bytes, truncated) = read_bounded(&path)?;
        if lforge_rage9::schema::catalog::is_catalog(&bytes) {
            if truncated {
                return Err(format!(
                    "{} is larger than the metadata name file limit",
                    path.display()
                ));
            }
            let catalog = lforge_rage9::schema::Catalog::parse(&bytes)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            let verified = catalog
                .status_counts()
                .get(&lforge_rage9::schema::Status::Verified)
                .copied()
                .unwrap_or(0);
            sources.push(NameTableSource {
                path: path.clone(),
                kind: "schema_names",
                namespace: Some("metadata32"),
                entries: catalog.candidates(),
                verified,
                // Nothing is merged into the archive name table.
                added: 0,
            });
            schema.push((path, catalog));
            continue;
        }
        if is_lut(&bytes) {
            if sidecar {
                return Err(format!(
                    "{} is a LUT; a LUT is only read from the built-in tables and from beside \
                     the executable, and the table next to an archive is a .names.txt name table",
                    path.display()
                ));
            }
            if truncated {
                return Err(format!(
                    "{} is larger than the LUT size limit",
                    path.display()
                ));
            }
            let lut = Lut::parse(&bytes).map_err(|err| format!("{}: {err}", path.display()))?;
            let entries = lut.entries().len();
            let verified = lut.verified();
            let namespace = Some(lut.namespace().namespace());
            let added = table.merge_lut(&lut);
            sources.push(NameTableSource {
                path,
                kind: "lut",
                namespace,
                entries,
                verified,
                added,
            });
        } else {
            let part = StringTable::parse(&bytes, truncated);
            let entries = part.entries().len();
            let added = table.merge(part);
            sources.push(NameTableSource {
                path,
                kind: "names_txt",
                namespace: None,
                entries,
                verified: 0,
                added,
            });
        }
    }
    let local = table.entries().len();
    let builtin = Builtin::beside_executable();
    table.merge(builtin.table().clone());
    Ok(NameTables {
        table,
        local,
        sources,
        sidecar,
        builtin,
        schema,
    })
}

/// How an entry's contents can be read. This reports storage and the framing
/// that was validated, not a decode that was not attempted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentsState {
    /// `None` when the storage is supported but decoding was not attempted.
    pub readable: Option<bool>,
    /// `stored`, `validated`, `transform_available`, `transform_key_missing`,
    /// `unsupported_transform`, `unsupported_compression`, `alternate_source`,
    /// `malformed` or, for recovered entries, `recovered`.
    pub state: &'static str,
    pub reason: Option<String>,
}

/// Computes the readability state of an entry against its read sources.
pub fn contents_state(
    entry: &NativeEntry,
    source: &Source,
    alternates: &[Option<Source>],
    stream: Option<&RecognizedSource>,
) -> ContentsState {
    let state =
        |readable: Option<bool>, state: &'static str, reason: Option<String>| ContentsState {
            readable,
            state,
            reason,
        };
    // A field that did not parse takes precedence: nothing downstream is
    // trustworthy.
    let malformed = [
        entry.location.as_ref().err(),
        entry.chunks.as_ref().err(),
        entry.payload_transform.as_ref().err(),
        entry.read_source.as_ref().err(),
    ]
    .into_iter()
    .flatten()
    .next();
    if let Some(reason) = malformed {
        return state(Some(false), "malformed", Some(reason.clone()));
    }
    match entry.payload(source, alternates) {
        Ok(_) if entry.raw_source(source, alternates).is_ok() => state(Some(true), "stored", None),
        // The payload was opened and its chunk table validated, but no chunk
        // was decoded. A corrupt zlib stream still fails extraction.
        Ok(_) => state(Some(true), "validated", None),
        Err(Error::Encoded { .. }) if matches!(entry.payload_transform, Ok(true)) => {
            transform_state(entry, stream)
        }
        Err(Error::Encoded { encoding, .. }) => state(
            Some(false),
            "unsupported_transform",
            Some(format!("stored {encoding}")),
        ),
        Err(Error::Undecodable { reason, .. }) => {
            state(Some(false), "unsupported_compression", Some(reason))
        }
        Err(Error::ReadSource { index, .. }) => state(
            Some(false),
            "alternate_source",
            Some(format!("alternate read source {index} is not available")),
        ),
        Err(err) => state(Some(false), "malformed", Some(err.to_string())),
    }
}

/// The transform's storage is supported when the algorithm is known and the
/// executable has a key state for the descriptor. Decoding is not attempted
/// here, so `readable` is `None` rather than `true`.
fn transform_state(entry: &NativeEntry, stream: Option<&RecognizedSource>) -> ContentsState {
    let cipher = match &entry.payload_cipher {
        Ok(Some(cipher)) => cipher,
        Ok(None) => {
            return ContentsState {
                readable: Some(false),
                state: "unsupported_transform",
                reason: Some("the transform has no cipher descriptor".to_string()),
            };
        }
        Err(reason) => {
            return ContentsState {
                readable: Some(false),
                state: "unsupported_transform",
                reason: Some(format!("malformed cipher descriptor: {reason}")),
            };
        }
    };
    match Algorithm::of(cipher.kind) {
        Ok(Algorithm::Untraced(0x11)) => {}
        Ok(_) => {
            return ContentsState {
                readable: Some(false),
                state: "unsupported_transform",
                reason: Some(format!(
                    "cipher type {:#x} selects an algorithm this build does not decode",
                    cipher.kind
                )),
            };
        }
        Err(reason) => {
            return ContentsState {
                readable: Some(false),
                state: "unsupported_transform",
                reason: Some(reason.to_string()),
            };
        }
    }
    let Some(stream) = stream else {
        return ContentsState {
            readable: Some(false),
            state: "transform_key_missing",
            reason: Some(
                "stored behind the payload transform; no executable key state is available"
                    .to_string(),
            ),
        };
    };
    if stream.stream_blocks(cipher.key_id).is_empty() {
        return ContentsState {
            readable: Some(false),
            state: "transform_key_missing",
            reason: Some(
                "stored behind the payload transform; the executable has no key state for this key identifier"
                    .to_string(),
            ),
        };
    }
    ContentsState {
        readable: None,
        state: "transform_available",
        reason: Some(
            "stored behind the payload transform; the executable key state is available and decoding was not attempted"
                .to_string(),
        ),
    }
}

/// Builds the streaming payload of a row behind the payload transform. The
/// transform is verified against the first zlib chunk from a bounded prefix;
/// the returned payload transforms and decompresses on read.
pub fn transformed_payload(
    entry: &NativeEntry,
    source: &Source,
    alternates: &Alternates,
    stream: &RecognizedSource,
) -> Result<Payload, String> {
    let transform = stream
        .stream_transform(entry, source, alternates.sources())
        .map_err(|err| format!("row {}: {err}", entry.row))?;
    entry
        .transformed_payload(source, alternates.sources(), transform)
        .map_err(|err| format!("row {}: {err}", entry.row))
}

/// Whether the entry's stored bytes can be read as they are, and why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawState {
    Available { size: u64 },
    Unavailable { reason: String },
}

/// What a walk may spend on nested archives.
#[derive(Debug, Clone, Copy)]
pub struct NestedLimits {
    /// The largest archive one row may store.
    pub max_nested_bytes: u64,
    /// The most spooled bytes one run may borrow.
    pub max_spool_bytes: u64,
    /// The bytes this run has spooled so far.
    pub spooled: u64,
}

impl Default for NestedLimits {
    fn default() -> Self {
        Self {
            max_nested_bytes: 2 * 1024 * 1024 * 1024,
            max_spool_bytes: 64 * 1024 * 1024 * 1024,
            spooled: 0,
        }
    }
}

/// Why an entry that should hold an archive could not be opened as one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestedError {
    /// The row could not be read as an archive. The message names the entry.
    Failed(String),
    /// Opening it needs more temporary storage than the run may use.
    SpoolBudget { size: u64 },
}

impl fmt::Display for NestedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NestedError::Failed(reason) => f.write_str(reason),
            NestedError::SpoolBudget { size } => write!(
                f,
                "opening this archive needs {size} more spooled bytes than the run may use"
            ),
        }
    }
}

impl NestedError {
    pub fn message(&self) -> String {
        self.to_string()
    }
}

/// The archive-relative range of an entry whose chunks are all copies, so its
/// bytes can be read where they lie. `None` when any chunk is compressed,
/// padded or shorter than it is stored, and for storage that is not a sequence
/// of chunks.
pub fn contiguous(entry: &NativeEntry) -> Option<(u64, u64)> {
    if matches!(entry.payload_transform, Ok(true)) {
        return None;
    }
    let location = match &entry.location {
        Ok(Some(location)) => *location,
        _ => return None,
    };
    if location.mode != 0 {
        return None;
    }
    let table = match &entry.chunks {
        Ok(Some(table)) => table,
        _ => return None,
    };
    let mut stored = 0u64;
    let mut logical = 0u64;
    for chunk in &table.chunks {
        if chunk.method == ZLIB_METHOD
            || chunk.padding != 0
            || chunk.stored_len != chunk.logical_len
        {
            return None;
        }
        stored = stored.checked_add(u64::from(chunk.stored_len))?;
        logical = logical.checked_add(u64::from(chunk.logical_len))?;
    }
    if logical != location.logical_len {
        return None;
    }
    // Encoding 2 always starts its chunks after a 16-byte prefix. Encoding 4
    // stores the same prefix for resource-page payloads and none otherwise, so
    // the prefix length depends on the entry's stored size.
    let prefix = table.stored_prefix(location.stored_len).ok()?;
    Some((location.payload_offset.checked_add(prefix)?, stored))
}

/// The bytes a native entry holds, as a source of their own. Written where
/// they lie when they are contiguous, and spooled through temporary storage
/// otherwise. Returns the spooled bytes it borrowed.
pub fn nested_source(
    entry: &NativeEntry,
    opened: &Opened,
    alternates: &[Option<Source>],
    limits: NestedLimits,
    cancel: &AtomicBool,
) -> Result<(Source, u64), NestedError> {
    let failed = NestedError::Failed;
    if let Some((offset, len)) = contiguous(entry) {
        return opened
            .source
            .slice(offset, len)
            .map(|source| (source, 0))
            .map_err(|err| failed(format!("row {}: {err}", entry.row)));
    }
    if let Ok(source) = entry.raw_source(&opened.source, alternates) {
        return Ok((source, 0));
    }
    let mut payload = entry
        .payload(&opened.source, alternates)
        .map_err(|err| failed(format!("row {}: {err}", entry.row)))?;
    let size = payload.len();
    if size > limits.max_nested_bytes {
        return Err(failed(format!(
            "row {} stores an archive of {size} bytes, over the nested-archive limit",
            entry.row
        )));
    }
    if limits.spooled.saturating_add(size) > limits.max_spool_bytes {
        return Err(NestedError::SpoolBudget { size });
    }
    let source = spool_payload(&mut payload, cancel, size)
        .map_err(|err| failed(format!("row {}: {err}", entry.row)))?;
    Ok((source, size))
}

/// Opens the archive `entry` holds, in place when its bytes are stored as they
/// are and through temporary storage otherwise. Returns the spooled bytes it
/// borrowed.
pub fn open_nested(
    entry: &NativeEntry,
    opened: &Opened,
    alternates: &[Option<Source>],
    name: &str,
    limits: NestedLimits,
    executable: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<(Opened, u64), NestedError> {
    let (source, spooled) = nested_source(entry, opened, alternates, limits, cancel)?;
    let nested = open_metadata_at(source, name, MAX_METADATA, executable, cancel)
        .map_err(NestedError::Failed)?;
    Ok((nested, spooled))
}

/// Copies a decoded payload into temporary storage and opens a source over it.
fn spool_payload(payload: &mut Payload, cancel: &AtomicBool, size: u64) -> Result<Source, String> {
    let mut file =
        tempfile::tempfile().map_err(|err| format!("cannot create temporary storage: {err}"))?;
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut copied = 0u64;
    loop {
        let read = payload
            .read_cancellable(&mut buffer, cancel)
            .map_err(|err| err.to_string())?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|err| format!("cannot write temporary storage: {err}"))?;
        copied += read as u64;
    }
    if copied != size {
        return Err(format!(
            "the payload is {copied} bytes, not the {size} the table declares"
        ));
    }
    source_from_file(file)
}

/// A source over a temporary file, positioned at its start.
fn source_from_file(mut file: fs::File) -> Result<Source, String> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0))
        .map_err(|err| err.to_string())?;
    Source::from_file(file).map_err(|err| err.to_string())
}

pub fn raw_state(entry: &NativeEntry, source: &Source, alternates: &[Option<Source>]) -> RawState {
    match entry.raw_source(source, alternates) {
        Ok(view) => RawState::Available { size: view.len() },
        Err(Error::Encoded { encoding, .. }) => RawState::Unavailable {
            reason: format!("stored {encoding}"),
        },
        Err(Error::ReadSource { index, .. }) => RawState::Unavailable {
            reason: format!("alternate read source {index} is not available"),
        },
        Err(err) => RawState::Unavailable {
            reason: err.to_string(),
        },
    }
}

/// Archive discovery limits for directory searches.
#[derive(Debug, Clone, Copy)]
pub struct ScanLimits {
    pub max_depth: usize,
    pub max_archives: usize,
}

/// Every `.rpf` file under `root`, sorted, with whether a limit cut the walk
/// short. A file root is returned as it is. Symbolic links are skipped.
pub fn collect_archives(
    root: &Path,
    limits: ScanLimits,
    cancel: &AtomicBool,
) -> Result<(Vec<PathBuf>, bool), String> {
    if root.is_file() {
        return Ok((vec![root.to_path_buf()], false));
    }
    let mut files = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut truncated = false;
    while let Some((directory, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }
        if depth > limits.max_depth {
            truncated = true;
            continue;
        }
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        let mut children: Vec<_> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(|entry| entry.path());
        for entry in children {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                stack.push((path, depth + 1));
            } else if file_type.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("rpf"))
            {
                files.push(path);
                if files.len() >= limits.max_archives {
                    truncated = true;
                    break;
                }
            }
        }
        if files.len() >= limits.max_archives {
            break;
        }
    }
    files.sort();
    Ok((files, truncated))
}

/// Opens `path`, reads the RPF9 header and decodes the native table of
/// contents.
///
/// Unprocessed metadata is decoded directly. Encrypted metadata requires an
/// `executable` and is used only after the signature verifies. Malformed or
/// oversized metadata is rejected. `limit` caps the metadata area read into
/// memory.
pub fn open_metadata(path: &Path, limit: u64, executable: Option<&Path>) -> Result<Opened, String> {
    open_metadata_cancellable(path, limit, executable, &AtomicBool::new(false))
}

/// [`open_metadata`] with a cancellation flag. Cancellation is checked before
/// expensive reads and passed to the authentication path.
pub fn open_metadata_cancellable(
    path: &Path,
    limit: u64,
    executable: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<Opened, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_string());
    }
    let source =
        Source::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    open_metadata_at(
        source,
        &path.display().to_string(),
        limit,
        executable,
        cancel,
    )
}

/// [`open_metadata_cancellable`] for a source that is already open, so an
/// archive stored inside another one is read where it lies instead of being
/// copied. `label` names the source in failures.
pub fn open_metadata_at(
    source: Source,
    label: &str,
    limit: u64,
    executable: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<Opened, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_string());
    }
    let mut source = source;
    rpf::read_header(&mut source).map_err(|err| format!("{label}: {err}"))?;
    // The header, and at most the A table, decide whether the stored bytes can
    // be used before all of them are read.
    let probe = Stored::probe(&mut source.clone()).map_err(|err| format!("{label}: {err}"))?;
    if probe.processing.is_none() {
        let metadata = Stored::read(&mut source.clone(), limit)
            .and_then(Stored::decode)
            .map_err(|err| format!("{label}: {err}"))?;
        return Ok(Opened {
            source,
            metadata,
            authentication: Authentication::NotApplicable,
            stream: None,
        });
    }
    let Some(executable) = executable else {
        let reason = probe
            .unsupported()
            .unwrap_or_else(|| "the metadata is processed".to_string());
        return Err(format!(
            "the table of contents of {label} is not read: it is processed and requires --exe: {reason}"
        ));
    };
    let view = ExecutableView::open(executable)
        .map_err(|err| format!("cannot open {}: {err}", executable.display()))?;
    let open: OpenReport = open_authenticated(&mut source.clone(), &view, cancel)
        .map_err(|err| format!("{label}: {err}"))?;
    let report = open.report;
    let Some(authenticated) = open.authenticated else {
        return Err(format!(
            "the table of contents of {label} is not authenticated: {} (stage {})",
            report.outcome, report.stage
        ));
    };
    if report.outcome != VerifyOutcome::MetadataDecodedAuthenticated {
        return Err(format!(
            "the table of contents of {label} is not authenticated: {} (stage {})",
            report.outcome, report.stage
        ));
    }
    Ok(Opened {
        source,
        metadata: authenticated.into_metadata(),
        authentication: Authentication::Authenticated(report),
        stream: open.source,
    })
}

/// Why native access failed, so recovery can report the exact cause.
struct NativeFailure {
    kind: FallbackKind,
    reason: String,
}

impl NativeFailure {
    fn malformed(reason: impl Into<String>) -> Self {
        Self {
            kind: FallbackKind::MalformedMetadata,
            reason: reason.into(),
        }
    }

    fn authentication(reason: impl Into<String>) -> Self {
        Self {
            kind: FallbackKind::Authentication,
            reason: reason.into(),
        }
    }
}

/// Resolves the native table of contents with an already opened executable.
fn open_native(
    source: &Source,
    label: &str,
    executable: &ExecutableContext,
    cancel: &AtomicBool,
) -> Result<Opened, NativeFailure> {
    let mut probe_source = source.clone();
    rpf::read_header(&mut probe_source)
        .map_err(|err| NativeFailure::malformed(format!("{label}: {err}")))?;
    let probe = Stored::probe(&mut source.clone())
        .map_err(|err| NativeFailure::malformed(format!("{label}: {err}")))?;
    if probe.processing.is_none() {
        let metadata = Stored::read(&mut source.clone(), MAX_METADATA)
            .and_then(Stored::decode)
            .map_err(|err| NativeFailure::malformed(format!("{label}: {err}")))?;
        return Ok(Opened {
            source: source.clone(),
            metadata,
            authentication: Authentication::NotApplicable,
            stream: None,
        });
    }
    let open = open_authenticated(&mut source.clone(), executable.view(), cancel)
        .map_err(|err| NativeFailure::authentication(format!("{label}: {err}")))?;
    let report = open.report.clone();
    let Some(authenticated) = open.authenticated else {
        return Err(NativeFailure::authentication(format!(
            "{label}: {} (stage {})",
            report.outcome, report.stage
        )));
    };
    if report.outcome != VerifyOutcome::MetadataDecodedAuthenticated {
        return Err(NativeFailure::authentication(format!(
            "{label}: {} (stage {})",
            report.outcome, report.stage
        )));
    }
    Ok(Opened {
        source: source.clone(),
        metadata: authenticated.into_metadata(),
        authentication: Authentication::Authenticated(report),
        stream: open.source,
    })
}

/// The alternate read sources of an archive, resolved from `B` sub-block 3.
pub struct Alternates {
    pub records: Vec<Companion>,
    pub statuses: Vec<CompanionStatus>,
    sources: Vec<Option<Source>>,
    /// Why sub-block 3 could not be read, if it is malformed.
    pub problem: Option<String>,
}

impl Alternates {
    /// Resolves the companions of `archive`, a file on disk, against its own
    /// directory. The archive is never opened as a companion source.
    pub fn resolve(archive: &Path, metadata: &Metadata) -> Self {
        let list = match metadata.companions() {
            Ok(list) => list,
            Err(err) => {
                return Self {
                    records: Vec::new(),
                    statuses: Vec::new(),
                    sources: Vec::new(),
                    problem: Some(err.to_string()),
                };
            }
        };
        let statuses = list.open(archive);
        let sources = statuses
            .iter()
            .map(|status| status.source().cloned())
            .collect();
        Self {
            records: list.records,
            statuses,
            sources,
            problem: None,
        }
    }

    pub fn sources(&self) -> &[Option<Source>] {
        &self.sources
    }
}

/// Which archive of the traversal an entry came from, and how it was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    /// A row of the archive's authenticated table of contents.
    Native,
    /// A stream group recovered by scanning the data area.
    Recovered,
}

impl Provenance {
    pub fn code(self) -> &'static str {
        match self {
            Provenance::Native => "native",
            Provenance::Recovered => "recovered",
        }
    }

    /// Whether the entry's identity came from an authenticated table.
    pub fn authenticated(self) -> bool {
        self == Provenance::Native
    }
}

/// How much of a recovered entry the scan established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
    /// A whole file: its end was found.
    Complete,
    /// A file whose end was not found.
    Partial,
    /// A file start, or a fragment that may be a whole file.
    Unverified,
}

impl Completeness {
    pub fn code(self) -> &'static str {
        match self {
            Completeness::Complete => "complete",
            Completeness::Partial => "partial",
            Completeness::Unverified => "unverified",
        }
    }
}

impl From<lforge_rage9::Status> for Completeness {
    fn from(status: lforge_rage9::Status) -> Self {
        match status {
            lforge_rage9::Status::Complete => Completeness::Complete,
            lforge_rage9::Status::Partial => Completeness::Partial,
            lforge_rage9::Status::Unverified => Completeness::Unverified,
        }
    }
}

/// Where the bytes one read produced came from.
///
/// A native entry whose stored bytes cannot be decoded through its own storage
/// is re-decoded from the stored range its table of contents declares. The
/// identity of the entry does not change: its name, its row and its position
/// still come from the authenticated table, while [`PayloadSource::Recovered`]
/// records that the bytes came from the data area instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadSource {
    /// Decoded through the native table of contents.
    Native,
    /// Re-decoded from the archive data after the native read failed.
    /// `native_failure` is why the native read did not produce the bytes.
    Recovered { native_failure: String },
}

impl PayloadSource {
    pub fn code(&self) -> &'static str {
        match self {
            PayloadSource::Native => "native",
            PayloadSource::Recovered { .. } => "recovered",
        }
    }

    /// Why the native read failed, when it did.
    pub fn native_failure(&self) -> Option<&str> {
        match self {
            PayloadSource::Native => None,
            PayloadSource::Recovered { native_failure } => Some(native_failure),
        }
    }
}

/// What one entry read produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenContent {
    pub bytes: u64,
    pub payload: PayloadSource,
}

/// One entry of an archive, whichever mode found it.
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    pub provenance: Provenance,
    /// The canonical identity component of this entry.
    pub id: EntryId,
    pub type_id: Option<u8>,
    /// The confirmed extension for the type, when this build has one.
    pub extension: Option<String>,
    /// The recovered content kind, when the entry was recovered.
    pub kind: Option<&'static str>,
    pub key: Option<Key>,
    pub logical_size: Option<u64>,
    pub stored_size: Option<u64>,
    pub readability: ContentsState,
    /// Set for a recovered entry whose bytes are not a whole file.
    pub completeness: Option<Completeness>,
    /// The native row index. Diagnostic metadata only.
    pub row: Option<u32>,
    /// The archive offset of a recovered entry. Its stable address.
    pub offset: Option<u64>,
    native: Option<NativeEntry>,
    recovered: Option<rpf::Entry>,
}

impl ArchiveEntry {
    /// The user-facing label of the entry, without the archive path.
    pub fn display(&self) -> String {
        self.id.display()
    }

    /// The stable identity component, without the archive path.
    pub fn identity(&self) -> String {
        self.id.identity()
    }

    /// Whether the payload can be read as it is.
    pub fn readable(&self) -> Option<bool> {
        self.readability.readable
    }

    pub fn is_archive_type(&self) -> bool {
        self.extension
            .as_deref()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("rpf"))
    }
}

/// One opened archive and how its entries were obtained.
pub struct Archive {
    source: Source,
    /// The file on disk whose bytes this archive is read from.
    origin: PathBuf,
    label: String,
    /// The canonical path of this archive itself, without an entry.
    pub path: ResourcePath,
    mode: Mode,
    native: Option<Opened>,
    recovery: Option<Index>,
    recovery_origin: Option<Origin>,
    fallback: Option<Fallback>,
    alternates: Option<Alternates>,
}

/// Everything one access needs besides the archive itself.
pub struct AccessOptions<'a> {
    pub executable: Option<&'a ExecutableContext>,
    /// Why a supplied executable could not be opened. When set, no native
    /// access is attempted and the fallback reports this failure.
    pub executable_error: Option<&'a str>,
    /// Where a recovery index may be cached. `None` disables the cache.
    pub cache_dir: Option<&'a Path>,
    pub progress: &'a Progress,
    pub cancel: &'a AtomicBool,
    /// Skip the recovery scan. Used by a caller that only needs the access
    /// mode, never the entries.
    pub lazy_recovery: bool,
}

impl Archive {
    /// Opens a file on disk with the shared access strategy. `path` is the
    /// canonical path of the archive, normally rooted at the file the caller
    /// named.
    pub fn open_file(
        file: &Path,
        path: ResourcePath,
        options: &AccessOptions<'_>,
    ) -> Result<Self, AccessError> {
        let source = Source::open(file).map_err(|err| {
            AccessError::Archive(format!("cannot open {}: {err}", file.display()))
        })?;
        Self::open_source(
            source,
            file.to_path_buf(),
            file.display().to_string(),
            path,
            options,
            Some(file),
        )
    }

    fn open_source(
        source: Source,
        origin: PathBuf,
        label: String,
        path: ResourcePath,
        options: &AccessOptions<'_>,
        cache_file: Option<&Path>,
    ) -> Result<Self, AccessError> {
        if options.cancel.load(Ordering::Relaxed) {
            return Err(AccessError::Archive("cancelled".to_string()));
        }
        if let Some(reason) = options.executable_error {
            return Self::recover(
                source,
                origin,
                label,
                path,
                options,
                cache_file,
                Some(Fallback::of(FallbackKind::ExecutableUnusable, reason)),
            );
        }
        match options.executable {
            Some(executable) => match open_native(&source, &label, executable, options.cancel) {
                Ok(opened) => {
                    let alternates = Alternates::resolve(&origin, &opened.metadata);
                    Ok(Self {
                        source,
                        origin,
                        label,
                        path,
                        mode: Mode::Native,
                        native: Some(opened),
                        recovery: None,
                        recovery_origin: None,
                        fallback: None,
                        alternates: Some(alternates),
                    })
                }
                Err(failure) => {
                    let fallback = Fallback::of(failure.kind, failure.reason);
                    Self::recover(
                        source,
                        origin,
                        label,
                        path,
                        options,
                        cache_file,
                        Some(fallback),
                    )
                }
            },
            None => Self::recover(
                source,
                origin,
                label,
                path,
                options,
                cache_file,
                Some(Fallback::no_executable()),
            ),
        }
    }

    fn recover(
        source: Source,
        origin: PathBuf,
        label: String,
        path: ResourcePath,
        options: &AccessOptions<'_>,
        cache_file: Option<&Path>,
        fallback: Option<Fallback>,
    ) -> Result<Self, AccessError> {
        if options.lazy_recovery {
            // The caller only needs the access mode. A scan is not spent on a
            // report that does not enumerate entries.
            return Ok(Self {
                source,
                origin,
                label,
                path,
                mode: Mode::Recovery,
                native: None,
                recovery: None,
                recovery_origin: None,
                fallback,
                alternates: None,
            });
        };
        let indexed = match (cache_file, options.cache_dir) {
            (Some(file), Some(dir)) => rpf::open(file, Some(dir), options.progress, options.cancel),
            _ => rpf::scan(source.clone(), options.progress, options.cancel)
                .map(|index| (index, Origin::Scan)),
        };
        let (index, origin_kind) = indexed.map_err(|err| {
            AccessError::Archive(format!("cannot read the archive data of {label}: {err}"))
        })?;
        Ok(Self {
            source,
            origin,
            label,
            path,
            mode: Mode::Recovery,
            native: None,
            recovery: Some(index),
            recovery_origin: Some(origin_kind),
            fallback,
            alternates: None,
        })
    }

    /// The file on disk the bytes come from.
    pub fn origin(&self) -> &Path {
        &self.origin
    }

    /// The name this archive is reported under.
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn fallback(&self) -> Option<&Fallback> {
        self.fallback.as_ref()
    }

    /// The authenticated native table, when native access succeeded.
    pub fn native(&self) -> Option<&Opened> {
        self.native.as_ref()
    }

    pub fn authentication(&self) -> Option<&Authentication> {
        self.native.as_ref().map(|opened| &opened.authentication)
    }

    /// The recovery index, when recovery was used.
    pub fn recovery(&self) -> Option<&Index> {
        self.recovery.as_ref()
    }

    /// Whether the cached index supplied the recovery result.
    pub fn recovery_cached(&self) -> bool {
        self.recovery_origin == Some(Origin::Cache)
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    pub fn alternates(&self) -> Option<&Alternates> {
        self.alternates.as_ref()
    }

    /// The type IDs and the extension this build establishes for them.
    pub fn extension(&self, type_id: u8, types: &Types) -> Option<String> {
        if let Some(extension) = types.extension(type_id)
            && let Ok(extension) = std::str::from_utf8(extension)
        {
            return Some(extension.to_string());
        }
        crate::registry::native_extension(type_id).map(|native| native.extension.to_string())
    }

    /// Every entry of this archive, in a deterministic order: native rows in
    /// row order, recovered entries in archive offset order.
    ///
    /// Native entries are named with the local tables and the built-in LUTs.
    /// Recovered entries have no name and no type; their label is an explicit
    /// recovery identifier and their completeness is kept separate.
    pub fn entries(&self, names: &NameTables) -> Vec<ArchiveEntry> {
        match (&self.native, &self.recovery) {
            (Some(opened), _) => self.native_entries(opened, names),
            (None, Some(index)) => self.recovered_entries(index),
            (None, None) => Vec::new(),
        }
    }

    fn native_entries(&self, opened: &Opened, names: &NameTables) -> Vec<ArchiveEntry> {
        let types = Types::default();
        let entries: Vec<NativeEntry> = opened.metadata.entries().collect();
        let resolved = Resolver::new(&names.table, &types, MountPrefix::EMPTY).resolve(&entries);
        let by_row: std::collections::HashMap<u32, usize> = resolved
            .rows
            .iter()
            .enumerate()
            .map(|(position, row)| (row.row, position))
            .collect();
        let mut ids: Vec<EntryId> = entries
            .iter()
            .map(|entry| {
                EntryId::from_row(
                    entry,
                    by_row
                        .get(&entry.row)
                        .map(|&position| &resolved.rows[position]),
                    &types,
                )
            })
            .collect();
        crate::resource::assign_occurrences(&mut ids);
        let alternates = self.alternates.as_ref();
        entries
            .into_iter()
            .zip(ids)
            .map(|(entry, id)| {
                let type_id = entry.type_id();
                let readability = contents_state(
                    &entry,
                    &self.source,
                    alternates.map_or(&[][..], |alternates| alternates.sources()),
                    opened.stream.as_ref(),
                );
                let extension = type_id.and_then(|type_id| self.extension(type_id, &types));
                ArchiveEntry {
                    provenance: Provenance::Native,
                    id,
                    type_id,
                    extension,
                    kind: None,
                    key: crate::resource::stored_key(&entry, &types),
                    logical_size: entry
                        .location
                        .as_ref()
                        .ok()
                        .and_then(|l| l.map(|l| l.logical_len)),
                    stored_size: entry
                        .location
                        .as_ref()
                        .ok()
                        .and_then(|l| l.map(|l| l.stored_len)),
                    readability,
                    completeness: None,
                    row: Some(entry.row),
                    offset: None,
                    native: Some(entry),
                    recovered: None,
                }
            })
            .collect()
    }

    fn recovered_entries(&self, index: &Index) -> Vec<ArchiveEntry> {
        index
            .entries
            .iter()
            .map(|entry| {
                let extension = entry.kind.extension();
                let id = EntryId::recovered(entry.offset, extension);
                ArchiveEntry {
                    provenance: Provenance::Recovered,
                    id,
                    type_id: None,
                    extension: Some(extension.to_string()),
                    kind: Some(entry.kind.name()),
                    key: None,
                    logical_size: Some(entry.len),
                    stored_size: Some(entry.stored_len),
                    readability: ContentsState {
                        readable: Some(true),
                        state: "recovered",
                        reason: None,
                    },
                    completeness: Some(entry.status.into()),
                    row: None,
                    offset: Some(entry.offset),
                    native: None,
                    recovered: Some(entry.clone()),
                }
            })
            .collect()
    }

    /// The canonical path of this archive and `entry`.
    pub fn entry_path(&self, entry: &ArchiveEntry) -> ResourcePath {
        self.path.with_entry(entry.id.clone())
    }

    /// The canonical path of an entry entered as another archive.
    pub fn nested_path(&self, entry: &ArchiveEntry) -> ResourcePath {
        self.path.push(entry.id.clone())
    }

    /// Writes the decoded bytes of `entry` to `writer`, within `max_bytes`.
    ///
    /// A native entry is decoded through its storage and, where the executable
    /// supplied a key state, through the payload transform. When that read
    /// fails, the entry's own stored range is decoded through the recovery
    /// path; the entry keeps its native identity, and the returned
    /// [`PayloadSource`] says where the bytes came from. A recovered entry is
    /// re-decoded from the archive data and must reproduce the size the index
    /// recorded. No path claims authenticity.
    pub fn write_entry(
        &self,
        entry: &ArchiveEntry,
        writer: &mut dyn Write,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<WrittenContent, String> {
        match (&entry.native, &entry.recovered) {
            (Some(native), _) => {
                let opened = self
                    .native
                    .as_ref()
                    .ok_or_else(|| "the native table is no longer open".to_string())?;
                let alternates = self.alternates.as_ref();
                let sources = alternates.map_or(&[][..], |alternates| alternates.sources());
                let transformed = matches!(native.payload_transform, Ok(true));
                let mut payload = match native.payload(&self.source, sources) {
                    Ok(payload) => payload,
                    Err(err) if transformed => match opened.stream.as_ref() {
                        Some(stream) => transformed_payload(
                            native,
                            &self.source,
                            alternates.ok_or_else(|| {
                                "the payload transform requires the archive's companion records"
                                    .to_string()
                            })?,
                            stream,
                        )?,
                        None => {
                            return Err(format!(
                                "the entry cannot be read: {err}; the payload transform requires the executable that authenticated the table of contents"
                            ));
                        }
                    },
                    // The table of contents says where this entry lies. Decode
                    // that exact range through the recovery path; when it does
                    // not produce the declared length, the native failure stands.
                    Err(err) => {
                        let failure = err.to_string();
                        return match self.entry_recovery(native, writer, max_bytes, cancel)? {
                            Some(bytes) => Ok(WrittenContent {
                                bytes,
                                payload: PayloadSource::Recovered {
                                    native_failure: failure,
                                },
                            }),
                            None => Err(failure),
                        };
                    }
                };
                if payload.len() > max_bytes {
                    return Err(format!(
                        "the entry holds {} bytes, more than the {max_bytes} byte output limit",
                        payload.len()
                    ));
                }
                copy_payload(&mut payload, writer, cancel).map(|bytes| WrittenContent {
                    bytes,
                    payload: PayloadSource::Native,
                })
            }
            (None, Some(recovered)) => {
                let index = self
                    .recovery
                    .as_ref()
                    .ok_or_else(|| "the recovery index is no longer open".to_string())?;
                let before = recovered.len;
                let written = rpf::read_entry(
                    self.source.clone(),
                    index,
                    recovered,
                    max_bytes,
                    writer,
                    cancel,
                )
                .map_err(|err| err.to_string())?;
                if written != before {
                    return Err(format!(
                        "the recovered entry decoded to {written} bytes, not the {before} the index recorded"
                    ));
                }
                Ok(WrittenContent {
                    bytes: written,
                    payload: PayloadSource::Recovered {
                        native_failure: String::new(),
                    },
                })
            }
            (None, None) => Err("the entry has no readable contents".to_string()),
        }
    }

    /// Decodes a native entry from the stored range its table of contents
    /// declares, when the native read path could not.
    ///
    /// The correspondence is exact, not approximate: the streams must start
    /// where the declaration puts them and must inflate to exactly the logical
    /// length it declares. An entry read through an alternate source is not
    /// attempted, because that source's offsets do not address this archive.
    /// `Ok(None)` means no stream matching the declaration was found.
    fn entry_recovery(
        &self,
        native: &NativeEntry,
        writer: &mut dyn Write,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<Option<u64>, String> {
        if !matches!(native.read_source, Ok(None)) {
            return Ok(None);
        }
        let Ok(Some(location)) = native.location else {
            return Ok(None);
        };
        if location.logical_len > max_bytes {
            return Ok(None);
        }
        rpf::read_streams_from(
            self.source.clone(),
            self.source.len(),
            location.payload_offset,
            location.stored_len,
            location.logical_len,
            max_bytes,
            writer,
            cancel,
        )
        .map_err(|err| err.to_string())
    }

    /// Writes the entry's bytes as stored, when the storage keeps them
    /// contiguous. This is the stored representation, not the decoded one, and
    /// it is available only for a native entry whose storage supports it.
    pub fn write_raw(
        &self,
        entry: &ArchiveEntry,
        writer: &mut dyn Write,
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<u64, String> {
        let Some(native) = &entry.native else {
            return Err(
                "a recovered entry has no stored representation separate from its decoded bytes"
                    .to_string(),
            );
        };
        let sources = self
            .alternates
            .as_ref()
            .map_or(&[][..], |alternates| alternates.sources());
        let view = native
            .raw_source(&self.source, sources)
            .map_err(|err| err.to_string())?;
        if view.len() > max_bytes {
            return Err(format!(
                "the entry stores {} bytes, more than the {max_bytes} byte output limit",
                view.len()
            ));
        }
        let mut reader = view;
        let mut buffer = vec![0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_string());
            }
            let read = reader
                .read(&mut buffer)
                .map_err(|err| format!("the stored bytes could not be read: {err}"))?;
            if read == 0 {
                break;
            }
            writer
                .write_all(&buffer[..read])
                .map_err(|err| format!("cannot write output: {err}"))?;
            written += read as u64;
        }
        Ok(written)
    }

    /// Opens an entry that holds another archive. The child archive gets the
    /// same access strategy as this one, but its own mode, because a failure
    /// to resolve one table of contents never forces another archive into
    /// recovery.
    pub fn open_child(
        &self,
        entry: &ArchiveEntry,
        limits: NestedLimits,
        options: &AccessOptions<'_>,
    ) -> Result<(Archive, u64), NestedError> {
        let failed = NestedError::Failed;
        let path = self.nested_path(entry);
        let label = path.archive_display();
        let (source, spooled) = match (&entry.native, &entry.recovered) {
            (Some(native), _) => {
                let opened = self
                    .native
                    .as_ref()
                    .ok_or_else(|| failed("the native table is no longer open".to_string()))?;
                let alternates = self.alternates.as_ref();
                let sources = alternates.map_or(&[][..], |alternates| alternates.sources());
                nested_source(native, opened, sources, limits, options.cancel)?
            }
            (None, Some(recovered)) => {
                let index = self
                    .recovery
                    .as_ref()
                    .ok_or_else(|| failed("the recovery index is no longer open".to_string()))?;
                let size = recovered.len;
                if size > limits.max_nested_bytes {
                    return Err(failed(format!(
                        "the entry stores an archive of {size} bytes, over the nested-archive limit"
                    )));
                }
                if limits.spooled.saturating_add(size) > limits.max_spool_bytes {
                    return Err(NestedError::SpoolBudget { size });
                }
                let mut buffer = Vec::new();
                rpf::read_entry(
                    self.source.clone(),
                    index,
                    recovered,
                    limits.max_nested_bytes,
                    &mut buffer,
                    options.cancel,
                )
                .map_err(|err| failed(err.to_string()))?;
                let file = tempfile::tempfile()
                    .map_err(|err| failed(format!("cannot create temporary storage: {err}")))?;
                let mut file = file;
                file.write_all(&buffer)
                    .map_err(|err| failed(format!("cannot write temporary storage: {err}")))?;
                (source_from_file(file).map_err(failed)?, size)
            }
            (None, None) => return Err(failed("the entry has no readable contents".to_string())),
        };
        let archive = Archive::open_source(source, self.origin.clone(), label, path, options, None)
            .map_err(|err| failed(err.to_string()))?;
        Ok((archive, spooled))
    }
}

fn copy_payload(
    payload: &mut Payload,
    writer: &mut dyn Write,
    cancel: &AtomicBool,
) -> Result<u64, String> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        match payload.read_cancellable(&mut buffer, cancel) {
            Ok(0) => break,
            Ok(read) => {
                writer
                    .write_all(&buffer[..read])
                    .map_err(|err| format!("cannot write output: {err}"))?;
                written += read as u64;
            }
            Err(err) => return Err(format!("the entry could not be decoded: {err}")),
        }
    }
    Ok(written)
}

/// One step of a canonical path, resolved to the entry it names.
pub struct ResolvedStep {
    pub path: ResourcePath,
    pub entry: ArchiveEntry,
}

/// The result of resolving a canonical path.
pub struct Resolved {
    /// The archive the path ended at.
    pub archive: Archive,
    /// The entry the path names, when it names one.
    pub entry: Option<ArchiveEntry>,
    /// The steps taken from the root archive down.
    pub steps: Vec<ResolvedStep>,
}

impl Resolved {
    /// The canonical path of what was resolved.
    pub fn path(&self) -> ResourcePath {
        match &self.entry {
            Some(entry) => self.archive.entry_path(entry),
            None => self.archive.path.clone(),
        }
    }
}

/// Why a canonical path could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// The root file itself could not be opened.
    Root(String),
    /// A component named no entry of the archive at that level.
    Missing {
        archive: String,
        component: String,
        /// The access mode used at that level, so the report can say whether
        /// recovery may simply not have found it.
        mode: Mode,
    },
    /// A component matched more than one entry.
    Ambiguous {
        archive: String,
        component: String,
        candidates: Vec<String>,
    },
    /// An intermediate component named an entry that is not an archive.
    NotAnArchive { archive: String, component: String },
    /// An intermediate archive could not be opened.
    Nested(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::Root(reason) => write!(f, "{reason}"),
            ResolveError::Missing {
                archive,
                component,
                mode,
            } => {
                write!(f, "'{component}' is not an entry of {archive}")?;
                if !mode.is_native() {
                    f.write_str(
                        "; this archive is read through recovery, which cannot find every original entry",
                    )?;
                }
                Ok(())
            }
            ResolveError::Ambiguous {
                archive,
                component,
                candidates,
            } => write!(
                f,
                "'{component}' matches {} entries of {archive}: {}. Use a canonical path from `archive ls`",
                candidates.len(),
                candidates.join(", ")
            ),
            ResolveError::NotAnArchive { archive, component } => write!(
                f,
                "'{component}' of {archive} is not an archive, so the path cannot continue into it"
            ),
            ResolveError::Nested(reason) => f.write_str(reason),
        }
    }
}

/// Whether an entry label names `component`. The comparison is case
/// insensitive because archive names may differ only in case.
pub fn matches_component(entry: &ArchiveEntry, component: &str, occurrence: Option<usize>) -> bool {
    if let Some(occurrence) = occurrence
        && entry.id.duplicate != occurrence
        && entry.id.duplicates > 1
    {
        return false;
    }
    let candidates = [
        entry.id.display(),
        entry.id.display_base(),
        entry.id.file_label(),
        entry.id.identity(),
    ];
    // A name may itself end in `~N`; the escaped form and the occurrence marker
    // look the same after unescaping, so the joined form is compared too.
    let joined = occurrence.map(|occurrence| format!("{component}~{occurrence}"));
    candidates.iter().any(|candidate| {
        candidate.eq_ignore_ascii_case(component)
            || joined
                .as_deref()
                .is_some_and(|joined| candidate.eq_ignore_ascii_case(joined))
    })
}

/// Walks `components` from the root file, applying the shared access strategy
/// at every archive. Returns the entry the last component names, or the
/// archive itself when `components` is empty.
pub fn resolve_path(
    root: &Path,
    components: &[(String, Option<usize>)],
    names: &NameTables,
    options: &AccessOptions<'_>,
) -> Result<Resolved, ResolveError> {
    let root_path = ResourcePath::root(canonical_root(root));
    // The canonical path of the root is the file the caller named, so a path
    // this build printed can be passed straight back in.
    let mut archive = Archive::open_file(root, root_path, options)
        .map_err(|err| ResolveError::Root(err.to_string()))?;
    let mut steps = Vec::new();
    let mut last = None;
    for (position, (component, occurrence)) in components.iter().enumerate() {
        if options.cancel.load(Ordering::Relaxed) {
            return Err(ResolveError::Root("cancelled".to_string()));
        }
        let entries = archive.entries(names);
        let found: Vec<ArchiveEntry> = entries
            .into_iter()
            .filter(|entry| matches_component(entry, component, *occurrence))
            .collect();
        let entry = match found.len() {
            0 => {
                return Err(ResolveError::Missing {
                    archive: archive.path.archive_display(),
                    component: component.clone(),
                    mode: archive.mode(),
                });
            }
            1 => found.into_iter().next().expect("one entry"),
            _ => {
                return Err(ResolveError::Ambiguous {
                    archive: archive.path.archive_display(),
                    component: component.clone(),
                    candidates: found.iter().map(|entry| entry.display()).collect(),
                });
            }
        };
        let path = archive.entry_path(&entry);
        let is_last = position + 1 == components.len();
        if is_last {
            steps.push(ResolvedStep {
                path,
                entry: entry.clone(),
            });
            last = Some(entry);
            break;
        }
        if !entry.is_archive_type() && entry.kind.is_none() {
            return Err(ResolveError::NotAnArchive {
                archive: archive.path.archive_display(),
                component: component.clone(),
            });
        }
        let (child, _) = archive
            .open_child(&entry, NestedLimits::default(), options)
            .map_err(|err| ResolveError::Nested(err.to_string()))?;
        steps.push(ResolvedStep {
            path: child.path.clone(),
            entry,
        });
        archive = child;
    }
    Ok(Resolved {
        archive,
        entry: last,
        steps,
    })
}

/// The root component of a canonical path: the file as the caller named it,
/// so a printed path round-trips without hidden state.
pub fn canonical_root(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The extension the engine declares for a type, or the recovered kind's.
pub fn entry_extension(entry: &ArchiveEntry) -> Option<&str> {
    entry.extension.as_deref()
}

/// Why an entry has no confirmed key, for a report.
pub fn entry_limitation(entry: &ArchiveEntry) -> Option<&'static str> {
    if entry.provenance == Provenance::Recovered {
        return Some(
            "recovered from the archive data; the original name, path and metadata are unknown",
        );
    }
    entry.id.limitation()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lforge_rage9::rpf::names::hash64;

    fn entry(id: EntryId) -> ArchiveEntry {
        ArchiveEntry {
            provenance: Provenance::Native,
            id,
            type_id: None,
            extension: None,
            kind: None,
            key: None,
            logical_size: None,
            stored_size: None,
            readability: ContentsState {
                readable: Some(true),
                state: "stored",
                reason: None,
            },
            completeness: None,
            row: None,
            offset: None,
            native: None,
            recovered: None,
        }
    }

    #[test]
    fn a_literal_name_ending_in_an_occurrence_like_suffix_resolves() {
        let entry = entry(EntryId::new(
            Some(Key::Hash64(hash64(b"a!b~2"))),
            None,
            Some("a!b~2".to_string()),
        ));
        assert!(matches_component(&entry, "a!b~2", None));
        // The unescaped form loses the distinction; the joined form is tried.
        assert!(matches_component(&entry, "a!b", Some(2)));
    }

    #[test]
    fn a_duplicate_occurrence_selects_exactly_one_entry() {
        let key = Key::Hash64(hash64(b"shared"));
        let mut ids = vec![
            EntryId::new(Some(key), None, Some("shared".to_string())),
            EntryId::new(Some(key), None, Some("shared".to_string())),
        ];
        crate::resource::assign_occurrences(&mut ids);
        let first = entry(ids[0].clone());
        let second = entry(ids[1].clone());
        assert!(matches_component(&first, "shared", Some(1)));
        assert!(!matches_component(&first, "shared", Some(2)));
        assert!(matches_component(&second, "shared", Some(2)));
    }
    /// A metadata name file declares its own domain, so it must never become an
    /// archive name table whose entries are read as paths.
    #[test]
    fn a_metadata_name_file_is_kept_out_of_the_archive_table() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("schema-names.txt");
        std::fs::write(
            &path,
            "# leonida-forge-schema-names: 1\n# domain: metadata32\n\
             0x0C928991\tPosition\tdictionary\n",
        )
        .expect("the name file");
        // `files` is explicit, so the archive path is only a label.
        let tables =
            load_name_tables(std::path::Path::new("none.rpf"), &[path]).expect("a name file");
        // The built-in LUTs still merge in; the local part stays empty.
        assert_eq!(tables.local, 0);
        assert_eq!(tables.schema.len(), 1);
        assert_eq!(tables.schema[0].1.len(), 1);
        assert_eq!(tables.sources[0].kind, "schema_names");
        assert_eq!(tables.sources[0].namespace, Some("metadata32"));
    }

    #[test]
    fn a_name_list_is_still_an_archive_table() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("paths.txt");
        std::fs::write(&path, "data/effects/vfxglassinfo.zmt\n").expect("the name list");
        let tables =
            load_name_tables(std::path::Path::new("none.rpf"), &[path]).expect("a name list");
        assert_eq!(tables.local, 1);
        assert!(tables.schema.is_empty());
    }
}
