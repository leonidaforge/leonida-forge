use super::*;
use crate::rpf::names::{Class, Key, hash64, joaat};

/// A version 5 record whose text column is empty is a key the table could not
/// name, and it survives a round trip.
#[test]
fn an_empty_text_column_is_an_unresolved_key() {
    let unresolved = Key::Hash64(0x000C_6F4F_u64);
    let table = Lut::stems(Class::Hash64, [(unresolved, String::new())]).unwrap();
    let text = table.to_text();
    assert!(text.starts_with("# leonida-forge-lut: 5\n"), "{text}");
    // The tab stays, so the line has a text column and it is empty.
    assert!(
        text.contains(&format!("{}\t\n", unresolved.canonical())),
        "{text}"
    );
    let parsed = Lut::parse(text.as_bytes()).unwrap();
    assert!(parsed.strings().is_empty());
    assert_eq!(parsed.unnamed(), [unresolved].as_slice());
    assert_eq!(parsed.keys(), 1);
    assert_eq!(parsed.keys_with_text(), 0);
}

/// A key that gains a name keeps only the name: the empty record is dropped
/// rather than left beside it.
#[test]
fn a_name_replaces_the_empty_record_of_its_key() {
    let key = Key::Hash64(hash64(b"levels/props/a"));
    let table = Lut::stems(
        Class::Hash64,
        [(key, String::new()), (key, "levels/props/a".to_string())],
    )
    .unwrap();
    assert!(table.unnamed().is_empty());
    assert_eq!(table.strings().len(), 1);
    assert_eq!(table.keys(), 1);
    let text = table.to_text();
    assert!(!text.contains("\t\n"), "{text}");
}

/// A key keeps its text and never gains an empty record beside it, whatever
/// order the two arrive in.
#[test]
fn a_named_key_is_not_also_written_as_unresolved() {
    let key = Key::Key32(joaat(b"levels/props/a"));
    for order in [[true, false], [false, true]] {
        let records: Vec<(Key, String)> = order
            .into_iter()
            .map(|named| {
                let text = if named {
                    "levels/props/a".to_string()
                } else {
                    String::new()
                };
                (key, text)
            })
            .collect();
        let table = Lut::stems(Class::Key32, records).unwrap();
        assert_eq!(table.strings().len(), 1, "{order:?}");
        assert!(table.unnamed().is_empty(), "{order:?}");
        assert_eq!(table.keys(), 1, "{order:?}");
        let text = table.to_text();
        assert!(text.contains("\tlevels/props/a\n"), "{order:?}: {text}");
        assert!(!text.contains("\t\n"), "{order:?}: {text}");
    }
}

/// A table's file name states its hash function, and two functions never share
/// a file.
#[test]
fn every_namespace_has_its_own_algorithm_name() {
    let names: Vec<&str> = Class::ALL.iter().map(|class| class.lut_file()).collect();
    assert_eq!(
        names,
        [
            "murmur3-x64-128.lut",
            "joaat.lut",
            "joaat-case-sensitive.lut"
        ]
    );
    let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len());
    for name in names {
        assert!(!name.starts_with("rpf9-"), "{name}");
    }
}

/// A metadata identifier is written and validated in its own namespace, and the
/// folded path hash of the same text is a different key in a different file.
#[test]
fn a_metadata_identifier_is_validated_without_folding() {
    let written = crate::schema::identifier_hash(b"Position");
    let folded = joaat(b"Position");
    assert_ne!(written, folded);
    let table = Lut::stems(
        Class::Metadata32,
        [
            (Key::Metadata32(written), "Position".to_string()),
            (Key::Metadata32(folded), "Position".to_string()),
        ],
    )
    .unwrap();
    assert_eq!(table.strings().len(), 1, "the folded value is not a match");
    assert_eq!(table.strings()[0].hash, Key::Metadata32(written));
}
