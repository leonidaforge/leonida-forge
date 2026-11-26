//! Leonida Forge LUT: a versioned, namespace-specific text file of
//! hash-to-name mappings and of discovered keys that have no name yet.
//!
//! The first records are declarations:
//!
//! ```text
//! # leonida-forge-lut: 1
//! # namespace: hash64
//! ```
//!
//! Version 1 writes `HASH<TAB>NAME` for every record. Version 2, written only
//! when at least one key has no name, adds `HASH` records without a name. The
//! reader accepts both, so a version 1 file stays readable.
//!
//! Hashes use a `0x` prefix, exactly 16 digits for `hash64` and exactly 8 for
//! `key32`, and are written in uppercase. Names are UTF-8 display strings
//! without control characters and keep their internal spaces. Records are
//! sorted by hash and then name, so serialization is deterministic. Exact
//! duplicates are dropped; different names for one hash are kept as separate
//! candidates. An unnamed key is retained even when no name was found, so the
//! LUT holds the complete discovered key set.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use super::resolve::verifies;
use super::table::{MAX_ENTRIES, MAX_LINE, checked_name};
use super::{Class, Key};

/// The format version written when every record has a name.
pub const VERSION: u32 = 1;
/// The format version written when at least one record is an unnamed key.
pub const VERSION_UNNAMED: u32 = 2;
/// Larger LUT files are rejected. The limit was 16 MiB before the LUT carried
/// the complete key set.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Unnamed keys one LUT may hold.
pub const MAX_UNNAMED: usize = 4 << 20;

const VERSION_MARKER: &str = "# leonida-forge-lut:";
const NAMESPACE_MARKER: &str = "# namespace:";

#[derive(Debug)]
pub enum LutError {
    Io(io::Error),
    TooLarge { len: u64, limit: u64 },
    Invalid { line: usize, message: String },
}

impl fmt::Display for LutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LutError::Io(err) => err.fmt(f),
            LutError::TooLarge { len, limit } => write!(
                f,
                "the LUT is {len} bytes, larger than the {limit}-byte limit"
            ),
            LutError::Invalid { line, message } => write!(f, "line {line}: {message}"),
        }
    }
}

impl std::error::Error for LutError {}

impl From<io::Error> for LutError {
    fn from(err: io::Error) -> Self {
        LutError::Io(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LutEntry {
    pub hash: Key,
    pub name: String,
    /// Whether hashing the name or its stem reproduces `hash`.
    pub verified: bool,
}

/// One namespace and its mappings, in canonical order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lut {
    namespace: Class,
    entries: Vec<LutEntry>,
    /// Keys with no name, in ascending order.
    unnamed: Vec<Key>,
    duplicates: usize,
}

impl Lut {
    /// Reads a LUT. Oversized files, malformed records and missing or
    /// conflicting declarations are errors.
    pub fn read(path: &Path) -> Result<Self, LutError> {
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(LutError::TooLarge {
                len: bytes.len() as u64,
                limit: MAX_BYTES,
            });
        }
        Self::parse(&bytes)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, LutError> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let mut version = None;
        let mut namespace = None;
        let mut entries = Vec::new();
        let mut unnamed = Vec::new();
        let mut unnamed_seen = HashSet::new();
        let mut seen = HashSet::new();
        let mut duplicates = 0;
        for (number, raw) in bytes.split(|&byte| byte == b'\n').enumerate() {
            let line_number = number + 1;
            let line = raw.strip_suffix(b"\r").unwrap_or(raw);
            let text = std::str::from_utf8(line).map_err(|_| invalid(line_number, "not UTF-8"))?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix(VERSION_MARKER) {
                let declared: u32 = rest
                    .trim()
                    .parse()
                    .map_err(|_| invalid(line_number, "the format version is not a number"))?;
                if !matches!(declared, VERSION | VERSION_UNNAMED) {
                    return Err(invalid(
                        line_number,
                        &format!(
                            "unsupported format version {declared}; expected {VERSION} or {VERSION_UNNAMED}"
                        ),
                    ));
                }
                version = Some(declared);
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix(NAMESPACE_MARKER) {
                let declared = Class::parse_namespace(rest.trim())
                    .ok_or_else(|| invalid(line_number, "the namespace is not hash64 or key32"))?;
                match namespace {
                    Some(previous) if previous != declared => {
                        return Err(invalid(line_number, "the namespace is declared twice"));
                    }
                    _ => namespace = Some(declared),
                }
                continue;
            }
            if trimmed.starts_with('#') {
                continue;
            }
            let namespace = namespace
                .ok_or_else(|| invalid(line_number, "a record appears before the namespace"))?;
            let declared_version = version.ok_or_else(|| {
                invalid(line_number, "a record appears before the format version")
            })?;
            if line.len() > MAX_LINE {
                return Err(invalid(line_number, "the line is too long"));
            }
            let Some((hash, name)) = text.split_once('\t') else {
                if declared_version < VERSION_UNNAMED {
                    return Err(invalid(line_number, "the record has no tab"));
                }
                let hash = parse_hash(text.trim(), namespace, line_number)?;
                if unnamed.len() >= MAX_UNNAMED {
                    return Err(invalid(
                        line_number,
                        &format!("more than {MAX_UNNAMED} unnamed keys"),
                    ));
                }
                if !unnamed_seen.insert(hash) {
                    duplicates += 1;
                    continue;
                }
                unnamed.push(hash);
                continue;
            };
            if name.contains('\t') {
                return Err(invalid(line_number, "the name contains a tab"));
            }
            let hash = parse_hash(hash.trim(), namespace, line_number)?;
            let name = checked_name(name)
                .ok_or_else(|| invalid(line_number, "the name is empty or contains controls"))?;
            let entry = LutEntry {
                verified: verifies(&name, hash),
                hash,
                name,
            };
            if !seen.insert(entry.clone()) {
                duplicates += 1;
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                return Err(invalid(
                    line_number,
                    &format!("more than {MAX_ENTRIES} entries"),
                ));
            }
            entries.push(entry);
        }
        let version = version.ok_or_else(|| invalid(0, "the format version is missing"))?;
        if !matches!(version, VERSION | VERSION_UNNAMED) {
            return Err(invalid(0, "unsupported format version"));
        }
        let namespace = namespace.ok_or_else(|| invalid(0, "the namespace is missing"))?;
        entries.sort_by(|a, b| {
            a.hash
                .value()
                .cmp(&b.hash.value())
                .then_with(|| a.name.cmp(&b.name))
        });
        unnamed.sort_by_key(|key| key.value());
        Ok(Self {
            namespace,
            entries,
            unnamed,
            duplicates,
        })
    }

    /// Builds a canonical LUT from mappings. Every key must belong to
    /// `namespace`; names are validated and exact duplicates are dropped.
    pub fn new(
        namespace: Class,
        mappings: impl IntoIterator<Item = (Key, String)>,
    ) -> Result<Self, LutError> {
        Self::with_unnamed(namespace, mappings, [])
    }

    /// [`Lut::new`] plus keys that have no name. A key that also carries a
    /// name is written once, as the named record.
    pub fn with_unnamed(
        namespace: Class,
        mappings: impl IntoIterator<Item = (Key, String)>,
        unnamed: impl IntoIterator<Item = Key>,
    ) -> Result<Self, LutError> {
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        let mut duplicates = 0;
        for (hash, name) in mappings {
            if hash.class() != namespace {
                return Err(invalid(
                    0,
                    &format!(
                        "{} is not a {} key",
                        hash.canonical(),
                        namespace.namespace()
                    ),
                ));
            }
            let name = checked_name(&name)
                .ok_or_else(|| invalid(0, "a name is empty or contains controls"))?;
            let entry = LutEntry {
                verified: verifies(&name, hash),
                hash,
                name,
            };
            if !seen.insert(entry.clone()) {
                duplicates += 1;
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                return Err(invalid(0, &format!("more than {MAX_ENTRIES} entries")));
            }
            entries.push(entry);
        }
        entries.sort_by(|a, b| {
            a.hash
                .value()
                .cmp(&b.hash.value())
                .then_with(|| a.name.cmp(&b.name))
        });
        let named: HashSet<Key> = entries.iter().map(|entry| entry.hash).collect();
        let mut keys = Vec::new();
        let mut key_seen = HashSet::new();
        for key in unnamed {
            if key.class() != namespace {
                return Err(invalid(
                    0,
                    &format!("{} is not a {} key", key.canonical(), namespace.namespace()),
                ));
            }
            if named.contains(&key) || !key_seen.insert(key) {
                continue;
            }
            if keys.len() >= MAX_UNNAMED {
                return Err(invalid(0, &format!("more than {MAX_UNNAMED} unnamed keys")));
            }
            keys.push(key);
        }
        keys.sort_by_key(|key| key.value());
        Ok(Self {
            namespace,
            entries,
            unnamed: keys,
            duplicates,
        })
    }

    pub fn namespace(&self) -> Class {
        self.namespace
    }

    pub fn entries(&self) -> &[LutEntry] {
        &self.entries
    }

    /// Keys discovered without a name, in ascending order.
    pub fn unnamed(&self) -> &[Key] {
        &self.unnamed
    }

    pub fn duplicates(&self) -> usize {
        self.duplicates
    }

    pub fn verified(&self) -> usize {
        self.entries.iter().filter(|entry| entry.verified).count()
    }

    /// Every key the LUT holds, named or not.
    pub fn keys(&self) -> usize {
        let named: HashSet<u64> = self
            .entries
            .iter()
            .map(|entry| entry.hash.value())
            .collect();
        named.len() + self.unnamed.len()
    }

    /// Canonical text: declarations, a blank line, then sorted records.
    pub fn to_text(&self) -> String {
        let version = if self.unnamed.is_empty() {
            VERSION
        } else {
            VERSION_UNNAMED
        };
        let mut text = format!(
            "{VERSION_MARKER} {version}\n{NAMESPACE_MARKER} {}\n\n",
            self.namespace.namespace()
        );
        let mut named = self.entries.iter().peekable();
        let mut unnamed = self.unnamed.iter().peekable();
        loop {
            match (named.peek(), unnamed.peek()) {
                (Some(entry), Some(key)) if key.value() < entry.hash.value() => {
                    text.push_str(&key.canonical());
                    text.push('\n');
                    unnamed.next();
                }
                (Some(entry), _) => {
                    text.push_str(&entry.hash.canonical());
                    text.push('\t');
                    text.push_str(&entry.name);
                    text.push('\n');
                    named.next();
                }
                (None, Some(key)) => {
                    text.push_str(&key.canonical());
                    text.push('\n');
                    unnamed.next();
                }
                (None, None) => break,
            }
        }
        text
    }
}

fn parse_hash(text: &str, namespace: Class, line: usize) -> Result<Key, LutError> {
    let hex = text
        .strip_prefix("0x")
        .ok_or_else(|| invalid(line, "the hash has no 0x prefix"))?;
    let width = namespace.width();
    if hex.len() != width {
        return Err(invalid(
            line,
            &format!(
                "a {} hash needs exactly {width} hexadecimal digits",
                namespace.namespace()
            ),
        ));
    }
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid(line, "the hash is not hexadecimal"));
    }
    let value = u64::from_str_radix(hex, 16).map_err(|_| invalid(line, "the hash is invalid"))?;
    Ok(match namespace {
        Class::Hash64 => Key::Hash64(value),
        Class::Key32 => Key::Key32(value as u32),
    })
}

fn invalid(line: usize, message: &str) -> LutError {
    LutError::Invalid {
        line,
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests;
