//! The shared access strategy: which layer supplied the bytes, and what the
//! command reports when it did.
//!
//! Every public operation is driven through the same fixtures so the fallback
//! rules are pinned for all five of them, not only for the one a test happened
//! to cover. The archives are synthetic; no game file is used.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

mod common;

use common::{assemble, assemble_processed, spec, stderr, write_archive, zlib};

/// Runs the CLI with `APPDATA` pointed at `app_data`, so the index cache is
/// per-test and observable.
fn lforge(args: &[&str], app_data: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lforge"))
        .args(args)
        .env("APPDATA", app_data)
        .output()
        .expect("failed to run lforge")
}

fn json(output: &Output) -> Value {
    assert!(output.status.success(), "{}", stderr(output));
    serde_json::from_slice(&output.stdout).expect("JSON output")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A minimal PE in a subdirectory, so an extraction into the same temp tree is
/// not refused for writing inside the installation.
fn executable(dir: &Path) -> PathBuf {
    let exe_dir = dir.join("exe");
    std::fs::create_dir_all(&exe_dir).unwrap();
    write_archive(&exe_dir, "game.exe", &common::minimal_pe())
}

/// An archive whose table of contents declares a processing pass, so reading
/// it needs a key provider the minimal PE does not carry: the signature
/// cannot authenticate, and the archive is read through recovery.
fn unauthenticated(dir: &Path) -> PathBuf {
    let payload = zlib(b"<?xml version=\"1.0\"?><root/>");
    write_archive(
        dir,
        "processed.rpf",
        &assemble_processed(&[spec(&payload)], 1),
    )
}

#[test]
fn an_authentication_failure_fails_every_operation() {
    let temp = tempfile::tempdir().unwrap();
    let archive = unauthenticated(temp.path());
    let exe = executable(temp.path());
    let archive_text = archive.to_str().unwrap();
    let exe_text = exe.to_str().unwrap();

    for args in [
        vec!["archive", "info", archive_text, "--exe", exe_text, "--json"],
        vec!["archive", "ls", archive_text, "--exe", exe_text, "--json"],
    ] {
        let output = lforge(&args, temp.path());
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        assert!(
            stderr(&output).to_lowercase().contains("authenticat"),
            "{}",
            stderr(&output)
        );
    }

    // A search skips an archive it cannot authenticate and says so.
    let output = lforge(
        &[
            "archive",
            "search",
            archive_text,
            "--exe",
            exe_text,
            "--json",
        ],
        temp.path(),
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let document = json(&output);
    assert_eq!(document["archives"], 0);
    assert!(
        document["skipped"]
            .as_array()
            .is_some_and(|skipped| !skipped.is_empty())
    );
}

#[test]
fn malformed_metadata_fails() {
    let temp = tempfile::tempdir().unwrap();
    let payload = zlib(b"<?xml version=\"1.0\"?><root/>");
    let mut bytes = assemble(&[spec(&payload)], &[]);
    // A compact-index width the format does not define.
    bytes[0x2C] = 3;
    let archive = write_archive(temp.path(), "malformed.rpf", &bytes);
    let exe = executable(temp.path());
    let output = lforge(
        &[
            "archive",
            "ls",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(output.stdout.is_empty(), "{}", stdout(&output));
}

#[test]
fn a_truncated_archive_is_a_failure() {
    let temp = tempfile::tempdir().unwrap();
    // The header declares a metadata area past the end of the file, so the
    // table of contents cannot be read.
    let mut bytes = vec![0u8; 0x40];
    bytes[..4].copy_from_slice(b"9FPR");
    bytes[4..8].copy_from_slice(&0x1000u32.to_le_bytes());
    let archive = write_archive(temp.path(), "truncated.rpf", &bytes);
    let exe = executable(temp.path());
    let output = lforge(
        &[
            "archive",
            "ls",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(output.stdout.is_empty(), "{}", stdout(&output));
}

#[test]
fn archive_information_reports_the_table_without_a_cache() {
    let temp = tempfile::tempdir().unwrap();
    let payload = b"<?xml version=\"1.0\"?><root/>";
    let archive = write_archive(temp.path(), "plain.rpf", &assemble(&[spec(payload)], &[]));
    let output = lforge(
        &["archive", "info", archive.to_str().unwrap(), "--json"],
        temp.path(),
    );
    let document = json(&output);
    assert_eq!(document["access"]["mode"], "native");
    assert_eq!(document["entries"], 1);
    assert!(!temp.path().join("Leonida Forge").exists());
}

/// An archive with one entry that declares a compression mode no codec
/// implements, while its stored bytes are a single zlib stream of exactly the
/// logical length. The native read fails; the declared range decodes.
fn unsupported_mode(dir: &Path) -> (PathBuf, usize) {
    let text = b"<?xml version=\"1.0\"?><settlement/>";
    let payload = zlib(text);
    let mut entry = spec(&payload);
    entry.mode = 2;
    entry.logical = Some(text.len() as u64);
    (
        write_archive(dir, "mode.rpf", &assemble(&[entry], &[])),
        text.len(),
    )
}

#[test]
fn an_unsupported_mode_is_reported_without_a_substitute() {
    let temp = tempfile::tempdir().unwrap();
    let (archive, len) = unsupported_mode(temp.path());
    let archive_text = archive.to_str().unwrap();
    let exe = executable(temp.path());

    let listing = json(&lforge(
        &[
            "archive",
            "ls",
            archive_text,
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    ));
    // The table of contents is native and authenticated. The payload's
    // unsupported mode is reported; no data-area range is substituted.
    assert_eq!(listing["access"]["mode"], "native");
    let entry = listing["entries"][0]["path"].as_str().unwrap().to_string();

    let inspected = lforge(
        &[
            "archive",
            "inspect",
            &entry,
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    );
    assert_eq!(inspected.status.code(), Some(5), "{}", stderr(&inspected));
    let reason = stderr(&inspected);
    assert!(reason.contains("compression mode 2"), "{reason}");
    assert!(!reason.contains("recovered"), "{reason}");
    assert_eq!(listing["entries"][0]["size"]["logical"], len as u64);
}

#[test]
fn a_stored_payload_that_does_not_decode_keeps_the_native_failure() {
    let temp = tempfile::tempdir().unwrap();
    // The same unsupported mode, and no data-area range may stand in for the
    // entry.
    let mut entry = spec(b"plain stored bytes, not a stream");
    entry.mode = 2;
    let archive = write_archive(temp.path(), "plain.rpf", &assemble(&[entry], &[]));
    let exe = executable(temp.path());
    let listing = json(&lforge(
        &[
            "archive",
            "ls",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    ));
    let entry = listing["entries"][0]["path"].as_str().unwrap().to_string();
    let output = lforge(
        &[
            "archive",
            "inspect",
            &entry,
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    );
    // The content is recognised and not supported, which is its own exit code.
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    let reason = stderr(&output);
    assert!(reason.contains("compression mode 2"), "{reason}");
    assert!(
        !reason.contains("recovered"),
        "the failure must not mention a substitute: {reason}"
    );

    let out = temp.path().join("out");
    let extracted = lforge(
        &[
            "archive",
            "extract",
            &entry,
            "--exe",
            exe.to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
        ],
        temp.path(),
    );
    assert_eq!(extracted.status.code(), Some(5), "{}", stderr(&extracted));
}

#[test]
fn the_exit_codes_distinguish_what_happened() {
    let temp = tempfile::tempdir().unwrap();
    let good = zlib(b"<?xml version=\"1.0\"?><good/>");
    let mut unsupported = spec(b"plain stored bytes, not a stream");
    unsupported.mode = 2;
    let archive = write_archive(
        temp.path(),
        "mixed.rpf",
        &assemble(&[spec(&good), unsupported], &[]),
    );
    let exe = executable(temp.path());
    let archive_text = archive.to_str().unwrap();

    // A search that matches nothing succeeded at what it was asked to do.
    let empty = lforge(
        &[
            "archive",
            "search",
            archive_text,
            "--exe",
            exe.to_str().unwrap(),
            "--name",
            "no-such-entry",
            "--json",
        ],
        temp.path(),
    );
    assert!(empty.status.success(), "{}", stderr(&empty));
    let document: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(document["matched"], 0);

    // A listing stopped by its own budget is not a failure either.
    let bounded = lforge(
        &[
            "archive",
            "ls",
            archive_text,
            "--exe",
            exe.to_str().unwrap(),
            "--limit",
            "1",
            "--json",
        ],
        temp.path(),
    );
    assert!(bounded.status.success(), "{}", stderr(&bounded));
    let document: Value = serde_json::from_slice(&bounded.stdout).unwrap();
    assert_eq!(document["traversal_complete"], true);
    assert_eq!(document["output_complete"], false);

    // One entry written and one unsupported is partial: the run did part of
    // what it was asked to do.
    let listing = json(&lforge(
        &[
            "archive",
            "ls",
            archive_text,
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    ));
    let out = temp.path().join("out");
    let extract = lforge(
        &[
            "archive",
            "extract",
            archive_text,
            "--exe",
            exe.to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    );
    assert_eq!(extract.status.code(), Some(3), "{}", stderr(&extract));
    let report: Value = serde_json::from_slice(&extract.stdout).unwrap();
    assert_eq!(report["written"], 1);
    assert_eq!(report["failed"], 1);
    assert_eq!(listing["total"], 2);

    // A path that names no entry is unresolved, not a failure of the archive.
    let missing = lforge(
        &[
            "archive",
            "inspect",
            &format!("{archive_text}!no-such-entry.xml"),
            "--exe",
            exe.to_str().unwrap(),
        ],
        temp.path(),
    );
    assert_eq!(missing.status.code(), Some(4), "{}", stderr(&missing));
}

#[test]
fn an_unsupported_payload_is_never_decoded_as_a_candidate() {
    let temp = tempfile::tempdir().unwrap();
    // The mode is unsupported, whatever the stored bytes happen to inflate to.
    let payload = zlib(b"<?xml version=\"1.0\"?><short/>");
    let mut entry = spec(&payload);
    entry.mode = 2;
    entry.logical = Some(4096);
    let archive = write_archive(temp.path(), "length.rpf", &assemble(&[entry], &[]));
    let exe = executable(temp.path());
    let listing = json(&lforge(
        &[
            "archive",
            "ls",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    ));
    let entry = listing["entries"][0]["path"].as_str().unwrap().to_string();
    let output = lforge(
        &[
            "archive",
            "inspect",
            &entry,
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    );
    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("compression mode 2"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_recursive_inspection_enters_nested_archives_and_bounds_itself() {
    let temp = tempfile::tempdir().unwrap();
    let inner = assemble(
        &[
            spec(b"<?xml version=\"1.0\"?><one/>"),
            spec(b"<?xml version=\"1.0\"?><two/>"),
        ],
        &[],
    );
    let outer = assemble(&[spec(&inner)], &[]);
    let archive = write_archive(temp.path(), "outer.rpf", &outer);
    let exe = executable(temp.path());

    let inspected = json(&lforge(
        &[
            "archive",
            "inspect",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--recursive",
            "--limit",
            "0",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(inspected["recursive"], true);
    assert_eq!(inspected["nested_archives"], 1);
    assert_eq!(inspected["inspected"], 3);
    assert_eq!(inspected["failed"], 0);
    assert_eq!(inspected["truncated"], false);
    let entries = inspected["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["depth"], 0);
    assert_eq!(entries[1]["depth"], 1);
    // Every path is canonical and identifies the entry it names.
    let root = inspected["archive"].as_str().unwrap();
    let below = entries[1]["path"].as_str().unwrap();
    assert!(below.starts_with(&format!("{root}!")), "{below} vs {root}");
    assert_eq!(entries[1]["inspection"]["bytes"], 27);

    // The budget stops the walk instead of holding every report.
    let bounded = json(&lforge(
        &[
            "archive",
            "inspect",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--recursive",
            "--limit",
            "2",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(bounded["returned"], 2);
    assert_eq!(bounded["truncated"], true);
}

#[test]
fn a_recursive_inspection_without_an_executable_reads_an_unprocessed_table() {
    let temp = tempfile::tempdir().unwrap();
    let archive = write_archive(
        temp.path(),
        "plain.rpf",
        &assemble(
            &[
                spec(b"<?xml version=\"1.0\"?><one/>"),
                spec(b"<?xml version=\"1.0\"?><two/>"),
            ],
            &[],
        ),
    );
    let inspected = json(&lforge(
        &[
            "archive",
            "inspect",
            archive.to_str().unwrap(),
            "--recursive",
            "--limit",
            "0",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(inspected["access"]["mode"], "native");
    assert_eq!(inspected["inspected"], 2);
}

#[test]
fn an_extraction_enters_nested_archives_to_the_requested_depth() {
    let temp = tempfile::tempdir().unwrap();
    let inner = assemble(&[spec(b"<?xml version=\"1.0\"?><one/>")], &[]);
    let outer = assemble(&[spec(&inner)], &[]);
    let archive = write_archive(temp.path(), "outer.rpf", &outer);
    let exe = executable(temp.path());

    let depth_of = |report: &Value, root: &Path| -> usize {
        assert_eq!(report["written"], 1, "{report}");
        let output = PathBuf::from(report["entries"][0]["output"].as_str().unwrap());
        output
            .strip_prefix(root)
            .expect("an output under the requested directory")
            .components()
            .count()
    };

    // Depth 0 writes the inner archive itself, one name deep.
    let shallow = temp.path().join("shallow");
    let report = json(&lforge(
        &[
            "archive",
            "extract",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--output",
            shallow.to_str().unwrap(),
            "--recursive",
            "--depth",
            "0",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(report["entries"][0]["representation"], "decoded");
    assert_eq!(depth_of(&report, &shallow), 1);

    // Depth 2 enters it: the entry is written under the directory that stands
    // for the archive, two names deep.
    let deep = temp.path().join("deep");
    let report = json(&lforge(
        &[
            "archive",
            "extract",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--output",
            deep.to_str().unwrap(),
            "--recursive",
            "--depth",
            "2",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(depth_of(&report, &deep), 2);

    // Omitting --depth enters every nested archive.
    let complete = temp.path().join("complete");
    let report = json(&lforge(
        &[
            "archive",
            "extract",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--output",
            complete.to_str().unwrap(),
            "--recursive",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(depth_of(&report, &complete), 2);
}
