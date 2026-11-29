//! Tests for inventory, run invalidation and export classification.

use super::tests::{entry, hash64, stored, text};
use super::*;
use lforge_rage9::rpf::names::Lut;
use lforge_rage9::schema::hash::identifier_hash;

#[test]
fn a_metadata_identifier_matches_its_own_text_and_stays_out_of_the_lut() {
    let mut store = Store::in_memory().unwrap();
    let entry = entry(&mut store, "a.rpf", 0);
    let key = identifier_hash(b"Position");
    store
        .add_batch_now(
            entry,
            &[text("Position", "value")],
            &[NewHash::metadata(
                key,
                "metadata_identifier",
                "field",
                "stored",
            )],
        )
        .unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.metadata_hashes, 1);
    assert_eq!(stats.metadata_matched, 1);
    // A metadata identifier is not a path key: it is neither counted as one
    // nor written to a LUT file.
    assert_eq!(stats.unique_hashes, 0);
    assert_eq!(stats.named_keys, 0);
    let temp = tempfile::tempdir().unwrap();
    let files = store.export(temp.path(), false, None).unwrap();
    for file in &files {
        assert_eq!(
            file.keys, 0,
            "{} holds a metadata identifier",
            file.namespace
        );
    }
}

#[test]
fn a_metadata_identifier_does_not_match_a_folded_spelling() {
    let mut store = Store::in_memory().unwrap();
    let entry = entry(&mut store, "a.rpf", 0);
    let key = identifier_hash(b"Position");
    store
        .add_batch_now(
            entry,
            &[text("position", "value")],
            &[NewHash::metadata(
                key,
                "metadata_identifier",
                "field",
                "stored",
            )],
        )
        .unwrap();
    let stats = store.stats().unwrap();
    // The identifier domain is case sensitive, so the lower-case spelling does
    // not reproduce the value.
    assert_eq!(stats.metadata_hashes, 1);
    assert_eq!(stats.metadata_matched, 0);
}

#[test]
fn a_verified_text_that_is_not_a_filename_is_kept_as_a_string() {
    let mut store = Store::in_memory().unwrap();
    let entry = entry(&mut store, "a.rpf", 0);
    let key = hash64("weapon_pistol");
    store
        .add_batch_now(entry, &[text("weapon_pistol", "value")], &[stored(key)])
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let files = store.export(temp.path(), false, None).unwrap();
    let file = files
        .iter()
        .find(|file| file.namespace == "hash64")
        .unwrap();
    assert_eq!(file.keys, 1);
    assert_eq!(file.named_keys, 1);
    assert_eq!(file.name_records, 0);
    assert_eq!(file.string_records, 1);
    assert_eq!(file.unnamed, 0);
    let parsed = Lut::parse(std::fs::read(&file.path).unwrap().as_slice()).unwrap();
    assert_eq!(parsed.entries().len(), 0);
    assert_eq!(parsed.strings().len(), 1);
    assert_eq!(parsed.strings()[0].text, "weapon_pistol");
    assert!(parsed.strings()[0].verified);
    assert_eq!(parsed.keys(), 1);
}

#[test]
fn a_path_like_text_that_is_not_a_safe_path_falls_back_to_a_string() {
    let mut store = Store::in_memory().unwrap();
    let entry = entry(&mut store, "a.rpf", 0);
    // A drive-like `:` is path-like evidence but not a safe archive path, so
    // the match is kept as a string instead of being dropped. A 64-bit key is
    // the stem, as the engine hashes it.
    let key = hash64("levels/a:b");
    store
        .add_batch_now(entry, &[text("levels/a:b.rpf", "value")], &[stored(key)])
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let files = store.export(temp.path(), false, None).unwrap();
    let file = files
        .iter()
        .find(|file| file.namespace == "hash64")
        .unwrap();
    assert_eq!(file.invalid_filenames, 1);
    assert_eq!(file.name_records, 0);
    assert_eq!(file.string_records, 1);
    assert_eq!(file.named_keys, 1);
}

#[test]
fn a_changed_root_file_is_read_again() {
    let mut store = Store::in_memory().unwrap();
    let first = InputIdentity {
        size: 10,
        mtime: 100,
    };
    let (archive, complete) = store
        .ensure_archive("a.rpf", "rpf9", 0, None, true, Some(first))
        .unwrap();
    assert!(!complete);
    store.begin_archive(archive).unwrap();
    entry(&mut store, "a.rpf", 0);
    store
        .finish_archive(archive, status::COMPLETE, None, 1, 10)
        .unwrap();
    let (same, complete) = store
        .ensure_archive("a.rpf", "rpf9", 0, None, true, Some(first))
        .unwrap();
    assert_eq!(same, archive);
    assert!(complete);

    let changed = InputIdentity {
        size: 11,
        mtime: 101,
    };
    let (again, complete) = store
        .ensure_archive("a.rpf", "rpf9", 0, None, true, Some(changed))
        .unwrap();
    assert_eq!(again, archive);
    assert!(!complete, "a changed input must be read again");
    let stats = store.stats().unwrap();
    assert_eq!(stats.archives_pending, 1);
    assert_eq!(stats.entries_discovered, 0);
}

#[test]
fn roots_are_inventory_and_their_identity_is_tracked() {
    let mut store = Store::in_memory().unwrap();
    store
        .record_roots(
            &[RootSpec {
                path: r"D:\GTA VI".to_string(),
                kind: "directory",
                size: None,
                mtime: None,
            }],
            true,
        )
        .unwrap();
    assert!(store.run().inventory_complete);
    assert_eq!(store.stats().unwrap().roots, 1);
    assert_eq!(store.stats().unwrap().roots_complete, 0);

    store
        .mark_root(r"D:\GTA VI", status::COMPLETE, None)
        .unwrap();
    assert_eq!(store.stats().unwrap().roots_complete, 1);

    store
        .record_roots(
            &[RootSpec {
                path: r"D:\GTA VI".to_string(),
                kind: "archive",
                size: Some(5),
                mtime: Some(1),
            }],
            true,
        )
        .unwrap();
    assert_eq!(
        store.stats().unwrap().roots_complete,
        0,
        "a changed identity resets the input"
    );
}

#[test]
fn a_checkpoint_from_another_pipeline_is_invalidated() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("state.sqlite");
    {
        let mut store = Store::open(&path, Some(Path::new("root")), true, true).unwrap();
        let (archive, _) = store
            .ensure_archive("a.rpf", "rpf9", 0, None, true, None)
            .unwrap();
        store.begin_archive(archive).unwrap();
        let entry = entry(&mut store, "a.rpf", 0);
        store
            .add_batch_now(
                entry,
                &[text("levels/props/a", "value")],
                &[stored(hash64("levels/props/a"))],
            )
            .unwrap();
        store
            .finish_archive(archive, status::COMPLETE, None, 1, 1)
            .unwrap();
        store
            .conn
            .execute("UPDATE run SET pipeline = 0", [])
            .unwrap();
    }
    let store = Store::open(&path, Some(Path::new("root")), false, true).unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.entries_discovered, 0);
    assert_eq!(stats.strings, 0);
    assert_eq!(stats.unique_hashes, 0);
    assert_eq!(stats.matches, 0);
    assert_eq!(store.run().pipeline, PIPELINE_VERSION);
    assert_eq!(store.run().status, "pending");
}

#[test]
fn a_schema_one_file_is_migrated_in_place() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE run (id INTEGER PRIMARY KEY, root TEXT NOT NULL,
           started_at TEXT NOT NULL, finished_at TEXT, status TEXT NOT NULL);
         CREATE TABLE archive (id INTEGER PRIMARY KEY, run INTEGER NOT NULL,
           logical_path TEXT NOT NULL, format TEXT NOT NULL, depth INTEGER NOT NULL,
           parent_entry INTEGER, status TEXT NOT NULL, reason TEXT,
           entries INTEGER NOT NULL DEFAULT 0, bytes INTEGER NOT NULL DEFAULT 0,
           updated_at TEXT NOT NULL, UNIQUE (run, logical_path));
         CREATE TABLE hash (id INTEGER PRIMARY KEY, run INTEGER NOT NULL,
           namespace TEXT NOT NULL, value TEXT NOT NULL, entry INTEGER,
           method TEXT NOT NULL, field TEXT NOT NULL DEFAULT '',
           confidence TEXT NOT NULL, row_type INTEGER);
         CREATE TABLE entry (id INTEGER PRIMARY KEY, rejected INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE candidate_key (seq INTEGER PRIMARY KEY, run INTEGER NOT NULL,
           namespace TEXT NOT NULL, value TEXT NOT NULL, candidate INTEGER NOT NULL,
           variant TEXT NOT NULL, name TEXT NOT NULL,
           UNIQUE (run, namespace, value, candidate, variant));
         CREATE TABLE match (run INTEGER NOT NULL, namespace TEXT NOT NULL,
           value TEXT NOT NULL, candidate INTEGER NOT NULL, variant TEXT NOT NULL,
           name TEXT NOT NULL, hash_method TEXT NOT NULL, row_type INTEGER,
           UNIQUE (run, namespace, value, candidate, variant, hash_method, row_type));
         INSERT INTO meta VALUES ('schema', '1');
         INSERT INTO run (id, root, started_at, status) VALUES (1, 'r', 't', 'running');
         INSERT INTO candidate_key VALUES (1, 1, 'hash64', '0x1', 1, 'exact', 'a/b.c');
         INSERT INTO match VALUES (1, 'hash64', '0x1', 1, 'exact', 'a/b.c', 'rpf_row', 0);",
    )
    .unwrap();
    migrate(&conn).unwrap();
    assert!(has_column(&conn, "run", "pipeline").unwrap());
    assert!(has_column(&conn, "archive", "root").unwrap());
    assert!(has_column(&conn, "hash", "kind").unwrap());
    assert!(has_column(&conn, "candidate_key", "text").unwrap());
    assert!(!has_column(&conn, "candidate_key", "name").unwrap());
    assert!(!has_column(&conn, "match", "name").unwrap());
    let (candidate_text, match_text): (String, String) = conn
        .query_row(
            "SELECT k.text, m.text FROM candidate_key k JOIN match m
             ON m.run = k.run AND m.value = k.value",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(candidate_text, "a/b.c");
    assert_eq!(match_text, "a/b.c");
}

#[test]
fn a_candidate_column_is_matched_without_claiming_a_class() {
    let mut store = Store::in_memory().unwrap();
    let entry = entry(&mut store, "a.rpf", 0);
    // Type 111 does not establish a class, so the column is a candidate key:
    // a name is written only if the text reproduces it.
    let key = hash64("levels/props/a");
    store
        .add_batch_now(
            entry,
            &[text("levels/props/a.rpf", "value")],
            &[NewHash::candidate(key, "rpf_row_hash64", Some(111))],
        )
        .unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.matches, 1);
    assert_eq!(stats.named_keys, 1);
    assert_eq!(stats.candidate_keys, 1);
    assert_eq!(stats.unique_hashes, 1);
}

#[test]
fn export_states_the_evidence_of_each_key() {
    let mut store = Store::in_memory().unwrap();
    let entry = entry(&mut store, "a.rpf", 0);
    let established = hash64("levels/props/a");
    let candidate = hash64("levels/props/b");
    store
        .add_batch_now(
            entry,
            &[text("levels/props/a.rpf", "value")],
            &[stored(established)],
        )
        .unwrap();
    store
        .add_batch_now(
            entry,
            &[text("levels/props/b.rpf", "value")],
            &[NewHash::candidate(candidate, "rpf_row_hash64", Some(111))],
        )
        .unwrap();
    store
        .add_baseline(&[Key::Hash64(0x1111_2222_3333_4444)])
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let files = store.export(temp.path(), false, None).unwrap();
    let file = files
        .iter()
        .find(|file| file.namespace == "hash64")
        .unwrap();
    let text = std::fs::read_to_string(&file.path).unwrap();
    assert!(text.starts_with("# leonida-forge-lut: 4\n"), "{text}");
    assert!(text.contains("\tname\tstored\n"), "{text}");
    assert!(text.contains("\tname\tcandidate\n"), "{text}");
    assert!(text.contains("\t*\tunnamed\tbaseline\n"), "{text}");
    let parsed = lforge_rage9::rpf::names::Lut::parse(text.as_bytes()).unwrap();
    assert_eq!(
        parsed.evidence(&established),
        lforge_rage9::rpf::names::Evidence::STORED
    );
    assert_eq!(
        parsed.evidence(&candidate),
        lforge_rage9::rpf::names::Evidence::CANDIDATE
    );
}

#[test]
fn one_writer_per_state_file() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("state.sqlite");
    let first = Store::open(&path, Some(Path::new("root")), true, true).unwrap();
    let second = Store::open(&path, Some(Path::new("root")), false, true);
    assert!(second.is_err(), "a second writer must be refused");
    drop(first);
    let third = Store::open(&path, Some(Path::new("root")), false, true);
    assert!(third.is_ok(), "closing the writer releases the lock");
}

#[test]
fn a_batch_is_invisible_until_it_is_flushed() {
    let mut store = Store::in_memory().unwrap();
    let entry = entry(&mut store, "a.rpf", 0);
    store
        .add_batch(entry, &[text("levels/props/a", "value")], &[])
        .unwrap();
    assert_eq!(store.stats().unwrap().strings, 0);
    store.flush().unwrap();
    assert_eq!(store.stats().unwrap().strings, 1);
}

#[test]
fn a_flush_writes_each_text_once_and_keeps_its_key() {
    let mut store = Store::in_memory().unwrap();
    let entry = entry(&mut store, "a.rpf", 0);
    let key = hash64("levels/props/a");
    store
        .add_batch(
            entry,
            &[
                text("levels/props/a.rpf", "value"),
                text("levels/props/a.rpf", "value"),
            ],
            &[stored(key)],
        )
        .unwrap();
    let flushed = store.flush().unwrap();
    assert_eq!(flushed.new_candidates, 1);
    // A 64-bit key is the stem, a 32-bit key covers the exact text and its
    // stem, and the text's metadata identifier is a fourth key, so one
    // candidate yields four keys.
    assert_eq!(flushed.new_keys, 4);
    assert_eq!(flushed.occurrences, 1);
    assert_eq!(flushed.new_hashes, 1);
    // A second flush of the same text adds no candidate and no key.
    store
        .add_batch(entry, &[text("levels/props/a.rpf", "value")], &[])
        .unwrap();
    let again = store.flush().unwrap();
    assert_eq!(again.new_candidates, 0);
    assert_eq!(again.new_keys, 0);
    assert_eq!(store.stats().unwrap().strings, 1);
}
