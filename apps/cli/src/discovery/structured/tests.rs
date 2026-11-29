//! Tests build every value they read. No game payload is used.

use lforge_rage9::psin::pso::{EnumValue, Enumeration, Field, Structure};

use super::*;
use crate::discovery::store::Namespace;

/// A field whose type is a structure, so its auxiliary word names one.
const TYPE_STRUCTURE: u16 = 0x05;
/// A field whose type is an eight-bit enumeration.
const TYPE_ENUM8: u16 = 0x60;
const TYPE_FLOAT: u16 = 0x21;

const STRUCTURE_NAME: u32 = 0x0B18_11F1;
const EMBEDDED_NAME: u32 = 0x0609_8A50;
const FIELD_NAME: u32 = 0x0C92_8991;
const ENUM_FIELD_NAME: u32 = 0x1234_5678;
const ENUMERATION_NAME: u32 = 0x4B62_1302;
const MEMBER_NAME: u32 = 0x063F_A3F2;
const MISSING_NAME: u32 = 0xDEAD_BEEF;
const FLOAT_FIELD_NAME: u32 = 0x1111_1111;

fn field(name: u32, offset: u32, code: u16, auxiliary: u32) -> Field {
    Field {
        name,
        offset,
        type_word: u32::from(code),
        auxiliary,
    }
}

fn structure(name: u32, fields: Vec<Field>) -> Structure {
    Structure {
        name,
        signature: 0x5a5a_5a5a,
        flags: 0x300,
        size: 0x20,
        fields,
    }
}

/// One structure that embeds another and holds an enumeration, one
/// enumeration with one member, and one field that names a structure the
/// document does not define.
fn schema() -> (Vec<Structure>, Vec<Enumeration>) {
    let structures = vec![
        structure(
            STRUCTURE_NAME,
            vec![
                field(FIELD_NAME, 0x00, TYPE_STRUCTURE, EMBEDDED_NAME),
                field(ENUM_FIELD_NAME, 0x08, TYPE_ENUM8, ENUMERATION_NAME),
                field(FLOAT_FIELD_NAME, 0x0C, TYPE_FLOAT, MISSING_NAME),
            ],
        ),
        structure(EMBEDDED_NAME, vec![field(FIELD_NAME, 0x00, TYPE_FLOAT, 0)]),
    ];
    let enums = vec![Enumeration {
        name: ENUMERATION_NAME,
        signature: 0x1234,
        values: vec![EnumValue {
            value: 3,
            name: MEMBER_NAME,
        }],
    }];
    (structures, enums)
}

fn hashes() -> Vec<NewHash> {
    let (structures, enums) = schema();
    identifiers(&structures, &enums)
}

fn find(value: u32) -> Option<NewHash> {
    hashes()
        .into_iter()
        .find(|hash| hash.value == u64::from(value))
}

#[test]
fn a_structure_name_is_stored_and_labelled() {
    let hash = find(STRUCTURE_NAME).expect("the structure name");
    assert_eq!(hash.namespace, Namespace::Metadata32);
    assert_eq!(hash.confidence, "stored");
    assert_eq!(hash.field.as_deref(), Some("structure"));
    assert_eq!(hash.method, METHOD);
}

#[test]
fn a_field_name_is_stored() {
    let hash = find(FIELD_NAME).expect("the field name");
    assert_eq!(hash.confidence, "stored");
    assert_eq!(hash.field.as_deref(), Some("field"));
}

#[test]
fn an_enumeration_and_its_member_are_both_stored() {
    for name in [ENUMERATION_NAME, MEMBER_NAME] {
        let hash = find(name).expect("an enumeration identifier");
        assert_eq!(hash.confidence, "stored");
    }
    assert_eq!(
        find(ENUMERATION_NAME).unwrap().field.as_deref(),
        Some("enumeration")
    );
    assert_eq!(
        find(MEMBER_NAME).unwrap().field.as_deref(),
        Some("enum-member")
    );
}

#[test]
fn a_field_that_names_an_undefined_structure_is_not_a_reference() {
    // The document defines no structure with that name, so the decoder does
    // not follow the word and the inventory does not record it. The field's own
    // name is a name position and is recorded.
    assert!(find(MISSING_NAME).is_none());
    assert!(find(FLOAT_FIELD_NAME).is_some());
}

#[test]
fn a_field_name_is_recorded_even_when_its_value_is_not() {
    let hash = find(FLOAT_FIELD_NAME).expect("the field name");
    assert_eq!(hash.confidence, "stored");
    assert_eq!(hash.field.as_deref(), Some("field"));
}

#[test]
fn every_identifier_is_a_thirty_two_bit_metadata_value() {
    for hash in hashes() {
        assert_eq!(hash.namespace, Namespace::Metadata32);
        assert_eq!(hash.namespace.width(), 32);
        assert!(hash.value <= u64::from(u32::MAX));
    }
}

#[test]
fn a_reference_to_a_structure_defined_once_is_recorded_as_one() {
    // The structure reference and the definition share a hash, so the
    // definition is what the record carries.
    let hash = find(EMBEDDED_NAME).expect("the embedded structure");
    assert_eq!(hash.confidence, "stored");
    assert_eq!(hash.field.as_deref(), Some("structure"));
}

#[test]
fn bytes_that_no_decoder_recognises_contribute_nothing() {
    let found = hashes_of(b"not a document at all");
    assert!(found.hashes.is_empty());
    assert!(found.format.is_none());
    assert!(found.reason.is_none());
}

#[test]
fn a_recognised_signature_that_does_not_decode_reports_why() {
    let mut payload = b"PSIN".to_vec();
    payload.extend_from_slice(&[0u8; 12]);
    let found = hashes_of(&payload);
    assert_eq!(found.format, Some("psin"));
    assert!(found.hashes.is_empty());
    assert!(found.reason.is_some(), "the failure must be recorded");
}

fn hashes_of(document: &[u8]) -> Found {
    super::hashes(document, None)
}
