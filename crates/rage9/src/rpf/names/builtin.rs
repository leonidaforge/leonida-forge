//! The name mappings the application carries.
//!
//! The three canonical LUT files are parsed at build time and written to one
//! versioned binary artifact. The runtime reads that artifact instead of
//! parsing 73 MB of text on first use; the text files remain the source of
//! truth and are never generated. See [`super::builtin_format`] for the
//! layout.
//!
//! A LUT file with the same name beside the executable is read as well and
//! merged after the embedded records, so a newer table can be dropped in
//! without rebuilding. Nothing is read from beside an archive: the file there
//! is a `<archive>.names.txt` table of candidate paths.
//!
//! The files are named for their algorithm, not for an archive format. Two
//! namespaces share a file only when they share a hash function, because the
//! function is what decides whether a text reproduces a key.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::Class;
use super::builtin_format;
use super::lut::{Lut, LutError};
use super::table::{IndexedTable, StringTable};

/// The LUT files the application carries, in report order.
pub const FILES: [&str; 3] = [
    Class::Hash64.lut_file(),
    Class::Key32.lut_file(),
    Class::Metadata32.lut_file(),
];

/// The generated records, written by `build.rs` from [`FILES`].
const EMBEDDED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/builtin.lutbin"));

/// One LUT and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The file name. The embedded record and a file beside the executable
    /// share it.
    pub file: &'static str,
    /// The file the records were read from. `None` for the embedded record.
    pub path: Option<PathBuf>,
    /// Records in the file.
    pub entries: usize,
    /// Records whose name reproduces their key.
    pub verified: usize,
    /// Records the table kept. The rest were exact duplicates.
    pub added: usize,
    /// Why the file was not used.
    pub problem: Option<String>,
}

/// The embedded LUTs and the ones beside the executable, merged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Builtin {
    names: IndexedTable,
    sources: Vec<Source>,
}

impl Builtin {
    /// The embedded tables, then the files of the same names in `dir`.
    ///
    /// A malformed generated artifact panics. It is compiled into the
    /// executable, so it cannot be replaced at runtime; continuing with an
    /// empty table would hide a build defect and silently leave every name
    /// unresolved.
    pub fn load(dir: Option<&Path>) -> Self {
        let decoded = builtin_format::decode_table(EMBEDDED).unwrap_or_else(|err| {
            panic!("the built-in name table is not readable: {err}");
        });
        debug_assert_eq!(
            builtin_format::payload_hash(EMBEDDED),
            Some(builtin_format::hash_bytes(
                &EMBEDDED[builtin_format::HEADER_LEN..]
            )),
            "the built-in name table does not match its payload hash"
        );
        let mut table = decoded.table;
        let mut sources: Vec<Source> = decoded.sources.into_iter().map(Source::from_info).collect();
        if let Some(dir) = dir {
            for file in FILES {
                let path = dir.join(file);
                if path.is_file() {
                    Self::add(
                        &mut table,
                        &mut sources,
                        file,
                        Some(path.clone()),
                        Lut::read(&path),
                    );
                }
            }
        }
        Self {
            names: IndexedTable::new(table),
            sources,
        }
    }

    /// [`Builtin::load`] for the directory of the running executable.
    pub fn beside_executable() -> Self {
        Self::load(executable_dir().as_deref())
    }

    /// The tables beside the running executable, built once per process.
    ///
    /// The result is immutable, so one copy is shared by every archive read
    /// instead of rebuilding the million-entry table and its index for each
    /// caller. A caller that needs a different directory uses
    /// [`Builtin::load`].
    pub fn shared() -> &'static Builtin {
        static SHARED: OnceLock<Builtin> = OnceLock::new();
        SHARED.get_or_init(|| {
            let builtin = Self::beside_executable();
            #[cfg(debug_assertions)]
            if std::env::var_os("LF_TRACE_BUILTIN_LUT").is_some() {
                eprintln!("builtin-lut: initialized");
            }
            builtin
        })
    }

    pub fn table(&self) -> &StringTable {
        self.names.table()
    }

    /// The table's declared-key index, for resolving rows without scanning
    /// every name the application carries.
    pub fn indexed(&self) -> &IndexedTable {
        &self.names
    }

    /// Every LUT that was found, embedded first.
    pub fn sources(&self) -> &[Source] {
        &self.sources
    }

    /// The LUTs that could not be used.
    pub fn problems(&self) -> impl Iterator<Item = &Source> {
        self.sources
            .iter()
            .filter(|source| source.problem.is_some())
    }

    pub fn is_empty(&self) -> bool {
        self.table().entries().is_empty()
    }

    fn add(
        table: &mut StringTable,
        sources: &mut Vec<Source>,
        file: &'static str,
        path: Option<PathBuf>,
        lut: Result<Lut, LutError>,
    ) {
        let source = match lut {
            Ok(lut) => Source {
                file,
                path,
                entries: lut.records(),
                verified: lut.verified(),
                added: table.merge_lut(&lut),
                problem: None,
            },
            Err(err) => Source {
                file,
                path,
                entries: 0,
                verified: 0,
                added: 0,
                problem: Some(err.to_string()),
            },
        };
        sources.push(source);
    }
}

impl Source {
    /// The embedded source, from the facts the artifact stored.
    fn from_info(info: builtin_format::SourceInfo) -> Self {
        Self {
            file: FILES
                .get(info.file_index)
                .copied()
                .unwrap_or("unknown built-in table"),
            path: None,
            entries: info.entries,
            verified: info.verified,
            added: info.added,
            problem: None,
        }
    }
}

/// One canonical LUT, as the application carries it.
///
/// This rebuilds the parsed table for the `debug names audit` command. The
/// runtime resolves names from the merged table instead; it never rebuilds a
/// whole LUT.
pub fn bundled(file: &str) -> Result<Lut, String> {
    let index = FILES
        .iter()
        .position(|name| *name == file)
        .ok_or_else(|| format!("no bundled table named {file}"))?;
    builtin_format::decode_source(EMBEDDED, index).map_err(|err| err.to_string())
}

/// The directory of the running executable, the one searched for LUT files.
pub fn executable_dir() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.to_path_buf())
}

#[cfg(test)]
mod tests;
