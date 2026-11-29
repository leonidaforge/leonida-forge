//! Format-aware string and hash candidates from payload bytes.
//!
//! A structured document is parsed, not scanned: XML through `roxmltree`,
//! JSON through `serde_json`, RBF0 through this crate's parser. A document
//! that is too large, or that fails its parser, falls back to the streaming
//! scanner and records why. The scanner keeps its state between chunks, so a
//! candidate that spans a buffer boundary is not lost.
//!
//! A candidate is text worth testing against a stored key. A hash candidate is
//! a value the evidence identifies as a key: an explicit hexadecimal literal
//! of a namespace's exact width, or a number under a field name that says it
//! is one. Neither kind claims that a match is meaningful; hashing the text and
//! comparing it with a stored key is what does.
//!
//! Only text shaped like a name or a path is kept, and only ASCII text: a run of
//! bytes that happens to decode as letters is not evidence. Two counts make the
//! exclusions visible rather than silent. `excluded_short` is the number of
//! sequences shorter than the configured minimum: the length limit excluded
//! them, which is a limit and not a rejection. `rejected` is the number of
//! sequences at least that long that failed the shape rule or were not ASCII:
//! those were plausible and were filtered out.
//!
//! CDATA content is extracted, but `roxmltree` reports it as a text node, so
//! [`Origin::Text`] covers both and the distinction is not preserved.

use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use super::table::checked_name;
use super::{Class, Key, Limits, path_like};

/// The largest document this module parses structurally. A larger payload is
/// scanned with the streaming scanner instead.
pub const MAX_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;

/// How the bytes of a payload are decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "utf-8",
            Encoding::Utf16Le => "utf-16le",
            Encoding::Utf16Be => "utf-16be",
        }
    }
}

/// The parser chosen for a payload, from its bytes and its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Xml,
    Json,
    Ini,
    Toml,
    Yaml,
    /// A delimited text table, by its separator byte.
    Delimited(u8),
    Rbf0,
    Text(Encoding),
    Binary,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Xml => "xml",
            Kind::Json => "json",
            Kind::Ini => "ini",
            Kind::Toml => "toml",
            Kind::Yaml => "yaml",
            Kind::Delimited(b',') => "csv",
            Kind::Delimited(b'\t') => "tsv",
            Kind::Delimited(_) => "delimited",
            Kind::Rbf0 => "rbf0",
            Kind::Text(Encoding::Utf8) => "text",
            Kind::Text(Encoding::Utf16Le) => "text-utf16le",
            Kind::Text(Encoding::Utf16Be) => "text-utf16be",
            Kind::Binary => "binary",
        }
    }

    /// Whether [`extract`] parses the whole payload instead of streaming it.
    pub fn is_structural(self) -> bool {
        matches!(
            self,
            Kind::Xml | Kind::Json | Kind::Ini | Kind::Toml | Kind::Yaml | Kind::Delimited(_)
        )
    }
}

/// Where a candidate was written in its document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    Element,
    AttributeName,
    AttributeValue,
    Text,
    PropertyName,
    Value,
    Field,
    Binary,
}

impl Origin {
    pub fn name(self) -> &'static str {
        match self {
            Origin::Element => "element",
            Origin::AttributeName => "attribute_name",
            Origin::AttributeValue => "attribute_value",
            Origin::Text => "text",
            Origin::PropertyName => "property_name",
            Origin::Value => "value",
            Origin::Field => "field",
            Origin::Binary => "binary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Candidate {
    pub text: String,
    pub origin: Origin,
}

/// How strongly the bytes identify a value as a stored key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
    /// The value was read from a field a format defines as a name key.
    Stored,
    /// The value has a key's width and a field name or prefix that suggests
    /// one, but the format does not define the field.
    Candidate,
}

impl Confidence {
    pub fn name(self) -> &'static str {
        match self {
            Confidence::Stored => "stored",
            Confidence::Candidate => "candidate",
        }
    }
}

/// A value the evidence identifies as a key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HashCandidate {
    pub key: Key,
    /// Stable identifier of how it was found, such as `hex_literal`.
    pub method: &'static str,
    /// The containing field, property or attribute, when there is one.
    pub field: Option<String>,
    pub confidence: Confidence,
}

/// A payload's candidates and what the extraction could not do.
#[derive(Debug, Default)]
pub struct Extracted {
    /// Whether the structural parser ran. `false` means the payload was
    /// scanned instead.
    pub parsed: bool,
    pub candidates: Vec<Candidate>,
    pub hashes: Vec<HashCandidate>,
    pub warnings: Vec<String>,
    /// Set when `Limits::max_strings` cut the result short.
    pub truncated: bool,
    /// Sequences at least `Limits::min_len` bytes long that failed
    /// [`candidate_shape`] or were not ASCII. A run shorter than the minimum is
    /// counted in `excluded_short` instead, because the length limit excluded
    /// it rather than a filter rejecting it.
    pub rejected: u64,
    /// Sequences shorter than `Limits::min_len`, which were never candidates.
    pub excluded_short: u64,
}

/// Chooses a parser from the payload's leading bytes and its extension. The
/// bytes may be a prefix: only signatures and a BOM are read.
pub fn detect(bytes: &[u8], extension: Option<&str>) -> Kind {
    if crate::rbf0::is_rbf0(bytes) {
        return Kind::Rbf0;
    }
    let (text, encoding) = decode(bytes);
    let head = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    if head.starts_with('<') {
        return Kind::Xml;
    }
    if head.starts_with('{') || head.starts_with('[') {
        return Kind::Json;
    }
    match extension.map(|value| value.to_ascii_lowercase()).as_deref() {
        Some("xml" | "xsd" | "xsl" | "svg") => return Kind::Xml,
        Some("json" | "jsonl" | "geojson") => return Kind::Json,
        Some("ini" | "cfg" | "conf" | "properties" | "meta" | "config") => return Kind::Ini,
        Some("toml") => return Kind::Toml,
        Some("yaml" | "yml") => return Kind::Yaml,
        Some("csv") => return Kind::Delimited(b','),
        Some("tsv" | "tab") => return Kind::Delimited(b'\t'),
        Some(
            "txt" | "md" | "log" | "shader" | "hlsl" | "hlsli" | "fx" | "fxh" | "glsl" | "wgsl"
            | "cs" | "lua" | "js" | "ts" | "ps1" | "bat" | "cmd" | "h" | "hpp" | "c" | "cpp",
        ) => return Kind::Text(encoding),
        _ => {}
    }
    if looks_textual(bytes) {
        Kind::Text(encoding)
    } else {
        Kind::Binary
    }
}

/// Extracts from `bytes` with the parser `kind` selects. A structural parser
/// that fails leaves `parsed` false, a warning and a streaming scan of the
/// same bytes, so a candidate is never skipped because a document is broken.
pub fn extract(kind: Kind, bytes: &[u8], limits: Limits) -> Extracted {
    let mut out = Extracted::default();
    match kind {
        Kind::Xml => {
            if !extract_xml(bytes, limits, &mut out) {
                scan_whole(decode(bytes).1, bytes, limits, &mut out);
            }
        }
        Kind::Json => {
            if !extract_json(bytes, limits, &mut out) {
                scan_whole(decode(bytes).1, bytes, limits, &mut out);
            }
        }
        Kind::Ini => extract_lines(bytes, LineKind::Ini, true, limits, &mut out),
        Kind::Toml => {
            if !extract_toml(bytes, limits, &mut out) {
                extract_lines(bytes, LineKind::Toml, false, limits, &mut out);
            }
        }
        Kind::Yaml => {
            if !extract_yaml(bytes, limits, &mut out) {
                extract_lines(bytes, LineKind::Yaml, false, limits, &mut out);
            }
        }
        Kind::Delimited(separator) => extract_delimited(bytes, separator, limits, &mut out),
        Kind::Rbf0 => {
            if !extract_rbf0(bytes, limits, &mut out) {
                scan_whole(decode(bytes).1, bytes, limits, &mut out);
            }
        }
        Kind::Text(encoding) => scan_whole(encoding, bytes, limits, &mut out),
        Kind::Binary => scan_whole(Encoding::Utf8, bytes, limits, &mut out),
    }
    out
}

/// The scanner used for payloads that are streamed or scanned.
///
/// `drain` after each chunk to bound memory: the returned candidates belong to
/// the caller from then on. The same text is never returned twice by one
/// scanner.
pub struct Scanner {
    kind: Kind,
    limits: Limits,
    current: String,
    overflow: bool,
    pending: Vec<u8>,
    seen: HashSet<String>,
    out: Vec<Candidate>,
    truncated: bool,
    rejected: u64,
    excluded_short: u64,
}

impl Scanner {
    pub fn new(kind: Kind, limits: Limits) -> Self {
        Self {
            kind,
            limits,
            current: String::new(),
            overflow: false,
            pending: Vec::new(),
            seen: HashSet::new(),
            out: Vec::new(),
            truncated: false,
            rejected: 0,
            excluded_short: 0,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            self.pending.push(byte);
        }
        match self.kind {
            Kind::Text(Encoding::Utf16Le) => self.scan_utf16(false),
            Kind::Text(Encoding::Utf16Be) => self.scan_utf16(true),
            Kind::Text(Encoding::Utf8) | Kind::Binary => self.scan_utf8(),
            _ => self.scan_utf8(),
        }
    }

    pub fn finish(&mut self) {
        self.pending.clear();
        self.flush();
    }

    pub fn drain(&mut self) -> Vec<Candidate> {
        std::mem::take(&mut self.out)
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Sequences at least the minimum length that the shape policy rejected,
    /// or that were not ASCII.
    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    /// Sequences shorter than the configured minimum, which were never
    /// candidates.
    pub fn excluded_short(&self) -> u64 {
        self.excluded_short
    }

    fn at_limit(&mut self) -> bool {
        if self.out.len() >= self.limits.max_strings {
            self.truncated = true;
            true
        } else {
            false
        }
    }

    fn scan_utf8(&mut self) {
        let mut offset = 0;
        while offset < self.pending.len() {
            if self.at_limit() {
                self.pending.clear();
                return;
            }
            match decode_char(&self.pending[offset..]) {
                Some((character, width)) => {
                    if is_name_char(character) {
                        self.push_char(character);
                    } else {
                        self.flush();
                    }
                    offset += width;
                }
                None => {
                    if incomplete_utf8(&self.pending[offset..]) {
                        break;
                    }
                    self.flush();
                    offset += 1;
                }
            }
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
    }

    fn scan_utf16(&mut self, big_endian: bool) {
        let mut offset = 0;
        while offset + 1 < self.pending.len() {
            if self.at_limit() {
                self.pending.clear();
                return;
            }
            let unit = self.unit_at(offset, big_endian);
            if (0xD800..0xDC00).contains(&unit) {
                if offset + 3 >= self.pending.len() {
                    break;
                }
                let low = self.unit_at(offset + 2, big_endian);
                if !(0xDC00..0xE000).contains(&low) {
                    self.flush();
                    offset += 2;
                    continue;
                }
                let scalar =
                    0x1_0000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                match char::from_u32(scalar) {
                    Some(character) if is_name_char(character) => self.push_char(character),
                    _ => self.flush(),
                }
                offset += 4;
                continue;
            }
            match char::from_u32(u32::from(unit)) {
                Some(character) if is_name_char(character) => self.push_char(character),
                _ => self.flush(),
            }
            offset += 2;
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
    }

    fn unit_at(&self, offset: usize, big_endian: bool) -> u16 {
        let pair = [self.pending[offset], self.pending[offset + 1]];
        if big_endian {
            u16::from_be_bytes(pair)
        } else {
            u16::from_le_bytes(pair)
        }
    }

    fn push_char(&mut self, character: char) {
        if self.overflow {
            return;
        }
        self.current.push(character);
        if self.current.len() > self.limits.max_len {
            self.current.clear();
            self.overflow = true;
        }
    }

    fn flush(&mut self) {
        if !self.overflow && !self.current.is_empty() {
            let text = std::mem::take(&mut self.current);
            self.add(&text, Origin::Binary);
        }
        self.current.clear();
        self.overflow = false;
    }

    fn add(&mut self, text: &str, origin: Origin) {
        if self.seen.len() >= self.limits.max_strings || self.out.len() >= self.limits.max_strings {
            self.truncated = true;
            return;
        }
        if text.len() < self.limits.min_len {
            self.excluded_short += 1;
            return;
        }
        if !acceptable(text, &self.limits) || !candidate_shape(text) {
            self.rejected += 1;
            return;
        }
        if !self.seen.insert(text.to_string()) {
            return;
        }
        self.out.push(Candidate {
            text: text.to_string(),
            origin,
        });
    }
}

fn scan_whole(encoding: Encoding, bytes: &[u8], limits: Limits, out: &mut Extracted) {
    let mut scanner = Scanner::new(Kind::Text(encoding), limits);
    scanner.push(bytes);
    scanner.finish();
    out.candidates.extend(scanner.drain());
    out.truncated |= scanner.truncated();
    out.rejected += scanner.rejected();
    out.excluded_short += scanner.excluded_short();
}

/// Whether `text` is a candidate: long enough, printable and not a number.
///
/// A parsed document names its own fields, so the shape rule does not apply
/// here: an element or attribute name of four bytes is real data. [`Scanner`]
/// applies [`candidate_shape`] to bytes it did not parse.
pub fn acceptable(text: &str, limits: &Limits) -> bool {
    text.len() >= limits.min_len
        && text.len() <= limits.max_len
        && checked_name(text).is_some()
        && !text.bytes().all(|byte| byte.is_ascii_digit())
        && !text.starts_with("0x")
        && !text.starts_with("0X")
}

/// Whether `text` is shaped like a name or a path.
///
/// Two shapes qualify:
///
/// - a relative path, which [`path_like`] requires to contain a dot or a
///   separator;
/// - an engine identifier: at least six bytes of letters, digits, `_`, `@` and
///   `-`, holding a letter, and either at least twelve bytes or one of `_` and
///   `@`.
///
/// Binary payloads decode into millions of four to eight byte ASCII fragments.
/// None of them is a name, and storing them costs more than every real
/// candidate together, so they are counted and rejected instead.
pub fn candidate_shape(text: &str) -> bool {
    path_like(text) || identifier_shape(text)
}

fn identifier_shape(text: &str) -> bool {
    if text.len() < 6
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'@' | b'-'))
        || !text.bytes().any(|byte| byte.is_ascii_alphabetic())
    {
        return false;
    }
    text.len() >= 12 || text.contains(['_', '@'])
}

/// A key written as a hexadecimal literal of a namespace's exact width.
///
/// Without a `0x` prefix the containing field must name a hash or key, and an
/// all-digit value is never accepted: it is a number that happens to fit.
pub fn hash_literal(text: &str, field: Option<&str>) -> Option<HashCandidate> {
    let trimmed = text.trim();
    let (body, prefixed) = match trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        Some(rest) => (rest, true),
        None => (trimmed, false),
    };
    if body.is_empty() || !body.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let class = match body.len() {
        16 => Class::Hash64,
        8 => Class::Key32,
        _ => return None,
    };
    if !prefixed {
        let hint = field?.to_ascii_lowercase();
        let named = ["hash", "key", "joaat", "murmur"]
            .iter()
            .any(|needle| hint.contains(needle));
        if !named || body.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
    }
    let value = u64::from_str_radix(body, 16).ok()?;
    let key = match class {
        Class::Hash64 => Key::Hash64(value),
        Class::Key32 => Key::Key32(value as u32),
    };
    Some(HashCandidate {
        key,
        method: if prefixed { "hex_literal" } else { "hex_field" },
        field: field.map(str::to_string),
        confidence: Confidence::Candidate,
    })
}

fn extract_xml(bytes: &[u8], limits: Limits, out: &mut Extracted) -> bool {
    let (text, _) = decode(bytes);
    let document = match roxmltree::Document::parse(&text) {
        Ok(document) => document,
        Err(err) => {
            out.warnings.push(format!("xml: {err}"));
            return false;
        }
    };
    out.parsed = true;
    let mut collector = Collector::new(limits);
    for node in document.descendants() {
        if collector.at_limit() {
            out.truncated = true;
            break;
        }
        match node.node_type() {
            roxmltree::NodeType::Element => {
                let tag = node.tag_name();
                collector.push(tag.name(), Origin::Element);
                if let Some(namespace) = tag.namespace()
                    && let Some(prefix) = node.lookup_prefix(namespace)
                    && !prefix.is_empty()
                {
                    collector.push(&format!("{prefix}:{}", tag.name()), Origin::Element);
                }
                for attribute in node.attributes() {
                    collector.push(attribute.name(), Origin::AttributeName);
                    collector.push_text(attribute.value(), Origin::AttributeValue);
                    if let Some(hash) = hash_literal(attribute.value(), Some(attribute.name())) {
                        collector.hash(hash);
                    }
                }
            }
            roxmltree::NodeType::Text => {
                if let Some(text) = node.text() {
                    collector.push_text(text, Origin::Text);
                    if let Some(hash) = hash_literal(text, None) {
                        collector.hash(hash);
                    }
                }
            }
            _ => {}
        }
    }
    collector.finish(out);
    true
}

fn extract_json(bytes: &[u8], limits: Limits, out: &mut Extracted) -> bool {
    let (text, _) = decode(bytes);
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(err) => {
            out.warnings.push(format!("json: {err}"));
            return false;
        }
    };
    walk_document(&value, limits, out);
    true
}

/// TOML and YAML documents are normalised to the same model the JSON walker
/// uses, so every structured format yields keys, values and literals by the
/// same rules. A document that does not parse leaves `parsed` false and the
/// caller scans it instead.
fn extract_toml(bytes: &[u8], limits: Limits, out: &mut Extracted) -> bool {
    let (text, _) = decode(bytes);
    match toml::from_str::<serde_json::Value>(&text) {
        Ok(value) => {
            walk_document(&value, limits, out);
            true
        }
        Err(err) => {
            out.warnings.push(format!("toml: {err}"));
            false
        }
    }
}

fn extract_yaml(bytes: &[u8], limits: Limits, out: &mut Extracted) -> bool {
    let (text, _) = decode(bytes);
    match serde_yaml_ng::from_str::<serde_json::Value>(&text) {
        Ok(value) => {
            walk_document(&value, limits, out);
            true
        }
        Err(err) => {
            out.warnings.push(format!("yaml: {err}"));
            false
        }
    }
}

fn walk_document(value: &serde_json::Value, limits: Limits, out: &mut Extracted) {
    out.parsed = true;
    let mut collector = Collector::new(limits);
    let mut stack = vec![(value, None::<String>)];
    while let Some((value, hint)) = stack.pop() {
        if collector.at_limit() {
            out.truncated = true;
            break;
        }
        match value {
            serde_json::Value::Object(object) => {
                for (key, child) in object {
                    collector.push(key, Origin::PropertyName);
                    if let Some(hash) = hash_literal(key, None) {
                        collector.hash(hash);
                    }
                    stack.push((child, Some(key.clone())));
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    stack.push((item, hint.clone()));
                }
            }
            serde_json::Value::String(text) => {
                collector.push_text(text, Origin::Value);
                if let Some(hash) = hash_literal(text, hint.as_deref()) {
                    collector.hash(hash);
                }
            }
            serde_json::Value::Number(number) => {
                if let Some(hash) = json_number_hash(number, hint.as_deref()) {
                    collector.hash(hash);
                }
            }
            _ => {}
        }
    }
    collector.finish(out);
}

fn json_number_hash(number: &serde_json::Number, field: Option<&str>) -> Option<HashCandidate> {
    let hint = field?.to_ascii_lowercase();
    let name_ok = ["hash", "key", "joaat", "murmur"]
        .iter()
        .any(|needle| hint.contains(needle));
    if !name_ok {
        return None;
    }
    let value = number.as_u64()?;
    let key = if hint.contains("hash64") || hint.contains("murmur") {
        Key::Hash64(value)
    } else if hint.contains("key32") || hint.contains("joaat") {
        Key::Key32(u32::try_from(value).ok()?)
    } else if value > u64::from(u32::MAX) {
        Key::Hash64(value)
    } else {
        Key::Key32(u32::try_from(value).ok()?)
    };
    Some(HashCandidate {
        key,
        method: "json_number",
        field: Some(hint),
        confidence: Confidence::Candidate,
    })
}

#[derive(Debug, Clone, Copy)]
enum LineKind {
    Ini,
    Toml,
    Yaml,
}

fn extract_lines(
    bytes: &[u8],
    kind: LineKind,
    structural: bool,
    limits: Limits,
    out: &mut Extracted,
) {
    let (text, _) = decode(bytes);
    if structural {
        out.parsed = true;
    }
    let mut collector = Collector::new(limits);
    for line in text.lines() {
        if collector.at_limit() {
            out.truncated = true;
            break;
        }
        let line = line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with("//")
        {
            continue;
        }
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            collector.push_text(section, Origin::Element);
            continue;
        }
        let stripped = line.strip_prefix("- ").unwrap_or(line);
        match split_key_value(stripped, kind) {
            Some((key, value)) => {
                collector.push_text(key, Origin::PropertyName);
                collector.push_text(value, Origin::Value);
                if let Some(hash) = hash_literal(value, Some(key)) {
                    collector.hash(hash);
                }
            }
            None => collector.push_text(stripped, Origin::Value),
        }
    }
    collector.finish(out);
}

fn split_key_value(line: &str, kind: LineKind) -> Option<(&str, &str)> {
    let pair = match kind {
        LineKind::Ini => line.split_once('=').or_else(|| line.split_once(':')),
        LineKind::Toml => line.split_once('=').or_else(|| line.split_once(':')),
        LineKind::Yaml => line.split_once(':'),
    }?;
    let key = pair.0.trim();
    let value = pair.1.trim().trim_matches(['"', '\'']);
    (!key.is_empty()).then_some((key, value))
}

fn extract_delimited(bytes: &[u8], separator: u8, limits: Limits, out: &mut Extracted) {
    let (text, _) = decode(bytes);
    out.parsed = true;
    let mut collector = Collector::new(limits);
    for line in text.lines() {
        if collector.at_limit() {
            out.truncated = true;
            break;
        }
        for field in split_fields(line, separator) {
            collector.push_text(&field, Origin::Value);
            if let Some(hash) = hash_literal(&field, None) {
                collector.hash(hash);
            }
        }
    }
    collector.finish(out);
}

fn split_fields(line: &str, separator: u8) -> Vec<String> {
    let separator = char::from(separator);
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in line.chars() {
        if character == '"' {
            quoted = !quoted;
            current.push(character);
        } else if character == separator && !quoted {
            fields.push(std::mem::take(&mut current));
        } else {
            current.push(character);
        }
    }
    fields.push(current);
    fields
        .into_iter()
        .map(|field| field.trim().trim_matches('"').to_string())
        .collect()
}

fn extract_rbf0(bytes: &[u8], limits: Limits, out: &mut Extracted) -> bool {
    let cancel = AtomicBool::new(false);
    let document = match crate::rbf0::parse(bytes, &crate::rbf0::Limits::default(), &cancel) {
        Ok(document) => document,
        Err(err) => {
            out.warnings.push(format!("rbf0: {err}"));
            return false;
        }
    };
    out.parsed = true;
    let mut collector = Collector::new(limits);
    for name in &document.field_names {
        collector.push(name, Origin::Field);
    }
    for text in &document.string_texts {
        collector.push_text(text, Origin::Value);
        if let Some(hash) = hash_literal(text, None) {
            collector.hash(hash);
        }
    }
    for text in &document.attribute_texts {
        collector.push_text(text, Origin::AttributeValue);
        if let Some(hash) = hash_literal(text, None) {
            collector.hash(hash);
        }
    }
    collector.finish(out);
    true
}

struct Collector {
    limits: Limits,
    seen: HashSet<String>,
    candidates: Vec<Candidate>,
    hashes: Vec<HashCandidate>,
    seen_hashes: HashSet<HashCandidate>,
    truncated: bool,
    rejected: u64,
}

impl Collector {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            seen: HashSet::new(),
            candidates: Vec::new(),
            hashes: Vec::new(),
            seen_hashes: HashSet::new(),
            truncated: false,
            rejected: 0,
        }
    }

    fn at_limit(&mut self) -> bool {
        if self.candidates.len() >= self.limits.max_strings {
            self.truncated = true;
            true
        } else {
            false
        }
    }

    fn push(&mut self, text: &str, origin: Origin) {
        self.push_trimmed(text, origin);
    }

    fn push_text(&mut self, text: &str, origin: Origin) {
        let trimmed = text.trim();
        self.push_trimmed(trimmed, origin);
        if trimmed.split_whitespace().count() > 1 {
            for token in trimmed.split_whitespace() {
                self.push_trimmed(token, origin);
            }
        }
    }

    fn push_trimmed(&mut self, text: &str, origin: Origin) {
        if self.at_limit() {
            return;
        }
        if !acceptable(text, &self.limits) {
            // A parsed document's names are data, not scanned runs, so a name
            // that is too short is still a rejection rather than an exclusion
            // by length.
            self.rejected += 1;
            return;
        }
        if !self.seen.insert(text.to_string()) {
            return;
        }
        self.candidates.push(Candidate {
            text: text.to_string(),
            origin,
        });
    }

    fn hash(&mut self, hash: HashCandidate) {
        if self.hashes.len() < self.limits.max_strings && self.seen_hashes.insert(hash.clone()) {
            self.hashes.push(hash);
        }
    }

    fn finish(self, out: &mut Extracted) {
        out.truncated |= self.truncated;
        out.rejected += self.rejected;
        out.candidates = self.candidates;
        out.hashes = self.hashes;
    }
}

/// Decodes a whole payload. A UTF-16 byte-order mark decides the encoding;
/// without one, NUL bytes on one side of each pair are the evidence.
pub fn decode(bytes: &[u8]) -> (String, Encoding) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (String::from_utf8_lossy(rest).into_owned(), Encoding::Utf8);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return (decode_utf16(rest, false), Encoding::Utf16Le);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return (decode_utf16(rest, true), Encoding::Utf16Be);
    }
    match utf16_guess(bytes) {
        Some(Encoding::Utf16Le) => (decode_utf16(bytes, false), Encoding::Utf16Le),
        Some(Encoding::Utf16Be) => (decode_utf16(bytes, true), Encoding::Utf16Be),
        _ => (String::from_utf8_lossy(bytes).into_owned(), Encoding::Utf8),
    }
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs
        .iter()
        .map(|pair| {
            if big_endian {
                u16::from_be_bytes(*pair)
            } else {
                u16::from_le_bytes(*pair)
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

fn utf16_guess(bytes: &[u8]) -> Option<Encoding> {
    if bytes.len() < 8 {
        return None;
    }
    let sample = &bytes[..bytes.len().min(4096)];
    let (pairs, _) = sample.as_chunks::<2>();
    let mut zero_odd = 0usize;
    let mut zero_even = 0usize;
    for pair in pairs {
        if pair[0] == 0 {
            zero_even += 1;
        }
        if pair[1] == 0 {
            zero_odd += 1;
        }
    }
    let pair_count = pairs.len();
    let odd = zero_odd * 10 > pair_count * 3;
    let even = zero_even * 10 > pair_count * 3;
    match (odd, even) {
        (true, false) => Some(Encoding::Utf16Le),
        (false, true) => Some(Encoding::Utf16Be),
        _ => None,
    }
}

fn looks_textual(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let sample = &bytes[..bytes.len().min(4096)];
    if matches!(
        utf16_guess(sample),
        Some(Encoding::Utf16Le | Encoding::Utf16Be)
    ) {
        return true;
    }
    let control = sample
        .iter()
        .filter(|&&byte| byte < 0x09 || (byte > 0x0D && byte < 0x20 && byte != 0x1B))
        .count();
    control * 100 < sample.len()
}

fn decode_char(bytes: &[u8]) -> Option<(char, usize)> {
    let first = *bytes.first()?;
    if first < 0x80 {
        let character = char::from(first);
        return (!character.is_control()).then_some((character, 1));
    }
    let len = match first {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return None,
    };
    if bytes.len() < len {
        return None;
    }
    let text = std::str::from_utf8(&bytes[..len]).ok()?;
    let character = text.chars().next()?;
    (!character.is_control()).then_some((character, character.len_utf8()))
}

/// Whether the bytes start a well-formed but incomplete UTF-8 sequence.
fn incomplete_utf8(bytes: &[u8]) -> bool {
    let Some(&first) = bytes.first() else {
        return false;
    };
    let len = match first {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return false,
    };
    if bytes.len() >= len {
        return false;
    }
    bytes[1..].iter().all(|byte| (0x80..=0xBF).contains(byte))
}

fn is_name_char(character: char) -> bool {
    character.is_alphanumeric()
        || matches!(
            character,
            '_' | '-'
                | '.'
                | '/'
                | '\\'
                | ' '
                | ':'
                | '@'
                | '+'
                | '~'
                | '$'
                | '%'
                | '&'
                | '\''
                | '('
                | ')'
                | '['
                | ']'
                | ','
                | '#'
                | '!'
        )
}

#[cfg(test)]
mod tests;
