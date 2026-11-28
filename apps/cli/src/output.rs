//! Shared output writer for the archive export commands.
//!
//! Both native entry extraction (`archive extract`) and scan-recovery export
//! (`archive recover`) stream their decoded bytes through a temporary file in
//! the destination directory and move it into place only once the whole
//! payload decoded. A failed or cancelled decode leaves no partial final file,
//! and an existing file is replaced only with `overwrite`.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

/// Caps the bytes written for one output, mirroring the desktop's per-file
/// read limit.
pub const MAX_OUTPUT: u64 = 512 * 1024 * 1024;
/// Decoded bytes copied per step by a pull-based producer.
pub const BUFFER: usize = 64 * 1024;

/// Streams a decoded payload into a temporary file in `output`'s directory and
/// moves it into place once `produce` returns. `produce` writes the whole
/// payload to the writer it is given and returns the number of bytes written.
///
/// The temporary file is removed on any early return, so a failed or cancelled
/// decode never leaves a partial final file. An existing file is replaced only
/// when `overwrite` is set; otherwise the move refuses to clobber it, and the
/// existing bytes are preserved on any decode or finalization failure.
pub fn write_file(
    output: &Path,
    overwrite: bool,
    produce: impl FnOnce(&mut dyn Write) -> Result<u64, String>,
) -> Result<u64, String> {
    if !overwrite && output.exists() {
        return Err(already_exists(output));
    }
    let dir = match output.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut temp = tempfile::NamedTempFile::new_in(&dir)
        .map_err(|err| format!("cannot create a temporary file in {}: {err}", dir.display()))?;

    let mut writer = BufWriter::new(temp.as_file_mut());
    let written = produce(&mut writer)?;
    writer
        .flush()
        .map_err(|err| format!("cannot write {}: {err}", output.display()))?;
    drop(writer);

    let persisted = if overwrite {
        temp.persist(output).map(|_| ())
    } else {
        temp.persist_noclobber(output).map(|_| ())
    };
    persisted.map_err(|err| {
        if !overwrite && err.error.kind() == std::io::ErrorKind::AlreadyExists {
            already_exists(output)
        } else {
            format!("cannot write {}: {}", output.display(), err.error)
        }
    })?;
    Ok(written)
}

/// Translates a write error from a producer into a message that names the
/// destination, for producers that write directly to the shared writer.
pub fn write_error(output: &Path, err: std::io::Error) -> String {
    format!("cannot write {}: {err}", output.display())
}

fn already_exists(output: &Path) -> String {
    format!(
        "{} already exists; pass --overwrite to replace it",
        output.display()
    )
}

/// Refuses an output that names one of the inputs, also when the two paths
/// differ but resolve to the same file. Symlinks and junctions are resolved
/// by canonicalizing the parent of an output that does not exist yet.
pub fn ensure_not_input(output: &Path, inputs: &[&Path]) -> Result<(), String> {
    let Some(target) = resolved(output) else {
        return Ok(());
    };
    for input in inputs {
        if resolved(input).is_some_and(|input| input == target) {
            return Err(format!(
                "{} is one of the inputs; the output must be a different file",
                output.display()
            ));
        }
    }
    Ok(())
}

/// The canonical form of `path`, resolving the nearest existing ancestor and
/// applying the part that does not exist yet. `None` when no ancestor can be
/// resolved.
///
/// A directory that is about to be created must be comparable with one that
/// exists: `canonicalize` fails on a missing path, so a caller that compares
/// before creating would otherwise miss every path it is about to write.
pub fn resolved(path: &Path) -> Option<PathBuf> {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(canonical) = current.canonicalize() {
            let mut resolved = canonical;
            for part in missing.iter().rev() {
                match part.to_str() {
                    Some(".") => {}
                    Some("..") => {
                        resolved.pop();
                    }
                    _ => resolved.push(part),
                }
            }
            return Some(resolved);
        }
        let name = current.file_name()?.to_os_string();
        missing.push(name);
        current = current.parent()?.to_path_buf();
    }
}

/// A destination tree an extraction writes into.
///
/// Every entry name comes from archive metadata, so it is treated as an
/// untrusted relative path: a component never becomes an absolute path, never
/// contains `..`, and never leaves `root` through a symbolic link or junction.
/// Two entries that would write the same file get a deterministic `~N`
/// suffix, in the order the entries were extracted.
pub struct Target {
    root: PathBuf,
    canonical_root: PathBuf,
    used: std::collections::HashMap<PathBuf, usize>,
}

impl Target {
    /// Creates `root` and resolves it, so containment can be checked against
    /// the real directory.
    pub fn new(root: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(root)
            .map_err(|err| format!("cannot create {}: {err}", root.display()))?;
        let canonical_root = root
            .canonicalize()
            .map_err(|err| format!("cannot resolve {}: {err}", root.display()))?;
        Ok(Self {
            root: root.to_path_buf(),
            canonical_root,
            used: std::collections::HashMap::new(),
        })
    }

    /// The file to write for one entry, whose `components` are its canonical
    /// path components after the root archive. Parent directories are created.
    pub fn path_for(&mut self, components: &[String], fallback: &str) -> Result<PathBuf, String> {
        let mut parts: Vec<String> = Vec::new();
        for component in components {
            for piece in component.split(['/', '\\']) {
                if piece.is_empty() || piece == "." {
                    continue;
                }
                parts.push(sanitize(piece));
            }
        }
        if parts.is_empty() {
            parts.push(sanitize(fallback));
        }
        let (file, parents) = parts.split_last().expect("at least one component");
        let mut path = self.root.clone();
        for parent in parents {
            path.push(parent);
        }
        self.create_contained(&path)?;
        let mut candidate = path.join(file);
        candidate = self.unique(candidate);
        if let Some(parent) = candidate.parent() {
            self.create_contained(parent)?;
        }
        Ok(candidate)
    }

    /// The directory that stands for one entered archive, whose `components`
    /// are its canonical path components after the root archive. Every
    /// component becomes a directory.
    pub fn directory_for(
        &mut self,
        components: &[String],
        fallback: &str,
    ) -> Result<PathBuf, String> {
        let mut parts: Vec<String> = Vec::new();
        for component in components {
            for piece in component.split(['/', '\\']) {
                if piece.is_empty() || piece == "." {
                    continue;
                }
                parts.push(sanitize(piece));
            }
        }
        if parts.is_empty() {
            parts.push(sanitize(fallback));
        }
        let mut path = self.root.clone();
        for part in parts {
            path.push(part);
        }
        self.create_contained(&path)?;
        Ok(path)
    }

    /// Creates `directory` and refuses it if it resolves outside the root.
    fn create_contained(&self, directory: &Path) -> Result<(), String> {
        std::fs::create_dir_all(directory)
            .map_err(|err| format!("cannot create {}: {err}", directory.display()))?;
        let canonical = directory
            .canonicalize()
            .map_err(|err| format!("cannot resolve {}: {err}", directory.display()))?;
        if !canonical.starts_with(&self.canonical_root) {
            return Err(format!(
                "{} resolves outside {}; refusing to write through it",
                directory.display(),
                self.root.display()
            ));
        }
        Ok(())
    }

    /// Adds a deterministic occurrence suffix when two entries write the same
    /// file name.
    fn unique(&mut self, path: PathBuf) -> PathBuf {
        let count = self
            .used
            .entry(path.clone())
            .and_modify(|count| *count += 1)
            .or_insert(1);
        if *count == 1 {
            return path;
        }
        let occurrence = *count;
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let extension = path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy()))
            .unwrap_or_default();
        let candidate = path.with_file_name(format!("{stem}~{occurrence}{extension}"));
        self.used.entry(candidate.clone()).or_insert(1);
        candidate
    }
}

/// Replaces everything an archive name must not contribute to a filesystem
/// path. The result is never empty, never `.` or `..`, and never a Windows
/// device name.
fn sanitize(component: &str) -> String {
    let trimmed = component.trim();
    let mut cleaned = String::with_capacity(trimmed.len());
    for character in trimmed.chars() {
        let invalid = character.is_control()
            || matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            );
        cleaned.push(if invalid { '_' } else { character });
    }
    let cleaned = cleaned.trim_end_matches(['.', ' ']).to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "_".to_string();
    }
    // A Windows device name is reserved with or without an extension.
    let stem = cleaned
        .split_once('.')
        .map_or(cleaned.as_str(), |(stem, _)| stem)
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    let cleaned = if reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    };
    // Windows path components are limited to 255 code units; keep a margin.
    const MAX: usize = 120;
    if cleaned.chars().count() <= MAX {
        cleaned
    } else {
        cleaned.chars().take(MAX).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_archive_name_cannot_escape_the_target() {
        assert_eq!(sanitize(".."), "_");
        assert_eq!(sanitize("../etc/passwd"), ".._etc_passwd");
        assert_eq!(sanitize("a\\b"), "a_b");
        assert_eq!(sanitize("C:evil"), "C_evil");
        assert_eq!(sanitize(""), "_");
        assert_eq!(sanitize("CON"), "_CON");
        assert_eq!(sanitize("lpt1.txt"), "_lpt1.txt");
        assert_eq!(sanitize("name. "), "name");
    }

    #[test]
    fn colliding_names_get_a_deterministic_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let mut target = Target::new(dir.path()).unwrap();
        let first = target
            .path_for(&["a".to_string(), "x.bin".to_string()], "x")
            .unwrap();
        let second = target
            .path_for(&["a".to_string(), "x.bin".to_string()], "x")
            .unwrap();
        assert_eq!(first, dir.path().join("a").join("x.bin"));
        assert_eq!(second, dir.path().join("a").join("x~2.bin"));
        assert!(first.parent().unwrap().is_dir());
    }

    #[test]
    fn an_empty_selection_still_gets_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut target = Target::new(dir.path()).unwrap();
        let path = target.path_for(&[], "entry").unwrap();
        assert_eq!(path, dir.path().join("entry"));
    }
}
