//! A synthetic `PMAP` metadata container, stored as a native row and read
//! through the generic metadata workflow.
//!
//! The container is built here rather than taken from a game archive: block 1
//! is a name table, block 2 holds one record of one structure type, and the
//! type table describes a single name reference into block 1. That is enough to
//! exercise the directory, the type table, an instance record, a resolved name
//! reference, the shared metadata API and the identifier inventory.

mod common;

use common::{Spec, assemble, lforge, spec, stderr, write_archive};
use serde_json::Value;

const STRUCTURE: u32 = 0x0010_0000;
const FIELD: u32 = 0xAAAA_0001;

/// A section: the tag and a big-endian length that includes the header.
fn section(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = tag.to_vec();
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// The payload of one `PMAP` container.
fn payload() -> Vec<u8> {
    let names = b"chassis\0".to_vec();
    // One record: the name reference word `(0 << 20) | 1`, then its padding.
    let mut record = Vec::new();
    record.extend_from_slice(&1u32.to_be_bytes());
    record.extend_from_slice(&0u32.to_be_bytes());

    // The eight marker bytes at +0x08, then block 1 at 0x10 and block 2 at
    // 0x20, with 0x70 padding between them and none after the last block.
    let mut presection = vec![0x70u8; 8];
    presection.extend_from_slice(&names);
    let pad = (16 - (8 + presection.len()) % 16) % 16;
    presection.resize(presection.len() + pad, 0x70);
    assert_eq!(8 + presection.len(), 0x20, "block 2 starts at 0x20");
    presection.extend_from_slice(&record);
    let first = 8 + presection.len();
    assert_eq!(first, 0x28, "the first section follows the last block");

    let mut directory = Vec::new();
    directory.extend_from_slice(&3u32.to_be_bytes());
    directory.extend_from_slice(&0u32.to_be_bytes());
    directory.extend_from_slice(&2u16.to_be_bytes());
    directory.extend_from_slice(&[0x70; 6]);
    for (id, offset, len) in [
        (1u32, 0x10u32, names.len() as u32),
        (STRUCTURE, 0x20, record.len() as u32),
    ] {
        directory.extend_from_slice(&id.to_be_bytes());
        directory.extend_from_slice(&offset.to_be_bytes());
        directory.extend_from_slice(&0u32.to_be_bytes());
        directory.extend_from_slice(&len.to_be_bytes());
    }

    // One structure: 8 bytes, one name reference at offset 0.
    let mut value = Vec::new();
    value.extend_from_slice(&0x0000_0001u32.to_be_bytes());
    value.extend_from_slice(&8u32.to_be_bytes());
    value.extend_from_slice(&0u32.to_be_bytes());
    value.extend_from_slice(&FIELD.to_be_bytes());
    value.push(0x0B);
    value.push(2);
    value.extend_from_slice(&0u16.to_be_bytes());
    value.extend_from_slice(&0u32.to_be_bytes());

    let mut psch = Vec::new();
    psch.extend_from_slice(&1u32.to_be_bytes());
    psch.extend_from_slice(&STRUCTURE.to_be_bytes());
    // The pair offset is the value's start plus eight.
    psch.extend_from_slice(&((4 + 8 + 8) as u32).to_be_bytes());
    psch.extend_from_slice(&value);

    let mut psig = Vec::new();
    psig.extend_from_slice(&0x55AA_55AAu32.to_be_bytes());

    let mut payload = b"PSIN".to_vec();
    payload.extend_from_slice(&(first as u32).to_be_bytes());
    payload.extend_from_slice(&presection);
    payload.extend_from_slice(&section(b"PMAP", &directory));
    payload.extend_from_slice(&section(b"PSCH", &psch));
    payload.extend_from_slice(&section(b"PSIG", &psig));
    payload
}

fn archive(dir: &std::path::Path) -> std::path::PathBuf {
    let bytes = assemble(
        &[Spec {
            type_id: 11,
            ..spec(&payload())
        }],
        &[],
    );
    write_archive(dir, "pmap.rpf", &bytes)
}

#[test]
fn a_pmap_row_exports_the_shared_metadata_document() {
    let temp = tempfile::tempdir().unwrap();
    let archive = archive(temp.path());
    let output_json = temp.path().join("document.json");

    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        archive.to_str().unwrap(),
        "--row",
        "0",
        "--metadata-output",
        output_json.to_str().unwrap(),
        "--blocks",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));

    let export: Value = serde_json::from_slice(&std::fs::read(&output_json).unwrap()).unwrap();
    assert_eq!(export["schema"], "leonida-forge.pmap-document/1");
    assert_eq!(export["source"]["format"], "pmap");
    assert_eq!(export["source"]["status"], "decoded");
    let document = &export["document"];
    assert_eq!(document["format"], "pmap");
    assert_eq!(document["status"], "decoded");
    assert_eq!(document["counts"]["types"], 1);
    assert_eq!(document["counts"]["structures"], 1);
    assert_eq!(document["counts"]["fields"], 1);
    assert_eq!(document["counts"]["records"], 1);
    assert_eq!(document["counts"]["recordsDecoded"], 1);
    assert_eq!(document["counts"]["nameReferencesResolved"], 1);
    assert_eq!(document["counts"]["nameReferencesUnresolved"], 0);
    assert_eq!(document["types"][0]["id"], "0x00100000");
    assert_eq!(document["types"][0]["kind"], "structure");
    assert_eq!(
        document["blocks"][1]["recordsWritten"][0]["fields"][0]["value"]["value"],
        "chassis"
    );
}

#[test]
fn a_pmap_row_exports_xml_that_parses_and_states_the_same_facts() {
    let temp = tempfile::tempdir().unwrap();
    let archive = archive(temp.path());
    let output_xml = temp.path().join("document.xml");

    let output = lforge(&[
        "debug",
        "archive",
        "inspect",
        archive.to_str().unwrap(),
        "--row",
        "0",
        "--metadata-output",
        output_xml.to_str().unwrap(),
        "--metadata-xml",
        "--blocks",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));

    let xml = std::fs::read_to_string(&output_xml).unwrap();
    assert!(xml.contains("schema=\"leonida-forge.pmap-document/1\""));
    assert!(xml.contains("format=\"pmap\""));
    assert!(xml.contains("status=\"decoded\""));
    assert!(xml.contains("valueKind=\"name\""));
    assert!(xml.contains("value=\"chassis\""));
    assert!(xml.contains("<names "));
    assert!(xml.contains("<limitations>"));
    // One escaping pass, not two: the document must not carry `&amp;amp;`.
    assert!(!xml.contains("&amp;amp;"));
    roxmltree::Document::parse(&xml).expect("the XML parses");
}

#[test]
fn an_inventory_counts_a_pmap_row_as_its_own_format() {
    let temp = tempfile::tempdir().unwrap();
    let archive = archive(temp.path());
    let inventory = temp.path().join("inventory.json");

    let output = lforge(&[
        "debug",
        "names",
        "metadata",
        "inventory",
        archive.to_str().unwrap(),
        "--output",
        inventory.to_str().unwrap(),
        "--overwrite",
    ]);
    assert!(output.status.success(), "{}", stderr(&output));

    let report: Value = serde_json::from_slice(&std::fs::read(&inventory).unwrap()).unwrap();
    assert_eq!(report["walk"]["signatures"]["pmap"], 1);
    assert_eq!(report["walk"]["decoded"]["pmap"], 1);
    assert!(report["walk"]["signatures"].get("pso").is_none());
    assert_eq!(report["walk"]["undecodable"], 0);
    assert_eq!(report["documents"], 1);
    assert_eq!(report["resources"], 1);
    assert_eq!(report["resourceList"][0]["format"], "pmap");

    let identifiers = report["identifiers"].as_array().expect("identifiers");
    let category = |hash: &str| {
        identifiers
            .iter()
            .find(|entry| entry["hash"] == hash)
            .and_then(|entry| entry["categories"].as_object())
            .map(|categories| categories.keys().cloned().collect::<Vec<String>>())
            .unwrap_or_default()
    };
    assert!(category("0x00100000").contains(&"structure".to_string()));
    assert!(category("0xAAAA0001").contains(&"field".to_string()));
}
