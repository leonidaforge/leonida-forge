//! JSON and XML views of a decoded `PSIN` metadata container.
//!
//! Both views carry the same facts and keep the stored hashes: a name the
//! [`Names`] index resolves is reported beside the hash, never in place of it.
//! A field whose type the schema establishes is reported with its type name
//! and value; a field whose type is not established keeps its type word and
//! the bytes of the storage the schema implies.
//!
//! `sample` is the number of blocks whose records and elements are written in
//! full. Every other block is still described: its type, extent, record count
//! and decoded count. Pass [`usize::MAX`] to write every block.

use lforge_rage9::psin::pso::{
    ArrayElements, ArrayHeader, ContainerFault, ContainerFaultKind, Content, Document,
    EnumValueMatch, Field, FieldValue, PoolEntry, Record, Reference, ReferenceFault, Resolution,
    Scalar, Structure, Target, Value, WidthEvidence,
};
use lforge_rage9::schema::{Candidate, Catalog, Resolution as NameResolution};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

/// What the document holds, for a summary line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub structures: usize,
    pub fields: usize,
    pub enums: usize,
    pub enum_values: usize,
    pub blocks: usize,
    pub records: usize,
    pub records_decoded: usize,
    pub roots: usize,
    pub structure_blocks: usize,
    pub pool_blocks: usize,
    /// Elements of a block typed by a field code, and how many were read.
    pub elements: usize,
    pub elements_decoded: usize,
    /// Pools whose bytes are kept and whose element values are not read.
    pub opaque_pools: usize,
    /// Arrays and maps whose span resolved and whose elements or entries were
    /// not read: the block was reached, the value was not.
    pub undecoded_containers: usize,
    /// References and text values that bind nowhere.
    pub unresolved_references: usize,
    /// Pools whose decoded prefix is shorter than its element count.
    pub truncated_pools: usize,
    pub unsupported_blocks: usize,
    /// Every array, and the ones whose elements were read.
    pub arrays: usize,
    pub arrays_decoded: usize,
    /// Empty arrays whose element descriptor names a type no width is
    /// established for. The container was read to its full extent and holds no
    /// value; the element type is the part that is not established.
    pub arrays_empty_unknown_type: usize,
    /// Every map, and the ones whose entries were read.
    pub maps: usize,
    pub maps_decoded: usize,
    /// Elements read from arrays, and elements whose stride is established and
    /// whose value is kept as bytes.
    pub array_elements: usize,
    pub array_elements_kept: usize,
    /// Field values whose stored width is established and whose meaning is
    /// not. These are not interpreted values; they are counted apart from the
    /// values with no established width.
    pub opaque_fields: usize,
    /// Bit sets whose storage is wider than one 64-bit word, kept whole.
    pub bitsets_wide: usize,
    /// Map entries whose target record was not decoded.
    pub map_entries_unavailable: usize,
    /// Containers whose elements or entries were not read, by the stable
    /// category of the failure. Indexed by
    /// [`ContainerFaultKind::index`].
    pub container_faults: [usize; ContainerFaultKind::COUNT],
    /// `Some(false)` when the copied resource header disagrees with the tables.
    pub header_matches: Option<bool>,
    /// Whether a read limit cut the document short.
    pub truncated: bool,
    pub issues: usize,
}

/// Counts the facts a summary can state.
pub fn counts(document: &Document) -> Counts {
    let mut counts = Counts {
        structures: document.structures.len(),
        fields: document
            .structures
            .iter()
            .map(|structure| structure.fields.len())
            .sum(),
        enums: document.enums.len(),
        enum_values: document
            .enums
            .iter()
            .map(|enumeration| enumeration.values.len())
            .sum(),
        blocks: document.blocks.len(),
        roots: document.roots().len(),
        header_matches: document.header_matches(),
        truncated: document.truncated,
        issues: document.issues.len(),
        ..Counts::default()
    };
    for block in &document.blocks {
        match &block.content {
            Content::Records { total, records, .. } => {
                counts.structure_blocks += 1;
                counts.records += *total as usize;
                counts.records_decoded += records.len();
            }
            Content::Pool { .. } => counts.pool_blocks += 1,
            Content::Elements { total, entries, .. } => {
                counts.pool_blocks += 1;
                counts.elements += *total as usize;
                counts.elements_decoded += entries.len();
                if entries.len() < *total as usize {
                    counts.truncated_pools += 1;
                }
            }
            Content::Words {
                width,
                total,
                bytes,
                ..
            } => {
                counts.pool_blocks += 1;
                counts.opaque_pools += 1;
                counts.elements += *total as usize;
                let decoded = element_total(bytes, *width);
                counts.elements_decoded += decoded;
                if decoded < *total as usize {
                    counts.truncated_pools += 1;
                }
            }
            Content::ArrayHeaders { total, headers, .. } => {
                counts.pool_blocks += 1;
                counts.elements += *total as usize;
                counts.elements_decoded += headers.len();
                if headers.len() < *total as usize {
                    counts.truncated_pools += 1;
                }
            }
            Content::Unsupported { .. } => counts.unsupported_blocks += 1,
        }
        if let Content::Records { records, .. } = &block.content {
            for record in records {
                count_value_gaps(record, &mut counts, true);
            }
        }
    }
    counts
}

/// Counts the values a decoded record holds that were reached but not read.
///
/// A value whose type has no established meaning is not counted here: its bytes
/// are accounted for. A container whose span resolved and whose elements could
/// not be read, a reference that binds nowhere, and an array whose elements were
/// read at an established stride but whose values are kept as bytes are.
///
/// `links` says whether a reference word inside an array is this walk's to
/// count. The container form binds those words while it decodes and counts them
/// there, so counting them here as well would report one failure twice.
pub(crate) fn count_value_gaps(record: &Record, counts: &mut Counts, links: bool) {
    for value in &record.fields {
        count_value_gap(&value.value, counts, links);
    }
}

/// The value gaps of one value.
pub(crate) fn count_value_gap(value: &Value, counts: &mut Counts, links: bool) {
    match value {
        Value::Reference(reference) => {
            if reference.target.is_none() && reference.fault.is_some() {
                counts.unresolved_references += 1;
            }
        }
        Value::Text(text) => {
            if matches!(text.resolution, Resolution::Fault(_)) {
                counts.unresolved_references += 1;
            }
        }
        Value::Array(array) => {
            counts.arrays += 1;
            if matches!(array.span.resolution, Resolution::Fault(_)) {
                counts.unresolved_references += 1;
            }
            match &array.elements {
                Ok(elements) => {
                    counts.arrays_decoded += 1;
                    counts.array_elements += elements.len();
                    if let ArrayElements::Empty { word } = elements
                        && type_name(*word as u16, (*word >> 16) as u16).is_none()
                    {
                        counts.arrays_empty_unknown_type += 1;
                    }
                    if let ArrayElements::Kept { bytes, width, .. } = elements {
                        counts.array_elements_kept += if *width == 0 {
                            0
                        } else {
                            bytes.len() / *width as usize
                        };
                    }
                    match elements {
                        ArrayElements::Reference { links: bound } => {
                            if links {
                                for link in bound {
                                    if link.target.is_none() && link.fault.is_some() {
                                        counts.unresolved_references += 1;
                                    }
                                }
                            }
                        }
                        ArrayElements::Records { records } => {
                            for record in records {
                                count_value_gaps(record, counts, links);
                            }
                        }
                        _ => {}
                    }
                }
                Err(fault) => {
                    counts.undecoded_containers += 1;
                    counts.container_faults[fault.kind.index()] += 1;
                }
            }
        }
        Value::Map(map) => {
            counts.maps += 1;
            if matches!(map.span.resolution, Resolution::Fault(_)) {
                counts.unresolved_references += 1;
            }
            match &map.entries {
                Ok(entries) => {
                    // The entries are the block's records, and the block's own
                    // content is counted where it is stored. Expanding them
                    // here would count every value inside them twice, and a map
                    // reached through an entry record would multiply.
                    counts.maps_decoded += 1;
                    counts.map_entries_unavailable += entries.unavailable;
                }
                Err(fault) => {
                    counts.undecoded_containers += 1;
                    counts.container_faults[fault.kind.index()] += 1;
                }
            }
        }
        Value::Structure(record) => count_value_gaps(record, counts, links),
        Value::Opaque { .. } => counts.opaque_fields += 1,
        Value::Bitset(bitset) if bitset.is_wide() => counts.bitsets_wide += 1,
        _ => {}
    }
}

/// The most distinct values a survey lists per histogram, so one type word
/// cannot grow a report with the population. The total is always exact; a
/// histogram that hit the cap says how many distinct values it did not list.
pub const SURVEY_DISTINCT: usize = 12;
/// The most bytes of one unresolved value a survey keeps. The full stored
/// length is stated beside them.
pub const SURVEY_BYTES: usize = 32;
/// The most occurrences a survey keeps per type word and category.
pub const SURVEY_SAMPLES: usize = 4;

/// One unresolved value, bounded, for a population survey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedSample {
    pub structure: u32,
    pub field: u32,
    pub offset: u32,
    /// The storage extent the schema gives the field, when it has one.
    pub extent: Option<u32>,
    pub auxiliary: u32,
    /// The bytes the value's storage covers, which `raw` may be a prefix of.
    pub raw_len: u32,
    /// At most [`SURVEY_BYTES`] of the stored bytes, in stored order.
    pub raw: Vec<u8>,
}

/// What a survey gathered for one complete type word and failure category.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_field_names)]
pub struct UnresolvedEvidence {
    /// Values counted. Exact, whatever the histograms dropped.
    pub fields: usize,
    /// The field storage extents, by count. Bounded to [`SURVEY_DISTINCT`].
    pub extents: BTreeMap<Option<u32>, usize>,
    /// The auxiliary words, by count. Bounded to [`SURVEY_DISTINCT`].
    pub auxiliaries: BTreeMap<u32, usize>,
    /// The owning structures, by count. Bounded to [`SURVEY_DISTINCT`].
    pub structures: BTreeMap<u32, usize>,
    /// Distinct values dropped from each histogram, by histogram.
    pub dropped_extents: usize,
    pub dropped_auxiliaries: usize,
    pub dropped_structures: usize,
    /// For each candidate width, the values whose extent was wider than it and
    /// whose bytes past it were all zero, and those with a nonzero byte past
    /// it. A value narrower than its slot is padding only when the tail is
    /// zero, so this is the evidence a narrower width rests on.
    pub tails: BTreeMap<u32, (usize, usize)>,
    /// A bounded sample of the occurrences, in walk order.
    pub samples: Vec<UnresolvedSample>,
}

impl UnresolvedEvidence {
    fn note(&mut self, sample: UnresolvedSample) {
        self.fields += 1;
        bump(&mut self.extents, sample.extent, &mut self.dropped_extents);
        bump(
            &mut self.auxiliaries,
            sample.auxiliary,
            &mut self.dropped_auxiliaries,
        );
        bump(
            &mut self.structures,
            sample.structure,
            &mut self.dropped_structures,
        );
        for width in [1u32, 2, 4, 8, 16] {
            // The whole value has to be in the sample, or the unsampled part of
            // its tail could hide a nonzero byte.
            if sample.raw_len > width && sample.raw_len as usize <= SURVEY_BYTES {
                let entry = self.tails.entry(width).or_default();
                if sample.raw[width as usize..].iter().all(|byte| *byte == 0) {
                    entry.0 += 1;
                } else {
                    entry.1 += 1;
                }
            }
        }
        if self.samples.len() < SURVEY_SAMPLES && !self.samples.contains(&sample) {
            self.samples.push(sample);
        }
    }

    /// Folds another survey of the same type word into this one.
    pub fn merge(&mut self, other: &UnresolvedEvidence) {
        self.fields += other.fields;
        for (extent, count) in &other.extents {
            bump_many(
                &mut self.extents,
                *extent,
                *count,
                &mut self.dropped_extents,
            );
        }
        for (auxiliary, count) in &other.auxiliaries {
            bump_many(
                &mut self.auxiliaries,
                *auxiliary,
                *count,
                &mut self.dropped_auxiliaries,
            );
        }
        for (structure, count) in &other.structures {
            bump_many(
                &mut self.structures,
                *structure,
                *count,
                &mut self.dropped_structures,
            );
        }
        self.dropped_extents += other.dropped_extents;
        self.dropped_auxiliaries += other.dropped_auxiliaries;
        self.dropped_structures += other.dropped_structures;
        for (width, (zero, nonzero)) in &other.tails {
            let entry = self.tails.entry(*width).or_default();
            entry.0 += zero;
            entry.1 += nonzero;
        }
        for sample in &other.samples {
            if self.samples.len() >= SURVEY_SAMPLES {
                break;
            }
            if !self.samples.contains(sample) {
                self.samples.push(sample.clone());
            }
        }
    }
}

/// Counts one value into a bounded histogram of the most frequent keys.
fn bump<K: Ord + Copy>(histogram: &mut BTreeMap<K, usize>, key: K, dropped: &mut usize) {
    bump_many(histogram, key, 1, dropped);
}

/// Counts `count` values of one key into a bounded histogram of the most
/// frequent keys. A key outside the most frequent [`SURVEY_DISTINCT`] is
/// counted as dropped, so the total stays exact.
fn bump_many<K: Ord + Copy>(
    histogram: &mut BTreeMap<K, usize>,
    key: K,
    count: usize,
    dropped: &mut usize,
) {
    if count == 0 {
        return;
    }
    if let Some(existing) = histogram.get_mut(&key) {
        *existing += count;
        return;
    }
    if histogram.len() < SURVEY_DISTINCT {
        histogram.insert(key, count);
        return;
    }
    // Evict the least frequent key when the new key is more frequent than it.
    let least = histogram
        .iter()
        .min_by_key(|(_, count)| **count)
        .map(|(key, count)| (*key, *count));
    match least {
        Some((victim, victim_count)) if victim_count < count => {
            histogram.remove(&victim);
            histogram.insert(key, count);
            *dropped += 1;
        }
        _ => *dropped += 1,
    }
}

/// The unresolved values a document's records hold, by complete type word and
/// by the reason, with bounded evidence for each: the storage extents it was
/// stored in, its auxiliary words, its owning structures and sample bytes.
///
/// The walk follows embedded records and the records an inline array holds, so
/// a value is counted where it is stored and once. A map's entries are links
/// into a block, whose records the walk reaches where they are stored.
pub fn unresolved_fields(document: &Document) -> BTreeMap<(u32, &'static str), UnresolvedEvidence> {
    unresolved_in_contents(document.blocks.iter().map(|block| &block.content))
}

/// The same survey over any sequence of blocks' contents, so the resource form
/// reports its values by the same rule as the container form.
pub fn unresolved_in_contents<'a>(
    contents: impl IntoIterator<Item = &'a Content>,
) -> BTreeMap<(u32, &'static str), UnresolvedEvidence> {
    let mut words = BTreeMap::new();
    for content in contents {
        if let Content::Records { records, .. } = content {
            for record in records {
                survey_record(record, &mut words);
            }
        }
    }
    words
}

fn survey_record(record: &Record, words: &mut BTreeMap<(u32, &'static str), UnresolvedEvidence>) {
    for value in &record.fields {
        survey_value(value, record.structure, words);
    }
}

fn survey_value(
    field_value: &FieldValue,
    owner: u32,
    words: &mut BTreeMap<(u32, &'static str), UnresolvedEvidence>,
) {
    match &field_value.value {
        Value::Unresolved {
            code,
            upper,
            auxiliary,
            category,
            raw,
        } => {
            let word = (u32::from(*upper) << 16) | u32::from(*code);
            let sample = UnresolvedSample {
                structure: owner,
                field: field_value.field.name,
                offset: field_value.field.offset,
                extent: field_value.extent,
                auxiliary: *auxiliary,
                raw_len: raw.len() as u32,
                raw: raw.iter().copied().take(SURVEY_BYTES).collect(),
            };
            words.entry((word, *category)).or_default().note(sample);
        }
        Value::Structure(inner) => survey_record(inner, words),
        Value::Array(array) => {
            if let Ok(ArrayElements::Records { records }) = &array.elements {
                for inner in records {
                    survey_record(inner, words);
                }
            }
        }
        _ => {}
    }
}

/// One opaque representation a document holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpaqueField {
    pub fields: usize,
    pub width: u32,
    pub evidence: WidthEvidence,
}

/// The opaque values a document holds, by complete type word.
///
/// An opaque value has an established stored width and no established meaning.
/// It is reported apart from a value whose width is not established: the first
/// is a boundary, the second is a gap.
pub fn opaque_fields(document: &Document) -> BTreeMap<u32, OpaqueField> {
    opaque_in_contents(document.blocks.iter().map(|block| &block.content))
}

/// The same survey over any sequence of blocks' contents.
pub fn opaque_in_contents<'a>(
    contents: impl IntoIterator<Item = &'a Content>,
) -> BTreeMap<u32, OpaqueField> {
    let mut words = BTreeMap::new();
    for content in contents {
        if let Content::Records { records, .. } = content {
            for record in records {
                survey_opaque_record(record, &mut words);
            }
        }
    }
    words
}

fn survey_opaque_record(record: &Record, words: &mut BTreeMap<u32, OpaqueField>) {
    for field in &record.fields {
        match &field.value {
            Value::Opaque {
                code,
                upper,
                width,
                evidence,
                ..
            } => {
                let word = (u32::from(*upper) << 16) | u32::from(*code);
                let entry = words.entry(word).or_insert(OpaqueField {
                    fields: 0,
                    width: *width,
                    evidence: *evidence,
                });
                entry.fields += 1;
            }
            Value::Structure(inner) => survey_opaque_record(inner, words),
            Value::Array(array) => {
                if let Ok(ArrayElements::Records { records }) = &array.elements {
                    for inner in records {
                        survey_opaque_record(inner, words);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Every stored field value a document holds, by complete type word and by the
/// representation the decoder read it as. Descriptors occupy no storage and are
/// not counted. The walk follows embedded records and inline records, so a value
/// is counted once, where it is stored.
pub fn field_kinds(document: &Document) -> BTreeMap<u32, BTreeMap<&'static str, usize>> {
    field_kinds_in_contents(document.blocks.iter().map(|block| &block.content))
}

/// The same survey over any sequence of blocks' contents.
pub fn field_kinds_in_contents<'a>(
    contents: impl IntoIterator<Item = &'a Content>,
) -> BTreeMap<u32, BTreeMap<&'static str, usize>> {
    let mut words = BTreeMap::new();
    for content in contents {
        if let Content::Records { records, .. } = content {
            for record in records {
                survey_kinds_record(record, &mut words);
            }
        }
    }
    words
}

fn survey_kinds_record(record: &Record, words: &mut BTreeMap<u32, BTreeMap<&'static str, usize>>) {
    for field in &record.fields {
        if field.field.is_descriptor() {
            continue;
        }
        let word = field.field.type_word;
        *words
            .entry(word)
            .or_default()
            .entry(field.value.kind())
            .or_insert(0) += 1;
        match &field.value {
            Value::Structure(inner) => survey_kinds_record(inner, words),
            Value::Array(array) => {
                if let Ok(ArrayElements::Records { records }) = &array.elements {
                    for inner in records {
                        survey_kinds_record(inner, words);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The container failures by stable category, for a report or a document.
pub fn container_faults_json(faults: &[usize; ContainerFaultKind::COUNT]) -> Json {
    let mut object = serde_json::Map::new();
    for kind in ContainerFaultKind::ALL {
        let count = faults[kind.index()];
        if count > 0 {
            object.insert(kind.category().to_string(), json!(count));
        }
    }
    Json::Object(object)
}

pub(crate) fn hash32(value: u32) -> String {
    format!("0x{value:08X}")
}

pub(crate) fn hash64(value: u64) -> String {
    format!("0x{value:016X}")
}

pub(crate) fn bytes_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// A block kept as stored: its element width is established, its element value
/// is not read, and its bytes are preserved at that width.
pub(crate) struct KeptWords<'a> {
    pub code: u16,
    pub width: u32,
    pub evidence: WidthEvidence,
    pub total: u32,
    pub bytes: &'a [u8],
}

/// A block of array headers.
pub(crate) struct KeptHeaders<'a> {
    pub code: u16,
    pub evidence: WidthEvidence,
    pub total: u32,
    pub headers: &'a [ArrayHeader],
}

/// The JSON of a block whose element width is established and whose element
/// value is not: the count and the width of the prefix are stated, and the
/// prefix is shown as stored. Shared by both forms, so the two views of one
/// pool cannot disagree.
pub(crate) fn words_json(document: &mut Json, kept: &KeptWords<'_>, full: bool) {
    document["kind"] = json!("elements");
    document["elementType"] = json!(format!("0x{:04X}", kept.code));
    document["width"] = json!(kept.width);
    document["widthEvidence"] = json!(kept.evidence.name());
    document["total"] = json!(kept.total);
    document["decoded"] = json!(element_total(kept.bytes, kept.width));
    document["valueKind"] = json!("not established");
    if full {
        document["first"] = json!(
            elements_of(kept.bytes, kept.width)
                .map(bytes_hex)
                .collect::<Vec<String>>()
        );
    }
}

/// The JSON of an array-header pool. Every header states its count, the same
/// capacity, and the reference its elements start at.
pub(crate) fn headers_json(document: &mut Json, kept: &KeptHeaders<'_>, full: bool) {
    document["kind"] = json!("array_headers");
    document["elementType"] = json!(format!("0x{:04X}", kept.code));
    document["width"] = json!(16);
    document["widthEvidence"] = json!(kept.evidence.name());
    document["total"] = json!(kept.total);
    document["decoded"] = json!(kept.headers.len());
    if full {
        document["headers"] = json!(
            kept.headers
                .iter()
                .map(|header| json!({
                    "count": header.count,
                    "capacity": header.capacity,
                    "reference": hash64(header.reference),
                    "block": header.reference & 0xf_ffff,
                    "offset": header.reference >> 20,
                }))
                .collect::<Vec<Json>>()
        );
    }
}

/// The XML attributes and children of a block kept as stored. `opened` says the
/// element was left open, so the caller closes it.
pub(crate) fn words_xml(
    out: &mut String,
    kept: &KeptWords<'_>,
    depth: usize,
    include: bool,
) -> bool {
    attribute(out, "kind", "elements");
    attribute(out, "elementType", format!("0x{:04X}", kept.code));
    attribute(out, "width", kept.width);
    attribute(out, "widthEvidence", kept.evidence.name());
    attribute(out, "total", kept.total);
    attribute(out, "decoded", element_total(kept.bytes, kept.width));
    attribute(out, "valueKind", "not established");
    if !include || kept.bytes.is_empty() {
        return false;
    }
    out.push_str(">\n");
    for chunk in elements_of(kept.bytes, kept.width) {
        open(out, "entry", depth);
        attribute(out, "bytes", bytes_hex(chunk));
        out.push_str("/>\n");
    }
    true
}

/// The XML attributes and children of an array-header pool.
pub(crate) fn headers_xml(
    out: &mut String,
    kept: &KeptHeaders<'_>,
    depth: usize,
    include: bool,
) -> bool {
    attribute(out, "kind", "array_headers");
    attribute(out, "elementType", format!("0x{:04X}", kept.code));
    attribute(out, "width", 16);
    attribute(out, "widthEvidence", kept.evidence.name());
    attribute(out, "total", kept.total);
    attribute(out, "decoded", kept.headers.len());
    if !include || kept.headers.is_empty() {
        return false;
    }
    out.push_str(">\n");
    for header in kept.headers {
        open(out, "header", depth);
        attribute(out, "count", header.count);
        attribute(out, "capacity", header.capacity);
        attribute(out, "reference", hash64(header.reference));
        attribute(out, "block", header.reference & 0xf_ffff);
        attribute(out, "offset", header.reference >> 20);
        out.push_str("/>\n");
    }
    true
}

/// How many whole elements `bytes` holds at `width`.
pub(crate) fn element_total(bytes: &[u8], width: u32) -> usize {
    if width == 0 {
        0
    } else {
        bytes.len() / width as usize
    }
}

/// The first few elements of a block kept as stored, so a report shows the
/// shape without carrying the whole block.
fn elements_of(bytes: &[u8], width: u32) -> impl Iterator<Item = &[u8]> {
    let width = width.max(1) as usize;
    bytes.chunks_exact(width).take(8)
}

/// One candidate text as a document of its own: the spelling, the sources that
/// offered it and whether any source independently established it.
pub(crate) fn candidate_json(candidate: &Candidate) -> Json {
    let sources: Vec<&str> = candidate
        .sources
        .iter()
        .map(|source| source.name())
        .collect();
    let mut value = json!({
        "name": candidate.text,
        "sources": sources,
        "verified": candidate.verified(),
    });
    if let Some(basis) = &candidate.basis {
        value["basis"] = json!(basis);
    }
    value
}

/// The candidates a catalog offers for a hash, as a document of its own.
///
/// The four states stay apart: `unresolved`, `unique`, `ambiguous` and
/// `verified`. A `unique` candidate reproduces the hash; it is not a confirmed
/// original identifier. Only `verified` carries an adjudicated basis. This is
/// a version 2 document: version 1 reported `resolved` and could not tell a
/// unique preimage from an established identity.
pub(crate) fn named(names: &Catalog, hash: u32) -> Json {
    match names.resolve(hash) {
        NameResolution::Unresolved => json!({ "status": "unresolved" }),
        NameResolution::Unique(candidate) => json!({
            "status": "unique",
            "name": candidate.text,
            "sources": candidate.sources.iter().map(|source| source.name()).collect::<Vec<&str>>(),
            "verified": false,
        }),
        NameResolution::Verified {
            candidate,
            alternatives,
        } => {
            let mut value = json!({
                "status": "verified",
                "name": candidate.text,
                "sources": candidate.sources.iter().map(|source| source.name()).collect::<Vec<&str>>(),
                "verified": true,
                "basis": candidate.basis,
                "alternatives": alternatives,
            });
            if alternatives > 0 {
                // An established identity never hides a competing preimage.
                value["candidates"] = json!(
                    names
                        .lookup(hash)
                        .iter()
                        .map(candidate_json)
                        .collect::<Vec<Json>>()
                );
            }
            value
        }
        NameResolution::Ambiguous(candidates) => json!({
            "status": "ambiguous",
            "names": candidates.iter().map(|candidate| candidate.text.as_str()).collect::<Vec<&str>>(),
            "candidates": candidates.iter().map(candidate_json).collect::<Vec<Json>>(),
        }),
    }
}

/// The type name of a type code the schema establishes, or `None`.
pub(crate) fn type_name(code: u16, upper: u16) -> Option<&'static str> {
    lforge_rage9::psin::pso::type_width(code, upper)?;
    Some(match code {
        0x01 => "bool",
        0x05 => "structure",
        0x07 => "reference",
        0x08 => "u64",
        0x10 => "i8",
        0x11 => "u8",
        0x12 => "i16",
        0x13 => "u16",
        0x15 => "u32",
        0x16 => "i32",
        0x20 => "f16",
        0x21 => "f32",
        0x32 => "vec3",
        0x33 => "vec4",
        0x34 => "vec4",
        0x44 => "text",
        0x4a => "hash32",
        0x4d => "hash64",
        0x4f => "id",
        0x50 => "inline_array",
        0x52 => "array",
        0x5c => "array",
        0x60 => "enum8",
        0x62 => "enum32",
        0x65 => "bitset",
        0x71 => "map",
        0x75 => "map",
        _ => return None,
    })
}

pub(crate) fn field_json(field: &Field) -> Json {
    json!({
        "name": hash32(field.name),
        "offset": field.offset,
        "type": format!("0x{:04X}", field.code()),
        "upper": field.upper(),
        "typeName": type_name(field.code(), field.upper()),
        "auxiliary": hash32(field.auxiliary),
        "descriptor": field.is_descriptor(),
    })
}

pub(crate) fn structure_json(structure: &Structure, names: &Catalog) -> Json {
    json!({
        "name": hash32(structure.name),
        "nameCandidates": named(names, structure.name),
        "signature": hash32(structure.signature),
        "flags": hash32(structure.flags),
        "size": structure.size,
        "fields": structure.fields.iter().map(|field| {
            let mut value = field_json(field);
            value["nameCandidates"] = named(names, field.name);
            value["extent"] = json!(structure.extent(field));
            value
        }).collect::<Vec<Json>>(),
    })
}

pub(crate) fn target_json(target: &Target, names: &Catalog) -> Json {
    json!({
        "block": target.block,
        "record": target.record,
        "offset": target.offset,
        "structure": hash32(target.structure),
        "structureCandidates": named(names, target.structure),
    })
}

pub(crate) fn fault_text(fault: ReferenceFault) -> &'static str {
    match fault {
        ReferenceFault::BlockOutside => "block_outside",
        ReferenceFault::NoStructure => "no_structure",
        ReferenceFault::NotARecord => "not_a_record",
    }
}

pub(crate) fn reference_json(reference: &Reference, names: &Catalog) -> Json {
    if reference.is_null() {
        return json!({ "word": hash64(0), "null": true });
    }
    match (reference.target, reference.fault) {
        (Some(target), _) => json!({
            "word": hash64(reference.word),
            "target": target_json(&target, names),
        }),
        (None, Some(fault)) => json!({
            "word": hash64(reference.word),
            "fault": fault_text(fault),
            "reason": fault.text(),
        }),
        (None, None) => json!({ "word": hash64(reference.word) }),
    }
}

pub(crate) fn resolution_json(resolution: Resolution, word: u64) -> Json {
    match resolution {
        Resolution::Null => json!({ "word": hash64(word), "null": true }),
        Resolution::Located(location) => json!({
            "word": hash64(word),
            "block": location.block,
            "offset": location.offset,
            "blockLength": location.len,
        }),
        Resolution::Fault(fault) => json!({
            "word": hash64(word),
            "fault": fault_text(fault),
            "reason": fault.text(),
        }),
    }
}

pub(crate) fn enum_json(value: &EnumValueMatch, names: &Catalog) -> Json {
    json!({
        "kind": "enum",
        "value": value.value,
        "enumeration": hash32(value.enumeration),
        "enumerationCandidates": named(names, value.enumeration),
        "defined": value.defined,
        "matches": value.matches.iter().map(|member| json!({
            "value": member.value,
            "name": hash32(member.name),
            "nameCandidates": named(names, member.name),
        })).collect::<Vec<Json>>(),
    })
}

pub(crate) fn scalar_json(scalar: &Scalar, names: &Catalog) -> Json {
    let mut value = json!({
        "kind": "scalar",
        "type": scalar.type_name(),
    });
    match scalar {
        Scalar::Bool(inner) => value["value"] = json!(inner),
        Scalar::I8(inner) => value["value"] = json!(inner),
        Scalar::U8(inner) => value["value"] = json!(inner),
        Scalar::I16(inner) => value["value"] = json!(inner),
        Scalar::U16(inner) => value["value"] = json!(inner),
        Scalar::U32(inner) => value["value"] = json!(inner),
        Scalar::I32(inner) => value["value"] = json!(inner),
        Scalar::U64(inner) => value["value"] = json!(inner),
        Scalar::F16(inner) | Scalar::F32(inner) if !inner.is_finite() => {
            // A JSON number cannot carry these, and `null` alone would read as
            // "no value", so the reading is spelled beside it.
            value["value"] = Json::Null;
            value["valueText"] = json!(float_text(f64::from(*inner)));
        }
        Scalar::F16(inner) | Scalar::F32(inner) => value["value"] = json!(inner),
        Scalar::Hash32(inner) => {
            value["value"] = json!(hash32(*inner));
            value["valueCandidates"] = named(names, *inner);
        }
        Scalar::Hash64(inner) => value["value"] = json!(hash64(*inner)),
        Scalar::Vector { values, count } => {
            let shown: Vec<f32> = values[..usize::from(*count)].to_vec();
            value["value"] = json!(shown);
        }
    }
    value
}

/// The reading of a number a JSON number cannot carry: `NaN`, `Infinity` or
/// `-Infinity`. Every finite number reads as itself.
fn float_text(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_string()
    } else if value == f64::INFINITY {
        "Infinity".to_string()
    } else if value == f64::NEG_INFINITY {
        "-Infinity".to_string()
    } else {
        value.to_string()
    }
}

pub(crate) fn scalar_text(scalar: &Scalar) -> String {
    match scalar {
        Scalar::Bool(inner) => inner.to_string(),
        Scalar::I8(inner) => inner.to_string(),
        Scalar::U8(inner) => inner.to_string(),
        Scalar::I16(inner) => inner.to_string(),
        Scalar::U16(inner) => inner.to_string(),
        Scalar::U32(inner) => inner.to_string(),
        Scalar::I32(inner) => inner.to_string(),
        Scalar::U64(inner) => inner.to_string(),
        Scalar::F16(inner) | Scalar::F32(inner) => float_text(f64::from(*inner)),
        Scalar::Hash32(inner) => hash32(*inner),
        Scalar::Hash64(inner) => hash64(*inner),
        Scalar::Vector { values, count } => values[..usize::from(*count)]
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<String>>()
            .join(","),
    }
}

/// The failure of one container, as JSON. The category is the stable key a
/// report aggregates by; the detail carries the numbers of the one occurrence.
pub(crate) fn fault_json(fault: &ContainerFault) -> Json {
    json!({
        "category": fault.category(),
        "detail": fault.detail,
        "error": fault.to_string(),
    })
}

pub(crate) fn array_json(
    elements: &Result<ArrayElements, ContainerFault>,
    names: &Catalog,
) -> Json {
    match elements {
        Err(fault) => fault_json(fault),
        Ok(ArrayElements::Structure {
            structure,
            stride,
            links,
        }) => json!({
            "type": "structure",
            "structure": hash32(*structure),
            "structureCandidates": named(names, *structure),
            "stride": stride,
            "links": links.iter().map(|link| json!({
                "index": link.index,
                "block": link.target.block,
                "offset": link.target.offset,
                "record": link.target.record,
            })).collect::<Vec<Json>>(),
        }),
        Ok(ArrayElements::Reference { links }) => json!({
            "type": "reference",
            "links": links.iter().map(|reference| reference_json(reference, names)).collect::<Vec<Json>>(),
        }),
        Ok(ArrayElements::Records { records }) => json!({
            "type": "records",
            "records": records.iter().map(|record| record_json(record, names)).collect::<Vec<Json>>(),
        }),
        Ok(ArrayElements::Scalars { code, values }) => json!({
            "type": "scalars",
            "elementType": format!("0x{code:04X}"),
            "values": values.iter().map(|scalar| scalar_json(scalar, names)).collect::<Vec<Json>>(),
        }),
        Ok(ArrayElements::Hash32 { values }) => json!({
            "type": "hash32",
            "values": values.iter().map(|value| json!({
                "value": hash32(*value),
                "candidates": named(names, *value),
            })).collect::<Vec<Json>>(),
        }),
        Ok(ArrayElements::Enum32 {
            enumeration,
            values,
        }) => json!({
            "type": "enum32",
            "enumeration": hash32(*enumeration),
            "enumerationCandidates": named(names, *enumeration),
            "values": values,
        }),
        Ok(ArrayElements::Kept {
            code,
            width,
            evidence,
            bytes,
        }) => json!({
            "type": "kept",
            "elementType": format!("0x{code:04X}"),
            "width": width,
            "widthEvidence": evidence.name(),
            "kept": element_total(bytes, *width),
            "bytes": bytes_hex(bytes),
            "note": "the element stride is established and the element value is not; the bytes are kept",
        }),
        Ok(ArrayElements::Empty { word }) => json!({
            "type": "empty",
            "elementType": format!("0x{:04X}", word & 0xffff),
            "elementWord": hash32(*word),
            "elements": 0,
            "note": "the array states no elements, so it holds no value; the element type is kept as stored",
        }),
    }
}

pub(crate) fn value_json(value: &Value, names: &Catalog) -> Json {
    match value {
        Value::Scalar(scalar) => scalar_json(scalar, names),
        Value::Enum(inner) => enum_json(inner, names),
        Value::Structure(record) => {
            let mut document = record_json(record, names);
            document["kind"] = json!("structure");
            document
        }
        Value::Reference(reference) => {
            let mut document = reference_json(reference, names);
            document["kind"] = json!("reference");
            document
        }
        Value::Array(array) => json!({
            "kind": "array",
            "descriptor": array.descriptor,
            "count": array.span.count,
            "capacity": array.span.capacity,
            "tail": array.span.tail,
            "reference": resolution_json(array.span.resolution, array.span.word),
            "elements": array_json(&array.elements, names),
        }),
        Value::Map(map) => json!({
            "kind": "map",
            "keyDescriptor": map.key_descriptor,
            "valueDescriptor": map.value_descriptor,
            "count": map.span.count,
            "capacity": map.span.capacity,
            "tail": map.span.tail,
            "reference": resolution_json(map.span.resolution, map.span.word),
            "entries": match &map.entries {
                Err(fault) => fault_json(fault),
                Ok(entries) => json!({
                    "structure": hash32(entries.structure),
                    "structureCandidates": named(names, entries.structure),
                    "stride": entries.stride,
                    "links": entries.links.iter().map(|link| json!({
                        "index": link.index,
                        "block": link.target.block,
                        "offset": link.target.offset,
                        "record": link.target.record,
                        "decoded": link.decoded,
                    })).collect::<Vec<Json>>(),
                    "available": entries.available,
                    "unavailable": entries.unavailable,
                }),
            },
        }),
        Value::Bitset(bitset) => json!({
            "kind": "bitset",
            "bitsLow64": hash64(bitset.bits()),
            "bitsWide": bitset.is_wide(),
            "bytes": bytes_hex(&bitset.bytes),
            "width": bitset.width,
            "lane": bitset.lane,
            "bitCount": bitset.bit_count,
            "enumeration": hash32(bitset.enumeration),
            "enumerationCandidates": named(names, bitset.enumeration),
            "note": "bitsLow64 is the value's low 64 bits; bytes holds every stored byte and is the whole value",
        }),
        Value::Text(text) => {
            let mut document = json!({
                "kind": "text",
                "word": hash64(text.word),
                "reference": resolution_json(text.resolution, text.word),
            });
            match &text.text {
                Ok(value) => document["text"] = json!(value),
                Err(reason) => {
                    document["text"] = Json::Null;
                    document["note"] = json!(reason);
                }
            }
            document
        }
        Value::TextSlot { raw } => json!({
            "kind": "text_slot",
            "bytes": bytes_hex(raw),
            "note": "16 bytes whose text storage is not established",
        }),
        Value::Descriptor {
            code,
            upper,
            auxiliary,
        } => json!({
            "kind": "descriptor",
            "type": format!("0x{code:04X}"),
            "upper": upper,
            "typeName": type_name(*code, *upper),
            "auxiliary": hash32(*auxiliary),
            "note": "array or map element descriptor; no storage",
        }),
        Value::Unresolved {
            code,
            upper,
            auxiliary,
            category,
            raw,
        } => json!({
            "kind": "unresolved",
            "type": format!("0x{code:04X}"),
            "upper": upper,
            "typeName": type_name(*code, *upper),
            "category": category,
            "auxiliary": hash32(*auxiliary),
            "bytes": bytes_hex(raw),
            "note": "the value is not read; the bytes of its storage extent are kept",
        }),
        Value::Opaque {
            code,
            upper,
            auxiliary,
            width,
            evidence,
            raw,
        } => json!({
            "kind": "opaque",
            "type": format!("0x{code:04X}"),
            "upper": upper,
            "typeName": type_name(*code, *upper),
            "auxiliary": hash32(*auxiliary),
            "width": width,
            "widthEvidence": evidence.name(),
            "bytes": bytes_hex(raw),
            "note": "the stored width is established; the value's meaning is not",
        }),
    }
}

pub(crate) fn record_json(record: &Record, names: &Catalog) -> Json {
    json!({
        "offset": record.offset,
        "structure": hash32(record.structure),
        "fields": record.fields.iter().map(|field_value| {
            let mut document = field_json(&field_value.field);
            document["nameCandidates"] = named(names, field_value.field.name);
            document["extent"] = json!(field_value.extent);
            document["value"] = value_json(&field_value.value, names);
            document
        }).collect::<Vec<Json>>(),
    })
}

pub(crate) fn entries_json(entries: &[PoolEntry], names: &Catalog) -> Vec<Json> {
    entries
        .iter()
        .map(|entry| match entry {
            PoolEntry::Text(text) => json!(text),
            PoolEntry::Bytes(bytes) => json!({ "bytes": bytes_hex(bytes) }),
            PoolEntry::Hash32(value) => json!({
                "value": hash32(*value),
                "candidates": named(names, *value),
            }),
            PoolEntry::Reference(word) => json!(hash64(*word)),
            PoolEntry::Word32(word) => json!(format!("0x{word:08X}")),
            PoolEntry::Word64(word) => json!(hash64(*word)),
            PoolEntry::Word128(bytes) => json!(bytes_hex(bytes)),
        })
        .collect()
}

fn block_json(block: &lforge_rage9::psin::pso::Block, names: &Catalog, full: bool) -> Json {
    // A block's type word names a structure only for a records block, and that
    // name is already reported as `structureCandidates`. A pool kind and a
    // bare type code are not schema identifiers, so nothing here resolves them.
    let mut document = json!({
        "index": block.index,
        "type": hash32(block.id),
        "offset": block.offset,
        "length": block.len,
    });
    match &block.content {
        Content::Records {
            structure,
            stride,
            total,
            records,
        } => {
            document["kind"] = json!("records");
            document["structure"] = json!(hash32(*structure));
            document["structureCandidates"] = named(names, *structure);
            document["stride"] = json!(stride);
            document["total"] = json!(total);
            document["decoded"] = json!(records.len());
            if full {
                document["records"] = json!(
                    records
                        .iter()
                        .map(|record| record_json(record, names))
                        .collect::<Vec<Json>>()
                );
            }
        }
        Content::Pool {
            kind,
            total,
            entries,
        } => {
            document["kind"] = json!("pool");
            document["pool"] = json!(kind.name());
            document["total"] = json!(total);
            document["decoded"] = json!(entries.len());
            if full {
                document["entries"] = json!(entries_json(entries, names));
            }
        }
        Content::Elements {
            code,
            width,
            evidence,
            total,
            entries,
        } => {
            document["kind"] = json!("elements");
            document["elementType"] = json!(format!("0x{code:04X}"));
            document["width"] = json!(width);
            document["widthEvidence"] = json!(evidence.name());
            document["total"] = json!(total);
            document["decoded"] = json!(entries.len());
            if full {
                document["entries"] = json!(
                    entries
                        .iter()
                        .map(|scalar| scalar_json(scalar, names))
                        .collect::<Vec<Json>>()
                );
            }
        }
        Content::Words {
            code,
            width,
            evidence,
            total,
            bytes,
        } => words_json(
            &mut document,
            &KeptWords {
                code: *code,
                width: *width,
                evidence: *evidence,
                total: *total,
                bytes,
            },
            full,
        ),
        Content::ArrayHeaders {
            code,
            evidence,
            total,
            headers,
        } => headers_json(
            &mut document,
            &KeptHeaders {
                code: *code,
                evidence: *evidence,
                total: *total,
                headers,
            },
            full,
        ),
        Content::Unsupported { reason, .. } => {
            document["kind"] = json!("unsupported");
            document["reason"] = json!(reason);
        }
    }
    document
}

/// The decoded container as a JSON document.
pub fn document_json(document: &Document, names: &Catalog, sample: usize) -> Json {
    let counts = counts(document);
    // One status rule, stated by the decoder: a second derivation here could
    // disagree with it about the same document.
    let status = document.status();
    let structures: Vec<Json> = document
        .structures
        .iter()
        .map(|structure| structure_json(structure, names))
        .collect();
    let enums: Vec<Json> = document
        .enums
        .iter()
        .map(|enumeration| {
            json!({
                "name": hash32(enumeration.name),
                "nameCandidates": named(names, enumeration.name),
                "signature": hash32(enumeration.signature),
                "values": enumeration.values.iter().map(|value| json!({
                    "value": value.value,
                    "name": hash32(value.name),
                    "nameCandidates": named(names, value.name),
                })).collect::<Vec<Json>>(),
            })
        })
        .collect();
    let blocks: Vec<Json> = document
        .blocks
        .iter()
        .enumerate()
        .map(|(index, block)| block_json(block, names, index < sample))
        .collect();
    let roots: Vec<Json> = document
        .roots()
        .iter()
        .map(|name| {
            json!({
                "structure": hash32(*name),
                "structureCandidates": named(names, *name),
            })
        })
        .collect();
    json!({
        "format": "pso",
        "status": status,
        "header": document.header.map(|header| json!({
            "objectType": header.object_type,
            "roots": header.roots,
            "structures": header.structures,
            "enums": header.enums,
            "blocks": header.blocks,
            "countsMatch": document.header_matches(),
        })),
        "counts": counts_object(&counts, roots.len()),
        "rootStructures": roots,
        "structures": structures,
        "enums": enums,
        "blocks": blocks,
        "issues": document.issues,
        "names": {
            "indexed": names.len(),
            "note": "candidates come from the caller's name table; the stored hash stays the identity",
        },
        "limitations": [
            "a structure name stays the 32-bit hash the schema stores; no name replaces it",
            "a field whose type has no established width keeps its type word and bytes",
            "an enumeration member is matched by value; the table does not establish signedness",
            "array and map length and capacity are reported separately, as stored",
        ],
    })
}

/// The name attributes of one element. The stored hash stays the `name`
/// attribute; a candidate is added beside it, so a reader can always tell the
/// identity from the evidence. An ambiguous hash carries its count only: XML
/// has no array and a joined list could not be split again.
pub(crate) fn name_attributes(out: &mut String, names: &Catalog, hash: u32) {
    match names.resolve(hash) {
        NameResolution::Unresolved => {}
        NameResolution::Unique(candidate) => {
            attribute(out, "nameStatus", "unique");
            attribute(out, "resolvedName", &candidate.text);
            attribute(out, "nameSources", source_list(candidate));
        }
        NameResolution::Verified {
            candidate,
            alternatives,
        } => {
            attribute(out, "nameStatus", "verified");
            attribute(out, "resolvedName", &candidate.text);
            attribute(out, "nameSources", source_list(candidate));
            if let Some(basis) = &candidate.basis {
                attribute(out, "nameBasis", basis);
            }
            if alternatives > 0 {
                attribute(out, "nameAlternatives", alternatives);
            }
        }
        NameResolution::Ambiguous(candidates) => {
            attribute(out, "nameStatus", "ambiguous");
            attribute(out, "nameCount", candidates.len());
        }
    }
}

fn source_list(candidate: &Candidate) -> String {
    candidate
        .sources
        .iter()
        .map(|source| source.name())
        .collect::<Vec<&str>>()
        .join(",")
}

pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // A character XML 1.0 cannot carry has no character reference, so
            // it is spelled out; dropping it would hide that it was there.
            other if !is_xml_text(other) => {
                out.push_str(&format!("\\u{{{:X}}}", other as u32));
            }
            other => out.push(other),
        }
    }
    out
}

/// Whether XML 1.0 may carry `character` at all.
fn is_xml_text(character: char) -> bool {
    matches!(character,
        '\u{9}' | '\u{A}' | '\u{D}' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

pub(crate) fn attribute(out: &mut String, name: &str, value: impl std::fmt::Display) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    out.push_str(&escape(&value.to_string()));
    out.push('"');
}

pub(crate) fn open(out: &mut String, tag: &str, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
    out.push('<');
    out.push_str(tag);
}

pub(crate) fn close(out: &mut String, tag: &str, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
    out.push_str("</");
    out.push_str(tag);
    out.push_str(">\n");
}

pub(crate) fn field_attributes(document: &mut String, field: &Field) {
    attribute(document, "name", hash32(field.name));
    attribute(document, "offset", field.offset);
    attribute(document, "type", format!("0x{:04X}", field.code()));
    if field.upper() != 0 {
        attribute(document, "upper", field.upper());
    }
    if let Some(name) = type_name(field.code(), field.upper()) {
        attribute(document, "typeName", name);
    }
    if field.auxiliary != 0 {
        attribute(document, "auxiliary", hash32(field.auxiliary));
    }
}

pub(crate) fn array_attributes(document: &mut String, array: &lforge_rage9::psin::pso::ArrayValue) {
    attribute(document, "descriptor", array.descriptor);
    attribute(document, "count", array.span.count);
    attribute(document, "capacity", array.span.capacity);
    if array.span.tail != 0 {
        attribute(document, "tail", array.span.tail);
    }
    attribute(document, "word", hash64(array.span.word));
    if let Resolution::Located(location) = array.span.resolution {
        attribute(document, "block", location.block);
        attribute(document, "blockOffset", location.offset);
    }
    if let Resolution::Fault(fault) = array.span.resolution {
        attribute(document, "fault", fault_text(fault));
    }
}

pub(crate) fn value_xml(out: &mut String, value: &Value, names: &Catalog, depth: usize) {
    match value {
        Value::Scalar(scalar) => {
            open(out, "value", depth);
            attribute(out, "kind", "scalar");
            attribute(out, "type", scalar.type_name());
            match scalar {
                Scalar::Bool(inner) => attribute(out, "text", inner),
                Scalar::I8(inner) => attribute(out, "text", inner),
                Scalar::U8(inner) => attribute(out, "text", inner),
                Scalar::I16(inner) => attribute(out, "text", inner),
                Scalar::U16(inner) => attribute(out, "text", inner),
                Scalar::U32(inner) => attribute(out, "text", inner),
                Scalar::I32(inner) => attribute(out, "text", inner),
                Scalar::U64(inner) => attribute(out, "text", inner),
                Scalar::F16(inner) | Scalar::F32(inner) => attribute(out, "text", inner),
                Scalar::Hash32(inner) => attribute(out, "hash", hash32(*inner)),
                Scalar::Hash64(inner) => attribute(out, "hash", hash64(*inner)),
                Scalar::Vector { values, count } => {
                    let parts: Vec<String> = values[..usize::from(*count)]
                        .iter()
                        .map(ToString::to_string)
                        .collect();
                    attribute(out, "components", parts.join(","));
                }
            }
            out.push_str("/>\n");
        }
        Value::Enum(inner) => {
            open(out, "value", depth);
            attribute(out, "kind", "enum");
            attribute(out, "value", inner.value);
            attribute(out, "enumeration", hash32(inner.enumeration));
            attribute(out, "defined", inner.defined);
            if inner.matches.is_empty() {
                out.push_str("/>\n");
                return;
            }
            out.push_str(">\n");
            for member in &inner.matches {
                open(out, "member", depth + 1);
                attribute(out, "value", member.value);
                attribute(out, "name", hash32(member.name));
                out.push_str("/>\n");
            }
            close(out, "value", depth);
        }
        Value::Structure(record) => {
            open(out, "value", depth);
            attribute(out, "kind", "structure");
            attribute(out, "structure", hash32(record.structure));
            attribute(out, "offset", record.offset);
            out.push_str(">\n");
            for field_value in &record.fields {
                open(out, "field", depth + 1);
                field_attributes(out, &field_value.field);
                out.push_str(">\n");
                value_xml(out, &field_value.value, names, depth + 2);
                close(out, "field", depth + 1);
            }
            close(out, "value", depth);
        }
        Value::Reference(reference) => {
            open(out, "value", depth);
            attribute(out, "kind", "reference");
            attribute(out, "word", hash64(reference.word));
            match (reference.target, reference.fault) {
                (Some(target), _) => {
                    attribute(out, "block", target.block);
                    attribute(out, "record", target.record);
                    attribute(out, "blockOffset", target.offset);
                    attribute(out, "structure", hash32(target.structure));
                }
                (None, Some(fault)) => attribute(out, "fault", fault_text(fault)),
                (None, None) => attribute(out, "null", true),
            }
            out.push_str("/>\n");
        }
        Value::Array(array) => {
            open(out, "value", depth);
            attribute(out, "kind", "array");
            array_attributes(out, array);
            out.push_str(">\n");
            match &array.elements {
                Err(fault) => {
                    open(out, "error", depth + 1);
                    attribute(out, "category", fault.category());
                    out.push('>');
                    out.push_str(&escape(&fault.detail));
                    out.push_str("</error>\n");
                }
                Ok(ArrayElements::Hash32 { values }) => {
                    for value in values {
                        open(out, "element", depth + 1);
                        attribute(out, "hash", hash32(*value));
                        out.push_str("/>\n");
                    }
                }
                Ok(ArrayElements::Enum32 { values, .. }) => {
                    for value in values {
                        open(out, "element", depth + 1);
                        attribute(out, "value", value);
                        out.push_str("/>\n");
                    }
                }
                Ok(ArrayElements::Structure { links, .. }) => {
                    for link in links {
                        open(out, "element", depth + 1);
                        attribute(out, "index", link.index);
                        attribute(out, "block", link.target.block);
                        attribute(out, "record", link.target.record);
                        attribute(out, "blockOffset", link.target.offset);
                        out.push_str("/>\n");
                    }
                }
                Ok(ArrayElements::Reference { links }) => {
                    for reference in links {
                        open(out, "element", depth + 1);
                        attribute(out, "word", hash64(reference.word));
                        match (reference.target, reference.fault) {
                            (Some(target), _) => {
                                attribute(out, "block", target.block);
                                attribute(out, "record", target.record);
                                attribute(out, "structure", hash32(target.structure));
                            }
                            (None, Some(fault)) => attribute(out, "fault", fault_text(fault)),
                            (None, None) => attribute(out, "null", true),
                        }
                        out.push_str("/>\n");
                    }
                }
                Ok(ArrayElements::Records { records }) => {
                    for record in records {
                        record_xml(out, record, names, depth + 1);
                    }
                }
                Ok(ArrayElements::Scalars { code, values }) => {
                    for value in values {
                        open(out, "element", depth + 1);
                        attribute(out, "type", format!("0x{code:04X}"));
                        attribute(out, "typeName", value.type_name());
                        attribute(out, "text", scalar_text(value));
                        out.push_str("/>\n");
                    }
                }
                Ok(ArrayElements::Empty { word }) => {
                    attribute(out, "elementType", format!("0x{:04X}", word & 0xffff));
                    attribute(out, "elementWord", hash32(*word));
                    attribute(out, "elements", 0);
                }
                Ok(ArrayElements::Kept {
                    code,
                    width,
                    evidence,
                    bytes,
                }) => {
                    attribute(out, "elementType", format!("0x{code:04X}"));
                    attribute(out, "width", *width);
                    attribute(out, "widthEvidence", evidence.name());
                    attribute(out, "valueKind", "not established");
                    for chunk in bytes.chunks_exact((*width).max(1) as usize) {
                        open(out, "element", depth + 1);
                        attribute(out, "bytes", bytes_hex(chunk));
                        out.push_str("/>\n");
                    }
                }
            }
            close(out, "value", depth);
        }
        Value::Map(map) => {
            open(out, "value", depth);
            attribute(out, "kind", "map");
            attribute(out, "keyDescriptor", map.key_descriptor);
            attribute(out, "valueDescriptor", map.value_descriptor);
            attribute(out, "count", map.span.count);
            attribute(out, "capacity", map.span.capacity);
            attribute(out, "word", hash64(map.span.word));
            match &map.entries {
                Err(fault) => {
                    attribute(out, "category", fault.category());
                    attribute(out, "error", fault.detail.clone());
                    out.push_str("/>\n");
                }
                Ok(entries) => {
                    attribute(out, "structure", hash32(entries.structure));
                    attribute(out, "stride", entries.stride);
                    out.push_str(">\n");
                    for link in &entries.links {
                        open(out, "entry", depth + 1);
                        attribute(out, "index", link.index);
                        attribute(out, "block", link.target.block);
                        attribute(out, "offset", link.target.offset);
                        attribute(out, "record", link.target.record);
                        attribute(out, "decoded", link.decoded);
                        out.push_str("/>\n");
                    }
                    attribute(out, "available", entries.available);
                    attribute(out, "unavailable", entries.unavailable);
                    close(out, "value", depth);
                }
            }
        }
        Value::Bitset(bitset) => {
            open(out, "value", depth);
            attribute(out, "kind", "bitset");
            attribute(out, "bitsLow64", hash64(bitset.bits()));
            attribute(out, "bitsWide", bitset.is_wide());
            attribute(out, "bytes", bytes_hex(&bitset.bytes));
            attribute(out, "width", bitset.width);
            attribute(out, "lane", bitset.lane);
            if let Some(count) = bitset.bit_count {
                attribute(out, "bitCount", count);
            }
            attribute(out, "enumeration", hash32(bitset.enumeration));
            out.push_str("/>\n");
        }
        Value::TextSlot { raw } => {
            open(out, "value", depth);
            attribute(out, "kind", "text_slot");
            attribute(out, "bytes", bytes_hex(raw));
            out.push_str("/>\n");
        }
        Value::Text(text) => {
            open(out, "value", depth);
            attribute(out, "kind", "text");
            attribute(out, "word", hash64(text.word));
            if let Resolution::Located(location) = text.resolution {
                attribute(out, "block", location.block);
                attribute(out, "blockOffset", location.offset);
            }
            if let Resolution::Fault(fault) = text.resolution {
                attribute(out, "fault", fault_text(fault));
            }
            match &text.text {
                Ok(value) => attribute(out, "text", value),
                Err(reason) => attribute(out, "note", reason),
            }
            out.push_str("/>\n");
        }
        Value::Descriptor {
            code,
            upper,
            auxiliary,
        } => {
            open(out, "value", depth);
            attribute(out, "kind", "descriptor");
            attribute(out, "type", format!("0x{code:04X}"));
            if *upper != 0 {
                attribute(out, "upper", upper);
            }
            attribute(out, "auxiliary", hash32(*auxiliary));
            out.push_str("/>\n");
        }
        Value::Unresolved {
            code,
            upper,
            auxiliary,
            category,
            raw,
        } => {
            open(out, "value", depth);
            attribute(out, "kind", "unresolved");
            attribute(out, "type", format!("0x{code:04X}"));
            if *upper != 0 {
                attribute(out, "upper", upper);
            }
            attribute(out, "category", *category);
            attribute(out, "auxiliary", hash32(*auxiliary));
            attribute(out, "bytes", bytes_hex(raw));
            out.push_str("/>\n");
        }
        Value::Opaque {
            code,
            upper,
            auxiliary,
            width,
            evidence,
            raw,
        } => {
            open(out, "value", depth);
            attribute(out, "kind", "opaque");
            attribute(out, "type", format!("0x{code:04X}"));
            if *upper != 0 {
                attribute(out, "upper", upper);
            }
            attribute(out, "auxiliary", hash32(*auxiliary));
            attribute(out, "width", *width);
            attribute(out, "widthEvidence", evidence.name());
            attribute(out, "bytes", bytes_hex(raw));
            out.push_str("/>\n");
        }
    }
}

pub(crate) fn record_xml(out: &mut String, record: &Record, names: &Catalog, depth: usize) {
    open(out, "record", depth);
    attribute(out, "offset", record.offset);
    attribute(out, "structure", hash32(record.structure));
    out.push_str(">\n");
    for field_value in &record.fields {
        open(out, "field", depth + 1);
        field_attributes(out, &field_value.field);
        // The JSON view of the same instance field states the name state, so
        // the XML view states it too rather than leaving the reader to match
        // the hash against the declaration section.
        name_attributes(out, names, field_value.field.name);
        if let Some(extent) = field_value.extent {
            attribute(out, "extent", extent);
        }
        out.push_str(">\n");
        value_xml(out, &field_value.value, names, depth + 2);
        close(out, "field", depth + 1);
    }
    close(out, "record", depth);
}

/// The decoded container as an XML document.
///
/// Every element name is a fixed word from this module; the schema's own names
/// are attributes, because they are hashes and not always valid element names.
/// The stored hash stays the `name` attribute; a candidate the catalog offers
/// is added beside it. `source` becomes a `source` element holding where the
/// bytes came from.
pub fn document_xml(
    document: &Document,
    names: &Catalog,
    sample: usize,
    source: &[(&str, String)],
) -> String {
    let counts = counts(document);
    let status = document.status();
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    open(&mut out, "meta", 0);
    attribute(&mut out, "generator", "leonida-forge");
    attribute(&mut out, "schema", crate::metadata::PSO_SCHEMA);
    attribute(&mut out, "format", "pso");
    attribute(&mut out, "status", status);
    attribute(&mut out, "structures", counts.structures);
    attribute(&mut out, "enums", counts.enums);
    attribute(&mut out, "blocks", counts.blocks);
    attribute(&mut out, "records", counts.records);
    attribute(&mut out, "recordsDecoded", counts.records_decoded);
    attribute(&mut out, "poolBlocks", counts.pool_blocks);
    attribute(&mut out, "elements", counts.elements);
    attribute(&mut out, "elementsDecoded", counts.elements_decoded);
    attribute(&mut out, "opaquePools", counts.opaque_pools);
    attribute(&mut out, "undecodedContainers", counts.undecoded_containers);
    attribute(&mut out, "arrays", counts.arrays);
    attribute(&mut out, "arraysDecoded", counts.arrays_decoded);
    attribute(
        &mut out,
        "arraysEmptyUnknownType",
        counts.arrays_empty_unknown_type,
    );
    attribute(&mut out, "maps", counts.maps);
    attribute(&mut out, "mapsDecoded", counts.maps_decoded);
    attribute(&mut out, "arrayElements", counts.array_elements);
    attribute(&mut out, "arrayElementsKept", counts.array_elements_kept);
    attribute(&mut out, "opaqueFields", counts.opaque_fields);
    attribute(&mut out, "bitsetsWide", counts.bitsets_wide);
    attribute(
        &mut out,
        "mapEntriesUnavailable",
        counts.map_entries_unavailable,
    );
    attribute(
        &mut out,
        "unresolvedReferences",
        counts.unresolved_references,
    );
    attribute(&mut out, "truncatedPools", counts.truncated_pools);
    attribute(&mut out, "fields", counts.fields);
    attribute(&mut out, "enumValues", counts.enum_values);
    attribute(&mut out, "structureBlocks", counts.structure_blocks);
    attribute(&mut out, "unsupportedBlocks", counts.unsupported_blocks);
    attribute(&mut out, "roots", counts.roots);
    attribute(&mut out, "truncated", counts.truncated);
    out.push_str(">\n");
    // The failure categories are the same object the JSON states, so the two
    // views of one document cannot disagree about them.
    open(&mut out, "containerFaults", 1);
    for kind in ContainerFaultKind::ALL {
        let count = counts.container_faults[kind.index()];
        if count > 0 {
            attribute(&mut out, kind.category(), count);
        }
    }
    out.push_str("/>\n");
    if !source.is_empty() {
        open(&mut out, "source", 1);
        for (name, value) in source {
            attribute(&mut out, name, value.clone());
        }
        out.push_str("/>\n");
    }

    if let Some(header) = document.header {
        open(&mut out, "header", 1);
        attribute(&mut out, "objectType", header.object_type);
        attribute(&mut out, "roots", header.roots);
        attribute(&mut out, "structures", header.structures);
        attribute(&mut out, "enums", header.enums);
        attribute(&mut out, "blocks", header.blocks);
        attribute(
            &mut out,
            "countsMatch",
            document.header_matches() == Some(true),
        );
        out.push_str("/>\n");
    }

    for structure in &document.structures {
        open(&mut out, "structure", 1);
        attribute(&mut out, "name", hash32(structure.name));
        name_attributes(&mut out, names, structure.name);
        attribute(&mut out, "signature", hash32(structure.signature));
        attribute(&mut out, "flags", hash32(structure.flags));
        attribute(&mut out, "size", structure.size);
        out.push_str(">\n");
        for field in &structure.fields {
            open(&mut out, "field", 2);
            field_attributes(&mut out, field);
            name_attributes(&mut out, names, field.name);
            if let Some(extent) = structure.extent(field) {
                attribute(&mut out, "extent", extent);
            }
            out.push_str("/>\n");
        }
        close(&mut out, "structure", 1);
    }

    for enumeration in &document.enums {
        open(&mut out, "enum", 1);
        attribute(&mut out, "name", hash32(enumeration.name));
        name_attributes(&mut out, names, enumeration.name);
        attribute(&mut out, "signature", hash32(enumeration.signature));
        out.push_str(">\n");
        for value in &enumeration.values {
            open(&mut out, "member", 2);
            attribute(&mut out, "value", value.value);
            attribute(&mut out, "name", hash32(value.name));
            name_attributes(&mut out, names, value.name);
            out.push_str("/>\n");
        }
        close(&mut out, "enum", 1);
    }

    for (index, block) in document.blocks.iter().enumerate() {
        open(&mut out, "block", 1);
        attribute(&mut out, "index", block.index);
        attribute(&mut out, "type", hash32(block.id));
        attribute(&mut out, "offset", block.offset);
        attribute(&mut out, "length", block.len);
        match &block.content {
            Content::Records {
                structure,
                stride,
                total,
                records,
            } => {
                attribute(&mut out, "kind", "records");
                attribute(&mut out, "structure", hash32(*structure));
                attribute(&mut out, "stride", stride);
                attribute(&mut out, "total", total);
                attribute(&mut out, "decoded", records.len());
                if index < sample && !records.is_empty() {
                    out.push_str(">\n");
                    for record in records {
                        record_xml(&mut out, record, names, 2);
                    }
                    close(&mut out, "block", 1);
                } else {
                    out.push_str("/>\n");
                }
            }
            Content::Pool {
                kind,
                total,
                entries,
            } => {
                attribute(&mut out, "kind", "pool");
                attribute(&mut out, "pool", kind.name());
                attribute(&mut out, "total", total);
                attribute(&mut out, "decoded", entries.len());
                if index < sample && !entries.is_empty() {
                    out.push_str(">\n");
                    for entry in entries {
                        open(&mut out, "entry", 2);
                        match entry {
                            PoolEntry::Text(text) => attribute(&mut out, "text", text.clone()),
                            PoolEntry::Bytes(bytes) => {
                                attribute(&mut out, "bytes", bytes_hex(bytes));
                            }
                            PoolEntry::Hash32(value) => attribute(&mut out, "hash", hash32(*value)),
                            PoolEntry::Reference(word) => {
                                attribute(&mut out, "word", hash64(*word));
                            }
                            PoolEntry::Word32(word) => {
                                attribute(&mut out, "word", format!("0x{word:08X}"));
                            }
                            PoolEntry::Word64(word) => attribute(&mut out, "word", hash64(*word)),
                            PoolEntry::Word128(bytes) => {
                                attribute(&mut out, "bytes", bytes_hex(bytes));
                            }
                        }
                        out.push_str("/>\n");
                    }
                    close(&mut out, "block", 1);
                } else {
                    out.push_str("/>\n");
                }
            }
            Content::Elements {
                code,
                width,
                evidence,
                total,
                entries,
            } => {
                attribute(&mut out, "kind", "elements");
                // The block element already carries its own `type`, so the
                // element type is named apart from it.
                attribute(&mut out, "elementType", format!("0x{code:04X}"));
                attribute(&mut out, "width", width);
                attribute(&mut out, "widthEvidence", evidence.name());
                attribute(&mut out, "total", total);
                attribute(&mut out, "decoded", entries.len());
                if index < sample && !entries.is_empty() {
                    out.push_str(">\n");
                    for entry in entries {
                        open(&mut out, "entry", 2);
                        attribute(&mut out, "type", entry.type_name());
                        attribute(&mut out, "text", scalar_text(entry));
                        out.push_str("/>\n");
                    }
                    close(&mut out, "block", 1);
                } else {
                    out.push_str("/>\n");
                }
            }
            Content::Words {
                code,
                width,
                evidence,
                total,
                bytes,
            } => {
                if words_xml(
                    &mut out,
                    &KeptWords {
                        code: *code,
                        width: *width,
                        evidence: *evidence,
                        total: *total,
                        bytes,
                    },
                    2,
                    index < sample,
                ) {
                    close(&mut out, "block", 1);
                } else {
                    out.push_str("/>\n");
                }
            }
            Content::ArrayHeaders {
                code,
                evidence,
                total,
                headers,
            } => {
                if headers_xml(
                    &mut out,
                    &KeptHeaders {
                        code: *code,
                        evidence: *evidence,
                        total: *total,
                        headers,
                    },
                    2,
                    index < sample,
                ) {
                    close(&mut out, "block", 1);
                } else {
                    out.push_str("/>\n");
                }
            }
            Content::Unsupported { reason, .. } => {
                attribute(&mut out, "kind", "unsupported");
                attribute(&mut out, "reason", reason.clone());
                out.push_str("/>\n");
            }
        }
    }
    for issue in &document.issues {
        open(&mut out, "issue", 1);
        out.push('>');
        out.push_str(&escape(issue));
        out.push_str("</issue>\n");
    }
    close(&mut out, "meta", 0);
    out
}

/// The count object one document states, and the only place those counts are
/// written. A summary and the document both read it, so a count cannot appear
/// in one and be missing from the other.
pub(crate) fn counts_object(counts: &Counts, distinct_roots: usize) -> Json {
    json!({
        "structures": counts.structures,
        "fields": counts.fields,
        "enums": counts.enums,
        "enumValues": counts.enum_values,
        "blocks": counts.blocks,
        "structureBlocks": counts.structure_blocks,
        // A container's `poolBlocks` is every block the schema does not give
        // records: a typed pool, an element pool, an array-header pool and a
        // kept pool. A resource counts its element pools apart, in
        // `elementBlocks`, so the two documents' numbers describe different
        // sets and must not be compared.
        "poolBlocks": counts.pool_blocks,
        "unsupportedBlocks": counts.unsupported_blocks,
        "records": counts.records,
        "recordsDecoded": counts.records_decoded,
        "elements": counts.elements,
        "elementsDecoded": counts.elements_decoded,
        "opaquePools": counts.opaque_pools,
        "undecodedContainers": counts.undecoded_containers,
        "containerFaults": container_faults_json(&counts.container_faults),
        "arrays": counts.arrays,
        "arraysDecoded": counts.arrays_decoded,
        "arraysEmptyUnknownType": counts.arrays_empty_unknown_type,
        "maps": counts.maps,
        "mapsDecoded": counts.maps_decoded,
        "arrayElements": counts.array_elements,
        "arrayElementsKept": counts.array_elements_kept,
        "opaqueFields": counts.opaque_fields,
        "bitsetsWide": counts.bitsets_wide,
        "mapEntriesUnavailable": counts.map_entries_unavailable,
        "unresolvedReferences": counts.unresolved_references,
        "truncatedPools": counts.truncated_pools,
        // A container's roots are the structure names nothing embeds. A
        // resource's roots are block numbers nothing references. Both are
        // reported, and neither replaces the other.
        "roots": counts.roots,
        "distinctRootStructures": distinct_roots,
        "headerMatches": counts.header_matches,
        "truncated": counts.truncated,
    })
}

/// A JSON object of nothing but the counts, for a summary.
pub fn counts_json(document: &Document) -> Json {
    let counts = counts(document);
    counts_object(&counts, document.roots().len())
}

#[cfg(test)]
mod tests;
