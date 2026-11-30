//! Hashes read out of a decoded resource through its own parser.
//!
//! A payload that decodes is not a bag of bytes any more. Its identifier
//! table, its texture dictionary or its drawable holds values at positions the
//! format defines, and those are read here instead of being guessed from
//! printable runs or from arbitrary four-byte words.
//!
//! Only established positions are read. `formats/metadata/identifiers.md`
//! records which positions are names (IDENT-D03) and which are not
//! (IDENT-D04); the pool hashes and the structure and enumeration `+0x04`
//! words are deliberately absent, because a value being 32 bits wide does not
//! make it a name.
//!
//! Nothing here re-parses a format. The decoders under `lforge_rage9` do the
//! parsing and this module only walks what they return.

use std::io::Cursor;

use lforge_core::metadata::{self, Document};
use lforge_rage9::rpf::metadata::ChunkTable;
use lforge_rage9::rpf::resource::{self, PageSplit};
use lforge_rage9::schema::inventory::{Category, Inventory};

use super::store::NewHash;

/// What one decoded payload contributed.
#[derive(Debug, Default)]
pub struct Found {
    pub hashes: Vec<NewHash>,
    /// The format the decoders recognised, when they recognised one.
    pub format: Option<&'static str>,
    /// A recognised format this module cannot read values from yet.
    pub reason: Option<String>,
}

/// The method name recorded for every hash this module produces.
const METHOD: &str = "metadata_identifier";

/// Reads the established identifier positions of a decoded payload.
///
/// `chunks` is the row's chunk table, needed only to split a 0DRP payload that
/// keeps its graphics pages apart. `limit` bounds the work: a payload larger
/// than the caller's structured limit is not decoded here, and the caller
/// records why.
pub fn hashes(document: &[u8], chunks: Option<&ChunkTable>) -> Found {
    if document.is_empty() {
        return Found::default();
    }
    let split = page_split(document, chunks);
    let decoded = match metadata::decode_with_split(document, split) {
        Ok(decoded) => decoded,
        Err(err) => {
            if is_recognised(document) {
                return Found {
                    format: format_of(document),
                    reason: Some(err.to_string()),
                    hashes: Vec::new(),
                };
            }
            return Found::default();
        }
    };
    match &decoded {
        Document::Pso(inner) => Found {
            format: Some("psin"),
            hashes: identifiers(&inner.structures, &inner.enums),
            reason: None,
        },
        Document::Odrp(inner) => Found {
            format: Some("0drp"),
            hashes: identifiers(&inner.structures, &inner.enums),
            reason: None,
        },
        // An RBF0 document is a name table with text, not a table of hashes.
        Document::Rbf0(_) => Found {
            format: Some("rbf0"),
            hashes: Vec::new(),
            reason: None,
        },
        // The PMAP family carries page maps, not identifiers.
        Document::Pmap(_) => Found {
            format: Some("pmap"),
            hashes: Vec::new(),
            reason: None,
        },
    }
}

/// Splits a 0DRP payload whose page map says it keeps graphics pages apart.
///
/// The same call the `archive inspect` and `debug names metadata` paths make,
/// so a payload that decodes there decodes here.
fn page_split(document: &[u8], chunks: Option<&ChunkTable>) -> Option<PageSplit> {
    let chunks = chunks?;
    if !document.starts_with(b"0DRP") {
        return None;
    }
    let mut cursor = Cursor::new(document);
    resource::page_split(
        &mut cursor,
        document.len() as u64,
        chunks,
        lforge_rage9::rpf::RESOURCE_SYSTEM_LIMIT,
    )
    .ok()
}

fn is_recognised(document: &[u8]) -> bool {
    format_of(document).is_some()
}

/// The format whose signature these leading bytes carry, if any. The caller
/// uses it to say why a payload's structures were not read.
pub fn recognised(prefix: &[u8]) -> Option<&'static str> {
    format_of(prefix)
}

fn format_of(document: &[u8]) -> Option<&'static str> {
    if lforge_rage9::psin::is_psin(document) {
        Some("psin")
    } else if lforge_rage9::rbf0::is_rbf0(document) {
        Some("rbf0")
    } else if lforge_rage9::odrp::is_odrp(document) {
        Some("0drp")
    } else {
        None
    }
}

/// The identifier table of one decoded metadata document.
///
/// The inventory decides what is a name: it records the positions the decoder
/// establishes and nothing else, so this walk inherits that decision instead of
/// repeating it.
fn identifiers(
    structures: &[lforge_rage9::psin::pso::Structure],
    enums: &[lforge_rage9::psin::pso::Enumeration],
) -> Vec<NewHash> {
    let mut inventory = Inventory::new();
    inventory.collect(structures, enums, None);
    let mut found = Vec::new();
    for identifier in inventory.identifiers() {
        let Some((category, confidence)) = classify(&identifier.categories) else {
            continue;
        };
        found.push(NewHash::metadata(
            identifier.hash,
            METHOD,
            category.name(),
            confidence,
        ));
    }
    found.sort_by_key(|hash| hash.value);
    found
}

/// The position and the evidence for one identifier, from the categories it
/// was seen in.
///
/// A document that uses a hash as a field name and as a reference is recorded
/// as the name, because a definition outranks a pointer to one.
fn classify(
    categories: &std::collections::BTreeMap<Category, u64>,
) -> Option<(Category, &'static str)> {
    let seen = |definition: bool| {
        Category::ALL.into_iter().find(|category| {
            category.is_definition() == definition && categories.contains_key(category)
        })
    };
    match seen(true) {
        Some(category) => Some((category, "stored")),
        None => seen(false).map(|category| (category, "reference")),
    }
}

#[cfg(test)]
mod tests;
