//! The global duplicate table that maps streaming keys to their stored key.
//!
//! A drawable's texture name record can carry a key that no `.ttpf` store
//! indexes. `textures.rpf!ttdb/globalduplicates.ztdup` maps those keys to the
//! key of the stored descriptor that holds the same texture. Each entry is two
//! little-endian 8-byte keys; the first is the referenced key and the second
//! is the stored key.
//!
//! The framing is `EDUP`, a `u32` entry count, that many 16-byte entries and a
//! length-delimited trailing blob this crate does not read. Parsing is bounded
//! by [`MAX_ENTRIES`] so a damaged file cannot allocate without limit.

use std::collections::{HashMap, HashSet};

use crate::Error;

/// The largest entry count accepted. The shipped table holds 17,431 entries,
/// so the bound is a damage guard, not a capacity target.
pub const MAX_ENTRIES: u32 = 4_000_000;

const MAGIC: [u8; 4] = *b"EDUP";
const HEADER_LEN: usize = 8;
const ENTRY_LEN: usize = 16;

/// Referenced key to stored key, as declared by the duplicate table.
///
/// A key the table declares twice with different targets is left untranslated
/// and counted in [`DuplicateTable::conflicts`]: two stored textures cannot
/// both be the one a reference means.
#[derive(Debug, Default, Clone)]
pub struct DuplicateTable {
    by_key: HashMap<u64, u64>,
    conflicts: HashSet<u64>,
}

impl DuplicateTable {
    /// Parses a duplicate table. The trailing blob is skipped, because its
    /// content is not established and no caller needs it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < HEADER_LEN {
            return Err(Error::Invalid(
                "the duplicate table is shorter than its header".into(),
            ));
        }
        if bytes[..4] != MAGIC {
            return Err(Error::Invalid(
                "the duplicate table does not start with EDUP".into(),
            ));
        }
        let count = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if count > MAX_ENTRIES {
            return Err(Error::Invalid(format!(
                "the duplicate table declares {count} entries, over the {MAX_ENTRIES} entry bound"
            )));
        }
        let entries_len = usize::try_from(count)
            .ok()
            .and_then(|count| count.checked_mul(ENTRY_LEN))
            .ok_or_else(|| Error::Invalid("the duplicate entry count overflows".into()))?;
        let blob_len_at = HEADER_LEN
            .checked_add(entries_len)
            .ok_or_else(|| Error::Invalid("the duplicate entry count overflows".into()))?;
        let blob_len_end = blob_len_at
            .checked_add(4)
            .ok_or_else(|| Error::Invalid("the duplicate table length overflows".into()))?;
        if blob_len_end > bytes.len() {
            return Err(Error::Invalid(format!(
                "the duplicate table declares {count} entries, which do not fit in {} bytes",
                bytes.len()
            )));
        }
        let blob_len = u32::from_le_bytes([
            bytes[blob_len_at],
            bytes[blob_len_at + 1],
            bytes[blob_len_at + 2],
            bytes[blob_len_at + 3],
        ]);
        let expected = usize::try_from(blob_len)
            .ok()
            .and_then(|blob_len| blob_len_end.checked_add(blob_len))
            .ok_or_else(|| Error::Invalid("the duplicate blob length overflows".into()))?;
        if expected != bytes.len() {
            return Err(Error::Invalid(format!(
                "the duplicate table declares {expected} bytes but holds {}",
                bytes.len()
            )));
        }
        let mut by_key = HashMap::with_capacity(usize::try_from(count).unwrap_or(0));
        let mut conflicts = HashSet::new();
        for index in 0..usize::try_from(count).unwrap_or(0) {
            let at = HEADER_LEN + index * ENTRY_LEN;
            let key = u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"));
            let stored =
                u64::from_le_bytes(bytes[at + 8..at + 16].try_into().expect("eight bytes"));
            if key == 0 || stored == 0 || key == stored {
                continue;
            }
            match by_key.get(&key) {
                Some(existing) if *existing == stored => {}
                Some(_) => {
                    by_key.remove(&key);
                    conflicts.insert(key);
                }
                None => {
                    if !conflicts.contains(&key) {
                        by_key.insert(key, stored);
                    }
                }
            }
        }
        Ok(Self { by_key, conflicts })
    }

    /// The stored key that `key` duplicates, when the table declares exactly
    /// one target for it. A key with conflicting declarations is not
    /// translated.
    pub fn find(&self, key: u64) -> Option<u64> {
        self.by_key.get(&key).copied()
    }

    /// How many keys the table declares with more than one target.
    pub fn conflicts(&self) -> usize {
        self.conflicts.len()
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    fn build(entries: &[(u64, u64)], blob: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (key, stored) in entries {
            bytes.extend_from_slice(&key.to_le_bytes());
            bytes.extend_from_slice(&stored.to_le_bytes());
        }
        bytes.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        bytes.extend_from_slice(blob);
        bytes
    }

    #[test]
    fn a_table_maps_each_referenced_key_to_its_stored_key() {
        let bytes = build(&[(0xAA, 0x01), (0xBB, 0x01), (0xCC, 0x02)], &[0; 32]);
        let table = DuplicateTable::from_bytes(&bytes).expect("valid table");
        assert_eq!(table.find(0xAA), Some(0x01));
        assert_eq!(table.find(0xBB), Some(0x01));
        assert_eq!(table.find(0xCC), Some(0x02));
        assert_eq!(table.find(0xDD), None);
        assert_eq!(table.len(), 3);
    }

    #[test]
    fn an_empty_table_is_valid_and_returns_nothing() {
        let bytes = build(&[], &[0; 16]);
        let table = DuplicateTable::from_bytes(&bytes).expect("valid table");
        assert!(table.is_empty());
        assert_eq!(table.find(0xAA), None);
    }

    #[test]
    fn self_mapping_and_zero_entries_are_ignored() {
        let bytes = build(&[(0xAA, 0xAA), (0, 0x01), (0xBB, 0)], &[]);
        let table = DuplicateTable::from_bytes(&bytes).expect("valid table");
        assert!(table.is_empty());
    }

    #[test]
    fn a_key_with_two_targets_is_not_translated() {
        let bytes = build(&[(0xAA, 0x01), (0xAA, 0x02), (0xBB, 0x03)], &[]);
        let table = DuplicateTable::from_bytes(&bytes).expect("valid table");
        assert_eq!(table.find(0xAA), None);
        assert_eq!(table.find(0xBB), Some(0x03));
        assert_eq!(table.conflicts(), 1);
    }

    #[test]
    fn a_repeated_identical_declaration_is_kept() {
        let bytes = build(&[(0xAA, 0x01), (0xAA, 0x01)], &[]);
        let table = DuplicateTable::from_bytes(&bytes).expect("valid table");
        assert_eq!(table.find(0xAA), Some(0x01));
        assert_eq!(table.conflicts(), 0);
    }

    #[test]
    fn a_target_is_not_followed_as_a_reference() {
        // The shipped table keeps the two key sets disjoint. A damaged one can
        // still declare a chain; one translation is the whole answer.
        let bytes = build(&[(0xAA, 0x01), (0x01, 0x02)], &[]);
        let table = DuplicateTable::from_bytes(&bytes).expect("valid table");
        assert_eq!(table.find(0xAA), Some(0x01));
        assert_eq!(table.find(0x01), Some(0x02));
    }

    #[test]
    fn a_truncated_entry_array_is_refused() {
        let mut bytes = build(&[(0xAA, 0x01)], &[]);
        bytes.truncate(bytes.len() - 8);
        assert!(matches!(
            DuplicateTable::from_bytes(&bytes),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn a_trailing_length_that_does_not_match_is_refused() {
        let mut bytes = build(&[(0xAA, 0x01)], &[0; 16]);
        bytes.push(0);
        assert!(matches!(
            DuplicateTable::from_bytes(&bytes),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn a_foreign_magic_is_refused() {
        let mut bytes = build(&[(0xAA, 0x01)], &[]);
        bytes[0] = b'X';
        assert!(matches!(
            DuplicateTable::from_bytes(&bytes),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn an_entry_count_over_the_bound_is_refused_without_allocating() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&(MAX_ENTRIES + 1).to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            DuplicateTable::from_bytes(&bytes),
            Err(Error::Invalid(_))
        ));
    }
}
