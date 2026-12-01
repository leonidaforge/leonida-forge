//! The suffix an entry name needs, given the entry's type.
//!
//! A version 5 LUT holds stems: the text of a record reproduces its key, and the
//! extension is not part of that text. It is not free information either, because
//! the engine does not hash it. A reader recovers it from the entry's type, and
//! for a type that carries more than one kind of resource, from the payload.
//!
//! The table below is measured, not assumed: each pair was the dominant suffix
//! of the names that resolved keys of that type in the installation run. A type
//! absent from it had no suffix that dominated, and stays unresolved rather than
//! guessed.

/// Suffixes one type needs, ordered so the first is the commoner one.
///
/// Only types whose names agreed on one suffix are listed. `#`-prefixed entries
/// are the engine's resource kinds; the others are ordinary extensions.
const SUFFIXES: &[(u8, &[&str])] = &[
    (0, &["rpf"]),
    (2, &["#dr"]),
    (3, &["#ft"]),
    (4, &["#dd"]),
    (5, &["#td"]),
    (6, &["#bn"]),
    (11, &["#mt"]),
    (15, &["#dr", "#bdr"]),
    (16, &["#dd"]),
    (17, &["#ft"]),
    (64, &["mrf"]),
    (67, &["#cd"]),
    (70, &["#pm"]),
    (72, &["#pt"]),
    (73, &["#map"]),
    (74, &["#typ"]),
    (78, &["#ad"]),
    (86, &["#fd"]),
    (87, &["#as"]),
    (88, &["#sm"]),
    (89, &["#script"]),
    (93, &["#fc"]),
    (94, &["#dr", "#lfc"]),
    (95, &["#cg"]),
    (99, &["#cg", "#ft"]),
    (101, &["#cg"]),
    (102, &["#mmd"]),
    (103, &["#fid"]),
    (104, &["#msk"]),
    (105, &["#hdat"]),
    (108, &["#ascd"]),
    (110, &["rpf"]),
    (111, &["#ldbmt"]),
    (113, &["#kit"]),
    (114, &["#cg"]),
    (115, &["#cov"]),
    (255, &["awc", "bk2", "meta", "xml", "txt"]),
];

/// The suffixes `type_id` was seen with, most common first. Empty when the type
/// was not measured or its names agreed on nothing.
pub fn suffixes(type_id: u8) -> &'static [&'static str] {
    SUFFIXES
        .iter()
        .find(|(id, _)| *id == type_id)
        .map(|(_, suffixes)| *suffixes)
        .unwrap_or(&[])
}

/// The suffix `payload` announces, when its header says so.
///
/// Only formats whose magic is established in this crate are recognised. A
/// header that is none of them says nothing about the extension.
fn sniff(payload: &[u8]) -> Option<&'static str> {
    let magic = payload.get(..4)?;
    match magic {
        m if m == crate::adat::MAGIC => Some("awc"),
        m if m == crate::kb2::MAGIC_J || m == crate::kb2::MAGIC_N => Some("bk2"),
        m if m == crate::rpf::MAGIC => Some("rpf"),
        _ => None,
    }
}

/// The suffix to append to a name found for an entry of `type_id`.
///
/// A type with one suffix settles it. A type with several needs the payload, and
/// yields `None` when its header is not one this crate recognises, so a caller
/// shows the name without an extension instead of inventing one.
pub fn extension(type_id: u8, payload: &[u8]) -> Option<&'static str> {
    match suffixes(type_id) {
        [] => None,
        [only] => Some(only),
        _ => sniff(payload),
    }
}

/// `name` with the extension its entry type establishes, if any.
///
/// A name that already carries an extension is returned unchanged: the engine
/// hashed it as written, so appending another would name a different resource.
pub fn with_extension(name: &str, type_id: u8, payload: &[u8]) -> String {
    if name.contains('.') {
        return name.to_string();
    }
    match extension(type_id, payload) {
        Some(suffix) => format!("{name}.{suffix}"),
        None => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_with_one_suffix_settles_it_without_the_payload() {
        assert_eq!(extension(2, b""), Some("#dr"));
        assert_eq!(extension(73, b"anything"), Some("#map"));
    }

    #[test]
    fn a_type_with_several_needs_a_header_it_recognises() {
        assert_eq!(suffixes(255), ["awc", "bk2", "meta", "xml", "txt"]);
        assert_eq!(extension(255, &crate::adat::MAGIC), Some("awc"));
        assert_eq!(extension(255, &crate::kb2::MAGIC_N), Some("bk2"));
        assert_eq!(extension(255, b"\x00\x01\x02\x03"), None);
    }

    #[test]
    fn a_type_that_was_not_measured_stays_unresolved() {
        assert!(suffixes(1).is_empty());
        assert_eq!(extension(1, &crate::adat::MAGIC), None);
    }

    #[test]
    fn a_name_that_is_already_whole_is_not_extended_twice() {
        assert_eq!(
            with_extension("puzzbwpp_phone_aim.awc", 255, b""),
            "puzzbwpp_phone_aim.awc"
        );
        assert_eq!(
            with_extension("levels/props/a", 0, b""),
            "levels/props/a.rpf"
        );
        assert_eq!(
            with_extension("occ_regions_5_2", 11, b""),
            "occ_regions_5_2.#mt"
        );
    }
}
