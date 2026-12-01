use super::*;

fn store() -> Store {
    Store::in_memory().unwrap()
}

pub(super) fn text<'a>(text: &'a str, origin: &'static str) -> TextCandidate<'a> {
    TextCandidate {
        text,
        origin,
        format: "test",
    }
}

pub(super) fn entry(store: &mut Store, archive_name: &str, ordinal: i64) -> i64 {
    new_entry(store, archive_name, ordinal)
}

pub(super) fn hash64(text: &str) -> Key {
    hash64_of(text)
}

pub(super) fn stored(key: Key) -> NewHash {
    NewHash::stored(key, "rpf_row", Some(0))
}

/// A fresh entry in a fresh archive, and its identity.
fn new_entry(store: &mut Store, archive_name: &str, ordinal: i64) -> i64 {
    let (archive, _) = store
        .ensure_archive(archive_name, "test", 0, None, false, None)
        .unwrap();
    store.begin_archive(archive).unwrap();
    store
        .record_entry(
            archive,
            ordinal,
            "row",
            None,
            Some(0),
            &format!("{archive_name}#{ordinal}"),
            Some(1),
        )
        .unwrap()
}

fn hash64_of(text: &str) -> Key {
    Key::Hash64(lforge_rage9::rpf::names::hash64(text.as_bytes()))
}

fn key32_of(text: &str) -> Key {
    Key::Key32(lforge_rage9::rpf::names::joaat(text.as_bytes()))
}

#[test]
fn a_string_found_before_its_hash_still_matches() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    store
        .add_batch_now(entry, &[text("levels/props/a", "value")], &[])
        .unwrap();
    assert_eq!(store.stats().unwrap().matches, 0);
    store
        .add_batch_now(
            entry,
            &[],
            &[NewHash::stored(
                hash64_of("levels/props/a"),
                "rpf_row",
                Some(0),
            )],
        )
        .unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.unique_hashes, 1);
    assert_eq!(stats.matched_strings, 1);
    assert_eq!(stats.resolved_hashes, 1);
    assert_eq!(stats.unresolved_hashes, 0);
}

#[test]
fn a_hash_found_before_its_string_still_matches() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    store
        .add_batch_now(
            entry,
            &[],
            &[NewHash::stored(
                hash64_of("levels/props/a"),
                "rpf_row",
                Some(0),
            )],
        )
        .unwrap();
    assert_eq!(store.stats().unwrap().matches, 0);
    store
        .add_batch_now(entry, &[text("levels/props/a", "value")], &[])
        .unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.matched_strings, 1);
}

#[test]
fn a_string_and_its_hash_in_different_archives_still_match() {
    let mut store = store();
    let first = new_entry(&mut store, "a.rpf", 0);
    let second = new_entry(&mut store, "b.rpf", 0);
    store
        .add_batch_now(first, &[text("levels/props/a", "value")], &[])
        .unwrap();
    store
        .add_batch_now(
            second,
            &[],
            &[NewHash::stored(
                hash64_of("levels/props/a"),
                "rpf_row",
                Some(0),
            )],
        )
        .unwrap();
    assert_eq!(store.stats().unwrap().matched_strings, 1);
}

#[test]
fn duplicate_candidates_and_hashes_are_idempotent() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    let hash = NewHash::stored(hash64_of("levels/props/a"), "rpf_row", Some(0));
    for _ in 0..3 {
        store
            .add_batch_now(
                entry,
                &[
                    text("levels/props/a", "value"),
                    text("levels/props/a", "attribute_value"),
                ],
                std::slice::from_ref(&hash),
            )
            .unwrap();
    }
    let stats = store.stats().unwrap();
    assert_eq!(stats.hashes, 1);
    assert_eq!(stats.strings, 1);
    assert_eq!(stats.matched_strings, 1);
}

#[test]
fn two_names_for_one_hash_are_both_kept_and_reported_ambiguous() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    let key = hash64_of("levels/props/a");
    store
        .add_batch_now(
            entry,
            &[
                text("levels/props/a", "value"),
                text("levels/props/a.bin", "value"),
            ],
            &[NewHash::stored(key, "rpf_row", Some(0))],
        )
        .unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.unique_hashes, 1);
    assert_eq!(stats.matched_strings, 2);
    assert_eq!(stats.collisions, 1);
    assert_eq!(stats.ambiguous_keys, 1);
}

#[test]
fn an_unmatched_string_stays_out_of_the_lut() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    store
        .add_batch_now(
            entry,
            &[text("levels/unknown/asset", "value")],
            &[NewHash::stored(
                hash64_of("levels/props/other"),
                "rpf_row",
                Some(0),
            )],
        )
        .unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.strings, 1);
    assert_eq!(stats.matched_strings, 0);
    assert_eq!(stats.unresolved_hashes, 1);
}

#[test]
fn export_writes_only_texts_that_reproduce_their_key() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    let matched = hash64_of("levels/props/a");
    let unmatched = Key::Hash64(0x1234_5678_9ABC_DEF0);
    store
        .add_batch_now(
            entry,
            &[text("levels/props/a.rpf", "value")],
            &[
                NewHash::stored(matched, "rpf_row", Some(0)),
                NewHash::stored(unmatched, "rpf_row", Some(0)),
            ],
        )
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let files = store.export(temp.path(), false, None).unwrap();
    let file = files
        .iter()
        .find(|file| file.namespace == "hash64")
        .unwrap();
    // Both keys stay in the file: the named one as a text, the other with an
    // empty text column, so a later name can still be matched to it.
    assert_eq!(file.keys, 2);
    assert_eq!(file.named_keys, 1);
    assert_eq!(file.name_records, 0);
    assert_eq!(file.string_records, 1);
    assert_eq!(file.unnamed, 1);
    let text = std::fs::read_to_string(&file.path).unwrap();
    assert!(text.starts_with("# leonida-forge-lut: 6\n"), "{text}");
    assert!(text.contains("\tlevels/props/a\tfilename\n"), "{text}");
    assert!(
        text.contains(&format!("{}\t\t\n", unmatched.canonical())),
        "{text}"
    );
    assert_eq!(file.by_use.get("filename"), Some(&1), "{file:?}");
    let parsed = lforge_rage9::rpf::names::Lut::parse(text.as_bytes()).unwrap();
    assert_eq!(parsed.strings().len(), 1);
    assert!(parsed.strings()[0].verified);
    assert_eq!(parsed.strings()[0].uses, Use::FILENAME);
    assert_eq!(parsed.unnamed(), [unmatched].as_slice());
}

/// A text can address a key and still not be a name, or not be writable at all.
/// Both are counted, so an export cannot look complete while dropping records.
#[test]
fn export_counts_the_texts_it_cannot_write_and_those_that_are_not_names() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    let named = hash64_of("levels/props/a");
    let escaped = hash64_of("levels/a:b");
    let unwritable = hash64_of("levels/bell\u{7}c");
    store
        .add_batch_now(
            entry,
            &[
                text("levels/props/a.rpf", "value"),
                text("levels/a:b.rpf", "value"),
                text("levels/bell\u{7}c.rpf", "value"),
            ],
            &[
                NewHash::stored(named, "rpf_row", Some(0)),
                NewHash::stored(escaped, "rpf_row", Some(0)),
                NewHash::stored(unwritable, "rpf_row", Some(0)),
            ],
        )
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let files = store.export(temp.path(), false, None).unwrap();
    let file = files
        .iter()
        .find(|file| file.namespace == "hash64")
        .unwrap();
    // The control character cannot go on a record line and is dropped.
    assert_eq!(file.string_records, 2, "{file:?}");
    assert_eq!(file.invalid_filenames, 1, "{file:?}");
    // A colon is not a character a name may hold, so the text is written,
    // states no use, and is still counted: a filename lookup would apply it as
    // a fallback.
    assert_eq!(file.by_use.get("unknown"), Some(&1), "{file:?}");
    assert_eq!(file.by_use.get("filename"), Some(&1), "{file:?}");
    assert_eq!(file.unsafe_texts, 1, "{file:?}");
}

#[test]
fn a_key32_name_needs_a_class_verified_row() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    let key = key32_of("levels/props/a");
    store
        .add_batch_now(
            entry,
            &[text("levels/props/a", "value")],
            &[NewHash::unclassified(32, key.value(), "rpf_row", Some(0))],
        )
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let files = store.export(temp.path(), false, None).unwrap();
    let file = files.iter().find(|file| file.namespace == "key32").unwrap();
    assert_eq!(file.keys, 0, "an unverified column is not a key32 key");
    assert_eq!(store.stats().unwrap().unclassified_values, 1);

    let second = new_entry(&mut store, "b.rpf", 0);
    store
        .add_batch_now(
            second,
            &[text("levels/props/a", "value")],
            &[NewHash::stored(key, "rpf_row", Some(255))],
        )
        .unwrap();
    let files = store.export(temp.path(), true, None).unwrap();
    let file = files.iter().find(|file| file.namespace == "key32").unwrap();
    assert_eq!(file.named_keys, 1);
}

#[test]
fn a_completed_archive_is_not_reported_as_pending() {
    let mut store = store();
    let (archive, complete) = store
        .ensure_archive("a.rpf", "rpf9", 0, None, true, None)
        .unwrap();
    assert!(!complete);
    store.begin_archive(archive).unwrap();
    store
        .finish_archive(archive, status::COMPLETE_WITH_FAILURES, None, 3, 100)
        .unwrap();
    let (same, complete) = store
        .ensure_archive("a.rpf", "rpf9", 0, None, true, None)
        .unwrap();
    assert_eq!(same, archive);
    assert!(complete);
    let stats = store.stats().unwrap();
    assert_eq!(stats.archives_with_failures, 1);
    assert_eq!(stats.archives_pending, 0);
}

#[test]
fn retry_resets_failed_archives_and_entries() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    store
        .finish_entry(
            entry,
            status::FAILED,
            Some("decoding"),
            Some("bad"),
            0,
            0,
            0,
            0,
            None,
        )
        .unwrap();
    let archive = store
        .ensure_archive("a.rpf", "rpf9", 0, None, false, None)
        .unwrap()
        .0;
    store
        .finish_archive(archive, status::FAILED, Some("bad"), 0, 0)
        .unwrap();
    assert_eq!(store.stats().unwrap().entries_failed, 1);
    assert_eq!(store.stats().unwrap().archives_failed, 1);
    assert_eq!(store.retry_failed().unwrap(), 1);
    assert_eq!(store.stats().unwrap().entries_failed, 0);
    assert_eq!(store.stats().unwrap().archives_pending, 1);
}

#[test]
fn an_interrupted_archive_keeps_the_entries_it_finished() {
    let mut store = store();
    let (archive, _) = store
        .ensure_archive("a.rpf", "test", 0, None, true, None)
        .unwrap();
    store.begin_archive(archive).unwrap();
    for ordinal in 0..3 {
        let id = store
            .record_entry(
                archive,
                ordinal,
                "row",
                None,
                Some(0),
                &format!("a.rpf!/row:{ordinal}"),
                Some(1),
            )
            .unwrap();
        store
            .finish_entry(id, status::SCANNED, None, None, 1, 0, 0, 10, None)
            .unwrap();
    }
    let failed = store
        .record_entry(archive, 3, "row", None, Some(0), "a.rpf!/row:3", Some(1))
        .unwrap();
    store
        .finish_entry(
            failed,
            status::FAILED,
            Some("decoding"),
            Some("bad"),
            0,
            0,
            0,
            0,
            None,
        )
        .unwrap();
    let done = store.resume_archive(archive).unwrap();
    assert_eq!(done.into_iter().collect::<Vec<_>>(), vec![0, 1, 2]);
    assert_eq!(store.archive_totals(archive).unwrap(), (4, 30, 1));
}

#[test]
fn retrying_an_archive_releases_the_nested_archive_that_points_into_it() {
    let mut store = store();
    let parent = store
        .ensure_archive("a.rpf", "test", 0, None, true, None)
        .unwrap()
        .0;
    store.begin_archive(parent).unwrap();
    let holder = store
        .record_entry(parent, 0, "row", None, Some(0), "a.rpf#0", Some(1))
        .unwrap();
    let (nested, _) = store
        .ensure_archive("a.rpf!/row:0", "test", 1, Some(holder), false, None)
        .unwrap();
    store
        .finish_archive(nested, status::COMPLETE, None, 0, 0)
        .unwrap();
    store.begin_archive(parent).unwrap();
    assert_eq!(
        store.archive_status("a.rpf!/row:0").unwrap().as_deref(),
        Some(status::COMPLETE)
    );
    let holder = store
        .record_entry(parent, 0, "row", None, Some(0), "a.rpf#0", Some(1))
        .unwrap();
    let (again, complete) = store
        .ensure_archive("a.rpf!/row:0", "test", 1, Some(holder), false, None)
        .unwrap();
    assert_eq!(again, nested);
    assert!(complete);
}

#[test]
fn state_survives_reopening_the_file() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("state.sqlite");
    {
        let mut store = Store::open(&path, Some(Path::new("root")), true, true).unwrap();
        let (archive, _) = store
            .ensure_archive("a.rpf", "rpf9", 0, None, false, None)
            .unwrap();
        store.begin_archive(archive).unwrap();
        let entry = store
            .record_entry(archive, 0, "row", None, Some(0), "a.rpf#0", Some(1))
            .unwrap();
        store
            .add_batch_now(
                entry,
                &[text("levels/props/a", "value")],
                &[NewHash::stored(
                    hash64_of("levels/props/a"),
                    "rpf_row",
                    Some(0),
                )],
            )
            .unwrap();
        store
            .finish_entry(
                entry,
                status::SCANNED,
                None,
                None,
                1,
                1,
                0,
                1,
                Some("binary"),
            )
            .unwrap();
        store
            .finish_archive(archive, status::COMPLETE, None, 1, 1)
            .unwrap();
    }
    let reopened = Store::open(&path, Some(Path::new("root")), false, false).unwrap();
    let stats = reopened.stats().unwrap();
    assert_eq!(stats.matched_strings, 1);
    assert_eq!(stats.entries_scanned, 1);
    assert_eq!(stats.archives_completed, 1);
}

#[test]
fn export_merges_a_previous_lut_instead_of_dropping_it() {
    use lforge_rage9::rpf::names::Lut;

    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    let discovered = hash64_of("levels/props/a");
    store
        .add_batch_now(
            entry,
            &[text("levels/props/a.rpf", "value")],
            &[NewHash::stored(discovered, "rpf_row", Some(0))],
        )
        .unwrap();
    let previous_named = hash64_of("levels/previous/b");
    let previous_unnamed = Key::Hash64(0x1111_2222_3333_4444);
    let previous = Lut::with_unnamed(
        Class::Hash64,
        [(previous_named, "levels/previous/b.rpf".to_string())],
        [previous_unnamed],
    )
    .unwrap();
    let merge = tempfile::tempdir().unwrap();
    std::fs::write(
        merge.path().join(Class::Hash64.lut_file()),
        previous.to_text(),
    )
    .unwrap();
    let output = tempfile::tempdir().unwrap();
    let files = store
        .export(output.path(), false, Some(merge.path()))
        .unwrap();
    let file = files
        .iter()
        .find(|file| file.namespace == "hash64")
        .unwrap();
    // The scan's own key, the merged name and the merged unresolved key.
    assert_eq!(file.keys, 3);
    let text = std::fs::read_to_string(&file.path).unwrap();
    assert!(text.contains("\tlevels/props/a\tfilename\n"), "{text}");
    assert!(text.contains("\tlevels/previous/b\tfilename\n"), "{text}");
    // A key an earlier table wrote without a text is carried over, so a name
    // imported later can still reach it.
    assert!(
        text.contains(&format!("{}\t\t\n", previous_unnamed.canonical())),
        "{text}"
    );
}

#[test]
fn failures_are_listed_with_their_stage() {
    let mut store = store();
    let entry = new_entry(&mut store, "a.rpf", 0);
    store
        .finish_entry(
            entry,
            status::FAILED,
            Some("compression"),
            Some("unsupported compression"),
            0,
            0,
            0,
            0,
            None,
        )
        .unwrap();
    let failures = store.failures(10).unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].stage, "compression");
    assert_eq!(failures[0].reason, "unsupported compression");
}
