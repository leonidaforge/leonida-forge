use std::path::Path;

use lforge_core::access::{Archive, ArchiveEntry};
use lforge_core::resource::ResourcePath;
use sha2::{Digest, Sha256};

/// The build and archive root a result belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldBuildId {
    /// `sha256` of the executable, lowercase hexadecimal.
    pub executable_sha256: String,
    /// The root archive file name, never a directory path.
    pub archive_root: String,
}

impl WorldBuildId {
    pub fn new(executable: &Path, archive_root: &Path) -> std::io::Result<Self> {
        let bytes = std::fs::read(executable)?;
        let digest = Sha256::digest(&bytes);
        Ok(Self {
            executable_sha256: format!("{digest:x}"),
            archive_root: archive_root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "archive".to_string()),
        })
    }
}

/// A stored resource identity.
///
/// The path is canonical and relative to the root archive. The row is the
/// native table-of-contents selection and is diagnostic; the stored keys are
/// the namespace identity when the row has them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceId {
    pub path: ResourcePath,
    pub row: u32,
    pub key32: Option<u32>,
    pub key64: Option<u64>,
    pub type_id: Option<u8>,
}

impl ResourceId {
    pub fn from_entry(archive: &Archive, entry: &ArchiveEntry) -> Self {
        let (key32, key64) = match entry.key {
            Some(lforge_rage9::rpf::names::Key::Key32(value)) => (Some(value), None),
            Some(lforge_rage9::rpf::names::Key::Hash64(value)) => (None, Some(value)),
            Some(lforge_rage9::rpf::names::Key::Metadata32(value)) => (Some(value), None),
            None => (None, None),
        };
        Self {
            path: archive.entry_path(entry),
            row: entry.row.unwrap_or(0),
            key32,
            key64,
            type_id: entry.type_id,
        }
    }

    pub fn identity(&self) -> String {
        match self.type_id {
            Some(type_id) => format!("{}|type:{type_id}", self.path.identity()),
            None => self.path.identity(),
        }
    }

    pub fn display(&self) -> String {
        self.path.display()
    }
}
