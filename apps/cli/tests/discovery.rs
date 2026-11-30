//! `lforge discovery`: recursive traversal, global matching, durable state and
//! the canonical LUT pair. Every fixture is synthetic.

mod common;

use std::path::Path;

use common::{assemble, lforge, spec, stderr, write_archive, zip_entries};
use lforge_rage9::rpf::names::{Lut, hash64};
use serde_json::Value;

fn stdout(output: &std::process::Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn summary(output: &std::process::Output) -> Value {
    assert!(output.status.success(), "{}", stderr(output));
    serde_json::from_str(stdout(output)).expect("a summary document")
}

fn scan(root: &Path, state: &Path, temp: &Path, lut: &Path) -> std::process::Output {
    lforge(&[
        "debug",
        "discovery",
        "scan",
        root.to_str().unwrap(),
        "--state",
        state.to_str().unwrap(),
        "--temp",
        temp.to_str().unwrap(),
        "--lut",
        lut.to_str().unwrap(),
        "--overwrite",
        "--json",
    ])
}

fn xml_with_path(path: &str) -> Vec<u8> {
    format!("<root><item path=\"{path}\"/></root>").into_bytes()
}

#[test]
fn a_string_and_its_hash_in_different_archives_match() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let string_archive = assemble(&[spec(&xml_with_path("levels/props/a.rpf"))], &[]);
    write_archive(&root, "a-strings.rpf", &string_archive);
    let mut hashed = spec(b"payload");
    hashed.hash = Some(hash64(b"levels/props/a"));
    let hash_archive = assemble(&[hashed], &[]);
    write_archive(&root, "b-hashes.rpf", &hash_archive);

    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let lut = temp.path().join("lut");
    let document = summary(&scan(&root, &state, &work, &lut));

    assert_eq!(document["run"]["status"], "complete");
    assert_eq!(document["stats"]["hashes"]["unique"], 1);
    assert_eq!(document["stats"]["hashes"]["unique_hash64"], 1);
    assert!(
        document["stats"]["strings"]["matched"].as_u64().unwrap() >= 1,
        "{document}"
    );

    let text = std::fs::read_to_string(lut.join("rpf9-hash64.lut")).unwrap();
    assert!(text.contains("levels/props/a.rpf"), "{text}");
    let parsed = Lut::parse(text.as_bytes()).unwrap();
    assert_eq!(parsed.entries().len(), 1);
    assert!(parsed.entries()[0].verified);
}

#[test]
fn a_nested_archive_is_entered_and_its_logical_path_is_kept() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let mut hashed = spec(b"payload");
    hashed.hash = Some(hash64(b"levels/props/nested"));
    let inner_rpf = assemble(&[hashed], &[]);
    let zip = zip_entries(&[("nested.rpf", &inner_rpf)]);
    let outer_rpf = assemble(&[spec(&zip)], &[]);
    write_archive(&root, "levels.rpf", &outer_rpf);

    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let lut = temp.path().join("lut");
    let document = summary(&scan(&root, &state, &work, &lut));

    assert_eq!(document["stats"]["archives"]["nested"], 2, "{document}");
    assert_eq!(document["stats"]["hashes"]["unique"], 1);
    assert_eq!(document["run"]["status"], "complete");

    let run = document["run"]["id"].as_i64().unwrap();
    let run_temp = work.join(format!("run-{run}"));
    let leftovers: Vec<_> = std::fs::read_dir(&run_temp)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("archive-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "completed archives keep no temporary directory: {leftovers:?}"
    );
}

#[test]
fn a_second_scan_resumes_and_reads_no_completed_archive_again() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let archive = assemble(&[spec(&xml_with_path("levels/props/a.rpf"))], &[]);
    write_archive(&root, "one.rpf", &archive);
    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let lut = temp.path().join("lut");

    let first = summary(&scan(&root, &state, &work, &lut));
    assert_eq!(first["run"]["status"], "complete");
    let second = summary(&scan(&root, &state, &work, &lut));
    assert_eq!(second["run"]["status"], "complete");
    assert_eq!(
        second["stats"]["entries"]["discovered"],
        first["stats"]["entries"]["discovered"]
    );
}

#[test]
fn an_unsupported_entry_is_reported_and_does_not_stop_the_scan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let zip = common::zip_with_entries(&[
        common::ZipEntry::stored("good.xml", &xml_with_path("levels/props/a.rpf")),
        common::ZipEntry::with_method("bad.bin", b"data", 99),
    ]);
    write_archive(&root, "mixed.zip", &zip);
    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let lut = temp.path().join("lut");

    // An entry that cannot be read does not stop the scan, but it does make
    // the run a partial one: the installation was covered and one entry was
    // not, and that difference must not be folded into a plain success.
    let output = scan(&root, &state, &work, &lut);
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    let document: Value = serde_json::from_str(stdout(&output)).expect("a summary document");
    assert_eq!(document["stats"]["entries"]["failed"], 1, "{document}");
    assert_eq!(document["stats"]["entries"]["scanned"], 1);
    assert_eq!(document["run"]["status"], "complete_with_failures");

    let failures = lforge(&[
        "debug",
        "discovery",
        "failures",
        "--state",
        state.to_str().unwrap(),
        "--json",
    ]);
    assert!(failures.status.success(), "{}", stderr(&failures));
    let document: Value = serde_json::from_str(stdout(&failures)).unwrap();
    assert_eq!(document["count"], 1);
    assert_eq!(document["failures"][0]["stage"], "compression");
}

#[test]
fn status_reports_the_run_without_rescanning() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let archive = assemble(&[spec(&xml_with_path("levels/props/a.rpf"))], &[]);
    write_archive(&root, "one.rpf", &archive);
    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let lut = temp.path().join("lut");
    summary(&scan(&root, &state, &work, &lut));

    let output = lforge(&[
        "debug",
        "discovery",
        "status",
        "--state",
        state.to_str().unwrap(),
        "--json",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let document: Value = serde_json::from_str(stdout(&output)).unwrap();
    assert_eq!(document["stats"]["archives"]["completed"], 1);
    assert_eq!(document["run"]["status"], "complete");
}

#[test]
fn export_writes_a_lut_that_the_existing_audit_reads() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let mut hashed = spec(b"payload");
    hashed.hash = Some(hash64(b"levels/props/a"));
    let archive = assemble(&[spec(&xml_with_path("levels/props/a.rpf")), hashed], &[]);
    write_archive(&root, "one.rpf", &archive);
    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let lut = temp.path().join("lut");
    summary(&scan(&root, &state, &work, &lut));

    let audit = lforge(&[
        "debug",
        "names",
        "audit",
        "--lut",
        lut.to_str().unwrap(),
        "--json",
    ]);
    assert!(audit.status.success(), "{}", stderr(&audit));
    let document: Value = serde_json::from_str(stdout(&audit)).unwrap();
    assert_eq!(document["ok"], true, "{document}");
    assert_eq!(document["luts"][0]["problem"], Value::Null);
}
