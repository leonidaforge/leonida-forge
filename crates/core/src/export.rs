//! Saving one archive entry to a file, atomically.
//!
//! The decoded payload is streamed into a temporary file beside the
//! destination and moved into place only once the whole payload was written
//! and its length checked. A failed or cancelled export removes the temporary
//! file and leaves an existing destination untouched. The destination is
//! replaced only when the caller confirmed it.

use std::fmt;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::access::{Archive, ArchiveEntry};
use crate::output::Protected;

/// Decoded bytes copied per step.
pub const BUFFER: usize = 64 * 1024;

/// Whether an existing destination may be replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overwrite {
    /// Refuse a destination that already exists, without touching it.
    #[default]
    Refuse,
    /// Replace the destination after the caller confirmed it.
    Replace,
}

/// How one entry is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExportOptions {
    pub overwrite: Overwrite,
    /// Write the stored bytes instead of the decoded payload. This is an
    /// explicit representation, never a fallback.
    pub raw: bool,
}

/// Why one entry could not be saved.
#[derive(Debug)]
pub enum ExportError {
    /// The destination exists and the caller did not confirm a replacement.
    Exists(PathBuf),
    /// The entry or the destination cannot be written for a stated reason.
    Refused(String),
    /// The decoded entry could not be read or decoded.
    Read(String),
    /// The destination could not be written.
    Write { path: PathBuf, message: String },
    /// The export stopped because it was cancelled.
    Cancelled,
    /// The bytes written do not match the size the entry declares.
    Incomplete { written: u64, expected: u64 },
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportError::Exists(path) => {
                write!(f, "{} already exists and was not replaced", path.display())
            }
            ExportError::Refused(reason) => f.write_str(reason),
            ExportError::Read(reason) => f.write_str(reason),
            ExportError::Write { path, message } => {
                write!(f, "cannot write {}: {message}", path.display())
            }
            ExportError::Cancelled => f.write_str("the export was cancelled"),
            ExportError::Incomplete { written, expected } => write!(
                f,
                "the export wrote {written} bytes, but the entry declares {expected}"
            ),
        }
    }
}

impl std::error::Error for ExportError {}

/// Saves `entry` from `archive` to `dest`.
///
/// The payload is streamed into a temporary file in `dest`'s directory, which
/// is removed on any early return. `protect`, when given, is checked before the
/// payload is read and again before the temporary file is moved into place, so
/// a destination that became protected during a long export is still refused.
/// `progress` receives the bytes written so far and must not block. The returned
/// value is the number of bytes written.
pub fn save_entry(
    archive: &Archive,
    entry: &ArchiveEntry,
    dest: &Path,
    options: &ExportOptions,
    protect: Option<&Protected>,
    progress: &dyn Fn(u64),
    cancel: &AtomicBool,
) -> Result<u64, ExportError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ExportError::Cancelled);
    }
    if let Some(protect) = protect {
        protect.check(dest).map_err(ExportError::Refused)?;
    }
    let expected = if options.raw {
        None
    } else {
        entry.logical_size
    };
    save_stream_guarded(
        dest,
        options.overwrite,
        expected,
        protect,
        progress,
        |out| {
            let result = if options.raw {
                archive.write_raw_progress(entry, out, u64::MAX, progress, cancel)
            } else {
                archive
                    .write_entry_progress(entry, out, u64::MAX, progress, cancel)
                    .map(|content| content.bytes)
            };
            result.map_err(|reason| classify(dest, reason, cancel))
        },
    )
}

/// Runs one producer into a temporary file beside `dest` and moves it into
/// place. `expected` is checked against the bytes written before the move.
///
/// This is the shared finalization rule. Callers that decode an entry go
/// through [`save_entry`]; the separate producer lets a caller be tested
/// against a failing writer without a real full disk.
pub fn save_stream(
    dest: &Path,
    overwrite: Overwrite,
    expected: Option<u64>,
    progress: &dyn Fn(u64),
    produce: impl FnOnce(&mut dyn Write) -> Result<u64, ExportError>,
) -> Result<u64, ExportError> {
    save_stream_guarded(dest, overwrite, expected, None, progress, produce)
}

/// [`save_stream`] with a protection check that runs again before the move.
fn save_stream_guarded(
    dest: &Path,
    overwrite: Overwrite,
    expected: Option<u64>,
    protect: Option<&Protected>,
    progress: &dyn Fn(u64),
    produce: impl FnOnce(&mut dyn Write) -> Result<u64, ExportError>,
) -> Result<u64, ExportError> {
    finalize(dest, overwrite, expected, protect, progress, |temp| {
        let written = {
            let mut out = BufWriter::new(temp.as_file_mut());
            let written = produce(&mut out)?;
            out.flush().map_err(|err| ExportError::Write {
                path: dest.to_path_buf(),
                message: err.to_string(),
            })?;
            written
        };
        Ok(written)
    })
}

/// Like [`save_stream`], but the producer writes to a seekable file so it can
/// patch a header once the length is known.
pub fn save_stream_seekable(
    dest: &Path,
    overwrite: Overwrite,
    expected: Option<u64>,
    protect: Option<&Protected>,
    progress: &dyn Fn(u64),
    produce: impl FnOnce(&mut std::fs::File) -> Result<u64, ExportError>,
) -> Result<u64, ExportError> {
    finalize(dest, overwrite, expected, protect, progress, move |temp| {
        produce(temp.as_file_mut())
    })
}

/// Runs one producer into a temporary file beside `dest` and moves it into
/// place once the producer succeeded and the length matched.
fn finalize(
    dest: &Path,
    overwrite: Overwrite,
    expected: Option<u64>,
    protect: Option<&Protected>,
    progress: &dyn Fn(u64),
    produce: impl FnOnce(&mut tempfile::NamedTempFile) -> Result<u64, ExportError>,
) -> Result<u64, ExportError> {
    if overwrite == Overwrite::Refuse && dest.exists() {
        return Err(ExportError::Exists(dest.to_path_buf()));
    }
    let dir = match dest.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|err| ExportError::Write {
        path: dir.clone(),
        message: err.to_string(),
    })?;
    let written = produce(&mut temp)?;
    if let Some(expected) = expected
        && written != expected
    {
        return Err(ExportError::Incomplete { written, expected });
    }
    if let Some(protect) = protect {
        protect.check(dest).map_err(ExportError::Refused)?;
    }
    progress(written);
    let persisted = match overwrite {
        Overwrite::Replace => temp.persist(dest).map(|_| ()),
        Overwrite::Refuse => temp.persist_noclobber(dest).map(|_| ()),
    };
    persisted.map_err(|err| {
        if overwrite == Overwrite::Refuse && err.error.kind() == std::io::ErrorKind::AlreadyExists {
            ExportError::Exists(dest.to_path_buf())
        } else {
            ExportError::Write {
                path: dest.to_path_buf(),
                message: err.error.to_string(),
            }
        }
    })?;
    Ok(written)
}

/// Turns a reader's message into the error a caller acts on. A message is not
/// enough to tell a read failure from a write failure, so the writer's own
/// errors are the ones `copy_payload` marks.
fn classify(dest: &Path, reason: String, cancel: &AtomicBool) -> ExportError {
    if cancel.load(Ordering::Relaxed) {
        return ExportError::Cancelled;
    }
    if let Some(message) = reason.strip_prefix("cannot write output: ") {
        return ExportError::Write {
            path: dest.to_path_buf(),
            message: message.to_string(),
        };
    }
    ExportError::Read(reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_progress(_: u64) {}

    fn contents(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn refusing_an_existing_destination_leaves_it_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        std::fs::write(&dest, b"old").unwrap();
        let result = save_stream(&dest, Overwrite::Refuse, None, &no_progress, |out| {
            out.write_all(b"new").unwrap();
            Ok(3)
        });
        assert!(matches!(result, Err(ExportError::Exists(_))));
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert_eq!(contents(dir.path()), ["out.bin"]);
    }

    #[test]
    fn replacing_rewrites_an_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        std::fs::write(&dest, b"old").unwrap();
        let written = save_stream(&dest, Overwrite::Replace, Some(3), &no_progress, |out| {
            out.write_all(b"new").unwrap();
            Ok(3)
        })
        .unwrap();
        assert_eq!(written, 3);
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
    }

    #[test]
    fn a_failed_writer_keeps_the_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        std::fs::write(&dest, b"old").unwrap();
        let result = save_stream(&dest, Overwrite::Replace, None, &no_progress, |out| {
            out.write_all(b"partial").unwrap();
            Err(ExportError::Write {
                path: dest.clone(),
                message: "There is not enough space on the disk. (os error 112)".to_string(),
            })
        });
        assert!(matches!(result, Err(ExportError::Write { .. })));
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert_eq!(contents(dir.path()), ["out.bin"]);
    }

    #[test]
    fn a_short_write_keeps_the_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        std::fs::write(&dest, b"old").unwrap();
        let result = save_stream(&dest, Overwrite::Replace, Some(9), &no_progress, |out| {
            out.write_all(b"short").unwrap();
            Ok(5)
        });
        assert!(matches!(
            result,
            Err(ExportError::Incomplete {
                written: 5,
                expected: 9
            })
        ));
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert_eq!(contents(dir.path()), ["out.bin"]);
    }

    #[test]
    fn a_protected_destination_is_refused_before_the_move() {
        let dir = tempfile::tempdir().unwrap();
        let installation = dir.path().join("installation");
        std::fs::create_dir(&installation).unwrap();
        let dest = installation.join("out.bin");
        let protect = Protected::from_roots(vec![installation.clone()]);
        let result = save_stream_guarded(
            &dest,
            Overwrite::Refuse,
            None,
            Some(&protect),
            &no_progress,
            |out| {
                out.write_all(b"payload").unwrap();
                Ok(7)
            },
        );
        assert!(matches!(result, Err(ExportError::Refused(_))), "{result:?}");
        assert!(!dest.exists());
        assert!(
            contents(&installation).is_empty(),
            "{:?}",
            contents(&installation)
        );
    }

    #[test]
    fn a_seekable_producer_can_patch_its_own_header() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.wav");
        let written = save_stream_seekable(
            &dest,
            Overwrite::Refuse,
            Some(12),
            None,
            &no_progress,
            |file| {
                use std::io::{Seek, SeekFrom};
                file.write_all(&[0u8; 12]).unwrap();
                file.seek(SeekFrom::Start(0)).unwrap();
                file.write_all(b"RIFF").unwrap();
                Ok(12)
            },
        )
        .unwrap();
        assert_eq!(written, 12);
        let contents = std::fs::read(&dest).unwrap();
        assert_eq!(&contents[..4], b"RIFF");
        assert_eq!(contents.len(), 12);
    }

    #[test]
    fn a_failing_seekable_producer_leaves_no_final_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.wav");
        let result = save_stream_seekable(
            &dest,
            Overwrite::Replace,
            None,
            None,
            &no_progress,
            |file| {
                file.write_all(b"partial").unwrap();
                Err(ExportError::Read(
                    "the stream cannot be decoded".to_string(),
                ))
            },
        );
        assert!(matches!(result, Err(ExportError::Read(_))), "{result:?}");
        assert!(!dest.exists());
        assert!(
            contents(dir.path()).is_empty(),
            "{:?}",
            contents(dir.path())
        );
    }
}
