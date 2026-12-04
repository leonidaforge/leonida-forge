//! Format inspection: content-based recognition, the structured document and
//! the archive row path. All fixtures are synthetic.

mod common;

use std::io::Write;

use std::path::Path;
use std::process::{Command, Output};

use common::{assemble, spec, write_archive};

/// Runs the CLI.
fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lforge"))
        .args(args)
        .output()
        .expect("failed to run lforge")
}

/// `binary inspect FILE` is no longer a public command. The same format
/// recognition and diagnostic report are reached through `debug archive
/// inspect` on one archive row.
fn lforge(args: &[&str]) -> Output {
    if args.len() >= 3 && args[0] == "binary" && args[1] == "inspect" {
        let mut rewritten = vec!["debug", "archive", "inspect", args[2], "--row", "0"];
        rewritten.extend_from_slice(&args[3..]);
        return run(&rewritten);
    }
    run(args)
}
use flate2::Compression;
use flate2::write::ZlibEncoder;
use serde_json::Value;

const MASK: u32 = 0x00FF_FFFF;
const MAGIC: &[u8; 4] = b"RDS5";

fn up(value: usize, to: usize) -> usize {
    value.next_multiple_of(to)
}

fn set_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// A synthetic RDS5 container: one entry per block, blocks back to back.
fn rds5(blocks: &[Vec<u8>]) -> Vec<u8> {
    let count = blocks.len() + 2;
    let record_end = up(0x10 + 8 * count, 0x100);
    let table = 16 * blocks.len();
    let first_block = record_end + up(0x10 + 2 * table + 0x40, 0x1000);
    let mut offsets = vec![record_end, first_block];
    let mut pos = first_block;
    for block in blocks {
        pos += up(block.len(), 0x100);
        offsets.push(pos);
    }
    let mut bytes = vec![0u8; pos];
    bytes[..4].copy_from_slice(MAGIC);
    set_u32(&mut bytes, 4, count as u32);
    set_u32(
        &mut bytes,
        8,
        0x1000
            + blocks
                .iter()
                .map(|block| up(block.len(), 0x1000))
                .sum::<usize>() as u32,
    );
    set_u32(&mut bytes, 0x0C, 0x1600_0000);
    for (index, offset) in offsets.iter().enumerate() {
        // Record 0 is the chunk record. Block 0 starts at page 1, and each
        // block inflates to one 0x1000 unit.
        let (class, page_term, counter) = if index == 0 {
            (0u32, 0u32, 0u32)
        } else {
            (0x20u32, ((index) % 4) as u32, (index / 4) as u32)
        };
        let lo = ((*offset as u32 / 0x100) & MASK) | (class << 24) | (page_term << 30);
        set_u32(&mut bytes, 0x10 + 8 * index, lo);
        if index > 0 && index <= blocks.len() {
            let block = &blocks[index - 1];
            let padding = (up(block.len(), 0x100) - block.len()) as u32;
            set_u32(&mut bytes, 0x14 + 8 * index, (padding << 20) | counter);
        }
    }
    bytes[record_end..record_end + 4].copy_from_slice(b"ETPF");
    set_u32(&mut bytes, record_end + 4, 0x27A);
    set_u32(&mut bytes, record_end + 8, blocks.len() as u32);
    set_u32(&mut bytes, record_end + 0x0C, 0x40);
    for index in 0..blocks.len() {
        let at = record_end + 0x10 + 16 * index;
        // A 64 by 64 texture with format id 98, kind 2 and tile mode 0, whose
        // first page is the block start at page `index + 1`.
        set_u32(&mut bytes, at, 63 | (63 << 14));
        set_u32(&mut bytes, at + 4, 1 | (98 << 3) | (2 << 20));
        set_u32(&mut bytes, at + 8, index as u32 + 1);
        set_u32(&mut bytes, at + 12, 0);
    }
    let mut pos = first_block;
    for block in blocks {
        bytes[pos..pos + block.len()].copy_from_slice(block);
        pos += up(block.len(), 0x100);
    }
    bytes
}

fn block() -> Vec<u8> {
    // Inflated blocks are page multiples in every measured case.
    let mut data = b"SYNTHETIC-BLOCK-".repeat(40);
    data.resize(0x1000, b'A');
    zlib(&data)
}

/// Writes `bytes` as the only row of a synthetic archive, so the diagnostic
/// inspector can decode them exactly as they are.
fn write(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name).with_extension("rpf");
    std::fs::write(&path, assemble(&[spec(bytes)], &[])).unwrap();
    path
}

fn json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("JSON document")
}

/// Inspects the only row of `archive` through the documented command.
fn inspect_row(archive: &Path, extra: &[&str]) -> Output {
    let listing = run(&["archive", "ls", archive.to_str().unwrap(), "--json"]);
    assert!(listing.status.success(), "{}", common::stderr(&listing));
    let listing: Value = serde_json::from_slice(&listing.stdout).unwrap();
    let entry = listing["entries"][0]["path"].as_str().unwrap().to_string();
    let mut args = vec!["archive", "inspect", entry.as_str(), "--json"];
    args.extend_from_slice(extra);
    run(&args)
}

#[test]
fn binary_inspect_reports_an_rds5_container() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(
        temp.path(),
        "sample.bin",
        &rds5(&[block(), block(), block()]),
    );
    let output = inspect_row(&path, &["--sample", "4"]);
    assert!(output.status.success(), "{}", common::stderr(&output));

    let document = json(&output);
    assert_eq!(document["schema"], "leonida-forge.archive-inspect/4");
    assert_eq!(document["format"]["id"], "rds5");
    assert_eq!(document["format"]["support"], "structural");
    // The runner's temporary directory may use an 8.3 short name while the
    // CLI reports the canonical spelling. The archive file name identifies the
    // row without depending on that machine-specific prefix.
    let archive = path.file_name().unwrap().to_string_lossy();
    let entry = document["entry"]["path"]
        .as_str()
        .unwrap()
        .replace('\\', "/");
    assert!(
        entry.contains(archive.as_ref()),
        "the inspected entry must be the row that was written: {document}"
    );
    let structure = &document["structure"];
    assert_eq!(structure["valid"], true);
    assert_eq!(structure["header"]["record_count"], 5, "{document}");
    assert_eq!(structure["header"]["version"], "0x16000000");
    assert_eq!(structure["records"]["blocks"], 3);
    assert_eq!(structure["records"]["items"].as_array().unwrap().len(), 4);
    assert_eq!(structure["chunk"]["entry_count"], 3);
    assert_eq!(
        structure["chunk"]["entry_sample"].as_array().unwrap().len(),
        3
    );
    assert_eq!(structure["blocks"]["by_storage"]["zlib"], 3);
    assert!(structure["verified"].is_null());
    let ranges = structure["parsed_ranges"].as_array().unwrap();
    assert!(ranges.iter().any(|range| range["field"] == "record array"));
    // No payload bytes are part of the document.
    let text = serde_json::to_string(&document).unwrap();
    assert!(!text.contains("SYNTHETIC-BLOCK"));
}

#[test]
fn binary_inspect_verifies_every_block() {
    let temp = tempfile::tempdir().unwrap();
    let blocks = vec![block(), block()];
    let mut container = rds5(&blocks);
    // Break the second block's stream: its checksum no longer matches.
    let second = {
        let count = 4usize;
        let record_end = up(0x10 + 8 * count, 0x100);
        let table = 16 * 2;
        let first = record_end + up(0x10 + 2 * table + 0x40, 0x1000);
        first + up(blocks[0].len(), 0x100) + 4
    };
    container[second] ^= 0xFF;
    let path = write(temp.path(), "broken.bin", &container);

    let output = inspect_row(&path, &["--verify"]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    assert_eq!(document["structure"]["valid"], true);
    let verified = &document["structure"]["verified"];
    assert_eq!(verified["decodable_blocks"], 2);
    assert_eq!(verified["failures"], 1);
    assert!(
        verified["failure_sample"][0]["error"]
            .as_str()
            .unwrap()
            .contains("zlib")
    );
}

#[test]
fn binary_inspect_reports_an_unrecognised_file() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "plain.bin", b"nothing to see here");
    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success());
    let document = json(&output);
    assert!(document["format"].is_null());
    assert!(document["structure"].is_null());

    let output = lforge(&["binary", "inspect", path.to_str().unwrap()]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("unrecognised"), "{text}");
}

/// A synthetic RBF0 document: a versioned header, a root element with one
/// name attribute, a nested element, one named number value and one text
/// node.
fn rbf0() -> Vec<u8> {
    fn name(bytes: &[u8]) -> Vec<u8> {
        let mut out = (bytes.len() as u16).to_le_bytes().to_vec();
        out.extend_from_slice(bytes);
        out
    }
    fn token(code: u16, index: u16) -> Vec<u8> {
        ((code << 12) | index).to_le_bytes().to_vec()
    }
    let mut bytes = b"RBF0".to_vec();
    bytes.extend_from_slice(&0xFFFBu16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    // Root element with one attribute.
    bytes.extend_from_slice(&token(0, 0));
    bytes.extend_from_slice(&name(b"SYNTHETIC-ROOT-NAME"));
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&token(6, 1));
    bytes.extend_from_slice(&name(b"SYNTHETIC-ATTRIBUTE-NAME"));
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(b"kind");
    // A nested element.
    bytes.extend_from_slice(&token(0, 2));
    bytes.extend_from_slice(&name(b"SYNTHETIC-OBJECT-NAME"));
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0xFFFFu16.to_le_bytes());
    // A named number value and a text node.
    bytes.extend_from_slice(&token(1, 3));
    bytes.extend_from_slice(&name(b"SYNTHETIC-STRING-NAME"));
    bytes.extend_from_slice(&[0u8; 8]);
    bytes.extend_from_slice(&0xFFFDu16.to_le_bytes());
    let text = b"SYNTHETIC-TEXT-VALUE";
    bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
    bytes.extend_from_slice(text);
    bytes.extend_from_slice(&0xFFFFu16.to_le_bytes());
    bytes
}

fn rbf0_bound(extra: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; 16 * 1024 * 1024 + extra];
    bytes[..4].copy_from_slice(b"RBF0");
    bytes
}

fn gfx_bound(extra: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; 64 * 1024 * 1024 + extra];
    bytes[..4].copy_from_slice(b"GFX\x2A");
    bytes
}

#[test]
fn binary_inspect_parses_an_rbf0_document() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "doc.bin", &rbf0());

    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    assert_eq!(document["format"]["id"], "rbf0");
    assert_eq!(document["format"]["support"], "structural");
    let structure = &document["structure"];
    assert_eq!(structure["valid"], true);
    assert_eq!(structure["header"]["versioned"], true);
    assert_eq!(structure["header"]["version"], 1);
    assert_eq!(structure["header"]["number_len"], 8);
    assert_eq!(structure["header"]["body_offset"], 8);
    let body = &structure["body"];
    assert_eq!(body["objects"], 2);
    assert_eq!(body["depth"], 1);
    assert_eq!(body["fields"], 1);
    assert_eq!(body["attributes"], 1);
    assert_eq!(body["text_nodes"], 1);
    assert_eq!(body["definitions"]["count"], 4);
    assert_eq!(body["strings"]["count"], 1);
    assert_eq!(body["length_prefixed_values"]["count"], 1);
    assert_eq!(body["length_prefixed_values"]["bytes"], 4);
    let ranges = structure["parsed_ranges"].as_array().unwrap();
    assert!(ranges.iter().any(|range| range["field"] == "header"));
    assert!(ranges.iter().any(|range| range["field"] == "token stream"));
    // Names and text values are payload text and never part of the document.
    let text = serde_json::to_string(&document).unwrap();
    for banned in [
        "SYNTHETIC-ROOT-NAME",
        "SYNTHETIC-OBJECT-NAME",
        "SYNTHETIC-STRING-NAME",
        "SYNTHETIC-ATTRIBUTE-NAME",
        "SYNTHETIC-TEXT-VALUE",
    ] {
        assert!(!text.contains(banned), "{banned} was printed");
    }
}

#[test]
fn binary_inspect_limits_the_definition_sample() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "doc.bin", &rbf0());
    let output = inspect_row(&path, &["--sample", "2"]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    let definitions = &document["structure"]["body"]["definitions"];
    assert_eq!(definitions["count"], 4);
    assert_eq!(definitions["shown"], 2);
    assert_eq!(definitions["items"].as_array().unwrap().len(), 2);
    // Names are defined in first-use order.
    assert_eq!(definitions["items"][0]["name_index"], 0);
    assert_eq!(definitions["items"][1]["name_index"], 1);
}

#[test]
fn binary_inspect_is_deterministic() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "doc.bin", &rbf0());
    let first = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    let second = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(first.status.success());
    assert_eq!(first.stdout, second.stdout);
}

#[test]
fn binary_inspect_reports_an_unsupported_rbf0_version() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = rbf0();
    bytes[6..8].copy_from_slice(&2u16.to_le_bytes());
    let path = write(temp.path(), "doc.bin", &bytes);
    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(!output.status.success());
    let document = json(&output);
    assert_eq!(document["format"]["id"], "rbf0");
    assert_eq!(document["failure_stage"], "header");
    assert_eq!(document["structure"]["valid"], false);
    assert!(
        document["structure"]["error"]
            .as_str()
            .unwrap()
            .contains("version 2")
    );
}

#[test]
fn binary_inspect_reports_an_rbf0_body_failure() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = rbf0();
    // The final terminator becomes a type-7 token, which the grammar does not
    // define.
    let at = bytes.len() - 2;
    bytes[at..].copy_from_slice(&0x7000u16.to_le_bytes());
    let path = write(temp.path(), "doc.bin", &bytes);
    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(!output.status.success());
    let document = json(&output);
    assert_eq!(document["format"]["id"], "rbf0");
    assert_eq!(document["failure_stage"], "structure");
    assert_eq!(document["structure"]["valid"], false);
    assert_eq!(document["structure"]["header"]["versioned"], true);
    assert!(
        document["structure"]["error"]
            .as_str()
            .unwrap()
            .contains("token class 7")
    );
}

#[test]
fn public_inspect_reports_rbf0_bounds_and_not_parsed() {
    let temp = tempfile::tempdir().unwrap();
    let exact = write(temp.path(), "rbf0-exact.bin", &rbf0_bound(0));
    let output = inspect_row(&exact, &[]);
    assert_eq!(output.status.code(), Some(0));
    let document = json(&output);
    assert_eq!(document["schema"], "leonida-forge.archive-inspect/4");
    assert_eq!(document["outcome"], "invalid");
    assert_eq!(document["failure"]["stage"], "structure");
    assert_eq!(document["structure"]["valid"], false);

    let over = write(temp.path(), "rbf0-over.bin", &rbf0_bound(1));
    let output = inspect_row(&over, &[]);
    assert_eq!(output.status.code(), Some(0));
    let document = json(&output);
    assert_eq!(document["schema"], "leonida-forge.archive-inspect/4");
    assert_eq!(document["outcome"], "not_parsed");
    assert_eq!(document["failure"]["stage"], "limit");
    assert_eq!(document["structure"]["parsed"], false);
    assert!(document["structure"].get("valid").is_none());
    assert_eq!(document["structure"]["limit"]["field"], "payload_bytes");
    assert_eq!(
        document["structure"]["limit"]["value"],
        16 * 1024 * 1024u64 + 1
    );
    assert_eq!(document["structure"]["limit"]["bound"], 16 * 1024 * 1024u64);

    let debug = run(&[
        "debug",
        "archive",
        "inspect",
        over.to_str().unwrap(),
        "--row",
        "0",
        "--json",
    ]);
    assert_eq!(debug.status.code(), Some(1));
    let document = json(&debug);
    assert_eq!(document["schema"], "leonida-forge.format-inspection/4");
    assert_eq!(document["outcome"], "not_parsed");
    assert_eq!(document["failure_stage"], "limit");
    assert_eq!(document["structure"]["parsed"], false);
    assert!(document["structure"].get("valid").is_none());
    assert_eq!(document["structure"]["limit"]["bound"], 16 * 1024 * 1024u64);

    let listing = run(&["archive", "ls", over.to_str().unwrap(), "--json"]);
    let listing: Value = serde_json::from_slice(&listing.stdout).unwrap();
    let entry = listing["entries"][0]["path"].as_str().unwrap().to_string();
    let text = run(&["archive", "inspect", entry.as_str()]);
    assert!(text.status.success(), "{}", common::stderr(&text));
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("failure:"), "{stdout}");
    assert!(stdout.contains("at limit"), "{stdout}");
}

#[test]
fn public_inspect_reports_gfx_bounds_and_not_parsed() {
    let temp = tempfile::tempdir().unwrap();
    let exact = write(temp.path(), "gfx-exact.bin", &gfx_bound(0));
    let output = inspect_row(&exact, &[]);
    assert_eq!(output.status.code(), Some(0));
    let document = json(&output);
    assert_eq!(document["schema"], "leonida-forge.archive-inspect/4");
    assert_eq!(document["outcome"], "invalid");
    assert_eq!(document["failure"]["stage"], "header");
    assert_eq!(document["structure"]["valid"], false);

    let over = write(temp.path(), "gfx-over.bin", &gfx_bound(1));
    let output = inspect_row(&over, &[]);
    assert_eq!(output.status.code(), Some(0));
    let document = json(&output);
    assert_eq!(document["schema"], "leonida-forge.archive-inspect/4");
    assert_eq!(document["outcome"], "not_parsed");
    assert_eq!(document["failure"]["stage"], "limit");
    assert_eq!(document["structure"]["parsed"], false);
    assert!(document["structure"].get("valid").is_none());
    assert_eq!(document["structure"]["limit"]["field"], "payload_bytes");
    assert_eq!(
        document["structure"]["limit"]["value"],
        64 * 1024 * 1024u64 + 1
    );
    assert_eq!(document["structure"]["limit"]["bound"], 64 * 1024 * 1024u64);

    let debug = run(&[
        "debug",
        "archive",
        "inspect",
        over.to_str().unwrap(),
        "--row",
        "0",
        "--json",
    ]);
    assert_eq!(debug.status.code(), Some(1));
    let document = json(&debug);
    assert_eq!(document["schema"], "leonida-forge.format-inspection/4");
    assert_eq!(document["outcome"], "not_parsed");
    assert_eq!(document["failure_stage"], "limit");
    assert_eq!(document["structure"]["parsed"], false);
    assert!(document["structure"].get("valid").is_none());
    assert_eq!(document["structure"]["limit"]["bound"], 64 * 1024 * 1024u64);
}

#[test]
fn binary_inspect_reports_a_malformed_container() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = rds5(&[block()]);
    set_u32(&mut bytes, 0x0C, 0x1600_0009);
    let path = write(temp.path(), "bad.bin", &bytes);
    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(!output.status.success());
    let document = json(&output);
    assert_eq!(document["format"]["id"], "rds5");
    assert_eq!(document["structure"]["valid"], false);
    assert!(
        document["structure"]["error"]
            .as_str()
            .unwrap()
            .contains("unsupported RDS5 version")
    );
}

#[test]
fn archive_inspect_reads_a_row_without_extracting_it() {
    let temp = tempfile::tempdir().unwrap();
    let payload = rds5(&[block(), block()]);
    let path = write_archive(temp.path(), "row.rpf", &assemble(&[spec(&payload)], &[]));

    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        path.to_str().unwrap(),
        "--row",
        "0",
        "--json",
    ]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    assert_eq!(document["format"]["id"], "rds5");
    assert_eq!(document["source"]["row"], 0);
    assert_eq!(document["size"].as_u64().unwrap(), payload.len() as u64);
    assert_eq!(document["structure"]["blocks"]["count"], 2);
    // Nothing was written next to the archive.
    let entries: Vec<_> = std::fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1);
}

#[test]
fn archive_inspect_names_the_payload_transform_descriptor() {
    let temp = tempfile::tempdir().unwrap();
    let mut descriptor = Vec::new();
    descriptor.extend_from_slice(&0x1000_002Eu32.to_le_bytes());
    descriptor.extend_from_slice(&0x11u16.to_le_bytes());
    descriptor.extend(0..16u8);
    let row = common::Spec {
        transform: true,
        transform_descriptor: Some(descriptor),
        ..common::spec(&[0x11; 64])
    };
    let path = write_archive(temp.path(), "transform.rpf", &assemble(&[row], &[]));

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
    let failure = document["failure"].as_str().unwrap();
    assert!(failure.contains("payload transform"), "{failure}");
    assert!(failure.contains("cipher type 0x11"), "{failure}");
    assert!(failure.contains("algorithm 0x11"), "{failure}");
    assert!(failure.contains("key id 0x1000002E"), "{failure}");
    let representation = &document["location"]["representation"];
    assert_eq!(representation["decoded"], false);
    assert!(
        representation["note"]
            .as_str()
            .unwrap()
            .contains("payload transform")
    );
}

#[test]
fn archive_inspect_seeks_through_a_chunked_row() {
    let temp = tempfile::tempdir().unwrap();
    let payload = rds5(&[block(), block()]);
    let split = payload.len() / 2;
    let split = split - split % 16;
    let (first, entry_a) = common::zlib_chunk2(&payload[..split]);
    let (second, entry_b) = common::zlib_chunk2(&payload[split..]);
    // Encoding-2 rows keep 16 bytes ahead of the first chunk.
    let mut stored = vec![0u8; 16];
    stored.extend_from_slice(&first);
    stored.extend_from_slice(&second);
    let row = common::Spec {
        chunks: Some(common::chunk_value(2, 2, &[entry_a, entry_b])),
        logical: Some(payload.len() as u64),
        ..common::spec(&stored)
    };
    let path = write_archive(temp.path(), "chunked.rpf", &assemble(&[row], &[]));

    let output = inspect_row(&path, &["--verify"]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    let structure = &document["structure"];
    assert_eq!(structure["valid"], true);
    assert_eq!(structure["header"]["record_count"], 4);
    assert_eq!(structure["blocks"]["count"], 2);
    assert_eq!(structure["verified"]["failures"], 0);
    assert_eq!(structure["verified"]["decodable_blocks"], 2);
}

#[test]
fn archive_inspect_rejects_an_out_of_range_row() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(
        temp.path(),
        "row.rpf",
        &assemble(&[spec(&rds5(&[block()]))], &[]),
    );
    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        path.to_str().unwrap(),
        "--row",
        "7",
        "--json",
    ]);
    assert!(!output.status.success());
    assert!(common::stderr(&output).contains("out of range"));
}

#[test]
fn inspect_output_is_stable() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "sample.bin", &rds5(&[block(), block()]));
    let first = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    let second = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(first.status.success());
    assert_eq!(first.stdout, second.stdout);
    // Offsets stay hex strings, so no 64-bit value loses precision.
    let document = json(&first);
    for record in document["structure"]["records"]["items"]
        .as_array()
        .unwrap()
    {
        assert!(record["offset"].as_str().unwrap().starts_with("0x"));
    }
}

#[test]
fn binary_inspect_reports_and_exports_one_texture() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "texture.bin", &rds5(&[block()]));
    let out = temp.path().join("reconstructed.bin");
    let output = lforge(&[
        "binary",
        "inspect",
        path.to_str().unwrap(),
        "--texture",
        "0",
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    let texture = &document["structure"]["texture"];
    assert_eq!(texture["descriptor"], 0);
    assert_eq!(texture["width"], 64);
    assert_eq!(texture["height"], 64);
    assert_eq!(texture["format_id"], 98);
    assert_eq!(texture["kind"], 2);
    assert_eq!(texture["classes"][0], 0x20);
    assert_eq!(texture["decoded_len"], 0x1000);
    assert_eq!(texture["bytes_per_texel"], 1);
    assert_eq!(texture["complete"], true);
    assert_eq!(
        texture["representation"],
        "reconstructed bytes, not a decoded image"
    );
    assert_eq!(std::fs::read(&out).unwrap().len(), 0x1000);
}

#[test]
fn refuses_to_export_a_texture_over_its_input() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "texture.bin", &rds5(&[block()]));
    let output = lforge(&[
        "binary",
        "inspect",
        path.to_str().unwrap(),
        "--texture",
        "0",
        "--output",
        path.to_str().unwrap(),
        "--overwrite",
        "--json",
    ]);
    assert!(!output.status.success());
    let message = common::stderr(&output);
    assert!(message.contains("one of the inputs"), "{message}");
}

/// A PSIN payload with one unsupported section and a matching `CHKS`.
fn psin() -> Vec<u8> {
    let mut bytes = b"PSIN".to_vec();
    bytes.extend_from_slice(&8u32.to_be_bytes());
    bytes.extend_from_slice(b"ZZZZ");
    bytes.extend_from_slice(&16u32.to_be_bytes());
    bytes.extend_from_slice(&[0u8; 8]);
    bytes
}

#[test]
fn binary_inspect_reports_a_psin_payload() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(temp.path(), "payload.bin", &psin());
    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    assert_eq!(document["format"]["id"], "psin");
    assert_eq!(document["format"]["support"], "structural");
    assert_eq!(document["structure"]["family"], "other");
    assert_eq!(document["structure"]["sections"]["count"], 1);
    assert_eq!(document["structure"]["checksum"]["status"], "unsupported");

    let text = lforge(&["binary", "inspect", path.to_str().unwrap()]);
    let stdout = String::from_utf8(text.stdout).unwrap();
    assert!(
        stdout.contains("format:      PSIN (structural)"),
        "{stdout}"
    );
}

#[test]
fn binary_inspect_reports_an_edup_table() {
    let temp = tempfile::tempdir().unwrap();
    let mut bytes = b"EDUP".to_vec();
    bytes.extend_from_slice(&2u32.to_le_bytes());
    for (first, second) in [(1u64, 5u64), (2, 5)] {
        bytes.extend_from_slice(&first.to_le_bytes());
        bytes.extend_from_slice(&second.to_le_bytes());
    }
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&[0u8; 16]);
    let path = write(temp.path(), "table.bin", &bytes);
    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    assert_eq!(document["format"]["id"], "edup");
    assert_eq!(document["structure"]["count"], 2);
    assert_eq!(document["structure"]["second_distinct"], 1);
    assert_eq!(document["structure"]["trailing_blob"]["length"], 16);
    assert_eq!(
        document["structure"]["key_direction"]["status"],
        "not evaluated"
    );
}

#[test]
fn binary_inspect_reports_an_adat_header() {
    let temp = tempfile::tempdir().unwrap();
    // Version 1, variant 0xFF21, one stream, no chunk records.
    let mut bytes = vec![0u8; 0x1E];
    bytes[..4].copy_from_slice(b"ADAT");
    bytes[4..8].copy_from_slice(&0xFF21_0001u32.to_le_bytes());
    bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
    bytes[0x0C..0x10].copy_from_slice(&0x1Eu32.to_le_bytes());
    let path = write(temp.path(), "audio.bin", &bytes);
    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    assert_eq!(document["format"]["id"], "adat");
    assert_eq!(document["structure"]["variant"], "0x0000FF21");
    let text = serde_json::to_string(&document).unwrap().to_lowercase();
    assert!(!text.contains("opus"), "{text}");
}

#[test]
fn binary_inspect_reports_a_kb2_container() {
    let temp = tempfile::tempdir().unwrap();
    let size = 0x30 + 4 * 3;
    let mut bytes = vec![0u8; size];
    bytes[..4].copy_from_slice(b"KB2n");
    bytes[4..8].copy_from_slice(&((size - 8) as u32).to_le_bytes());
    bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
    bytes[0x0C..0x10].copy_from_slice(&4u32.to_le_bytes());
    bytes[0x10..0x14].copy_from_slice(&2u32.to_le_bytes());
    bytes[0x14..0x18].copy_from_slice(&16u32.to_le_bytes());
    bytes[0x18..0x1C].copy_from_slice(&16u32.to_le_bytes());
    bytes[0x1C..0x20].copy_from_slice(&30u32.to_le_bytes());
    bytes[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
    for (index, value) in [0x3Cu32 | 1, 0x3C, size as u32].into_iter().enumerate() {
        let at = 0x30 + 4 * index;
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let path = write(temp.path(), "movie.bin", &bytes);
    let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
    assert!(output.status.success(), "{}", common::stderr(&output));
    let document = json(&output);
    assert_eq!(document["format"]["id"], "kb2");
    assert_eq!(document["structure"]["variant"], "KB2n");
    assert_eq!(document["structure"]["header"]["frame_count"], 2);
    assert_eq!(
        document["structure"]["frame_index"]["checks"]["monotone"],
        true
    );
    // The word alpha occurs only in the disclaimer that the bit is unnamed.
    let limitations = document["structure"]["limitations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        limitations.contains("not established as an alpha flag"),
        "{limitations}"
    );
}

#[test]
fn binary_inspect_never_panics_on_damaged_input() {
    let temp = tempfile::tempdir().unwrap();
    for (name, mut bytes) in [
        ("psin.bin", psin()),
        ("edup.bin", {
            let mut bytes = b"EDUP".to_vec();
            bytes.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            bytes
        }),
        ("adat.bin", {
            let mut bytes = vec![0u8; 0x20];
            bytes[..4].copy_from_slice(b"ADAT");
            bytes
        }),
        ("kb2.bin", {
            let mut bytes = vec![0u8; 0x40];
            bytes[..4].copy_from_slice(b"KB2j");
            bytes
        }),
    ] {
        bytes.truncate(bytes.len() / 2);
        let path = write(temp.path(), name, &bytes);
        let output = lforge(&["binary", "inspect", path.to_str().unwrap(), "--json"]);
        // A structural failure exits 1 with a document, never a panic.
        assert!(
            output.status.code() == Some(0) || output.status.code() == Some(1),
            "{name}: {:?}",
            output.status
        );
        assert!(!common::stderr(&output).contains("panicked"), "{name}");
    }
}
