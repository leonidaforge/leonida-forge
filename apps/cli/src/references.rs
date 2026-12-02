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
use lforge_rage9::rpf::names::{Class, MountPrefix, Resolver, Types, hash64};
use serde::Serialize;
use serde_json::{Value, json};

use crate::native::{self, Alternates, ContentsState, Opened};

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
    /// The resolver reached the type through the no-type fallback.
    pub no_type_fallback: bool,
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
            .map(|outcome| explained(types, &labels, outcome))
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

fn explained(types: &Types, labels: &[String], outcome: Outcome) -> ExplainedVariant {
    let no_type_fallback = reference::uses_no_type_fallback(types, &outcome.variant.text);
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
        no_type_fallback,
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
    /// `both` when another applicable stored column reproduces the hashed
    /// text, `single` when the row stores only the matched column. A row whose
    /// columns disagree is rejected and never appears here.
    columns: &'static str,
}

#[derive(Serialize)]
struct Match {
    variant: String,
    expansion: &'static str,
    algorithm: &'static str,
    key: String,
    type_id: u8,
    hashed: String,
    /// The resolver reached the type through the no-type fallback rather than
    /// a declared extension.
    no_type_fallback: bool,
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
    /// Two rows of one archive store the same key and type: the second is
    /// unreachable through the resolver.
    collision: bool,
    /// The accepted rows span more than one archive, so the reference does not
    /// identify one target by itself.
    ambiguous: bool,
    /// At least one row's applicable column disagreed with the hashed text and
    /// was rejected.
    conflict: bool,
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
    /// Row to its stored 64-bit name hash and 32-bit key.
    columns: HashMap<u32, (Option<u64>, Option<u32>)>,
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
                let resolution = Resolver::layered(
                    &tables.table,
                    tables.builtin().indexed(),
                    &options.types,
                    MountPrefix::EMPTY,
                )
                .resolve(&entries);
                let known: HashMap<u32, bool> = resolution
                    .rows
                    .iter()
                    .map(|names| (names.row, !names.resolution.is_unresolved()))
                    .collect();
                let columns: HashMap<u32, (Option<u64>, Option<u32>)> = entries
                    .iter()
                    .map(|entry| {
                        let (hash, key) = hash_of(entry);
                        (entry.row, (hash, key))
                    })
                    .collect();
                let alternates = Alternates::resolve(path, &opened.metadata);
                summary.archives.push(label(path));
                archives.push(Indexed {
                    label: label(path),
                    opened,
                    alternates,
                    entries,
                    known,
                    columns,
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
    let mut tally = Tally::default();

    'archives: for archive in archives.iter() {
        for entry in &archive.entries {
            if summary.references >= options.max_references {
                summary.truncated = true;
                break 'archives;
            }
            summary.payloads_examined += 1;
            let payload = match read_payload(entry, archive, options.max_payload_bytes, &cancel) {
                Ok(Some(payload)) => payload,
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
            if payload.transformed {
                summary.payloads_transformed += 1;
            }
            if !reference::is_xml(&payload.bytes) {
                summary.payloads_not_xml += 1;
                continue;
            }
            let references =
                match reference::extract_references(&payload.bytes, MAX_DOCUMENT_REFERENCES) {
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
                    &options.types,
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
                        ambiguous: false,
                        conflict: false,
                        matches: Vec::new(),
                        reasons: Vec::new(),
                    },
                    outcomes,
                    &mut summary,
                    &mut tally,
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

    summary.matched_rows = tally.matched.len();
    summary.newly_resolved_rows = tally.new.len();
    summary.newly_resolved_keys = tally.keys.len();
    summary.already_known_rows = tally.matched.len() - tally.new.len();
    // A row that one variant corroborates is not a conflicting row because
    // another spelling of the same reference disagreed with it.
    tally
        .conflicted
        .retain(|row| !tally.corroborated.contains(row) && !tally.single.contains(row));
    summary.corroborated_rows = tally.corroborated.len();
    summary.single_column_rows = tally.single.len();
    summary.conflicting_rows = tally.conflicted.len();
    serde_json::to_value(&summary).map_err(|err| err.to_string())
}

/// What the applicable stored columns say about a matched occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// A second applicable column reproduces the hashed text.
    Corroborated,
    /// The row stores only the column that was matched.
    SingleColumn,
    /// An applicable column disagrees with the hashed text.
    Conflict,
}

/// The identity of one row across the archive list.
type RowId = (usize, u32);

/// Distinct rows per outcome. Sets, so a reference repeated in several
/// documents does not inflate a row count.
#[derive(Default)]
struct Tally {
    matched: HashSet<RowId>,
    new: HashSet<RowId>,
    keys: HashSet<String>,
    corroborated: HashSet<RowId>,
    single: HashSet<RowId>,
    conflicted: HashSet<RowId>,
}

/// Judges one occurrence. A row of the 32-bit class stores both hashes of the
/// same text, so its name hash is independent evidence for the key that was
/// matched; a row of the 64-bit class stores only the hash the match used.
fn verdict(types: &Types, type_id: Option<u8>, hashed: &[u8], stored_hash: Option<u64>) -> Verdict {
    let dual = type_id.is_some_and(|type_id| types.class(type_id) == Some(Class::Key32));
    if !dual {
        return Verdict::SingleColumn;
    }
    match stored_hash {
        Some(hash) if hash == hash64(hashed) => Verdict::Corroborated,
        Some(_) => Verdict::Conflict,
        None => Verdict::SingleColumn,
    }
}

/// The shape of one key's accepted targets: whether two rows of one archive
/// share it, and whether it resolves to more than one row.
///
/// Two rows of one archive with the same key and type cannot both be reached;
/// the resolver returns the first. Rows in different archives are repeated
/// occurrences of one path, not a collision.
fn target_shape(archives: &[usize]) -> (bool, bool) {
    let mut per_archive: HashMap<usize, usize> = HashMap::new();
    for archive in archives {
        *per_archive.entry(*archive).or_default() += 1;
    }
    (
        per_archive.values().any(|rows| *rows > 1),
        archives.len() > 1,
    )
}

fn classify(
    types: &Types,
    archives: &[Indexed],
    mut record: ReferenceRecord,
    outcomes: Vec<Outcome>,
    summary: &mut Summary,
    tally: &mut Tally,
) -> ReferenceRecord {
    let mut matched = false;
    let mut unsupported = true;
    let mut reasons: Vec<String> = Vec::new();
    let mut rejected_all = false;
    for outcome in outcomes {
        let (key, type_id, hashed) = match &outcome.key {
            ReferenceKey::Address {
                key,
                type_id,
                hashed,
            } => (*key, *type_id, hashed.clone()),
            other => {
                if let Some(reason) = other.reason()
                    && !reasons.contains(&reason)
                {
                    reasons.push(reason);
                }
                continue;
            }
        };
        unsupported = false;
        if outcome.rows.is_empty() {
            continue;
        }

        let no_type_fallback = reference::uses_no_type_fallback(types, &outcome.variant.text);
        if no_type_fallback {
            summary.no_type_variants += 1;
        }
        let mut accepted: Vec<MatchRow> = Vec::new();
        let mut accepted_archives: Vec<usize> = Vec::new();
        let mut rejected = 0usize;
        for occurrence in &outcome.rows {
            let Some(archive) = archives.get(occurrence.archive) else {
                continue;
            };
            let (stored_hash, _) = archive
                .columns
                .get(&occurrence.row)
                .copied()
                .unwrap_or((None, None));
            let verdict = verdict(types, occurrence.type_id, &hashed, stored_hash);
            let identity = (occurrence.archive, occurrence.row);
            let columns = match verdict {
                Verdict::Conflict => {
                    // The two columns of this row are hashes of one text, so
                    // they cannot disagree if the candidate is the original.
                    rejected += 1;
                    tally.conflicted.insert(identity);
                    continue;
                }
                Verdict::Corroborated => {
                    tally.corroborated.insert(identity);
                    "both"
                }
                Verdict::SingleColumn => {
                    tally.single.insert(identity);
                    "single"
                }
            };
            matched = true;
            let known = archive.known.get(&occurrence.row).copied().unwrap_or(false);
            tally.matched.insert(identity);
            if !known {
                tally.new.insert(identity);
                tally.keys.insert(key.canonical());
            }
            accepted_archives.push(occurrence.archive);
            accepted.push(MatchRow {
                archive: archive.label.clone(),
                row: occurrence.row,
                type_id: occurrence.type_id,
                known_before: known,
                columns,
            });
        }
        if accepted.is_empty() {
            if rejected > 0 {
                rejected_all = true;
                let reason = "the stored columns disagree with the hashed text".to_string();
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
            continue;
        }
        if rejected > 0 {
            record.conflict = true;
        }
        let (collision, ambiguous) = target_shape(&accepted_archives);
        if collision {
            record.collision = true;
        }
        if ambiguous {
            record.ambiguous = true;
        }
        summary.matched_variants += 1;
        record.matches.push(Match {
            variant: outcome.variant.text,
            expansion: outcome.variant.expansion.text(),
            algorithm: key.class().namespace(),
            key: key.canonical(),
            type_id,
            hashed: String::from_utf8_lossy(&hashed).into_owned(),
            no_type_fallback,
            rows: accepted,
        });
    }
    record.status = if matched {
        summary.matched += 1;
        "matched"
    } else if rejected_all {
        summary.conflicting += 1;
        "conflicting"
    } else if unsupported {
        summary.unsupported += 1;
        "unsupported"
    } else {
        summary.unmatched += 1;
        "unmatched"
    };
    if record.collision {
        summary.hash_collisions += 1;
    }
    if record.ambiguous {
        summary.ambiguous_references += 1;
    }
    record.reasons = reasons;
    record
}

/// A payload read for reference extraction.
struct ReadPayload {
    bytes: Vec<u8>,
    /// The bytes came through the payload transform.
    transformed: bool,
}

/// Reads the bytes of `entry`, through the payload transform when the entry
/// is behind it and the executable key state is available. Decoding reuses
/// the shared reader; nothing is decoded here a second way.
fn read_payload(
    entry: &Entry,
    archive: &Indexed,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<Option<ReadPayload>, String> {
    let source = &archive.opened.source;
    let alternates = archive.alternates.sources();
    let transformed = matches!(entry.payload_transform, Ok(true));
    let state = native::contents_state(entry, source, alternates, archive.opened.stream.as_ref());
    let mut payload = if state.state == "transform_available" {
        let stream = archive
            .opened
            .stream
            .as_ref()
            .ok_or_else(|| payload_skip_reason(&state))?;
        native::transformed_payload(entry, source, &archive.alternates, stream)?
    } else if state.readable == Some(false) {
        return Err(payload_skip_reason(&state));
    } else {
        entry
            .payload(source, alternates)
            .map_err(|err| metadata_reason(&err))?
    };
    if payload.len() > limit {
        let type_id = entry
            .type_id()
            .map(|type_id| type_id.to_string())
            .unwrap_or_else(|| "none".to_string());
        return Err(format!(
            "payload larger than --max-payload-bytes (type {type_id})"
        ));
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
    Ok(Some(ReadPayload { bytes, transformed }))
}

/// A stable reason for a payload the shared reader cannot decode.
fn payload_skip_reason(state: &ContentsState) -> String {
    match state.state {
        "transform_key_missing" => "payload transform: no executable key state".to_string(),
        "unsupported_transform" => "payload transform: unsupported".to_string(),
        "unsupported_compression" => "unsupported compression".to_string(),
        "alternate_source" => "unavailable read source".to_string(),
        "malformed" => "malformed payload metadata".to_string(),
        other => format!("unsupported payload ({other})"),
    }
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
    payloads_transformed: usize,
    payloads_not_xml: usize,
    skip_reasons: BTreeMap<String, usize>,
    documents_parsed: usize,
    document_errors: usize,
    references: usize,
    distinct_references: usize,
    variants: usize,
    /// Matched variants whose extension had no declared mapping and used the
    /// no-type fallback.
    no_type_variants: usize,
    matched: usize,
    matched_variants: usize,
    unmatched: usize,
    unsupported: usize,
    conflicting: usize,
    /// References whose key and type matched two rows of one archive.
    hash_collisions: usize,
    /// References whose accepted rows span more than one archive.
    ambiguous_references: usize,
    matched_rows: usize,
    newly_resolved_rows: usize,
    newly_resolved_keys: usize,
    already_known_rows: usize,
    corroborated_rows: usize,
    single_column_rows: usize,
    conflicting_rows: usize,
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
            payloads_transformed: 0,
            payloads_not_xml: 0,
            skip_reasons: BTreeMap::new(),
            documents_parsed: 0,
            document_errors: 0,
            references: 0,
            distinct_references: 0,
            variants: 0,
            no_type_variants: 0,
            matched: 0,
            matched_variants: 0,
            unmatched: 0,
            unsupported: 0,
            conflicting: 0,
            hash_collisions: 0,
            ambiguous_references: 0,
            matched_rows: 0,
            newly_resolved_rows: 0,
            newly_resolved_keys: 0,
            already_known_rows: 0,
            corroborated_rows: 0,
            single_column_rows: 0,
            conflicting_rows: 0,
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
        assert_eq!(label(Path::new("D:/synthetic/levels.rpf")), "levels.rpf");
        assert_eq!(label(Path::new("core_bvh4.rpf")), "core_bvh4.rpf");
    }

    #[test]
    fn one_target_is_neither_a_collision_nor_ambiguous() {
        assert_eq!(target_shape(&[0]), (false, false));
    }

    #[test]
    fn two_rows_of_one_archive_are_a_collision() {
        assert_eq!(target_shape(&[0, 0]), (true, true));
    }

    #[test]
    fn two_archives_are_ambiguous_not_a_collision() {
        assert_eq!(target_shape(&[0, 1]), (false, true));
    }

    #[test]
    fn a_repeat_across_archives_is_both() {
        assert_eq!(target_shape(&[0, 1, 1]), (true, true));
    }

    #[test]
    fn the_two_columns_of_a_dual_column_row_corroborate_the_text() {
        let types = Types::default();
        let hashed = b"include/ps5_corebvh_rpfs.meta";
        assert_eq!(
            verdict(&types, Some(255), hashed, Some(hash64(hashed))),
            Verdict::Corroborated
        );
        assert_eq!(
            verdict(&types, Some(255), hashed, Some(hash64(b"other/path"))),
            Verdict::Conflict
        );
        assert_eq!(
            verdict(&types, Some(255), hashed, None),
            Verdict::SingleColumn
        );
    }

    #[test]
    fn a_single_column_row_is_not_corroborated() {
        let types = Types::default();
        let hashed = b"levels/a/b";
        // Type 0 is the 64-bit class and stores no key column.
        assert_eq!(
            verdict(&types, Some(0), hashed, Some(hash64(hashed))),
            Verdict::SingleColumn
        );
    }

    #[test]
    fn payload_skip_reasons_are_stable() {
        let state = |state: &'static str| ContentsState {
            readable: Some(false),
            state,
            reason: None,
        };
        assert_eq!(
            payload_skip_reason(&state("transform_key_missing")),
            "payload transform: no executable key state"
        );
        assert_eq!(
            payload_skip_reason(&state("unsupported_transform")),
            "payload transform: unsupported"
        );
        assert_eq!(
            payload_skip_reason(&state("unsupported_compression")),
            "unsupported compression"
        );
    }
}
