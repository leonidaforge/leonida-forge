//! `lforge discovery`: recursive traversal, global matching, durable state and
//! the canonical LUT pair. Every fixture is synthetic.

mod common;

use std::path::Path;

use common::{assemble, lforge, spec, stderr, write_archive, zip_entries};
use lforge_rage9::rpf::names::{Lut, hash64, joaat};
use serde_json::Value;

fn stdout(output: &std::process::Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn summary(output: &std::process::Output) -> Value {
    assert!(output.status.success(), "{}", stderr(output));
    serde_json::from_str(stdout(output)).expect("a summary document")
}

fn scan(root: &Path, state: &Path, temp: &Path, lut: &Path) -> std::process::Output {
    scan_jobs(root, state, temp, lut, None)
}

/// The same scan with a worker count. `None` leaves the default, so a test that
/// does not care about parallelism reads as it did before `--jobs` existed.
fn scan_jobs(
    root: &Path,
    state: &Path,
    temp: &Path,
    lut: &Path,
    jobs: Option<usize>,
) -> std::process::Output {
    let count = jobs.map(|jobs| jobs.to_string());
    let mut args = vec![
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
    ];
    if let Some(count) = count.as_deref() {
        args.push("--jobs");
        args.push(count);
    }
    lforge(&args)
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

    let text = std::fs::read_to_string(lut.join("murmur3-x64-128.lut")).unwrap();
    assert!(text.contains("\tlevels/props/a\tfilename\n"), "{text}");
    let parsed = Lut::parse(text.as_bytes()).unwrap();
    assert_eq!(parsed.strings().len(), 1);
    assert!(parsed.strings()[0].verified);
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

/// One worker and many must record the same findings. Workers read rows of one
/// archive at a time, so a row read twice, a row skipped, or a finding dropped
/// on the way back to the writer shows up as a difference here and nowhere
/// else. The archive holds every shape the parallel path has to handle: a
/// document, a stored key, a wide string in a binary payload, and a nested
/// archive, which comes back to the writer instead of being scanned.
#[test]
fn one_worker_and_eight_record_the_same_findings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();

    let mut document_key = spec(b"payload");
    document_key.hash = Some(hash64(b"levels/props/a"));
    let mut wide_key = spec(b"payload");
    // A 64-bit path key is the stem, so the name's extension is not in it.
    wide_key.hash = Some(hash64(b"levels/props/wide"));
    let mut nested_key = spec(b"payload");
    nested_key.hash = Some(hash64(b"levels/props/nested"));

    // A payload no parser claims, holding a UTF-16LE name: only the wide pass
    // can find it. The filler is zero so the payload reads as binary rather
    // than as text in either encoding.
    let mut wide = vec![0u8; 64];
    for unit in "levels/props/wide.rpf".encode_utf16() {
        wide.extend_from_slice(&unit.to_le_bytes());
    }
    wide.extend_from_slice(&[0, 0]);

    let inner = assemble(&[nested_key], &[]);
    let zip = zip_entries(&[("nested.rpf", &inner)]);
    let outer = assemble(
        &[
            spec(&xml_with_path("levels/props/a.rpf")),
            document_key,
            spec(&wide),
            wide_key,
            spec(&zip),
        ],
        &[],
    );
    write_archive(&root, "levels.rpf", &outer);

    let mut reports = Vec::new();
    for jobs in [1usize, 8] {
        let state = temp.path().join(format!("state-{jobs}.sqlite"));
        let work = temp.path().join(format!("work-{jobs}"));
        let lut = temp.path().join(format!("lut-{jobs}"));
        let output = scan_jobs(&root, &state, &work, &lut, Some(jobs));
        let document = summary(&output);
        assert_eq!(document["run"]["status"], "complete", "{document}");
        let luts = [
            std::fs::read_to_string(lut.join("murmur3-x64-128.lut")).unwrap_or_default(),
            std::fs::read_to_string(lut.join("joaat.lut")).unwrap_or_default(),
        ];
        reports.push((jobs, document["stats"].clone(), luts));
    }

    let (_, one_stats, one_luts) = &reports[0];
    let (_, eight_stats, eight_luts) = &reports[1];
    assert_eq!(one_stats, eight_stats, "the counters differ");
    assert_eq!(one_luts, eight_luts, "the exported LUTs differ");
    // The fixture has to exercise the paths the comparison is meant to cover.
    assert_eq!(one_stats["archives"]["nested"], 2, "{one_stats}");
    assert!(
        one_stats["hashes"]["unique"].as_u64().unwrap() >= 3,
        "{one_stats}"
    );
    assert!(
        one_stats["strings"]["matched"].as_u64().unwrap() >= 2,
        "{one_stats}"
    );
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

/// The audit reads version 5 records, so its checks run over them and not over
/// the version 4 entries that such a table does not have.
#[test]
fn the_audit_counts_version_5_records_instead_of_passing_over_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let lut = temp.path().join("lut");
    std::fs::create_dir_all(&lut).unwrap();
    let header = |namespace: &str| format!("# leonida-forge-lut: 5\n# namespace: {namespace}\n\n");
    let good = hash64(b"levels/props/a");
    let escaped = hash64(b"levels/../secret");
    let wrong = hash64(b"levels/props/b");
    std::fs::write(
        lut.join("murmur3-x64-128.lut"),
        format!(
            "{}0x{good:016X}\tlevels/props/a\n\
             0x{escaped:016X}\tlevels/../secret\n\
             0x{wrong:016X}\tlevels/props/elsewhere\n",
            header("hash64")
        ),
    )
    .unwrap();
    let key = joaat(b"levels/props/a.zdr");
    std::fs::write(
        lut.join("joaat.lut"),
        format!("{}0x{key:08X}\tlevels/props/a.zdr\n", header("key32")),
    )
    .unwrap();

    let audit = lforge(&[
        "debug",
        "names",
        "audit",
        "--lut",
        lut.to_str().unwrap(),
        "--json",
    ]);
    // The findings make the command fail, and it still writes the document.
    assert!(!audit.status.success(), "{}", stdout(&audit));
    let document: Value = serde_json::from_str(stdout(&audit)).unwrap();
    assert_eq!(document["schema"], "leonida-forge.lut-audit/3");

    // One record does not reproduce its key, and one text is not a safe path,
    // and neither is hidden by the table being version 5. A version 5 record
    // states no use, so the text is counted as an unusable name rather than as
    // a claim that failed.
    let hash64_lut = &document["luts"][0];
    assert_eq!(hash64_lut["entries"], 0, "{hash64_lut}");
    assert_eq!(hash64_lut["strings"], 3, "{hash64_lut}");
    assert_eq!(hash64_lut["verified"], 2, "{hash64_lut}");
    assert_eq!(hash64_lut["unverified"], 1, "{hash64_lut}");
    assert_eq!(
        hash64_lut["unverified_examples"].as_array().unwrap().len(),
        1,
        "{hash64_lut}"
    );
    assert_eq!(hash64_lut["path_unsafe"], 0, "{hash64_lut}");
    assert_eq!(hash64_lut["unusable_names"], 1, "{hash64_lut}");
    assert_eq!(hash64_lut["named_keys"], 2, "{hash64_lut}");
    assert_eq!(hash64_lut["ok"], false, "{hash64_lut}");
    assert_eq!(document["ok"], false, "{document}");

    let key32_lut = &document["luts"][1];
    assert_eq!(key32_lut["named_keys"], 1, "{key32_lut}");
    assert_eq!(key32_lut["path_unsafe"], 0, "{key32_lut}");
    assert_eq!(key32_lut["unusable_names"], 0, "{key32_lut}");
    assert_eq!(key32_lut["ok"], true, "{key32_lut}");
}

/// A name a scan could not see, imported from a table, names the key it
/// addresses without inventing a key of its own.
#[test]
fn an_imported_name_names_a_key_the_scan_could_not() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("game");
    std::fs::create_dir_all(&root).unwrap();
    let mut keyed = spec(b"payload");
    keyed.key = Some(joaat(b"levels/props/a.dds"));
    let archive = assemble(&[keyed], &[]);
    write_archive(&root, "one.rpf", &archive);
    let state = temp.path().join("state.sqlite");
    let work = temp.path().join("work");
    let lut = temp.path().join("lut");
    summary(&scan(&root, &state, &work, &lut));

    // Before any import the key is in the table with an empty text column.
    let before = temp.path().join("before");
    let export = lforge(&[
        "debug",
        "discovery",
        "export",
        "--state",
        state.to_str().unwrap(),
        "--output",
        before.to_str().unwrap(),
        "--json",
    ]);
    assert!(export.status.success(), "{}", stderr(&export));
    let key = joaat(b"levels/props/a.dds");
    let text = std::fs::read_to_string(before.join("joaat.lut")).unwrap();
    assert!(
        text.contains(&format!("0x{key:08X}\t\t\n")),
        "the key is held and unnamed: {text}"
    );

    let records = temp.path().join("records.jsonl");
    std::fs::write(
        &records,
        format!(
            "{}\n{}\n{}\n",
            format_args!(
                r#"{{"text":"levels/props/a.dds","namespace":"key32","hash":"{:#010X}"}}"#,
                joaat(b"levels/props/a.dds")
            ),
            format_args!(
                r#"{{"text":"nowhere/at/all.dds","namespace":"key32","hash":"{:#010X}"}}"#,
                joaat(b"nowhere/at/all.dds")
            ),
            r#"{"text":"unrelated","namespace":"hash64","hash":"0x0000000000000002"}"#
        ),
    )
    .unwrap();
    let document = summary(&lforge(&[
        "debug",
        "discovery",
        "import",
        "--state",
        state.to_str().unwrap(),
        "--records",
        records.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(document["records"], 3, "{document}");
    assert_eq!(document["skipped"], 0, "{document}");
    assert_eq!(document["observed_keys"], 1, "{document}");
    assert_eq!(document["unheld_keys"], 2, "{document}");
    assert_eq!(document["consistent"], 2, "{document}");
    assert_eq!(document["matches"], 1, "{document}");

    let out = temp.path().join("out");
    let export = lforge(&[
        "debug",
        "discovery",
        "export",
        "--state",
        state.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert!(export.status.success(), "{}", stderr(&export));
    let text = std::fs::read_to_string(out.join("joaat.lut")).unwrap();
    assert!(text.contains("levels/props/a.dds"), "{text}");
    // The name takes the place of the empty record: a key is not written twice.
    assert!(
        !text.contains(&format!("0x{key:08X}\t\t\n")),
        "the unresolved record is gone: {text}"
    );
    // A key the installation never stored is not written, whatever the table says.
    assert_eq!(Lut::parse(text.as_bytes()).unwrap().keys(), 1, "{text}");
}
