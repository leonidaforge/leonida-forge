//! JSON and XML views of a decoded `PMAP` metadata container.
//!
//! A `PMAP` document is not an `LSCH` document: its schema is a list of
//! structures and enumerations keyed by a 32-bit type id, and its instance
//! blocks hold records of the declared size. The views therefore carry their
//! own schema identifier and state the layout they actually serialize.
//!
//! Both views keep the stored identities: a type id, a field-name hash and an
//! enumeration member name stay the hashes the document stores, and a candidate
//! the caller's name table offers is added beside them. A field whose
//! representation the decoder did not establish is written with its kind, its
//! extent and its exact bytes.

use lforge_rage9::psin::pmap::{
    BlockContent, Content, Definition, Document, Structure, TypeEntry, Value,
};
use lforge_rage9::schema::Catalog;
use serde_json::{Value as Json, json};

use crate::pso::{attribute, escape, hash32, name_attributes, named};

/// The schema of the JSON and XML document this module writes.
///
/// `PSIN` carries `/3`; a `PMAP` document is a different contract — it has
/// structure and enumeration types keyed by id, instance records, and its own
/// value model — so it states its own identifier.
pub const SCHEMA: &str = "leonida-forge.pmap-document/1";

/// What neither view can state as decoded. Both views write every one, so a
/// reader of either cannot think a limitation applies to only one document
/// form.
const LIMITATIONS: [&str; 4] = [
    "a type id and a field name stay the 32-bit hashes the document stores; no candidate replaces one",
    "a field whose representation the population did not establish keeps its kind and its exact bytes",
    "name references resolve only into the document's own name table (block 1)",
    "a record whose block length is not a whole number of records is reported, not decoded",
];

/// The counts a status line and the JSON body report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub types: usize,
    pub structures: usize,
    pub enumerations: usize,
    pub fields: usize,
    pub enum_members: usize,
    pub blocks: usize,
    pub instance_blocks: usize,
    /// Records the instance blocks state, whether or not each was decoded.
    pub records: usize,
    /// Records the decoder read.
    pub records_decoded: usize,
    pub interpreted_values: usize,
    pub opaque_values: usize,
    /// Fields whose schema places them outside their record.
    pub partial_values: usize,
    pub name_references_resolved: usize,
    pub name_references_unresolved: usize,
    pub name_entries: usize,
    pub identifier_tables: usize,
    pub identifier_entries: usize,
    /// Blocks whose id has no decoded grammar here.
    pub unread_blocks: usize,
}

/// Computes the counts of `document`.
pub fn counts(document: &Document) -> Counts {
    let (interpreted, opaque) = document.value_counts();
    let (resolved, unresolved) = document.name_reference_counts();
    let name_entries = document
        .blocks
        .iter()
        .map(|block| match &block.content {
            Content::Names(entries) => entries.len(),
            _ => 0,
        })
        .sum();
    let identifier_tables = document
        .identifiers
        .iter()
        .map(|identifiers| identifiers.tables.len())
        .sum();
    let identifier_entries = document
        .identifiers
        .iter()
        .flat_map(|identifiers| identifiers.tables.iter())
        .map(|table| table.entries.len())
        .sum();
    let records = document
        .blocks
        .iter()
        .map(|block| match &block.content {
            Content::Instances { total, .. } => *total as usize,
            _ => 0,
        })
        .sum();
    Counts {
        types: document.types.len(),
        structures: document.structure_count(),
        enumerations: document.enumeration_count(),
        fields: document.field_count(),
        enum_members: document.enum_member_count(),
        blocks: document.blocks.len(),
        instance_blocks: document.instance_blocks(),
        records,
        records_decoded: document.record_count(),
        interpreted_values: interpreted,
        opaque_values: opaque,
        partial_values: document.partial_value_count(),
        name_references_resolved: resolved,
        name_references_unresolved: unresolved,
        name_entries,
        identifier_tables,
        identifier_entries,
        unread_blocks: document.unread_blocks(),
    }
}

/// The document as JSON. `sample` is the number of instance blocks whose
/// records are written in full; every other block states its record count and
/// the number it decoded. The name table is written whenever `sample` is
/// non-zero, because no part of it is an instance record.
pub fn document_json(document: &Document, names: &Catalog, sample: usize) -> Json {
    let counts = counts(document);
    let types: Vec<Json> = document
        .types
        .iter()
        .map(|entry| type_json(entry, names))
        .collect();
    let mut instance_seen = 0usize;
    let blocks: Vec<Json> = document
        .blocks
        .iter()
        .map(|block| {
            let full = match &block.content {
                Content::Instances { .. } => {
                    let write = instance_seen < sample;
                    instance_seen += 1;
                    write
                }
                Content::Names(_) => sample > 0,
                Content::Opaque { .. } => false,
            };
            block_json(block, names, full)
        })
        .collect();
    let identifiers: Vec<Json> = document
        .identifiers
        .iter()
        .map(|identifiers| {
            json!({
                "tag": String::from_utf8_lossy(&identifiers.tag),
                "leading": identifiers.leading,
                "parsed": identifiers.parsed,
                "bodyLength": identifiers.body_len,
                "tables": identifiers.tables.iter().map(|table| json!({
                    "id": table.id,
                    "entries": table.entries.iter().map(|entry| bytes_hex(entry)).collect::<Vec<String>>(),
                })).collect::<Vec<Json>>(),
            })
        })
        .collect();
    json!({
        "format": "pmap",
        "status": document.status(),
        "header": {
            "mode": document.mode,
            "second": document.second,
        },
        "counts": counts_json(&counts),
        "types": types,
        "blocks": blocks,
        "identifiers": identifiers,
        "issues": document.issues,
        "names": {
            "indexed": names.len(),
            "note": "candidates come from the caller's name table; the stored hash stays the identity",
        },
        "limitations": LIMITATIONS,
    })
}

fn counts_json(counts: &Counts) -> Json {
    json!({
        "types": counts.types,
        "structures": counts.structures,
        "enumerations": counts.enumerations,
        "fields": counts.fields,
        "enumMembers": counts.enum_members,
        "blocks": counts.blocks,
        "instanceBlocks": counts.instance_blocks,
        "records": counts.records,
        "recordsDecoded": counts.records_decoded,
        "interpretedValues": counts.interpreted_values,
        "opaqueValues": counts.opaque_values,
        "partialValues": counts.partial_values,
        "nameReferencesResolved": counts.name_references_resolved,
        "nameReferencesUnresolved": counts.name_references_unresolved,
        "nameEntries": counts.name_entries,
        "identifierTables": counts.identifier_tables,
        "identifierEntries": counts.identifier_entries,
        "unreadBlocks": counts.unread_blocks,
        "format": "pmap",
    })
}

/// The counts a `--json` status line shows, in the same shape as the other
/// metadata formats.
pub fn counts_json_for(document: &Document) -> Json {
    counts_json(&counts(document))
}

fn type_json(entry: &TypeEntry, names: &Catalog) -> Json {
    match &entry.definition {
        Definition::Structure(structure) => json!({
            "id": hash32(entry.id),
            "idCandidates": named(names, entry.id),
            "signature": hash32(entry.signature),
            "kind": "structure",
            "subtype": structure.subtype,
            "size": structure.size,
            "trailer": hash32(structure.trailer),
            "fields": structure.fields.iter().map(|field| json!({
                "reference": hash32(field.reference),
                "name": hash32(field.name),
                "nameCandidates": named(names, field.name),
                "kind": field.kind,
                "qualifier": field.qualifier,
                "offset": field.offset,
                "descriptor": field.is_descriptor(),
            })).collect::<Vec<Json>>(),
        }),
        Definition::Enumeration(enumeration) => json!({
            "id": hash32(entry.id),
            "idCandidates": named(names, entry.id),
            "signature": hash32(entry.signature),
            "kind": "enumeration",
            "subtype": enumeration.subtype,
            "members": enumeration.members.iter().map(|member| json!({
                "name": hash32(member.name),
                "nameCandidates": named(names, member.name),
                "value": member.value,
            })).collect::<Vec<Json>>(),
        }),
    }
}

fn block_json(block: &BlockContent, names: &Catalog, full: bool) -> Json {
    let header = json!({
        "index": block.block.index,
        "id": hash32(block.block.id),
        "idCandidates": named(names, block.block.id),
        "offset": block.block.offset,
        "length": block.block.len,
    });
    let mut object = match &block.content {
        Content::Instances {
            structure,
            size,
            total,
            records,
        } => {
            let mut value = json!({
                "content": "instances",
                "structure": hash32(*structure),
                "structureCandidates": named(names, *structure),
                "size": size,
                "records": total,
                "decoded": records.len(),
            });
            if full {
                let written: Vec<Json> = records
                    .iter()
                    .map(|record| {
                        json!({
                            "index": record.index,
                            "offset": record.offset,
                            "fields": record.fields.iter().map(|field| {
                                let mut object = json!({
                                    "name": hash32(field.field.name),
                                    "nameCandidates": named(names, field.field.name),
                                    "kind": field.field.kind,
                                    "qualifier": field.field.qualifier,
                                    "offset": field.field.offset,
                                    "reference": hash32(field.field.reference),
                                    "extent": field.extent,
                                });
                                object["value"] = value_json(&field.value, names);
                                object
                            }).collect::<Vec<Json>>(),
                        })
                    })
                    .collect();
                value["recordsWritten"] = json!(written);
            }
            value
        }
        Content::Names(entries) => {
            let mut value = json!({
                "content": "names",
                "entries": entries.len(),
            });
            if full {
                value["strings"] = json!(
                    entries
                        .iter()
                        .map(|entry| match &entry.text {
                            Ok(text) => json!({"offset": entry.offset, "text": text}),
                            Err(reason) => {
                                json!({"offset": entry.offset, "textError": reason})
                            }
                        })
                        .collect::<Vec<Json>>()
                );
            }
            value
        }
        Content::Opaque { reason } => json!({
            "content": "opaque",
            "reason": reason,
            "note": "the bytes stay in the payload; no value is claimed for them",
        }),
    };
    if let Some(object) = object.as_object_mut()
        && let Some(header) = header.as_object()
    {
        for (key, value) in header {
            object.insert(key.clone(), value.clone());
        }
    }
    object
}

fn value_json(value: &Value, names: &Catalog) -> Json {
    match value {
        Value::Bool(flag) => json!({"kind": "bool", "value": flag}),
        Value::Hash32(hash) => json!({
            "kind": "hash32",
            "value": hash32(*hash),
            "valueCandidates": named(names, *hash),
        }),
        Value::Text(text) => json!({"kind": "text", "value": text}),
        Value::Name {
            word,
            block,
            offset,
            text,
        } => match text {
            Ok(text) => json!({
                "kind": "name",
                "word": hash32(*word),
                "block": block,
                "offset": offset,
                "value": text,
            }),
            Err(fault) => json!({
                "kind": "name",
                "word": hash32(*word),
                "block": block,
                "offset": offset,
                "fault": fault.text(),
                "category": fault_category(*fault),
            }),
        },
        Value::Empty => json!({
            "kind": "empty",
            "note": "the schema gives this field no storage",
        }),
        Value::Opaque { width, bytes } => json!({
            "kind": "opaque",
            "width": width,
            "bytes": bytes_hex(bytes),
            "note": "the extent is established; the representation is not",
        }),
        Value::Partial { width, bytes } => json!({
            "kind": "partial",
            "width": width,
            "bytes": bytes_hex(bytes),
            "note": "the schema places the field outside its record",
        }),
    }
}

fn fault_category(fault: lforge_rage9::psin::pmap::NameFault) -> &'static str {
    use lforge_rage9::psin::pmap::NameFault;
    match fault {
        NameFault::NotNameBlock => "not_name_block",
        NameFault::BlockOutside => "block_outside",
        NameFault::OffsetPastTable => "offset_past_table",
        NameFault::NotAString => "not_a_string",
    }
}

fn bytes_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02X}");
    }
    out
}

/// The document as XML. `source` names where the bytes came from; `sample`
/// bounds the instance blocks written in full.
pub fn document_xml(
    document: &Document,
    names: &Catalog,
    sample: usize,
    source: &[(&str, String)],
) -> String {
    let counts = counts(document);
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<document");
    attribute(&mut out, "schema", SCHEMA);
    attribute(&mut out, "format", "pmap");
    attribute(&mut out, "status", document.status());
    attribute(&mut out, "generator", "leonida-forge");
    for (key, value) in source {
        attribute(&mut out, key, value);
    }
    out.push_str(">\n");

    out.push_str("  <header");
    attribute(&mut out, "mode", document.mode);
    attribute(&mut out, "second", document.second);
    out.push_str("/>\n");

    out.push_str("  <counts");
    for (label, value) in [
        ("types", counts.types),
        ("structures", counts.structures),
        ("enumerations", counts.enumerations),
        ("fields", counts.fields),
        ("enumMembers", counts.enum_members),
        ("blocks", counts.blocks),
        ("instanceBlocks", counts.instance_blocks),
        ("records", counts.records),
        ("recordsDecoded", counts.records_decoded),
        ("interpretedValues", counts.interpreted_values),
        ("opaqueValues", counts.opaque_values),
        ("partialValues", counts.partial_values),
        ("nameReferencesResolved", counts.name_references_resolved),
        (
            "nameReferencesUnresolved",
            counts.name_references_unresolved,
        ),
        ("nameEntries", counts.name_entries),
        ("identifierTables", counts.identifier_tables),
        ("identifierEntries", counts.identifier_entries),
        ("unreadBlocks", counts.unread_blocks),
    ] {
        attribute(&mut out, label, value);
    }
    out.push_str("/>\n");

    out.push_str("  <names");
    attribute(&mut out, "indexed", names.len());
    attribute(
        &mut out,
        "note",
        "candidates come from the caller's name table; the stored hash stays the identity",
    );
    out.push_str("/>\n");

    out.push_str("  <types>\n");
    for entry in &document.types {
        match &entry.definition {
            Definition::Structure(structure) => {
                out.push_str("    <structure");
                attribute(&mut out, "id", hash32(entry.id));
                name_attributes(&mut out, names, entry.id);
                attribute(&mut out, "signature", hash32(entry.signature));
                attribute(&mut out, "subtype", structure.subtype);
                attribute(&mut out, "size", structure.size);
                attribute(&mut out, "trailer", hash32(structure.trailer));
                out.push_str(">\n");
                for field in &structure.fields {
                    out.push_str("      <field");
                    attribute(&mut out, "reference", hash32(field.reference));
                    attribute(&mut out, "name", hash32(field.name));
                    name_attributes(&mut out, names, field.name);
                    attribute(&mut out, "kind", field.kind);
                    attribute(&mut out, "qualifier", field.qualifier);
                    attribute(&mut out, "offset", field.offset);
                    if field.is_descriptor() {
                        attribute(&mut out, "descriptor", "true");
                    }
                    out.push_str("/>\n");
                }
                out.push_str("    </structure>\n");
            }
            Definition::Enumeration(enumeration) => {
                out.push_str("    <enumeration");
                attribute(&mut out, "id", hash32(entry.id));
                name_attributes(&mut out, names, entry.id);
                attribute(&mut out, "signature", hash32(entry.signature));
                attribute(&mut out, "subtype", enumeration.subtype);
                out.push_str(">\n");
                for member in &enumeration.members {
                    out.push_str("      <member");
                    attribute(&mut out, "name", hash32(member.name));
                    name_attributes(&mut out, names, member.name);
                    attribute(&mut out, "value", member.value);
                    out.push_str("/>\n");
                }
                out.push_str("    </enumeration>\n");
            }
        }
    }
    out.push_str("  </types>\n");

    out.push_str("  <blocks>\n");
    let mut instance_seen = 0usize;
    for block in &document.blocks {
        let full = match &block.content {
            Content::Instances { .. } => {
                let write = instance_seen < sample;
                instance_seen += 1;
                write
            }
            Content::Names(_) => sample > 0,
            Content::Opaque { .. } => false,
        };
        out.push_str("    <block");
        attribute(&mut out, "index", block.block.index);
        attribute(&mut out, "id", hash32(block.block.id));
        name_attributes(&mut out, names, block.block.id);
        attribute(&mut out, "offset", block.block.offset);
        attribute(&mut out, "length", block.block.len);
        match &block.content {
            Content::Instances {
                structure,
                size,
                total,
                records,
            } => {
                attribute(&mut out, "content", "instances");
                attribute(&mut out, "structure", hash32(*structure));
                attribute(&mut out, "size", size);
                attribute(&mut out, "records", total);
                attribute(&mut out, "decoded", records.len());
                // JSON marks a written block with recordsWritten; XML says so
                // here, so a sampled block never reads as a complete one.
                attribute(&mut out, "written", full);
                out.push_str(">\n");
                if full {
                    for record in records {
                        out.push_str("      <record");
                        attribute(&mut out, "index", record.index);
                        attribute(&mut out, "offset", record.offset);
                        out.push_str(">\n");
                        for field in &record.fields {
                            out.push_str("        <value");
                            attribute(&mut out, "name", hash32(field.field.name));
                            name_attributes(&mut out, names, field.field.name);
                            attribute(&mut out, "kind", field.field.kind);
                            attribute(&mut out, "qualifier", field.field.qualifier);
                            attribute(&mut out, "offset", field.field.offset);
                            attribute(&mut out, "reference", hash32(field.field.reference));
                            attribute(&mut out, "extent", field.extent);
                            value_attributes(&mut out, &field.value, names);
                            out.push_str("/>\n");
                        }
                        out.push_str("      </record>\n");
                    }
                }
                out.push_str("    </block>\n");
            }
            Content::Names(entries) => {
                attribute(&mut out, "content", "names");
                attribute(&mut out, "entries", entries.len());
                out.push_str(">\n");
                if full {
                    for entry in entries {
                        out.push_str("      <string");
                        attribute(&mut out, "offset", entry.offset);
                        match &entry.text {
                            Ok(text) => attribute(&mut out, "text", text),
                            Err(reason) => attribute(&mut out, "textError", reason),
                        }
                        out.push_str("/>\n");
                    }
                }
                out.push_str("    </block>\n");
            }
            Content::Opaque { reason } => {
                attribute(&mut out, "content", "opaque");
                if let Some(reason) = reason {
                    attribute(&mut out, "reason", reason);
                }
                out.push_str("/>\n");
            }
        }
    }
    out.push_str("  </blocks>\n");

    out.push_str("  <identifiers>\n");
    for identifiers in &document.identifiers {
        out.push_str("    <section");
        attribute(&mut out, "tag", String::from_utf8_lossy(&identifiers.tag));
        attribute(&mut out, "parsed", identifiers.parsed);
        attribute(&mut out, "bodyLength", identifiers.body_len);
        if let Some(leading) = identifiers.leading {
            attribute(&mut out, "leading", leading);
        }
        out.push_str(">\n");
        for table in &identifiers.tables {
            out.push_str("      <table");
            if let Some(id) = table.id {
                attribute(&mut out, "id", id);
            }
            attribute(&mut out, "entries", table.entries.len());
            out.push_str(">\n");
            for entry in &table.entries {
                out.push_str("        <entry");
                attribute(&mut out, "bytes", bytes_hex(entry));
                out.push_str("/>\n");
            }
            out.push_str("      </table>\n");
        }
        out.push_str("    </section>\n");
    }
    out.push_str("  </identifiers>\n");

    out.push_str("  <issues>\n");
    for issue in &document.issues {
        out.push_str("    <issue>");
        out.push_str(&escape(issue));
        out.push_str("</issue>\n");
    }
    out.push_str("  </issues>\n");

    out.push_str("  <limitations>\n");
    for limitation in LIMITATIONS {
        out.push_str("    <limitation>");
        out.push_str(&escape(limitation));
        out.push_str("</limitation>\n");
    }
    out.push_str("  </limitations>\n");
    out.push_str("</document>\n");
    out
}

fn value_attributes(out: &mut String, value: &Value, names: &Catalog) {
    attribute(out, "valueKind", value.kind());
    match value {
        Value::Bool(flag) => attribute(out, "value", flag),
        Value::Hash32(hash) => {
            attribute(out, "value", hash32(*hash));
            name_attributes(out, names, *hash);
        }
        Value::Text(text) => attribute(out, "value", text),
        Value::Name {
            word,
            block,
            offset,
            text,
        } => {
            attribute(out, "word", hash32(*word));
            attribute(out, "block", block);
            attribute(out, "nameOffset", offset);
            match text {
                Ok(text) => attribute(out, "value", text),
                Err(fault) => {
                    attribute(out, "fault", fault.text());
                    attribute(out, "category", fault_category(*fault));
                }
            }
        }
        Value::Empty => {}
        Value::Opaque { width, bytes } | Value::Partial { width, bytes } => {
            attribute(out, "width", width);
            attribute(out, "bytes", bytes_hex(bytes));
        }
    }
}

/// The structures of `document`, in `PSCH` order. A helper for a caller that
/// needs the schema without the instance data.
pub fn structures(document: &Document) -> Vec<(u32, &Structure)> {
    document
        .structures()
        .map(|(entry, structure)| (entry.id, structure))
        .collect()
}

#[cfg(test)]
mod tests;
