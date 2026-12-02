//! Candidate identifiers for the 32-bit hashes a metadata document stores.
//!
//! A hash is one way. A lookup returns candidates; the stored hash stays the
//! identity. Four states are kept apart, because a name that reproduces a hash
//! is weaker evidence than an identity someone established:
//!
//! | State | Meaning |
//! | ----- | ------- |
//! | [`Status::Unresolved`] | no candidate reproduces the hash |
//! | [`Status::Unique`] | exactly one candidate text reproduces it |
//! | [`Status::Ambiguous`] | more than one candidate text reproduces it |
//! | [`Status::Verified`] | one candidate carries an adjudicated basis |
//!
//! A unique candidate is *not* a confirmed original identifier. Nothing in a
//! decoded `PSIN` or `0DRP` document stores the identifier text, so no source
//! can settle it by re-reading the payload. Only an entry that states its
//! basis — [`Source::Adjudicated`] — reaches [`Status::Verified`], and that
//! entry still has to reproduce the hash.
//!
//! Several candidates for one hash are kept, never resolved by picking the
//! first. Each candidate keeps the sources that offered it and its original
//! spelling, including case.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use crate::rpf::names::StringTable;
use crate::rpf::names::table::is_checked_name;

use super::hash::identifier_hash;
use super::inventory::{Category, Inventory};

/// The only supported format version of a schema name file.
pub const VERSION: u32 = 1;
/// The domain a schema name file declares.
pub const DOMAIN: &str = "metadata32";
/// Larger schema name files are rejected.
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Longer lines are rejected.
pub const MAX_LINE: usize = 4096;
/// The most distinct candidate texts one hash keeps.
pub const MAX_CANDIDATES_PER_HASH: usize = 32;
/// The most distinct hashes one catalog holds.
pub const MAX_HASHES: usize = 1 << 20;

const VERSION_MARKER: &str = "# leonida-forge-schema-names:";
const DOMAIN_MARKER: &str = "# domain:";

/// Where a candidate text came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// A name in an existing archive or resource name table.
    #[default]
    Dictionary,
    /// A string in an initialized section of the GTA VI executable.
    Executable,
    /// A name an `RBF0` document stores as one of its own field names.
    Rbf0Identifier,
    /// Text-node or attribute text of an `RBF0` document.
    Rbf0Text,
    /// A text value of a `0DRP` metadata resource.
    OdrpText,
    /// A documented RAGE structure, field, class or enum identifier from an
    /// earlier generation.
    PreviousGeneration,
    /// An identity an analyst established, with a stated basis.
    Adjudicated,
}

impl Source {
    /// Every source, in report order. This order also decides which source is
    /// credited with naming a hash first.
    pub const ALL: [Source; 7] = [
        Source::Dictionary,
        Source::Adjudicated,
        Source::Rbf0Identifier,
        Source::Executable,
        Source::OdrpText,
        Source::Rbf0Text,
        Source::PreviousGeneration,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Source::Dictionary => "dictionary",
            Source::Executable => "executable",
            Source::Rbf0Identifier => "rbf0-identifier",
            Source::Rbf0Text => "rbf0-text",
            Source::OdrpText => "0drp-text",
            Source::PreviousGeneration => "previous-generation",
            Source::Adjudicated => "adjudicated",
        }
    }

    pub fn parse(text: &str) -> Option<Source> {
        Source::ALL.into_iter().find(|source| source.name() == text)
    }

    /// Where the source sits in [`Source::ALL`]. Every order that has to be
    /// stable uses this one, never the declaration order `Ord` derives.
    pub fn rank(self) -> usize {
        Source::ALL
            .iter()
            .position(|source| *source == self)
            .unwrap_or(Source::ALL.len())
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One distinct candidate text for a hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The text exactly as the source spelled it.
    pub text: String,
    /// Every source that offered this text, in [`Source::ALL`] order.
    pub sources: Vec<Source>,
    /// The stated basis of an adjudicated identity, if this text has one.
    pub basis: Option<String>,
}

impl Candidate {
    /// Whether this text is an independently established identity rather than
    /// a preimage that merely reproduces the hash. A basis is required: an
    /// adjudicated record with no stated reason is not an identity.
    pub fn verified(&self) -> bool {
        self.sources.contains(&Source::Adjudicated)
            && self
                .basis
                .as_deref()
                .is_some_and(|basis| !basis.trim().is_empty())
    }
}

/// How well a hash is named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Unresolved,
    Unique,
    Ambiguous,
    Verified,
}

impl Status {
    /// Every state, in report order.
    pub const ALL: [Status; 4] = [
        Status::Unresolved,
        Status::Unique,
        Status::Ambiguous,
        Status::Verified,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Status::Unresolved => "unresolved",
            Status::Unique => "unique",
            Status::Ambiguous => "ambiguous",
            Status::Verified => "verified",
        }
    }
}

/// The candidates a catalog holds for one hash.
///
/// `Verified` reports how many other texts also reproduce the hash, so an
/// established identity never hides a competing preimage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution<'a> {
    Unresolved,
    Unique(&'a Candidate),
    Ambiguous(&'a [Candidate]),
    Verified {
        candidate: &'a Candidate,
        alternatives: usize,
    },
}

impl Resolution<'_> {
    pub fn status(&self) -> Status {
        match self {
            Resolution::Unresolved => Status::Unresolved,
            Resolution::Unique(_) => Status::Unique,
            Resolution::Ambiguous(_) => Status::Ambiguous,
            Resolution::Verified { .. } => Status::Verified,
        }
    }
}

#[derive(Debug)]
pub enum CatalogError {
    Io(io::Error),
    TooLarge { len: u64, limit: u64 },
    Invalid { line: usize, message: String },
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CatalogError::Io(err) => err.fmt(f),
            CatalogError::TooLarge { len, limit } => write!(
                f,
                "the name file is {len} bytes, larger than the {limit}-byte limit"
            ),
            CatalogError::Invalid { line, message } => write!(f, "line {line}: {message}"),
        }
    }
}

impl std::error::Error for CatalogError {}

impl From<io::Error> for CatalogError {
    fn from(err: io::Error) -> Self {
        CatalogError::Io(err)
    }
}

/// Whether `bytes` start with a schema name file's declaration. The reader
/// uses this to tell a metadata name file from an archive name table, which
/// uses a different domain.
///
/// Leading blank and comment lines are skipped, because [`Catalog::parse`]
/// accepts them: a file the parser would read must not be taken for a table.
pub fn is_catalog(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    for line in String::from_utf8_lossy(bytes).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with(VERSION_MARKER) {
            return true;
        }
        if !trimmed.starts_with('#') {
            return false;
        }
    }
    false
}

/// Candidate names for metadata identifiers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    by_hash: BTreeMap<u32, Vec<Candidate>>,
    /// Texts each source offered, whether or not they matched anything.
    scanned: BTreeMap<Source, u64>,
    truncated: bool,
}

/// The basis an adjudicated candidate keeps. Any other source has none, and an
/// empty or control-bearing basis is refused, so `verified` cannot be reached
/// without stating why and the text form always round-trips.
fn basis_of(source: Source, basis: Option<&str>) -> Option<String> {
    if source != Source::Adjudicated {
        return None;
    }
    basis
        .map(str::trim)
        .filter(|basis| !basis.is_empty() && !basis.chars().any(char::is_control))
        .map(str::to_string)
}

/// Adds one candidate text. `false` means the hash already holds
/// [`MAX_CANDIDATES_PER_HASH`] distinct texts and this one was dropped, so the
/// caller can report an incomplete catalog rather than call the hash unique.
fn add(candidates: &mut Vec<Candidate>, text: &str, source: Source, basis: Option<&str>) -> bool {
    let basis = basis_of(source, basis);
    if let Some(existing) = candidates.iter_mut().find(|entry| entry.text == text) {
        if !existing.sources.contains(&source) {
            existing.sources.push(source);
            existing
                .sources
                .sort_unstable_by_key(|source| source.rank());
        }
        if existing.basis.is_none() {
            existing.basis = basis;
        }
        return true;
    }
    if candidates.len() >= MAX_CANDIDATES_PER_HASH {
        return false;
    }
    candidates.push(Candidate {
        text: text.to_string(),
        sources: vec![source],
        basis,
    });
    true
}

impl Catalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// An index over an archive name table: every entry, each path component,
    /// and each component's stem. This is the same derivation the archive
    /// commands use, so a table of archive paths can still name a field such as
    /// `fMass`.
    pub fn from_table(table: &StringTable) -> Self {
        let mut catalog = Self::new();
        for entry in table.entries() {
            catalog.insert_name(&entry.name, Source::Dictionary);
            for component in entry.name.split(['/', '\\']) {
                catalog.insert_name(component, Source::Dictionary);
            }
        }
        catalog
    }

    /// Whether a read limit cut the catalog short.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// The distinct hashes with at least one candidate.
    pub fn len(&self) -> usize {
        self.by_hash.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }

    /// The candidate texts held, over every hash.
    pub fn candidates(&self) -> usize {
        self.by_hash.values().map(Vec::len).sum()
    }

    /// The texts one source offered, matched or not.
    pub fn scanned(&self, source: Source) -> u64 {
        self.scanned.get(&source).copied().unwrap_or(0)
    }

    /// Counts a text this source offered. Bulk scans call this for every
    /// string they read, so the report can state how large a source was.
    pub fn note_scanned(&mut self, source: Source) {
        *self.scanned.entry(source).or_default() += 1;
    }

    /// Indexes one name, with its stem as well, so
    /// `data/effects/vfxglassinfo.zmt` also offers `vfxglassinfo`.
    pub fn insert_name(&mut self, name: &str, source: Source) {
        if name.is_empty() {
            return;
        }
        self.insert(name, source);
        if let Some((stem, _)) = name.rsplit_once('.')
            && !stem.is_empty()
        {
            self.insert(stem, source);
        }
    }

    /// Indexes one name, only when the inventory holds the hash it produces.
    /// This is how a bulk source stays bounded: a text that names nothing in
    /// the corpus is not stored.
    pub fn insert_name_in(
        &mut self,
        inventory: &Inventory,
        name: &str,
        source: Source,
    ) -> Option<u32> {
        let mut matched = self.insert_in(inventory, name, source);
        if let Some((stem, _)) = name.rsplit_once('.')
            && !stem.is_empty()
            && let Some(hash) = self.insert_in(inventory, stem, source)
        {
            matched = Some(hash);
        }
        matched
    }

    /// Indexes one text under the hash it reproduces.
    pub fn insert(&mut self, text: &str, source: Source) -> Option<u32> {
        if !is_checked_name(text) {
            return None;
        }
        let hash = identifier_hash(text.as_bytes());
        self.store(hash, text, source, None);
        Some(hash)
    }

    /// Indexes one text, only when the inventory holds the hash it produces.
    pub fn insert_in(&mut self, inventory: &Inventory, text: &str, source: Source) -> Option<u32> {
        if !is_checked_name(text) {
            return None;
        }
        let hash = identifier_hash(text.as_bytes());
        if !inventory.contains(hash) {
            return None;
        }
        self.store(hash, text, source, None);
        Some(hash)
    }

    /// Stores one candidate. Every insert path goes through here, so the
    /// hash-count bound applies to all of them and a dropped candidate is
    /// reported instead of silently changing a hash's state. `false` means the
    /// candidate was dropped.
    fn store(&mut self, hash: u32, text: &str, source: Source, basis: Option<&str>) -> bool {
        if !self.by_hash.contains_key(&hash) && self.by_hash.len() >= MAX_HASHES {
            self.truncated = true;
            return false;
        }
        if !add(self.by_hash.entry(hash).or_default(), text, source, basis) {
            self.truncated = true;
            return false;
        }
        true
    }

    /// States that `text` is the identifier `hash` names, for the stated
    /// reason. The text still has to reproduce the hash; a mismatch is
    /// refused, so an adjudicated entry cannot disagree with the corpus.
    pub fn insert_adjudicated(&mut self, hash: u32, text: &str, basis: &str) -> bool {
        if basis_of(Source::Adjudicated, Some(basis)).is_none()
            || identifier_hash(text.as_bytes()) != hash
        {
            return false;
        }
        if !is_checked_name(text) {
            return false;
        }
        self.store(hash, text, Source::Adjudicated, Some(basis))
    }

    /// Adds every candidate `other` holds. Duplicate texts keep both sources.
    pub fn merge(&mut self, other: Catalog) {
        for (hash, candidates) in other.by_hash {
            for candidate in candidates {
                for source in &candidate.sources {
                    self.store(hash, &candidate.text, *source, candidate.basis.as_deref());
                }
            }
        }
        for (source, texts) in other.scanned {
            *self.scanned.entry(source).or_default() += texts;
        }
        self.truncated |= other.truncated;
    }

    /// Drops every candidate whose hash the inventory does not hold, so a
    /// catalog built without an inventory filter stays as small as the corpus
    /// needs.
    pub fn retain(&mut self, inventory: &Inventory) -> usize {
        let before = self.by_hash.len();
        self.by_hash.retain(|hash, _| inventory.contains(*hash));
        before - self.by_hash.len()
    }

    /// The distinct hashes with at least one candidate, in hash order.
    pub fn identifiers(&self) -> impl Iterator<Item = u32> + '_ {
        self.by_hash.keys().copied()
    }

    /// The candidates for a hash, in insertion order.
    pub fn lookup(&self, hash: u32) -> &[Candidate] {
        self.by_hash.get(&hash).map_or(&[], Vec::as_slice)
    }

    /// How well a hash is named.
    pub fn status(&self, hash: u32) -> Status {
        self.resolve(hash).status()
    }

    /// Whether any candidate reproduces the hash, verified or not.
    pub fn resolves(&self, hash: u32) -> bool {
        self.by_hash.contains_key(&hash)
    }

    /// How many of the hashes this catalog names fall in each state. The
    /// states always sum to [`Catalog::len`].
    pub fn status_counts(&self) -> BTreeMap<Status, usize> {
        let mut counts: BTreeMap<Status, usize> =
            Status::ALL.into_iter().map(|status| (status, 0)).collect();
        for hash in self.by_hash.keys() {
            *counts.entry(self.status(*hash)).or_default() += 1;
        }
        counts
    }

    /// The candidates for a hash, with the state they establish.
    pub fn resolve(&self, hash: u32) -> Resolution<'_> {
        let candidates = self.lookup(hash);
        if candidates.is_empty() {
            return Resolution::Unresolved;
        }
        let mut verified = candidates.iter().filter(|entry| entry.verified());
        match (verified.next(), verified.next()) {
            // One established identity; any competing preimage is counted so it
            // is never lost.
            (Some(candidate), None) => Resolution::Verified {
                candidate,
                alternatives: candidates.len() - 1,
            },
            // Two different adjudications for one hash disagree; neither wins.
            (Some(_), Some(_)) => Resolution::Ambiguous(candidates),
            (None, _) if candidates.len() == 1 => Resolution::Unique(&candidates[0]),
            (None, _) => Resolution::Ambiguous(candidates),
        }
    }

    /// The catalog as a schema name file: declarations, then one record per
    /// candidate, sorted by hash, then text, then source.
    pub fn to_text(&self) -> String {
        let mut records: Vec<(u32, &Candidate, Source)> = Vec::new();
        for (hash, candidates) in &self.by_hash {
            for candidate in candidates {
                for source in &candidate.sources {
                    records.push((*hash, candidate, *source));
                }
            }
        }
        records.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| left.1.text.cmp(&right.1.text))
                .then_with(|| left.2.rank().cmp(&right.2.rank()))
        });
        let mut out = String::new();
        out.push_str(VERSION_MARKER);
        out.push(' ');
        out.push_str(&VERSION.to_string());
        out.push('\n');
        out.push_str(DOMAIN_MARKER);
        out.push(' ');
        out.push_str(DOMAIN);
        out.push('\n');
        for (hash, candidate, source) in records {
            out.push_str(&format!(
                "0x{hash:08X}\t{}\t{}",
                candidate.text,
                source.name()
            ));
            if source == Source::Adjudicated
                && let Some(basis) = &candidate.basis
            {
                out.push('\t');
                out.push_str(basis);
            }
            out.push('\n');
        }
        out
    }

    /// Reads a schema name file. Oversized files, a wrong domain, malformed
    /// records and an adjudicated record that does not reproduce its hash are
    /// errors.
    pub fn read(path: &Path) -> Result<Self, CatalogError> {
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(CatalogError::TooLarge {
                len: bytes.len() as u64,
                limit: MAX_BYTES,
            });
        }
        Self::parse(&bytes)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, CatalogError> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let mut version = None;
        let mut domain = None;
        let mut catalog = Self::new();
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
                if declared != VERSION {
                    return Err(invalid(
                        line_number,
                        &format!("unsupported format version {declared}; expected {VERSION}"),
                    ));
                }
                version = Some(declared);
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix(DOMAIN_MARKER) {
                let declared = rest.trim();
                if declared != DOMAIN {
                    return Err(invalid(
                        line_number,
                        &format!(
                            "the file declares domain '{declared}'; a metadata name file is {DOMAIN}"
                        ),
                    ));
                }
                domain = Some(declared);
                continue;
            }
            if trimmed.starts_with('#') {
                continue;
            }
            if version.is_none() || domain.is_none() {
                return Err(invalid(
                    line_number,
                    "the version and domain declarations must come before the first record",
                ));
            }
            if trimmed.len() > MAX_LINE {
                return Err(invalid(
                    line_number,
                    &format!("the line is longer than {MAX_LINE} bytes"),
                ));
            }
            let fields: Vec<&str> = trimmed.split('\t').collect();
            if fields.len() < 3 || fields.len() > 4 {
                return Err(invalid(
                    line_number,
                    "a record is HASH<TAB>NAME<TAB>SOURCE with an optional basis",
                ));
            }
            let hash = parse_hash(fields[0])
                .ok_or_else(|| invalid(line_number, "the hash is not 0x and 8 hex digits"))?;
            let source = Source::parse(fields[2]).ok_or_else(|| {
                invalid(
                    line_number,
                    &format!("'{}' is not a known source", fields[2]),
                )
            })?;
            let basis = fields.get(3).map(|basis| basis.trim());
            if source == Source::Adjudicated && basis.is_none_or(str::is_empty) {
                return Err(invalid(
                    line_number,
                    "an adjudicated record must state its basis",
                ));
            }
            if source == Source::Adjudicated {
                if identifier_hash(fields[1].as_bytes()) != hash {
                    return Err(invalid(
                        line_number,
                        "an adjudicated name does not reproduce its hash",
                    ));
                }
                // The basis is present: the branch above refused a record
                // without one.
                let basis = basis.unwrap_or_default();
                if !catalog.insert_adjudicated(hash, fields[1], basis) {
                    return Err(invalid(
                        line_number,
                        "the adjudicated record could not be stored",
                    ));
                }
            } else if !catalog
                .insert(fields[1], source)
                .is_some_and(|value| value == hash)
            {
                return Err(invalid(
                    line_number,
                    "the name does not reproduce the declared hash",
                ));
            }
        }
        if version.is_none() || domain.is_none() {
            return Err(invalid(
                0,
                "the version and domain declarations are required",
            ));
        }
        Ok(catalog)
    }

    /// Coverage of an inventory, over all identifiers and per category.
    pub fn coverage(&self, inventory: &Inventory) -> Coverage {
        let mut coverage = Coverage {
            distinct: inventory.len(),
            occurrences: inventory.occurrences(),
            ..Coverage::default()
        };
        let mut categories: BTreeMap<Category, CategoryCoverage> = Category::ALL
            .into_iter()
            .map(|category| {
                (
                    category,
                    CategoryCoverage {
                        category,
                        ..CategoryCoverage::default()
                    },
                )
            })
            .collect();
        for identifier in inventory.identifiers() {
            let status = self.status(identifier.hash);
            coverage.tally(status, identifier.occurrences);
            for (category, count) in &identifier.categories {
                let entry = categories
                    .entry(*category)
                    .or_insert_with(|| CategoryCoverage {
                        category: *category,
                        ..CategoryCoverage::default()
                    });
                entry.tally(status, *count);
            }
        }
        coverage.categories = categories.into_values().collect();
        coverage
    }

    /// What each source contributed, in [`Source::ALL`] order.
    ///
    /// A hash is credited to the first source in that order that names it. A
    /// later source that names the same text is corroboration; a later source
    /// that names a different text adds an alternative and makes the hash
    /// ambiguous.
    pub fn contributions(&self, inventory: &Inventory) -> Vec<Contribution> {
        let mut contributions: BTreeMap<Source, Contribution> = Source::ALL
            .into_iter()
            .map(|source| {
                (
                    source,
                    Contribution {
                        source,
                        texts: self.scanned(source),
                        ..Contribution::default()
                    },
                )
            })
            .collect();
        for identifier in inventory.identifiers() {
            let candidates = self.lookup(identifier.hash);
            let naming: Vec<Source> = Source::ALL
                .into_iter()
                .filter(|source| {
                    candidates
                        .iter()
                        .any(|candidate| candidate.sources.contains(source))
                })
                .collect();
            let Some(primary) = naming.first().copied() else {
                continue;
            };
            let primary_text: Vec<&str> = candidates
                .iter()
                .filter(|candidate| candidate.sources.contains(&primary))
                .map(|candidate| candidate.text.as_str())
                .collect();
            if let Some(entry) = contributions.get_mut(&primary) {
                entry.first += 1;
                entry.first_occurrences += identifier.occurrences;
            }
            for source in naming.iter().skip(1) {
                let same = candidates.iter().any(|candidate| {
                    candidate.sources.contains(source)
                        && primary_text.contains(&candidate.text.as_str())
                });
                if let Some(entry) = contributions.get_mut(source) {
                    if same {
                        entry.corroborated += 1;
                    } else {
                        entry.alternative += 1;
                    }
                }
            }
        }
        contributions.into_values().collect()
    }
}

fn parse_hash(text: &str) -> Option<u32> {
    let value = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    if value.len() != 8 {
        return None;
    }
    u32::from_str_radix(value, 16).ok()
}

fn invalid(line: usize, message: &str) -> CatalogError {
    CatalogError::Invalid {
        line,
        message: message.to_string(),
    }
}

/// How many identifiers fall in one state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    pub distinct: usize,
    pub occurrences: u64,
}

impl Tally {
    fn add(&mut self, occurrences: u64) {
        self.distinct += 1;
        self.occurrences += occurrences;
    }
}

/// Coverage of one identifier category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryCoverage {
    pub category: Category,
    /// Every identifier seen in this category.
    pub total: Tally,
    pub unresolved: Tally,
    pub unique: Tally,
    pub ambiguous: Tally,
    pub verified: Tally,
}

impl Default for CategoryCoverage {
    fn default() -> Self {
        Self {
            category: Category::Structure,
            total: Tally::default(),
            unresolved: Tally::default(),
            unique: Tally::default(),
            ambiguous: Tally::default(),
            verified: Tally::default(),
        }
    }
}

impl CategoryCoverage {
    fn tally(&mut self, status: Status, occurrences: u64) {
        self.total.add(occurrences);
        match status {
            Status::Unresolved => self.unresolved.add(occurrences),
            Status::Unique => self.unique.add(occurrences),
            Status::Ambiguous => self.ambiguous.add(occurrences),
            Status::Verified => self.verified.add(occurrences),
        }
    }
}

/// How much of an inventory a catalog names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coverage {
    pub distinct: usize,
    pub occurrences: u64,
    pub unresolved: Tally,
    pub unique: Tally,
    pub ambiguous: Tally,
    pub verified: Tally,
    pub categories: Vec<CategoryCoverage>,
}

impl Coverage {
    fn tally(&mut self, status: Status, occurrences: u64) {
        match status {
            Status::Unresolved => self.unresolved.add(occurrences),
            Status::Unique => self.unique.add(occurrences),
            Status::Ambiguous => self.ambiguous.add(occurrences),
            Status::Verified => self.verified.add(occurrences),
        }
    }

    /// Identifiers with at least one candidate, verified or not.
    pub fn named_distinct(&self) -> usize {
        self.distinct - self.unresolved.distinct
    }

    /// The share of distinct identifiers with at least one candidate.
    pub fn by_distinct(&self) -> f64 {
        share(self.named_distinct(), self.distinct)
    }

    /// The share of occurrences whose identifier has at least one candidate.
    pub fn by_occurrence(&self) -> f64 {
        share(
            (self.occurrences - self.unresolved.occurrences) as usize,
            self.occurrences as usize,
        )
    }
}

fn share(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

/// What one candidate source added to an inventory's coverage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contribution {
    pub source: Source,
    /// Texts the source offered, matched or not.
    pub texts: u64,
    /// Identifiers this source named first.
    pub first: usize,
    /// Occurrences of the identifiers this source named first.
    pub first_occurrences: u64,
    /// Identifiers an earlier source already named with the same text.
    pub corroborated: usize,
    /// Identifiers where this source names a different text, adding an
    /// alternative preimage.
    pub alternative: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        let mut catalog = Catalog::new();
        catalog.insert("Position", Source::Dictionary);
        catalog
    }

    #[test]
    fn a_hash_with_no_candidate_is_unresolved() {
        assert_eq!(catalog().status(0x1234_5678), Status::Unresolved);
        assert!(Catalog::new().lookup(0x1234_5678).is_empty());
    }

    #[test]
    fn one_text_is_a_unique_candidate() {
        let catalog = catalog();
        assert_eq!(catalog.status(0x0c92_8991), Status::Unique);
        assert_eq!(catalog.lookup(0x0c92_8991)[0].text, "Position".to_string());
    }

    #[test]
    fn the_original_case_is_kept_and_case_is_significant() {
        let mut catalog = Catalog::new();
        catalog.insert("Position", Source::Dictionary);
        catalog.insert("position", Source::Executable);
        // Two spellings hash differently, so they are two hashes.
        assert_eq!(catalog.len(), 2);
        assert_eq!(
            catalog.lookup(identifier_hash(b"Position"))[0].text,
            "Position"
        );
        assert_eq!(
            catalog.lookup(identifier_hash(b"position"))[0].text,
            "position"
        );
    }

    #[test]
    fn a_collision_keeps_both_texts_and_is_ambiguous() {
        // A constructed 32-bit collision: both spellings are the same
        // identifier hash. A catalog must never pick one.
        let (first, second) = ("aqaa", "elue");
        assert_eq!(identifier_hash(first.as_bytes()), 0x18be_d31f);
        assert_eq!(identifier_hash(second.as_bytes()), 0x18be_d31f);
        let mut catalog = Catalog::new();
        catalog.insert(first, Source::Dictionary);
        catalog.insert(second, Source::Executable);
        let resolution = catalog.resolve(0x18be_d31f);
        assert_eq!(resolution.status(), Status::Ambiguous);
        match resolution {
            Resolution::Ambiguous(candidates) => {
                let texts: Vec<&str> = candidates
                    .iter()
                    .map(|candidate| candidate.text.as_str())
                    .collect();
                assert_eq!(texts, [first, second]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_same_text_from_two_sources_stays_unique_and_keeps_both_sources() {
        let mut catalog = Catalog::new();
        catalog.insert("Position", Source::Dictionary);
        catalog.insert("Position", Source::Executable);
        assert_eq!(catalog.status(0x0c92_8991), Status::Unique);
        assert_eq!(
            catalog.lookup(0x0c92_8991)[0].sources,
            [Source::Dictionary, Source::Executable]
        );
    }

    #[test]
    fn an_adjudicated_identity_is_verified_and_needs_its_basis() {
        let mut catalog = Catalog::new();
        assert!(!catalog.insert_adjudicated(0x0c92_8991, "Position", "  "));
        // A text that does not reproduce the hash is refused.
        assert!(!catalog.insert_adjudicated(0x0c92_8991, "position", "stated"));
        assert_eq!(catalog.status(0x0c92_8991), Status::Unresolved);
        assert!(catalog.insert_adjudicated(
            0x0c92_8991,
            "Position",
            "the field is stored in the same order as the documented previous generation"
        ));
        assert_eq!(catalog.status(0x0c92_8991), Status::Verified);
        assert!(catalog.lookup(0x0c92_8991)[0].verified());
    }

    #[test]
    fn a_candidate_that_is_not_adjudicated_is_never_verified() {
        let catalog = catalog();
        assert_eq!(catalog.status(0x0c92_8991), Status::Unique);
        assert!(!catalog.lookup(0x0c92_8991)[0].verified());
    }

    #[test]
    fn an_inventory_bound_insert_keeps_only_matching_texts() {
        let mut inventory = Inventory::new();
        inventory.insert(0x0c92_8991, Category::Field, 3);
        let mut catalog = Catalog::new();
        assert_eq!(
            catalog.insert_in(&inventory, "Position", Source::OdrpText),
            Some(0x0c92_8991)
        );
        assert_eq!(
            catalog.insert_in(&inventory, "Chevrolet", Source::OdrpText),
            None
        );
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog.candidates(), 1);
    }

    #[test]
    fn the_text_form_round_trips_through_its_parser() {
        let mut catalog = Catalog::new();
        catalog.insert("Position", Source::Dictionary);
        catalog.insert("Position", Source::Executable);
        catalog.insert("Flags", Source::OdrpText);
        catalog.insert_adjudicated(0x6098_a50e, "Key", "the value table orders it first");
        let text = catalog.to_text();
        assert!(text.starts_with("# leonida-forge-schema-names: 1\n# domain: metadata32\n"));
        let parsed = Catalog::parse(text.as_bytes()).expect("a schema name file");
        assert_eq!(parsed, catalog);
        assert_eq!(parsed.status(0x6098_a50e), Status::Verified);
    }

    #[test]
    fn the_parser_refuses_a_wrong_domain_and_a_foreign_hash() {
        let header =
            "# leonida-forge-schema-names: 1\n# domain: key32\n0x0C928991\tPosition\tdictionary\n";
        assert!(Catalog::parse(header.as_bytes()).is_err());
        let wrong = "# leonida-forge-schema-names: 1\n# domain: metadata32\n0x0C928992\tPosition\tdictionary\n";
        assert!(Catalog::parse(wrong.as_bytes()).is_err());
        let no_basis = "# leonida-forge-schema-names: 1\n# domain: metadata32\n0x0C928991\tPosition\tadjudicated\n";
        assert!(Catalog::parse(no_basis.as_bytes()).is_err());
    }

    #[test]
    fn a_file_the_parser_accepts_is_detected_as_a_schema_file() {
        // `parse` allows comment lines above the declaration, so the detector
        // must too, or a valid name file is loaded as an archive table.
        let with_comment =
            "# written by hand\n\n# leonida-forge-schema-names: 1\n# domain: metadata32\n";
        assert!(Catalog::parse(with_comment.as_bytes()).is_ok());
        assert!(is_catalog(with_comment.as_bytes()));
        assert!(is_catalog(
            b"\xEF\xBB\xBF# leonida-forge-schema-names: 1\n# domain: metadata32\n"
        ));
        assert!(!is_catalog(b"data/effects/vfxglassinfo.zmt\n"));
        assert!(!is_catalog(b"# an archive name list\ndata/x.zmt\n"));
    }

    #[test]
    fn a_candidate_the_cap_drops_is_not_reported_as_stored() {
        // `store` is the single path every source goes through, so filling one
        // hash past the cap is the case an adjudicated insert has to report.
        let hash = 0x0c92_8991;
        let mut catalog = Catalog::new();
        for index in 0..MAX_CANDIDATES_PER_HASH {
            assert!(catalog.store(
                hash,
                &format!("alternative{index}"),
                Source::Executable,
                None
            ));
        }
        assert_eq!(catalog.lookup(hash).len(), MAX_CANDIDATES_PER_HASH);
        assert!(!catalog.insert_adjudicated(hash, "Position", "stated"));
        assert!(catalog.truncated());
    }

    #[test]
    fn the_text_form_is_sorted_and_deduplicated() {
        let mut catalog = Catalog::new();
        catalog.insert("Position", Source::Executable);
        catalog.insert("Position", Source::Executable);
        catalog.insert("Flags", Source::Dictionary);
        let text = catalog.to_text();
        let records: Vec<&str> = text.lines().filter(|line| !line.starts_with('#')).collect();
        assert_eq!(
            records,
            [
                "0x0C928991\tPosition\texecutable",
                "0x4B621302\tFlags\tdictionary"
            ]
        );
    }

    #[test]
    fn a_name_table_offers_its_components_and_stems() {
        let table = StringTable::parse(b"data/effects/vfxglassinfo.zmt\n", false);
        let catalog = Catalog::from_table(&table);
        assert_eq!(
            catalog.lookup(identifier_hash(b"vfxglassinfo"))[0].text,
            "vfxglassinfo".to_string()
        );
        assert_eq!(
            catalog.lookup(identifier_hash(b"vfxglassinfo.zmt")).len(),
            1
        );
    }

    #[test]
    fn an_offer_that_repeats_is_stored_once() {
        let mut catalog = Catalog::new();
        catalog.insert("Position", Source::Dictionary);
        catalog.insert("Position", Source::Dictionary);
        assert_eq!(catalog.lookup(0x0c92_8991).len(), 1);
        assert_eq!(catalog.lookup(0x0c92_8991)[0].sources.len(), 1);
    }

    #[test]
    fn the_source_order_decides_who_is_credited_first() {
        let mut inventory = Inventory::new();
        inventory.insert(0x0c92_8991, Category::Field, 2);
        let mut catalog = Catalog::new();
        catalog.insert("Position", Source::Executable);
        catalog.insert("Position", Source::Dictionary);
        let contributions = catalog.contributions(&inventory);
        let by_source = |source: Source| {
            contributions
                .iter()
                .find(|entry| entry.source == source)
                .cloned()
                .expect("the source has an entry")
        };
        assert_eq!(by_source(Source::Dictionary).first, 1);
        assert_eq!(by_source(Source::Dictionary).first_occurrences, 2);
        assert_eq!(by_source(Source::Executable).corroborated, 1);
        assert_eq!(by_source(Source::Executable).first, 0);
        assert_eq!(by_source(Source::OdrpText).texts, 0);
    }
}
