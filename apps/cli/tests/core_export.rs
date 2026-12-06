//! `lforge_core::export::save_entry`, on synthetic RPF9 archives.
//!
//! Every fixture is built in memory; no game file is read. The reference for
//! the bytes is `Archive::write_entry_unbounded`, the path the CLI uses.

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use common::{Spec, assemble, chunk_value, copy_chunk, spec, write_archive, zlib_chunk};
use lforge_core::access::{
    AccessOptions, Archive, ArchiveEntry, NameTables, canonical_root, load_name_tables,
};
use lforge_core::export::{ExportError, ExportOptions, Overwrite, save_entry};
use lforge_core::resource::ResourcePath;
use sha2::{Digest, Sha256};

fn open(path: &Path) -> (Archive, NameTables, Vec<ArchiveEntry>) {
    let cancel = AtomicBool::new(false);
    let options = AccessOptions {
        executable: None,
        executable_error: None,
        cancel: &cancel,
    };
    let root = ResourcePath::root(canonical_root(path));
    let archive = Archive::open_file(path, root, &options).unwrap();
    let names = load_name_tables(path, &[]).unwrap();
    let entries = archive.entries(&names);
    (archive, names, entries)
}

fn reference(archive: &Archive, entry: &ArchiveEntry) -> Vec<u8> {
    let cancel = AtomicBool::new(false);
    let mut bytes = Vec::new();
    archive
        .write_entry_unbounded(entry, &mut bytes, &cancel)
        .unwrap();
    bytes
}

fn save(archive: &Archive, entry: &ArchiveEntry, dest: &Path) -> Vec<u8> {
    let cancel = AtomicBool::new(false);
    let bytes = save_entry(
        archive,
        entry,
        dest,
        &ExportOptions::default(),
        None,
        &|_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!(bytes, std::fs::metadata(dest).unwrap().len());
    std::fs::read(dest).unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn assert_matches_write_entry(archive: &Archive, entry: &ArchiveEntry) {
    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("out.bin");
    let expected = reference(archive, entry);
    let written = save(archive, entry, &dest);
    assert_eq!(written, expected);
    assert_eq!(sha256(&written), sha256(&expected));
}

#[test]
fn a_stored_entry_matches_write_entry_and_its_sha256() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(
        temp.path(),
        "stored.rpf",
        &assemble(&[spec(b"stored contents, verbatim")], &[]),
    );
    let (archive, _, entries) = open(&path);
    assert_matches_write_entry(&archive, &entries[0]);
}

#[test]
fn a_raw_deflate_entry_matches_write_entry() {
    let temp = tempfile::tempdir().unwrap();
    let original: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    let row = Spec {
        mode: 1,
        logical: Some(original.len() as u64),
        ..spec(&common::deflate(&original))
    };
    let path = write_archive(temp.path(), "deflate.rpf", &assemble(&[row], &[]));
    let (archive, _, entries) = open(&path);
    assert_matches_write_entry(&archive, &entries[0]);
}

#[test]
fn chunked_zlib_and_copied_entries_match_write_entry() {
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
    let path = write_archive(temp.path(), "chunked.rpf", &assemble(&[row], &[]));
    let (archive, _, entries) = open(&path);
    assert_matches_write_entry(&archive, &entries[0]);
}

#[test]
fn a_nested_archive_entry_is_saved_from_the_child() {
    let temp = tempfile::tempdir().unwrap();
    let inner = assemble(&[spec(b"inner payload")], &[]);
    let outer = assemble(&[spec(&inner)], &[]);
    let path = write_archive(temp.path(), "outer.rpf", &outer);
    let (archive, names, entries) = open(&path);
    let entry = &entries[0];
    assert!(entry.is_archive_type());
    let cancel = AtomicBool::new(false);
    let options = AccessOptions {
        executable: None,
        executable_error: None,
        cancel: &cancel,
    };
    let (child, spent) = archive
        .open_child(entry, Default::default(), &options)
        .unwrap();
    assert_eq!(spent, 0);
    let child_entries = child.entries(&names);
    assert_matches_write_entry(&child, &child_entries[0]);
}

#[test]
fn cancelling_after_the_first_step_leaves_no_file() {
    let temp = tempfile::tempdir().unwrap();
    let payload = vec![0x5Au8; 4 * 1024 * 1024];
    let path = write_archive(temp.path(), "large.rpf", &assemble(&[spec(&payload)], &[]));
    let (archive, _, entries) = open(&path);
    let dest = temp.path().join("out.bin");
    let cancel = AtomicBool::new(false);
    let result = save_entry(
        &archive,
        &entries[0],
        &dest,
        &ExportOptions::default(),
        None,
        &|bytes| {
            if bytes > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    );
    assert!(matches!(result, Err(ExportError::Cancelled)), "{result:?}");
    assert!(!dest.exists());
    let leftovers: Vec<_> = std::fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != "large.rpf")
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn refusing_an_existing_destination_keeps_its_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(temp.path(), "one.rpf", &assemble(&[spec(b"new")], &[]));
    let (archive, _, entries) = open(&path);
    let dest = temp.path().join("out.bin");
    std::fs::write(&dest, b"old").unwrap();
    let cancel = AtomicBool::new(false);
    let result = save_entry(
        &archive,
        &entries[0],
        &dest,
        &ExportOptions::default(),
        None,
        &|_| {},
        &cancel,
    );
    assert!(matches!(result, Err(ExportError::Exists(_))));
    assert_eq!(std::fs::read(&dest).unwrap(), b"old");
}

#[test]
fn a_confirmed_replacement_rewrites_the_destination() {
    let temp = tempfile::tempdir().unwrap();
    let path = write_archive(temp.path(), "one.rpf", &assemble(&[spec(b"new")], &[]));
    let (archive, _, entries) = open(&path);
    let dest = temp.path().join("out.bin");
    std::fs::write(&dest, b"old").unwrap();
    let cancel = AtomicBool::new(false);
    let options = ExportOptions {
        overwrite: Overwrite::Replace,
        raw: false,
    };
    let bytes = save_entry(
        &archive,
        &entries[0],
        &dest,
        &options,
        None,
        &|_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!(bytes, 3);
    assert_eq!(std::fs::read(&dest).unwrap(), b"new");
}

#[test]
fn the_raw_representation_is_the_stored_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let payload = b"stored bytes, uncompressed";
    let path = write_archive(temp.path(), "raw.rpf", &assemble(&[spec(payload)], &[]));
    let (archive, _, entries) = open(&path);
    let dest = temp.path().join("raw.bin");
    let cancel = AtomicBool::new(false);
    let options = ExportOptions {
        overwrite: Overwrite::Refuse,
        raw: true,
    };
    save_entry(
        &archive,
        &entries[0],
        &dest,
        &options,
        None,
        &|_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), payload);
}
