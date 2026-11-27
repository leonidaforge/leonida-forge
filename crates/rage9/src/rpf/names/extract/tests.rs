//! Synthetic documents only; no game bytes.

use super::*;

fn limits() -> Limits {
    Limits {
        min_len: 4,
        max_len: 512,
        max_strings: 10_000,
    }
}

fn has(extracted: &Extracted, text: &str) -> bool {
    extracted
        .candidates
        .iter()
        .any(|candidate| candidate.text == text)
}

fn hash_values(extracted: &Extracted) -> Vec<(Class, u64)> {
    extracted
        .hashes
        .iter()
        .map(|hash| (hash.key.class(), hash.key.value()))
        .collect()
}

#[test]
fn xml_extracts_names_values_and_cdata() {
    let document = br#"<?xml version="1.0"?>
<map_data version="2" xmlns:t="urn:test">
  <t:entry name="prop_tree_01" reference="levels/americas/props_tree.rpf">
    <description><![CDATA[a cdata value]]></description>
    text content
  </t:entry>
</map_data>"#;
    let extracted = extract(Kind::Xml, document, limits());
    assert!(extracted.parsed);
    assert!(extracted.warnings.is_empty());
    for expected in [
        "map_data",
        "version",
        "t:entry",
        "entry",
        "name",
        "prop_tree_01",
        "reference",
        "levels/americas/props_tree.rpf",
        "description",
        "a cdata value",
        "text content",
        "text",
        "content",
    ] {
        assert!(has(&extracted, expected), "{expected} missing");
    }
    let origin = extracted
        .candidates
        .iter()
        .find(|candidate| candidate.text == "prop_tree_01")
        .map(|candidate| candidate.origin);
    assert_eq!(origin, Some(Origin::AttributeValue));
}

#[test]
fn json_walks_objects_and_arrays() {
    let document = br#"{
        "name": "prop_cone_01",
        "nested": {"path": "levels/props.rpf", "list": ["texture/grass.dds", "audio.wav"]},
        "count": 5
    }"#;
    let extracted = extract(Kind::Json, document, limits());
    assert!(extracted.parsed);
    for expected in [
        "name",
        "prop_cone_01",
        "nested",
        "path",
        "levels/props.rpf",
        "list",
        "texture/grass.dds",
        "audio.wav",
        "count",
    ] {
        assert!(has(&extracted, expected), "{expected} missing");
    }
}

#[test]
fn json_numbers_are_not_hashes_without_a_hint() {
    let document = br#"{"a": 123456789, "hash": "0x0123456789ABCDEF", "key32": 305419896}"#;
    let extracted = extract(Kind::Json, document, limits());
    let values = hash_values(&extracted);
    assert!(values.contains(&(Class::Hash64, 0x0123_4567_89AB_CDEF)));
    assert!(values.contains(&(Class::Key32, 0x1234_5678)));
    assert!(!values.contains(&(Class::Key32, 123_456_789)));
}

#[test]
fn utf16le_text_spans_chunks() {
    let text = "levels/americas/props_tree.rpf";
    let encoded: Vec<u8> = text
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    let mut scanner = Scanner::new(Kind::Text(Encoding::Utf16Le), limits());
    let mut collected = Vec::new();
    for chunk in encoded.chunks(3) {
        scanner.push(chunk);
        collected.extend(scanner.drain());
    }
    scanner.finish();
    collected.extend(scanner.drain());
    assert!(
        collected.iter().any(|candidate| candidate.text == text),
        "{collected:?}"
    );
}

#[test]
fn binary_candidates_survive_every_split_point() {
    let bytes = b"\x00\x01name/prop_tree_01.dds\x00\x02";
    for split in 1..bytes.len() - 1 {
        let mut scanner = Scanner::new(Kind::Binary, limits());
        let mut collected = Vec::new();
        scanner.push(&bytes[..split]);
        collected.extend(scanner.drain());
        scanner.push(&bytes[split..]);
        scanner.finish();
        collected.extend(scanner.drain());
        assert!(
            collected
                .iter()
                .any(|candidate| candidate.text == "name/prop_tree_01.dds"),
            "split at {split}"
        );
    }
}

#[test]
fn utf8_multibyte_survives_a_split() {
    let bytes = "prop_café.rpf".as_bytes();
    for split in 1..bytes.len() {
        let mut scanner = Scanner::new(Kind::Binary, limits());
        let mut collected = Vec::new();
        scanner.push(&bytes[..split]);
        collected.extend(scanner.drain());
        scanner.push(&bytes[split..]);
        scanner.finish();
        collected.extend(scanner.drain());
        assert!(
            collected
                .iter()
                .any(|candidate| candidate.text == "prop_café.rpf"),
            "split at {split}"
        );
    }
}

#[test]
fn hex_literals_need_a_prefix_or_a_named_field() {
    assert!(hash_literal("0x0123456789ABCDEF", None).is_some());
    assert!(hash_literal("0123456789ABCDEF", None).is_none());
    assert!(hash_literal("0123456789ABCDEF", Some("name_hash")).is_some());
    assert!(hash_literal("1234567890123456", Some("name_hash")).is_none());
    assert!(hash_literal("0x1234", None).is_none());
    assert!(
        hash_literal("0x0123456789ABCDEF", None)
            .is_some_and(|hash| hash.key == Key::Hash64(0x0123_4567_89AB_CDEF))
    );
}

#[test]
fn ini_sections_and_keys() {
    let document = b"; comment\n[props]\nmodel = prop_tree_01.ydr\nvalue=levels/props.rpf\n";
    let extracted = extract(Kind::Ini, document, limits());
    assert!(extracted.parsed);
    for expected in [
        "props",
        "model",
        "prop_tree_01.ydr",
        "value",
        "levels/props.rpf",
    ] {
        assert!(has(&extracted, expected), "{expected} missing");
    }
}

#[test]
fn delimited_fields_respect_quotes() {
    let document = b"name,path\n\"prop, one\",levels/a.rpf\n";
    let extracted = extract(Kind::Delimited(b','), document, limits());
    assert!(extracted.parsed);
    assert!(has(&extracted, "prop, one"));
    assert!(has(&extracted, "levels/a.rpf"));
    assert!(!has(&extracted, "\"prop, one\""));
}

#[test]
fn a_broken_document_is_scanned_and_reported() {
    let document = b"<root><unclosed>text/inside.rpf";
    let extracted = extract(Kind::Xml, document, limits());
    assert!(!extracted.parsed);
    assert!(!extracted.warnings.is_empty());
    assert!(has(&extracted, "text/inside.rpf"));
}

#[test]
fn detection_prefers_signatures_over_extensions() {
    assert_eq!(detect(b"{\"a\":1}", Some("xml")), Kind::Json);
    assert_eq!(detect(b"<?xml version=\"1.0\"?>", Some("json")), Kind::Xml);
    assert_eq!(detect(b"MZ\x90\x00", Some("exe")), Kind::Binary);
    assert_eq!(detect(b"hello\nworld\n", None), Kind::Text(Encoding::Utf8));
}

fn rbf0_document() -> Vec<u8> {
    fn token(code: u8, index: u16) -> Vec<u8> {
        (u16::from(code) << 12 | index).to_le_bytes().to_vec()
    }
    fn named(name: &[u8]) -> Vec<u8> {
        let mut bytes = (name.len() as u16).to_le_bytes().to_vec();
        bytes.extend_from_slice(name);
        bytes
    }
    fn text(value: &[u8]) -> Vec<u8> {
        let mut bytes = 0xFFFDu16.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(value.len() as u32).to_le_bytes());
        bytes.extend_from_slice(value);
        bytes
    }
    let mut body = token(0, 0);
    body.extend_from_slice(&named(b"map_data"));
    body.extend_from_slice(&0u32.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&text(b"levels/props.rpf"));
    body.extend_from_slice(&0xFFFFu16.to_le_bytes());
    let mut bytes = b"RBF0".to_vec();
    bytes.extend_from_slice(&0xFFFBu16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

#[test]
fn rbf0_names_and_text_values_are_extracted() {
    let extracted = extract(Kind::Rbf0, &rbf0_document(), limits());
    assert!(extracted.parsed);
    assert!(has(&extracted, "map_data"));
    assert!(has(&extracted, "levels/props.rpf"));
}

#[test]
fn the_string_limit_is_reported() {
    let document = b"<root><a x=\"levels/one.rpf\"/><b x=\"levels/two.rpf\"/></root>";
    let mut limits = limits();
    limits.max_strings = 1;
    let extracted = extract(Kind::Xml, document, limits);
    assert!(extracted.truncated);
    assert_eq!(extracted.candidates.len(), 1);
}

#[test]
fn toml_is_parsed_as_a_document() {
    let document = b"[section]\nname = \"levels/props/a.ytd\"\nhash = \"0x0123456789ABCDEF\"\n";
    let extracted = extract(Kind::Toml, document, limits());
    assert!(extracted.parsed);
    assert!(has(&extracted, "levels/props/a.ytd"));
    assert!(has(&extracted, "section"));
    assert!(
        extracted
            .hashes
            .iter()
            .any(|hash| hash.method == "hex_literal")
    );
}

#[test]
fn yaml_values_are_parsed_as_documents() {
    let document = b"textures:\n  - levels/props/a.ytd\n  - levels/props/b.ytd\n";
    let extracted = extract(Kind::Yaml, document, limits());
    assert!(extracted.parsed);
    assert!(has(&extracted, "levels/props/a.ytd"));
    assert!(has(&extracted, "textures"));
}

#[test]
fn malformed_toml_records_a_warning_and_falls_back_to_a_scan() {
    let document = b"[section\nname = \"levels/props/a.ytd\"\n";
    let extracted = extract(Kind::Toml, document, limits());
    assert!(!extracted.parsed);
    assert!(!extracted.warnings.is_empty());
    assert!(has(&extracted, "levels/props/a.ytd"));
}

#[test]
fn binary_fragments_are_counted_not_stored() {
    // Four byte ASCII runs are what a decoded resource yields; none is a name.
    let document = b"\x01Ab3F\x02x9Qz\x03McKD\x04";
    let extracted = extract(Kind::Binary, document, limits());
    assert!(extracted.candidates.is_empty());
    assert!(extracted.rejected >= 3);
}

#[test]
fn identifier_and_path_shapes_are_kept() {
    for text in [
        "gameplay@traversal@generic@jump@vault",
        "prop_tree_01",
        "levels/americas/props/a.rpf",
        "prop_café.rpf",
    ] {
        assert!(candidate_shape(text), "{text}");
    }
    for text in [
        "Ab3F", "McKD", "x9Qz", "a", "props", "PWJ@F", "3Ki41B", "醫䌀",
    ] {
        assert!(!candidate_shape(text), "{text}");
    }
}

#[test]
fn a_document_keeps_its_short_field_names() {
    let document = b"<item path=\"levels/a.rpf\"/>";
    let extracted = extract(Kind::Xml, document, limits());
    assert!(has(&extracted, "item"));
    assert!(has(&extracted, "path"));
    assert!(has(&extracted, "levels/a.rpf"));
}

#[test]
fn utf8_non_ascii_text_is_kept_when_it_looks_like_a_path() {
    let document = "prop_café.rpf".as_bytes();
    let extracted = extract(Kind::Text(Encoding::Utf8), document, limits());
    assert!(has(&extracted, "prop_café.rpf"));
}
