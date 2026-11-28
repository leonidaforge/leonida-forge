//! Reference-driven name research.
//!
//! `explain` reports what the engine's resolver makes of one reference and both
//! published hashes of it, so an observation can be compared with each
//! algorithm without guessing. `scan` reads the structured payloads of the
//! given archives, extracts the file references they spell out and matches them
//! against a row index built from the same archives.
//!
//! Both are diagnostics. A match proves that the reference text hashes to a
//! stored key under a documented rule; it does not prove that the game used the
//! text as the original file name.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use lforge_rage9::rpf::metadata::{Entry, Error as MetadataError};
use lforge_rage9::rpf::names::index::HashIndex;
use lforge_rage9::rpf::names::reference::{self, Outcome, ReferenceKey};
use lforge_rage9::rpf::names::{MountPrefix, Resolver, Types};
use serde::Serialize;
use serde_json::{Value, json};

use crate::native::{self, Alternates, Opened};

const MAX_METADATA: u64 = 256 * 1024 * 1024;
const MAX_DOCUMENT_REFERENCES: usize = 4096;

/// One explained variant of a reference.
#[derive(Debug, Clone, Serialize)]
pub struct ExplainedVariant {
    pub variant: String,
    pub expansion: &'static str,
    /// `matched`, `no_row`, `unsupported_extension`, `outside_prefix`, `nul`
    /// or `unknown_class`.
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_id: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hashed: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<EvidencedRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvidencedRow {
    pub archive: String,
    pub row: u32,
    pub type_id: Option<u8>,
}

/// Explains each reference: every bounded variant, the engine key it resolves
/// to, and the rows of `archive` (when given) it addresses.
pub fn explain(
    references: &[String],
    types: &Types,
    archive: Option<&Path>,
    executable: Option<&Path>,
) -> Result<Value, String> {
    let cancel = AtomicBool::new(false);
    let mut labels = Vec::new();
    let mut index = HashIndex::default();
    if let Some(path) = archive {
        let opened = native::open_metadata_cancellable(path, MAX_METADATA, executable, &cancel)?;
        labels.push(label(path));
        for entry in opened.metadata.entries() {
            let (hash, key) = hash_of(&entry);
            index.insert_row(0, entry.row, entry.type_id(), hash, key);
        }
    }
    let mut records = Vec::new();
    for text in references {
        let variants: Vec<ExplainedVariant> = reference::outcomes(types, text, &index)
            .into_iter()
            .map(|outcome| explained(&labels, outcome))
            .collect();
        let (whole_joaat, whole_hash64) = reference::hashes(text);
        let stem = reference::split_extension(text).map(|(stem, extension)| {
            let (joaat, hash64) = reference::hashes(stem);
            json!({
                "stem": stem,
                "extension": extension,
                "joaat": format!("0x{joaat:08X}"),
                "hash64": format!("0x{hash64:016X}"),
            })
        });
        records.push(json!({
            "reference": text,
            "hashes": {
                "whole": {
                    "joaat": format!("0x{whole_joaat:08X}"),
                    "hash64": format!("0x{whole_hash64:016X}"),
                },
                "stem": stem,
            },
            "variants": variants,
        }));
    }
    Ok(json!({
        "schema": "leonida-forge.reference-explain/1",
        "archives": labels,
        "references": records,
    }))
}

fn explained(labels: &[String], outcome: Outcome) -> ExplainedVariant {
    let (status, algorithm, key, type_id, hashed) = match &outcome.key {
        ReferenceKey::Address {
            key,
            type_id,
            hashed,
        } => {
            let status = if outcome.rows.is_empty() {
                "no_row"
            } else {
                "matched"
            };
            (
                status,
                Some(key.class().namespace()),
                Some(key.canonical()),
                Some(*type_id),
                Some(String::from_utf8_lossy(hashed).into_owned()),
            )
        }
        ReferenceKey::UnsupportedExtension(_) => ("unsupported_extension", None, None, None, None),
        ReferenceKey::OutsidePrefix => ("outside_prefix", None, None, None, None),
        ReferenceKey::Nul => ("nul", None, None, None, None),
        ReferenceKey::UnknownClass(_) => ("unknown_class", None, None, None, None),
    };
    ExplainedVariant {
        variant: outcome.variant.text,
        expansion: outcome.variant.expansion.text(),
        status,
        algorithm,
        key,
        type_id,
        hashed,
        rows: outcome
            .rows
            .iter()
            .map(|occurrence| EvidencedRow {
                archive: labels.get(occurrence.archive).cloned().unwrap_or_default(),
                row: occurrence.row,
                type_id: occurrence.type_id,
            })
            .collect(),
        reason: outcome.key.reason(),
    }
}

/// What one `scan` run needs.
pub struct ScanOptions {
    pub archives: Vec<PathBuf>,
    pub executable: PathBuf,
    pub output: PathBuf,
    pub overwrite: bool,
    pub candidates: Vec<PathBuf>,
    pub types: Types,
    pub max_payload_bytes: u64,
    pub max_references: usize,
}

#[derive(Serialize)]
struct Source {
    archive: String,
    row: u32,
}

#[derive(Serialize)]
struct MatchRow {
    archive: String,
    row: u32,
    type_id: Option<u8>,
    known_before: bool,
}

#[derive(Serialize)]
struct Match {
    variant: String,
    expansion: &'static str,
    algorithm: &'static str,
    key: String,
    type_id: u8,
    hashed: String,
    rows: Vec<MatchRow>,
}

#[derive(Serialize)]
struct ReferenceRecord {
    kind: &'static str,
    reference: String,
    source: Source,
    element: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    attribute: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    status: &'static str,
    collision: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    matches: Vec<Match>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reasons: Vec<String>,
}

struct Indexed {
    label: String,
    opened: Opened,
    alternates: Alternates,
    entries: Vec<Entry>,
    /// Row to whether the supplied name tables already resolve it.
    known: HashMap<u32, bool>,
}

/// Reads the structured payloads of `options.archives`, extracts their file
/// references and matches them against the rows of the same archives. Writes
/// one JSON object per reference to `options.output` and returns the summary.
pub fn scan(options: ScanOptions) -> Result<Value, String> {
    if options.archives.is_empty() {
        return Err("at least one --archive is required".to_string());
    }
    if options.output.exists() && !options.overwrite {
        return Err(format!(
            "{} already exists; pass --overwrite to replace it",
            options.output.display()
        ));
    }
    let cancel = AtomicBool::new(false);
    let tables = native::load_name_tables(&options.archives[0], &options.candidates)?;
    let mut summary = Summary::new();
    let mut archives = Vec::new();
    for path in &options.archives {
        match native::open_metadata_cancellable(
            path,
            MAX_METADATA,
            Some(&options.executable),
            &cancel,
        ) {
            Ok(opened) => {
                let entries: Vec<Entry> = opened.metadata.entries().collect();
                let resolution = Resolver::new(&tables.table, &options.types, MountPrefix::EMPTY)
                    .resolve(&entries);
                let known: HashMap<u32, bool> = resolution
                    .rows
                    .iter()
                    .map(|names| (names.row, !names.resolution.is_unresolved()))
                    .collect();
                let alternates = Alternates::resolve(path, &opened.metadata);
                summary.archives.push(label(path));
                archives.push(Indexed {
                    label: label(path),
                    opened,
                    alternates,
                    entries,
                    known,
                });
            }
            Err(reason) => summary.skipped.push(json!({
                "archive": label(path),
                "reason": reason,
            })),
        }
    }
    if archives.is_empty() {
        return Err("no archive could be opened".to_string());
    }

    let mut index = HashIndex::default();
    for (number, archive) in archives.iter().enumerate() {
        for entry in &archive.entries {
            let (hash, key) = hash_of(entry);
            index.insert_row(number, entry.row, entry.type_id(), hash, key);
        }
    }
    summary.rows = index.rows();

    let file = File::create(&options.output)
        .map_err(|err| format!("cannot create {}: {err}", options.output.display()))?;
    let mut writer = BufWriter::new(file);
    let mut distinct: HashSet<String> = HashSet::new();
    let mut matched_rows: HashSet<(usize, u32)> = HashSet::new();
    let mut new_rows: HashSet<(usize, u32)> = HashSet::new();
    let mut new_keys: HashSet<String> = HashSet::new();

    'archives: for archive in archives.iter() {
        for entry in &archive.entries {
            if summary.references >= options.max_references {
                summary.truncated = true;
                break 'archives;
            }
            summary.payloads_examined += 1;
            let bytes = match read_payload(entry, archive, options.max_payload_bytes, &cancel) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    summary.payloads_skipped += 1;
                    *summary
                        .skip_reasons
                        .entry("empty payload".to_string())
                        .or_default() += 1;
                    continue;
                }
                Err(reason) => {
                    summary.payloads_skipped += 1;
                    *summary.skip_reasons.entry(reason).or_default() += 1;
                    continue;
                }
            };
            summary.payloads_read += 1;
            if !reference::is_xml(&bytes) {
                continue;
            }
            let references = match reference::extract_references(&bytes, MAX_DOCUMENT_REFERENCES) {
                Ok(references) => references,
                Err(_) => {
                    summary.document_errors += 1;
                    continue;
                }
            };
            summary.documents_parsed += 1;
            for found in references {
                if summary.references >= options.max_references {
                    summary.truncated = true;
                    break 'archives;
                }
                summary.references += 1;
                if distinct.insert(found.text.clone()) {
                    summary.distinct_references += 1;
                }
                if let Some(platform) = &found.platform {
                    *summary.platforms.entry(platform.clone()).or_default() += 1;
                }
                let outcomes = reference::outcomes(&options.types, &found.text, &index);
                summary.variants += outcomes.len();
                let record = classify(
                    &archives,
                    ReferenceRecord {
                        kind: "reference",
                        reference: found.text,
                        source: Source {
                            archive: archive.label.clone(),
                            row: entry.row,
                        },
                        element: found.element,
                        attribute: found.attribute,
                        platform: found.platform,
                        status: "unmatched",
                        collision: false,
                        matches: Vec::new(),
                        reasons: Vec::new(),
                    },
                    outcomes,
                    &mut summary,
                    &mut matched_rows,
                    &mut new_rows,
                    &mut new_keys,
                );
                serde_json::to_writer(&mut writer, &record)
                    .map_err(|err| format!("cannot write {}: {err}", options.output.display()))?;
                writer
                    .write_all(b"\n")
                    .map_err(|err| format!("cannot write {}: {err}", options.output.display()))?;
            }
        }
    }
    writer
        .flush()
        .map_err(|err| format!("cannot write {}: {err}", options.output.display()))?;

    summary.matched_rows = matched_rows.len();
    summary.newly_resolved_rows = new_rows.len();
    summary.newly_resolved_keys = new_keys.len();
    summary.already_known_rows = matched_rows.len() - new_rows.len();
    serde_json::to_value(&summary).map_err(|err| err.to_string())
}

fn classify(
    archives: &[Indexed],
    mut record: ReferenceRecord,
    outcomes: Vec<Outcome>,
    summary: &mut Summary,
    matched_rows: &mut HashSet<(usize, u32)>,
    new_rows: &mut HashSet<(usize, u32)>,
    new_keys: &mut HashSet<String>,
) -> ReferenceRecord {
    let mut matched = false;
    let mut unsupported = true;
    let mut reasons: Vec<String> = Vec::new();
    for outcome in outcomes {
        match &outcome.key {
            ReferenceKey::Address {
                key,
                type_id,
                hashed,
            } => {
                unsupported = false;
                if outcome.rows.is_empty() {
                    continue;
                }
                matched = true;
                if outcome.rows.len() > 1 {
                    record.collision = true;
                }
                let rows: Vec<MatchRow> = outcome
                    .rows
                    .iter()
                    .map(|occurrence| {
                        let known = archives
                            .get(occurrence.archive)
                            .and_then(|archive| archive.known.get(&occurrence.row))
                            .copied()
                            .unwrap_or(false);
                        let identity = (occurrence.archive, occurrence.row);
                        matched_rows.insert(identity);
                        if !known {
                            new_rows.insert(identity);
                            new_keys.insert(key.canonical());
                        }
                        MatchRow {
                            archive: archives
                                .get(occurrence.archive)
                                .map(|archive| archive.label.clone())
                                .unwrap_or_default(),
                            row: occurrence.row,
                            type_id: occurrence.type_id,
                            known_before: known,
                        }
                    })
                    .collect();
                summary.matched_variants += 1;
                record.matches.push(Match {
                    variant: outcome.variant.text,
                    expansion: outcome.variant.expansion.text(),
                    algorithm: key.class().namespace(),
                    key: key.canonical(),
                    type_id: *type_id,
                    hashed: String::from_utf8_lossy(hashed).into_owned(),
                    rows,
                });
            }
            other => {
                if let Some(reason) = other.reason()
                    && !reasons.contains(&reason)
                {
                    reasons.push(reason);
                }
            }
        }
    }
    record.status = if matched {
        summary.matched += 1;
        "matched"
    } else if unsupported {
        summary.unsupported += 1;
        "unsupported"
    } else {
        summary.unmatched += 1;
        "unmatched"
    };
    if record.collision {
        summary.collisions += 1;
    }
    record.reasons = reasons;
    record
}

fn read_payload(
    entry: &Entry,
    archive: &Indexed,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<Option<Vec<u8>>, String> {
    let mut payload = entry
        .payload(&archive.opened.source, archive.alternates.sources())
        .map_err(|err| metadata_reason(&err))?;
    if payload.len() > limit {
        return Err("payload larger than --max-payload-bytes".to_string());
    }
    let mut bytes = Vec::with_capacity(payload.len() as usize);
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match payload.read_cancellable(&mut buffer, cancel) {
            Ok(0) => break,
            Ok(read) => bytes.extend_from_slice(&buffer[..read]),
            Err(err) => return Err(err.to_string()),
        }
    }
    if bytes.is_empty() {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn hash_of(entry: &Entry) -> (Option<u64>, Option<u32>) {
    (
        entry.name_hash.as_ref().ok().and_then(|value| *value),
        entry.name_key.as_ref().ok().and_then(|value| *value),
    )
}

fn metadata_reason(err: &MetadataError) -> String {
    match err {
        MetadataError::Encoded { encoding, .. } => (*encoding).to_string(),
        MetadataError::Undecodable { .. } => "unsupported compression".to_string(),
        MetadataError::ReadSource { .. } => "unavailable read source".to_string(),
        MetadataError::Io(_) => "read error".to_string(),
        _ => "malformed payload metadata".to_string(),
    }
}

/// The archive's file name, as the report names it.
fn label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[derive(Debug, Serialize)]
struct Summary {
    schema: &'static str,
    archives: Vec<String>,
    skipped: Vec<Value>,
    rows: usize,
    payloads_examined: usize,
    payloads_read: usize,
    payloads_skipped: usize,
    skip_reasons: BTreeMap<String, usize>,
    documents_parsed: usize,
    document_errors: usize,
    references: usize,
    distinct_references: usize,
    variants: usize,
    matched: usize,
    matched_variants: usize,
    unmatched: usize,
    unsupported: usize,
    collisions: usize,
    matched_rows: usize,
    newly_resolved_rows: usize,
    newly_resolved_keys: usize,
    already_known_rows: usize,
    platforms: BTreeMap<String, usize>,
    truncated: bool,
}

impl Summary {
    fn new() -> Self {
        Self {
            schema: "leonida-forge.reference-scan/1",
            archives: Vec::new(),
            skipped: Vec::new(),
            rows: 0,
            payloads_examined: 0,
            payloads_read: 0,
            payloads_skipped: 0,
            skip_reasons: BTreeMap::new(),
            documents_parsed: 0,
            document_errors: 0,
            references: 0,
            distinct_references: 0,
            variants: 0,
            matched: 0,
            matched_variants: 0,
            unmatched: 0,
            unsupported: 0,
            collisions: 0,
            matched_rows: 0,
            newly_resolved_rows: 0,
            newly_resolved_keys: 0,
            already_known_rows: 0,
            platforms: BTreeMap::new(),
            truncated: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_use_the_file_name() {
        assert_eq!(label(Path::new("D:/GTA VI/levels.rpf")), "levels.rpf");
        assert_eq!(label(Path::new("core_bvh4.rpf")), "core_bvh4.rpf");
    }
}
