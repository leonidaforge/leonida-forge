use super::*;
use crate::rpf::names::index::HashIndex;

const CONTENT: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
    "<CDataFileMgr__ContentDef>\n",
    "    <includedChangesets>\n",
    "        <Item platform=\"ps5\" subplatform=\"original\">\n",
    "            <loadPath>$(root)/include/ps5_corebvh_rpfs.meta</loadPath>\n",
    "        </Item>\n",
    "        <Item platform=\"xbsx\">\n",
    "            <loadPath>$(root)/include/xbsx_corebvh_rpfs.meta</loadPath>\n",
    "        </Item>\n",
    "    </includedChangesets>\n",
    "</CDataFileMgr__ContentDef>\n"
);

const SETUP: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
    "<SSetupData>\n",
    "    <deviceName>bvhpack</deviceName>\n",
    "    <datFile>content.xml</datFile>\n",
    "    <nameHash>bvhpack</nameHash>\n",
    "    <type>EXTRACONTENT_LEVEL_PACK</type>\n",
    "</SSetupData>\n"
);

#[test]
fn extract_accepts_a_bom_and_leading_space() {
    assert!(is_xml(b"\xEF\xBB\xBF<?xml version=\"1.0\"?>"));
    assert!(is_xml(b" \r\n\t<root/>"));
    assert!(!is_xml(b"PSIN"));
    assert!(!is_xml(b""));
}

#[test]
fn extracts_the_content_changesets_with_context() {
    let references = extract_references(CONTENT.as_bytes(), 100).expect("parses");
    assert_eq!(references.len(), 2);
    assert_eq!(references[0].text, "$(root)/include/ps5_corebvh_rpfs.meta");
    assert_eq!(
        references[0].element,
        "CDataFileMgr__ContentDef/includedChangesets/Item/loadPath"
    );
    assert_eq!(references[0].attribute, None);
    assert_eq!(references[0].platform.as_deref(), Some("ps5/original"));
    assert_eq!(references[1].platform.as_deref(), Some("xbsx"));
}

#[test]
fn extracts_only_path_shaped_values() {
    let references = extract_references(SETUP.as_bytes(), 100).expect("parses");
    assert_eq!(references.len(), 1);
    assert_eq!(references[0].text, "content.xml");
    assert_eq!(references[0].element, "SSetupData/datFile");
}

#[test]
fn extracts_attribute_values() {
    let document = "<root><Item path=\"levels/a/b.rpf\" note=\"not a path\"/></root>";
    let references = extract_references(document.as_bytes(), 100).expect("parses");
    assert_eq!(references.len(), 1);
    assert_eq!(references[0].text, "levels/a/b.rpf");
    assert_eq!(references[0].attribute.as_deref(), Some("path"));
    assert_eq!(references[0].element, "root/Item");
}

#[test]
fn rejects_documents_that_do_not_parse() {
    assert!(extract_references(b"<root><unclosed></root>", 10).is_err());
    assert!(extract_references(b"\xFF\xFE\x00", 10).is_err());
    // A DTD is not expanded, so the document is refused rather than parsed
    // partially.
    assert!(extract_references(b"<!DOCTYPE r [<!ENTITY a 'b'>]><r>&a;</r>", 10).is_err());
}

#[test]
fn reports_a_repeated_value_once_per_field_and_keeps_distinct_fields() {
    let document = concat!(
        "<root>",
        "<Item><p>a/b.rpf</p><p>a/b.rpf</p></Item>",
        "<Item><p>a/b.rpf</p></Item>",
        "<Item path=\"a/b.rpf\"/>",
        "</root>"
    );
    let references = extract_references(document.as_bytes(), 100).expect("parses");
    // One record for the element chain and one for the attribute: a repeat at
    // the same chain adds nothing, a different field is kept.
    assert_eq!(references.len(), 2);
    assert_eq!(references[0].element, "root/Item/p");
    assert_eq!(references[0].attribute, None);
    assert_eq!(references[1].element, "root/Item");
    assert_eq!(references[1].attribute.as_deref(), Some("path"));
}

#[test]
fn rejects_numeric_and_extensionless_values() {
    for value in [
        "1.000000",
        "500000",
        "0f",
        "1.0e5",
        "corebvhpack_rpfs",
        "EXTRACONTENT_LEVEL_PACK",
        "ps5",
        "nightLighting.g",
        "sky.r",
        "",
    ] {
        assert!(!looks_like_reference(value), "{value}");
    }
    for value in ["content.xml", "levels/a/b.rpf", "a/b.META", "x_bvh.rpf"] {
        assert!(looks_like_reference(value), "{value}");
    }
}

#[test]
fn stops_at_the_reference_limit() {
    let references = extract_references(CONTENT.as_bytes(), 1).expect("parses");
    assert_eq!(references.len(), 1);
}

#[test]
fn variants_expand_the_root_placeholder_and_a_device_prefix() {
    let expanded = variants("$(root)/include/ps5_corebvh_rpfs.meta");
    assert_eq!(
        expanded,
        vec![
            ReferenceVariant {
                text: "$(root)/include/ps5_corebvh_rpfs.meta".to_string(),
                expansion: Expansion::AsWritten,
            },
            ReferenceVariant {
                text: "include/ps5_corebvh_rpfs.meta".to_string(),
                expansion: Expansion::RootExpanded,
            },
        ]
    );

    let expanded = variants("bvhpack:/include/ps5_corebvh_rpfs.meta");
    assert_eq!(expanded.len(), 2);
    assert_eq!(expanded[1].text, "include/ps5_corebvh_rpfs.meta");
    assert_eq!(expanded[1].expansion, Expansion::DeviceStripped);

    let expanded = variants("$(root)\\bvhpack:/include/a.meta");
    assert_eq!(expanded.len(), 3);
    assert_eq!(expanded[1].text, "bvhpack:/include/a.meta");
    assert_eq!(expanded[2].text, "include/a.meta");
    assert_eq!(expanded[2].expansion, Expansion::RootExpandedDeviceStripped);
}

#[test]
fn variants_keep_a_drive_letter_and_deduplicate() {
    assert_eq!(variants("C:/game/a.rpf").len(), 1);
    assert_eq!(variants("include/a.rpf").len(), 1);
    assert_eq!(variants("$(root)/a.rpf"), variants("$(root)/a.rpf"));
    assert_eq!(variants("  include/a.rpf  ")[0].text, "include/a.rpf");
}

fn types_with_meta() -> Types {
    let mut types = Types::default();
    types.insert_extension(b"meta", crate::rpf::names::NO_TYPE);
    types
}

#[test]
fn matches_the_documented_meta_path() {
    let types = types_with_meta();
    let mut index = HashIndex::default();
    index.insert_row(0, 1283, Some(255), None, Some(0x930D_A6A9));
    let outcomes = outcomes(&types, "$(root)/include/ps5_corebvh_rpfs.meta", &index);
    let matched: Vec<&Outcome> = outcomes
        .iter()
        .filter(|outcome| !outcome.rows.is_empty())
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].variant.expansion, Expansion::RootExpanded);
    assert_eq!(
        matched[0].key.address(),
        Some((Key::Key32(0x930D_A6A9), 255))
    );
    assert_eq!(matched[0].rows[0].row, 1283);
}

#[test]
fn matches_a_type_zero_rpf_by_its_stem() {
    let types = Types::default();
    let mut index = HashIndex::default();
    index.insert_row(0, 7, Some(0), Some(hash64(b"alpha/beta/gamma")), None);

    let found = outcomes(&types, "ALPHA\\BETA\\GAMMA.rpf", &index);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].rows.len(), 1);
    assert_eq!(found[0].rows[0].row, 7);

    // The hash folds ASCII case, but the extension test is case sensitive, so
    // `.RPF` is not the declared `rpf` mapping.
    let upper = outcomes(&types, "alpha/beta/gamma.RPF", &index);
    assert_eq!(
        upper[0].key,
        ReferenceKey::UnsupportedExtension(b"RPF".to_vec())
    );

    let stem_only = outcomes(&types, "alpha/beta/gamma", &index);
    assert!(stem_only[0].rows.is_empty());
}

#[test]
fn reports_every_row_of_a_collision() {
    let types = Types::default();
    let mut index = HashIndex::default();
    index.insert_row(0, 12, Some(0), Some(hash64(b"levels/a")), None);
    index.insert_row(1, 99, Some(0), Some(hash64(b"levels/a")), None);
    let outcomes = outcomes(&types, "levels/a.rpf", &index);
    assert_eq!(outcomes[0].rows.len(), 2);
    assert_eq!(outcomes[0].rows[0].archive, 0);
    assert_eq!(outcomes[0].rows[1].archive, 1);
}

#[test]
fn keeps_type_classes_apart() {
    let types = types_with_meta();
    let mut index = HashIndex::default();
    // The same numeric value stored as a 64-bit hash must not satisfy a
    // 32-bit reference, and the type must match as well.
    index.insert_row(0, 1, Some(0), Some(u64::from(0x930D_A6A9u32)), None);
    let outcomes = outcomes(&types, "include/ps5_corebvh_rpfs.meta", &index);
    assert!(outcomes[0].rows.is_empty());
}

#[test]
fn an_undeclared_extension_reports_why() {
    let types = Types::default();
    let index = HashIndex::default();
    let outcomes = outcomes(&types, "include/a.meta", &index);
    assert_eq!(
        outcomes[0].key,
        ReferenceKey::UnsupportedExtension(b"meta".to_vec())
    );
    assert_eq!(
        outcomes[0].key.reason().as_deref(),
        Some("extension 'meta' is not declared")
    );
}

#[test]
fn hash_helper_matches_the_published_vectors() {
    assert_eq!(hashes("hello").1, 0xCBD8_A7B3_41BD_9B02);
    assert_eq!(hashes("alpha/beta").0, 0x7543_8640);
    assert_eq!(split_extension("a/b.rpf"), Some(("a/b", "rpf")));
    assert_eq!(split_extension("no-extension"), None);
}

fn types_with_fallback() -> Types {
    let mut types = Types::default();
    types.set_no_type_fallback(true);
    types
}

#[test]
fn an_unknown_extension_falls_back_to_the_no_type_key() {
    let types = types_with_fallback();
    let found = outcomes(&types, "include/a.meta", &HashIndex::default());
    assert_eq!(
        found[0].key.address(),
        Some((Key::Key32(joaat(b"include/a.meta")), 255))
    );
    assert!(uses_no_type_fallback(&types, "include/a.meta"));

    // The same input without the fallback stays refused rather than guessed.
    let strict = Types::default();
    let refused = outcomes(&strict, "include/a.meta", &HashIndex::default());
    assert_eq!(
        refused[0].key,
        ReferenceKey::UnsupportedExtension(b"meta".to_vec())
    );
    assert!(!uses_no_type_fallback(&strict, "include/a.meta"));
}

#[test]
fn the_fallback_is_case_sensitive_like_the_extension_test() {
    let types = types_with_fallback();
    // `.XML` selects no declared type, so the whole text is hashed.
    let found = outcomes(&types, "config/A.XML", &HashIndex::default());
    assert_eq!(
        found[0].key.address(),
        Some((Key::Key32(joaat(b"config/A.XML")), 255))
    );
    assert!(uses_no_type_fallback(&types, "config/A.XML"));
}

#[test]
fn a_registered_extension_wins_over_the_fallback() {
    let types = types_with_fallback();
    let mut index = HashIndex::default();
    index.insert_row(0, 7, Some(0), Some(hash64(b"alpha/beta")), None);
    let found = outcomes(&types, "alpha/beta.rpf", &index);
    assert_eq!(
        found[0].key.address(),
        Some((Key::Hash64(hash64(b"alpha/beta")), 0))
    );
    assert_eq!(found[0].rows.len(), 1);
    assert!(!uses_no_type_fallback(&types, "alpha/beta.rpf"));
}

#[test]
fn a_registered_extension_of_unknown_class_is_not_guessed() {
    let mut types = types_with_fallback();
    types.insert_extension(b"zdr", 2);
    let found = outcomes(&types, "props/crate.zdr", &HashIndex::default());
    assert_eq!(found[0].key, ReferenceKey::UnknownClass(2));
    assert!(!uses_no_type_fallback(&types, "props/crate.zdr"));
}

#[test]
fn an_extensionless_path_falls_back_to_the_whole_text() {
    let types = types_with_fallback();
    let found = outcomes(&types, "include/notes", &HashIndex::default());
    assert_eq!(
        found[0].key.address(),
        Some((Key::Key32(joaat(b"include/notes")), 255))
    );
    assert!(uses_no_type_fallback(&types, "include/notes"));
}
