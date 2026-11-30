//! The JSON and XML views carry the same facts. Tests build the document by
//! hand so no game payload is needed.

use super::*;
use lforge_rage9::psin::pmap::{
    Block, Content, Definition, Document, EnumMember, Enumeration, Field, IdentifierTable,
    Identifiers, Instance, InstanceField, NameEntry, NameFault, Structure, TypeEntry, Value,
};
use lforge_rage9::schema::Catalog;

const STRUCTURE: u32 = 0x0010_0000;
const ENUMERATION: u32 = 0x2000_0000;
const NAME_BLOCK: u32 = 1;

fn field(name: u32, kind: u8, qualifier: u8, offset: u16) -> Field {
    Field {
        reference: 0,
        name,
        kind,
        qualifier,
        offset,
    }
}

fn document() -> Document {
    let structure = Structure {
        subtype: 0,
        size: 8,
        fields: vec![
            field(0x0000_0001, 0x00, 0, 0),
            field(0x0000_0002, 0x0C, 1, 1),
            field(0x0000_0003, 0x0B, 2, 2),
            field(0x0000_0004, 0x0B, 2, 4),
        ],
        trailer: 0,
    };
    let enumeration = Enumeration {
        subtype: 0,
        members: vec![
            EnumMember {
                name: 0x0101_0101,
                value: 0,
            },
            EnumMember {
                name: 0x0202_0202,
                value: 1,
            },
        ],
    };
    let record = Instance {
        index: 0,
        offset: 0x40,
        fields: vec![
            InstanceField {
                field: structure.fields[0],
                extent: 1,
                value: Value::Bool(true),
            },
            InstanceField {
                field: structure.fields[1],
                extent: 1,
                value: Value::Opaque {
                    width: 1,
                    bytes: vec![0xDE],
                },
            },
            InstanceField {
                field: structure.fields[2],
                extent: 2,
                value: Value::Name {
                    word: 0x0000_0001,
                    block: NAME_BLOCK,
                    offset: 0,
                    text: Ok("body".to_string()),
                },
            },
            InstanceField {
                field: structure.fields[3],
                extent: 2,
                value: Value::Name {
                    word: 0x0000_0001,
                    block: NAME_BLOCK,
                    offset: 0x7FFF,
                    text: Err(NameFault::OffsetPastTable),
                },
            },
        ],
    };
    Document {
        mode: 0x10,
        second: 0,
        types: vec![
            TypeEntry {
                id: STRUCTURE,
                signature: 0xAAAA_AAAA,
                definition: Definition::Structure(structure),
            },
            TypeEntry {
                id: ENUMERATION,
                signature: 0xBBBB_BBBB,
                definition: Definition::Enumeration(enumeration),
            },
        ],
        blocks: vec![
            BlockContent {
                block: Block {
                    index: 1,
                    id: NAME_BLOCK,
                    offset: 0x20,
                    len: 10,
                },
                content: Content::Names(vec![
                    NameEntry {
                        offset: 0,
                        text: Ok("body".to_string()),
                    },
                    NameEntry {
                        offset: 5,
                        text: Ok("chassis".to_string()),
                    },
                ]),
            },
            BlockContent {
                block: Block {
                    index: 2,
                    id: STRUCTURE,
                    offset: 0x40,
                    len: 8,
                },
                content: Content::Instances {
                    structure: STRUCTURE,
                    size: 8,
                    total: 1,
                    records: vec![record],
                },
            },
        ],
        identifiers: vec![Identifiers {
            tag: *b"STDN",
            leading: None,
            tables: vec![IdentifierTable {
                id: None,
                entries: vec![[0x11; 16], [0x22; 16]],
            }],
            parsed: true,
            body_len: 32,
        }],
        truncated: false,
        issues: Vec::new(),
    }
}

#[test]
fn the_counts_match_the_document() {
    let counts = counts(&document());
    assert_eq!(counts.types, 2);
    assert_eq!(counts.structures, 1);
    assert_eq!(counts.enumerations, 1);
    assert_eq!(counts.fields, 4);
    assert_eq!(counts.enum_members, 2);
    assert_eq!(counts.blocks, 2);
    assert_eq!(counts.instance_blocks, 1);
    assert_eq!(counts.records, 1);
    assert_eq!(counts.interpreted_values, 3);
    assert_eq!(counts.opaque_values, 1);
    assert_eq!(counts.name_references_resolved, 1);
    assert_eq!(counts.name_references_unresolved, 1);
    assert_eq!(counts.name_entries, 2);
    assert_eq!(counts.identifier_tables, 1);
    assert_eq!(counts.identifier_entries, 2);
}

#[test]
fn the_json_view_states_its_own_schema() {
    let value = document_json(&document(), &Catalog::new(), usize::MAX);
    assert_eq!(value["format"], "pmap");
    assert_eq!(value["status"], "decoded");
    assert_eq!(value["header"]["mode"], 0x10u64);
    assert_eq!(value["counts"]["types"], 2u64);
    assert_eq!(value["counts"]["opaqueValues"], 1u64);
    assert_eq!(value["names"]["indexed"], 0u64);
    assert!(
        value["limitations"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
}

#[test]
fn the_json_view_carries_every_type_and_field() {
    let value = document_json(&document(), &Catalog::new(), usize::MAX);
    let types = value["types"].as_array().expect("a type list");
    assert_eq!(types.len(), 2);
    assert_eq!(types[0]["id"], "0x00100000");
    assert_eq!(types[0]["kind"], "structure");
    assert_eq!(types[0]["signature"], "0xAAAAAAAA");
    assert_eq!(types[0]["fields"][1]["kind"], 0x0Cu64);
    assert_eq!(types[0]["fields"][1]["offset"], 1u64);
    assert_eq!(types[1]["id"], "0x20000000");
    assert_eq!(types[1]["kind"], "enumeration");
    assert_eq!(types[1]["members"][1]["value"], 1u64);
}

#[test]
fn the_json_view_writes_an_opaque_value_with_its_exact_bytes() {
    let value = document_json(&document(), &Catalog::new(), usize::MAX);
    let records = value["blocks"][1]["recordsWritten"]
        .as_array()
        .expect("written records");
    let fields = records[0]["fields"].as_array().expect("fields");
    assert_eq!(fields[1]["value"]["kind"], "opaque");
    assert_eq!(fields[1]["value"]["width"], 1u64);
    assert_eq!(fields[1]["value"]["bytes"], "DE");
}

#[test]
fn the_json_view_names_a_reference_fault_with_its_category() {
    let value = document_json(&document(), &Catalog::new(), usize::MAX);
    let fields = value["blocks"][1]["recordsWritten"][0]["fields"]
        .as_array()
        .expect("fields");
    assert_eq!(fields[2]["value"]["kind"], "name");
    assert_eq!(fields[2]["value"]["value"], "body");
    assert_eq!(fields[3]["value"]["kind"], "name");
    assert_eq!(fields[3]["value"]["category"], "offset_past_table");
    assert_eq!(value["counts"]["nameReferencesResolved"], 1u64);
    assert_eq!(value["counts"]["nameReferencesUnresolved"], 1u64);
}

#[test]
fn a_sampled_json_view_keeps_the_counts_but_not_the_records() {
    let value = document_json(&document(), &Catalog::new(), 0);
    assert_eq!(value["counts"]["records"], 1u64);
    assert_eq!(value["blocks"][1]["records"], 1u64);
    assert_eq!(value["blocks"][1]["decoded"], 1u64);
    assert!(value["blocks"][1].get("recordsWritten").is_none());
    assert!(value["blocks"][0].get("strings").is_none());
    let sampled = document_json(&document(), &Catalog::new(), usize::MAX);
    assert!(sampled["blocks"][1].get("recordsWritten").is_some());
    assert!(sampled["blocks"][0].get("strings").is_some());
    // XML says whether a block was written, because it has no record array to
    // distinguish a sampled block from a decoded one.
    let text = document_xml(&document(), &Catalog::new(), 0, &[]);
    assert!(text.contains("written=\"false\""), "{text}");
    let text = document_xml(&document(), &Catalog::new(), usize::MAX, &[]);
    assert!(text.contains("written=\"true\""), "{text}");
}

#[test]
fn the_xml_view_states_the_schema_and_the_same_facts() {
    let text = document_xml(&document(), &Catalog::new(), usize::MAX, &[]);
    assert!(text.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
    assert!(text.contains("schema=\"leonida-forge.pmap-document/1\""));
    assert!(text.contains("format=\"pmap\""));
    assert!(text.contains("status=\"decoded\""));
    assert!(text.contains("<structure id=\"0x00100000\""));
    assert!(text.contains("<enumeration id=\"0x20000000\""));
    assert!(text.contains("<field reference=\"0x00000000\" name=\"0x00000001\""));
    assert!(text.contains("valueKind=\"opaque\" width=\"1\" bytes=\"DE\""));
    assert!(text.contains("valueKind=\"name\""));
    assert!(text.contains("category=\"offset_past_table\""));
    assert!(text.contains("written=\"true\""));
    assert!(text.contains("<section tag=\"STDN\""));
    assert!(text.contains("<entry bytes=\"11111111111111111111111111111111\""));
    assert_eq!(text.matches("<document").count(), 1);
    assert!(text.trim_end().ends_with("</document>"));
}

#[test]
fn a_source_label_is_written_beside_the_schema() {
    let source = [("resource", "0000000F.zmt".to_string())];
    let text = document_xml(&document(), &Catalog::new(), 0, &source);
    assert!(text.contains("resource=\"0000000F.zmt\""));
    // The sample bound applies to both views.
    assert!(!text.contains("<record "));
}

#[test]
fn the_schema_identifier_is_the_module_constant() {
    assert_eq!(SCHEMA, "leonida-forge.pmap-document/1");
    // The metadata API must publish the same identifier the views write.
    assert_eq!(crate::metadata::PMAP_SCHEMA, SCHEMA);
}

#[test]
fn the_record_count_states_the_stored_total_and_the_decoded_count() {
    let mut document = document();
    let Content::Instances { total, records, .. } = &mut document.blocks[1].content else {
        panic!("the second block holds records");
    };
    // Two records stated, one decoded: a budget cut.
    *total = 2;
    assert_eq!(records.len(), 1);
    document.truncated = true;
    let counts = counts(&document);
    assert_eq!(counts.records, 2);
    assert_eq!(counts.records_decoded, 1);
    let value = document_json(&document, &Catalog::new(), 0);
    assert_eq!(value["counts"]["records"], 2u64);
    assert_eq!(value["counts"]["recordsDecoded"], 1u64);
    assert_eq!(value["blocks"][1]["records"], 2u64);
    assert_eq!(value["blocks"][1]["decoded"], 1u64);
}

#[test]
fn a_partial_value_is_counted_apart_from_an_opaque_one() {
    let mut document = document();
    let Content::Instances { records, .. } = &mut document.blocks[1].content else {
        panic!("the second block holds records");
    };
    records[0].fields[3].value = Value::Partial {
        width: 0,
        bytes: Vec::new(),
    };
    document.truncated = true;
    let counts = counts(&document);
    assert_eq!(counts.partial_values, 1);
    // The opaque value is the one the fixture already holds.
    assert_eq!(counts.opaque_values, 1);
    let value = document_json(&document, &Catalog::new(), 0);
    assert_eq!(value["counts"]["partialValues"], 1u64);
    assert_eq!(value["status"], "partial");
    let text = document_xml(&document, &Catalog::new(), 0, &[]);
    assert!(text.contains("status=\"partial\""), "{text}");
}

#[test]
fn an_unread_block_is_counted_and_stays_opaque() {
    let mut document = document();
    document.blocks.push(BlockContent {
        block: Block {
            index: 3,
            id: 7,
            offset: 0x48,
            len: 4,
        },
        content: Content::Opaque { reason: None },
    });
    let counts = counts(&document);
    assert_eq!(counts.unread_blocks, 1);
    let value = document_json(&document, &Catalog::new(), usize::MAX);
    assert_eq!(value["counts"]["unreadBlocks"], 1u64);
    assert_eq!(value["blocks"][2]["content"], "opaque");
}

#[test]
fn the_xml_view_escapes_a_text_once() {
    let mut document = document();
    let Content::Names(entries) = &mut document.blocks[0].content else {
        panic!("the first block is the name table");
    };
    entries[0].text = Ok("A&B<C".to_string());
    let Content::Instances { records, .. } = &mut document.blocks[1].content else {
        panic!("the second block holds records");
    };
    records[0].fields[2].value = Value::Text("x&y".to_string());
    let text = document_xml(&document, &Catalog::new(), usize::MAX, &[]);
    assert!(text.contains("text=\"A&amp;B&lt;C\""), "{text}");
    assert!(text.contains("value=\"x&amp;y\""), "{text}");
    // One escaping pass, never two.
    assert!(!text.contains("&amp;amp;"), "{text}");
}

#[test]
fn the_xml_view_states_the_limitations_and_the_name_count() {
    let text = document_xml(&document(), &Catalog::new(), 0, &[]);
    assert!(text.contains("<names indexed=\"0\""));
    assert!(text.contains("<limitations>"));
    assert_eq!(
        text.matches("<limitation>").count(),
        document_json(&document(), &Catalog::new(), 0)["limitations"]
            .as_array()
            .expect("a limitation list")
            .len()
    );
}

#[test]
fn the_name_table_is_written_whenever_a_sample_is_requested() {
    // The name block comes after the instance block, so a name table gated on
    // the instance counter would vanish at a sample of one.
    let mut document = document();
    document.blocks.swap(0, 1);
    let sampled = document_json(&document, &Catalog::new(), 1);
    assert_eq!(sampled["blocks"][0]["content"], "instances");
    assert!(sampled["blocks"][0].get("recordsWritten").is_some());
    assert!(sampled["blocks"][1].get("strings").is_some());
    let text = document_xml(&document, &Catalog::new(), 1, &[]);
    assert!(text.contains("<string "), "{text}");
}
