//! `archive ls` and `archive search` against synthetic archives.
//!
//! Native access is exercised with a minimal PE fixture, because the shared
//! strategy reads the table of contents only when an executable is supplied.
//! Recovery access is exercised without one. No game file is used.

mod common;

use std::fs;

use common::{Spec, assemble, lforge, minimal_pe, spec, write_archive, zlib};
use lforge_rage9::rpf::names::{hash64, joaat};
use serde_json::Value;

/// A three-row archive with a name table beside it.
fn archive(dir: &std::path::Path) -> std::path::PathBuf {
    let mut first = spec(b"inner archive bytes");
    first.type_id = 0;
    first.hash = Some(hash64(b"packs/item"));
    let mut second = spec(b"readme contents");
    second.type_id = 255;
    second.key = Some(joaat(b"readme"));
    let mut third = spec(b"unnamed payload");
    third.type_id = 0;
    third.hash = Some(hash64(b"unnamed"));
    let path = write_archive(dir, "rows.rpf", &assemble(&[first, second, third], &[]));
    fs::write(dir.join("rows.rpf.names.txt"), "packs/item.rpf\nreadme\n").unwrap();
    path
}

/// A minimal executable, so the native table of contents is read. It sits in a
/// directory of its own, because extraction refuses to write inside the
/// installation and the rest of the fixture writes beside it.
fn executable(dir: &std::path::Path) -> std::path::PathBuf {
    let installation = dir.join("installation");
    fs::create_dir_all(&installation).unwrap();
    write_archive(&installation, "game.exe", &minimal_pe())
}

fn json(output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "command failed: {}",
        common::stderr(output)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is JSON")
}

#[test]
fn lists_native_entries_with_names_and_provenance() {
    let temp = tempfile::tempdir().unwrap();
    let path = archive(temp.path());
    let exe = executable(temp.path());
    let value = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(value["schema"], "leonida-forge.archive-list/2");
    assert_eq!(value["access"]["mode"], "native");
    assert_eq!(value["access"]["authenticated"], false);
    assert_eq!(value["total"], 3);
    assert_eq!(value["returned"], 3);
    assert_eq!(value["truncated"], false);
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries[0]["provenance"], "native");
    assert_eq!(entries[0]["authenticated"], true);
    assert_eq!(entries[0]["type_id"], 0);
    assert_eq!(entries[0]["extension"], "rpf");
    assert_eq!(entries[0]["name"], "packs/item.rpf");
    assert!(
        entries[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("!packs/item.rpf"),
        "{}",
        entries[0]["path"]
    );
    assert_eq!(entries[0]["readable"], true);
    // Type 255 is not registered: no extension is invented.
    assert_eq!(entries[1]["extension"], Value::Null);
    // 64-bit values are strings, so nothing loses precision.
    let hash = entries[0]["hash"].as_str().unwrap();
    assert_eq!(hash, format!("{:#018X}", hash64(b"packs/item")));
    assert_eq!(entries[1]["hash"], format!("{:#010X}", joaat(b"readme")));
    // A row with no verified name keeps its stored key as the label.
    assert_eq!(entries[2]["name"], Value::Null);
    assert!(
        entries[2]["path"]
            .as_str()
            .unwrap()
            .contains(&format!("{:#018X}", hash64(b"unnamed"))),
        "{}",
        entries[2]["path"]
    );
}

#[test]
fn pagination_bounds_the_listing() {
    let temp = tempfile::tempdir().unwrap();
    let path = archive(temp.path());
    let exe = executable(temp.path());
    let value = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--offset",
        "1",
        "--limit",
        "1",
        "--json",
    ]));
    assert_eq!(value["total"], 3);
    assert_eq!(value["offset"], 1);
    assert_eq!(value["returned"], 1);
    assert_eq!(value["truncated"], true);
    assert_eq!(value["entries"][0]["row"], 1);
}

#[test]
fn the_executable_may_follow_the_subcommand() {
    let temp = tempfile::tempdir().unwrap();
    let path = archive(temp.path());
    let exe = executable(temp.path());
    let value = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(value["access"]["mode"], "native");
}

#[test]
fn lists_recovered_entries_without_an_executable() {
    let temp = tempfile::tempdir().unwrap();
    // Recovery finds zlib streams; the payload is one, so it is found.
    let payload = zlib(b"<?xml version=\"1.0\"?><root/>");
    let path = write_archive(
        temp.path(),
        "recovered.rpf",
        &assemble(&[spec(&payload)], &[]),
    );
    let value = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--no-cache",
        "--json",
    ]));
    assert_eq!(value["access"]["mode"], "recovery");
    assert_eq!(value["access"]["fallback"]["kind"], "no_executable");
    assert_eq!(value["total"], 1);
    let entry = &value["entries"][0];
    assert_eq!(entry["provenance"], "recovered");
    assert_eq!(entry["authenticated"], false);
    assert_eq!(entry["extension"], "xml");
    assert_eq!(entry["completeness"], "complete");
    assert!(
        entry["path"].as_str().unwrap().contains("!recovered-0x"),
        "{}",
        entry["path"]
    );
    // A recovery result never claims a complete inventory.
    assert!(value["access"]["limitations"].as_array().is_some());
}

#[test]
fn a_canonical_path_from_ls_is_accepted_by_info_inspect_and_extract() {
    let temp = tempfile::tempdir().unwrap();
    let path = archive(temp.path());
    let exe = executable(temp.path());
    let listing = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]));
    let canonical = listing["entries"][0]["path"].as_str().unwrap().to_string();

    let info = json(&lforge(&[
        "archive",
        "info",
        &canonical,
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(info["entry"]["path"], canonical.as_str());
    assert_eq!(info["entry"]["provenance"], "native");
    assert_eq!(info["entry"]["name"], "packs/item.rpf");

    let inspect = json(&lforge(&[
        "archive",
        "inspect",
        &canonical,
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(inspect["entry"]["path"], canonical.as_str());
    assert_eq!(inspect["representation"], "decoded");

    let output = temp.path().join("out");
    let run = lforge(&[
        "archive",
        "extract",
        &canonical,
        "--exe",
        exe.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
    ]);
    assert!(run.status.success(), "{}", common::stderr(&run));
    let written = output.join("packs").join("item.rpf");
    assert_eq!(fs::read(&written).unwrap(), b"inner archive bytes");
}

#[test]
fn searches_by_name_hash_type_extension_and_readability() {
    let temp = tempfile::tempdir().unwrap();
    let path = archive(temp.path());
    let exe = executable(temp.path());
    let path = path.to_str().unwrap();
    let exe = exe.to_str().unwrap();
    let search = |extra: &[&str]| {
        let mut args = vec!["archive", "search", path, "--exe", exe, "--json"];
        args.extend_from_slice(extra);
        json(&lforge(&args))
    };

    let by_name = search(&["--name", "README"]);
    assert_eq!(by_name["matched"], 1);
    assert_eq!(by_name["entries"][0]["row"], 1);

    let by_hash = search(&["--hash", &format!("{:#018X}", hash64(b"packs/item"))]);
    assert_eq!(by_hash["matched"], 1);
    assert_eq!(by_hash["entries"][0]["row"], 0);

    let by_type = search(&["--type", "0"]);
    assert_eq!(by_type["matched"], 2);

    let by_extension = search(&["--extension", "RPF"]);
    assert_eq!(by_extension["matched"], 2);

    let unreadable = search(&["--readable", "false"]);
    assert_eq!(unreadable["matched"], 0);
    let readable = search(&["--readable", "true"]);
    assert_eq!(readable["matched"], 3);

    let by_path = search(&["--path", "packs/item"]);
    assert_eq!(by_path["matched"], 1);

    let all = search(&[]);
    assert_eq!(all["complete_enumeration"], true);
}

#[test]
fn a_recovery_search_reports_incomplete_enumeration() {
    let temp = tempfile::tempdir().unwrap();
    let payload = zlib(b"<?xml version=\"1.0\"?><root/>");
    let path = write_archive(
        temp.path(),
        "recovered.rpf",
        &assemble(&[spec(&payload)], &[]),
    );
    let value = json(&lforge(&[
        "archive",
        "search",
        path.to_str().unwrap(),
        "--no-cache",
        "--json",
    ]));
    assert_eq!(value["archives"], 1);
    assert_eq!(value["complete_enumeration"], false);
    assert_eq!(value["matched"], 1);
    assert!(value["limitations"].as_array().is_some());
    assert_eq!(value["entries"][0]["provenance"], "recovered");
}

#[test]
fn searches_a_directory_of_archives_and_reports_skips() {
    let temp = tempfile::tempdir().unwrap();
    archive(temp.path());
    fs::write(temp.path().join("broken.rpf"), b"not an archive").unwrap();
    let exe = executable(temp.path());
    let value = json(&lforge(&[
        "archive",
        "search",
        temp.path().to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--name",
        "item",
        "--json",
    ]));
    assert_eq!(value["archives"], 1);
    assert_eq!(value["matched"], 1);
    assert_eq!(value["skipped"].as_array().unwrap().len(), 1);
}

#[test]
fn a_bad_hash_is_a_usage_error() {
    let temp = tempfile::tempdir().unwrap();
    let path = archive(temp.path());
    let output = lforge(&[
        "archive",
        "search",
        path.to_str().unwrap(),
        "--hash",
        "0x12",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(common::stderr(&output).contains("hexadecimal"));
}

#[test]
fn an_unresolved_native_path_explains_the_mode() {
    let temp = tempfile::tempdir().unwrap();
    let path = archive(temp.path());
    let canonical = format!(
        "{}!{:#018X}",
        path.to_str().unwrap().replace('\\', "/"),
        hash64(b"missing")
    );
    let output = lforge(&[
        "archive",
        "info",
        &canonical,
        "--exe",
        executable(temp.path()).to_str().unwrap(),
    ]);
    // A path that names no entry is unresolved, not a failure of the archive.
    assert_eq!(output.status.code(), Some(4));
    assert!(common::stderr(&output).contains("not an entry"));
}

#[test]
fn a_transform_failure_is_not_reported_as_readable() {
    let temp = tempfile::tempdir().unwrap();
    let mut descriptor = Vec::new();
    descriptor.extend_from_slice(&0x1000_002Eu32.to_le_bytes());
    descriptor.extend_from_slice(&0x11u16.to_le_bytes());
    descriptor.extend(0..16u8);
    let row = Spec {
        transform: true,
        transform_descriptor: Some(descriptor),
        ..spec(&[0x11; 48])
    };
    let path = write_archive(temp.path(), "transform.rpf", &assemble(&[row], &[]));
    let value = json(&lforge(&[
        "archive",
        "ls",
        path.to_str().unwrap(),
        "--exe",
        executable(temp.path()).to_str().unwrap(),
        "--json",
    ]));
    let entry = &value["entries"][0];
    assert_eq!(entry["readable"], false);
    assert_eq!(entry["readability"], "transform_key_missing");
    assert!(
        entry["readability_reason"]
            .as_str()
            .unwrap()
            .contains("no executable key state")
    );
}
