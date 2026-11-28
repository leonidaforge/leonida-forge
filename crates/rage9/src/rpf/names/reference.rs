//! File references found in structured game data, and the entry keys they
//! address.
//!
//! A reference is read from a parsed document, never from a byte scan. The
//! extractor keeps every value that has the shape of a file path, together
//! with the element chain it came from and the platform attributes of its
//! nearest ancestor, so a match can be traced back to the field the game
//! wrote.
//!
//! The shared part of this module is provider-neutral: [`Reference`] describes
//! a value and where it was written, [`variants`], [`key_of`] and [`outcomes`]
//! apply the resolver. Only [`is_xml`] and [`extract_references`] belong to one
//! document format. A second provider produces [`Reference`] values the same
//! way and reuses the rest unchanged.
//!
//! A reference is tested the way the engine addresses a row: the documented
//! resolver is applied to the text, with an empty mount prefix, and the
//! resulting key and type ID select rows. Which names are plausible is decided
//! by their extension mapping; this module never guesses a type and never
//! assumes an unregistered extension is the engine's no-type case unless the
//! caller enabled that fallback on [`Types`].

use std::collections::HashSet;

use super::index::{HashIndex, Occurrence};
use super::{Candidate, Key, MountPrefix, Types, Unresolved, hash64, joaat};

/// Longest accepted reference. Longer values are not file paths in the
/// observed data and are dropped rather than truncated.
pub const MAX_REFERENCE_LEN: usize = 512;

/// One textual reference and where it was written.
///
/// Values are returned in document order and truncated at the caller's limit.
/// An identical value at the same element chain and attribute is reported once
/// per document: it says nothing new about where the reference is written.
/// Values that differ in text, element chain or attribute are separate records,
/// so two archives or two fields that spell the same path stay distinct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// The value as written.
    pub text: String,
    /// Element names from the document root to the element that holds the
    /// value, joined with `/`.
    pub element: String,
    /// The attribute name when the value is an attribute, `None` for text.
    pub attribute: Option<String>,
    /// `platform` and `subplatform` of the nearest ancestor that has either,
    /// joined with `/`. `None` when the document states no platform.
    pub platform: Option<String>,
}

/// Whether `bytes` starts like an XML document: an optional UTF-8 BOM, then
/// optional whitespace, then `<`.
///
/// Only UTF-8 is recognized. A UTF-16 document does not match and is reported
/// by the caller as not XML; no transcoding is attempted.
pub fn is_xml(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        match byte {
            b' ' | b'\t' | b'\r' | b'\n' => index += 1,
            b'<' => return true,
            _ => return false,
        }
    }
    false
}

/// Extracts the references of one XML document, in document order.
///
/// A document with a DTD is refused: `roxmltree` does not expand one by
/// default, and a refused document is reported as an error by the caller
/// rather than parsed partially.
pub fn extract_references(bytes: &[u8], max: usize) -> Result<Vec<Reference>, String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|err| format!("not UTF-8 text: {err}"))?;
    let document =
        roxmltree::Document::parse(text).map_err(|err| format!("XML does not parse: {err}"))?;
    let mut seen: HashSet<(String, String, Option<String>)> = HashSet::new();
    let mut out = Vec::new();
    for node in document.descendants() {
        if out.len() >= max {
            break;
        }
        match node.node_type() {
            roxmltree::NodeType::Element => {
                for attribute in node.attributes() {
                    let value = attribute.value().trim();
                    if !looks_like_reference(value) {
                        continue;
                    }
                    let unique = (
                        value.to_string(),
                        element_path(node),
                        Some(attribute.name().to_string()),
                    );
                    if seen.insert(unique.clone()) {
                        out.push(Reference {
                            text: unique.0,
                            element: unique.1,
                            attribute: unique.2,
                            platform: platform_of(node),
                        });
                    }
                }
            }
            roxmltree::NodeType::Text => {
                let value = node.text().unwrap_or_default().trim();
                if !looks_like_reference(value) {
                    continue;
                }
                let Some(parent) = node.parent_element() else {
                    continue;
                };
                let unique = (value.to_string(), element_path(parent), None);
                if seen.insert(unique.clone()) {
                    out.push(Reference {
                        text: unique.0,
                        element: unique.1,
                        attribute: unique.2,
                        platform: platform_of(parent),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Whether a value has the shape of a relative file reference: no whitespace,
/// a path-character alphabet, a final extension of 2 to 8 alphanumerics that
/// starts with a letter, and a stem that contains a letter.
///
/// Single-letter endings are excluded on purpose: values such as `sky.g` are
/// component names in the documents this reads, not files. A value with a
/// space is not one path and is dropped rather than split.
///
/// This is a shape test, not a validity test. A value that passes still has to
/// resolve through the engine's resolver to address a row.
pub fn looks_like_reference(value: &str) -> bool {
    let len = value.len();
    if !(4..=MAX_REFERENCE_LEN).contains(&len) {
        return false;
    }
    if !value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'_' | b'.'
                    | b'/'
                    | b'\\'
                    | b'$'
                    | b'('
                    | b')'
                    | b'{'
                    | b'}'
                    | b':'
                    | b'-'
                    | b'+'
                    | b'@'
                    | b'#'
                    | b'~'
                    | b'%'
                    | b'!'
                    | b'\''
                    | b','
            )
    }) {
        return false;
    }
    let name = value.rsplit(['/', '\\']).next().unwrap_or(value);
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    // A number with a dot, such as `1.000000`, is not a file name: the stem
    // has no letter and the extension does not start with one.
    !stem.is_empty()
        && stem.bytes().any(|byte| byte.is_ascii_alphabetic())
        && (2..=8).contains(&extension.len())
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && extension
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic())
}

fn element_path(node: roxmltree::Node) -> String {
    let mut names: Vec<&str> = node
        .ancestors()
        .filter(|ancestor| ancestor.is_element())
        .map(|ancestor| ancestor.tag_name().name())
        .collect();
    names.reverse();
    names.join("/")
}

fn platform_of(node: roxmltree::Node) -> Option<String> {
    for ancestor in node.ancestors().filter(|ancestor| ancestor.is_element()) {
        let platform = ancestor.attribute("platform");
        let subplatform = ancestor.attribute("subplatform");
        match (platform, subplatform) {
            (None, None) => continue,
            (Some(platform), None) => return Some(platform.to_string()),
            (None, Some(subplatform)) => return Some(subplatform.to_string()),
            (Some(platform), Some(subplatform)) => {
                return Some(format!("{platform}/{subplatform}"));
            }
        }
    }
    None
}

/// How a variant was obtained from the reference as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Expansion {
    AsWritten,
    /// A leading `$(name)` or `${name}` placeholder and its separators removed.
    RootExpanded,
    /// A leading `name:` device or scheme prefix and its separators removed.
    DeviceStripped,
    /// Both, in that order.
    RootExpandedDeviceStripped,
}

impl Expansion {
    pub fn text(self) -> &'static str {
        match self {
            Expansion::AsWritten => "as_written",
            Expansion::RootExpanded => "root_expanded",
            Expansion::DeviceStripped => "device_stripped",
            Expansion::RootExpandedDeviceStripped => "root_expanded_device_stripped",
        }
    }
}

/// One bounded spelling of a reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceVariant {
    pub text: String,
    pub expansion: Expansion,
}

/// The bounded variants of one reference, in a fixed order.
///
/// Only the two transformations the observed data needs are applied: removing
/// a leading `$(...)`/`${...}` placeholder, and removing a leading `name:`
/// prefix that is followed by a separator. Case and separator style are left
/// to the hash, which folds them. Nothing is prepended.
pub fn variants(reference: &str) -> Vec<ReferenceVariant> {
    let mut out = Vec::new();
    let written = trim(reference);
    push_variant(&mut out, written, Expansion::AsWritten);
    if let Some(rootless) = strip_root(written) {
        push_variant(&mut out, rootless, Expansion::RootExpanded);
        if let Some(device) = strip_device(rootless) {
            push_variant(&mut out, device, Expansion::RootExpandedDeviceStripped);
        }
    }
    if let Some(device) = strip_device(written) {
        push_variant(&mut out, device, Expansion::DeviceStripped);
    }
    out
}

fn trim(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\r', '\n'])
}

fn push_variant(out: &mut Vec<ReferenceVariant>, text: &str, expansion: Expansion) {
    let text = trim(text);
    if text.is_empty() || out.iter().any(|variant| variant.text == text) {
        return;
    }
    out.push(ReferenceVariant {
        text: text.to_string(),
        expansion,
    });
}

/// Removes a leading `$(name)` or `${name}` placeholder. Returns `None` when
/// the text does not start with one.
fn strip_root(text: &str) -> Option<&str> {
    let rest = text
        .strip_prefix("$(")
        .and_then(|rest| rest.split_once(')'))
        .or_else(|| {
            text.strip_prefix("${")
                .and_then(|rest| rest.split_once('}'))
        })
        .map(|(_, rest)| rest)?;
    Some(rest.trim_start_matches(['/', '\\']))
}

/// Removes a leading `name:` prefix that is followed by a separator. A single
/// character before the colon is refused so a drive letter is never treated as
/// a device name.
fn strip_device(text: &str) -> Option<&str> {
    let (name, rest) = text.split_once(':')?;
    if name.len() < 2
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return None;
    }
    if !rest.starts_with(['/', '\\']) {
        return None;
    }
    Some(rest.trim_start_matches(['/', '\\']))
}

/// What the engine's resolver makes of one reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceKey {
    /// The key and type the resolver computes, and the bytes it hashed.
    Address {
        key: Key,
        type_id: u8,
        hashed: Vec<u8>,
    },
    /// The extension maps to no type the caller declared.
    UnsupportedExtension(Vec<u8>),
    /// The reference does not start with the mount prefix.
    OutsidePrefix,
    /// The reference contains a NUL byte.
    Nul,
    /// The extension's type ID is declared but its class is not.
    UnknownClass(u8),
}

impl ReferenceKey {
    pub fn address(&self) -> Option<(Key, u8)> {
        match self {
            ReferenceKey::Address { key, type_id, .. } => Some((*key, *type_id)),
            _ => None,
        }
    }

    /// A short reason for a reference that addresses no key.
    pub fn reason(&self) -> Option<String> {
        match self {
            ReferenceKey::Address { .. } => None,
            ReferenceKey::UnsupportedExtension(extension) => Some(format!(
                "extension '{}' is not declared",
                String::from_utf8_lossy(extension)
            )),
            ReferenceKey::OutsidePrefix => Some("outside the mount prefix".to_string()),
            ReferenceKey::Nul => Some("contains a NUL byte".to_string()),
            ReferenceKey::UnknownClass(type_id) => {
                Some(format!("type {type_id} has no declared class"))
            }
        }
    }
}

/// The key and type the engine's resolver computes for `reference`, with an
/// empty mount prefix, which makes the whole text archive-relative.
pub fn key_of(types: &Types, reference: &str) -> ReferenceKey {
    match types.resolve(&MountPrefix::EMPTY, &Candidate::Path(reference.as_bytes())) {
        Ok(address) => ReferenceKey::Address {
            key: address.key,
            type_id: address.type_id,
            hashed: address.stem,
        },
        Err(Unresolved::UnknownExtension(extension)) => {
            ReferenceKey::UnsupportedExtension(extension)
        }
        Err(Unresolved::OutsidePrefix) => ReferenceKey::OutsidePrefix,
        Err(Unresolved::Nul) => ReferenceKey::Nul,
        Err(Unresolved::UnknownClass(type_id)) => ReferenceKey::UnknownClass(type_id),
    }
}

/// The 32-bit key and the 64-bit hash of one piece of text, without any
/// resolver rule applied. Reported next to the resolved address so a reader can
/// compare an observation with both published algorithms.
pub fn hashes(text: &str) -> (u32, u64) {
    (joaat(text.as_bytes()), hash64(text.as_bytes()))
}

/// The last extension of `text` and the stem before it.
pub fn split_extension(text: &str) -> Option<(&str, &str)> {
    let (stem, extension) = text.rsplit_once('.')?;
    (!stem.is_empty()).then_some((stem, extension))
}

/// Whether `reference` reaches its type only through the no-type fallback:
/// the resolver has no declared mapping for its extension, or the text has
/// no extension at all. Always false unless the caller enabled the fallback.
pub fn uses_no_type_fallback(types: &Types, reference: &str) -> bool {
    if !types.no_type_fallback() {
        return false;
    }
    match split_extension(reference) {
        Some((_, extension)) => !types.has_extension(extension.as_bytes()),
        None => true,
    }
}

/// One variant's outcome against an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub variant: ReferenceVariant,
    pub key: ReferenceKey,
    /// Rows with the variant's key and type ID, in archive row order.
    pub rows: Vec<Occurrence>,
}

/// Every variant of `reference` and the rows it addresses.
pub fn outcomes(types: &Types, reference: &str, index: &HashIndex) -> Vec<Outcome> {
    variants(reference)
        .into_iter()
        .map(|variant| {
            let key = key_of(types, &variant.text);
            let rows = match key.address() {
                Some((key, type_id)) => index
                    .lookup(key)
                    .iter()
                    .filter(|occurrence| occurrence.type_id == Some(type_id))
                    .copied()
                    .collect(),
                None => Vec::new(),
            };
            Outcome { variant, key, rows }
        })
        .collect()
}

#[cfg(test)]
mod tests;
