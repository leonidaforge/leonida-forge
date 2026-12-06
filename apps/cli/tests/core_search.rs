//! `lforge_core::search`, on synthetic RPF9 archives.
//!
//! Every fixture is built in memory. The module is the engine the CLI and the
//! desktop use, so these tests cover the shared behaviour rather than one
//! front end's formatting.

mod common;

use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use common::{Spec, assemble, assemble_processed, spec, write_archive};
use lforge_core::search::{Event, Filters, Flow, SearchOptions, Summary, TypeGroup, search};
use lforge_rage9::rpf::names::{hash64, joaat};

fn run(
    path: &Path,
    filters: Filters,
    recursive: bool,
    cancel: &AtomicBool,
) -> (Vec<lforge_core::search::Row>, Summary) {
    let options = SearchOptions {
        recursive,
        ..SearchOptions::default()
    };
    let mut rows = Vec::new();
    let summary = search(
        path,
        &filters,
        &options,
        &mut |event| {
            if let Event::Match(row) = event {
                rows.push(*row);
            }
            Flow::Continue
        },
        cancel,
    )
    .unwrap();
    (rows, summary)
}

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

/// The same run with a chosen number of root archives read at once.
fn run_with_workers(
    scope: &Path,
    filters: &Filters,
    workers: usize,
) -> (Vec<lforge_core::search::Row>, Summary) {
    let options = SearchOptions {
        recursive: true,
        workers,
        ..SearchOptions::default()
    };
    let mut rows = Vec::new();
    let summary = search(
        scope,
        filters,
        &options,
        &mut |event| {
            if let Event::Match(row) = event {
                rows.push(*row);
            }
            Flow::Continue
        },
        &no_cancel(),
    )
    .unwrap();
    (rows, summary)
}

#[test]
fn reading_roots_on_several_threads_keeps_the_rows_in_scope_order() {
    let temp = tempfile::tempdir().unwrap();
    let files = ["alpha.rpf", "beta.rpf", "gamma.rpf", "delta.rpf"];
    for (index, file) in files.iter().enumerate() {
        let name = format!("seen{index}.txt");
        write_archive(
            temp.path(),
            file,
            &assemble(&[named(name.as_bytes(), &name)], &[]),
        );
        fs::write(
            temp.path().join(format!("{file}.names.txt")),
            key32_line(&name),
        )
        .unwrap();
    }
    let filters = Filters {
        name: Some("seen".to_string()),
        ..Filters::default()
    };

    let (one, one_summary) = run_with_workers(temp.path(), &filters, 1);
    let (four, four_summary) = run_with_workers(temp.path(), &filters, 4);
    let paths = |rows: &[lforge_core::search::Row]| {
        rows.iter()
            .map(|row| row.path.display().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(one.len(), 4, "one match per archive");
    assert_eq!(paths(&one), paths(&four), "the row order does not change");
    assert_eq!(one_summary.matched, four_summary.matched);
    assert_eq!(one_summary.archives_opened, four_summary.archives_opened);
    assert_eq!(one_summary.skipped, four_summary.skipped);
    assert!(four_summary.complete);
}

/// A named row whose name is in the archive's sidecar table. Type 255 uses
/// the 32-bit key class, so the name is a `key32` of the full name.
fn named(payload: &[u8], name: &str) -> Spec {
    Spec {
        type_id: 255,
        key: Some(joaat(name.as_bytes())),
        ..spec(payload)
    }
}

/// A sidecar line that binds `name` to the key a type-255 row stores.
fn key32_line(name: &str) -> String {
    format!("key32:{:08X}\t{name}", joaat(name.as_bytes()))
}

/// A sidecar line that binds `name` to the hash64 of `stem`.
fn hash64_line(stem: &str, name: &str) -> String {
    format!("hash64:{:016X}\t{name}", hash64(stem.as_bytes()))
}

#[test]
fn a_single_archive_matches_by_name() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(
        temp.path(),
        "one.rpf",
        &assemble(
            &[named(b"first", "a/one.txt"), named(b"second", "b/two.txt")],
            &[],
        ),
    );
    fs::write(
        temp.path().join("one.rpf.names.txt"),
        [key32_line("a/one.txt"), key32_line("b/two.txt")].join("\n"),
    )
    .unwrap();
    let filters = Filters {
        name: Some("two".to_string()),
        ..Filters::default()
    };
    let (rows, summary) = run(&path, filters, true, &no_cancel());
    assert_eq!(rows.len(), 1);
    assert_eq!(summary.matched, 1);
    assert!(summary.complete);
    assert_eq!(summary.archives_opened, 1);
    assert!(rows[0].path.display().ends_with("b/two.txt"));
}

#[test]
fn a_nested_archive_is_entered_only_when_recursive() {
    let temp = tempfile::tempdir().unwrap();
    let inner = assemble(&[named(b"leaf", "leaf.txt")], &[]);
    let outer = assemble(&[spec(&inner)], &[]);
    let path = write_archive(temp.path(), "outer.rpf", &outer);
    fs::write(
        temp.path().join("outer.rpf.names.txt"),
        key32_line("leaf.txt"),
    )
    .unwrap();

    let (shallow, _) = run(&path, Filters::default(), false, &no_cancel());
    assert_eq!(shallow.len(), 1);
    assert_eq!(shallow[0].depth, 0);

    let (deep, summary) = run(&path, Filters::default(), true, &no_cancel());
    assert_eq!(deep.len(), 2);
    assert_eq!(deep[1].depth, 1);
    assert_eq!(summary.archives_opened, 2);
}

#[test]
fn a_directory_of_archives_is_searched() {
    let temp = tempfile::tempdir().unwrap();
    write_archive(
        temp.path(),
        "a.rpf",
        &assemble(&[named(b"a", "a.txt")], &[]),
    );
    write_archive(
        temp.path(),
        "b.rpf",
        &assemble(&[named(b"b", "b.txt")], &[]),
    );
    fs::write(temp.path().join("a.rpf.names.txt"), key32_line("a.txt")).unwrap();
    fs::write(temp.path().join("b.rpf.names.txt"), key32_line("b.txt")).unwrap();
    let (rows, summary) = run(temp.path(), Filters::default(), false, &no_cancel());
    assert_eq!(rows.len(), 2);
    assert_eq!(summary.archives_opened, 2);
    assert!(summary.complete);
}

#[test]
fn names_differing_only_by_case_keep_their_identity() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(
        temp.path(),
        "case.rpf",
        &assemble(
            &[named(b"upper", "Foo.txt"), named(b"lower", "foo.txt")],
            &[],
        ),
    );
    fs::write(
        temp.path().join("case.rpf.names.txt"),
        [key32_line("Foo.txt"), key32_line("foo.txt")].join("\n"),
    )
    .unwrap();
    let (rows, _) = run(&path, Filters::default(), false, &no_cancel());
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].path.identity(), rows[1].path.identity());
}

#[test]
fn an_unnamed_entry_is_found_by_its_stored_key() {
    let temp = tempfile::tempdir().unwrap();
    let key = joaat(b"readme");
    let row = Spec {
        type_id: 255,
        key: Some(key),
        ..spec(b"payload")
    };
    let path = write_archive(temp.path(), "keys.rpf", &assemble(&[row], &[]));
    let filters = Filters {
        hash: None,
        ..Filters::default()
    };
    let (rows, _) = run(&path, filters, false, &no_cancel());
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].entry.key,
        Some(lforge_rage9::rpf::names::Key::Key32(key))
    );
}

#[test]
fn an_empty_result_is_complete() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(
        temp.path(),
        "one.rpf",
        &assemble(&[named(b"x", "x.txt")], &[]),
    );
    fs::write(temp.path().join("one.rpf.names.txt"), key32_line("x.txt")).unwrap();
    let filters = Filters {
        name: Some("nothing".to_string()),
        ..Filters::default()
    };
    let (rows, summary) = run(&path, filters, false, &no_cancel());
    assert!(rows.is_empty());
    assert_eq!(summary.matched, 0);
    assert!(summary.complete);
}

#[test]
fn cancelling_is_reported_as_partial() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(temp.path(), "one.rpf", &assemble(&[spec(b"x")], &[]));
    let cancel = AtomicBool::new(true);
    let (_, summary) = run(&path, Filters::default(), false, &cancel);
    assert!(summary.cancelled);
    assert!(!summary.complete);
}

#[test]
fn one_corrupt_archive_leaves_the_run_partial() {
    let temp = tempfile::tempdir().unwrap();
    write_archive(temp.path(), "good.rpf", &assemble(&[spec(b"x")], &[]));
    write_archive(temp.path(), "bad.rpf", b"not an archive");
    let (rows, summary) = run(temp.path(), Filters::default(), false, &no_cancel());
    assert_eq!(rows.len(), 1);
    assert_eq!(summary.skipped.len(), 1);
    assert!(!summary.complete);
}

#[test]
fn a_processed_table_without_an_executable_is_skipped() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(
        temp.path(),
        "processed.rpf",
        &assemble_processed(&[spec(b"x")], 1),
    );
    let (rows, summary) = run(&path, Filters::default(), false, &no_cancel());
    assert!(rows.is_empty());
    assert_eq!(summary.skipped.len(), 1);
    assert!(!summary.complete);
}

#[test]
fn the_type_group_filter_uses_types_and_declared_names() {
    let temp = tempfile::tempdir().unwrap();
    let rows = [
        named(b"video", "clip.bk2"),
        named(b"audio", "sound.awc"),
        Spec {
            type_id: 5,
            hash: Some(hash64(b"dictionary")),
            ..spec(b"texture")
        },
        Spec {
            type_id: 1,
            hash: Some(hash64(b"model_file")),
            ..spec(b"model")
        },
        named(b"document", "readme.txt"),
    ];
    let path = write_archive(temp.path(), "groups.rpf", &assemble(&rows, &[]));
    fs::write(
        temp.path().join("groups.rpf.names.txt"),
        [
            key32_line("clip.bk2"),
            key32_line("sound.awc"),
            hash64_line("dictionary", "dictionary.ztd"),
            hash64_line("model_file", "model_file.zmf"),
            key32_line("readme.txt"),
        ]
        .join("\n"),
    )
    .unwrap();
    for (group, expected) in [
        (TypeGroup::Video, "clip.bk2"),
        (TypeGroup::Audio, "sound.awc"),
        (TypeGroup::Textures, "dictionary.ztd"),
        (TypeGroup::Models, "model_file.zmf"),
        (TypeGroup::Other, "readme.txt"),
    ] {
        let filters = Filters {
            group: Some(group),
            ..Filters::default()
        };
        let (matched, _) = run(&path, filters, false, &no_cancel());
        assert_eq!(matched.len(), 1, "group {}", group.label());
        assert!(
            matched[0].path.display().ends_with(expected),
            "group {} matched {}",
            group.label(),
            matched[0].path.display()
        );
    }
}
