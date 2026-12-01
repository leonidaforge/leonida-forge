use std::io::Write;
use std::sync::atomic::AtomicBool;

use super::*;
use crate::discovery::store::Store;

fn setup() -> (Store, i64) {
    let mut store = Store::in_memory().unwrap();
    let (archive, _) = store
        .ensure_archive("test.rpf", "rpf9", 0, None, false, None)
        .unwrap();
    store.begin_archive(archive).unwrap();
    let entry = store
        .record_entry(archive, 0, "row", None, Some(0), "test.rpf#0", Some(1))
        .unwrap();
    (store, entry)
}

fn scan(
    store: &mut Store,
    entry: i64,
    bytes: &[u8],
    extension: Option<&str>,
    limits: ScanLimits,
) -> Result<Outcome, (&'static str, String)> {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(bytes).unwrap();
    file.flush().unwrap();
    let mut handle = std::fs::File::open(file.path()).unwrap();
    let mut input = Input::File {
        file: &mut handle,
        remaining: bytes.len() as u64,
    };
    let cancel = AtomicBool::new(false);
    let prefix = read_prefix(&mut input, &cancel).unwrap();
    let outcome = scan_input(
        &mut StoreSink::new(store, entry),
        &mut input,
        prefix,
        Some(bytes.len() as u64),
        extension,
        limits,
        &[],
        None,
        &cancel,
    )?;
    // The pipeline batches its writes; a test reads them back at once.
    store.reconcile(true).unwrap();
    Ok(outcome)
}

#[test]
fn an_xml_document_yields_its_names_values_and_hash_fields() {
    let (mut store, entry) = setup();
    let document = br#"<root hash="0x0123456789ABCDEF"><item path="levels/props/a.rpf"/></root>"#;
    let outcome = scan(
        &mut store,
        entry,
        document,
        Some("xml"),
        ScanLimits::default(),
    )
    .unwrap();
    assert_eq!(outcome.format, "xml");
    assert!(outcome.strings >= 3);
    let stats = store.stats().unwrap();
    assert_eq!(stats.unique_hash64, 1);
    assert_eq!(stats.strings, outcome.strings);
}

#[test]
fn a_large_document_falls_back_to_the_scanner() {
    let (mut store, entry) = setup();
    let document = b"<root><item path=\"levels/props/a.rpf\"/></root>";
    let limits = ScanLimits {
        max_document_bytes: 8,
        ..ScanLimits::default()
    };
    let outcome = scan(&mut store, entry, document, Some("xml"), limits).unwrap();
    assert_eq!(outcome.stage, Some("fallback"));
    assert!(outcome.strings > 0);
}

#[test]
fn a_utf16_document_is_decoded() {
    let (mut store, entry) = setup();
    let text = "levels/americas/props_tree.rpf";
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let outcome = scan(
        &mut store,
        entry,
        &bytes,
        Some("txt"),
        ScanLimits::default(),
    )
    .unwrap();
    assert_eq!(outcome.format, "text-utf16le");
    let stats = store.stats().unwrap();
    assert!(stats.strings >= 1);
}

#[test]
fn a_binary_payload_is_scanned_across_chunk_boundaries() {
    let (mut store, entry) = setup();
    let mut bytes = vec![0xAA; CHUNK_BYTES - 4];
    bytes.extend_from_slice(b"levels/props/tree.dds");
    bytes.extend_from_slice(&[0xBB; 16]);
    let outcome = scan(&mut store, entry, &bytes, None, ScanLimits::default()).unwrap();
    assert_eq!(outcome.format, "text");
    assert!(outcome.strings >= 1);
}

#[test]
fn local_personal_paths_are_not_stored() {
    let (mut store, entry) = setup();
    let document = br#"{"a": "C:\\Users\\someone\\secret.rpf", "b": "levels/props/a.rpf"}"#;
    scan(
        &mut store,
        entry,
        document,
        Some("json"),
        ScanLimits::default(),
    )
    .unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.path_like_strings, 1, "only the game path is kept");
}

#[test]
fn a_document_that_fails_its_parser_is_still_scanned() {
    let (mut store, entry) = setup();
    let document = b"<root><unclosed path=\"levels/props/a.rpf\"";
    let outcome = scan(
        &mut store,
        entry,
        document,
        Some("xml"),
        ScanLimits::default(),
    )
    .unwrap();
    assert_eq!(outcome.stage, Some("fallback"));
    assert!(outcome.strings > 0);
}

#[test]
fn a_widened_string_in_a_binary_payload_is_read() {
    use lforge_rage9::rpf::names::{Key, hash64};

    let (mut store, entry) = setup();
    // Bytes no parser claims, holding one UTF-16LE name: the narrow pass reads
    // them as UTF-8 and sees single characters, so only the wide pass can find
    // the name.
    let mut payload = vec![0u8; 64];
    for unit in "levels/props/wide.rpf".encode_utf16() {
        payload.extend_from_slice(&unit.to_le_bytes());
    }
    payload.extend_from_slice(&[0, 0]);
    let key = NewHash::stored(
        Key::Hash64(hash64(b"levels/props/wide")),
        "rpf_row",
        Some(0),
    );
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&payload).unwrap();
    file.flush().unwrap();
    let mut handle = std::fs::File::open(file.path()).unwrap();
    let mut input = Input::File {
        file: &mut handle,
        remaining: payload.len() as u64,
    };
    let cancel = AtomicBool::new(false);
    let prefix = read_prefix(&mut input, &cancel).unwrap();
    let outcome = scan_input(
        &mut StoreSink::new(&mut store, entry),
        &mut input,
        prefix,
        Some(payload.len() as u64),
        None,
        ScanLimits::default(),
        &[key],
        None,
        &cancel,
    )
    .unwrap();
    store.reconcile(true).unwrap();
    let stats = store.stats().unwrap();
    assert!(outcome.strings > 0, "the wide pass found nothing");
    assert_eq!(stats.matched_strings, 1, "the wide string did not match");
}
