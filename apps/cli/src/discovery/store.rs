//! Durable state for one archive-wide discovery run.
//!
//! The store is the only analysis state that outlives an extraction: it holds
//! the discovered keys, the string candidates, the matching indexes and the
//! per-archive and per-entry outcome. Matching is a set join over indexed
//! namespaces, so a string found before its key and a key found before its
//! string end in the same result. Both joins are driven by a watermark, so a
//! batch only touches the rows it added.
//!
//! A table-level unique constraint makes every insert idempotent. Rescanning
//! an interrupted archive deletes its entries and hashes; candidates are
//! shared by the whole run and are never deleted by one archive's failure.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use lforge_rage9::rpf::names::{
    Class, HashCandidate, Key, Use, candidate_variants, hash_variant, path_like,
};
use lforge_rage9::schema::hash::identifier_hash;
use rusqlite::{Connection, OptionalExtension, params};

/// The schema of every document this command writes.
pub const DOCUMENT_SCHEMA: &str = "leonida-forge.discovery/1";

const SCHEMA_VERSION: i64 = 4;
/// The extraction and matching rules that a checkpoint depends on. A run
/// recorded with another value is invalidated before it is extended.
pub const PIPELINE_VERSION: i64 = 4;

const SCHEMA_SQL: &str = "
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS run (
    id                 INTEGER PRIMARY KEY,
    root               TEXT NOT NULL,
    started_at         TEXT NOT NULL,
    finished_at        TEXT,
    status             TEXT NOT NULL,
    active_seconds     REAL NOT NULL DEFAULT 0,
    pipeline           INTEGER NOT NULL DEFAULT 0,
    roots              TEXT NOT NULL DEFAULT '',
    inventory_complete INTEGER NOT NULL DEFAULT 0,
    excluded_short     INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS archive (
    id             INTEGER PRIMARY KEY,
    run            INTEGER NOT NULL REFERENCES run(id),
    logical_path   TEXT NOT NULL,
    format         TEXT NOT NULL,
    depth          INTEGER NOT NULL,
    parent_entry   INTEGER REFERENCES entry(id),
    status         TEXT NOT NULL,
    reason         TEXT,
    entries        INTEGER NOT NULL DEFAULT 0,
    bytes          INTEGER NOT NULL DEFAULT 0,
    updated_at     TEXT NOT NULL,
    root           INTEGER NOT NULL DEFAULT 0,
    input_size     INTEGER,
    input_mtime    INTEGER,
    UNIQUE (run, logical_path)
);

CREATE INDEX IF NOT EXISTS archive_parent ON archive(run, parent_entry);
CREATE INDEX IF NOT EXISTS archive_root ON archive(run, root, status);

CREATE TABLE IF NOT EXISTS root_input (
    run        INTEGER NOT NULL REFERENCES run(id),
    path       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    size       INTEGER,
    mtime      INTEGER,
    status     TEXT NOT NULL,
    reason     TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (run, path)
);

CREATE TABLE IF NOT EXISTS entry (
    id           INTEGER PRIMARY KEY,
    archive      INTEGER NOT NULL REFERENCES archive(id),
    ordinal      INTEGER NOT NULL,
    kind         TEXT NOT NULL,
    name         TEXT,
    type_id      INTEGER,
    logical_path TEXT NOT NULL,
    size         INTEGER,
    format       TEXT,
    status       TEXT NOT NULL,
    stage        TEXT,
    reason       TEXT,
    strings      INTEGER NOT NULL DEFAULT 0,
    hashes       INTEGER NOT NULL DEFAULT 0,
    rejected     INTEGER NOT NULL DEFAULT 0,
    bytes        INTEGER NOT NULL DEFAULT 0,
    UNIQUE (archive, kind, ordinal)
);

CREATE INDEX IF NOT EXISTS entry_status ON entry(archive, status);

CREATE TABLE IF NOT EXISTS hash (
    id         INTEGER PRIMARY KEY,
    run        INTEGER NOT NULL REFERENCES run(id),
    namespace  TEXT NOT NULL,
    value      TEXT NOT NULL,
    entry      INTEGER REFERENCES entry(id),
    method     TEXT NOT NULL,
    field      TEXT NOT NULL DEFAULT '',
    confidence TEXT NOT NULL,
    row_type   INTEGER,
    width      INTEGER NOT NULL DEFAULT 64,
    kind       TEXT NOT NULL DEFAULT 'stored'
);

CREATE UNIQUE INDEX IF NOT EXISTS hash_identity ON hash(run, namespace, value, entry, method, field);

CREATE TABLE IF NOT EXISTS candidate (
    id        INTEGER PRIMARY KEY,
    run       INTEGER NOT NULL REFERENCES run(id),
    text      TEXT NOT NULL,
    path_like INTEGER NOT NULL,
    UNIQUE (run, text)
);

CREATE TABLE IF NOT EXISTS occurrence (
    id        INTEGER PRIMARY KEY,
    run       INTEGER NOT NULL REFERENCES run(id),
    candidate INTEGER NOT NULL REFERENCES candidate(id),
    entry     INTEGER NOT NULL REFERENCES entry(id),
    origin    TEXT NOT NULL,
    format    TEXT NOT NULL,
    UNIQUE (run, candidate, entry, origin)
);

CREATE INDEX IF NOT EXISTS occurrence_entry ON occurrence(entry);

-- A reset deletes an archive's hashes by entry, and the foreign key from
-- entry checks the same column. Without this index one reset of a large nested
-- archive scans the whole hash table once per deleted entry.
CREATE INDEX IF NOT EXISTS hash_entry ON hash(entry);

CREATE TABLE IF NOT EXISTS match (
    run         INTEGER NOT NULL REFERENCES run(id),
    namespace   TEXT NOT NULL,
    value       TEXT NOT NULL,
    candidate   INTEGER NOT NULL REFERENCES candidate(id),
    variant     TEXT NOT NULL,
    text        TEXT NOT NULL,
    hash_method TEXT NOT NULL,
    row_type    INTEGER
);

-- The evidence a match records. A row type the entry did not carry is unknown,
-- and SQLite treats each NULL as distinct, so it is mapped to a value no type
-- uses: without that a repeated sweep would record the same match again.
CREATE UNIQUE INDEX IF NOT EXISTS match_identity
    ON match(run, namespace, value, candidate, variant, hash_method, ifnull(row_type, -1));
";

/// One status a run, archive or entry can have.
pub mod status {
    pub const PENDING: &str = "pending";
    pub const SCANNING: &str = "scanning";
    pub const COMPLETE: &str = "complete";
    /// Every entry was handled, and at least one failed or was unsupported.
    pub const COMPLETE_WITH_FAILURES: &str = "complete_with_failures";
    pub const FAILED: &str = "failed";
    pub const SCANNED: &str = "scanned";
}

#[derive(Debug, Clone)]
pub struct RunRow {
    pub id: i64,
    pub root: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    pub active_seconds: f64,
    pub pipeline: i64,
    pub roots: String,
    pub inventory_complete: bool,
    /// Sequences shorter than the scanner's minimum length, which were never
    /// candidates and are not counted as rejections.
    pub excluded_short: u64,
}

/// One text candidate with the context it was found in.
#[derive(Debug, Clone, Copy)]
pub struct TextCandidate<'a> {
    pub text: &'a str,
    pub origin: &'static str,
    pub format: &'static str,
}

/// The namespace a discovered value belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    /// The algorithm and namespace are established.
    Known(Class),
    /// A metadata identifier: 32 bits, case-sensitive Jenkins one-at-a-time in
    /// its own domain. It never shares a value with a path key.
    Metadata32,
    /// A stored value whose algorithm is not established, with its width in
    /// bits. It is kept as evidence and never matches a candidate.
    Unclassified(u8),
}

impl Namespace {
    pub fn name(self) -> &'static str {
        match self {
            Namespace::Known(class) => class.namespace(),
            Namespace::Metadata32 => "metadata32",
            Namespace::Unclassified(_) => "unclassified",
        }
    }

    pub fn width(self) -> u8 {
        match self {
            Namespace::Known(class) => class.width() as u8 * 4,
            Namespace::Metadata32 => 32,
            Namespace::Unclassified(width) => width,
        }
    }

    pub fn canonical(self, value: u64) -> String {
        match self.width() {
            64 => format!("0x{value:016X}"),
            _ => format!("0x{value:08X}"),
        }
    }
}

impl From<Class> for Namespace {
    fn from(class: Class) -> Self {
        Namespace::Known(class)
    }
}

/// One key discovered in an entry, with the evidence for it.
#[derive(Debug, Clone)]
pub struct NewHash {
    pub namespace: Namespace,
    pub value: u64,
    pub method: String,
    pub field: Option<String>,
    /// `stored`, `reference`, `literal`, `unclassified` or `baseline`.
    pub confidence: &'static str,
    pub row_type: Option<u8>,
}

impl NewHash {
    pub fn stored(key: Key, method: &str, row_type: Option<u8>) -> Self {
        Self {
            namespace: Namespace::Known(key.class()),
            value: key.value(),
            method: method.to_string(),
            field: None,
            confidence: "stored",
            row_type,
        }
    }

    /// A stored value in a field whose algorithm the archive did not
    /// establish.
    #[allow(dead_code)]
    pub fn unclassified(width: u8, value: u64, method: &str, row_type: Option<u8>) -> Self {
        Self {
            namespace: Namespace::Unclassified(width),
            value,
            method: method.to_string(),
            field: None,
            confidence: "unclassified",
            row_type,
        }
    }

    /// A value whose width places it in a namespace but whose field the
    /// archive did not establish. A name is only written for it when the text
    /// reproduces the value, so it widens discovery without claiming a class.
    pub fn candidate(key: Key, method: &str, row_type: Option<u8>) -> Self {
        Self {
            namespace: Namespace::Known(key.class()),
            value: key.value(),
            method: method.to_string(),
            field: None,
            confidence: "candidate",
            row_type,
        }
    }

    /// A metadata identifier read from a decoded structure. `field` names the
    /// structure position it came from, and `confidence` separates a name
    /// position from a reference that points at one.
    pub fn metadata(value: u32, method: &str, field: &str, confidence: &'static str) -> Self {
        Self {
            namespace: Namespace::Metadata32,
            value: u64::from(value),
            method: method.to_string(),
            field: Some(field.to_string()),
            confidence,
            row_type: None,
        }
    }

    /// How the value was established: `stored`, `reference`, `literal`,
    /// `unclassified` or `baseline`.
    pub fn kind(&self) -> &'static str {
        self.confidence
    }
}

impl From<&HashCandidate> for NewHash {
    fn from(value: &HashCandidate) -> Self {
        Self {
            namespace: Namespace::Known(value.key.class()),
            value: value.key.value(),
            method: value.method.to_string(),
            field: value.field.clone(),
            confidence: "literal",
            row_type: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub archives_discovered: u64,
    pub archives_completed: u64,
    pub archives_with_failures: u64,
    pub archives_failed: u64,
    pub archives_pending: u64,
    pub nested_archives: u64,
    pub entries_discovered: u64,
    pub entries_scanned: u64,
    pub entries_failed: u64,
    pub entries_unsupported: u64,
    pub entries_pending: u64,
    pub roots: u64,
    pub roots_complete: u64,
    pub roots_failed: u64,
    pub bytes: u64,
    pub hashes: u64,
    pub unique_hashes: u64,
    pub unique_hash64: u64,
    pub unique_key32: u64,
    pub unclassified_values: u64,
    pub candidate_keys: u64,
    pub baseline_keys: u64,
    pub hashes_by_method: BTreeMap<String, u64>,
    pub hashes_by_confidence: BTreeMap<String, u64>,
    pub strings: u64,
    /// Byte runs at least the minimum length that the shape policy rejected.
    pub strings_rejected: u64,
    /// Byte runs shorter than the minimum length, which were never candidates.
    pub excluded_short: u64,
    pub path_like_strings: u64,
    pub matched_strings: u64,
    pub matches: u64,
    pub matched_keys: u64,
    pub matched_baseline_keys: u64,
    pub named_keys: u64,
    pub filename_keys: u64,
    pub string_keys: u64,
    pub unnamed_keys: u64,
    pub name_records: u64,
    pub string_records: u64,
    pub ambiguous_keys: u64,
    pub collisions: u64,
    pub resolved_hashes: u64,
    pub unresolved_hashes: u64,
    /// Distinct 32-bit metadata identifiers, and how many of them a text
    /// reproduced. They are not path keys and never enter the LUT.
    pub metadata_hashes: u64,
    pub metadata_matched: u64,
    pub failures: u64,
}

#[derive(Debug, Clone)]
pub struct FailureRow {
    pub archive: String,
    pub entry: Option<String>,
    pub kind: String,
    pub stage: String,
    pub reason: String,
    pub status: String,
}

/// One input path the run was asked to analyse.
#[derive(Debug, Clone)]
pub struct RootSpec {
    pub path: String,
    pub kind: &'static str,
    pub size: Option<u64>,
    pub mtime: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct RootRow {
    pub path: String,
    pub kind: String,
    pub size: Option<u64>,
    pub mtime: Option<i64>,
    pub status: String,
    pub reason: Option<String>,
}

/// Size and modification time of one root file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputIdentity {
    pub size: u64,
    pub mtime: i64,
}

pub struct Store {
    conn: Connection,
    run: RunRow,
    pending: Pending,
    /// The keys this run stored, indexed for matching. Only a writing store
    /// has it; see `keys_loaded`.
    keys: KeyIndex,
    /// Whether `keys` was read from the state. Reading the index costs one pass
    /// over every occurrence the run stored, so a command that only reads the
    /// state does not pay it.
    keys_loaded: bool,
    /// Time spent writing batches to the state.
    flush_seconds: f64,
    /// Held for the life of a writing store; the operating system releases it
    /// when the process exits.
    _lock: Option<fs::File>,
}

/// One extracted text, shared by every occurrence of it in a batch.
struct BatchText {
    text: String,
    path_like: bool,
}

/// One occurrence of a batch text in one entry.
struct BatchOccurrence {
    text: usize,
    entry: i64,
    origin: &'static str,
    format: &'static str,
}

/// Discoveries waiting for the next write. Bounded by count and by text bytes,
/// so a payload of dense text cannot grow the queue without limit.
#[derive(Default)]
struct Pending {
    texts: Vec<BatchText>,
    index: std::collections::HashMap<String, usize>,
    occurrences: Vec<BatchOccurrence>,
    hashes: Vec<(i64, NewHash)>,
    text_bytes: usize,
}

/// What one flush committed.
#[derive(Debug, Clone, Copy, Default)]
pub struct Flushed {
    pub new_candidates: u64,
    /// Matches the batch's texts found in the keys the run holds.
    pub new_matches: u64,
    pub occurrences: u64,
    pub new_hashes: u64,
}

/// The namespace a stored key belongs to, as one byte. The four namespaces are
/// fixed; anything else is kept apart so it can never match a candidate.
const NAMESPACE_HASH64: u8 = 0;
const NAMESPACE_KEY32: u8 = 1;
const NAMESPACE_METADATA32: u8 = 2;
const NAMESPACE_OTHER: u8 = 3;

fn namespace_byte(name: &str) -> u8 {
    match name {
        "hash64" => NAMESPACE_HASH64,
        "key32" => NAMESPACE_KEY32,
        "metadata32" => NAMESPACE_METADATA32,
        _ => NAMESPACE_OTHER,
    }
}

fn namespace_name(byte: u8) -> &'static str {
    match byte {
        NAMESPACE_HASH64 => "hash64",
        NAMESPACE_KEY32 => "key32",
        NAMESPACE_METADATA32 => "metadata32",
        _ => "unclassified",
    }
}

/// How one stored key was established: the method that found it and the row
/// type it came from. Both belong to the key's identity, because a match
/// record says which evidence addressed the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct KeyEvidence {
    method: u32,
    row_type: Option<u8>,
}

/// The run's stored keys, indexed for matching.
///
/// Every candidate is hashed into three namespaces to find out whether an entry
/// stored that value. That comparison used to be a join against one stored row
/// per hashed variant, which meant writing and indexing millions of rows to
/// answer a question the keys themselves can answer: they are few, they only
/// grow, and they fit in memory. Nothing hashed is stored any more.
#[derive(Debug, Default)]
struct KeyIndex {
    /// The evidence per `(namespace, value)`. More than one method can address
    /// the same value, and each is reported separately.
    keys: std::collections::HashMap<(u8, u64), Vec<KeyEvidence>>,
    /// The method names, interned so a key holds an index instead of a string.
    methods: Vec<String>,
    /// How many keys were indexed, for the counters that report coverage.
    indexed: u64,
}

impl KeyIndex {
    fn method_id(&mut self, method: &str) -> u32 {
        if let Some(index) = self.methods.iter().position(|known| known == method) {
            return index as u32;
        }
        self.methods.push(method.to_string());
        (self.methods.len() - 1) as u32
    }

    fn method_name(&self, id: u32) -> &str {
        self.methods
            .get(id as usize)
            .map(String::as_str)
            .unwrap_or("")
    }

    fn insert(&mut self, namespace: u8, value: u64, method: &str, row_type: Option<u8>) {
        let evidence = KeyEvidence {
            method: self.method_id(method),
            row_type,
        };
        let slot = self.keys.entry((namespace, value)).or_default();
        if slot.contains(&evidence) {
            return;
        }
        slot.push(evidence);
        self.indexed += 1;
    }

    fn evidence(&self, namespace: u8, value: u64) -> &[KeyEvidence] {
        self.keys
            .get(&(namespace, value))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Reads every key the run already stored. A resumed invocation needs the
    /// keys earlier invocations found, or it would match only what it discovers.
    fn load(conn: &Connection, run: i64) -> Result<Self, String> {
        let mut index = Self::default();
        let mut statement = conn
            .prepare(
                "SELECT namespace, value, method, row_type FROM hash
                  WHERE run = ?1 AND namespace != 'unclassified'",
            )
            .map_err(|err| format!("cannot prepare the key query: {err}"))?;
        let rows = statement
            .query_map(params![run], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            })
            .map_err(|err| format!("cannot read the keys: {err}"))?;
        for row in rows {
            let (namespace, value, method, row_type) =
                row.map_err(|err| format!("cannot read a key: {err}"))?;
            let Some(value) = parse_key_value(&value) else {
                continue;
            };
            index.insert(
                namespace_byte(&namespace),
                value,
                &method,
                row_type.and_then(|value| u8::try_from(value).ok()),
            );
        }
        Ok(index)
    }
}

/// The number a stored key's canonical text holds, or `None` when it is not a
/// hexadecimal literal.
fn parse_key_value(text: &str) -> Option<u64> {
    let body = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    u64::from_str_radix(body, 16).ok()
}

/// A key as the state spells it, at its namespace's width.
fn canonical_key(namespace: u8, value: u64) -> String {
    if namespace == NAMESPACE_HASH64 {
        format!("0x{value:016X}")
    } else {
        format!("0x{value:08X}")
    }
}

/// Whether one of our own functions reproduces the record's value from its name.
fn record_matches_own_hash(record: &ExternalRecord) -> bool {
    match record.namespace {
        Namespace::Known(class) => candidate_variants(&record.text)
            .iter()
            .filter_map(|variant| hash_variant(variant, class))
            .any(|key| key.value() == record.value),
        Namespace::Metadata32 => u64::from(identifier_hash(record.text.as_bytes())) == record.value,
        Namespace::Unclassified(_) => false,
    }
}

/// One key and the name a source outside this installation attributes to it.
#[derive(Debug, Clone)]
pub struct ExternalRecord {
    pub text: String,
    pub namespace: Namespace,
    pub value: u64,
}

/// What one import added.
#[derive(Debug, Default, Clone, Copy)]
pub struct ImportCounts {
    pub records: u64,
    /// Records whose value the run does not hold.
    pub unknown: u64,
    /// Records whose value the installation itself had already stored.
    pub observed: u64,
    /// Texts the run did not hold before.
    pub new_texts: u64,
    /// Records whose value one of our own functions reproduces from the name.
    pub consistent: u64,
    pub matches: u64,
}

/// How many candidates one sweep batch tests.
const SWEEP_BATCH: usize = 20_000;

/// Adds every way `text` addresses a stored key to `found`.
///
/// The variants are the same bounded set the export uses, and the metadata
/// identifier is the case-sensitive function over the whole text. A variant
/// that addresses nothing is simply not recorded.
fn find_matches(keys: &KeyIndex, candidate: i64, text: &str, found: &mut Vec<FoundMatch>) {
    for variant in candidate_variants(text) {
        for class in [Class::Hash64, Class::Key32] {
            let Some(key) = hash_variant(&variant, class) else {
                continue;
            };
            let namespace = namespace_byte(class.namespace());
            for evidence in keys.evidence(namespace, key.value()) {
                found.push(FoundMatch {
                    namespace,
                    value: key.value(),
                    candidate,
                    variant: variant.kind.text(),
                    text: variant.display.clone(),
                    evidence: *evidence,
                });
            }
        }
    }
    // A metadata identifier is a different function over a different
    // domain: no case folding, the whole text and nothing else. Its variant
    // name keeps it out of the filename records, which only read `exact`
    // and `stem`.
    let identifier = u64::from(identifier_hash(text.as_bytes()));
    for evidence in keys.evidence(NAMESPACE_METADATA32, identifier) {
        found.push(FoundMatch {
            namespace: NAMESPACE_METADATA32,
            value: identifier,
            candidate,
            variant: "identity",
            text: text.to_string(),
            evidence: *evidence,
        });
    }
}

/// One match a batch found, ready for insertion.
struct FoundMatch {
    namespace: u8,
    value: u64,
    candidate: i64,
    variant: &'static str,
    text: String,
    evidence: KeyEvidence,
}

/// The most texts, text bytes, occurrences and hashes one write holds.
const BATCH_TEXTS: usize = 100_000;
const BATCH_BYTES: usize = 32 * 1024 * 1024;
const BATCH_OCCURRENCES: usize = 400_000;
const BATCH_HASHES: usize = 100_000;

/// The most the write-ahead log may keep on disk once a checkpoint resets it.
///
/// Left to the SQLite default the log is reused at its high-water mark and
/// never shrinks, so one long stretch of pinned readers leaves a multi-gigabyte
/// file behind. This caps the file at 256 MiB.
const JOURNAL_LIMIT: i64 = 256 * 1024 * 1024;

/// How often a checkpoint that found a reader retries before giving up.
const CHECKPOINT_ATTEMPTS: usize = 3;

impl Store {
    /// Opens or creates the state file and selects a run.
    ///
    /// With `root`, an unfinished run in the file is resumed unless `new_run`
    /// is set, so several invocations can add archives to one analysis. With
    /// `new_run`, a new run is started and `root` is its label. Without
    /// `root`, the most recent run is selected. `write` declares that the
    /// caller extends the run, which allows a pipeline mismatch to invalidate
    /// the derived rows.
    pub fn open(
        state: &Path,
        root: Option<&Path>,
        new_run: bool,
        write: bool,
    ) -> Result<Self, String> {
        if let Some(parent) = state.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
        }
        let lock = if write {
            Some(acquire_lock(state)?)
        } else {
            None
        };
        let conn = Connection::open(state)
            .map_err(|err| format!("cannot open {}: {err}", state.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|err| format!("cannot set WAL mode: {err}"))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|err| format!("cannot set synchronous mode: {err}"))?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|err| format!("cannot enable foreign keys: {err}"))?;
        conn.pragma_update(None, "cache_size", -131_072)
            .map_err(|err| format!("cannot set the page cache: {err}"))?;
        conn.pragma_update(None, "wal_autocheckpoint", 4_000)
            .map_err(|err| format!("cannot set the checkpoint interval: {err}"))?;
        conn.pragma_update(None, "journal_size_limit", JOURNAL_LIMIT)
            .map_err(|err| format!("cannot set the journal size limit: {err}"))?;
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|err| format!("cannot create the state schema: {err}"))?;
        let version: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|err| format!("cannot read the schema version: {err}"))?;
        match version.as_deref() {
            Some(version) if version == SCHEMA_VERSION.to_string() => {}
            Some("1" | "2") => {
                migrate(&conn)?;
                conn.execute(
                    "UPDATE meta SET value = ?1 WHERE key = 'schema'",
                    params![SCHEMA_VERSION.to_string()],
                )
                .map_err(|err| format!("cannot record the schema version: {err}"))?;
            }
            Some(version) => {
                return Err(format!(
                    "the state file uses schema {version}; this build writes {SCHEMA_VERSION}"
                ));
            }
            None => {
                migrate(&conn)?;
                conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('schema', ?1)",
                    params![SCHEMA_VERSION.to_string()],
                )
                .map_err(|err| format!("cannot record the schema version: {err}"))?;
            }
        }
        ensure_hash_identity(&conn)?;
        let run = match root {
            Some(root) => {
                let root_text = root.to_string_lossy().into_owned();
                let existing = if new_run {
                    None
                } else {
                    find_unfinished(&conn)?
                };
                match existing {
                    Some(run) => run,
                    None => create_run(&conn, &root_text)?,
                }
            }
            None => latest_run(&conn)?
                .ok_or_else(|| format!("{} holds no discovery run", state.display()))?,
        };
        let mut store = Self {
            conn,
            run,
            pending: Pending::default(),
            keys: KeyIndex::default(),
            keys_loaded: false,
            flush_seconds: 0.0,
            _lock: lock,
        };
        if write {
            store.keys = KeyIndex::load(&store.conn, store.run.id)?;
            store.keys_loaded = true;
            store.invalidate_other_pipeline()?;
        }
        Ok(store)
    }

    /// An empty store for tests.
    #[cfg(test)]
    pub fn in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|err| format!("cannot open an in-memory database: {err}"))?;
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|err| format!("cannot create the state schema: {err}"))?;
        ensure_hash_identity(&conn)?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema', ?1)",
            params![SCHEMA_VERSION.to_string()],
        )
        .map_err(|err| format!("cannot record the schema version: {err}"))?;
        let run = create_run(&conn, "memory")?;
        Ok(Self {
            conn,
            run,
            pending: Pending::default(),
            keys: KeyIndex::default(),
            keys_loaded: true,
            flush_seconds: 0.0,
            _lock: None,
        })
    }

    /// Removes every derived row when the run was written by another pipeline
    /// version, so no result mixes incompatible rules.
    fn invalidate_other_pipeline(&mut self) -> Result<(), String> {
        if self.run.pipeline == PIPELINE_VERSION {
            return Ok(());
        }
        let had_rows: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM archive WHERE run = ?1",
                params![self.run.id],
                |row| row.get(0),
            )
            .map_err(|err| format!("cannot inspect the run: {err}"))?;
        if had_rows > 0 {
            let tx = self
                .conn
                .transaction()
                .map_err(|err| format!("cannot begin the invalidation: {err}"))?;
            for statement in [
                "DELETE FROM match WHERE run = ?1",
                "DELETE FROM occurrence WHERE run = ?1",
                "DELETE FROM candidate WHERE run = ?1",
                "DELETE FROM hash WHERE run = ?1 AND method != 'baseline'",
                "DELETE FROM entry WHERE archive IN (SELECT id FROM archive WHERE run = ?1)",
            ] {
                tx.execute(statement, params![self.run.id])
                    .map_err(|err| format!("cannot invalidate derived rows: {err}"))?;
            }
            tx.execute(
                "UPDATE archive SET status = 'pending', reason = NULL, entries = 0, bytes = 0, \
                 updated_at = ?2 WHERE run = ?1",
                params![self.run.id, now()],
            )
            .map_err(|err| format!("cannot reset the archives: {err}"))?;
            tx.execute(
                "UPDATE run SET pipeline = ?1, status = 'pending', finished_at = NULL, \
                 active_seconds = 0.0, inventory_complete = 0 WHERE id = ?2",
                params![PIPELINE_VERSION, self.run.id],
            )
            .map_err(|err| format!("cannot reset the run: {err}"))?;
            tx.commit()
                .map_err(|err| format!("cannot commit the invalidation: {err}"))?;
            self.conn
                .execute(
                    "INSERT INTO meta (key, value) VALUES ('invalidated_at', ?1) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![now()],
                )
                .map_err(|err| format!("cannot record the invalidation: {err}"))?;
            self.run = latest_run(&self.conn)?
                .ok_or_else(|| "the run disappeared during invalidation".to_string())?;
        } else if self.run.pipeline != PIPELINE_VERSION {
            self.conn
                .execute(
                    "UPDATE run SET pipeline = ?1 WHERE id = ?2",
                    params![PIPELINE_VERSION, self.run.id],
                )
                .map_err(|err| format!("cannot stamp the run pipeline: {err}"))?;
            self.run.pipeline = PIPELINE_VERSION;
        }
        Ok(())
    }

    pub fn run(&self) -> &RunRow {
        &self.run
    }

    pub fn finish_run(&mut self, status: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE run SET finished_at = ?1, status = ?2 WHERE id = ?3",
                params![now(), status, self.run.id],
            )
            .map_err(|err| format!("cannot finish the run: {err}"))?;
        self.run.finished_at = Some(now());
        self.run.status = status.to_string();
        Ok(())
    }

    /// Adds the time this invocation spent working, so the reported duration
    /// excludes the gaps between resumed invocations.
    pub fn add_active(&mut self, seconds: f64) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE run SET active_seconds = active_seconds + ?1 WHERE id = ?2",
                params![seconds.max(0.0), self.run.id],
            )
            .map_err(|err| format!("cannot record the active time: {err}"))?;
        self.run.active_seconds += seconds.max(0.0);
        Ok(())
    }

    /// Records how many byte runs this invocation excluded for being shorter
    /// than the scanner's minimum length. They were never candidates, so they
    /// are a limit rather than a filter and are counted apart from rejections.
    pub fn add_excluded_short(&mut self, count: u64) -> Result<(), String> {
        if count == 0 {
            return Ok(());
        }
        self.conn
            .execute(
                "UPDATE run SET excluded_short = excluded_short + ?1 WHERE id = ?2",
                params![count as i64, self.run.id],
            )
            .map_err(|err| format!("cannot record the excluded runs: {err}"))?;
        self.run.excluded_short += count;
        Ok(())
    }

    /// Records the inputs this invocation was asked to analyse. Root identity
    /// is the input size and modification time; a change resets the root.
    pub fn record_roots(
        &mut self,
        roots: &[RootSpec],
        inventory_complete: bool,
    ) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT INTO root_input
                       (run, path, kind, size, mtime, status, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT (run, path) DO UPDATE SET
                       kind = excluded.kind,
                       status = CASE
                         WHEN root_input.size IS NOT excluded.size
                           OR root_input.mtime IS NOT excluded.mtime THEN ?6
                         ELSE root_input.status END,
                       reason = CASE
                         WHEN root_input.size IS NOT excluded.size
                           OR root_input.mtime IS NOT excluded.mtime THEN NULL
                         ELSE root_input.reason END,
                       size = excluded.size,
                       mtime = excluded.mtime,
                       updated_at = excluded.updated_at",
                )
                .map_err(|err| format!("cannot prepare a root insert: {err}"))?;
            for root in roots {
                insert
                    .execute(params![
                        self.run.id,
                        root.path,
                        root.kind,
                        root.size.map(|value| value as i64),
                        root.mtime,
                        status::PENDING,
                        now()
                    ])
                    .map_err(|err| format!("cannot record a root: {err}"))?;
            }
        }
        tx.execute(
            "UPDATE run SET roots = ?1, inventory_complete = ?2 WHERE id = ?3",
            params![
                roots
                    .iter()
                    .map(|root| root.path.as_str())
                    .collect::<Vec<_>>()
                    .join("\u{0}"),
                i64::from(inventory_complete),
                self.run.id
            ],
        )
        .map_err(|err| format!("cannot record the run roots: {err}"))?;
        tx.commit()
            .map_err(|err| format!("cannot commit the roots: {err}"))?;
        self.run.inventory_complete = inventory_complete;
        self.run.roots = roots
            .iter()
            .map(|root| root.path.as_str())
            .collect::<Vec<_>>()
            .join("\u{0}");
        Ok(())
    }

    pub fn mark_root(
        &mut self,
        path: &str,
        status: &str,
        reason: Option<&str>,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE root_input SET status = ?1, reason = ?2, updated_at = ?3
                 WHERE run = ?4 AND path = ?5",
                params![status, reason, now(), self.run.id, path],
            )
            .map_err(|err| format!("cannot mark the root: {err}"))?;
        Ok(())
    }

    pub fn roots(&self) -> Result<Vec<RootRow>, String> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT path, kind, size, mtime, status, reason FROM root_input
                 WHERE run = ?1 ORDER BY path",
            )
            .map_err(|err| format!("cannot query the roots: {err}"))?;
        let rows = statement
            .query_map(params![self.run.id], |row| {
                Ok(RootRow {
                    path: row.get(0)?,
                    kind: row.get(1)?,
                    size: row.get::<_, Option<i64>>(2)?.map(|value| value as u64),
                    mtime: row.get(3)?,
                    status: row.get(4)?,
                    reason: row.get(5)?,
                })
            })
            .map_err(|err| format!("cannot read the roots: {err}"))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|err| format!("cannot read a root: {err}"))
    }

    /// Adds or reuses one archive and returns its identity and whether it was
    /// already complete. A root file whose size or modification time changed
    /// is reset before it is read again.
    pub fn ensure_archive(
        &mut self,
        logical_path: &str,
        format: &str,
        depth: usize,
        parent_entry: Option<i64>,
        root: bool,
        input: Option<InputIdentity>,
    ) -> Result<(i64, bool), String> {
        let existing: Option<(i64, String, Option<i64>, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT id, status, input_size, input_mtime FROM archive
                 WHERE run = ?1 AND logical_path = ?2",
                params![self.run.id, logical_path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|err| format!("cannot query the archive: {err}"))?;
        if let Some((id, status, size, mtime)) = existing {
            let same_input = match input {
                Some(input) => size == Some(input.size as i64) && mtime == Some(input.mtime),
                None => true,
            };
            if !same_input {
                self.begin_archive(id)?;
            }
            self.conn
                .execute(
                    "UPDATE archive SET root = MAX(root, ?1),
                       input_size = COALESCE(?2, input_size),
                       input_mtime = COALESCE(?3, input_mtime),
                       parent_entry = COALESCE(?5, parent_entry)
                     WHERE id = ?4",
                    params![
                        i64::from(root),
                        input.map(|input| input.size as i64),
                        input.map(|input| input.mtime),
                        id,
                        parent_entry
                    ],
                )
                .map_err(|err| format!("cannot update the archive input: {err}"))?;
            let complete = same_input
                && matches!(
                    status.as_str(),
                    status::COMPLETE | status::COMPLETE_WITH_FAILURES
                );
            return Ok((id, complete));
        }
        self.conn
            .execute(
                "INSERT INTO archive
                   (run, logical_path, format, depth, parent_entry, status, updated_at,
                    root, input_size, input_mtime)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    self.run.id,
                    logical_path,
                    format,
                    depth as i64,
                    parent_entry,
                    status::PENDING,
                    now(),
                    i64::from(root),
                    input.map(|input| input.size as i64),
                    input.map(|input| input.mtime)
                ],
            )
            .map_err(|err| format!("cannot record the archive: {err}"))?;
        Ok((self.conn.last_insert_rowid(), false))
    }

    /// Adds keys established elsewhere as matching targets. They carry
    /// `baseline` evidence and no entry, so they never count as discoveries.
    pub fn add_baseline(&mut self, keys: &[Key]) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO hash
                       (run, namespace, value, entry, method, field, confidence, row_type,
                        width, kind)
                     VALUES (?1, ?2, ?3, NULL, 'baseline', '', 'baseline', NULL, ?4, 'baseline')",
                )
                .map_err(|err| format!("cannot prepare a baseline insert: {err}"))?;
            for key in keys {
                insert
                    .execute(params![
                        self.run.id,
                        key.class().namespace(),
                        key.canonical(),
                        key.class().width() as i64 * 4
                    ])
                    .map_err(|err| format!("cannot insert a baseline key: {err}"))?;
            }
        }
        tx.commit()
            .map_err(|err| format!("cannot commit the baseline: {err}"))?;
        Ok(())
    }

    /// The status of the archive recorded under one logical path.
    pub fn archive_status(&self, logical_path: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row(
                "SELECT status FROM archive WHERE run = ?1 AND logical_path = ?2",
                params![self.run.id, logical_path],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| format!("cannot read the archive status: {err}"))
    }

    /// Clears an archive's entries and hashes before it is read again.
    ///
    /// Matches are derived state and stay: the candidate rows survive, and
    /// the rescan re-adds the same keys. A game file that changed between
    /// scans needs a new run for exact match state.
    pub fn begin_archive(&mut self, id: i64) -> Result<(), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        tx.execute(
            "DELETE FROM occurrence WHERE entry IN
               (SELECT id FROM entry WHERE archive = ?1)",
            params![id],
        )
        .map_err(|err| format!("cannot clear occurrences: {err}"))?;
        tx.execute(
            "DELETE FROM hash WHERE entry IN (SELECT id FROM entry WHERE archive = ?1)",
            params![id],
        )
        .map_err(|err| format!("cannot clear hashes: {err}"))?;
        // A nested archive records the entry that holds it, so the entry
        // cannot go while that reference stands. The link is restored when the
        // walk enters the nested archive again.
        tx.execute(
            "UPDATE archive SET parent_entry = NULL WHERE parent_entry IN
               (SELECT id FROM entry WHERE archive = ?1)",
            params![id],
        )
        .map_err(|err| format!("cannot release the nested archives: {err}"))?;
        tx.execute("DELETE FROM entry WHERE archive = ?1", params![id])
            .map_err(|err| format!("cannot clear entries: {err}"))?;
        tx.execute(
            "UPDATE archive SET status = ?1, reason = NULL, entries = 0, bytes = 0,
                    updated_at = ?2 WHERE id = ?3",
            params![status::SCANNING, now(), id],
        )
        .map_err(|err| format!("cannot mark the archive as scanning: {err}"))?;
        tx.commit()
            .map_err(|err| format!("cannot commit the archive reset: {err}"))?;
        Ok(())
    }

    /// Keeps a partly scanned archive and returns the ordinals it already read.
    ///
    /// Only an archive left in `scanning` takes this path: that state is what a
    /// process leaves behind when it stops mid-archive, and re-reading a large
    /// nested archive costs hours. An archive in any other state is reset.
    pub fn resume_archive(&mut self, id: i64) -> Result<BTreeSet<i64>, String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        tx.execute(
            "UPDATE archive SET status = ?1, reason = NULL, updated_at = ?2 WHERE id = ?3",
            params![status::SCANNING, now(), id],
        )
        .map_err(|err| format!("cannot reopen the archive: {err}"))?;
        let done = {
            let mut query = tx
                .prepare("SELECT ordinal FROM entry WHERE archive = ?1 AND status = ?2")
                .map_err(|err| format!("cannot prepare the entry lookup: {err}"))?;
            let rows = query
                .query_map(params![id, status::SCANNED], |row| row.get::<_, i64>(0))
                .map_err(|err| format!("cannot read the finished entries: {err}"))?;
            let mut done = BTreeSet::new();
            for row in rows {
                done.insert(row.map_err(|err| format!("cannot read an entry: {err}"))?);
            }
            done
        };
        tx.commit()
            .map_err(|err| format!("cannot commit the archive resumption: {err}"))?;
        Ok(done)
    }

    /// The entries, decoded bytes and failures the state holds for an archive.
    ///
    /// These are read back rather than counted in the scan loop, so a resumed
    /// archive reports what it actually stored, not what this pass touched.
    pub fn archive_totals(&self, id: i64) -> Result<(u64, u64, u64), String> {
        self.conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(bytes), 0),
                        COALESCE(SUM(CASE WHEN status = ?2 THEN 1 ELSE 0 END), 0)
                 FROM entry WHERE archive = ?1",
                params![id, status::FAILED],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)? as u64,
                        row.get::<_, i64>(1)? as u64,
                        row.get::<_, i64>(2)? as u64,
                    ))
                },
            )
            .map_err(|err| format!("cannot read the archive totals: {err}"))
    }

    pub fn finish_archive(
        &mut self,
        id: i64,
        status: &str,
        reason: Option<&str>,
        entries: u64,
        bytes: u64,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE archive SET status = ?1, reason = ?2, entries = ?3, bytes = ?4,
                        updated_at = ?5 WHERE id = ?6",
                params![status, reason, entries as i64, bytes as i64, now(), id],
            )
            .map_err(|err| format!("cannot finish the archive: {err}"))?;
        Ok(())
    }

    /// Records or updates one entry. `ordinal` is the RPF9 row or the ZIP
    /// central-directory index.
    #[allow(clippy::too_many_arguments)]
    pub fn record_entry(
        &mut self,
        archive: i64,
        ordinal: i64,
        kind: &str,
        name: Option<&str>,
        type_id: Option<u8>,
        logical_path: &str,
        size: Option<u64>,
    ) -> Result<i64, String> {
        self.conn
            .execute(
                "INSERT INTO entry
                   (archive, ordinal, kind, name, type_id, logical_path, size, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (archive, kind, ordinal) DO UPDATE SET
                   name = excluded.name,
                   type_id = excluded.type_id,
                   logical_path = excluded.logical_path,
                   size = excluded.size",
                params![
                    archive,
                    ordinal,
                    kind,
                    name,
                    type_id.map(i64::from),
                    logical_path,
                    size.map(|value| value as i64),
                    status::PENDING
                ],
            )
            .map_err(|err| format!("cannot record the entry: {err}"))?;
        let id: i64 = self
            .conn
            .query_row(
                "SELECT id FROM entry WHERE archive = ?1 AND kind = ?2 AND ordinal = ?3",
                params![archive, kind, ordinal],
                |row| row.get(0),
            )
            .map_err(|err| format!("cannot read the entry: {err}"))?;
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish_entry(
        &mut self,
        id: i64,
        status: &str,
        stage: Option<&str>,
        reason: Option<&str>,
        strings: u64,
        hashes: u64,
        rejected: u64,
        bytes: u64,
        format: Option<&str>,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE entry SET status = ?1, stage = ?2, reason = ?3, strings = ?4,
                        hashes = ?5, rejected = ?6, bytes = ?7, format = COALESCE(?8, format)
                 WHERE id = ?9",
                params![
                    status,
                    stage,
                    reason,
                    strings as i64,
                    hashes as i64,
                    rejected as i64,
                    bytes as i64,
                    format,
                    id
                ],
            )
            .map_err(|err| format!("cannot finish the entry: {err}"))?;
        Ok(())
    }

    /// Buffers one entry's candidate text and its own discoveries. The batch is
    /// written when it reaches its bound, or by [`Store::flush`] before an
    /// archive is marked complete.
    pub fn add_batch(
        &mut self,
        entry: i64,
        texts: &[TextCandidate<'_>],
        hashes: &[NewHash],
    ) -> Result<u64, String> {
        if texts.is_empty() && hashes.is_empty() {
            return Ok(0);
        }
        for text in texts {
            let index = match self.pending.index.get(text.text) {
                Some(index) => *index,
                None => {
                    let index = self.pending.texts.len();
                    self.pending.texts.push(BatchText {
                        text: text.text.to_string(),
                        path_like: path_like(text.text),
                    });
                    self.pending.text_bytes += text.text.len();
                    self.pending.index.insert(text.text.to_string(), index);
                    index
                }
            };
            self.pending.occurrences.push(BatchOccurrence {
                text: index,
                entry,
                origin: text.origin,
                format: text.format,
            });
        }
        for hash in hashes {
            self.pending.hashes.push((entry, hash.clone()));
        }
        if self.pending.texts.len() >= BATCH_TEXTS
            || self.pending.text_bytes >= BATCH_BYTES
            || self.pending.occurrences.len() >= BATCH_OCCURRENCES
            || self.pending.hashes.len() >= BATCH_HASHES
        {
            self.flush()?;
        }
        Ok(0)
    }

    /// Adds one entry's discoveries and writes them immediately. Tests use it
    /// so an assertion sees the result without waiting for a full batch.
    #[cfg(test)]
    pub fn add_batch_now(
        &mut self,
        entry: i64,
        texts: &[TextCandidate<'_>],
        hashes: &[NewHash],
    ) -> Result<(), String> {
        self.add_batch(entry, texts, hashes)?;
        self.reconcile(true)?;
        Ok(())
    }

    /// Writes everything buffered in one transaction.
    ///
    /// Candidates are inserted in text order, so the unique index appends
    /// instead of scattering pages, and the ids come back in one join rather
    /// than one lookup per text. Keys are computed only for texts this flush
    /// created: a text that an earlier batch stored already has them.
    pub fn flush(&mut self) -> Result<Flushed, String> {
        if self.pending.texts.is_empty() && self.pending.hashes.is_empty() {
            return Ok(Flushed::default());
        }
        self.require_keys()?;
        let started = std::time::Instant::now();
        let flushed = self.write_pending();
        self.flush_seconds += started.elapsed().as_secs_f64();
        flushed
    }

    /// Refuses to match when the key index was never read.
    ///
    /// A store opened for reading does not load the index, and matching against
    /// an empty index would report that nothing resolves. The check turns that
    /// into a failure instead of a wrong answer.
    fn require_keys(&self) -> Result<(), String> {
        if self.keys_loaded {
            Ok(())
        } else {
            Err("the key index was not read; this command cannot match".to_string())
        }
    }

    /// Time spent writing batches to the state, over the whole run. The scan
    /// measures the same span from its side, so the difference is the time
    /// spent buffering candidates that the batch never had to write.
    pub fn flush_seconds(&self) -> f64 {
        self.flush_seconds
    }

    fn write_pending(&mut self) -> Result<Flushed, String> {
        let mut flushed = Flushed::default();
        for (_, hash) in &self.pending.hashes {
            if matches!(hash.namespace, Namespace::Unclassified(_)) {
                continue;
            }
            self.keys.insert(
                namespace_byte(hash.namespace.name()),
                hash.value,
                &hash.method,
                hash.row_type,
            );
        }
        let candidate_before: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(id), 0) FROM candidate WHERE run = ?1",
                params![self.run.id],
                |row| row.get(0),
            )
            .map_err(|err| format!("cannot read the candidate watermark: {err}"))?;
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS batch_text (text TEXT PRIMARY KEY, path_like INTEGER NOT NULL);
             CREATE TEMP TABLE IF NOT EXISTS batch_id (text TEXT PRIMARY KEY, id INTEGER NOT NULL, fresh INTEGER NOT NULL);
             CREATE TEMP TABLE IF NOT EXISTS batch_occ (text TEXT NOT NULL, entry INTEGER NOT NULL,
               origin TEXT NOT NULL, format TEXT NOT NULL);
             CREATE TEMP TABLE IF NOT EXISTS batch_hash (namespace TEXT NOT NULL, value TEXT NOT NULL,
               entry INTEGER NOT NULL, method TEXT NOT NULL, field TEXT NOT NULL,
               confidence TEXT NOT NULL, row_type INTEGER, width INTEGER NOT NULL, kind TEXT NOT NULL);
             DELETE FROM batch_text; DELETE FROM batch_id;
             DELETE FROM batch_occ; DELETE FROM batch_hash;",
        )
        .map_err(|err| format!("cannot prepare the batch tables: {err}"))?;
        {
            let mut insert_text = tx
                .prepare("INSERT INTO batch_text (text, path_like) VALUES (?1, ?2)")
                .map_err(|err| format!("cannot prepare a text insert: {err}"))?;
            for text in &self.pending.texts {
                insert_text
                    .execute(params![text.text, i64::from(text.path_like)])
                    .map_err(|err| format!("cannot buffer a text: {err}"))?;
            }
            drop(insert_text);
            tx.execute(
                "INSERT OR IGNORE INTO candidate (run, text, path_like)
                 SELECT ?1, text, path_like FROM batch_text ORDER BY text",
                params![self.run.id],
            )
            .map_err(|err| format!("cannot insert the candidates: {err}"))?;
            // The batch drives the join so the unique candidate index answers
            // each probe; the candidate table is never scanned per batch.
            tx.execute(
                "INSERT OR REPLACE INTO batch_id (text, id, fresh)
                 SELECT b.text, c.id, c.id > ?2
                 FROM batch_text b CROSS JOIN candidate c
                 WHERE c.run = ?1 AND c.text = b.text",
                params![self.run.id, candidate_before],
            )
            .map_err(|err| format!("cannot read the candidate ids: {err}"))?;
            flushed.new_candidates = tx
                .query_row("SELECT COUNT(*) FROM batch_id WHERE fresh = 1", [], |row| {
                    row.get::<_, i64>(0)
                })
                .map(|count| count as u64)
                .map_err(|err| format!("cannot count the new candidates: {err}"))?;
            // Match this batch's texts against the keys the run has stored.
            // Nothing hashed is written: a text that finds no key here is
            // tested again by the sweep, against the keys later archives add.
            let mut found = Vec::new();
            {
                let mut statement = tx
                    .prepare("SELECT id, text FROM batch_id")
                    .map_err(|err| format!("cannot prepare the batch text query: {err}"))?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|err| format!("cannot read the batch texts: {err}"))?;
                for row in rows {
                    let (id, text) = row.map_err(|err| format!("cannot read a text: {err}"))?;
                    find_matches(&self.keys, id, &text, &mut found);
                }
            }
            {
                let mut insert_match = tx
                    .prepare(
                        "INSERT OR IGNORE INTO match
                           (run, namespace, value, candidate, variant, text, hash_method, row_type)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )
                    .map_err(|err| format!("cannot prepare a match insert: {err}"))?;
                for found in &found {
                    flushed.new_matches += insert_match
                        .execute(params![
                            self.run.id,
                            namespace_name(found.namespace),
                            canonical_key(found.namespace, found.value),
                            found.candidate,
                            found.variant,
                            found.text,
                            self.keys.method_name(found.evidence.method),
                            found.evidence.row_type.map(i64::from)
                        ])
                        .map(|count| count as u64)
                        .map_err(|err| format!("cannot record a match: {err}"))?;
                }
            }
            {
                let mut insert_occ = tx
                    .prepare("INSERT INTO batch_occ (text, entry, origin, format) VALUES (?1, ?2, ?3, ?4)")
                    .map_err(|err| format!("cannot prepare an occurrence insert: {err}"))?;
                for occurrence in &self.pending.occurrences {
                    insert_occ
                        .execute(params![
                            self.pending.texts[occurrence.text].text,
                            occurrence.entry,
                            occurrence.origin,
                            occurrence.format
                        ])
                        .map_err(|err| format!("cannot buffer an occurrence: {err}"))?;
                }
            }
            flushed.occurrences = tx
                .execute(
                    "INSERT OR IGNORE INTO occurrence (run, candidate, entry, origin, format)
                     SELECT ?1, c.id, o.entry, o.origin, o.format
                     FROM batch_occ o CROSS JOIN candidate c
                     WHERE c.run = ?1 AND c.text = o.text",
                    params![self.run.id],
                )
                .map(|count| count as u64)
                .map_err(|err| format!("cannot insert the occurrences: {err}"))?;
            {
                let mut insert_hash = tx
                    .prepare(
                        "INSERT INTO batch_hash (namespace, value, entry, method, field, confidence,
                           row_type, width, kind) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    )
                    .map_err(|err| format!("cannot prepare a hash insert: {err}"))?;
                for (entry, hash) in &self.pending.hashes {
                    insert_hash
                        .execute(params![
                            hash.namespace.name(),
                            hash.namespace.canonical(hash.value),
                            entry,
                            hash.method,
                            hash.field.as_deref().unwrap_or(""),
                            hash.confidence,
                            hash.row_type.map(i64::from),
                            i64::from(hash.namespace.width()),
                            hash.kind()
                        ])
                        .map_err(|err| format!("cannot buffer a hash: {err}"))?;
                }
            }
            flushed.new_hashes = tx
                .execute(
                    "INSERT OR IGNORE INTO hash
                       (run, namespace, value, entry, method, field, confidence, row_type, width, kind)
                     SELECT ?1, namespace, value, entry, method, field, confidence, row_type,
                            width, kind
                     FROM batch_hash",
                    params![self.run.id],
                )
                .map(|count| count as u64)
                .map_err(|err| format!("cannot insert the hashes: {err}"))?;
        }
        tx.commit()
            .map_err(|err| format!("cannot commit the batch: {err}"))?;
        self.pending = Pending::default();
        Ok(flushed)
    }

    /// Records names that this installation did not produce.
    ///
    /// Only the name becomes a candidate. The value a record asserts is never
    /// inserted as a key, because a key this installation did not store is not
    /// evidence about this installation; the matching may only confirm that an
    /// imported name addresses a key the run already holds. A value one of our
    /// own functions reproduces from the name is counted as consistent, and a
    /// value the run does not hold is counted apart, because the two counts
    /// are what tell a missing name from a missing key.
    ///
    /// The texts are written a chunk at a time, and each chunk fetches its
    /// candidate ids in one join rather than one lookup per text: a table of
    /// millions of names made the per-text lookup the whole cost.
    pub fn import_records(&mut self, records: &[ExternalRecord]) -> Result<ImportCounts, String> {
        self.require_keys()?;
        let mut counts = ImportCounts {
            records: records.len() as u64,
            ..ImportCounts::default()
        };
        for record in records {
            let namespace = namespace_byte(record.namespace.name());
            if record_matches_own_hash(record) {
                counts.consistent += 1;
            }
            if self.keys.evidence(namespace, record.value).is_empty() {
                counts.unknown += 1;
            } else {
                counts.observed += 1;
            }
        }
        let mut texts: Vec<&str> = records.iter().map(|record| record.text.as_str()).collect();
        texts.sort_unstable();
        texts.dedup();
        let candidate_before: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(id), 0) FROM candidate WHERE run = ?1",
                params![self.run.id],
                |row| row.get(0),
            )
            .map_err(|err| format!("cannot read the candidate watermark: {err}"))?;
        for chunk in texts.chunks(SWEEP_BATCH) {
            let (new_texts, matches) = self.import_chunk(chunk, candidate_before)?;
            counts.new_texts += new_texts;
            counts.matches += matches;
        }
        self.checkpoint()?;
        Ok(counts)
    }

    /// Writes one chunk of imported names and records the keys they address.
    fn import_chunk(
        &mut self,
        chunk: &[&str],
        candidate_before: i64,
    ) -> Result<(u64, u64), String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        let mut matches = 0u64;
        let new_texts;
        {
            tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS batch_text (text TEXT PRIMARY KEY, path_like INTEGER NOT NULL);
                 CREATE TEMP TABLE IF NOT EXISTS batch_id (text TEXT PRIMARY KEY, id INTEGER NOT NULL, fresh INTEGER NOT NULL);
                 DELETE FROM batch_text; DELETE FROM batch_id;",
            )
            .map_err(|err| format!("cannot prepare the batch tables: {err}"))?;
            {
                let mut insert = tx
                    .prepare("INSERT INTO batch_text (text, path_like) VALUES (?1, ?2)")
                    .map_err(|err| format!("cannot prepare a text insert: {err}"))?;
                for text in chunk {
                    insert
                        .execute(params![text, i64::from(path_like(text))])
                        .map_err(|err| format!("cannot buffer an imported text: {err}"))?;
                }
            }
            tx.execute(
                "INSERT OR IGNORE INTO candidate (run, text, path_like)
                 SELECT ?1, text, path_like FROM batch_text ORDER BY text",
                params![self.run.id],
            )
            .map_err(|err| format!("cannot insert the imported texts: {err}"))?;
            // The chunk drives the join, so the unique candidate index answers
            // one probe per text instead of the table being scanned per text.
            tx.execute(
                "INSERT OR REPLACE INTO batch_id (text, id, fresh)
                 SELECT b.text, c.id, c.id > ?2
                 FROM batch_text b CROSS JOIN candidate c
                 WHERE c.run = ?1 AND c.text = b.text",
                params![self.run.id, candidate_before],
            )
            .map_err(|err| format!("cannot read the imported candidate ids: {err}"))?;
            new_texts = tx
                .query_row("SELECT COUNT(*) FROM batch_id WHERE fresh = 1", [], |row| {
                    row.get::<_, i64>(0)
                })
                .map(|count| count as u64)
                .map_err(|err| format!("cannot count the imported texts: {err}"))?;
            let mut found = Vec::new();
            {
                let mut statement = tx
                    .prepare("SELECT id, text FROM batch_id")
                    .map_err(|err| format!("cannot prepare the imported text query: {err}"))?;
                let rows = statement
                    .query_map([], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|err| format!("cannot read the imported texts: {err}"))?;
                for row in rows {
                    let (id, text) = row.map_err(|err| format!("cannot read a text: {err}"))?;
                    find_matches(&self.keys, id, &text, &mut found);
                }
            }
            {
                let mut insert = tx
                    .prepare(
                        "INSERT OR IGNORE INTO match
                           (run, namespace, value, candidate, variant, text, hash_method, row_type)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )
                    .map_err(|err| format!("cannot prepare a match insert: {err}"))?;
                for found in &found {
                    matches += insert
                        .execute(params![
                            self.run.id,
                            namespace_name(found.namespace),
                            canonical_key(found.namespace, found.value),
                            found.candidate,
                            found.variant,
                            found.text,
                            self.keys.method_name(found.evidence.method),
                            found.evidence.row_type.map(i64::from)
                        ])
                        .map(|count| count as u64)
                        .map_err(|err| format!("cannot record a match: {err}"))?;
                }
            }
        }
        tx.commit()
            .map_err(|err| format!("cannot commit the import: {err}"))?;
        Ok((new_texts, matches))
    }

    /// Matches this batch's findings, and optionally every candidate the run
    /// holds, against every key it holds.
    ///
    /// A batch matches the texts it wrote against the keys known so far. A key
    /// stored afterwards cannot be compared with a text that was already
    /// tested, so `sweep` repeats the test across every candidate; the work is
    /// one hash per variant and it makes the result equal to joining the two
    /// tables, whatever order the archives arrived in.
    pub fn reconcile(&mut self, sweep: bool) -> Result<u64, String> {
        self.flush()?;
        let mut added = 0u64;
        if sweep {
            added = self.sweep()?;
        }
        self.checkpoint()?;
        Ok(added)
    }

    /// Tests every candidate of the run against the keys it holds and records
    /// the matches that earlier batches could not have seen.
    fn sweep(&mut self) -> Result<u64, String> {
        self.require_keys()?;
        let mut added = 0u64;
        let mut after = 0i64;
        loop {
            let batch: Vec<(i64, String)> = {
                let mut statement = self
                    .conn
                    .prepare(
                        "SELECT id, text FROM candidate WHERE run = ?1 AND id > ?2
                         ORDER BY id LIMIT ?3",
                    )
                    .map_err(|err| format!("cannot prepare the sweep query: {err}"))?;
                let rows = statement
                    .query_map(params![self.run.id, after, SWEEP_BATCH as i64], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|err| format!("cannot read the candidates: {err}"))?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(|err| format!("cannot read a candidate: {err}"))?
            };
            if batch.is_empty() {
                return Ok(added);
            }
            after = batch[batch.len() - 1].0;
            let mut found = Vec::new();
            for (id, text) in &batch {
                find_matches(&self.keys, *id, text, &mut found);
            }
            added += self.write_matches(&found)?;
        }
    }

    /// Records the matches one sweep batch found, and reports how many were
    /// new.
    fn write_matches(&mut self, found: &[FoundMatch]) -> Result<u64, String> {
        if found.is_empty() {
            return Ok(0);
        }
        self.require_keys()?;
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        let mut added = 0u64;
        {
            let mut insert = tx
                .prepare(
                    "INSERT OR IGNORE INTO match
                       (run, namespace, value, candidate, variant, text, hash_method, row_type)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .map_err(|err| format!("cannot prepare a match insert: {err}"))?;
            for found in found {
                added += insert
                    .execute(params![
                        self.run.id,
                        namespace_name(found.namespace),
                        canonical_key(found.namespace, found.value),
                        found.candidate,
                        found.variant,
                        found.text,
                        self.keys.method_name(found.evidence.method),
                        found.evidence.row_type.map(i64::from)
                    ])
                    .map(|count| count as u64)
                    .map_err(|err| format!("cannot record a match: {err}"))?;
            }
        }
        tx.commit()
            .map_err(|err| format!("cannot commit the matches: {err}"))?;
        Ok(added)
    }

    /// Folds the write-ahead log back into the state file and truncates it.
    ///
    /// This build writes alone, so a checkpoint has nothing to wait for. A
    /// checkpoint that still reports `busy` means a reader is pinned on an old
    /// frame, which would let the log grow without limit; that is reported
    /// rather than ignored, because on a slow disk it turns into a stall.
    fn checkpoint(&self) -> Result<(), String> {
        for attempt in 1..=CHECKPOINT_ATTEMPTS {
            let (busy, log, moved): (i64, i64, i64) = self
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(|err| format!("cannot checkpoint the state: {err}"))?;
            if busy == 0 {
                return Ok(());
            }
            if attempt == CHECKPOINT_ATTEMPTS {
                return Err(format!(
                    "the state log stayed busy after {CHECKPOINT_ATTEMPTS} checkpoints \
                     ({log} frames, {moved} moved); a reader is pinning it"
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        Ok(())
    }

    /// Every key in this run that no verified text matched.
    pub fn unmatched_keys(&self) -> Result<Vec<Key>, String> {
        let mut keys = Vec::new();
        for class in [Class::Hash64, Class::Key32] {
            let mut statement = self
                .conn
                .prepare(
                    "SELECT DISTINCT h.value FROM hash h
                     WHERE h.run = ?1 AND h.namespace = ?2
                       AND NOT EXISTS (
                         SELECT 1 FROM match m
                         WHERE m.run = h.run AND m.namespace = h.namespace
                           AND m.value = h.value)
                     ORDER BY h.value",
                )
                .map_err(|err| format!("cannot prepare the unmatched query: {err}"))?;
            let rows = statement
                .query_map(params![self.run.id, class.namespace()], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(|err| format!("cannot read the unmatched keys: {err}"))?;
            for row in rows {
                let value = row.map_err(|err| format!("cannot read an unmatched key: {err}"))?;
                if let Some(key) = parse_key(&value, class) {
                    keys.push(key);
                }
            }
        }
        Ok(keys)
    }

    pub fn stats(&self) -> Result<Stats, String> {
        // One read transaction, so every counter comes from the same snapshot.
        // Without it a writer committing between two counts makes the totals
        // contradict each other, for example a completed archive that has no
        // entries yet.
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|err| format!("cannot start the status snapshot: {err}"))?;
        let conn: &Connection = &tx;
        let mut stats = Stats::default();
        let count = |sql: &str| -> Result<u64, String> {
            conn.query_row(sql, params![self.run.id], |row| row.get::<_, i64>(0))
                .map(|value| value as u64)
                .map_err(|err| format!("cannot count: {err}"))
        };
        stats.archives_discovered = count("SELECT COUNT(*) FROM archive WHERE run = ?1")?;
        stats.archives_completed =
            count("SELECT COUNT(*) FROM archive WHERE run = ?1 AND status = 'complete'")?;
        stats.archives_with_failures = count(
            "SELECT COUNT(*) FROM archive WHERE run = ?1 AND status = 'complete_with_failures'",
        )?;
        stats.archives_failed =
            count("SELECT COUNT(*) FROM archive WHERE run = ?1 AND status = 'failed'")?;
        stats.archives_pending = count(
            "SELECT COUNT(*) FROM archive WHERE run = ?1 AND status IN ('pending', 'scanning')",
        )?;
        stats.nested_archives = count("SELECT COUNT(*) FROM archive WHERE run = ?1 AND depth > 0")?;
        stats.roots = count("SELECT COUNT(*) FROM root_input WHERE run = ?1")?;
        stats.roots_complete = count(
            "SELECT COUNT(*) FROM root_input WHERE run = ?1
             AND status IN ('complete', 'complete_with_failures')",
        )?;
        stats.roots_failed =
            count("SELECT COUNT(*) FROM root_input WHERE run = ?1 AND status = 'failed'")?;
        stats.entries_discovered = count(
            "SELECT COUNT(*) FROM entry e JOIN archive a ON a.id = e.archive WHERE a.run = ?1",
        )?;
        stats.entries_scanned = count(
            "SELECT COUNT(*) FROM entry e JOIN archive a ON a.id = e.archive
             WHERE a.run = ?1 AND e.status = 'scanned'",
        )?;
        stats.entries_failed = count(
            "SELECT COUNT(*) FROM entry e JOIN archive a ON a.id = e.archive
             WHERE a.run = ?1 AND e.status = 'failed'",
        )?;
        stats.entries_unsupported = count(
            "SELECT COUNT(*) FROM entry e JOIN archive a ON a.id = e.archive
             WHERE a.run = ?1 AND e.status = 'unsupported'",
        )?;
        stats.entries_pending = count(
            "SELECT COUNT(*) FROM entry e JOIN archive a ON a.id = e.archive
             WHERE a.run = ?1 AND e.status = 'pending'",
        )?;
        stats.bytes = conn
            .query_row(
                "SELECT COALESCE(SUM(e.bytes), 0) FROM entry e JOIN archive a ON a.id = e.archive
                 WHERE a.run = ?1",
                params![self.run.id],
                |row| row.get::<_, i64>(0),
            )
            .map(|value| value as u64)
            .map_err(|err| format!("cannot sum bytes: {err}"))?;
        stats.hashes = count("SELECT COUNT(*) FROM hash WHERE run = ?1")?;
        stats.unique_hash64 = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT value FROM hash
              WHERE run = ?1 AND namespace = 'hash64' AND method != 'baseline')",
        )?;
        stats.unique_key32 = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT value FROM hash
              WHERE run = ?1 AND namespace = 'key32' AND method != 'baseline')",
        )?;
        stats.unique_hashes = stats.unique_hash64 + stats.unique_key32;
        stats.baseline_keys = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT namespace, value FROM hash
              WHERE run = ?1 AND method = 'baseline')",
        )?;
        stats.unclassified_values = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT width, value FROM hash
              WHERE run = ?1 AND namespace = 'unclassified')",
        )?;
        stats.candidate_keys = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT namespace, value FROM hash
              WHERE run = ?1 AND confidence = 'candidate')",
        )?;
        stats.strings = count("SELECT COUNT(*) FROM candidate WHERE run = ?1")?;
        stats.path_like_strings =
            count("SELECT COUNT(*) FROM candidate WHERE run = ?1 AND path_like = 1")?;
        stats.strings_rejected = conn
            .query_row(
                "SELECT COALESCE(SUM(e.rejected), 0) FROM entry e
                 JOIN archive a ON a.id = e.archive WHERE a.run = ?1",
                params![self.run.id],
                |row| row.get::<_, i64>(0),
            )
            .map(|value| value as u64)
            .map_err(|err| format!("cannot sum the rejected runs: {err}"))?;
        stats.excluded_short = count("SELECT excluded_short FROM run WHERE id = ?1")?;
        stats.matches = count("SELECT COUNT(*) FROM match WHERE run = ?1")?;
        stats.matched_strings =
            count("SELECT COUNT(DISTINCT candidate) FROM match WHERE run = ?1")?;
        stats.matched_keys = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT namespace, value FROM match WHERE run = ?1)",
        )?;
        stats.matched_baseline_keys = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT m.namespace, m.value FROM match m
              JOIN hash h ON h.run = m.run AND h.namespace = m.namespace
                AND h.value = m.value
              WHERE m.run = ?1 AND h.method = 'baseline')",
        )?;
        stats.filename_keys = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT m.namespace, m.value FROM match m
              JOIN candidate c ON c.id = m.candidate
              WHERE m.run = ?1 AND c.path_like = 1 AND m.variant IN ('exact', 'stem'))",
        )?;
        stats.string_keys = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT m.namespace, m.value FROM match m
              JOIN candidate c ON c.id = m.candidate
              WHERE m.run = ?1 AND c.path_like = 0 AND m.variant IN ('exact', 'stem')
                AND (m.namespace, m.value) NOT IN (
                  SELECT m2.namespace, m2.value FROM match m2
                  JOIN candidate c2 ON c2.id = m2.candidate
                  WHERE m2.run = ?1 AND c2.path_like = 1
                    AND m2.variant IN ('exact', 'stem')))",
        )?;
        stats.named_keys = stats.filename_keys + stats.string_keys;
        stats.unnamed_keys = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT h.namespace, h.value FROM hash h
              WHERE h.run = ?1 AND h.namespace IN ('hash64', 'key32')
                AND NOT EXISTS (
                  SELECT 1 FROM match m
                  WHERE m.run = h.run AND m.namespace = h.namespace
                    AND m.value = h.value
                    AND m.variant IN ('exact', 'stem')))",
        )?;
        stats.name_records = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT m.namespace, m.value, c.text FROM match m
              JOIN candidate c ON c.id = m.candidate
              WHERE m.run = ?1 AND c.path_like = 1 AND m.variant IN ('exact', 'stem'))",
        )?;
        stats.string_records = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT m.namespace, m.value, m.text FROM match m
              JOIN candidate c ON c.id = m.candidate
              WHERE m.run = ?1 AND c.path_like = 0 AND m.variant IN ('exact', 'stem'))",
        )?;
        stats.ambiguous_keys = count(
            "SELECT COUNT(*) FROM (SELECT m.namespace, m.value FROM match m
              JOIN candidate c ON c.id = m.candidate
              WHERE m.run = ?1 AND c.path_like = 1 AND m.variant IN ('exact', 'stem')
              GROUP BY m.namespace, m.value HAVING COUNT(DISTINCT c.text) > 1)",
        )?;
        stats.collisions = count(
            "SELECT COUNT(*) FROM (SELECT m.namespace, m.value FROM match m
              WHERE m.run = ?1 AND m.variant IN ('exact', 'stem')
              GROUP BY m.namespace, m.value HAVING COUNT(DISTINCT m.text) > 1)",
        )?;
        stats.resolved_hashes = stats.named_keys;
        let canonical = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT namespace, value FROM hash
              WHERE run = ?1 AND namespace IN ('hash64', 'key32'))",
        )?;
        stats.unresolved_hashes = canonical.saturating_sub(stats.named_keys);
        stats.metadata_hashes = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT value FROM hash
              WHERE run = ?1 AND namespace = 'metadata32')",
        )?;
        stats.metadata_matched = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT value FROM match
              WHERE run = ?1 AND namespace = 'metadata32')",
        )?;
        stats.failures = count(
            "SELECT COUNT(*) FROM entry e JOIN archive a ON a.id = e.archive
             WHERE a.run = ?1 AND e.status IN ('failed', 'unsupported')",
        )? + stats.archives_failed;

        let mut statement = conn
            .prepare(
                "SELECT method, COUNT(*) FROM hash WHERE run = ?1 GROUP BY method ORDER BY method",
            )
            .map_err(|err| format!("cannot prepare the method counts: {err}"))?;
        let rows = statement
            .query_map(params![self.run.id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|err| format!("cannot read the method counts: {err}"))?;
        for row in rows {
            let (method, count) =
                row.map_err(|err| format!("cannot read a method count: {err}"))?;
            stats.hashes_by_method.insert(method, count as u64);
        }
        let mut statement = conn
            .prepare(
                "SELECT confidence, COUNT(*) FROM hash WHERE run = ?1
                 GROUP BY confidence ORDER BY confidence",
            )
            .map_err(|err| format!("cannot prepare the confidence counts: {err}"))?;
        let rows = statement
            .query_map(params![self.run.id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|err| format!("cannot read the confidence counts: {err}"))?;
        for row in rows {
            let (confidence, count) =
                row.map_err(|err| format!("cannot read a confidence count: {err}"))?;
            stats.hashes_by_confidence.insert(confidence, count as u64);
        }
        drop(statement);
        // The snapshot is read-only, so it is dropped rather than committed:
        // there is nothing to commit and no write lock was ever taken.
        Ok(stats)
    }

    /// The archives whose findings are committed, so their temporary
    /// directories are disposable.
    pub fn completed_archive_ids(&self) -> Result<Vec<i64>, String> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT id FROM archive WHERE run = ?1
                 AND status IN ('complete', 'complete_with_failures')",
            )
            .map_err(|err| format!("cannot prepare the archive list: {err}"))?;
        let rows = statement
            .query_map(params![self.run.id], |row| row.get::<_, i64>(0))
            .map_err(|err| format!("cannot read the archive list: {err}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|err| format!("cannot read an archive id: {err}"))
    }

    /// Every key discovered in the run for `class`, in ascending order.
    pub fn discovered_keys(&self, class: Class) -> Result<Vec<Key>, String> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT DISTINCT value FROM hash WHERE run = ?1 AND namespace = ?2
                 ORDER BY value",
            )
            .map_err(|err| format!("cannot prepare the key query: {err}"))?;
        let rows = statement
            .query_map(params![self.run.id, class.namespace()], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|err| format!("cannot read the keys: {err}"))?;
        let mut keys = Vec::new();
        for row in rows {
            let value = row.map_err(|err| format!("cannot read a key: {err}"))?;
            if let Some(key) = parse_key(&value, class) {
                keys.push(key);
            }
        }
        Ok(keys)
    }

    /// The keys that have a name the export accepts, under the same policy
    /// [`Store::export`] applies.
    pub fn named_keys(&self, class: Class) -> Result<Vec<Key>, String> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT DISTINCT m.value
                 FROM match m
                 JOIN candidate c ON c.id = m.candidate
                 WHERE m.run = ?1 AND m.namespace = ?2
                   AND c.path_like = 1
                   AND m.variant IN ('exact', 'stem')
                   AND (m.namespace = 'hash64' OR EXISTS (
                     SELECT 1 FROM hash h
                     WHERE h.run = m.run AND h.namespace = 'key32'
                       AND h.value = m.value AND h.row_type IN (11, 14, 255)))
                 ORDER BY m.value",
            )
            .map_err(|err| format!("cannot prepare the name query: {err}"))?;
        let rows = statement
            .query_map(params![self.run.id, class.namespace()], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|err| format!("cannot read the names: {err}"))?;
        let mut keys = Vec::new();
        for row in rows {
            let value = row.map_err(|err| format!("cannot read a name: {err}"))?;
            if let Some(key) = parse_key(&value, class) {
                keys.push(key);
            }
        }
        Ok(keys)
    }

    /// The entries that were not successfully scanned, newest first.
    pub fn failures(&self, limit: usize) -> Result<Vec<FailureRow>, String> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT a.logical_path, e.logical_path, e.kind, COALESCE(e.stage, ''),
                        COALESCE(e.reason, ''), e.status
                 FROM entry e JOIN archive a ON a.id = e.archive
                 WHERE a.run = ?1 AND e.status IN ('failed', 'unsupported')
                 UNION ALL
                 SELECT a.logical_path, NULL, 'archive', 'structure',
                        COALESCE(a.reason, ''), a.status
                 FROM archive a WHERE a.run = ?1 AND a.status = 'failed'
                 ORDER BY 1, 2 LIMIT ?2",
            )
            .map_err(|err| format!("cannot prepare the failure list: {err}"))?;
        let rows = statement
            .query_map(
                params![self.run.id, if limit == 0 { -1 } else { limit as i64 }],
                |row| {
                    Ok(FailureRow {
                        archive: row.get(0)?,
                        entry: row.get(1)?,
                        kind: row.get(2)?,
                        stage: row.get(3)?,
                        reason: row.get(4)?,
                        status: row.get(5)?,
                    })
                },
            )
            .map_err(|err| format!("cannot read the failure list: {err}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|err| format!("cannot read a failure row: {err}"))
    }

    /// Marks failed archives and failed entries as pending so a rescan reads
    /// them again. Returns how many archives were reset.
    pub fn retry_failed(&mut self) -> Result<u64, String> {
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        let archives = tx
            .execute(
                "UPDATE archive SET status = 'pending', reason = NULL, updated_at = ?1
                 WHERE run = ?2
                   AND status IN ('failed', 'scanning', 'complete_with_failures')",
                params![now(), self.run.id],
            )
            .map_err(|err| format!("cannot reset failed archives: {err}"))?;
        tx.execute(
            "UPDATE entry SET status = 'pending', stage = NULL, reason = NULL
             WHERE archive IN (SELECT id FROM archive WHERE run = ?1 AND status = 'pending')",
            params![self.run.id],
        )
        .map_err(|err| format!("cannot reset failed entries: {err}"))?;
        tx.commit()
            .map_err(|err| format!("cannot commit the retry: {err}"))?;
        Ok(archives as u64)
    }

    /// Writes the canonical LUT pair: every discovered key, with the names and
    /// strings a verified match established.
    ///
    /// A match becomes a filename record only when its text is a safe relative
    /// path; every other exact match becomes a string record, so a valid text
    /// is never dropped for failing the filename policy. With `merge`, the LUT
    /// pair in that directory is added first, so a key or text an earlier scan
    /// established is never dropped by this one.
    pub fn export(
        &self,
        directory: &Path,
        overwrite: bool,
        merge: Option<&Path>,
    ) -> Result<Vec<ExportFile>, String> {
        fs::create_dir_all(directory)
            .map_err(|err| format!("cannot create {}: {err}", directory.display()))?;
        let mut files = Vec::new();
        for class in Class::ALL {
            let namespace = class.namespace();
            // A version 5 record carries the text the hash was taken over, so
            // the match variant decides whether the candidate is written as it
            // stands. The 64-bit namespace hashes the stem by definition, so
            // its `stem` match yields that stem; the other two hash the text as
            // written, so only an exact match qualifies, and a document
            // identifier only its `identity` match.
            let mut records: Vec<(Key, String, Use)> = Vec::new();
            // A match whose text cannot be written on one line is dropped, and
            // counted: a silent drop would make the export look complete.
            let mut invalid_filenames = 0u64;
            // An imported record that concatenated alternatives (`a | b`) is
            // replaced by the alternatives that reproduce the key, so the hash
            // keeps a real association or none.
            let mut concatenated = 0u64;
            let mut statement = self
                .conn
                .prepare(
                    "SELECT m.value, m.variant, c.text, c.path_like
                     FROM match m JOIN candidate c ON c.id = m.candidate
                     WHERE m.run = ?1 AND m.namespace = ?2
                       AND m.variant IN ('exact', 'stem', 'identity')
                     ORDER BY m.value, c.text",
                )
                .map_err(|err| format!("cannot prepare the match query: {err}"))?;
            let rows = statement
                .query_map(params![self.run.id, namespace], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)? != 0,
                    ))
                })
                .map_err(|err| format!("cannot read the matches: {err}"))?;
            for row in rows {
                let (value, variant, candidate, path_like) =
                    row.map_err(|err| format!("cannot read a match: {err}"))?;
                let Some(key) = parse_key(&value, class) else {
                    continue;
                };
                let written = match (class, variant.as_str()) {
                    (Class::Hash64, "stem") => match candidate.rfind('.') {
                        Some(dot) if dot > 0 => candidate[..dot].to_string(),
                        _ => continue,
                    },
                    (_, "exact" | "identity") => candidate,
                    _ => continue,
                };
                if !safe_text(&written) {
                    invalid_filenames += 1;
                    continue;
                }
                if written.contains(" | ") {
                    concatenated += 1;
                    for alternative in written.split(" | ").map(str::trim) {
                        if alternative.is_empty() || !reproduces(alternative, key) {
                            continue;
                        }
                        let uses = use_of(class, alternative, path_like);
                        records.push((key, alternative.to_string(), uses));
                    }
                    continue;
                }
                let uses = use_of(class, &written, path_like);
                records.push((key, written, uses));
            }
            drop(statement);
            // Every key this installation stores stays in the file, so an
            // import can name it later without another scan. A key with no text
            // is written with an empty text column.
            let mut unresolved = self
                .conn
                .prepare("SELECT DISTINCT value FROM hash WHERE run = ?1 AND namespace = ?2")
                .map_err(|err| format!("cannot prepare the key query: {err}"))?;
            let keys = unresolved
                .query_map(params![self.run.id, namespace], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(|err| format!("cannot read the keys: {err}"))?;
            for value in keys {
                let value = value.map_err(|err| format!("cannot read a key: {err}"))?;
                if let Some(key) = parse_key(&value, class) {
                    records.push((key, String::new(), Use::UNKNOWN));
                }
            }
            drop(unresolved);
            let unused_variants = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM match WHERE run = ?1 AND namespace = ?2
                     AND variant NOT IN ('exact', 'stem', 'identity')",
                    params![self.run.id, namespace],
                    |row| row.get::<_, i64>(0),
                )
                .map(|value| value as u64)
                .map_err(|err| format!("cannot count the other variants: {err}"))?;
            if let Some(merge) = merge {
                let path = merge.join(class.lut_file());
                if path.is_file() {
                    let previous = lforge_rage9::rpf::names::Lut::read(&path)
                        .map_err(|err| format!("{}: {err}", path.display()))?;
                    if previous.namespace() != class {
                        return Err(format!(
                            "{} holds {} records, not {namespace}",
                            path.display(),
                            previous.namespace().namespace()
                        ));
                    }
                    for entry in previous.entries() {
                        records.push((entry.hash, stem_of(class, &entry.name), entry.uses));
                    }
                    for string in previous.strings() {
                        records.push((string.hash, stem_of(class, &string.text), string.uses));
                    }
                    for key in previous.unnamed() {
                        records.push((*key, String::new(), Use::UNKNOWN));
                    }
                }
            }
            let table = lforge_rage9::rpf::names::Lut::stems(class, records)
                .map_err(|err| err.to_string())?;
            // Records per use. A record may serve more than one, so the counts
            // can exceed the record count; `unknown` counts the records that
            // serve none.
            let mut by_use: BTreeMap<String, u64> = BTreeMap::new();
            for record in table.strings() {
                for word in record.uses.words() {
                    *by_use.entry(word.to_string()).or_default() += 1;
                }
                if record.uses.is_unknown() {
                    *by_use.entry("unknown".to_string()).or_default() += 1;
                }
            }
            // A record a lookup could apply as a name has to be one: the ones
            // that claim it, and the ones that state no use, which a lookup
            // takes as a fallback. Nothing else is measured, because a stored
            // value is not a path.
            let unsafe_texts = table
                .strings()
                .iter()
                .filter(|record| {
                    (record.uses.includes(Use::FILENAME) || record.uses.is_unknown())
                        && lforge_rage9::rpf::names::relative_path(&record.text).is_none()
                })
                .count() as u64;
            let keys = table.keys() as u64;
            let named_keys = table.keys_with_text() as u64;
            let unnamed = table.unnamed().len() as u64;
            // A key is either named or unresolved. A file that says both about
            // one key is contradictory, and the writer refuses to produce it.
            let named: std::collections::HashSet<lforge_rage9::rpf::names::Key> = table
                .entries()
                .iter()
                .map(|entry| entry.hash)
                .chain(table.strings().iter().map(|record| record.hash))
                .collect();
            let unresolved_named = table
                .unnamed()
                .iter()
                .filter(|key| named.contains(key))
                .count();
            if unresolved_named != 0 {
                return Err(format!(
                    "{namespace}: {unresolved_named} key(s) are both named and unresolved"
                ));
            }
            let path = directory.join(class.lut_file());
            let text = table.to_text();
            crate::output::write_file(&path, overwrite, |writer| {
                writer
                    .write_all(text.as_bytes())
                    .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
                Ok(text.len() as u64)
            })?;
            let mut texts: BTreeMap<String, std::collections::BTreeSet<&str>> = BTreeMap::new();
            for string in table.strings() {
                texts
                    .entry(string.hash.canonical())
                    .or_default()
                    .insert(string.text.as_str());
            }
            files.push(ExportFile {
                path: path.display().to_string(),
                namespace: namespace.to_string(),
                algorithm: class.algorithm().to_string(),
                keys,
                named_keys,
                name_records: table.entries().len() as u64,
                string_records: table.strings().len() as u64,
                unnamed,
                ambiguous_keys: texts.values().filter(|texts| texts.len() > 1).count() as u64,
                collision_keys: texts.values().filter(|texts| texts.len() > 1).count() as u64,
                invalid_filenames,
                unused_variants,
                unsafe_texts,
                by_use,
                rejected: table.rejected() as u64,
                concatenated,
                duplicates: table.duplicates() as u64,
            });
        }
        Ok(files)
    }
}

#[derive(Debug, Clone)]
pub struct ExportFile {
    pub path: String,
    pub namespace: String,
    /// The hash function the file's records are validated against.
    pub algorithm: String,
    pub keys: u64,
    pub named_keys: u64,
    pub name_records: u64,
    pub string_records: u64,
    pub unnamed: u64,
    pub ambiguous_keys: u64,
    pub collision_keys: u64,
    /// Matches whose text could not be written on one record line, and were
    /// dropped.
    pub invalid_filenames: u64,
    /// Matches whose variant policy never produces a record.
    pub unused_variants: u64,
    /// Records a lookup could apply as a name whose text is not a safe relative
    /// path.
    pub unsafe_texts: u64,
    /// Records per use, with `unknown` counting the records that serve none.
    pub by_use: BTreeMap<String, u64>,
    /// Texts the writer dropped because they do not reproduce their key or do
    /// not fit a record line.
    pub rejected: u64,
    /// Imported records that concatenated alternatives, replaced by the ones
    /// that reproduce the key.
    pub concatenated: u64,
    pub duplicates: u64,
}

/// A text that can be written to a line-oriented record without escaping.
fn safe_text(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(|c| c.is_control() || c == '\u{7f}')
}

/// The text a version 5 record holds for `name`.
///
/// A 64-bit key is the hash of the stem, so a name an earlier format wrote in
/// full keeps only the part before its last dot. A 32-bit key hashes the name
/// as written, so it is taken whole and [`Lut::stems`] decides whether it
/// reproduces the key.
fn stem_of(class: Class, name: &str) -> String {
    match class {
        Class::Hash64 => match name.rfind('.') {
            Some(dot) if dot > 0 => name[..dot].to_string(),
            _ => name.to_string(),
        },
        Class::Key32 | Class::Metadata32 => name.to_string(),
    }
}

fn parse_key(value: &str, class: Class) -> Option<Key> {
    let hex = value.strip_prefix("0x")?;
    if hex.len() != class.width() {
        return None;
    }
    let value = u64::from_str_radix(hex, 16).ok()?;
    Some(class.key(value))
}

/// The use a record states for its text.
///
/// A document identifier is one by construction: the hash was taken from a
/// position the document declares as a name. A path key is a row's name, so a
/// text that came from a path-shaped run and is a relative path states
/// `filename`. A text that came from such a run and cannot be a path states no
/// use: its function is not established. Everything else is a string stored as
/// a value, which is `text`. A bare word is a value even though it could be
/// spelled as a file name, because shape alone does not establish that a row is
/// named by it.
fn use_of(class: Class, text: &str, path_like: bool) -> Use {
    if class == Class::Metadata32 {
        return Use::IDENTIFIER;
    }
    if !path_like {
        return Use::TEXT;
    }
    if lforge_rage9::rpf::names::relative_path(text).is_some() {
        Use::FILENAME
    } else {
        Use::UNKNOWN
    }
}

/// Whether `text` reproduces `key` under its own namespace's function.
fn reproduces(text: &str, key: Key) -> bool {
    lforge_rage9::rpf::names::lut::reproduces(text, key)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Takes the exclusive writer lock beside the state file.
///
/// Two discovery writers on one state file would interleave checkpoints and
/// double-count findings. The operating system releases the lock when the
/// process exits, so a crashed run never blocks the next one.
fn acquire_lock(state: &Path) -> Result<fs::File, String> {
    let path = state.with_extension("lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(format!(
            "{} is in use by another discovery process; one writer per state file",
            state.display()
        )),
        Err(fs::TryLockError::Error(err)) => Err(format!("cannot lock {}: {err}", state.display())),
    }
}

/// A state file written by an earlier build can hold a `hash_identity` index
/// without its uniqueness constraint. The index is repaired once, after
/// exact duplicate rows are collapsed.
fn ensure_hash_identity(conn: &Connection) -> Result<(), String> {
    let mut statement = conn
        .prepare("PRAGMA index_list('hash')")
        .map_err(|err| format!("cannot list the hash indexes: {err}"))?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
        })
        .map_err(|err| format!("cannot read the hash indexes: {err}"))?;
    let mut unique = false;
    for row in rows {
        let (name, is_unique) = row.map_err(|err| format!("cannot read an index: {err}"))?;
        if name == "hash_identity" && is_unique == 1 {
            unique = true;
        }
    }
    if unique {
        return Ok(());
    }
    conn.execute_batch(
        "DROP INDEX IF EXISTS hash_identity;
         DELETE FROM hash WHERE id NOT IN
           (SELECT MIN(id) FROM hash
            GROUP BY run, namespace, value, entry, method, field);
         CREATE UNIQUE INDEX hash_identity
           ON hash(run, namespace, value, entry, method, field);",
    )
    .map_err(|err| format!("cannot repair the hash identity index: {err}"))
}

fn find_unfinished(conn: &Connection) -> Result<Option<RunRow>, String> {
    conn.query_row(
        "SELECT id, root, started_at, finished_at, status, active_seconds, pipeline, roots, \
         inventory_complete, excluded_short FROM run
         WHERE finished_at IS NULL
         ORDER BY id DESC LIMIT 1",
        [],
        read_run,
    )
    .optional()
    .map_err(|err| format!("cannot query the run: {err}"))
}

fn latest_run(conn: &Connection) -> Result<Option<RunRow>, String> {
    conn.query_row(
        "SELECT id, root, started_at, finished_at, status, active_seconds, pipeline, roots, \
         inventory_complete, excluded_short FROM run
         ORDER BY id DESC LIMIT 1",
        [],
        read_run,
    )
    .optional()
    .map_err(|err| format!("cannot query the run: {err}"))
}

fn read_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    Ok(RunRow {
        id: row.get(0)?,
        root: row.get(1)?,
        started_at: row.get(2)?,
        finished_at: row.get(3)?,
        status: row.get(4)?,
        active_seconds: row.get(5)?,
        pipeline: row.get(6)?,
        roots: row.get(7)?,
        inventory_complete: row.get::<_, i64>(8)? != 0,
        excluded_short: row.get::<_, i64>(9)? as u64,
    })
}

fn create_run(conn: &Connection, root: &str) -> Result<RunRow, String> {
    let started = now();
    conn.execute(
        "INSERT INTO run (root, started_at, status, pipeline) VALUES (?1, ?2, 'running', ?3)",
        params![root, started, PIPELINE_VERSION],
    )
    .map_err(|err| format!("cannot create the run: {err}"))?;
    Ok(RunRow {
        id: conn.last_insert_rowid(),
        root: root.to_string(),
        started_at: started,
        finished_at: None,
        status: "running".to_string(),
        active_seconds: 0.0,
        pipeline: PIPELINE_VERSION,
        roots: String::new(),
        inventory_complete: false,
        excluded_short: 0,
    })
}

/// Brings an older state file to the current schema: columns are added in
/// place, the per-candidate name copy is dropped, and matched text is
/// backfilled from it.
fn migrate(conn: &Connection) -> Result<(), String> {
    let additions = [
        ("run", "active_seconds", "REAL NOT NULL DEFAULT 0"),
        ("run", "pipeline", "INTEGER NOT NULL DEFAULT 0"),
        ("run", "roots", "TEXT NOT NULL DEFAULT ''"),
        ("run", "inventory_complete", "INTEGER NOT NULL DEFAULT 0"),
        ("archive", "root", "INTEGER NOT NULL DEFAULT 0"),
        ("archive", "input_size", "INTEGER"),
        ("archive", "input_mtime", "INTEGER"),
        ("hash", "width", "INTEGER NOT NULL DEFAULT 64"),
        ("hash", "kind", "TEXT NOT NULL DEFAULT 'stored'"),
        ("match", "text", "TEXT NOT NULL DEFAULT ''"),
        ("entry", "rejected", "INTEGER NOT NULL DEFAULT 0"),
        ("run", "excluded_short", "INTEGER NOT NULL DEFAULT 0"),
    ];
    for (table, column, declaration) in additions {
        if !has_column(conn, table, column)? {
            conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {declaration}"),
                [],
            )
            .map_err(|err| format!("cannot add {table}.{column}: {err}"))?;
        }
    }
    if has_column(conn, "match", "name")? {
        conn.execute("UPDATE match SET text = name WHERE text = ''", [])
            .map_err(|err| format!("cannot backfill the matched text: {err}"))?;
        conn.execute("ALTER TABLE match DROP COLUMN name", [])
            .map_err(|err| format!("cannot drop the copied match names: {err}"))?;
    }
    conn.execute_batch("CREATE INDEX IF NOT EXISTS archive_root ON archive(run, root, status);")
        .map_err(|err| format!("cannot add the archive index: {err}"))?;
    Ok(())
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, String> {
    let mut statement = conn
        .prepare(&format!("PRAGMA table_info('{table}')"))
        .map_err(|err| format!("cannot inspect {table}: {err}"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|err| format!("cannot read the columns of {table}: {err}"))?;
    for row in rows {
        if row.map_err(|err| format!("cannot read a column of {table}: {err}"))? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod inventory_tests;
#[cfg(test)]
mod tests;
