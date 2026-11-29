//! Recursive archive traversal.
//!
//! A filesystem directory is searched for `.rpf` and `.zip` files. Inside an
//! archive every entry is processed, and an entry whose decoded payload is
//! itself a valid archive is entered: the format is established from the
//! bytes, never from the entry's name. The logical path keeps the whole
//! relationship, for example `D:\GTA VI\levels.rpf!/row:12`.
//!
//! Each archive owns one directory under the run's temporary root. It holds
//! the payloads that must be materialised to be reopened, and is removed once
//! the archive's findings are committed. A failed archive keeps its
//! directory: a rescan replaces it.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use lforge_binary::Source;
use lforge_core::archive::{self, Format, Identified};
use lforge_core::zip as zip_archive;
use lforge_rage9::rpf::metadata::Entry;
use lforge_rage9::rpf::names::{Class, Key};

use super::scan::{self, Input, ScanLimits};
use super::store::{InputIdentity, NewHash, Store, status};
use crate::native::{self, Alternates};

/// The metadata area one archive may have.
const MAX_METADATA: u64 = 256 * 1024 * 1024;
/// Entries one archive may expose.
const MAX_ARCHIVE_ENTRIES: u64 = 1 << 20;
/// Entries between progress lines while one archive is read.
const PROGRESS_ENTRIES: u64 = 10_000;

/// Caps one traversal.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Archives in one chain, counting the root.
    pub max_depth: usize,
    /// Archives opened in the whole run.
    pub max_archives: u64,
    /// Entries recorded in the whole run.
    pub max_entries: u64,
    /// Largest decoded entry that is scanned.
    pub max_entry_bytes: u64,
    pub scan: ScanLimits,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: 16,
            max_archives: 100_000,
            max_entries: 5_000_000,
            max_entry_bytes: 512 * 1024 * 1024,
            scan: ScanLimits::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub archives_started: u64,
    pub archives_completed: u64,
    pub nested_archives: u64,
    pub entries: u64,
    pub bytes: u64,
    pub current_archive: String,
}

/// Why one payload could not be scanned.
#[derive(Debug)]
struct Failure {
    stage: &'static str,
    reason: String,
}

impl Failure {
    fn new(stage: &'static str, reason: impl Into<String>) -> Self {
        Self {
            stage,
            reason: reason.into(),
        }
    }

    fn cancelled() -> Self {
        Self::new("cancel", "cancelled")
    }

    fn is_cancel(&self) -> bool {
        self.stage == "cancel"
    }
}

/// The key class an RPF row type establishes for its name columns. Only the
/// types the research verified are assigned: type 0 stores a 64-bit name hash,
/// types 11, 14 and 255 a 32-bit key. Every other type stores its columns as
/// candidate keys: they are matched by width, so a name is only written when
/// the text reproduces the value, but the type does not establish the class.
fn row_class(type_id: Option<u8>) -> Option<Class> {
    match type_id {
        Some(0) => Some(Class::Hash64),
        Some(11 | 14 | 255) => Some(Class::Key32),
        _ => None,
    }
}

/// The identity of a root file, used to notice a changed input.
fn input_identity(path: &Path) -> Option<InputIdentity> {
    let metadata = fs::metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    Some(InputIdentity {
        size: metadata.len(),
        mtime,
    })
}

pub struct Walker<'a> {
    store: &'a mut Store,
    limits: Limits,
    executable: Option<&'a Path>,
    temp_root: PathBuf,
    cancel: &'a AtomicBool,
    progress: Progress,
}

impl<'a> Walker<'a> {
    pub fn new(
        store: &'a mut Store,
        limits: Limits,
        executable: Option<&'a Path>,
        temp_root: &Path,
        cancel: &'a AtomicBool,
    ) -> Self {
        Self {
            store,
            limits,
            executable,
            temp_root: temp_root.to_path_buf(),
            cancel,
            progress: Progress::default(),
        }
    }

    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// Scans one root archive, named exactly as the caller gave it.
    pub fn scan_root(&mut self, path: &Path) -> Result<(), String> {
        let logical = path.to_string_lossy().into_owned();
        self.scan_archive(path, &logical, 0, None)
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn note_progress(&self, logical: &str) {
        eprintln!(
            "progress:  {logical}: {} entries, {} MiB",
            self.progress.entries,
            self.progress.bytes / (1024 * 1024)
        );
    }

    fn scan_archive(
        &mut self,
        path: &Path,
        logical: &str,
        depth: usize,
        parent_entry: Option<i64>,
    ) -> Result<(), String> {
        if self.cancelled() {
            return Err("cancelled".to_string());
        }
        let started = std::time::Instant::now();
        let identified = identify(path);
        let format_name = match &identified {
            Ok(format) => format.name(),
            Err(_) => "unknown",
        };
        // Only a root archive has an identity of its own. A nested archive is
        // spooled to a temporary file whose modification time changes on every
        // run, so using it as the identity made every restart delete and re-read
        // every nested archive it touched.
        let identity = if depth == 0 {
            input_identity(path)
        } else {
            None
        };
        let (id, complete) = self.store.ensure_archive(
            logical,
            format_name,
            depth,
            parent_entry,
            depth == 0,
            identity,
        )?;
        if complete {
            return Ok(());
        }
        if self.progress.archives_started >= self.limits.max_archives {
            return Err(format!(
                "the archive limit of {} was reached",
                self.limits.max_archives
            ));
        }
        self.progress.archives_started += 1;
        self.progress.current_archive = logical.to_string();
        self.progress.nested_archives += u64::from(depth > 0);
        let format = match identified {
            Ok(format) => format,
            Err(reason) => {
                self.store
                    .finish_archive(id, status::FAILED, Some(&reason), 0, 0)?;
                eprintln!("failed:    {logical}: {reason}");
                return Ok(());
            }
        };
        // An archive left in `scanning` was interrupted mid-read. Re-reading a
        // large nested archive costs hours, so keep what it stored and skip the
        // entries that already succeeded. Anything else is read from the start.
        let interrupted = self.store.archive_status(logical)?.as_deref() == Some(status::SCANNING);
        let skip = if interrupted {
            self.store.resume_archive(id)?
        } else {
            self.store.begin_archive(id)?;
            BTreeSet::new()
        };
        let temp_dir = self.temp_root.join(format!("archive-{id}"));
        if temp_dir.exists() {
            fs::remove_dir_all(&temp_dir)
                .map_err(|err| format!("cannot clear {}: {err}", temp_dir.display()))?;
        }
        fs::create_dir_all(&temp_dir)
            .map_err(|err| format!("cannot create {}: {err}", temp_dir.display()))?;
        let outcome = match format {
            Format::Rpf9 => self.scan_rpf9(id, path, logical, depth, &temp_dir, &skip),
            Format::Zip => self.scan_zip(id, path, logical, depth, &temp_dir, &skip),
        };
        match outcome {
            Ok(_) => {
                let (entries, bytes, failures) = self.store.archive_totals(id)?;
                let state = if failures > 0 {
                    status::COMPLETE_WITH_FAILURES
                } else {
                    status::COMPLETE
                };
                // The archive is complete only once its findings are durable.
                self.store.flush()?;
                self.store.reconcile()?;
                self.store.add_active(started.elapsed().as_secs_f64())?;
                self.store.finish_archive(id, state, None, entries, bytes)?;
                self.progress.archives_completed += 1;
                if let Err(err) = fs::remove_dir_all(&temp_dir) {
                    eprintln!("warning:    {} was not removed: {err}", temp_dir.display());
                }
                eprintln!(
                    "archive:    {logical}: {entries} entries, {} bytes, {state}",
                    bytes
                );
                Ok(())
            }
            Err(err) if err == "cancelled" => {
                self.store.flush()?;
                self.store.add_active(started.elapsed().as_secs_f64())?;
                self.store
                    .finish_archive(id, status::PENDING, Some("cancelled"), 0, 0)?;
                Err(err)
            }
            Err(err) => {
                self.store.flush()?;
                self.store.add_active(started.elapsed().as_secs_f64())?;
                self.store
                    .finish_archive(id, status::FAILED, Some(&err), 0, 0)?;
                eprintln!("failed:     {logical}: {err}");
                Ok(())
            }
        }
    }

    fn scan_rpf9(
        &mut self,
        archive: i64,
        path: &Path,
        logical: &str,
        depth: usize,
        temp_dir: &Path,
        skip: &BTreeSet<i64>,
    ) -> Result<(u64, u64, u64), String> {
        let opened =
            native::open_metadata_cancellable(path, MAX_METADATA, self.executable, self.cancel)?;
        let alternates = Alternates::resolve(path, &opened.metadata);
        let entries: Vec<Entry> = opened.metadata.entries().collect();
        let mut bytes = 0u64;
        let mut failures = 0u64;
        for entry in &entries {
            if self.cancelled() {
                return Err("cancelled".to_string());
            }
            if skip.contains(&i64::from(entry.row)) {
                continue;
            }
            if self.progress.entries >= self.limits.max_entries {
                return Err(format!(
                    "the entry limit of {} was reached",
                    self.limits.max_entries
                ));
            }
            self.progress.entries += 1;
            if self.progress.entries.is_multiple_of(PROGRESS_ENTRIES) {
                self.note_progress(logical);
            }
            let type_id = entry.type_id();
            let entry_logical = format!("{logical}!/row:{}", entry.row);
            let entry_id = self.store.record_entry(
                archive,
                i64::from(entry.row),
                "row",
                None,
                type_id,
                &entry_logical,
                None,
            )?;
            let mut hashes = Vec::new();
            let class = row_class(type_id);
            if let Ok(Some(hash)) = entry.name_hash {
                hashes.push(match class {
                    Some(Class::Hash64) => NewHash::stored(Key::Hash64(hash), "rpf_row", type_id),
                    _ => NewHash::candidate(Key::Hash64(hash), "rpf_row_hash64", type_id),
                });
            }
            if let Ok(Some(key)) = entry.name_key
                && key != 0
            {
                hashes.push(match class {
                    Some(Class::Key32) => NewHash::stored(Key::Key32(key), "rpf_row", type_id),
                    _ => NewHash::candidate(Key::Key32(key), "rpf_row_key32", type_id),
                });
            }
            let discovered = hashes.len() as u64;
            let state = native::contents_state(
                entry,
                &opened.source,
                alternates.sources(),
                opened.stream.as_ref(),
            );
            let payload = match state.state {
                "stored" | "decoded" => entry
                    .payload(&opened.source, alternates.sources())
                    .map_err(|err| err.to_string()),
                "transform_available" => match opened.stream.as_ref() {
                    Some(stream) => {
                        native::transformed_payload(entry, &opened.source, &alternates, stream)
                    }
                    None => Err(
                        "stored behind the payload transform; no key state is available"
                            .to_string(),
                    ),
                },
                _ => Err(state
                    .reason
                    .clone()
                    .unwrap_or_else(|| "the payload cannot be read".to_string())),
            };
            let mut outcome = None;
            let mut failure: Option<(&'static str, String)> = None;
            match payload {
                Ok(payload) => {
                    let size = payload.len();
                    if size > self.limits.max_entry_bytes {
                        failure = Some((
                            "limit",
                            format!(
                                "the entry decodes to {size} bytes, more than the {} byte limit",
                                self.limits.max_entry_bytes
                            ),
                        ));
                    } else {
                        let mut input = Input::Payload(Box::new(payload));
                        match self.scan_payload(
                            entry_id,
                            &entry_logical,
                            temp_dir,
                            &format!("row-{}", entry.row),
                            &mut input,
                            size,
                            None,
                            depth,
                            &hashes,
                            &mut failures,
                        ) {
                            Ok(Some(found)) => outcome = Some(found),
                            Ok(None) => {}
                            Err(err) if err.is_cancel() => {
                                return Err("cancelled".to_string());
                            }
                            Err(err) => failure = Some((err.stage, err.reason)),
                        }
                    }
                }
                Err(reason) => failure = Some((stage_for_state(state.state), reason)),
            }
            match (outcome, failure) {
                (Some(outcome), _) => {
                    bytes += outcome.bytes;
                    self.progress.bytes += outcome.bytes;
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        outcome.stage,
                        outcome.reason.as_deref(),
                        outcome.strings,
                        discovered + outcome.hashes,
                        outcome.rejected,
                        outcome.bytes,
                        Some(&outcome.format),
                    )?;
                }
                (None, Some((stage, reason))) => {
                    failures += 1;
                    if !hashes.is_empty() {
                        self.store.add_batch(entry_id, &[], &hashes)?;
                    }
                    self.store.finish_entry(
                        entry_id,
                        status::FAILED,
                        Some(stage),
                        Some(&reason),
                        0,
                        discovered,
                        0,
                        0,
                        None,
                    )?;
                }
                (None, None) => {
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        Some("nested"),
                        Some("the payload is an archive and was entered"),
                        0,
                        discovered,
                        0,
                        0,
                        None,
                    )?;
                }
            }
        }
        Ok((entries.len() as u64, bytes, failures))
    }

    fn scan_zip(
        &mut self,
        archive: i64,
        path: &Path,
        logical: &str,
        depth: usize,
        temp_dir: &Path,
        skip: &BTreeSet<i64>,
    ) -> Result<(u64, u64, u64), String> {
        let mut source =
            Source::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
        let len = source.len();
        let zip = zip_archive::Archive::read(
            &mut source,
            &zip_archive::Limits {
                max_entries: MAX_ARCHIVE_ENTRIES,
                max_metadata: MAX_METADATA,
            },
            self.cancel,
        )
        .map_err(|err| err.to_string())?;
        let count = zip.len();
        let mut bytes = 0u64;
        let mut failures = 0u64;
        for index in 0..count {
            if self.cancelled() {
                return Err("cancelled".to_string());
            }
            if skip.contains(&(index as i64)) {
                continue;
            }
            if self.progress.entries >= self.limits.max_entries {
                return Err(format!(
                    "the entry limit of {} was reached",
                    self.limits.max_entries
                ));
            }
            self.progress.entries += 1;
            if self.progress.entries.is_multiple_of(PROGRESS_ENTRIES) {
                self.note_progress(logical);
            }
            let entry = &zip.entries[index];
            let name = (!entry.name.is_empty()).then(|| entry.name.clone());
            let entry_logical = format!("{logical}!/zip:{index}");
            let entry_id = self.store.record_entry(
                archive,
                index as i64,
                "zip",
                name.as_deref(),
                None,
                &entry_logical,
                Some(entry.uncompressed_size),
            )?;
            if entry.is_dir() {
                self.store.finish_entry(
                    entry_id,
                    status::SCANNED,
                    Some("directory"),
                    Some("a directory entry has no payload"),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            if entry.is_encrypted() {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("transform"),
                    Some("the entry is encrypted; its payload cannot be decoded"),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            if !entry.compression.is_supported() {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("compression"),
                    Some(&format!(
                        "compression method {} is not decoded by this build",
                        entry.compression.method()
                    )),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            let size = entry.uncompressed_size;
            if size > self.limits.max_entry_bytes {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("limit"),
                    Some(&format!(
                        "the entry decodes to {size} bytes, more than the {} byte limit",
                        self.limits.max_entry_bytes
                    )),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            let temp = temp_dir.join(format!("zip-{index}.bin"));
            if let Err(err) = decode_zip_entry(&zip, &mut source, len, entry, &temp, self.cancel) {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("decoding"),
                    Some(&err),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            let mut file = match File::open(&temp) {
                Ok(file) => file,
                Err(err) => {
                    failures += 1;
                    self.store.finish_entry(
                        entry_id,
                        status::FAILED,
                        Some("storage"),
                        Some(&err.to_string()),
                        0,
                        0,
                        0,
                        0,
                        None,
                    )?;
                    continue;
                }
            };
            let mut input = Input::File(&mut file);
            let outcome = self.scan_payload(
                entry_id,
                &entry_logical,
                temp_dir,
                &format!("zip-{index}-nested"),
                &mut input,
                size,
                extension_of(entry.name.as_str()).as_deref(),
                depth,
                &[],
                &mut failures,
            );
            drop(input);
            drop(file);
            let _ = fs::remove_file(&temp);
            match outcome {
                Ok(Some(found)) => {
                    bytes += found.bytes;
                    self.progress.bytes += found.bytes;
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        found.stage,
                        found.reason.as_deref(),
                        found.strings,
                        found.hashes,
                        found.rejected,
                        found.bytes,
                        Some(&found.format),
                    )?;
                }
                Ok(None) => {
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        Some("nested"),
                        Some("the payload is an archive and was entered"),
                        0,
                        0,
                        0,
                        size,
                        None,
                    )?;
                }
                Err(err) if err.is_cancel() => return Err("cancelled".to_string()),
                Err(err) => {
                    failures += 1;
                    self.store.finish_entry(
                        entry_id,
                        status::FAILED,
                        Some(err.stage),
                        Some(&err.reason),
                        0,
                        0,
                        0,
                        0,
                        None,
                    )?;
                }
            }
        }
        Ok((count as u64, bytes, failures))
    }

    /// Handles a payload whose prefix was not yet read: reads the prefix,
    /// enters a nested archive or scans the payload. `Ok(None)` means the
    /// payload was an archive and was entered.
    #[allow(clippy::too_many_arguments)]
    fn scan_payload(
        &mut self,
        entry_id: i64,
        entry_logical: &str,
        temp_dir: &Path,
        stem: &str,
        input: &mut Input<'_>,
        size: u64,
        extension: Option<&str>,
        depth: usize,
        extra: &[NewHash],
        failures: &mut u64,
    ) -> Result<Option<scan::Outcome>, Failure> {
        let prefix =
            scan::read_prefix(input, self.cancel).map_err(|err| Failure::new("decoding", err))?;
        if archive::signature(&prefix).is_some() {
            let temp = temp_dir.join(format!("{stem}.bin"));
            spool(input, &prefix, size, &temp, self.cancel)
                .map_err(|err| Failure::new("decoding", err))?;
            let identified = identify(&temp);
            match identified {
                Ok(_) => {
                    if depth + 1 >= self.limits.max_depth {
                        let _ = fs::remove_file(&temp);
                        *failures += 1;
                        return Err(Failure::new(
                            "depth",
                            format!(
                                "the nesting depth limit of {} archives was reached",
                                self.limits.max_depth
                            ),
                        ));
                    }
                    let result = self.scan_archive(&temp, entry_logical, depth + 1, Some(entry_id));
                    let _ = fs::remove_file(&temp);
                    result.map_err(|err| {
                        if err == "cancelled" {
                            Failure::cancelled()
                        } else {
                            Failure::new("structure", err)
                        }
                    })?;
                    if !extra.is_empty() {
                        self.store
                            .add_batch(entry_id, &[], extra)
                            .map_err(|err| Failure::new("storage", err))?;
                    }
                    return Ok(None);
                }
                Err(reason) => {
                    // The signature matched but the structure did not, or the
                    // entry is not an archive at all: scan the bytes.
                    let mut file = File::open(&temp).map_err(|err| {
                        Failure::new(
                            "storage",
                            format!("cannot reopen {}: {err}", temp.display()),
                        )
                    })?;
                    let mut nested = Input::File(&mut file);
                    let nested_prefix = scan::read_prefix(&mut nested, self.cancel)
                        .map_err(|err| Failure::new("decoding", err))?;
                    let outcome = scan::scan_input(
                        self.store,
                        entry_id,
                        &mut nested,
                        nested_prefix,
                        Some(size),
                        extension,
                        self.limits.scan,
                        extra,
                        self.cancel,
                    );
                    drop(nested);
                    drop(file);
                    let _ = fs::remove_file(&temp);
                    let mut outcome =
                        outcome.map_err(|(stage, reason)| Failure::new(stage, reason))?;
                    if outcome.stage.is_none() {
                        outcome.stage = Some("structure");
                        outcome.reason = Some(format!(
                            "the payload starts with an archive signature but is not a valid \
                             archive: {reason}"
                        ));
                    }
                    return Ok(Some(outcome));
                }
            }
        }
        let outcome = scan::scan_input(
            self.store,
            entry_id,
            input,
            prefix,
            Some(size),
            extension,
            self.limits.scan,
            extra,
            self.cancel,
        )
        .map_err(|(stage, reason)| Failure::new(stage, reason))?;
        Ok(Some(outcome))
    }
}

fn extension_of(name: &str) -> Option<String> {
    crate::names::extension_of(name)
}

fn identify(path: &Path) -> Result<Format, String> {
    let mut source =
        Source::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    match archive::identify(&mut source)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?
    {
        Identified::Archive(format) => Ok(format),
        Identified::Invalid { format, reason } => Err(format!(
            "{} is not a valid {format} archive: {reason}",
            path.display()
        )),
        Identified::Unknown => Err(format!(
            "{} is not an archive in a supported format",
            path.display()
        )),
    }
}

fn spool(
    input: &mut Input<'_>,
    prefix: &[u8],
    size: u64,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut file =
        File::create(path).map_err(|err| format!("cannot create {}: {err}", path.display()))?;
    file.write_all(prefix)
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    let mut written = prefix.len() as u64;
    let mut buffer = vec![0u8; scan::CHUNK_BYTES];
    loop {
        let n = input.read(&mut buffer, cancel)?;
        if n == 0 {
            break;
        }
        written = written
            .checked_add(n as u64)
            .ok_or_else(|| "the decoded size overflowed".to_string())?;
        if written > size {
            return Err("the decoded payload is larger than its declared size".to_string());
        }
        file.write_all(&buffer[..n])
            .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    }
    if written != size {
        return Err(format!(
            "the decoded payload holds {written} bytes, not its declared {size}"
        ));
    }
    Ok(())
}

fn decode_zip_entry(
    archive: &zip_archive::Archive,
    source: &mut Source,
    len: u64,
    entry: &zip_archive::Entry,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut file =
        File::create(path).map_err(|err| format!("cannot create {}: {err}", path.display()))?;
    archive
        .decode_entry(
            source,
            len,
            entry,
            cancel,
            entry.uncompressed_size,
            &mut file,
        )
        .map(|_| ())
        .map_err(|err| err.to_string())
}

fn stage_for_state(state: &'static str) -> &'static str {
    match state {
        "unsupported_transform" => "transform",
        "transform_key_missing" => "transform",
        "unsupported_compression" => "compression",
        "alternate_source" => "source",
        "malformed" => "structure",
        _ => "decoding",
    }
}

/// Every `.rpf` or `.zip` file under `root`, sorted, with whether a limit cut
/// the walk. A file root is returned as it is. Symbolic links are skipped.
pub fn discover_roots(
    root: &Path,
    max_depth: usize,
    max_archives: u64,
    cancel: &AtomicBool,
) -> Result<(Vec<PathBuf>, bool), String> {
    if root.is_file() {
        return Ok((vec![root.to_path_buf()], false));
    }
    if !root.is_dir() {
        return Err(format!("{} is not a file or a directory", root.display()));
    }
    let mut files = Vec::new();
    let mut truncated = false;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    'walk: while let Some((directory, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }
        if depth > max_depth {
            truncated = true;
            continue;
        }
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        let mut children: Vec<_> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(|entry| entry.path());
        for child in children {
            let Ok(file_type) = child.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = child.path();
            if file_type.is_dir() {
                stack.push((path, depth + 1));
            } else if file_type.is_file() && has_archive_extension(&path) {
                files.push(path);
                if files.len() as u64 >= max_archives {
                    truncated = true;
                    break 'walk;
                }
            }
        }
    }
    files.sort();
    Ok((files, truncated))
}

fn has_archive_extension(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("rpf") || extension.eq_ignore_ascii_case("zip")
    })
}

#[cfg(test)]
mod tests;
