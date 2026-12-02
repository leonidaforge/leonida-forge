//! RPF9 archives, browsed through their own table of contents (see
//! [`super::toc`]).
//!
//! A table of contents that the engine processes before reading is used only
//! after it authenticated against a local executable ([`build_index`] with an
//! [`super::executable::Access`]). Without one, listings fail with an error
//! that [`super::archive::executable_required`] or
//! [`super::archive::authentication_failure`] recognises, so the explorer can
//! ask the user for a compatible executable instead of guessing at entries.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use lforge_rage9::rpf::metadata::verify;

use super::Entry;
use super::archive::{
    Archive, Dependency, Stage, Stamp, authentication_failed, needs_executable, needs_prepare,
};
use super::executable::Executable;
use super::toc;

/// Tables of contents kept in memory; older ones are read again.
/// Tests run at the same time and share this cache, so they get room enough
/// not to push out each other's entries. Eviction is tested on purpose in
/// `files::eviction`.
const MAX_IN_MEMORY: usize = if cfg!(test) { 4096 } else { 8 };

/// What an archive is listed from.
#[derive(Clone)]
struct Contents(Arc<toc::Native>);

/// Why the contents of an archive are not available yet.
#[derive(Debug, Clone)]
enum Unavailable {
    /// The stored metadata needs processing, and no executable is configured.
    Executable(Arc<str>),
    /// The configured executable did not authenticate the stored metadata, or
    /// is no longer the file that was selected.
    Authentication(Arc<str>),
    /// The stored metadata is not usable, whatever executable is supplied.
    Malformed(Arc<str>),
}

struct Cached {
    stamp: Stamp,
    /// Of the archive, as it was opened.
    dependencies: Vec<Dependency>,
    /// The executable the contents were obtained with, so a different one is
    /// never mixed into what was read with another.
    executable: Option<(PathBuf, Stamp)>,
    contents: Contents,
    last_used: u64,
}

#[derive(Default)]
struct Indexes {
    clock: u64,
    by_archive: HashMap<PathBuf, Cached>,
}

static INDEXES: LazyLock<Mutex<Indexes>> = LazyLock::new(Default::default);

fn indexes() -> std::sync::MutexGuard<'static, Indexes> {
    INDEXES.lock().unwrap_or_else(|err| err.into_inner())
}

impl Indexes {
    /// Keeps `cached`, then drops the least recently used other entry if more
    /// than `max` remain. The new entry itself is never dropped.
    fn insert(&mut self, path: PathBuf, mut cached: Cached, max: usize) {
        self.clock += 1;
        cached.last_used = self.clock;
        self.by_archive.insert(path.clone(), cached);
        if self.by_archive.len() > max
            && let Some(oldest) = self
                .by_archive
                .iter()
                .filter(|(other, _)| **other != path)
                .min_by_key(|(_, cached)| cached.last_used)
                .map(|(path, _)| path.clone())
        {
            self.by_archive.remove(&oldest);
        }
    }
}

fn remember(archive: &Archive, contents: Contents) -> Contents {
    let cached = Cached {
        stamp: archive.stamp,
        dependencies: archive.dependencies.clone(),
        executable: archive.access.identity(),
        contents: contents.clone(),
        last_used: 0,
    };
    indexes().insert(archive.path.clone(), cached, MAX_IN_MEMORY);
    contents
}

/// Drops what is kept in memory for the archive at `path`, as eviction
/// would.
#[cfg(test)]
pub(crate) fn forget(path: &Path) {
    indexes().by_archive.remove(path);
}

fn in_memory(archive: &Archive) -> Option<Contents> {
    let contents = {
        let mut indexes = indexes();
        indexes.clock += 1;
        let now = indexes.clock;
        let cached = indexes.by_archive.get_mut(&archive.path)?;
        if cached.stamp != archive.stamp
            || cached.dependencies != archive.dependencies
            || cached.executable != archive.access.identity()
        {
            return None;
        }
        cached.last_used = now;
        cached.contents.clone()
    };
    // Checking the name and companion files touches the filesystem, so it
    // happens without the table cache lock.
    if !contents.0.is_current(archive) {
        indexes().by_archive.remove(&archive.path);
        return None;
    }
    Some(contents)
}

/// Authenticates the stored table of contents with `executable` and returns
/// it. Only a passing signature check yields entries.
fn authenticate(
    archive: &Archive,
    executable: &Executable,
    cancel: &AtomicBool,
) -> Result<toc::Native, Arc<str>> {
    let mut source = archive.source.clone();
    let open = verify::open_authenticated(&mut source, executable.view(), cancel)
        .map_err(|err| Arc::from(format!("The metadata could not be read: {err}.")))?;
    let report = open.report;
    let Some(authenticated) = open.authenticated else {
        return Err(Arc::from(format!(
            "{} did not authenticate the metadata: {} (stage {}).",
            executable.name(),
            report.outcome,
            report.stage
        )));
    };
    let Some(stream) = open.source else {
        return Err(Arc::from(
            "The executable did not yield a usable key source for the payload transform.",
        ));
    };
    Ok(toc::Native::from_authenticated(
        archive,
        authenticated.into_metadata(),
        report,
        stream,
    ))
}

/// The contents of `archive` from memory or its stored table of contents.
/// `allow_auth` decides whether a processed table may be authenticated here;
/// only [`build_index`] does that, so a listing does not spend that time.
fn lookup(
    archive: &Archive,
    allow_auth: bool,
    cancel: &AtomicBool,
) -> Result<Contents, Unavailable> {
    if let Some(contents) = in_memory(archive) {
        return Ok(contents);
    }
    let unreadable = match toc::Native::read(archive) {
        Ok(native) => return Ok(remember(archive, Contents(Arc::new(native)))),
        Err(unreadable) => unreadable,
    };
    match archive.access.executable() {
        Some(executable) if !executable.is_current() => {
            Err(Unavailable::Authentication(Arc::from(format!(
                "{} changed since it was selected, so it was not used. Select it again.",
                executable.name()
            ))))
        }
        Some(executable) if allow_auth => match authenticate(archive, executable, cancel) {
            Ok(native) => Ok(remember(archive, Contents(Arc::new(native)))),
            Err(reason) => Err(Unavailable::Authentication(reason)),
        },
        _ => Err(match unreadable {
            toc::Unreadable::Processed(reason) => Unavailable::Executable(reason),
            toc::Unreadable::Malformed(reason) => Unavailable::Malformed(reason),
        }),
    }
}

fn contents(archive: &Archive) -> io::Result<Contents> {
    lookup(archive, false, &AtomicBool::new(false)).map_err(|_| needs_prepare(archive.path.clone()))
}

/// Reads and, where needed, authenticates the table of contents. Keeps the
/// result in memory. A processed table without a usable executable fails with
/// an error the explorer turns into an executable request or a failure notice.
pub fn build_index(archive: &Archive, stage: &Stage, cancel: &AtomicBool) -> io::Result<()> {
    stage.set(Stage::VERIFYING);
    match lookup(archive, true, cancel) {
        Ok(_) => Ok(()),
        Err(unavailable) => {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
            match unavailable {
                Unavailable::Authentication(reason) => Err(authentication_failed(
                    archive.path.clone(),
                    reason.to_string(),
                )),
                Unavailable::Executable(reason) => {
                    Err(needs_executable(archive.path.clone(), reason.to_string()))
                }
                Unavailable::Malformed(reason) => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "The table of contents of {} is malformed: {reason}",
                        archive.path.display()
                    ),
                )),
            }
        }
    }
}

pub fn list(archive: &Archive, inner: &Path) -> io::Result<Vec<Entry>> {
    contents(archive)?
        .0
        .list(archive, inner, archive.access.layout())
}

/// Writes one entry to `out`, within `limit`.
pub fn copy(
    archive: &Archive,
    inner: &Path,
    out: &mut dyn std::io::Write,
    limit: u64,
    cancel: &AtomicBool,
) -> io::Result<()> {
    contents(archive)?
        .0
        .copy(archive, inner, out, limit, cancel)
}

/// The shortest leading part of `inner` that names a file in the archive.
pub fn file_prefix(archive: &Archive, inner: &Path) -> io::Result<Option<PathBuf>> {
    Ok(contents(archive)?.0.file_prefix(inner))
}

/// The canonical identity of the row at `inner`, for the path of a nested
/// archive entered from it.
pub fn entry_id(archive: &Archive, inner: &Path) -> Option<lforge_core::resource::EntryId> {
    contents(archive).ok()?.0.entry_id(inner)
}

pub fn file_len(archive: &Archive, inner: &Path) -> io::Result<u64> {
    contents(archive)?.0.file_len(inner)
}

/// The further files the bytes of the file at `inner` come from: its
/// companion file, if it is read through one.
pub fn dependencies(archive: &Archive, inner: &Path) -> io::Result<Vec<Dependency>> {
    Ok(contents(archive)?.0.dependencies(archive, inner))
}

pub fn raw_source(archive: &Archive, inner: &Path) -> io::Result<Option<lforge_binary::Source>> {
    Ok(contents(archive)?.0.raw_source(archive, inner))
}

/// The chunk table of a row, when it is stored in chunks.
pub fn chunks(
    archive: &Archive,
    inner: &Path,
) -> io::Result<Option<lforge_rage9::rpf::metadata::ChunkTable>> {
    Ok(contents(archive)?.0.chunks(inner))
}

/// Explains where the contents of an archive folder come from. Returns
/// `None` until the table of contents has been read.
pub fn describe(archive: &Archive, inner: &Path) -> Option<String> {
    contents(archive)
        .ok()?
        .0
        .describe(archive, inner, archive.access.layout())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use std::fs;
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::ZlibEncoder;

    use crate::files;
    use crate::files::archive::{self, prepare_required};
    use crate::files::{Access, EntryKind, Executable};

    pub(crate) fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    /// A header, a table of contents of 0x60 bytes that the static pass
    /// processes, as in real archives, then `parts` at aligned offsets
    /// starting at 0x100.
    pub(crate) fn rpf_bytes(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x40];
        bytes[..4].copy_from_slice(b"9FPR");
        bytes[4..8].copy_from_slice(&0xA0u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&0xA0u32.to_le_bytes());
        bytes[0x2C] = 1;
        bytes[0x2D] = 1;
        bytes[0x2E] = 9;
        bytes.resize(0xA0, 0x5A);
        bytes.resize(0x100, 0);
        for part in parts {
            bytes.extend_from_slice(part);
            bytes.resize(bytes.len().next_multiple_of(16), 0);
        }
        bytes
    }

    /// Writes [`rpf_bytes`] and returns the offset of each part.
    fn write_rpf(path: &Path, parts: &[Vec<u8>]) -> Vec<u64> {
        let mut offsets = Vec::new();
        let mut offset = 0x100u64;
        for part in parts {
            offsets.push(offset);
            offset = (offset + part.len() as u64).next_multiple_of(16);
        }
        fs::write(path, rpf_bytes(parts)).unwrap();
        offsets
    }

    #[test]
    fn the_archive_itself_opens_as_raw_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("raw.rpf");
        write_rpf(&archive, &[zlib(b"abc")]);
        let expected = fs::read(&archive).unwrap();
        assert_eq!(files::read(&archive).unwrap(), expected);
        let mut raw = files::open_binary(&archive).unwrap();
        assert_eq!(raw.source.len(), expected.len() as u64);
        assert_eq!(
            lforge_binary::read_at(&mut raw.source, 0, 4).unwrap(),
            b"9FPR"
        );
    }

    #[test]
    fn recognises_archives_by_signature() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real.RPF");
        write_rpf(&real, &[]);
        fs::write(temp.path().join("fake.rpf"), b"RPF7....").unwrap();
        fs::write(temp.path().join("short.rpf"), b"9F").unwrap();
        let mut entries = files::list(temp.path()).unwrap();
        files::sort_entries(&mut entries, files::Sort::default());
        let kinds: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("fake.rpf", EntryKind::File),
                ("real.RPF", EntryKind::Archive),
                ("short.rpf", EntryKind::File),
            ]
        );
    }

    fn detail<'a>(entry: &'a Entry, label: &str) -> Option<&'a str> {
        entry
            .details
            .iter()
            .find(|(l, _)| *l == label)
            .map(|(_, value)| value.as_str())
    }

    /// Everything in `archive` up to `depth` folder levels below the root.
    fn walk(archive: &Path, access: &Access, depth: usize) -> Vec<Entry> {
        let entries = files::list_with(archive, access).unwrap_or_default();
        let folders: Vec<PathBuf> = entries
            .iter()
            .filter(|entry| entry.is_dir())
            .map(|entry| entry.path.clone())
            .collect();
        let mut all = entries;
        if depth > 0 {
            for folder in folders {
                all.extend(walk(&folder, access, depth - 1));
            }
        }
        all
    }

    /// An RPF9 archive whose table of contents the engine processes, with two
    /// payloads in its data.
    fn processed_archive(dir: &Path) -> PathBuf {
        let archive = dir.join("data.rpf");
        write_rpf(
            &archive,
            &[zlib(b"<?xml version=\"1.0\"?><a/>"), zlib(b"plain text")],
        );
        archive
    }

    fn prepare_with(archive: &Path, access: &Access) -> io::Result<()> {
        archive::prepare_with(
            archive,
            access,
            false,
            &Stage::default(),
            &lforge_rage9::rpf::Progress::default(),
            &AtomicBool::new(false),
        )
    }

    /// An executable that opens as an image but holds no compatible metadata
    /// state, as a game build this tool does not recognise would.
    fn unrelated_executable(dir: &Path) -> Access {
        let path = dir.join("other.exe");
        fs::write(&path, crate::files::executable::tests::pe_bytes()).unwrap();
        Access::with(Arc::new(Executable::open(&path).unwrap()))
    }

    #[test]
    fn a_processed_archive_without_an_executable_asks_for_one() {
        let temp = tempfile::tempdir().unwrap();
        let archive = processed_archive(temp.path());
        let err = prepare_with(&archive, &Access::none()).unwrap_err();
        let (path, reason) = archive::executable_required(&err).unwrap();
        assert_eq!(path, archive.as_path());
        assert!(reason.contains("processed"), "{reason}");
        assert!(archive::authentication_failure(&err).is_none());
        // Nothing was inferred, so the listing still cannot be produced.
        let err = files::list(&archive).unwrap_err();
        assert_eq!(prepare_required(&err), Some(archive.as_path()));
    }

    #[test]
    fn an_unrelated_executable_fails_authentication_not_the_payload() {
        let temp = tempfile::tempdir().unwrap();
        let archive = processed_archive(temp.path());
        let access = unrelated_executable(temp.path());
        let err = prepare_with(&archive, &access).unwrap_err();
        let (path, reason) = archive::authentication_failure(&err).unwrap();
        assert_eq!(path, archive.as_path());
        assert!(reason.contains("did not authenticate"), "{reason}");
        // A failed authentication is not reported as a missing executable.
        assert!(archive::executable_required(&err).is_none());
    }

    #[test]
    fn a_changed_executable_is_not_used() {
        let temp = tempfile::tempdir().unwrap();
        let archive = processed_archive(temp.path());
        let path = temp.path().join("other.exe");
        fs::write(&path, crate::files::executable::tests::pe_bytes()).unwrap();
        let executable = Arc::new(Executable::open(&path).unwrap());
        fs::write(&path, b"changed after it was opened").unwrap();
        let access = Access::with(executable);
        let err = prepare_with(&archive, &access).unwrap_err();
        let (_, reason) = archive::authentication_failure(&err).unwrap();
        assert!(reason.contains("changed"), "{reason}");
    }

    #[test]
    fn cancellation_stops_before_any_authentication_starts() {
        let temp = tempfile::tempdir().unwrap();
        let archive = processed_archive(temp.path());
        let err = archive::prepare_with(
            &archive,
            &Access::none(),
            false,
            &Stage::default(),
            &lforge_rage9::rpf::Progress::default(),
            &AtomicBool::new(true),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn native_rows_show_grounded_fields_and_their_metadata_status() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("native.rpf");
        fs::write(
            &path,
            crate::files::toc::tests::native_rpf(&[crate::files::toc::tests::Spec {
                hash: Some(lforge_rage9::rpf::names::hash64(b"data")),
                key: Some(lforge_rage9::rpf::names::joaat(b"data")),
                ..crate::files::toc::tests::spec(b"five bytes", 11)
            }]),
        )
        .unwrap();
        let rows = files::list(&path).unwrap();
        let row = &rows[0];
        // Type 11 uses the 32-bit class, so its label is the stored key, with
        // the extension its type declares.
        let key = format!("0x{:08X}", lforge_rage9::rpf::names::joaat(b"data"));
        assert_eq!(row.name, format!("{key}.zmt"));
        assert_eq!(
            detail(row, "Name hash"),
            Some(format!("0x{:016X}", lforge_rage9::rpf::names::hash64(b"data")).as_str())
        );
        assert_eq!(detail(row, "Name key"), Some(key.as_str()));
        assert_eq!(detail(row, "Type ID"), Some("11 (meaning not established)"));
        assert!(detail(row, "Metadata").unwrap().starts_with("Unencrypted"));
        assert!(detail(row, "Contents").is_some());
    }

    /// Opens a copy of a local archive with the built-in name tables, read-only.
    /// Set `LEONIDA_FORGE_EXECUTABLE` and `LEONIDA_FORGE_ARCHIVE`.
    #[test]
    #[ignore = "set the two environment variables to local files to run"]
    fn local_lut_labels_smoke_test() {
        let Some(executable) = std::env::var_os("LEONIDA_FORGE_EXECUTABLE") else {
            panic!("set LEONIDA_FORGE_EXECUTABLE to a local executable");
        };
        let Some(archive) = std::env::var_os("LEONIDA_FORGE_ARCHIVE") else {
            panic!("set LEONIDA_FORGE_ARCHIVE to a local archive");
        };
        let executable = Arc::new(Executable::open(Path::new(&executable)).unwrap());
        let access = Access::with(executable);
        let temp = tempfile::tempdir().unwrap();
        let source = PathBuf::from(archive);
        let name = source.file_name().unwrap();
        let archive = temp.path().join(name);
        std::fs::copy(&source, &archive).unwrap();

        prepare_with(&archive, &access).unwrap();
        let entries = walk(&archive, &access, 3);
        let rows: Vec<&Entry> = entries.iter().filter(|entry| !entry.is_dir()).collect();
        assert!(!rows.is_empty());
        let named = rows
            .iter()
            .filter(|row| detail(row, "Names").is_some_and(|text| !text.starts_with("Unknown")))
            .count();
        assert!(named > 0, "the built-in tables resolved no names");
        assert!(
            rows.iter()
                .any(|row| !row.name.starts_with("0x") && !row.name.starts_with("unidentified")),
            "no entry was labelled with a verified name"
        );
        // Verified paths become folders, and the unnamed group comes last.
        let root = files::list_with(&archive, &access).unwrap();
        assert!(
            root.iter().any(|entry| entry.is_dir()),
            "no virtual folders were reconstructed"
        );
        if let Some(position) = root.iter().position(|entry| entry.name == toc::UNNAMED) {
            assert_eq!(position, root.len() - 1, "the unnamed group is not last");
        }
    }

    /// Reads a real archive through the desktop layer, read-only. Set the
    /// environment variables to a local executable and one of its archives.
    #[test]
    #[ignore = "set LEONIDA_FORGE_EXECUTABLE and LEONIDA_FORGE_ARCHIVE to local files to run"]
    fn local_authenticated_archive_smoke_test() {
        let Some(executable) = std::env::var_os("LEONIDA_FORGE_EXECUTABLE") else {
            panic!("set LEONIDA_FORGE_EXECUTABLE to a local executable to run this test");
        };
        let Some(archive) = std::env::var_os("LEONIDA_FORGE_ARCHIVE") else {
            panic!("set LEONIDA_FORGE_ARCHIVE to a local archive to run this test");
        };
        let executable = Arc::new(Executable::open(Path::new(&executable)).unwrap());
        let access = Access::with(executable);
        let archive = PathBuf::from(archive);

        prepare_with(&archive, &access).unwrap();
        let entries = walk(&archive, &access, 3);
        assert!(!entries.is_empty());
        let note = files::describe_with(&archive, &access).unwrap();
        assert!(note.contains("signature verified"), "{note}");

        let readable = entries.iter().find(|row| {
            row.kind == EntryKind::File
                && detail(row, "Contents").is_some_and(|text| !text.starts_with("Not readable"))
        });
        match readable {
            Some(row) => {
                // The preview and export readers return exactly the logical size.
                let bytes = files::read_with(&row.path, &access).unwrap();
                assert_eq!(Some(bytes.len() as u64), row.size);
            }
            // A sample whose rows all need a transform this tool refuses.
            None => assert!(
                entries
                    .iter()
                    .filter(|row| row.kind == EntryKind::File)
                    .all(|row| detail(row, "Contents")
                        .is_some_and(|text| text.starts_with("Not readable")))
            ),
        }
    }
}
