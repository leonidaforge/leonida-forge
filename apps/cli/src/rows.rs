//! Native RPF9 row identity.
//!
//! [`Listing`] opens an archive's own table of contents, applies the built-in
//! LUTs and an optional local name table, and gives every row one canonical
//! identity. The diagnostic commands use it to name the archive an `--enter`
//! selector reached. The public archive commands build their records from the
//! shared access API instead.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use lforge_core::resource::{self, EntryId};
use lforge_rage9::rpf::metadata::Entry;
use lforge_rage9::rpf::metadata::transform::{Algorithm, CipherDescriptor};
use lforge_rage9::rpf::names::{Key, MountPrefix, Resolver, RowNames, Types};
use serde_json::{Value, json};

use crate::native::{self, Alternates, Authentication, Opened};

const MAX_METADATA: u64 = 256 * 1024 * 1024;

/// One opened archive with the name tables applied to its rows.
pub struct Listing {
    /// The file on disk the bytes come from.
    archive: PathBuf,
    opened: Opened,
    /// The canonical identity of every row, in row order.
    entry_ids: Vec<EntryId>,
    entries: Vec<Entry>,
    #[allow(dead_code)]
    types: Types,
    #[allow(dead_code)]
    resolved: Vec<RowNames>,
}

impl Listing {
    /// Opens `path`, authenticating processed metadata with `executable`, and
    /// resolves its rows with the local tables and the built-in LUTs.
    pub fn open(
        path: &Path,
        executable: Option<&Path>,
        name_files: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let opened = native::open_metadata_cancellable(path, MAX_METADATA, executable, cancel)?;
        let tables = native::load_name_tables(path, name_files)?;
        let types = Types::default();
        let entries: Vec<Entry> = opened.metadata.entries().collect();
        let resolved = Resolver::new(&tables.table, &types, MountPrefix::EMPTY).resolve(&entries);
        let by_row: std::collections::HashMap<u32, usize> = resolved
            .rows
            .iter()
            .enumerate()
            .map(|(position, row)| (row.row, position))
            .collect();
        // One canonical identity per row, shared by every record and message.
        let mut entry_ids: Vec<EntryId> = entries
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
        resource::assign_occurrences(&mut entry_ids);
        Ok(Self {
            archive: path.to_path_buf(),
            opened,
            entry_ids,
            entries,
            types,
            resolved: resolved.rows,
        })
    }

    /// The canonical identity of the row at `position`, for a caller that
    /// enters one of its entries as another archive.
    pub fn entry_id(&self, position: usize) -> Option<&EntryId> {
        self.entry_ids.get(position)
    }

    /// The alternate read sources of this archive.
    pub fn alternates(&self) -> Alternates {
        Alternates::resolve(&self.archive, &self.opened.metadata)
    }

    /// The opened archive, its authentication and its source.
    pub fn opened(&self) -> &Opened {
        &self.opened
    }

    /// The rows, in row order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
}

/// How a file on disk is named in output: its own file name, so every command
/// and the desktop agree about the file a resource was read from.
pub(crate) fn table_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// The descriptor the engine would use for a row's payload transform.
pub(crate) fn cipher_json(cipher: &CipherDescriptor) -> Value {
    match Algorithm::of(cipher.kind) {
        Ok(algorithm) => json!({
            "type": cipher.kind,
            "algorithm": format!("{:#x}", algorithm.id()),
            "key_id": format!("0x{:08X}", cipher.key_id),
            "parameter": cipher.parameter.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
            "supported": matches!(algorithm, Algorithm::Untraced(0x11)),
        }),
        Err(reason) => json!({ "type": cipher.kind, "malformed": reason.to_string() }),
    }
}

pub fn authentication_json(authentication: &Authentication) -> Value {
    match authentication {
        Authentication::NotApplicable => json!({ "status": authentication.status() }),
        Authentication::Authenticated(report) => json!({
            "status": "authenticated",
            "outcome": report.outcome.to_string(),
            "stage": report.stage,
            "signature": report.signature.to_string(),
            "archive_pass": report.archive_pass,
            "candidates": report.candidates,
            "selected_candidate": report.selected_candidate,
        }),
    }
}

/// Parses `--hash` as `hash64` (16 digits) or `key32` (8 digits), with or
/// without `0x`.
pub fn parse_hash(text: &str) -> Result<Key, String> {
    let hex = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("'{text}' is not a hexadecimal key"));
    }
    let value = u64::from_str_radix(hex, 16).map_err(|_| format!("'{text}' is not a key"))?;
    match hex.len() {
        16 => Ok(Key::Hash64(value)),
        8 => Ok(Key::Key32(value as u32)),
        _ => Err(format!(
            "'{text}' must have 16 hexadecimal digits for hash64 or 8 for key32"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_cipher_descriptors_report_type_algorithm_key_and_parameter() {
        let descriptor = CipherDescriptor {
            key_id: 0x1000_002E,
            kind: 0x11,
            parameter: [0xAB; 16],
        };
        let value = cipher_json(&descriptor);
        assert_eq!(value["type"], 0x11);
        assert_eq!(value["algorithm"], "0x11");
        assert_eq!(value["key_id"], "0x1000002E");
        assert_eq!(value["parameter"], "abababababababababababababababab");
        assert_eq!(value["supported"], true);

        let cbc = CipherDescriptor {
            kind: 16,
            ..descriptor
        };
        assert_eq!(cipher_json(&cbc)["algorithm"], "0x10");

        let invalid = CipherDescriptor {
            kind: 13,
            ..descriptor
        };
        let value = cipher_json(&invalid);
        assert_eq!(value["type"], 13);
        assert!(value["malformed"].is_string());
        assert!(value.get("algorithm").is_none());
    }

    #[test]
    fn parses_both_hash_widths_exactly() {
        assert_eq!(parse_hash("0x000000000000ABCD"), Ok(Key::Hash64(0xABCD)));
        assert_eq!(parse_hash("0000ABCD"), Ok(Key::Key32(0xABCD)));
        assert!(parse_hash("0x1").is_err());
        assert!(parse_hash("0x00000000000000001").is_err());
        assert!(parse_hash("0x00000000000000ZZ").is_err());
    }
}
