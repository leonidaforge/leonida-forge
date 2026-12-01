//! The extension an entry name needs, given the entry's type.
//!
//! A version 5 LUT holds stems: the text of a record reproduces its key, and the
//! extension is not part of that text. It is not free information either, because
//! the engine does not hash it. A reader recovers it from the row's type, and the
//! engine answers that question itself: its loader keeps a table of extension
//! strings indexed by type id, in three rows of spellings, and the path resolver
//! reads the first. The table below is that table, so a name resolved here and a
//! name resolved by the engine's own accessor cannot disagree.
//!
//! Measurement was tried first and is kept only where the engine has no answer.
//! Names found in the wild disagreed with the engine about several types — 15 was
//! seen as `zdr` and `zbdr`, and the engine declares `zbdr` — because a name in
//! the wild records what someone wrote, not what the loader expects.

/// The engine's extension rows, indexed by type id: 0 to 18, then 64 to 115.
const NATIVE: [[&str; 19]; 3] = [
    [
        "rpf", "zmf", "zdr", "zft", "zdd", "ztd", "zbn", "zbd", "zpd", "zbs", "zsd", "zmt", "zsc",
        "zcs", "zdatb", "zbdr", "zbdd", "zbft", "zvert",
    ],
    [
        "rpf", "imf", "idr", "ift", "idd", "itd", "ibn", "ibd", "ipd", "ibs", "isd", "imt", "isc",
        "ics", "idatb", "ibdr", "ibdd", "ibft", "ivert",
    ],
    [
        "rpf", "#mf", "#dr", "#ft", "#dd", "#td", "#bn", "#bd", "#pd", "#bs", "#sd", "#mt", "#sc",
        "#cs", "#datb", "#bdr", "#bdd", "#bft", "#vert",
    ],
];

/// The same rows for type ids 64 to 115.
const NATIVE_HIGH: [[&str; 52]; 3] = [
    [
        "mrf", "cut", "gfx", "zcd", "zld", "zpmd", "zpm", "zed", "zpt", "zmap", "ztyp", "zch",
        "zldb", "zjd", "zad", "znv", "znvs", "zpl", "znd", "zvr", "zwr", "znh", "zfd", "zas",
        "zsm", "zscript", "zascript", "zsma", "iasf", "zfc", "zlfc", "zcg", "zasd", "rdb", "zfbs",
        "zcps", "zsp", "ztsl", "zmmd", "zfid", "zmsk", "zhdat", "znmd", "zsmm", "zascd", "zrd",
        "zsmam", "zldbmt", "znmd", "zkit", "zcgc", "zcov",
    ],
    [
        "mrf", "cut", "gfx", "icd", "ild", "ipmd", "ipm", "ied", "ipt", "imap", "ityp", "ich",
        "ildb", "ijd", "iad", "inv", "invs", "ipl", "ind", "ivr", "iwr", "inh", "ifd", "ias",
        "ism", "iscript", "iascript", "isma", "iasf", "ifc", "ilfc", "icg", "iasd", "rdb", "ifbs",
        "icps", "isp", "itsl", "immd", "ifid", "imsk", "ihdat", "inmd", "ismm", "iascd", "ird",
        "ismam", "ildbmt", "inmd", "ikit", "icgc", "icov",
    ],
    [
        "mrf", "cut", "gfx", "#cd", "#ld", "#pmd", "#pm", "#ed", "#pt", "#map", "#typ", "#ch",
        "#ldb", "#jd", "#ad", "#nv", "#nvs", "#pl", "#nd", "#vr", "#wr", "#nh", "#fd", "#as",
        "#sm", "#script", "#ascript", "#sma", "iasf", "#fc", "#lfc", "#cg", "#asd", "rdb", "#fbs",
        "#cps", "#sp", "#tsl", "#mmd", "#fid", "#msk", "#hdat", "#nmd", "#smm", "#ascd", "#rd",
        "#smam", "#ldbmt", "#nmd", "#kit", "#cgc", "#cov",
    ],
];

/// The lowest type id the second block of rows covers.
const NATIVE_HIGH_START: u8 = 64;

/// The id the engine's accessor answers with no extension for, whatever the
/// table holds.
pub const NO_EXTENSION: u8 = 0xFF;

/// `type_id` in the path variant, which is the spelling a path uses.
pub fn native_extension(type_id: u8) -> Option<&'static str> {
    native(type_id, 0)
}

/// `type_id` in the table row `variant`: 0 for paths, 1 for the alternate
/// spelling, 2 for the hash spelling.
pub fn native(type_id: u8, variant: usize) -> Option<&'static str> {
    if type_id == NO_EXTENSION {
        return None;
    }
    let row = NATIVE.get(variant).zip(NATIVE_HIGH.get(variant));
    let (low, high) = row?;
    let index = usize::from(type_id);
    match low.get(index) {
        Some(extension) => Some(*extension),
        None => {
            let high_index = usize::from(type_id.checked_sub(NATIVE_HIGH_START)?);
            high.get(high_index).copied()
        }
    }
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
/// A registered type settles it from the engine's table and the payload is not
/// consulted. The engine's id for "no extension declared" has no answer, so a
/// caller holding the payload may still name what its header shows, and one that
/// does not gets `None` rather than a guess.
pub fn extension(type_id: u8, payload: &[u8]) -> Option<&'static str> {
    match native_extension(type_id) {
        Some(extension) => Some(extension),
        None if type_id == NO_EXTENSION => sniff(payload),
        None => None,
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

/// [`with_extension`] for a caller that has the type but not the payload.
///
/// Every registered type answers from the table, so this is exact for all of
/// them. The engine's id for "no extension declared" has no answer, so a name of
/// that type is left as it is rather than given a guess.
pub fn with_typed_extension(name: &str, type_id: u8) -> String {
    with_extension(name, type_id, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registered_type_settles_the_suffix_without_the_payload() {
        assert_eq!(extension(0, b""), Some("rpf"));
        assert_eq!(extension(2, b""), Some("zdr"));
        assert_eq!(extension(73, b"anything"), Some("zmap"));
    }

    /// Names in the wild wrote `zdr` for type 15 and the engine declares
    /// `zbdr`. The engine's answer wins: it is what the loader reads.
    #[test]
    fn the_engine_answer_wins_over_a_name_seen_in_the_wild() {
        assert_eq!(native_extension(15), Some("zbdr"));
        assert_eq!(native_extension(99), Some("zcps"));
        assert_eq!(native_extension(114), Some("zcgc"));
    }

    /// The three rows are the loader's three spellings of the same type.
    #[test]
    fn each_row_spells_the_same_type_its_own_way() {
        assert_eq!(native(2, 0), Some("zdr"));
        assert_eq!(native(2, 1), Some("idr"));
        assert_eq!(native(2, 2), Some("#dr"));
    }

    #[test]
    fn the_id_that_declares_no_extension_has_none_until_the_payload_says() {
        assert_eq!(native_extension(NO_EXTENSION), None);
        assert_eq!(extension(NO_EXTENSION, &crate::adat::MAGIC), Some("awc"));
        assert_eq!(extension(NO_EXTENSION, &crate::kb2::MAGIC_N), Some("bk2"));
        assert_eq!(extension(NO_EXTENSION, b"\x00\x01\x02\x03"), None);
    }

    #[test]
    fn an_id_the_engine_does_not_register_gets_nothing_even_with_a_header() {
        assert_eq!(native_extension(19), None);
        assert_eq!(extension(19, &crate::adat::MAGIC), None);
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
            "occ_regions_5_2.zmt"
        );
    }
}
