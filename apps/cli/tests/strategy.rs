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
fn an_authentication_failure_falls_back_to_recovery_for_every_operation() {
    let temp = tempfile::tempdir().unwrap();
    let archive = unauthenticated(temp.path());
    let exe = executable(temp.path());
    let archive_text = archive.to_str().unwrap();
    let exe_text = exe.to_str().unwrap();

    let info = json(&lforge(
        &["archive", "info", archive_text, "--exe", exe_text, "--json"],
        temp.path(),
    ));
    assert_eq!(info["access"]["mode"], "recovery");
    assert_eq!(info["access"]["fallback"]["kind"], "authentication_failed");
    assert_eq!(info["access"]["authenticated"], false);

    let listing = json(&lforge(
        &["archive", "ls", archive_text, "--exe", exe_text, "--json"],
        temp.path(),
    ));
    assert_eq!(listing["access"]["mode"], "recovery");
    assert_eq!(
        listing["access"]["fallback"]["kind"],
        "authentication_failed"
    );
    assert_eq!(listing["total"], 1);

    // A search across a recovery-based archive cannot claim a complete
    // enumeration, and says why.
    let search = json(&lforge(
        &[
            "archive",
            "search",
            archive_text,
            "--exe",
            exe_text,
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(search["complete_enumeration"], false);
    assert!(
        search["limitations"]
            .as_array()
            .is_some_and(|l| !l.is_empty())
    );

    let entry = listing["entries"][0]["path"].as_str().unwrap().to_string();
    let inspected = json(&lforge(
        &["archive", "inspect", &entry, "--exe", exe_text, "--json"],
        temp.path(),
    ));
    assert_eq!(inspected["access"]["mode"], "recovery");
    assert_eq!(
        inspected["access"]["fallback"]["kind"],
        "authentication_failed"
    );
    assert_eq!(inspected["entry"]["provenance"], "recovered");

    let out = temp.path().join("out");
    let extracted = json(&lforge(
        &[
            "archive",
            "extract",
            &entry,
            "--exe",
            exe_text,
            "--output",
            out.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(extracted["written"], 1);
    assert_eq!(extracted["entries"][0]["provenance"], "recovered");
}

#[test]
fn malformed_metadata_falls_back_to_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let payload = zlib(b"<?xml version=\"1.0\"?><root/>");
    let mut bytes = assemble(&[spec(&payload)], &[]);
    // A compact-index width the format does not define. The data area is
    // still a valid set of streams, so recovery succeeds.
    bytes[0x2C] = 3;
    let archive = write_archive(temp.path(), "malformed.rpf", &bytes);
    let exe = executable(temp.path());
    let document = json(&lforge(
        &[
            "archive",
            "ls",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--no-cache",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(document["access"]["mode"], "recovery");
    assert_eq!(
        document["access"]["fallback"]["kind"],
        "native_metadata_failed"
    );
    assert_eq!(document["total"], 1);
}

#[test]
fn an_authentication_failure_whose_recovery_also_fails_is_a_failure() {
    let temp = tempfile::tempdir().unwrap();
    // The header declares a metadata area past the end of the file, so neither
    // the native table nor a recovery scan can read the archive.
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
            "--no-cache",
            "--json",
        ],
        temp.path(),
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(output.stdout.is_empty(), "{}", stdout(&output));
}

#[test]
fn a_recovery_that_finds_nothing_is_not_a_failure() {
    let temp = tempfile::tempdir().unwrap();
    // A valid header whose data area holds no zlib stream.
    let mut bytes = vec![0u8; 0x40];
    bytes[..4].copy_from_slice(b"9FPR");
    bytes[4..8].copy_from_slice(&0x40u32.to_le_bytes());
    bytes.extend_from_slice(&[0x99; 64]);
    let archive = write_archive(temp.path(), "opaque.rpf", &bytes);
    let document = json(&lforge(
        &[
            "archive",
            "ls",
            archive.to_str().unwrap(),
            "--no-cache",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(document["total"], 0);
    assert_eq!(document["access"]["mode"], "recovery");
    assert_eq!(document["access"]["fallback"]["kind"], "no_executable");
    // Zero entries with a recovery mode is not an empty archive.
    assert!(document["access"]["limitations"].as_array().is_some());
}

#[test]
fn archive_information_does_not_scan_the_data_area() {
    let temp = tempfile::tempdir().unwrap();
    let payload = zlib(b"<?xml version=\"1.0\"?><root/>");
    let archive = write_archive(
        temp.path(),
        "recovered.rpf",
        &assemble(&[spec(&payload)], &[]),
    );
    // Recovery is the mode, but no entry is enumerated, so no scan runs and
    // nothing is cached.
    let output = lforge(
        &["archive", "info", archive.to_str().unwrap(), "--json"],
        temp.path(),
    );
    let document = json(&output);
    assert_eq!(document["access"]["mode"], "recovery");
    assert!(document.get("entries").is_none(), "{document}");
    assert!(
        !temp.path().join("Leonida Forge").exists(),
        "an archive-level report must not leave an index behind"
    );

    // The same file with an executable is native and cheap for the same
    // reason: the native path never scans either.
    let exe = executable(temp.path());
    let output = lforge(
        &[
            "archive",
            "info",
            archive.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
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
fn an_entry_whose_declared_range_decodes_is_read_through_recovery() {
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
    // The table of contents is native and authenticated; only the payload
    // needed the data area.
    assert_eq!(listing["access"]["mode"], "native");
    let entry = listing["entries"][0]["path"].as_str().unwrap().to_string();
    assert_eq!(listing["entries"][0]["provenance"], "native");

    let inspected = json(&lforge(
        &[
            "archive",
            "inspect",
            &entry,
            "--exe",
            exe.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(inspected["entry"]["provenance"], "native");
    assert_eq!(inspected["payload"]["source"], "recovered");
    assert!(
        inspected["payload"]["native_failure"]
            .as_str()
            .is_some_and(|reason| reason.contains("compression mode 2")),
        "{inspected}"
    );
    assert_eq!(inspected["bytes"], len);

    let out = temp.path().join("out");
    let extracted = json(&lforge(
        &[
            "archive",
            "extract",
            &entry,
            "--exe",
            exe.to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(extracted["entries"][0]["payload"]["source"], "recovered");
    let files: Vec<_> = std::fs::read_dir(&out).unwrap().collect();
    assert_eq!(files.len(), 1);
    let written = std::fs::read(files[0].as_ref().unwrap().path()).unwrap();
    assert_eq!(written, b"<?xml version=\"1.0\"?><settlement/>");
}

#[test]
fn an_entry_whose_declared_range_does_not_decode_keeps_the_native_failure() {
    let temp = tempfile::tempdir().unwrap();
    // The same unsupported mode, but the stored bytes are not a zlib stream,
    // so no recovered payload may stand in for the entry.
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
    assert_eq!(document["complete_enumeration"], true);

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
    assert_eq!(document["truncated"], true);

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
fn a_recovered_payload_must_decode_to_the_declared_length() {
    let temp = tempfile::tempdir().unwrap();
    // A valid stream, but the entry declares more bytes than it inflates to.
    // A nearby or merely plausible candidate is not accepted.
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
    assert_eq!(entries[1]["inspection"]["payload"]["source"], "native");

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
fn a_recursive_inspection_without_an_executable_reports_the_recovery_mode() {
    let temp = tempfile::tempdir().unwrap();
    let archive = write_archive(
        temp.path(),
        "recovered.rpf",
        &assemble(
            &[
                spec(&zlib(b"<?xml version=\"1.0\"?><one/>")),
                spec(&zlib(b"<?xml version=\"1.0\"?><two/>")),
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
            "--no-cache",
            "--json",
        ],
        temp.path(),
    ));
    assert_eq!(inspected["access"]["mode"], "recovery");
    assert_eq!(inspected["inspected"], 2);
    assert!(
        inspected["limitations"]
            .as_array()
            .is_some_and(|l| !l.is_empty())
    );
    for entry in inspected["entries"].as_array().unwrap() {
        assert_eq!(entry["provenance"], "recovered");
        assert_eq!(entry["inspection"]["payload"]["source"], "recovered");
    }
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
}
