//! Leonida Forge LUT: a versioned, namespace-specific text file of keys and
//! the text discovered for them.
//!
//! The first records are declarations:
//!
//! ```text
//! # leonida-forge-lut: 6
//! # namespace: hash64
//! ```
//!
//! A version 6 record has three fields and one meaning:
//!
//! ```text
//! 0x…<TAB>levels/props/a<TAB>filename
//! 0x…<TAB>Position<TAB>identifier
//! 0x…<TAB>unused text<TAB>text
//! 0x…<TAB><TAB>                        a key no known text reproduces
//! ```
//!
//! The use states what the text is for, and one text may serve more than one
//! purpose; the uses are then comma-separated in the fixed order `filename`,
//! `identifier`, `text`. A key nothing names keeps both trailing columns empty.
//! A reader asks for the use its context needs, so a dialogue line is never
//! taken for a file name.
//!
//! Versions 1 to 5 are still read. A version 1 to 4 name record is a file name;
//! a version 5 record states no use and reads as `unknown`, which a lookup
//! accepts only as a fallback.
//!
//! Hashes use a `0x` prefix, exactly 16 digits for `hash64` and exactly 8 for
//! `key32`, in uppercase. Texts are UTF-8 display strings without control
//! characters and keep their internal spaces. Records are sorted by hash, then
//! text. Exact duplicates are dropped; different text for one hash is kept as
//! separate candidates.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use super::resolve::verifies;
use super::table::{MAX_ENTRIES, MAX_LINE, checked_name};
use super::uses::Use;
use super::{Class, Key, hash64, joaat};

/// The format version written when every record is a filename name.
pub const VERSION: u32 = 1;
/// The format version written when at least one key has no text.
pub const VERSION_UNNAMED: u32 = 2;
/// The format version written when at least one record is a general string.
pub const VERSION_STRINGS: u32 = 3;
/// The format version written when at least one record states how its key was
/// established.
pub const VERSION_EVIDENCE: u32 = 4;
/// The format version that holds only `hash<TAB>text` records, where the text
/// itself reproduces the key. It carries no extension, no placeholder and no
/// evidence: a reader appends the extension its entry type establishes.
pub const VERSION_STEMS: u32 = 5;
/// The format version that adds the use column: `hash<TAB>text<TAB>use`.
///
/// The use states what the text is for — a file name, an identifier or a stored
/// value — so a reader can ask for the kind of string its context needs. It is
/// not a confidence or evidence field: a record either names something or does
/// not. A key with no text leaves both trailing columns empty, because a key
/// nothing names has no use either.
pub const VERSION_USES: u32 = 6;
/// Larger LUT files are rejected. The limit was 16 MiB before the LUT carried
/// the complete key set. A version 5 file holds one record per named key, so
/// the largest this installation has produced is 42 MB.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Unnamed keys one LUT may hold.
pub const MAX_UNNAMED: usize = 4 << 20;
/// General string records one LUT may hold.
pub const MAX_STRINGS: usize = 4 << 20;

const VERSION_MARKER: &str = "# leonida-forge-lut:";
const NAMESPACE_MARKER: &str = "# namespace:";
/// The only third field a version 3 record may carry.
const STRING_KIND: &str = "string";
/// The record kinds a version 4 field may carry.
const NAME_KIND: &str = "name";
const UNNAMED_KIND: &str = "unnamed";
/// The placeholder text of an unnamed version 4 record.
const NO_TEXT: &str = "*";

/// How the key of a record was established.
///
/// The distinction survives the LUT because a consumer cannot recover it: an
/// algorithmic match proves that a text reproduces a value, never that the
/// field the value came from is a hash of that text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Evidence(u8);

impl Evidence {
    /// The value was read from a stored field whose class the archive
    /// establishes, such as an RPF9 row of a known type.
    pub const STORED: Self = Self(1);
    /// The value was written as a hexadecimal literal in payload text.
    pub const LITERAL: Self = Self(2);
    /// The value was read from a field whose class the archive does not
    /// establish and is tested only by width.
    pub const CANDIDATE: Self = Self(4);
    /// The value came from a baseline LUT rather than from this run.
    pub const BASELINE: Self = Self(8);

    fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Union, so a key found in several kinds of evidence carries all of them.
    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn parse(token: &str) -> Option<Self> {
        match token {
            "stored" => Some(Self::STORED),
            "literal" => Some(Self::LITERAL),
            "candidate" => Some(Self::CANDIDATE),
            "baseline" => Some(Self::BASELINE),
            _ => None,
        }
    }

    /// The tokens in a fixed order, so two writers agree on the text.
    pub fn tokens(self) -> Vec<&'static str> {
        let mut tokens = Vec::new();
        for (flag, name) in [
            (Self::BASELINE, "baseline"),
            (Self::CANDIDATE, "candidate"),
            (Self::LITERAL, "literal"),
            (Self::STORED, "stored"),
        ] {
            if self.0 & flag.0 != 0 {
                tokens.push(name);
            }
        }
        tokens
    }

    fn from_field(field: &str, line: usize) -> Result<Self, LutError> {
        let mut evidence = Self(0);
        for token in field.split(',') {
            let parsed = Self::parse(token.trim())
                .ok_or_else(|| invalid(line, &format!("unknown evidence '{token}'")))?;
            evidence = evidence.union(parsed);
        }
        if evidence.is_empty() {
            return Err(invalid(line, "the evidence field is empty"));
        }
        Ok(evidence)
    }

    fn to_field(self) -> String {
        self.tokens().join(",")
    }
}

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

/// Whether the text itself, without stripping anything, reproduces the key.
///
/// A version 5 record must satisfy this. The extension is not part of the
/// text, so a reader supplies it from the entry type; a text that needs its
/// stem hashed would leave the reader unable to tell the two apart.
pub fn reproduces(text: &str, key: Key) -> bool {
    match key {
        Key::Hash64(hash) => hash64(text.as_bytes()) == hash,
        Key::Key32(value) => joaat(text.as_bytes()) == value,
        Key::Metadata32(value) => crate::schema::identifier_hash(text.as_bytes()) == value,
    }
}

/// Whether a version 6 record with this text and use fits the line a reader
/// will accept: the hash, two tabs and the use field take the rest of it.
fn fits_record_line(namespace: Class, text: &str, uses: Use) -> bool {
    let hash = 2 + namespace.width();
    2 + hash + text.len() + uses.to_field().len() <= MAX_LINE
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LutEntry {
    pub hash: Key,
    pub name: String,
    /// What the name is used for.
    pub uses: Use,
    /// Whether hashing the name or its stem reproduces `hash`.
    pub verified: bool,
}

/// A matched text that is not a suitable filename.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LutString {
    pub hash: Key,
    pub text: String,
    /// What the text is used for. A version 5 record reads as [`Use::UNKNOWN`].
    pub uses: Use,
    /// Whether hashing the text reproduces `hash`.
    pub verified: bool,
}

/// One namespace with its records, in canonical order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lut {
    namespace: Class,
    /// Filename-safe names.
    entries: Vec<LutEntry>,
    /// Other matched text.
    strings: Vec<LutString>,
    /// Keys with no text, in ascending order.
    unnamed: Vec<Key>,
    /// Evidence for the keys whose origin is not a stored field.
    evidence: BTreeMap<Key, Evidence>,
    /// Whether this is a version 5 or 6 file: every record is a stem the text
    /// itself reproduces, and the key set and extensions are not part of it.
    stems: bool,
    duplicates: usize,
    /// Texts a writer was given and did not write because they do not reproduce
    /// their key or cannot fit a record line.
    rejected: usize,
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
        let mut strings: Vec<LutString> = Vec::new();
        let mut unnamed = Vec::new();
        let mut named_seen = HashSet::new();
        let mut string_seen: HashSet<(Key, String)> = HashSet::new();
        let mut string_at: BTreeMap<(Key, String), usize> = BTreeMap::new();
        let mut unnamed_seen = HashSet::new();
        let mut evidence_of: BTreeMap<Key, Evidence> = BTreeMap::new();
        let mut duplicates = 0;
        let mut stems = false;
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
                if !matches!(
                    declared,
                    VERSION
                        | VERSION_UNNAMED
                        | VERSION_STRINGS
                        | VERSION_EVIDENCE
                        | VERSION_STEMS
                        | VERSION_USES
                ) {
                    return Err(invalid(
                        line_number,
                        &format!(
                            "unsupported format version {declared}; expected {VERSION}, \
                             {VERSION_UNNAMED}, {VERSION_STRINGS}, {VERSION_EVIDENCE}, \
                             {VERSION_STEMS} or {VERSION_USES}"
                        ),
                    ));
                }
                // Two declarations would make the record forms ambiguous, and a
                // reader that guessed would drop the records of one of them.
                match version {
                    Some(previous) if previous != declared => {
                        return Err(invalid(line_number, "the format version is declared twice"));
                    }
                    _ => {}
                }
                version = Some(declared);
                stems = declared >= VERSION_STEMS;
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
            let fields: Vec<&str> = text.split('\t').collect();
            if declared_version < VERSION_EVIDENCE && fields.len() > 3 {
                return Err(invalid(
                    line_number,
                    "a record with a fourth field needs version 4",
                ));
            }
            if declared_version == VERSION_EVIDENCE && fields.len() != 4 {
                return Err(invalid(
                    line_number,
                    "a version 4 record needs a hash, a value, a kind and evidence",
                ));
            }
            if declared_version == VERSION_STEMS && !(1..=2).contains(&fields.len()) {
                return Err(invalid(
                    line_number,
                    "a version 5 record needs a hash and a text",
                ));
            }
            if declared_version == VERSION_USES && fields.len() != 3 {
                return Err(invalid(
                    line_number,
                    "a version 6 record needs a hash, a text and a use",
                ));
            }
            // A version 5 record may leave the text column empty. That is how a
            // key the table cannot name is written, and it reads as an unnamed
            // key, the same record version 2 writes without a tab.
            let fields: Vec<&str> = match fields.as_slice() {
                [hash, text] if declared_version == VERSION_STEMS && text.is_empty() => {
                    vec![hash]
                }
                _ => fields,
            };
            match fields.as_slice() {
                [hash, text_value, use_field] if declared_version == VERSION_USES => {
                    let hash = parse_hash(hash.trim(), namespace, line_number)?;
                    // Both trailing columns are empty for a key the table cannot
                    // name; neither is empty for a record that carries a text.
                    if text_value.is_empty() {
                        if !use_field.is_empty() {
                            return Err(invalid(
                                line_number,
                                "a record without a text cannot state a use",
                            ));
                        }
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
                    }
                    let text = checked_name(text_value).ok_or_else(|| {
                        invalid(
                            line_number,
                            "the text is empty, contains controls or is too long",
                        )
                    })?;
                    let uses = Use::parse(use_field).ok_or_else(|| {
                        invalid(
                            line_number,
                            "the use is not filename, identifier, text, unknown or a list of them",
                        )
                    })?;
                    if let Some(&index) = string_at.get(&(hash, text.clone())) {
                        // The same pair with another use states both.
                        duplicates += 1;
                        strings[index].uses = strings[index].uses.union(uses);
                        continue;
                    }
                    if strings.len() >= MAX_STRINGS {
                        return Err(invalid(
                            line_number,
                            &format!("more than {MAX_STRINGS} string records"),
                        ));
                    }
                    string_at.insert((hash, text.clone()), strings.len());
                    strings.push(LutString {
                        verified: reproduces(&text, hash),
                        hash,
                        text,
                        uses,
                    });
                }
                [hash] => {
                    if declared_version < VERSION_UNNAMED {
                        return Err(invalid(
                            line_number,
                            "a version 1 record needs a tab and a name",
                        ));
                    }
                    let hash = parse_hash(hash.trim(), namespace, line_number)?;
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
                }
                [hash, name] => {
                    let hash = parse_hash(hash.trim(), namespace, line_number)?;
                    let name = checked_name(name).ok_or_else(|| {
                        invalid(line_number, "the name is empty or contains controls")
                    })?;
                    if declared_version >= VERSION_STEMS {
                        let string = LutString {
                            verified: reproduces(&name, hash),
                            hash,
                            text: name,
                            // A version 5 record states no use, so nothing about
                            // it is established beyond its text.
                            uses: Use::UNKNOWN,
                        };
                        if !string_seen.insert((string.hash, string.text.clone())) {
                            duplicates += 1;
                            continue;
                        }
                        if strings.len() >= MAX_STRINGS {
                            return Err(invalid(
                                line_number,
                                &format!("more than {MAX_STRINGS} string records"),
                            ));
                        }
                        strings.push(string);
                        continue;
                    }
                    let entry = LutEntry {
                        verified: verifies(&name, hash),
                        hash,
                        name,
                        // Every version 1 to 4 name record is a filename name.
                        uses: Use::FILENAME,
                    };
                    if !named_seen.insert(entry.clone()) {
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
                [hash, text_value, kind] => {
                    if declared_version < VERSION_STRINGS {
                        return Err(invalid(
                            line_number,
                            "a record with a third field needs version 3",
                        ));
                    }
                    if *kind != STRING_KIND {
                        return Err(invalid(
                            line_number,
                            &format!("the record kind is not '{STRING_KIND}'"),
                        ));
                    }
                    let hash = parse_hash(hash.trim(), namespace, line_number)?;
                    let text_value = checked_name(text_value).ok_or_else(|| {
                        invalid(line_number, "the text is empty or contains controls")
                    })?;
                    let string = LutString {
                        verified: verifies(&text_value, hash),
                        hash,
                        text: text_value,
                        // A version 3 string states no use.
                        uses: Use::UNKNOWN,
                    };
                    if !string_seen.insert((string.hash, string.text.clone())) {
                        duplicates += 1;
                        continue;
                    }
                    if strings.len() >= MAX_STRINGS {
                        return Err(invalid(
                            line_number,
                            &format!("more than {MAX_STRINGS} string records"),
                        ));
                    }
                    strings.push(string);
                }
                [hash, value, kind, evidence] => {
                    let evidence = Evidence::from_field(evidence, line_number)?;
                    let hash = parse_hash(hash.trim(), namespace, line_number)?;
                    let previous = evidence_of.insert(hash, evidence);
                    if let Some(previous) = previous {
                        evidence_of.insert(hash, previous.union(evidence));
                    }
                    match *kind {
                        NAME_KIND => {
                            let name = checked_name(value).ok_or_else(|| {
                                invalid(line_number, "the name is empty or contains controls")
                            })?;
                            let entry = LutEntry {
                                verified: verifies(&name, hash),
                                hash,
                                name,
                                uses: Use::FILENAME,
                            };
                            if !named_seen.insert(entry.clone()) {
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
                        STRING_KIND => {
                            let text_value = checked_name(value).ok_or_else(|| {
                                invalid(line_number, "the text is empty or contains controls")
                            })?;
                            let string = LutString {
                                verified: verifies(&text_value, hash),
                                hash,
                                text: text_value,
                                uses: Use::UNKNOWN,
                            };
                            if !string_seen.insert((string.hash, string.text.clone())) {
                                duplicates += 1;
                                continue;
                            }
                            if strings.len() >= MAX_STRINGS {
                                return Err(invalid(
                                    line_number,
                                    &format!("more than {MAX_STRINGS} string records"),
                                ));
                            }
                            strings.push(string);
                        }
                        UNNAMED_KIND if *value == NO_TEXT => {
                            if !unnamed_seen.insert(hash) {
                                duplicates += 1;
                                continue;
                            }
                            if unnamed.len() >= MAX_UNNAMED {
                                return Err(invalid(
                                    line_number,
                                    &format!("more than {MAX_UNNAMED} unnamed keys"),
                                ));
                            }
                            unnamed.push(hash);
                        }
                        UNNAMED_KIND => {
                            return Err(invalid(
                                line_number,
                                &format!("an unnamed record holds '{NO_TEXT}', not a value"),
                            ));
                        }
                        other => {
                            return Err(invalid(
                                line_number,
                                &format!("the record kind '{other}' is not known"),
                            ));
                        }
                    }
                }
                _ => return Err(invalid(line_number, "the record has too many fields")),
            }
        }
        let version = version.ok_or_else(|| invalid(0, "the format version is missing"))?;
        if !matches!(
            version,
            VERSION
                | VERSION_UNNAMED
                | VERSION_STRINGS
                | VERSION_EVIDENCE
                | VERSION_STEMS
                | VERSION_USES
        ) {
            return Err(invalid(0, "unsupported format version"));
        }
        let namespace = namespace.ok_or_else(|| invalid(0, "the namespace is missing"))?;
        let mut table = Self {
            namespace,
            entries,
            strings,
            unnamed,
            evidence: evidence_of,
            stems,
            duplicates,
            rejected: 0,
        };
        table.sort();
        table.drop_named_keys_from_unnamed();
        Ok(table)
    }

    /// A key that any record names is not also written as unresolved. A file
    /// that states both contradicts itself, so the unresolved line goes.
    fn drop_named_keys_from_unnamed(&mut self) {
        if self.unnamed.is_empty() {
            return;
        }
        let named: HashSet<Key> = self
            .entries
            .iter()
            .map(|entry| entry.hash)
            .chain(self.strings.iter().map(|string| string.hash))
            .collect();
        let before = self.unnamed.len();
        self.unnamed.retain(|key| !named.contains(key));
        self.duplicates += before - self.unnamed.len();
    }

    fn sort(&mut self) {
        self.entries.sort_by(|a, b| {
            a.hash
                .value()
                .cmp(&b.hash.value())
                .then_with(|| a.name.cmp(&b.name))
        });
        self.strings.sort_by(|a, b| {
            a.hash
                .value()
                .cmp(&b.hash.value())
                .then_with(|| a.text.cmp(&b.text))
        });
        self.unnamed.sort_by_key(|key| key.value());
    }

    /// Builds a canonical LUT from filename mappings.
    pub fn new(
        namespace: Class,
        mappings: impl IntoIterator<Item = (Key, String)>,
    ) -> Result<Self, LutError> {
        Self::with_matches(namespace, mappings, [], [])
    }

    /// [`Lut::new`] plus keys that have no text.
    pub fn with_unnamed(
        namespace: Class,
        mappings: impl IntoIterator<Item = (Key, String)>,
        unnamed: impl IntoIterator<Item = Key>,
    ) -> Result<Self, LutError> {
        Self::with_matches(namespace, mappings, [], unnamed)
    }

    /// [`Lut::new`] plus general string records and keys with no text. Text
    /// that already has a filename record is not repeated as a string.
    pub fn with_matches(
        namespace: Class,
        mappings: impl IntoIterator<Item = (Key, String)>,
        strings: impl IntoIterator<Item = (Key, String)>,
        unnamed: impl IntoIterator<Item = Key>,
    ) -> Result<Self, LutError> {
        Self::with_evidence(namespace, mappings, strings, unnamed, BTreeMap::new())
    }

    /// [`Lut::with_matches`] plus how each key was established. A key absent
    /// from `evidence` was read from a stored field whose class is
    /// established, which is what every version 1 to 3 record means.
    pub fn with_evidence(
        namespace: Class,
        mappings: impl IntoIterator<Item = (Key, String)>,
        strings: impl IntoIterator<Item = (Key, String)>,
        unnamed: impl IntoIterator<Item = Key>,
        evidence: BTreeMap<Key, Evidence>,
    ) -> Result<Self, LutError> {
        let mut entries = Vec::new();
        let mut named_seen = HashSet::new();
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
                uses: Use::FILENAME,
            };
            if !named_seen.insert(entry.clone()) {
                duplicates += 1;
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                return Err(invalid(0, &format!("more than {MAX_ENTRIES} entries")));
            }
            entries.push(entry);
        }
        let mut named_keys: HashSet<Key> = entries.iter().map(|entry| entry.hash).collect();
        let mut string_records = Vec::new();
        let mut string_seen = HashSet::new();
        for (hash, text) in strings {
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
            let text = checked_name(&text)
                .ok_or_else(|| invalid(0, "a string record is empty or contains controls"))?;
            let record = LutString {
                verified: verifies(&text, hash),
                hash,
                text,
                uses: Use::UNKNOWN,
            };
            if entries
                .iter()
                .any(|entry| entry.hash == hash && entry.name == record.text)
                || !string_seen.insert((record.hash, record.text.clone()))
            {
                duplicates += 1;
                continue;
            }
            if string_records.len() >= MAX_STRINGS {
                return Err(invalid(
                    0,
                    &format!("more than {MAX_STRINGS} string records"),
                ));
            }
            named_keys.insert(hash);
            string_records.push(record);
        }
        let mut keys = Vec::new();
        let mut key_seen = HashSet::new();
        for key in unnamed {
            if key.class() != namespace {
                return Err(invalid(
                    0,
                    &format!("{} is not a {} key", key.canonical(), namespace.namespace()),
                ));
            }
            if named_keys.contains(&key) || !key_seen.insert(key) {
                continue;
            }
            if keys.len() >= MAX_UNNAMED {
                return Err(invalid(0, &format!("more than {MAX_UNNAMED} unnamed keys")));
            }
            keys.push(key);
        }
        let mut table = Self {
            namespace,
            entries,
            strings: string_records,
            unnamed: keys,
            evidence,
            stems: false,
            duplicates,
            rejected: 0,
        };
        table.sort();
        Ok(table)
    }

    /// A version 6 table: `hash<TAB>text<TAB>use`, where the text reproduces
    /// the key as written.
    ///
    /// A text its own namespace's function does not reproduce, and a text no
    /// record line can hold, are dropped and counted by [`Lut::rejected`], so no
    /// reader has to guess which rule a line obeys and no writer can lose a
    /// record without saying so. Texts that differ only by case fold to one key,
    /// and only the first spelling of each is kept, because they name the same
    /// thing; the uses of both are kept.
    ///
    /// An empty text is an unresolved key: the table states that this
    /// installation stores the key and that no known text reproduces it. Both
    /// trailing columns are then empty, because a key with no text has no use.
    pub fn stems(
        namespace: Class,
        mappings: impl IntoIterator<Item = (Key, String, Use)>,
    ) -> Result<Self, LutError> {
        let mut records: Vec<LutString> = Vec::new();
        let mut unnamed: Vec<Key> = Vec::new();
        let mut unnamed_seen: HashSet<Key> = HashSet::new();
        let mut named: HashSet<Key> = HashSet::new();
        let mut folded: BTreeMap<(Key, String), usize> = BTreeMap::new();
        let mut duplicates = 0;
        let mut rejected = 0;
        for (hash, text, uses) in mappings {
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
            if text.is_empty() {
                if unnamed_seen.insert(hash) {
                    if unnamed.len() >= MAX_UNNAMED {
                        return Err(invalid(0, &format!("more than {MAX_UNNAMED} unnamed keys")));
                    }
                    unnamed.push(hash);
                } else {
                    duplicates += 1;
                }
                continue;
            }
            let text = checked_name(&text)
                .ok_or_else(|| invalid(0, "a text is empty or contains controls"))?;
            // A text this namespace's function does not reproduce, or one that a
            // record line cannot hold, is dropped and counted rather than
            // written and contradicted by the file.
            if !reproduces(&text, hash) || !fits_record_line(namespace, &text, uses) {
                rejected += 1;
                continue;
            }
            // One pair, one row. A second use for the same text adds to it
            // rather than becoming another row.
            if let Some(&index) = folded.get(&(hash, text.to_ascii_lowercase())) {
                duplicates += 1;
                records[index].uses = records[index].uses.union(uses);
                continue;
            }
            if records.len() >= MAX_STRINGS {
                return Err(invalid(0, &format!("more than {MAX_STRINGS} records")));
            }
            folded.insert((hash, text.to_ascii_lowercase()), records.len());
            named.insert(hash);
            records.push(LutString {
                verified: true,
                hash,
                text,
                uses,
            });
        }
        // A key that a text names is not also unresolved. A table that grew a
        // name for a key drops the empty record rather than keeping both.
        let before = unnamed.len();
        unnamed.retain(|key| !named.contains(key));
        duplicates += before - unnamed.len();
        records.sort_by(|a, b| {
            a.hash
                .value()
                .cmp(&b.hash.value())
                .then_with(|| a.text.cmp(&b.text))
        });
        unnamed.sort_by_key(|key| key.value());
        Ok(Self {
            namespace,
            entries: Vec::new(),
            strings: records,
            unnamed,
            evidence: BTreeMap::new(),
            stems: true,
            duplicates,
            rejected,
        })
    }

    pub fn namespace(&self) -> Class {
        self.namespace
    }

    /// How the key was established. A key the file does not state is a stored
    /// field, which is the meaning of every version 1 to 3 record.
    pub fn evidence(&self, key: &Key) -> Evidence {
        self.evidence.get(key).copied().unwrap_or(Evidence::STORED)
    }

    /// The keys whose evidence the file states.
    pub fn stated_evidence(&self) -> &BTreeMap<Key, Evidence> {
        &self.evidence
    }

    /// Filename-safe names, in canonical order.
    pub fn entries(&self) -> &[LutEntry] {
        &self.entries
    }

    /// General matched text, in canonical order.
    pub fn strings(&self) -> &[LutString] {
        &self.strings
    }

    /// Keys discovered without text, in ascending order.
    pub fn unnamed(&self) -> &[Key] {
        &self.unnamed
    }

    /// Whether this is a version 5 table, whose records are stems the text
    /// itself reproduces and which carries no key set and no evidence.
    pub fn is_stems(&self) -> bool {
        self.stems
    }

    pub fn duplicates(&self) -> usize {
        self.duplicates
    }

    /// Texts a writer did not write because they do not reproduce their key or
    /// cannot fit on a record line.
    pub fn rejected(&self) -> usize {
        self.rejected
    }

    pub fn verified(&self) -> usize {
        self.entries.iter().filter(|entry| entry.verified).count()
            + self.strings.iter().filter(|string| string.verified).count()
    }

    /// Every record, named or not.
    pub fn records(&self) -> usize {
        self.entries.len() + self.strings.len() + self.unnamed.len()
    }

    pub fn verified_strings(&self) -> usize {
        self.strings.iter().filter(|string| string.verified).count()
    }

    /// Distinct keys that have a filename name.
    pub fn named_keys(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| entry.hash)
            .collect::<HashSet<_>>()
            .len()
    }

    /// Distinct keys that have any text, filename or string.
    pub fn keys_with_text(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| entry.hash)
            .chain(self.strings.iter().map(|string| string.hash))
            .collect::<HashSet<_>>()
            .len()
    }

    /// Every key the LUT holds, named or not.
    pub fn keys(&self) -> usize {
        self.keys_with_text() + self.unnamed.len()
    }

    /// Canonical text: declarations, a blank line, then sorted records.
    ///
    /// A table read from an older file is written as version 6, the format the
    /// reader of this release expects; the older versions exist only so that a
    /// file written before this release can still be read.
    /// Version 4 is written exactly when some record states evidence other than
    /// a stored field, so a file whose keys are all stored stays byte-identical
    /// to what the earlier versions wrote.
    pub fn to_text(&self) -> String {
        if self.stems {
            let mut text = format!(
                "{VERSION_MARKER} {VERSION_USES}\n{NAMESPACE_MARKER} {}\n\n",
                self.namespace.namespace()
            );
            // One line per key, in key order: the texts of that key, then, if
            // the key has none, the two tabs that hold the trailing columns
            // open.
            let mut records: Vec<(Key, Option<(&str, Use)>)> = self
                .strings
                .iter()
                .map(|record| (record.hash, Some((record.text.as_str(), record.uses))))
                .chain(self.unnamed.iter().map(|key| (*key, None)))
                .collect();
            records.sort_by(|a, b| {
                a.0.value()
                    .cmp(&b.0.value())
                    .then_with(|| a.1.map(|(text, _)| text).cmp(&b.1.map(|(text, _)| text)))
            });
            for (hash, value) in records {
                text.push_str(&hash.canonical());
                text.push('\t');
                match value {
                    Some((record, uses)) => {
                        text.push_str(record);
                        text.push('\t');
                        text.push_str(&uses.to_field());
                    }
                    None => text.push('\t'),
                }
                text.push('\n');
            }
            return text;
        }
        let states_evidence = self
            .evidence
            .values()
            .any(|evidence| *evidence != Evidence::STORED);
        let version = if states_evidence {
            VERSION_EVIDENCE
        } else if !self.strings.is_empty() {
            VERSION_STRINGS
        } else if !self.unnamed.is_empty() {
            VERSION_UNNAMED
        } else {
            VERSION
        };
        let mut text = format!(
            "{VERSION_MARKER} {version}\n{NAMESPACE_MARKER} {}\n\n",
            self.namespace.namespace()
        );
        let record = |text: &mut String, hash: Key, value: &str, kind: &str| {
            text.push_str(&hash.canonical());
            text.push('\t');
            text.push_str(value);
            text.push('\t');
            text.push_str(kind);
            text.push('\t');
            text.push_str(&self.evidence(&hash).to_field());
            text.push('\n');
        };
        let mut entries = self.entries.iter().peekable();
        let mut strings = self.strings.iter().peekable();
        let mut unnamed = self.unnamed.iter().peekable();
        loop {
            let entry = entries.peek();
            let string = strings.peek();
            let key = unnamed.peek();
            let next = [
                entry.map(|entry| entry.hash.value()),
                string.map(|string| string.hash.value()),
                key.map(|key| key.value()),
            ]
            .into_iter()
            .flatten()
            .min();
            let Some(value) = next else {
                break;
            };
            if let Some(entry) = entry.filter(|entry| entry.hash.value() == value) {
                if version == VERSION_EVIDENCE {
                    record(&mut text, entry.hash, &entry.name, NAME_KIND);
                } else {
                    text.push_str(&entry.hash.canonical());
                    text.push('\t');
                    text.push_str(&entry.name);
                    text.push('\n');
                }
                entries.next();
            } else if let Some(string) = string.filter(|string| string.hash.value() == value) {
                if version == VERSION_EVIDENCE {
                    record(&mut text, string.hash, &string.text, STRING_KIND);
                } else {
                    text.push_str(&string.hash.canonical());
                    text.push('\t');
                    text.push_str(&string.text);
                    text.push('\t');
                    text.push_str(STRING_KIND);
                    text.push('\n');
                }
                strings.next();
            } else if let Some(key) = key.filter(|key| key.value() == value) {
                if version == VERSION_EVIDENCE {
                    record(&mut text, **key, NO_TEXT, UNNAMED_KIND);
                } else {
                    text.push_str(&key.canonical());
                    text.push('\n');
                }
                unnamed.next();
            } else {
                break;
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
    Ok(namespace.key(value))
}

fn invalid(line: usize, message: &str) -> LutError {
    LutError::Invalid {
        line,
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod unresolved_tests;
#[cfg(test)]
mod v6_tests;
