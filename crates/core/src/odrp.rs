//! JSON, XML and counts for a decoded `0DRP` metadata resource.
//!
//! The values, records, structures and enumerations serialize with the same
//! functions a `PSIN` container uses, because they are the same decoded types.
//! What differs is the document around them: a resource has two segments, block
//! lengths and segment offsets instead of container offsets, and root blocks
//! instead of root structures.

use lforge_rage9::odrp::{Block, Document};
use lforge_rage9::psin::pso::{Content, PoolEntry};
use lforge_rage9::resource::Segment;
use serde_json::{Value as Json, json};

use crate::pso::{
    attribute, bytes_hex, close, entries_json, fault_text, hash32, hash64, name_attributes, named,
    open, record_json, record_xml, resolution_json, scalar_json, scalar_text, structure_json,
    type_name,
};

/// What the document holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub structures: usize,
    pub fields: usize,
    pub enums: usize,
    pub enum_values: usize,
    pub blocks: usize,
    pub structure_blocks: usize,
    pub pool_blocks: usize,
    pub element_blocks: usize,
    pub unsupported_blocks: usize,
    pub records: usize,
    pub records_decoded: usize,
    /// Element blocks, and the elements read from them. An element is not a
    /// record, so the two totals are stated apart.
    pub elements: usize,
    pub elements_decoded: usize,
    /// Pools whose bytes are kept and whose element values are not read.
    pub opaque_pools: usize,
    /// Arrays and maps whose span resolved and whose elements or entries were
    /// not read.
    pub undecoded_containers: usize,
    /// Pools whose decoded prefix is shorter than its element count.
    pub truncated_pools: usize,
    /// Every array, and the ones whose elements were read.
    pub arrays: usize,
    pub arrays_decoded: usize,
    /// Empty arrays whose element descriptor names a type no width is
    /// established for.
    pub arrays_empty_unknown_type: usize,
    /// Every map, and the ones whose entries were read.
    pub maps: usize,
    pub maps_decoded: usize,
    /// Elements read from arrays, and elements whose stride is established and
    /// whose value is kept as bytes.
    pub array_elements: usize,
    pub array_elements_kept: usize,
    /// Field values whose stored width is established and whose meaning is not.
    pub opaque_fields: usize,
    /// Bit sets wider than one 64-bit word, kept whole.
    pub bitsets_wide: usize,
    /// Map entries whose target record was not decoded.
    pub map_entries_unavailable: usize,
    /// Containers whose elements or entries were not read, by the stable
    /// category of the failure.
    pub container_faults: [usize; lforge_rage9::psin::pso::ContainerFaultKind::COUNT],
    pub roots: usize,
    pub texts: usize,
    pub depth: usize,
    pub unresolved_references: u32,
    pub issues: usize,
}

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
        roots: document.roots.len(),
        texts: document.text_count(),
        depth: document.depth(),
        unresolved_references: document.unresolved_references,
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
                counts.element_blocks += 1;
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
                counts.element_blocks += 1;
                counts.opaque_pools += 1;
                counts.elements += *total as usize;
                let decoded = crate::pso::element_total(bytes, *width);
                counts.elements_decoded += decoded;
                if decoded < *total as usize {
                    counts.truncated_pools += 1;
                }
            }
            Content::ArrayHeaders { total, headers, .. } => {
                counts.element_blocks += 1;
                counts.elements += *total as usize;
                counts.elements_decoded += headers.len();
                if headers.len() < *total as usize {
                    counts.truncated_pools += 1;
                }
            }
            Content::Unsupported { .. } => counts.unsupported_blocks += 1,
        }
        if let Content::Records { records, .. } = &block.content {
            // The reference total is the decoder's own: it binds every word
            // while it decodes, so the walk does not count a bound word again.
            // It counts the containers, and their failures by category.
            let mut gaps = crate::pso::Counts::default();
            for record in records {
                for field in &record.fields {
                    crate::pso::count_value_gap(&field.value, &mut gaps, false);
                }
            }
            counts.arrays += gaps.arrays;
            counts.arrays_decoded += gaps.arrays_decoded;
            counts.arrays_empty_unknown_type += gaps.arrays_empty_unknown_type;
            counts.maps += gaps.maps;
            counts.maps_decoded += gaps.maps_decoded;
            counts.array_elements += gaps.array_elements;
            counts.array_elements_kept += gaps.array_elements_kept;
            counts.opaque_fields += gaps.opaque_fields;
            counts.bitsets_wide += gaps.bitsets_wide;
            counts.map_entries_unavailable += gaps.map_entries_unavailable;
            counts.undecoded_containers += gaps.undecoded_containers;
            for kind in lforge_rage9::psin::pso::ContainerFaultKind::ALL {
                counts.container_faults[kind.index()] += gaps.container_faults[kind.index()];
            }
            // The walk takes the reference total from the values; this form
            // already has the decoder's own, so the walk's is discarded.
            counts.unresolved_references = document.unresolved_references;
        }
    }
    counts
}

fn segment_name(segment: Segment) -> &'static str {
    match segment {
        Segment::System => "system",
        Segment::Graphics => "graphics",
    }
}

fn block_json(block: &Block, names: &lforge_rage9::schema::Catalog, full: bool) -> Json {
    let mut document = json!({
        "index": block.index,
        "type": hash32(block.id),
        "segment": segment_name(block.segment),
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
        } => crate::pso::words_json(
            &mut document,
            &crate::pso::KeptWords {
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
        } => crate::pso::headers_json(
            &mut document,
            &crate::pso::KeptHeaders {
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

/// The decoded resource as JSON. `names` may resolve a stored hash; the hash
/// stays the identity and the name is added beside it.
pub fn document_json(
    document: &Document,
    names: &lforge_rage9::schema::Catalog,
    sample: usize,
) -> Json {
    let counts = counts(document);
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
        .roots
        .iter()
        .filter_map(|number| {
            let block = document
                .blocks
                .iter()
                .find(|block| block.index == *number)?;
            Some(json!({
                "block": block.index,
                "type": hash32(block.id),
                        "records": match &block.content {
                    Content::Records { records, .. } => records.len(),
                    _ => 0,
                },
            }))
        })
        .collect();
    json!({
        "format": "0drp",
        "status": document.status(),
        "header": {
            "objectType": document.header.object_type,
            "rootBlock": document.header.root_block,
            "structures": document.header.structures,
            "enums": document.header.enums,
            "blocks": document.header.blocks,
            "unknownWord": document.header.unknown,
            "pageMap": document.header.page_map,
            "systemPages": document.header.system_pages,
            "graphicsPages": document.header.graphics_pages,
            "extraPointer": document.header.extra_pointer,
        },
        "counts": counts_object(&counts),
        "roots": roots,
        "structures": structures,
        "enums": enums,
        "blocks": blocks,
        "issues": document.issues,
        "names": {
            "indexed": names.len(),
            "note": "candidates come from the caller's name table; the stored hash stays the identity",
        },
        "limitations": [
            "a structure or field name stays the 32-bit hash the schema stores; no name replaces it",
            "a block's type word is reported as stored; a type whose element width is not established keeps its bytes",
            "a map's two words are the number of bucket records and the number of entries they hold",
            "the pointer at +0x40 is reported as stored; no meaning is established for it",
            "the roots are derived from the decoded references, not stored as a list",
        ],
    })
}

/// The decoded resource as XML, with `source` naming where the bytes came from.
/// The stored hash stays the `name` attribute; a candidate the catalog offers
/// is added beside it.
pub fn document_xml(
    document: &Document,
    names: &lforge_rage9::schema::Catalog,
    sample: usize,
    source: &[(&str, String)],
) -> String {
    let counts = counts(document);
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    open(&mut out, "document", 0);
    attribute(&mut out, "format", "0drp");
    attribute(&mut out, "status", document.status());
    attribute(&mut out, "generator", "leonida-forge");
    attribute(&mut out, "schema", crate::metadata::ODRP_SCHEMA);
    out.push_str(">\n");

    open(&mut out, "source", 1);
    for (key, value) in source {
        attribute(&mut out, key, value.clone());
    }
    out.push_str("/>\n");

    open(&mut out, "header", 1);
    attribute(&mut out, "objectType", document.header.object_type);
    attribute(&mut out, "rootBlock", document.header.root_block);
    attribute(&mut out, "structures", document.header.structures);
    attribute(&mut out, "enums", document.header.enums);
    attribute(&mut out, "blocks", document.header.blocks);
    attribute(&mut out, "unknownWord", document.header.unknown);
    attribute(&mut out, "pageMap", document.header.page_map);
    attribute(&mut out, "systemPages", document.header.system_pages);
    attribute(&mut out, "graphicsPages", document.header.graphics_pages);
    if let Some(pointer) = document.header.extra_pointer {
        attribute(&mut out, "extraPointer", pointer);
    }
    out.push_str("/>\n");

    open(&mut out, "counts", 1);
    attribute(&mut out, "structures", counts.structures);
    attribute(&mut out, "fields", counts.fields);
    attribute(&mut out, "enums", counts.enums);
    attribute(&mut out, "enumValues", counts.enum_values);
    attribute(&mut out, "blocks", counts.blocks);
    attribute(&mut out, "structureBlocks", counts.structure_blocks);
    attribute(&mut out, "poolBlocks", counts.pool_blocks);
    attribute(&mut out, "elementBlocks", counts.element_blocks);
    attribute(&mut out, "unsupportedBlocks", counts.unsupported_blocks);
    attribute(&mut out, "records", counts.records);
    attribute(&mut out, "recordsDecoded", counts.records_decoded);
    attribute(&mut out, "elements", counts.elements);
    attribute(&mut out, "elementsDecoded", counts.elements_decoded);
    attribute(&mut out, "opaquePools", counts.opaque_pools);
    attribute(&mut out, "undecodedContainers", counts.undecoded_containers);
    attribute(&mut out, "truncatedPools", counts.truncated_pools);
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
    attribute(&mut out, "roots", counts.roots);
    attribute(&mut out, "texts", counts.texts);
    attribute(&mut out, "depth", counts.depth);
    attribute(
        &mut out,
        "unresolvedReferences",
        counts.unresolved_references,
    );
    out.push_str("/>\n");

    // The failure categories as a child of the counts, in the same shape the
    // container form writes, so both documents state them the same way.
    open(&mut out, "containerFaults", 1);
    for kind in lforge_rage9::psin::pso::ContainerFaultKind::ALL {
        let count = counts.container_faults[kind.index()];
        if count > 0 {
            attribute(&mut out, kind.category(), count);
        }
    }
    out.push_str("/>\n");

    open(&mut out, "roots", 1);
    if document.roots.is_empty() {
        out.push_str("/>\n");
    } else {
        out.push_str(">\n");
        for number in &document.roots {
            let Some(block) = document.blocks.iter().find(|block| block.index == *number) else {
                continue;
            };
            open(&mut out, "root", 2);
            attribute(&mut out, "block", block.index);
            attribute(&mut out, "type", hash32(block.id));
            out.push_str("/>\n");
        }
        close(&mut out, "roots", 1);
    }

    open(&mut out, "structures", 1);
    if document.structures.is_empty() {
        out.push_str("/>\n");
    } else {
        out.push_str(">\n");
        for structure in &document.structures {
            open(&mut out, "structure", 2);
            attribute(&mut out, "name", hash32(structure.name));
            name_attributes(&mut out, names, structure.name);
            attribute(&mut out, "signature", hash32(structure.signature));
            attribute(&mut out, "flags", hash32(structure.flags));
            attribute(&mut out, "size", structure.size);
            out.push_str(">\n");
            for field in &structure.fields {
                open(&mut out, "field", 3);
                attribute(&mut out, "name", hash32(field.name));
                name_attributes(&mut out, names, field.name);
                attribute(&mut out, "offset", field.offset);
                attribute(&mut out, "type", format!("0x{:04X}", field.code()));
                if let Some(name) = type_name(field.code(), field.upper()) {
                    attribute(&mut out, "typeName", name);
                }
                attribute(&mut out, "auxiliary", hash32(field.auxiliary));
                out.push_str("/>\n");
            }
            close(&mut out, "structure", 2);
        }
        close(&mut out, "structures", 1);
    }

    open(&mut out, "enums", 1);
    if document.enums.is_empty() {
        out.push_str("/>\n");
    } else {
        out.push_str(">\n");
        for enumeration in &document.enums {
            open(&mut out, "enum", 2);
            attribute(&mut out, "name", hash32(enumeration.name));
            name_attributes(&mut out, names, enumeration.name);
            attribute(&mut out, "signature", hash32(enumeration.signature));
            out.push_str(">\n");
            for value in &enumeration.values {
                open(&mut out, "member", 3);
                attribute(&mut out, "value", value.value);
                attribute(&mut out, "name", hash32(value.name));
                name_attributes(&mut out, names, value.name);
                out.push_str("/>\n");
            }
            close(&mut out, "enum", 2);
        }
        close(&mut out, "enums", 1);
    }

    open(&mut out, "blocks", 1);
    if document.blocks.is_empty() {
        out.push_str("/>\n");
    } else {
        out.push_str(">\n");
        for (index, block) in document.blocks.iter().enumerate() {
            open(&mut out, "block", 2);
            attribute(&mut out, "index", block.index);
            attribute(&mut out, "type", hash32(block.id));
            attribute(&mut out, "segment", segment_name(block.segment));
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
                            record_xml(&mut out, record, names, 3);
                        }
                        close(&mut out, "block", 2);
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
                            open(&mut out, "entry", 3);
                            match entry {
                                PoolEntry::Text(text) => attribute(&mut out, "text", text.clone()),
                                PoolEntry::Bytes(bytes) => {
                                    attribute(&mut out, "bytes", bytes_hex(bytes));
                                }
                                PoolEntry::Hash32(value) => {
                                    attribute(&mut out, "hash", hash32(*value));
                                }
                                PoolEntry::Reference(word) => {
                                    attribute(&mut out, "word", hash64(*word));
                                }
                                PoolEntry::Word32(word) => {
                                    attribute(&mut out, "word", format!("0x{word:08X}"));
                                }
                                PoolEntry::Word64(word) => {
                                    attribute(&mut out, "word", hash64(*word));
                                }
                                PoolEntry::Word128(bytes) => {
                                    attribute(&mut out, "bytes", bytes_hex(bytes));
                                }
                            }
                            out.push_str("/>\n");
                        }
                        close(&mut out, "block", 2);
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
                            open(&mut out, "entry", 3);
                            attribute(&mut out, "type", entry.type_name());
                            attribute(&mut out, "text", scalar_text(entry));
                            out.push_str("/>\n");
                        }
                        close(&mut out, "block", 2);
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
                    if crate::pso::words_xml(
                        &mut out,
                        &crate::pso::KeptWords {
                            code: *code,
                            width: *width,
                            evidence: *evidence,
                            total: *total,
                            bytes,
                        },
                        3,
                        index < sample,
                    ) {
                        close(&mut out, "block", 2);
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
                    if crate::pso::headers_xml(
                        &mut out,
                        &crate::pso::KeptHeaders {
                            code: *code,
                            evidence: *evidence,
                            total: *total,
                            headers,
                        },
                        3,
                        index < sample,
                    ) {
                        close(&mut out, "block", 2);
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
        close(&mut out, "blocks", 1);
    }

    for issue in &document.issues {
        open(&mut out, "issue", 1);
        out.push('>');
        out.push_str(&crate::pso::escape(issue));
        out.push_str("</issue>\n");
    }
    close(&mut out, "document", 0);
    out
}

/// The count object one document states, and the only place those counts are
/// written. A summary and the document both read it, so a count cannot appear
/// in one and be missing from the other.
fn counts_object(counts: &Counts) -> Json {
    json!({
        "structures": counts.structures,
        "fields": counts.fields,
        "enums": counts.enums,
        "enumValues": counts.enum_values,
        "blocks": counts.blocks,
        "structureBlocks": counts.structure_blocks,
        "poolBlocks": counts.pool_blocks,
        "elementBlocks": counts.element_blocks,
        "unsupportedBlocks": counts.unsupported_blocks,
        "records": counts.records,
        "recordsDecoded": counts.records_decoded,
        "elements": counts.elements,
        "elementsDecoded": counts.elements_decoded,
        "opaquePools": counts.opaque_pools,
        "undecodedContainers": counts.undecoded_containers,
        "containerFaults": crate::pso::container_faults_json(&counts.container_faults),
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
        "truncatedPools": counts.truncated_pools,
        "roots": counts.roots,
        "texts": counts.texts,
        "depth": counts.depth,
        "unresolvedReferences": counts.unresolved_references,
    })
}

/// A JSON object of nothing but the counts, for a summary.
pub fn counts_json(document: &Document) -> Json {
    let counts = counts(document);
    counts_object(&counts)
}

/// The unresolved values of a block, by type code, for a survey of what the
/// decoder does not read. Only the type words are counted; no value is kept.
pub fn unresolved_types(document: &Document) -> std::collections::BTreeMap<u16, usize> {
    let mut types = std::collections::BTreeMap::new();
    for block in &document.blocks {
        if let Content::Records { records, .. } = &block.content {
            for record in records {
                for value in &record.fields {
                    let lforge_rage9::psin::pso::Value::Unresolved { code, .. } = &value.value
                    else {
                        continue;
                    };
                    *types.entry(*code).or_insert(0) += 1;
                }
            }
        }
    }
    types
}

/// The display text of a references fault, for callers outside this module.
pub fn fault(fault: lforge_rage9::psin::pso::ReferenceFault) -> &'static str {
    fault_text(fault)
}

/// The resolution of a reference word, for callers outside this module.
pub fn resolution(resolution: lforge_rage9::psin::pso::Resolution, word: u64) -> Json {
    resolution_json(resolution, word)
}
