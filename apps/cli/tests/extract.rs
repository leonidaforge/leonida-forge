//! `lforge archive extract`, on synthetic RPF9 archives built in memory.
//!
//! Extraction is addressed by canonical path, exactly as `archive ls` prints
//! it. Every entry here is written into an output directory; the archive is
//! never the destination.

mod common;

use std::path::{Path, PathBuf};

use common::*;

/// The executable that lets the shared strategy read the native table.
///
/// It sits in its own directory, as a game executable does, so an output
/// directory beside the archive is not inside the installation.
fn executable(dir: &Path) -> PathBuf {
    let exe_dir = dir.join("exe");
    std::fs::create_dir_all(&exe_dir).unwrap();
    write_archive(&exe_dir, "game.exe", &minimal_pe())
}

/// The canonical paths of an archive's entries, in listing order.
fn canonicals(archive: &Path, exe: &Path) -> Vec<String> {
    let listing = lforge(&[
        "archive",
        "ls",
        archive.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]);
    assert!(listing.status.success(), "{}", stderr(&listing));
    let value: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    value["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_string())
        .collect()
}

/// Extracts one entry into `out`, which does not exist yet.
fn extract_one(
    archive: &Path,
    exe: &Path,
    index: usize,
    out: &Path,
    extra: &[&str],
) -> std::process::Output {
    let paths = canonicals(archive, exe);
    let canonical = paths
        .get(index)
        .unwrap_or_else(|| panic!("no entry {index} in {paths:?}"));
    let mut args = vec![
        "archive".to_string(),
        "extract".to_string(),
        canonical.clone(),
        "--exe".to_string(),
        exe.to_str().unwrap().to_string(),
        "--output".to_string(),
        out.to_str().unwrap().to_string(),
    ];
    args.extend(extra.iter().map(|value| value.to_string()));
    let references: Vec<&str> = args.iter().map(String::as_str).collect();
    lforge(&references)
}

/// The one file written under `dir`, wherever the hierarchy put it.
fn only_file(dir: &Path) -> PathBuf {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    assert_eq!(files.len(), 1, "expected one file, found {files:?}");
    files.pop().unwrap()
}

#[test]
#[ignore = "writes a 513 MiB synthetic payload"]
fn extraction_streams_a_payload_above_the_former_output_cap() {
    let temp = tempfile::tempdir().unwrap();
    let exe = executable(temp.path());
    let size = 513 * 1024 * 1024;
    let archive_bytes = assemble(&[spec(&vec![0xA5; size])], &[]);
    let archive = write_archive(temp.path(), "large.rpf", &archive_bytes);
    drop(archive_bytes);
    let output = temp.path().join("large-out");
    let run = extract_one(&archive, &exe, 0, &output, &["--json"]);
    assert!(run.status.success(), "{}", stderr(&run));
    let file = only_file(&output);
    assert_eq!(std::fs::metadata(file).unwrap().len(), size as u64);
}

#[test]
fn exports_a_stored_entry() {
    let temp = tempfile::tempdir().unwrap();
    let archive = write_archive(
        temp.path(),
        "stored.rpf",
        &assemble(&[spec(b"stored contents, verbatim")], &[]),
    );
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        std::fs::read(only_file(&out)).unwrap(),
        b"stored contents, verbatim"
    );
}

#[test]
fn exports_a_raw_deflate_entry() {
    let temp = tempfile::tempdir().unwrap();
    let original: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    let row = Spec {
        mode: 1,
        logical: Some(original.len() as u64),
        ..spec(&deflate(&original))
    };
    let archive = write_archive(temp.path(), "deflate.rpf", &assemble(&[row], &[]));
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(std::fs::read(only_file(&out)).unwrap(), original);
}

#[test]
fn exports_a_chunked_entry_with_zlib_and_copy_methods() {
    let temp = tempfile::tempdir().unwrap();
    let first: Vec<u8> = (0..9000u32).map(|i| b'a' + (i % 26) as u8).collect();
    let second = b"a copied chunk, stored as it is".to_vec();
    let (region_a, entry_a) = zlib_chunk(&first);
    let (region_b, entry_b) = copy_chunk(&second);
    let mut payload = region_a;
    payload.extend_from_slice(&region_b);
    let row = Spec {
        chunks: Some(chunk_value(2, 4, &[entry_a, entry_b])),
        logical: Some((first.len() + second.len()) as u64),
        ..spec(&payload)
    };
    let archive = write_archive(temp.path(), "chunked.rpf", &assemble(&[row], &[]));
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let mut expected = first;
    expected.extend_from_slice(&second);
    assert_eq!(std::fs::read(only_file(&out)).unwrap(), expected);
}

#[test]
fn exports_an_encoding_2_chunked_entry() {
    let temp = tempfile::tempdir().unwrap();
    let first: Vec<u8> = (0..0x1000u32).map(|i| b'a' + (i % 26) as u8).collect();
    let second: Vec<u8> = (0..32u32).map(|i| (i % 251) as u8).collect();
    let (region_a, entry_a) = zlib_chunk2(&first);
    let (region_b, entry_b) = copy_chunk2(&second);
    // Encoding-2 entries hold 16 bytes before the first chunk.
    let mut payload = vec![0u8; 16];
    payload.extend_from_slice(&region_a);
    payload.extend_from_slice(&region_b);
    let row = Spec {
        chunks: Some(chunk_value(2, 2, &[entry_a, entry_b])),
        logical: Some((first.len() + second.len()) as u64),
        ..spec(&payload)
    };
    let archive = write_archive(temp.path(), "chunked2.rpf", &assemble(&[row], &[]));
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let mut expected = first;
    expected.extend_from_slice(&second);
    assert_eq!(std::fs::read(only_file(&out)).unwrap(), expected);

    // The listing reports the same row as validated: its chunk table and
    // sizes fit the entry. The listing does not decode a chunk.
    let listing = lforge(&[
        "archive",
        "ls",
        archive.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]);
    let value: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    assert_eq!(value["entries"][0]["readable"], true);
    assert_eq!(value["entries"][0]["readability"], "validated");
}

#[test]
fn exports_an_encoding_4_entry_with_a_stored_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let first: Vec<u8> = (0..0x180u32).map(|i| b'a' + (i % 26) as u8).collect();
    let second: Vec<u8> = (0..48u32).map(|i| (i % 251) as u8).collect();
    let (region_a, entry_a) = zlib_chunk(&first);
    let (region_b, entry_b) = copy_chunk(&second);
    let mut payload = vec![0u8; 16];
    payload.extend_from_slice(&region_a);
    payload.extend_from_slice(&region_b);
    let row = Spec {
        chunks: Some(chunk_value(2, 4, &[entry_a, entry_b])),
        logical: Some((first.len() + second.len()) as u64),
        ..spec(&payload)
    };
    let archive = write_archive(temp.path(), "chunked4.rpf", &assemble(&[row], &[]));
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let mut expected = first;
    expected.extend_from_slice(&second);
    assert_eq!(std::fs::read(only_file(&out)).unwrap(), expected);
}

#[test]
fn a_validated_chunk_that_does_not_decode_is_not_reported_as_decoded() {
    let temp = tempfile::tempdir().unwrap();
    // The chunk table is consistent: one method-3 chunk of 32 stored bytes
    // with a 100-byte logical size. The bytes are not a zlib stream, which
    // only decoding can establish.
    let row = Spec {
        chunks: Some(chunk_value(1, 4, &[chunk4(100, 32, 0, 3)])),
        logical: Some(100),
        ..spec(&[0xA5; 32])
    };
    let archive = write_archive(temp.path(), "invalid-chunk.rpf", &assemble(&[row], &[]));
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let listing = lforge(&[
        "archive",
        "ls",
        archive.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]);
    let value: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    assert_eq!(value["entries"][0]["readable"], true);
    assert_eq!(value["entries"][0]["readability"], "validated");

    // Extraction reaches the stream and fails.
    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("could not be decoded"),
        "{}",
        stderr(&output)
    );
    assert!(!out.exists() || only_files(&out).is_empty());
}

fn only_files(dir: &Path) -> Vec<PathBuf> {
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
    files
}

#[test]
fn rejects_an_encoding_4_stored_prefix_of_an_unknown_length() {
    let temp = tempfile::tempdir().unwrap();
    let (region, entry) = zlib_chunk(b"a payload behind a 32-byte prefix");
    let mut payload = vec![0u8; 32];
    payload.extend_from_slice(&region);
    let row = Spec {
        chunks: Some(chunk_value(1, 4, &[entry])),
        logical: Some(33),
        ..spec(&payload)
    };
    let archive = write_archive(temp.path(), "prefix32.rpf", &assemble(&[row], &[]));
    let exe = executable(temp.path());

    let listing = lforge(&[
        "archive",
        "ls",
        archive.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]);
    let value: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    assert_eq!(value["entries"][0]["readable"], false);
    assert_eq!(value["entries"][0]["readability"], "malformed");
    assert!(
        value["entries"][0]["readability_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("32-byte stored prefix"),
        "{}",
        value["entries"][0]["readability_reason"]
    );
}

#[test]
fn exports_an_entry_read_from_a_companion() {
    let temp = tempfile::tempdir().unwrap();
    let payload = b"these bytes live only in the companion".to_vec();
    let row = Spec {
        source: Some(0),
        ..spec(&payload)
    };
    let full = assemble(&[row], &[(b"data.dat".to_vec(), 0xABCD)]);

    let mut companion = full.clone();
    companion[..16].copy_from_slice(&[&COMPANION_MAGIC[..], &0xABCDu64.to_le_bytes()].concat());
    let location = decode(&full).location(0).unwrap();
    let (offset, stored) = (
        location.payload_offset as usize,
        location.stored_len as usize,
    );
    let mut main = full.clone();
    main[offset..offset + stored].fill(0);

    let archive = write_archive(temp.path(), "main.rpf", &main);
    write_archive(temp.path(), "data.dat", &companion);
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(std::fs::read(only_file(&out)).unwrap(), payload);
}

#[test]
fn refuses_entries_read_from_missing_or_invalid_companions() {
    let temp = tempfile::tempdir().unwrap();
    let row = Spec {
        source: Some(0),
        ..spec(b"payload that needs a companion")
    };
    let exe = executable(temp.path());

    // Missing: the named companion file does not exist.
    let missing = assemble(std::slice::from_ref(&row), &[(b"ghost.dat".to_vec(), 7)]);
    let archive = write_archive(temp.path(), "missing.rpf", &missing);
    let out = temp.path().join("missing-out");
    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("alternate"), "{}", stderr(&output));
    assert!(only_files(&out).is_empty(), "no output on failure");

    // Invalid: the companion exists but its identifier does not match.
    let invalid = assemble(&[row], &[(b"wrong.dat".to_vec(), 7)]);
    let archive = write_archive(temp.path(), "invalid.rpf", &invalid);
    let mut companion = COMPANION_MAGIC.to_vec();
    companion.extend_from_slice(&999u64.to_le_bytes());
    write_archive(temp.path(), "wrong.dat", &companion);
    let out = temp.path().join("invalid-out");
    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("alternate"));
    assert!(only_files(&out).is_empty());
}

#[test]
fn rejects_unsupported_transforms_and_compression_modes() {
    let temp = tempfile::tempdir().unwrap();
    let exe = executable(temp.path());
    let transform = Spec {
        transform: true,
        ..spec(&[0x11; 16])
    };
    let archive = write_archive(temp.path(), "transform.rpf", &assemble(&[transform], &[]));
    let out = temp.path().join("t");
    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("payload transform"),
        "{}",
        stderr(&output)
    );
    assert!(only_files(&out).is_empty());

    let mode = Spec {
        mode: 2,
        ..spec(&[0x22; 16])
    };
    let archive = write_archive(temp.path(), "mode.rpf", &assemble(&[mode], &[]));
    let out = temp.path().join("m");
    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(!output.status.success());
    assert!(only_files(&out).is_empty());
}

#[test]
fn an_unresolved_path_exits_four() {
    let temp = tempfile::tempdir().unwrap();
    let archive = write_archive(
        temp.path(),
        "small.rpf",
        &assemble(&[spec(b"only row")], &[]),
    );
    let exe = executable(temp.path());
    let out = temp.path().join("out");
    let canonical = format!(
        "{}!{:#018X}",
        archive.to_str().unwrap().replace('\\', "/"),
        lforge_rage9::rpf::names::hash64(b"absent")
    );
    let output = lforge(&[
        "archive",
        "extract",
        &canonical,
        "--exe",
        exe.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(4), "{}", stderr(&output));
    assert!(stderr(&output).contains("not an entry"));
}

#[test]
fn reports_corrupted_compressed_data_and_writes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    // Declared as raw DEFLATE, but the stored bytes are not a valid stream.
    let row = Spec {
        mode: 1,
        logical: Some(64),
        ..spec(&[0xFF; 32])
    };
    let archive = write_archive(temp.path(), "corrupt.rpf", &assemble(&[row], &[]));
    let exe = executable(temp.path());
    let out = temp.path().join("out");
    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("decoded"), "{}", stderr(&output));
    assert!(
        only_files(&out).is_empty(),
        "a failed decode leaves no output"
    );
}

#[test]
fn leaves_no_partial_file_when_a_later_chunk_fails() {
    let temp = tempfile::tempdir().unwrap();
    let good: Vec<u8> = (0..4000u32).map(|i| (i % 97) as u8).collect();
    let (region_a, entry_a) = zlib_chunk(&good);
    // A second zlib chunk whose stored bytes are not a valid stream.
    let region_b = vec![0xFFu8; 32];
    let entry_b = chunk4(16, 32, 0, 3);
    let mut payload = region_a;
    payload.extend_from_slice(&region_b);
    let row = Spec {
        chunks: Some(chunk_value(2, 4, &[entry_a, entry_b])),
        logical: Some(good.len() as u64 + 16),
        ..spec(&payload)
    };
    let archive = write_archive(temp.path(), "partial.rpf", &assemble(&[row], &[]));
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let output = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(!output.status.success());
    assert!(only_files(&out).is_empty(), "no partial final file");
}

#[test]
fn refuses_an_output_inside_the_game_installation() {
    let temp = tempfile::tempdir().unwrap();
    let archive = write_archive(
        temp.path(),
        "stored.rpf",
        &assemble(&[spec(b"stored bytes")], &[]),
    );
    let exe = executable(temp.path());
    let canonical = canonicals(&archive, &exe).remove(0);
    // Beside the executable is where a game installation would put a new file.
    let inside = exe.parent().unwrap().join("out");
    let output = lforge(&[
        "archive",
        "extract",
        &canonical,
        "--exe",
        exe.to_str().unwrap(),
        "--output",
        inside.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("game installation"),
        "{}",
        stderr(&output)
    );
    assert!(
        !inside.exists(),
        "the refused directory must not be created: {}",
        inside.display()
    );
}

#[test]
fn does_not_overwrite_without_the_flag() {
    let temp = tempfile::tempdir().unwrap();
    let archive = write_archive(
        temp.path(),
        "stored.rpf",
        &assemble(&[spec(b"fresh bytes")], &[]),
    );
    let exe = executable(temp.path());
    let out = temp.path().join("out");

    let first = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(first.status.success(), "{}", stderr(&first));
    let written = only_file(&out);
    std::fs::write(&written, b"existing content").unwrap();

    let again = extract_one(&archive, &exe, 0, &out, &[]);
    assert!(!again.status.success());
    assert!(
        stderr(&again).contains("already exists"),
        "{}",
        stderr(&again)
    );
    assert_eq!(std::fs::read(&written).unwrap(), b"existing content");

    let overwrite = extract_one(&archive, &exe, 0, &out, &["--overwrite"]);
    assert!(overwrite.status.success(), "{}", stderr(&overwrite));
    assert_eq!(std::fs::read(&written).unwrap(), b"fresh bytes");
}

#[test]
fn a_processed_archive_without_a_usable_executable_fails() {
    let temp = tempfile::tempdir().unwrap();
    // The table of contents is declared processed, so reading it needs the
    // key provider. A minimal PE has none, and no entry is inferred instead.
    let payload = zlib(b"<?xml version=\"1.0\"?><root/>");
    let archive = write_archive(
        temp.path(),
        "processed.rpf",
        &common::assemble_processed(&[spec(&payload)], 1),
    );
    let exe = executable(temp.path());
    let output = lforge(&[
        "archive",
        "ls",
        archive.to_str().unwrap(),
        "--exe",
        exe.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).to_lowercase().contains("authenticat"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn extracts_an_unencrypted_entry() {
    let temp = tempfile::tempdir().unwrap();
    let payload = b"<?xml version=\"1.0\"?><root/>";
    let archive = write_archive(temp.path(), "plain.rpf", &assemble(&[spec(payload)], &[]));
    let listing = lforge(&["archive", "ls", archive.to_str().unwrap(), "--json"]);
    assert!(listing.status.success(), "{}", stderr(&listing));
    let value: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    let canonical = value["entries"][0]["path"].as_str().unwrap().to_string();
    let out = temp.path().join("out");
    let output = lforge(&[
        "archive",
        "extract",
        &canonical,
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["written"], 1);
    assert_eq!(
        std::fs::read(only_file(&out)).unwrap(),
        b"<?xml version=\"1.0\"?><root/>"
    );
}

#[test]
fn a_directory_subtree_is_extracted_with_its_hierarchy() {
    let temp = tempfile::tempdir().unwrap();
    let mut first = spec(b"first");
    first.type_id = 0;
    first.hash = Some(lforge_rage9::rpf::names::hash64(b"packs/a"));
    let mut second = spec(b"second");
    second.type_id = 0;
    second.hash = Some(lforge_rage9::rpf::names::hash64(b"packs/b"));
    let mut third = spec(b"third");
    third.type_id = 0;
    third.hash = Some(lforge_rage9::rpf::names::hash64(b"other/c"));
    let archive = write_archive(
        temp.path(),
        "tree.rpf",
        &assemble(&[first, second, third], &[]),
    );
    std::fs::write(
        temp.path().join("tree.rpf.names.txt"),
        "packs/a.rpf\npacks/b.rpf\nother/c.rpf\n",
    )
    .unwrap();
    let exe = executable(temp.path());
    let out = temp.path().join("out");
    let canonical = format!("{}!packs", archive.to_str().unwrap().replace('\\', "/"));
    let output = lforge(&[
        "archive",
        "extract",
        &canonical,
        "--exe",
        exe.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        std::fs::read(out.join("packs").join("a.rpf")).unwrap(),
        b"first"
    );
    assert_eq!(
        std::fs::read(out.join("packs").join("b.rpf")).unwrap(),
        b"second"
    );
    assert!(!out.join("other").exists());
}
