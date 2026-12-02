//! The name mappings the application carries.
//!
//! One LUT per hashing algorithm is embedded in the binary. A file with the
//! same name beside the executable is read as well and merged after the
//! embedded records, so a newer table can be dropped in without rebuilding.
//! Nothing is read from beside an archive: the file there is a
//! `<archive>.names.txt` table of candidate paths.
//!
//! The files are named for their algorithm, not for an archive format. Two
//! namespaces share a file only when they share a hash function, because the
//! function is what decides whether a text reproduces a key.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::Class;
use super::lut::{Lut, LutError};
use super::table::{IndexedTable, StringTable};

const HASH64_FILE: &str = Class::Hash64.lut_file();
const KEY32_FILE: &str = Class::Key32.lut_file();
const METADATA32_FILE: &str = Class::Metadata32.lut_file();

/// The file names the application reads beside the executable.
pub const FILES: [&str; 3] = [HASH64_FILE, KEY32_FILE, METADATA32_FILE];

const EMBEDDED: [(&str, &[u8]); 3] = [
    (
        HASH64_FILE,
        include_bytes!("../../../data/murmur3-x64-128.lut"),
    ),
    (KEY32_FILE, include_bytes!("../../../data/joaat.lut")),
    (
        METADATA32_FILE,
        include_bytes!("../../../data/joaat-case-sensitive.lut"),
    ),
];

/// The LUTs embedded in the binary, with their file names and bytes. No file
/// beside the executable is read.
pub fn embedded() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    EMBEDDED.into_iter()
}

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
    pub fn load(dir: Option<&Path>) -> Self {
        let mut table = StringTable::default();
        let mut sources = Vec::new();
        for (file, bytes) in EMBEDDED {
            Self::add(&mut table, &mut sources, file, None, Lut::parse(bytes));
        }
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
        SHARED.get_or_init(Self::beside_executable)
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

/// The directory of the running executable, the one searched for LUT files.
pub fn executable_dir() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.to_path_buf())
}

#[cfg(test)]
mod tests;
