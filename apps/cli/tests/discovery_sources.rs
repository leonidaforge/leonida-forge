//! `lforge discovery` across source kinds: the executable, loose files and
//! the metadata identifier namespace. Every fixture is synthetic; no game file
//! or extracted payload is used.

mod common;

use std::path::Path;

use common::{ZipEntry, assemble, lforge, pe_image, spec, stderr, write_archive, zip_with_entries};
use lforge_rage9::rpf::names::hash64;
use serde_json::Value;

fn stdout(output: &std::process::Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn scan(root: &Path, state: &Path, temp: &Path) -> std::process::Output {
    lforge(&[
        "debug",
        "discovery",
        "scan",
        root.to_str().unwrap(),
        "--state",
        state.to_str().unwrap(),
        "--temp",
        temp.to_str().unwrap(),
        "--overwrite",
        "--json",
    ])
}

fn document(output: &std::process::Output) -> Value {
    serde_json::from_str(stdout(output)).unwrap_or_else(|err| {
        panic!(
            "not one JSON document ({err}): {}\n{}",
            stdout(output),
            stderr(output)
        )
    })
}

fn nul_terminated(text: &str) -> Vec<u8> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    bytes
}

fn utf16_nul_terminated(text: &str) -> Vec<u8> {
    let mut bytes: Vec<u8> = text
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

#[test]
fn an_executable_is_read_over_every_byte_it_stores() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();

    // One hash for a string in a section, one for a string in the overlay.
    let mut in_section = spec(b"payload");
    in_section.hash = Some(hash64(b"levels/props/insection"));
    let mut in_overlay = spec(b"payload");
    in_overlay.hash = Some(hash64(b"levels/props/overlay"));
    let archive = assemble(&[in_section, in_overlay], &[]);
    write_archive(&root, "a.rpf", &archive);

    let image = pe_image(
        &[(".rdata", nul_terminated("levels/props/insection.rpf"))],
        &utf16_nul_terminated("levels/props/overlay.rpf"),
    );
    std::fs::write(root.join("game.exe"), image).unwrap();

    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let output = scan(&root, &state, &work);
    let summary = document(&output);
    assert_eq!(summary["run"]["status"], "complete", "{summary}");
    // Both hashes are matched: one from a section, one from the overlay, which
    // no section covers.
    assert_eq!(summary["stats"]["matches"]["named_keys"], 2, "{summary}");

    // The inventory says the executable is a PE image and the archive an RPF9.
    let inventory = lforge(&[
        "debug",
        "discovery",
        "inventory",
        "--path",
        root.to_str().unwrap(),
        "--json",
    ]);
    assert!(inventory.status.success(), "{}", stderr(&inventory));
    let listed = document(&inventory);
    assert_eq!(listed["by_kind"]["pe"], 1, "{listed}");
    assert_eq!(listed["by_kind"]["rpf9"], 1, "{listed}");
}

#[test]
fn a_loose_file_is_scanned_and_its_strings_match_archive_hashes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();

    let mut hashed = spec(b"payload");
    hashed.hash = Some(hash64(b"levels/props/loose"));
    write_archive(&root, "a.rpf", &assemble(&[hashed], &[]));

    // A configuration file that no archive reader accepts.
    std::fs::write(
        root.join("settings.ini"),
        "[paths]\nroot=levels/props/loose.rpf\n",
    )
    .unwrap();

    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let summary = document(&scan(&root, &state, &work));
    assert_eq!(summary["run"]["status"], "complete", "{summary}");
    assert_eq!(summary["stats"]["roots"]["total"], 2, "{summary}");
    assert_eq!(summary["stats"]["matches"]["named_keys"], 1, "{summary}");
}

#[test]
fn a_file_that_is_not_an_archive_is_still_recorded_as_a_source() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("blob.bin"), [0u8; 64]).unwrap();

    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let summary = document(&scan(&root, &state, &work));
    assert_eq!(summary["run"]["status"], "complete", "{summary}");
    assert_eq!(summary["stats"]["roots"]["total"], 1, "{summary}");
    assert_eq!(summary["stats"]["entries"]["scanned"], 1, "{summary}");
}

#[test]
fn a_nested_zip_entry_that_is_not_an_archive_is_scanned_not_dropped() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let zip = zip_with_entries(&[
        ZipEntry::stored("notes.txt", b"levels/props/a.rpf"),
        ZipEntry::stored("data.bin", &[1u8; 32]),
    ]);
    write_archive(&root, "a.zip", &zip);

    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let summary = document(&scan(&root, &state, &work));
    assert_eq!(summary["run"]["status"], "complete", "{summary}");
    assert_eq!(summary["stats"]["entries"]["scanned"], 2, "{summary}");
}

#[test]
fn only_one_json_document_is_written_when_the_scan_is_partial() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let zip = zip_with_entries(&[
        ZipEntry::stored("good.txt", b"levels/props/a.rpf"),
        ZipEntry::with_method("bad.bin", b"data", 99),
    ]);
    write_archive(&root, "a.zip", &zip);

    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let output = scan(&root, &state, &work);
    assert_eq!(output.status.code(), Some(3));
    // Parsing stdout must succeed: a second document would make it invalid.
    let summary = document(&output);
    assert_eq!(
        summary["run"]["status"], "complete_with_failures",
        "{summary}"
    );
}

#[test]
fn a_scan_records_active_time_and_each_root_outcome() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    write_archive(&root, "a.rpf", &assemble(&[spec(b"payload")], &[]));
    std::fs::write(root.join("notes.txt"), b"levels/props/a.rpf\n").unwrap();

    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let summary = document(&scan(&root, &state, &work));

    // The time is recorded as each source finishes, not only at the end, so a
    // killed run still reports what it did.
    assert!(
        summary["run"]["active_seconds"].as_f64().unwrap() > 0.0,
        "{summary}"
    );
    // Every root file is marked with its own outcome.
    assert_eq!(summary["stats"]["roots"]["total"], 2, "{summary}");
    assert_eq!(summary["stats"]["roots"]["complete"], 2, "{summary}");
    assert_eq!(summary["stats"]["roots"]["failed"], 0, "{summary}");
}
