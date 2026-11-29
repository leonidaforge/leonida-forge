//! The hash domains this build keeps apart.
//!
//! A 32-bit word in a metadata document is not the same kind of value as a
//! 32-bit word in an archive row. The archive's 32-bit column is a *folded*
//! Jenkins one-at-a-time hash of an entry path; a metadata schema identifier
//! is the *case-sensitive* hash of the identifier as the game wrote it. The two
//! never agree by accident on a shared spelling: the path domain maps
//! `Position` and `position` to one value, the metadata domain does not.
//!
//! Every caller that hashes a name MUST say which domain it is hashing for.
//! Nothing in this module guesses a domain from a value's width.

use crate::rpf::names::{hash64, joaat};

/// What a stored hash is the hash of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Domain {
    /// A metadata schema identifier: structure, field, enumeration and member
    /// names in a `PSIN` or `0DRP` document. Case-sensitive Jenkins
    /// one-at-a-time over the bytes as written.
    MetadataIdentifier,
    /// The RPF9 64-bit entry name column.
    ResourcePathHash64,
    /// The RPF9 32-bit entry name column.
    ResourcePathKey32,
}

impl Domain {
    /// Every domain, in report order.
    pub const ALL: [Domain; 3] = [
        Domain::MetadataIdentifier,
        Domain::ResourcePathHash64,
        Domain::ResourcePathKey32,
    ];

    /// The name a file, a report and a CLI flag uses for this domain.
    pub fn name(self) -> &'static str {
        match self {
            Domain::MetadataIdentifier => "metadata32",
            Domain::ResourcePathHash64 => "hash64",
            Domain::ResourcePathKey32 => "key32",
        }
    }

    /// The number of hexadecimal digits a canonical hash of this domain uses.
    pub fn width(self) -> usize {
        match self {
            Domain::MetadataIdentifier | Domain::ResourcePathKey32 => 8,
            Domain::ResourcePathHash64 => 16,
        }
    }

    /// Whether the domain folds ASCII case before hashing.
    pub fn folds_case(self) -> bool {
        self != Domain::MetadataIdentifier
    }

    /// Hashes `text` the way this domain does. The value is returned widened,
    /// so a 32-bit domain never spills into the upper half.
    pub fn hash(self, text: &[u8]) -> u64 {
        match self {
            Domain::MetadataIdentifier => u64::from(identifier_hash(text)),
            Domain::ResourcePathHash64 => hash64(text),
            Domain::ResourcePathKey32 => u64::from(joaat(text)),
        }
    }
}

/// The hash a metadata schema stores for an identifier: Jenkins one-at-a-time
/// over the bytes as written, stopping at a NUL.
///
/// This is deliberately not [`crate::rpf::names::joaat`]. That hash folds ASCII
/// upper case to lower case and `\` to `/` because archive paths are matched
/// case-insensitively; a schema name is not. Verified against decoded
/// documents: `Key` is `0x6098A50E`, `Item` is `0x063FA3F2`, `Position` is
/// `0x0C928991`, `Flags` is `0x4B621302` and `CMloRoomDef` is `0x0B1811F1`.
pub fn identifier_hash(name: &[u8]) -> u32 {
    let mut hash = 0u32;
    for &byte in name {
        if byte == 0 {
            break;
        }
        hash = hash.wrapping_add(u32::from(byte));
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash.wrapping_add(hash << 15)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vectors the PSIN investigation established on decoded documents.
    const VERIFIED: [(&str, u32); 5] = [
        ("Key", 0x6098_a50e),
        ("Item", 0x063f_a3f2),
        ("Position", 0x0c92_8991),
        ("Flags", 0x4b62_1302),
        ("CMloRoomDef", 0x0b18_11f1),
    ];

    #[test]
    fn the_verified_metadata_vectors_hold() {
        for (name, value) in VERIFIED {
            assert_eq!(identifier_hash(name.as_bytes()), value, "{name}");
        }
    }

    #[test]
    fn the_metadata_domain_is_case_sensitive() {
        assert_ne!(identifier_hash(b"Position"), identifier_hash(b"position"));
        assert_ne!(identifier_hash(b"Key"), identifier_hash(b"key"));
        // The resource path hash folds both spellings onto one value.
        assert_eq!(
            Domain::ResourcePathKey32.hash(b"Position"),
            Domain::ResourcePathKey32.hash(b"position")
        );
    }

    #[test]
    fn a_resource_path_and_a_metadata_identifier_never_share_a_domain() {
        // The same spelling hashes to different values, and the two domains
        // keep the width each one has.
        let position = "Position";
        let metadata = Domain::MetadataIdentifier.hash(position.as_bytes());
        let path = Domain::ResourcePathKey32.hash(position.as_bytes());
        assert_eq!(metadata, 0x0c92_8991);
        assert_ne!(metadata, path);
        assert_eq!(Domain::MetadataIdentifier.width(), 8);
        assert_eq!(Domain::ResourcePathHash64.width(), 16);
        assert!(!Domain::MetadataIdentifier.folds_case());
        assert!(Domain::ResourcePathKey32.folds_case());
    }

    #[test]
    fn the_metadata_hash_stops_at_a_nul() {
        assert_eq!(
            identifier_hash(b"Position\0tail"),
            identifier_hash(b"Position")
        );
    }
}
