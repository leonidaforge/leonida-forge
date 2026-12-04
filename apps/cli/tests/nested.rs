//! Nested archive traversal: content-based recognition, explicit selectors,
//! location and the logical-versus-stored distinction. All fixtures are
//! synthetic.

mod common;

use std::io::Write;
use std::path::Path;
use std::process::Output;

use common::{
    assemble, assemble_shared_payload, deflate, lforge, spec, stderr, write_archive, zip_entries,
};
use serde_json::Value;
use zip::write::SimpleFileOptions;

/// A minimal RBF0 document whose only content is a text node of `tag` bytes.
/// The report carries its length, so a leaf can be identified.
fn rbf0(tag: u32) -> Vec<u8> {
    let mut bytes = b"RBF0".to_vec();
    bytes.extend_from_slice(&0xFFFBu16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    // Root token, empty name, reserved word, no attributes.
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    // A text node of `tag` bytes, then the root terminator.
    bytes.extend_from_slice(&0xFFFDu16.to_le_bytes());
    bytes.extend_from_slice(&tag.to_le_bytes());
    bytes.extend_from_slice(&vec![b'A'; tag as usize]);
    bytes.extend_from_slice(&0xFFFFu16.to_le_bytes());
    bytes
}

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut out);
    for (name, data) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
    out.into_inner()
}

fn rpf9(rows: &[Vec<u8>]) -> Vec<u8> {
    let specs: Vec<_> = rows.iter().map(|row| spec(row)).collect();
    assemble(&specs, &[])
}

fn json(output: &Output) -> Value {
    assert!(output.status.success(), "{}", stderr(output));
    serde_json::from_slice(&output.stdout).expect("JSON document")
}

fn inspect(archive: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["debug", "archive", "inspect", archive.to_str().unwrap()];
    args.extend_from_slice(extra);
    args.push("--json");
    json(&lforge(&args))
}

/// The canonical paths of the files an archive lists, in row order.
fn entries(archive: &Path) -> Vec<String> {
    let listing = lforge(&["archive", "ls", archive.to_str().unwrap(), "--json"]);
    let listing = json(&listing);
    listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_string())
        .collect()
}

/// Inspects one canonical entry path through the documented command.
fn inspect_entry(entry: &str, extra: &[&str]) -> Value {
    let mut args = vec!["archive", "inspect", entry, "--json"];
    args.extend_from_slice(extra);
    json(&lforge(&args))
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    write_archive(dir, name, bytes)
}

#[test]
fn an_rpf9_inside_an_rpf9_is_traversed_by_row_index() {
    let temp = tempfile::tempdir().unwrap();
    let inner = rpf9(&[rbf0(1)]);
    let outer = rpf9(&[inner]);
    // The extension does not decide the format.
    let path = write(temp.path(), "outer.bin", &outer);

    let document = inspect(&path, &["--enter", "row:0", "--row", "0"]);
    assert_eq!(document["format"]["id"], "rbf0");
    assert_eq!(document["structure"]["body"]["strings"]["bytes"], 1);
    assert_eq!(document["location"]["depth"], 1);
    assert_eq!(document["location"]["root"]["format"], "RPF9");
    let chain = document["location"]["chain"].as_array().unwrap();
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0]["selector"], "row:0");
    assert_eq!(chain[0]["format"], "RPF9");
    assert_eq!(chain[0]["entry"]["representation"], "logical");
    assert_eq!(chain[0]["authentication"]["status"], "not_applicable");
    assert_eq!(document["source"]["row"], 0);
    assert_eq!(document["source"]["entered"][0], "row:0");
}

#[test]
fn a_zip_inside_an_rpf9_is_traversed_by_entry_index() {
    let temp = tempfile::tempdir().unwrap();
    let inner = zip(&[("leaf.bin", &rbf0(2))]);
    let outer = rpf9(&[inner]);
    let path = write(temp.path(), "outer.rpf", &outer);

    let document = inspect(&path, &["--enter", "row:0", "--zip", "0"]);
    assert_eq!(document["format"]["id"], "rbf0");
    assert_eq!(document["structure"]["body"]["strings"]["bytes"], 2);
    assert_eq!(document["location"]["chain"][0]["format"], "ZIP");
    assert_eq!(document["location"]["selection"]["kind"], "zip");
    assert_eq!(document["location"]["selection"]["index"], 0);
    assert_eq!(document["location"]["representation"]["kind"], "logical");
}

#[test]
fn an_rpf9_inside_a_zip_is_traversed_by_row_index() {
    let temp = tempfile::tempdir().unwrap();
    let inner = rpf9(&[rbf0(3)]);
    let outer = zip(&[("inner.rpf", &inner)]);
    let path = write(temp.path(), "outer.bin", &outer);

    let document = inspect(&path, &["--enter", "zip:0", "--row", "0"]);
    assert_eq!(document["format"]["id"], "rbf0");
    assert_eq!(document["structure"]["body"]["strings"]["bytes"], 3);
    assert_eq!(document["location"]["root"]["format"], "ZIP");
    assert_eq!(document["location"]["chain"][0]["selector"], "zip:0");
    assert_eq!(document["location"]["chain"][0]["format"], "RPF9");
    assert_eq!(document["source"]["entered"][0], "zip:0");
}

#[test]
fn a_zip_inside_a_zip_is_traversed_by_entry_index() {
    let temp = tempfile::tempdir().unwrap();
    let inner = zip(&[("leaf.bin", &rbf0(4))]);
    let outer = zip(&[("inner.zip", &inner)]);
    let path = write(temp.path(), "outer.zip", &outer);

    let document = inspect(&path, &["--enter", "zip:0", "--zip", "0"]);
    assert_eq!(document["format"]["id"], "rbf0");
    assert_eq!(document["structure"]["body"]["strings"]["bytes"], 4);
    assert_eq!(document["location"]["chain"][0]["format"], "ZIP");
    assert_eq!(document["location"]["selection"]["kind"], "zip");
}

#[test]
fn entries_with_the_same_name_keep_their_identity() {
    let temp = tempfile::tempdir().unwrap();
    // The same visible file name in two folders. The selector is the entry
    // index, never the name.
    let outer = zip(&[("a/same.bin", &rbf0(5)), ("b/same.bin", &rbf0(6))]);
    let path = write(temp.path(), "duplicates.zip", &outer);

    let first = inspect(&path, &["--zip", "0"]);
    let second = inspect(&path, &["--zip", "1"]);
    assert_eq!(first["structure"]["body"]["strings"]["bytes"], 5);
    assert_eq!(second["structure"]["body"]["strings"]["bytes"], 6);
    assert!(first["location"]["chain"].as_array().unwrap().is_empty());
    assert_eq!(first["location"]["selection"]["index"], 0);
    assert_eq!(second["location"]["selection"]["index"], 1);
}

#[test]
fn a_nested_archive_is_selected_by_index_not_by_name() {
    let temp = tempfile::tempdir().unwrap();
    let first = rpf9(&[rbf0(7)]);
    let second = rpf9(&[rbf0(8)]);
    let outer = zip(&[("a/dup", &first), ("b/dup", &second)]);
    let path = write(temp.path(), "outer.zip", &outer);

    let document = inspect(&path, &["--enter", "zip:1", "--row", "0"]);
    assert_eq!(document["structure"]["body"]["strings"]["bytes"], 8);
    assert_eq!(document["location"]["chain"][0]["selector_index"], 1);
}

#[test]
fn an_encoding_2_chunked_nested_archive_is_decoded() {
    let temp = tempfile::tempdir().unwrap();
    let inner = rpf9(&[rbf0(9)]);
    let split = inner.len() / 2;
    let split = split - split % 16;
    let (first, entry_a) = common::zlib_chunk2(&inner[..split]);
    let (second, entry_b) = common::zlib_chunk2(&inner[split..]);
    let mut stored = vec![0u8; 16];
    stored.extend_from_slice(&first);
    stored.extend_from_slice(&second);
    let row = common::Spec {
        chunks: Some(common::chunk_value(2, 2, &[entry_a, entry_b])),
        logical: Some(inner.len() as u64),
        ..spec(&stored)
    };
    let outer = assemble(&[row], &[]);
    let path = write(temp.path(), "outer.rpf", &outer);

    let document = inspect(&path, &["--enter", "row:0", "--row", "0"]);
    assert_eq!(document["structure"]["body"]["strings"]["bytes"], 9);
}

#[test]
fn an_inner_rpf9_with_processed_metadata_requires_authentication() {
    let temp = tempfile::tempdir().unwrap();
    let inner = common::assemble_processed(&[spec(&rbf0(18))], 1);
    let outer = rpf9(&[inner]);
    let path = write(temp.path(), "outer.rpf", &outer);

    // The inner archive needs its metadata authenticated before the second
    // row selector can be resolved.
    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        path.to_str().unwrap(),
        "--enter",
        "row:0",
        "--enter",
        "row:0",
        "--row",
        "0",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("requires --exe"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_malformed_inner_archive_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    let mut broken = vec![0u8; 0x40];
    broken[..4].copy_from_slice(b"9FPR");
    broken[4..8].copy_from_slice(&0x1000u32.to_le_bytes());
    let outer = rpf9(&[broken]);
    let path = write(temp.path(), "outer.rpf", &outer);

    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        path.to_str().unwrap(),
        "--enter",
        "row:0",
        "--row",
        "0",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("not a valid RPF9 archive"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_payload_that_is_not_an_archive_cannot_be_entered() {
    let temp = tempfile::tempdir().unwrap();
    let outer = rpf9(&[rbf0(10)]);
    let path = write(temp.path(), "outer.rpf", &outer);
    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        path.to_str().unwrap(),
        "--enter",
        "row:0",
        "--row",
        "0",
    ]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("not an archive in a supported format"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_selector_must_match_the_current_container() {
    let temp = tempfile::tempdir().unwrap();
    let rpf = write(temp.path(), "outer.rpf", &rpf9(&[rbf0(11)]));
    let zip = write(temp.path(), "outer.zip", &zip(&[("leaf", &rbf0(12))]));

    let rpf_zip = lforge(&[
        "debug",
        "archive",
        "inspect",
        rpf.to_str().unwrap(),
        "--enter",
        "zip:0",
        "--row",
        "0",
    ]);
    assert!(!rpf_zip.status.success());
    assert!(
        stderr(&rpf_zip).contains("current archive is RPF9"),
        "{}",
        stderr(&rpf_zip)
    );

    let zip_row = lforge(&[
        "debug",
        "archive",
        "inspect",
        zip.to_str().unwrap(),
        "--enter",
        "row:0",
        "--zip",
        "0",
    ]);
    assert!(!zip_row.status.success());
    assert!(
        stderr(&zip_row).contains("current archive is ZIP"),
        "{}",
        stderr(&zip_row)
    );

    let bad_row = lforge(&[
        "debug",
        "archive",
        "inspect",
        rpf.to_str().unwrap(),
        "--row",
        "9",
    ]);
    assert!(!bad_row.status.success());
    assert!(
        stderr(&bad_row).contains("out of range"),
        "{}",
        stderr(&bad_row)
    );

    let bad_zip = lforge(&[
        "debug",
        "archive",
        "inspect",
        zip.to_str().unwrap(),
        "--zip",
        "9",
    ]);
    assert!(!bad_zip.status.success());
    assert!(
        stderr(&bad_zip).contains("out of range"),
        "{}",
        stderr(&bad_zip)
    );

    let bad_final = lforge(&[
        "debug",
        "archive",
        "inspect",
        zip.to_str().unwrap(),
        "--row",
        "0",
    ]);
    assert!(!bad_final.status.success());
    assert!(
        stderr(&bad_final).contains("--row selects an RPF9 row"),
        "{}",
        stderr(&bad_final)
    );
}

#[test]
fn raw_inspection_reads_the_stored_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let payload = rbf0(13);
    let path = write(
        temp.path(),
        "outer.rpf",
        &rpf9(std::slice::from_ref(&payload)),
    );

    let entry = entries(&path).remove(0);
    let document = inspect_entry(&entry, &["--raw"]);
    assert_eq!(document["format"]["id"], "rbf0");
    assert_eq!(document["bytes"].as_u64().unwrap(), payload.len() as u64);
    assert_eq!(document["representation"], "stored");
}

#[test]
fn raw_inspection_of_a_compressed_row_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let original = rbf0(14);
    let stored = deflate(&original);
    let row = common::Spec {
        mode: 1,
        logical: Some(original.len() as u64),
        ..spec(&stored)
    };
    let path = write(temp.path(), "outer.rpf", &assemble(&[row], &[]));

    let entry = entries(&path).remove(0);
    let output = lforge(&["archive", "inspect", &entry, "--raw", "--json"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("stored compressed"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_payload_transform_is_reported_as_an_unsupported_decode() {
    let temp = tempfile::tempdir().unwrap();
    let row = common::Spec {
        transform: true,
        ..spec(&rbf0(19))
    };
    let path = write(temp.path(), "outer.rpf", &assemble(&[row], &[]));

    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        path.to_str().unwrap(),
        "--row",
        "0",
        "--json",
    ]);
    assert!(!output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["failure_stage"], "decoding");
    assert_eq!(document["location"]["representation"]["kind"], "logical");
    assert_eq!(
        document["location"]["representation"]["decoded"],
        serde_json::json!(false)
    );
    assert!(
        document["location"]["representation"]["error"]
            .as_str()
            .unwrap()
            .contains("payload transform"),
        "{}",
        document["location"]["representation"]["error"]
    );
}

#[test]
fn ls_of_an_archive_entry_lists_its_contents() {
    let temp = tempfile::tempdir().unwrap();
    let inner = inner_archive(&[rbf0(20), rbf0(21)]);
    let outer = rpf9(&[inner]);
    let path = write(temp.path(), "outer.rpf", &outer);
    let exe = executable(temp.path());
    let listing = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]));
    let child = listing["entries"][0]["path"]
        .as_str()
        .expect("the nested archive")
        .to_string();
    let nested = json(&lforge(&[
        "archive",
        "ls",
        &child,
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(nested["archive"], child.as_str());
    assert_eq!(nested["total"], 2);
    assert_eq!(nested["access"]["mode"], "native");
    let entry = nested["entries"][0]["path"].as_str().unwrap();
    assert!(entry.starts_with(&format!("{child}!")), "{entry}");
}

/// An archive whose rows carry no archive type, so a recursive walk stops at
/// its contents instead of trying to enter each one.
fn inner_archive(rows: &[Vec<u8>]) -> Vec<u8> {
    let specs: Vec<_> = rows
        .iter()
        .map(|row| {
            let mut value = spec(row);
            value.type_id = 255;
            value
        })
        .collect();
    assemble(&specs, &[])
}

/// A minimal executable beside the fixtures, so the native table is read.
fn executable(dir: &Path) -> std::path::PathBuf {
    let exe_dir = dir.join("exe");
    std::fs::create_dir_all(&exe_dir).unwrap();
    write_archive(&exe_dir, "game.exe", &common::minimal_pe())
}

fn only_file(dir: &Path) -> std::path::PathBuf {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                stack.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    assert_eq!(files.len(), 1, "one file, found {files:?}");
    files.pop().unwrap()
}

#[test]
fn extract_descends_into_a_nested_archive() {
    let temp = tempfile::tempdir().unwrap();
    let payload = rbf0(15);
    let inner = inner_archive(std::slice::from_ref(&payload));
    let outer = rpf9(&[inner]);
    let path = write(temp.path(), "outer.rpf", &outer);
    let exe = executable(temp.path());

    // The child's canonical path is read out of a recursive listing and then
    // passed straight back in.
    let listing = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--recursive",
        "--json",
    ]));
    let child = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["depth"] == 1)
        .expect("a nested entry")
        .clone();
    let canonical = child["path"].as_str().unwrap();
    assert!(canonical.matches('!').count() >= 2, "{canonical}");

    let out = temp.path().join("out");
    let output = lforge(&[
        "archive",
        "extract",
        canonical,
        "--exe",
        exe.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(std::fs::read(only_file(&out)).unwrap(), payload);
}

#[test]
fn ls_descends_into_a_nested_archive() {
    let temp = tempfile::tempdir().unwrap();
    let inner = inner_archive(&[rbf0(16), rbf0(17)]);
    let outer = rpf9(&[inner]);
    let path = write(temp.path(), "outer.rpf", &outer);
    let exe = executable(temp.path());

    let document = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--recursive",
        "--json",
    ]));
    assert_eq!(document["schema"], "leonida-forge.archive-list/4");
    assert_eq!(document["access"]["mode"], "native");
    assert_eq!(document["nested_archives"], 1);
    assert_eq!(document["total"], 3);
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["output_complete"], true);
    let entries = document["entries"].as_array().unwrap();
    assert_eq!(entries[0]["depth"], 0);
    assert_eq!(entries[1]["depth"], 1);
    assert_eq!(entries[2]["depth"], 1);
}

#[test]
fn traversal_completeness_is_separate_from_output_completeness() {
    let temp = tempfile::tempdir().unwrap();
    let mut leaf = spec(&rbf0(10));
    leaf.type_id = 1;
    let mut second = spec(&rbf0(11));
    second.type_id = 1;
    let complete = write(temp.path(), "complete.rpf", &assemble(&[leaf, second], &[]));

    // A row the archive declares is an archive but cannot be entered is a
    // skipped branch: the recursion did not read the scope it was asked for.
    let mut broken = vec![0u8; 0x40];
    broken[..4].copy_from_slice(b"9FPR");
    broken[4..8].copy_from_slice(&0x1000u32.to_le_bytes());
    let mut broken_row = spec(&broken);
    broken_row.type_id = 0;
    let mut after = spec(&rbf0(12));
    after.type_id = 1;
    let incomplete = write(
        temp.path(),
        "incomplete.rpf",
        &assemble(&[broken_row, after], &[]),
    );

    let listing = |archive: &Path, extra: &[&str]| {
        let mut args = vec!["archive", "ls", archive.to_str().unwrap(), "--recursive"];
        args.extend_from_slice(extra);
        args.push("--json");
        json(&lforge(&args))
    };

    let document = listing(&complete, &[]);
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["traversal_limit_reached"], false);
    assert_eq!(document["output_complete"], true);

    let document = listing(&complete, &["--limit", "1"]);
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["output_complete"], false);

    let document = listing(&incomplete, &[]);
    assert_eq!(document["traversal_complete"], false);
    assert_eq!(document["traversal_limit_reached"], false);
    assert_eq!(document["output_complete"], true);
    assert_eq!(document["skipped"].as_array().unwrap().len(), 1);

    let document = listing(&incomplete, &["--limit", "1"]);
    assert_eq!(document["traversal_complete"], false);
    assert_eq!(document["output_complete"], false);

    let output = lforge(&["archive", "ls", incomplete.to_str().unwrap(), "--recursive"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("traversal:   incomplete"), "{stdout}");
    assert!(stdout.contains("skipped:"), "{stdout}");
}

#[test]
fn duplicate_full_zip_names_are_distinct_entries() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_entries(&[("same.bin", &rbf0(21)), ("same.bin", &rbf0(22))]);
    let path = write(temp.path(), "duplicates.zip", &zip);

    let first = inspect(&path, &["--zip", "0"]);
    let second = inspect(&path, &["--zip", "1"]);
    assert_eq!(first["structure"]["body"]["strings"]["bytes"], 21);
    assert_eq!(second["structure"]["body"]["strings"]["bytes"], 22);
    assert_eq!(first["source"]["zip"], 0);
    assert_eq!(second["source"]["zip"], 1);
}

#[test]
fn duplicate_zip_names_stay_selectable_as_nested_archives() {
    let temp = tempfile::tempdir().unwrap();
    let inner = rpf9(&[rbf0(23)]);
    let outer = zip_entries(&[("same.bin", &rbf0(24)), ("same.bin", &inner)]);
    let path = write(temp.path(), "outer.zip", &outer);

    let document = inspect(&path, &["--enter", "zip:1", "--row", "0"]);
    assert_eq!(document["structure"]["body"]["strings"]["bytes"], 23);
    assert_eq!(document["location"]["chain"][0]["selector"], "zip:1");

    let refused = lforge(&[
        "debug",
        "archive",
        "inspect",
        path.to_str().unwrap(),
        "--enter",
        "zip:0",
        "--row",
        "0",
    ]);
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("not an archive"),
        "{}",
        stderr(&refused)
    );
}

#[test]
fn duplicate_entries_read_each_stored_range() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_entries(&[("same.bin", b"first-range"), ("same.bin", b"second-range")]);
    let path = write(temp.path(), "raw.zip", &zip);

    let first = inspect(&path, &["--zip", "0"]);
    let second = inspect(&path, &["--zip", "1"]);
    assert_eq!(first["size"], 11);
    assert_eq!(second["size"], 12);
    assert_eq!(first["location"]["selection"]["index"], 0);
    assert_eq!(second["location"]["selection"]["index"], 1);
    assert_ne!(
        first["location"]["selection"],
        second["location"]["selection"]
    );
}

#[test]
fn a_malformed_central_directory_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    let mut zip = zip_entries(&[("a.bin", &rbf0(25))]);
    // Blank the central directory signature the reader would find.
    let at = zip
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .expect("a central header");
    zip[at] = 0;
    let path = write(temp.path(), "broken.zip", &zip);

    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        path.to_str().unwrap(),
        "--zip",
        "0",
    ]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("ZIP"), "{}", stderr(&output));
}

#[test]
fn traversal_text_names_the_count_each_command_uses() {
    let temp = tempfile::tempdir().unwrap();
    let mut leaf = spec(&rbf0(10));
    leaf.type_id = 1;
    let child = assemble(&[leaf.clone()], &[]);
    let root = assemble(&[leaf], &[]);
    let root = write(temp.path(), "root.rpf", &root);

    let text = |args: &[&str]| {
        let output = lforge(args);
        assert!(output.status.success(), "{}", stderr(&output));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let stdout = text(&[
        "archive",
        "search",
        root.to_str().unwrap(),
        "--recursive",
        "--depth",
        "0",
        "--type",
        "1",
    ]);
    assert!(
        stdout.contains("traversal:   complete (1 archive opened)"),
        "{stdout}"
    );

    let stdout = text(&[
        "archive",
        "ls",
        root.to_str().unwrap(),
        "--recursive",
        "--depth",
        "1",
    ]);
    assert!(
        stdout.contains("traversal:   complete (0 nested archives opened)"),
        "{stdout}"
    );

    for (rows, ls_line, search_line) in [
        (1, "1 nested archive opened", "2 archives opened"),
        (2, "2 nested archives opened", "3 archives opened"),
    ] {
        let outer = assemble_shared_payload(rows, &child, 0);
        let path = write(temp.path(), &format!("outer-{rows}.rpf"), &outer);
        let stdout = text(&[
            "archive",
            "ls",
            path.to_str().unwrap(),
            "--recursive",
            "--depth",
            "1",
        ]);
        assert!(
            stdout.contains(&format!("traversal:   complete ({ls_line})")),
            "{stdout}"
        );
        let stdout = text(&[
            "archive",
            "search",
            path.to_str().unwrap(),
            "--recursive",
            "--depth",
            "1",
            "--type",
            "1",
        ]);
        assert!(
            stdout.contains(&format!("traversal:   complete ({search_line})")),
            "{stdout}"
        );
    }
}

#[test]
fn traversal_is_complete_past_the_former_nested_archive_cap() {
    let temp = tempfile::tempdir().unwrap();
    let mut leaf = spec(&rbf0(12));
    leaf.type_id = 1;
    let child = assemble(&[leaf], &[]);
    let over = assemble_shared_payload(4097, &child, 0);
    let path = write(temp.path(), "over.rpf", &over);

    let document = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--recursive",
        "--depth",
        "1",
        "--limit",
        "5",
        "--json",
    ]));
    assert_eq!(document["total"], 8194);
    assert_eq!(document["nested_archives"], 4097);
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["traversal_limit_reached"], false);
    assert_eq!(document["output_complete"], false);

    let document = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--recursive",
        "--depth",
        "1",
        "--limit",
        "100000",
        "--json",
    ]));
    assert_eq!(document["returned"], 8194);
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["traversal_limit_reached"], false);
    assert_eq!(document["output_complete"], true);
    assert_eq!(document["entries"][8193]["depth"], 1);

    let text = lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--recursive",
        "--depth",
        "1",
        "--limit",
        "5",
    ]);
    assert!(text.status.success(), "{}", stderr(&text));
    assert!(
        String::from_utf8_lossy(&text.stdout)
            .contains("traversal:   complete (4097 nested archives opened)")
    );

    let document = json(&lforge(&[
        "archive",
        "search",
        path.to_str().unwrap(),
        "--recursive",
        "--depth",
        "1",
        "--type",
        "1",
        "--limit",
        "5",
        "--json",
    ]));
    assert_eq!(document["archives"], 4098);
    assert_eq!(document["matched"], 4097);
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["traversal_limit_reached"], false);
    assert_eq!(document["output_complete"], false);

    let document = json(&lforge(&[
        "archive",
        "search",
        path.to_str().unwrap(),
        "--recursive",
        "--depth",
        "1",
        "--type",
        "1",
        "--limit",
        "100000",
        "--json",
    ]));
    assert_eq!(document["returned"], 4097);
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["traversal_limit_reached"], false);
    assert_eq!(document["output_complete"], true);
}

#[test]
fn recursive_traversal_defaults_to_every_depth() {
    let temp = tempfile::tempdir().unwrap();
    let mut leaf = spec(&rbf0(21));
    leaf.type_id = 1;
    let mut bytes = assemble(&[leaf], &[]);
    for _ in 0..11 {
        bytes = rpf9(&[bytes]);
    }
    let path = write(temp.path(), "deep.rpf", &bytes);

    let document = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--recursive",
        "--json",
    ]));
    assert_eq!(document["total"], 12);
    assert_eq!(document["nested_archives"], 11);
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["traversal_limit_reached"], false);
    assert_eq!(document["entries"][11]["depth"], 11);

    let bounded = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--recursive",
        "--depth",
        "4",
        "--json",
    ]));
    assert_eq!(bounded["total"], 5);
    assert_eq!(bounded["nested_archives"], 4);
    assert_eq!(bounded["traversal_complete"], true);
    assert_eq!(bounded["entries"][4]["depth"], 4);
}
