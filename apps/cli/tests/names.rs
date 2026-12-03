mod common;

use std::path::Path;

use common::{Spec, assemble, lforge, minimal_pe, pe_image, spec, write_archive};
use lforge_rage9::rpf::names::{hash64, joaat};
use serde_json::Value;

fn json(output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// A JSON value for an expected field. The module already has a `json`
/// function, so the `json!` macro cannot be used here.
fn v<T: Into<Value>>(value: T) -> Value {
    value.into()
}

fn sample_archives(dir: &Path) {
    let asset = hash64(b"synthetic/asset");
    let readme = joaat(b"readme");
    write_archive(
        dir,
        "alpha.rpf",
        &assemble(
            &[
                Spec {
                    payload: b"before synthetic/asset.rpf after".to_vec(),
                    hash: Some(asset),
                    type_id: 0,
                    ..spec(&[])
                },
                Spec {
                    payload: b"readme.txt".to_vec(),
                    key: Some(readme),
                    type_id: 255,
                    ..spec(&[])
                },
                Spec {
                    payload: b"hidden synthetic/asset.rpf".to_vec(),
                    hash: Some(hash64(b"hidden/asset")),
                    type_id: 0,
                    transform: true,
                    ..spec(&[])
                },
            ],
            &[],
        ),
    );
    write_archive(
        dir,
        "beta.rpf",
        &assemble(
            &[Spec {
                payload: b"synthetic/asset.rpf".to_vec(),
                hash: Some(asset),
                type_id: 0,
                ..spec(&[])
            }],
            &[],
        ),
    );
    std::fs::write(dir.join("broken.rpf"), b"not an archive").unwrap();
}

#[test]
fn indexes_rows_across_archives_and_skips_broken_files() {
    let temp = tempfile::tempdir().unwrap();
    sample_archives(temp.path());
    let executable = temp.path().join("alpha.rpf");
    let report = json(&lforge(&[
        "debug",
        "names",
        "index",
        temp.path().to_str().unwrap(),
        "--exe",
        executable.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(report["indexed"], 2);
    assert_eq!(report["rows"], 4);
    assert_eq!(report["namespace_rows"]["hash64"], 3);
    assert_eq!(report["namespace_rows"]["key32"], 1);
    assert_eq!(report["unique_keys"]["hash64"], 2);
    assert_eq!(report["unique_keys"]["key32"], 1);
    assert_eq!(report["occurrences"], 4);
    assert_eq!(report["skipped"].as_array().unwrap().len(), 1);
    assert!(
        report["skipped"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("broken.rpf")
    );
}

#[test]
fn harvests_payload_text_and_exports_a_lut_that_resolves_again() {
    let temp = tempfile::tempdir().unwrap();
    sample_archives(temp.path());
    let executable = temp.path().join("alpha.rpf");
    let results = temp.path().join("results.jsonl");
    let report = json(&lforge(&[
        "debug",
        "names",
        "harvest",
        temp.path().to_str().unwrap(),
        "--exe",
        executable.to_str().unwrap(),
        "--sources",
        "payloads",
        "--output",
        results.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(report["archives"]["indexed"], 2);
    assert_eq!(report["payloads"]["examined"], 4);
    assert_eq!(report["payloads"]["skipped"], 1);
    assert!(
        report["matches"]["records"].as_u64().unwrap() >= 3,
        "{report}"
    );
    assert_eq!(report["matches"]["unique_keys"], 2);
    assert_eq!(report["matches"]["rows"], 3);

    let text = std::fs::read_to_string(&results).unwrap();
    let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
    assert!(lines.iter().all(|line| {
        let value: Value = serde_json::from_str(line).unwrap();
        value["kind"] == "match"
    }));
    let names: Vec<String> = lines
        .iter()
        .map(|line| {
            let value: Value = serde_json::from_str(line).unwrap();
            value["name"].as_str().unwrap().to_string()
        })
        .collect();
    assert!(names.iter().any(|name| name == "synthetic/asset.rpf"));
    assert!(names.iter().any(|name| name == "readme.txt"));

    let lut = temp.path().join("resolved.lut");
    let exported = json(&lforge(&[
        "debug",
        "names",
        "export",
        results.to_str().unwrap(),
        "--format",
        "lut",
        "--output",
        lut.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(exported["mappings"], 2);
    assert_eq!(exported["files"].as_array().unwrap().len(), 2);
    let hash64_lut = temp.path().join("resolved.hash64.lut");
    let key32_lut = temp.path().join("resolved.key32.lut");
    assert!(hash64_lut.is_file());
    assert!(key32_lut.is_file());
    let hash64_text = std::fs::read_to_string(&hash64_lut).unwrap();
    assert!(hash64_text.starts_with("# leonida-forge-lut: 1\n# namespace: hash64\n"));
    assert!(hash64_text.contains("synthetic/asset.rpf"));
    let key32_text = std::fs::read_to_string(&key32_lut).unwrap();
    assert!(key32_text.starts_with("# leonida-forge-lut: 1\n# namespace: key32\n"));
    assert!(key32_text.contains("readme.txt"));

    // The exported tables name native rows through the production listing.
    let archive = temp.path().join("alpha.rpf");
    let exe = temp.path().join("game.exe");
    std::fs::write(&exe, minimal_pe()).unwrap();
    let resolved = json(&lforge(&[
        "archive",
        "--exe",
        exe.to_str().unwrap(),
        "ls",
        archive.to_str().unwrap(),
        "--name-file",
        hash64_lut.to_str().unwrap(),
        "--name-file",
        key32_lut.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(resolved["access"]["mode"], "native");
    let listed = resolved["entries"].as_array().unwrap();
    assert_eq!(listed[0]["name"], "synthetic/asset.rpf");
    assert_eq!(
        listed[0]["hash"],
        format!("0x{:016X}", hash64(b"synthetic/asset"))
    );
    assert_eq!(listed[1]["name"], "readme.txt");
}

#[test]
fn harvests_more_than_the_former_per_section_cap() {
    let temp = tempfile::tempdir().unwrap();
    let mut payload = Vec::new();
    for index in 0..20_001 {
        payload.extend_from_slice(format!("synthetic/section{index}.bin\0").as_bytes());
    }
    write_archive(temp.path(), "large.rpf", &assemble(&[spec(&payload)], &[]));
    let executable = temp.path().join("game.exe");
    std::fs::write(&executable, pe_image(&[(".rdata", payload)], &[])).unwrap();
    let results = temp.path().join("large.jsonl");
    let report = json(&lforge(&[
        "debug",
        "names",
        "harvest",
        temp.path().to_str().unwrap(),
        "--exe",
        executable.to_str().unwrap(),
        "--output",
        results.to_str().unwrap(),
        "--json",
    ]));
    assert!(
        report["candidates"]["strings"].as_u64().unwrap() >= 40_002,
        "{report}"
    );
    assert_eq!(report["truncated"], false);
    assert_eq!(report["truncation"].as_array().unwrap().len(), 0);
}

#[test]
fn export_refuses_a_harvest_without_matches() {
    let temp = tempfile::tempdir().unwrap();
    let results = temp.path().join("empty.jsonl");
    std::fs::write(&results, "").unwrap();
    let output = lforge(&[
        "debug",
        "names",
        "export",
        results.to_str().unwrap(),
        "--output",
        temp.path().join("none.lut").to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no verified mappings"));
}

#[test]
fn harvest_reports_transform_skips() {
    let temp = tempfile::tempdir().unwrap();
    sample_archives(temp.path());
    let executable = temp.path().join("alpha.rpf");
    let output = temp.path().join("results.jsonl");
    let report = json(&lforge(&[
        "debug",
        "names",
        "harvest",
        temp.path().to_str().unwrap(),
        "--exe",
        executable.to_str().unwrap(),
        "--sources",
        "payloads",
        "--output",
        output.to_str().unwrap(),
        "--json",
    ]));
    assert!(
        report["payloads"]["skip_reasons"]
            .as_object()
            .unwrap()
            .keys()
            .any(|reason| reason.contains("transform"))
    );
}

#[test]
fn explains_each_variant_of_a_reference_and_the_rows_it_addresses() {
    let temp = tempfile::tempdir().unwrap();
    let executable = write_archive(temp.path(), "fixture.exe", &common::minimal_pe());
    let key = joaat(b"include/doc.meta");
    let archive = write_archive(
        temp.path(),
        "pack.rpf",
        &assemble(
            &[Spec {
                payload: b"<SSetupData/>".to_vec(),
                hash: Some(hash64(b"include/doc.meta")),
                key: Some(key),
                type_id: 255,
                ..spec(&[])
            }],
            &[],
        ),
    );
    let report = json(&lforge(&[
        "debug",
        "names",
        "explain",
        "$(root)/include/doc.meta",
        "--archive",
        archive.to_str().unwrap(),
        "--exe",
        executable.to_str().unwrap(),
        "--json",
    ]));
    let reference = &report["references"][0];
    assert_eq!(reference["reference"], v("$(root)/include/doc.meta"));
    let variants = reference["variants"].as_array().unwrap();
    let matched: Vec<&Value> = variants
        .iter()
        .filter(|variant| variant["status"] == v("matched"))
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["expansion"], v("root_expanded"));
    assert_eq!(matched[0]["algorithm"], v("key32"));
    assert_eq!(matched[0]["key"], v(format!("0x{key:08X}")));
    assert_eq!(matched[0]["no_type_fallback"], v(true));
    assert_eq!(matched[0]["rows"][0]["row"], v(0));
}

#[test]
fn scans_xml_references_into_corroborated_rows_deterministically() {
    let temp = tempfile::tempdir().unwrap();
    let executable = write_archive(temp.path(), "fixture.exe", &common::minimal_pe());
    let key = joaat(b"include/doc.meta");
    let document = br#"<?xml version="1.0" encoding="UTF-8"?>
<CDataFileMgr__ContentDef>
  <includedChangesets>
    <Item platform="xbsx"><loadPath>$(root)/include/doc.meta</loadPath></Item>
  </includedChangesets>
</CDataFileMgr__ContentDef>
"#;
    let archive = write_archive(
        temp.path(),
        "pack.rpf",
        &assemble(
            &[
                Spec {
                    payload: document.to_vec(),
                    hash: Some(hash64(b"content")),
                    type_id: 255,
                    ..spec(&[])
                },
                Spec {
                    payload: b"x".to_vec(),
                    hash: Some(hash64(b"include/doc.meta")),
                    key: Some(key),
                    type_id: 255,
                    ..spec(&[])
                },
            ],
            &[],
        ),
    );
    let first = temp.path().join("first.jsonl");
    let second = temp.path().join("second.jsonl");
    let run = |output: &Path| {
        json(&lforge(&[
            "debug",
            "names",
            "references",
            "--archive",
            archive.to_str().unwrap(),
            "--exe",
            executable.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--json",
        ]))
    };
    let report = run(&first);
    assert_eq!(report["documents_parsed"], v(1));
    assert_eq!(report["references"], v(1));
    assert_eq!(report["matched"], v(1));
    assert_eq!(report["matched_rows"], v(1));
    assert_eq!(report["newly_resolved_rows"], v(1));
    assert_eq!(report["corroborated_rows"], v(1));
    assert_eq!(report["single_column_rows"], v(0));
    assert_eq!(report["hash_collisions"], v(0));
    assert_eq!(report["ambiguous_references"], v(0));
    assert_eq!(report["conflicting"], v(0));
    assert_eq!(report["conflicting_rows"], v(0));
    assert_eq!(report["no_type_variants"], v(1));

    let text = std::fs::read_to_string(&first).unwrap();
    let record: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(record["status"], v("matched"));
    assert_eq!(record["platform"], v("xbsx"));
    assert_eq!(record["matches"][0]["rows"][0]["columns"], v("both"));
    assert_eq!(record["matches"][0]["no_type_fallback"], v(true));

    let again = run(&second);
    assert_eq!(report, again);
    assert_eq!(
        std::fs::read(&first).unwrap(),
        std::fs::read(&second).unwrap()
    );
}

/// The built-in table is a 1.1-million-entry index. A command that never
/// resolves a name must not build it. The check is deterministic: the binary
/// prints one trace line when the table is initialized, and the line is only
/// compiled into a debug-assertions build, which is what the tests run.
#[cfg(debug_assertions)]
#[test]
fn a_command_without_names_does_not_initialize_the_builtin_table() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_lforge"))
        .args(["info"])
        .env("LF_TRACE_BUILTIN_LUT", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("builtin-lut: initialized"),
        "info initialized the built-in table:\n{stderr}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn a_command_that_names_rows_initializes_the_builtin_table_once() {
    let temp = tempfile::tempdir().unwrap();
    let archive = write_archive(
        temp.path(),
        "plain.rpf",
        &assemble(&[spec(b"stored as it is")], &[]),
    );
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_lforge"))
        .args(["archive", "ls", archive.to_str().unwrap(), "--json"])
        .env("LF_TRACE_BUILTIN_LUT", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr.matches("builtin-lut: initialized").count(),
        1,
        "the built-in table is loaded once per process:\n{stderr}"
    );
}
