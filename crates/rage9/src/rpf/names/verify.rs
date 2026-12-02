//! Whether a text reproduces a declared key.
//!
//! This is the one rule a reader and the built-in table generator share. A
//! name is evidence that a stored key has a preimage, never that the archive
//! gave the entry that name.

use super::{Key, hash64, joaat};

/// Whether the engine's hashes of the name, or of its stem, reproduce the
/// declared key. This proves the name is a preimage, not that the archive
/// named the entry.
pub(crate) fn verifies(name: &str, declared: Key) -> bool {
    let bytes = name.as_bytes();
    // A document identifier is hashed exactly as written, with no stem rule.
    if let Key::Metadata32(key) = declared {
        return crate::schema::identifier_hash(bytes) == key;
    }
    let stem = match bytes.iter().rposition(|&byte| byte == b'.') {
        Some(dot) => &bytes[..dot],
        None => bytes,
    };
    [bytes, stem].into_iter().any(|candidate| match declared {
        Key::Hash64(hash) => hash64(candidate) == hash,
        Key::Key32(key) => joaat(candidate) == key,
        Key::Metadata32(_) => false,
    })
}
