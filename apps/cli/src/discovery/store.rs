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

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use lforge_rage9::rpf::names::{
    Class, HashCandidate, Key, candidate_variants, hash_variant, path_like,
};
use rusqlite::{Connection, OptionalExtension, params};

/// The schema of every document this command writes.
pub const DOCUMENT_SCHEMA: &str = "leonida-forge.discovery/1";

const SCHEMA_VERSION: i64 = 1;

const SCHEMA_SQL: &str = "
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS run (
    id          INTEGER PRIMARY KEY,
    root        TEXT NOT NULL,
    started_at  TEXT NOT NULL,
    finished_at TEXT,
    status      TEXT NOT NULL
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
    UNIQUE (run, logical_path)
);

CREATE INDEX IF NOT EXISTS archive_parent ON archive(run, parent_entry);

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
    row_type   INTEGER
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

CREATE TABLE IF NOT EXISTS candidate_key (
    seq       INTEGER PRIMARY KEY,
    run       INTEGER NOT NULL REFERENCES run(id),
    namespace TEXT NOT NULL,
    value     TEXT NOT NULL,
    candidate INTEGER NOT NULL REFERENCES candidate(id),
    variant   TEXT NOT NULL,
    name      TEXT NOT NULL,
    UNIQUE (run, namespace, value, candidate, variant)
);

CREATE TABLE IF NOT EXISTS match (
    run         INTEGER NOT NULL REFERENCES run(id),
    namespace   TEXT NOT NULL,
    value       TEXT NOT NULL,
    candidate   INTEGER NOT NULL REFERENCES candidate(id),
    variant     TEXT NOT NULL,
    name        TEXT NOT NULL,
    hash_method TEXT NOT NULL,
    row_type    INTEGER,
    UNIQUE (run, namespace, value, candidate, variant, hash_method, row_type)
);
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
}

/// One text candidate with the context it was found in.
#[derive(Debug, Clone, Copy)]
pub struct TextCandidate<'a> {
    pub text: &'a str,
    pub origin: &'a str,
    pub format: &'a str,
}

/// One key discovered in an entry, with the evidence for it.
#[derive(Debug, Clone)]
pub struct NewHash {
    pub key: Key,
    pub method: String,
    pub field: Option<String>,
    pub confidence: &'static str,
    pub row_type: Option<u8>,
}

impl NewHash {
    pub fn stored(key: Key, method: &str, row_type: Option<u8>) -> Self {
        Self {
            key,
            method: method.to_string(),
            field: None,
            confidence: "stored",
            row_type,
        }
    }
}

impl From<&HashCandidate> for NewHash {
    fn from(value: &HashCandidate) -> Self {
        Self {
            key: value.key,
            method: value.method.to_string(),
            field: value.field.clone(),
            confidence: value.confidence.name(),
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
    pub bytes: u64,
    pub hashes: u64,
    pub unique_hashes: u64,
    pub unique_hash64: u64,
    pub unique_key32: u64,
    pub hashes_by_method: BTreeMap<String, u64>,
    pub hashes_by_confidence: BTreeMap<String, u64>,
    pub strings: u64,
    pub path_like_strings: u64,
    pub matched_strings: u64,
    pub matches: u64,
    pub matched_keys: u64,
    pub ambiguous_keys: u64,
    pub collisions: u64,
    pub resolved_hashes: u64,
    pub unresolved_hashes: u64,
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

pub struct Store {
    conn: Connection,
    run: RunRow,
}

impl Store {
    /// Opens or creates the state file and selects a run.
    ///
    /// With `root`, an unfinished run in the file is resumed unless `new_run`
    /// is set, so several invocations can add archives to one analysis. With
    /// `new_run`, a new run is started and `root` is its label. Without
    /// `root`, the most recent run is selected.
    pub fn open(state: &Path, root: Option<&Path>, new_run: bool) -> Result<Self, String> {
        if let Some(parent) = state.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
        }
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
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|err| format!("cannot create the state schema: {err}"))?;
        ensure_hash_identity(&conn)?;
        let version: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|err| format!("cannot read the schema version: {err}"))?;
        match version {
            Some(version) if version != SCHEMA_VERSION.to_string() => {
                return Err(format!(
                    "the state file uses schema {version}; this build writes {SCHEMA_VERSION}"
                ));
            }
            Some(_) => {}
            None => {
                conn.execute(
                    "INSERT INTO meta (key, value) VALUES ('schema', ?1)",
                    params![SCHEMA_VERSION.to_string()],
                )
                .map_err(|err| format!("cannot record the schema version: {err}"))?;
            }
        }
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
        Ok(Self { conn, run })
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
        Ok(Self { conn, run })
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

    /// Adds or reuses one archive and returns its identity and whether it was
    /// already complete.
    pub fn ensure_archive(
        &mut self,
        logical_path: &str,
        format: &str,
        depth: usize,
        parent_entry: Option<i64>,
    ) -> Result<(i64, bool), String> {
        let existing: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT id, status FROM archive WHERE run = ?1 AND logical_path = ?2",
                params![self.run.id, logical_path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| format!("cannot query the archive: {err}"))?;
        if let Some((id, status)) = existing {
            let complete = matches!(
                status.as_str(),
                status::COMPLETE | status::COMPLETE_WITH_FAILURES
            );
            return Ok((id, complete));
        }
        self.conn
            .execute(
                "INSERT INTO archive
                   (run, logical_path, format, depth, parent_entry, status, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    self.run.id,
                    logical_path,
                    format,
                    depth as i64,
                    parent_entry,
                    status::PENDING,
                    now()
                ],
            )
            .map_err(|err| format!("cannot record the archive: {err}"))?;
        Ok((self.conn.last_insert_rowid(), false))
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
        bytes: u64,
        format: Option<&str>,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE entry SET status = ?1, stage = ?2, reason = ?3, strings = ?4,
                        hashes = ?5, bytes = ?6, format = COALESCE(?7, format) WHERE id = ?8",
                params![
                    status,
                    stage,
                    reason,
                    strings as i64,
                    hashes as i64,
                    bytes as i64,
                    format,
                    id
                ],
            )
            .map_err(|err| format!("cannot finish the entry: {err}"))?;
        Ok(())
    }

    /// Adds candidate text, its occurrences and the keys each unique text
    /// produces, plus the entry's own discoveries. Returns the number of
    /// matches the batch added.
    pub fn add_batch(
        &mut self,
        entry: i64,
        texts: &[TextCandidate<'_>],
        hashes: &[NewHash],
    ) -> Result<u64, String> {
        if texts.is_empty() && hashes.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        {
            let mut insert_candidate = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO candidate (run, text, path_like)
                     VALUES (?1, ?2, ?3)",
                )
                .map_err(|err| format!("cannot prepare a candidate insert: {err}"))?;
            let mut candidate_id = tx
                .prepare_cached("SELECT id FROM candidate WHERE run = ?1 AND text = ?2")
                .map_err(|err| format!("cannot prepare a candidate lookup: {err}"))?;
            let mut insert_occurrence = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO occurrence (run, candidate, entry, origin, format)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|err| format!("cannot prepare an occurrence insert: {err}"))?;
            let mut insert_key = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO candidate_key
                       (run, namespace, value, candidate, variant, name)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(|err| format!("cannot prepare a key insert: {err}"))?;
            let mut known: BTreeMap<&str, i64> = BTreeMap::new();
            for text in texts {
                let id = match known.get(text.text) {
                    Some(id) => *id,
                    None => {
                        insert_candidate
                            .execute(params![
                                self.run.id,
                                text.text,
                                i64::from(path_like(text.text))
                            ])
                            .map_err(|err| format!("cannot insert a candidate: {err}"))?;
                        let id: i64 = candidate_id
                            .query_row(params![self.run.id, text.text], |row| row.get(0))
                            .map_err(|err| format!("cannot read a candidate: {err}"))?;
                        known.insert(text.text, id);
                        id
                    }
                };
                insert_occurrence
                    .execute(params![self.run.id, id, entry, text.origin, text.format])
                    .map_err(|err| format!("cannot insert an occurrence: {err}"))?;
                for variant in candidate_variants(text.text) {
                    for class in [Class::Hash64, Class::Key32] {
                        let Some(key) = hash_variant(&variant, class) else {
                            continue;
                        };
                        insert_key
                            .execute(params![
                                self.run.id,
                                class.namespace(),
                                key.canonical(),
                                id,
                                variant.kind.text(),
                                variant.display
                            ])
                            .map_err(|err| format!("cannot insert a candidate key: {err}"))?;
                    }
                }
            }
            let mut insert_hash = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO hash
                       (run, namespace, value, entry, method, field, confidence, row_type)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .map_err(|err| format!("cannot prepare a hash insert: {err}"))?;
            for hash in hashes {
                insert_hash
                    .execute(params![
                        self.run.id,
                        hash.key.class().namespace(),
                        hash.key.canonical(),
                        entry,
                        hash.method,
                        hash.field.as_deref().unwrap_or(""),
                        hash.confidence,
                        hash.row_type.map(i64::from)
                    ])
                    .map_err(|err| format!("cannot insert a hash: {err}"))?;
            }
        }
        tx.commit()
            .map_err(|err| format!("cannot commit the batch: {err}"))?;
        self.reconcile()
    }

    /// Matches every key not yet joined with every candidate and the reverse.
    /// Both passes are watermark-driven on their primary-key ranges, so a
    /// batch costs what it added and never rescans the tables.
    pub fn reconcile(&mut self) -> Result<u64, String> {
        let candidate_watermark = self.watermark("matched_candidate_seq")?;
        let hash_watermark = self.watermark("matched_hash_id")?;
        let tx = self
            .conn
            .transaction()
            .map_err(|err| format!("cannot start a transaction: {err}"))?;
        let new_candidates: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM candidate_key WHERE run = ?1",
                params![self.run.id],
                |row| row.get(0),
            )
            .map_err(|err| format!("cannot read the candidate watermark: {err}"))?;
        let new_hashes: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(id), 0) FROM hash WHERE run = ?1",
                params![self.run.id],
                |row| row.get(0),
            )
            .map_err(|err| format!("cannot read the hash watermark: {err}"))?;
        let matched_candidates = tx
            .execute(
                "INSERT OR IGNORE INTO match
                   (run, namespace, value, candidate, variant, name, hash_method, row_type)
                 SELECT ck.run, ck.namespace, ck.value, ck.candidate, ck.variant, ck.name,
                        h.method, h.row_type
                 FROM candidate_key ck
                 JOIN hash h
                   ON h.run = ck.run AND h.namespace = ck.namespace AND h.value = ck.value
                 WHERE ck.seq > ?1",
                params![candidate_watermark],
            )
            .map_err(|err| format!("cannot match new candidates: {err}"))?;
        let matched_hashes = tx
            .execute(
                "INSERT OR IGNORE INTO match
                   (run, namespace, value, candidate, variant, name, hash_method, row_type)
                 SELECT ck.run, ck.namespace, ck.value, ck.candidate, ck.variant, ck.name,
                        h.method, h.row_type
                 FROM hash h
                 JOIN candidate_key ck
                   ON ck.run = h.run AND ck.namespace = h.namespace AND ck.value = h.value
                 WHERE h.id > ?1",
                params![hash_watermark],
            )
            .map_err(|err| format!("cannot match new hashes: {err}"))?;
        tx.commit()
            .map_err(|err| format!("cannot commit the reconciliation: {err}"))?;
        self.set_watermark("matched_candidate_seq", new_candidates)?;
        self.set_watermark("matched_hash_id", new_hashes)?;
        Ok((matched_candidates + matched_hashes) as u64)
    }

    fn watermark(&self, key: &str) -> Result<i64, String> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![format!("run:{}:{key}", self.run.id)],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| format!("cannot read a watermark: {err}"))?;
        Ok(value.and_then(|value| value.parse().ok()).unwrap_or(0))
    }

    fn set_watermark(&mut self, key: &str, value: i64) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![format!("run:{}:{key}", self.run.id), value.to_string()],
            )
            .map_err(|err| format!("cannot record a watermark: {err}"))?;
        Ok(())
    }

    pub fn stats(&self) -> Result<Stats, String> {
        let mut stats = Stats::default();
        let count = |sql: &str| -> Result<u64, String> {
            self.conn
                .query_row(sql, params![self.run.id], |row| row.get::<_, i64>(0))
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
        stats.bytes = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(e.bytes), 0) FROM entry e JOIN archive a ON a.id = e.archive
                 WHERE a.run = ?1",
                params![self.run.id],
                |row| row.get::<_, i64>(0),
            )
            .map(|value| value as u64)
            .map_err(|err| format!("cannot sum bytes: {err}"))?;
        stats.hashes = count("SELECT COUNT(*) FROM hash WHERE run = ?1")?;
        stats.unique_hashes = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT namespace, value FROM hash WHERE run = ?1)",
        )?;
        stats.unique_hash64 = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT value FROM hash
              WHERE run = ?1 AND namespace = 'hash64')",
        )?;
        stats.unique_key32 = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT value FROM hash
              WHERE run = ?1 AND namespace = 'key32')",
        )?;
        stats.strings = count("SELECT COUNT(*) FROM candidate WHERE run = ?1")?;
        stats.path_like_strings =
            count("SELECT COUNT(*) FROM candidate WHERE run = ?1 AND path_like = 1")?;
        stats.matches = count("SELECT COUNT(*) FROM match WHERE run = ?1")?;
        stats.matched_strings =
            count("SELECT COUNT(DISTINCT candidate) FROM match WHERE run = ?1")?;
        stats.matched_keys = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT namespace, value FROM match WHERE run = ?1)",
        )?;
        stats.ambiguous_keys = count(
            "SELECT COUNT(*) FROM (SELECT namespace, value FROM match WHERE run = ?1
              GROUP BY namespace, value HAVING COUNT(DISTINCT name) > 1)",
        )?;
        stats.collisions = count(
            "SELECT COUNT(*) FROM (SELECT m.namespace, m.value FROM match m
              JOIN candidate c ON c.id = m.candidate
              WHERE m.run = ?1
              GROUP BY m.namespace, m.value HAVING COUNT(DISTINCT c.text) > 1)",
        )?;
        stats.resolved_hashes = count(
            "SELECT COUNT(*) FROM (SELECT DISTINCT m.namespace, m.value FROM match m
              JOIN candidate c ON c.id = m.candidate
              WHERE m.run = ?1
                AND c.path_like = 1
                AND m.variant IN ('exact', 'stem')
                AND (m.namespace = 'hash64' OR EXISTS (
                  SELECT 1 FROM hash h
                  WHERE h.run = m.run AND h.namespace = 'key32'
                    AND h.value = m.value AND h.row_type IN (11, 14, 255))))",
        )?;
        stats.unresolved_hashes = stats.unique_hashes.saturating_sub(stats.resolved_hashes);
        stats.failures = count(
            "SELECT COUNT(*) FROM entry e JOIN archive a ON a.id = e.archive
             WHERE a.run = ?1 AND e.status IN ('failed', 'unsupported')",
        )? + stats.archives_failed;

        let mut statement = self
            .conn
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
        let mut statement = self
            .conn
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

    /// Writes the canonical LUT pair: every discovered key, with the names a
    /// verified match established.
    ///
    /// With `merge`, the LUT pair in that directory is added first, so a key
    /// or name an earlier scan established is never dropped by this one.
    pub fn export(
        &self,
        directory: &Path,
        overwrite: bool,
        merge: Option<&Path>,
    ) -> Result<Vec<ExportFile>, String> {
        fs::create_dir_all(directory)
            .map_err(|err| format!("cannot create {}: {err}", directory.display()))?;
        let mut files = Vec::new();
        for class in [Class::Hash64, Class::Key32] {
            let namespace = class.namespace();
            let mut keys: Vec<Key> = Vec::new();
            let mut statement = self
                .conn
                .prepare(
                    "SELECT DISTINCT value FROM hash WHERE run = ?1 AND namespace = ?2
                     ORDER BY value",
                )
                .map_err(|err| format!("cannot prepare the key query: {err}"))?;
            let rows = statement
                .query_map(params![self.run.id, namespace], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(|err| format!("cannot read the keys: {err}"))?;
            for row in rows {
                let value = row.map_err(|err| format!("cannot read a key: {err}"))?;
                if let Some(key) = parse_key(&value, class) {
                    keys.push(key);
                }
            }
            drop(statement);
            let mut names: Vec<(Key, String)> = Vec::new();
            let mut statement = self
                .conn
                .prepare(
                    "SELECT DISTINCT m.value, m.name
                     FROM match m
                     JOIN candidate c ON c.id = m.candidate
                     WHERE m.run = ?1 AND m.namespace = ?2
                       AND c.path_like = 1
                       AND m.variant IN ('exact', 'stem')
                       AND (
                         m.namespace = 'hash64'
                         OR EXISTS (
                           SELECT 1 FROM hash h
                           WHERE h.run = m.run AND h.namespace = 'key32'
                             AND h.value = m.value AND h.row_type IN (11, 14, 255)
                         )
                       )
                     ORDER BY m.value, m.name",
                )
                .map_err(|err| format!("cannot prepare the name query: {err}"))?;
            let rows = statement
                .query_map(params![self.run.id, namespace], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|err| format!("cannot read the names: {err}"))?;
            for row in rows {
                let (value, name) = row.map_err(|err| format!("cannot read a name: {err}"))?;
                if let Some(key) = parse_key(&value, class) {
                    names.push((key, name));
                }
            }
            drop(statement);
            if let Some(merge) = merge {
                let path = merge.join(format!("rpf9-{namespace}.lut"));
                if path.is_file() {
                    let previous = lforge_rage9::rpf::names::Lut::read(&path)
                        .map_err(|err| format!("{}: {err}", path.display()))?;
                    for entry in previous.entries() {
                        names.push((entry.hash, entry.name.clone()));
                    }
                    keys.extend(previous.unnamed().iter().copied());
                    keys.extend(previous.entries().iter().map(|entry| entry.hash));
                }
            }
            let table = lforge_rage9::rpf::names::Lut::with_unnamed(class, names, keys)
                .map_err(|err| err.to_string())?;
            let path = directory.join(format!("rpf9-{namespace}.lut"));
            let text = table.to_text();
            crate::output::write_file(&path, overwrite, |writer| {
                writer
                    .write_all(text.as_bytes())
                    .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
                Ok(text.len() as u64)
            })?;
            files.push(ExportFile {
                path: path.display().to_string(),
                namespace: namespace.to_string(),
                keys: table.keys() as u64,
                named: table.entries().len() as u64,
                unnamed: table.unnamed().len() as u64,
                ambiguous: {
                    let mut by_key: BTreeMap<String, std::collections::BTreeSet<&str>> =
                        BTreeMap::new();
                    for entry in table.entries() {
                        by_key
                            .entry(entry.hash.canonical())
                            .or_default()
                            .insert(entry.name.as_str());
                    }
                    by_key.values().filter(|names| names.len() > 1).count() as u64
                },
            });
        }
        Ok(files)
    }
}

#[derive(Debug, Clone)]
pub struct ExportFile {
    pub path: String,
    pub namespace: String,
    pub keys: u64,
    pub named: u64,
    pub unnamed: u64,
    pub ambiguous: u64,
}

fn parse_key(value: &str, class: Class) -> Option<Key> {
    let hex = value.strip_prefix("0x")?;
    if hex.len() != class.width() {
        return None;
    }
    let value = u64::from_str_radix(hex, 16).ok()?;
    Some(match class {
        Class::Hash64 => Key::Hash64(value),
        Class::Key32 => Key::Key32(value as u32),
    })
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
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
        "SELECT id, root, started_at, finished_at, status FROM run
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
        "SELECT id, root, started_at, finished_at, status FROM run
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
    })
}

fn create_run(conn: &Connection, root: &str) -> Result<RunRow, String> {
    let started = now();
    conn.execute(
        "INSERT INTO run (root, started_at, status) VALUES (?1, ?2, 'running')",
        params![root, started],
    )
    .map_err(|err| format!("cannot create the run: {err}"))?;
    Ok(RunRow {
        id: conn.last_insert_rowid(),
        root: root.to_string(),
        started_at: started,
        finished_at: None,
        status: "running".to_string(),
    })
}

#[cfg(test)]
mod tests;
