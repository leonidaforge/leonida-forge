//! `lforge archive metadata`: the RPF9 table of contents as stored, and its
//! entries where it can be read without decryption.

use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use lforge_binary::Source;
use lforge_rage9::rpf;
use lforge_rage9::rpf::metadata::transform::{self, Algorithm};
use lforge_rage9::rpf::metadata::{
    CompanionStatus, Entry, Error, Field, Layout, Metadata, Prefix, Processing, Stored,
};
use lforge_rage9::rpf::names::{
    self, Builtin, CandidateOutcome, Class, MountPrefix, Namespace, Provenance, Resolver, RowNames,
    StringTable, Types,
};
use serde_json::{Value, json};

use crate::native::{self, Alternates, Authentication};

/// Larger metadata areas are not read.
const MAX_METADATA: u64 = 256 * 1024 * 1024;

pub struct Options {
    pub entries: bool,
    pub limit: usize,
    pub candidates: Vec<PathBuf>,
    pub archive_path: Option<String>,
    pub mount_prefix: Option<String>,
    pub extensions: Vec<Extension>,
    pub executable: Option<PathBuf>,
    pub json: bool,
}

/// A caller-supplied extension mapping, `EXT=TYPE` or `EXT=TYPE:CLASS`.
#[derive(Debug, Clone)]
pub struct Extension {
    extension: String,
    type_id: u8,
    class: Option<Class>,
}

pub fn parse_extension(text: &str) -> Result<Extension, String> {
    let usage = || format!("'{text}' is not EXT=TYPE or EXT=TYPE:hash64|key32");
    let (extension, rest) = text.split_once('=').ok_or_else(usage)?;
    let (type_id, class) = match rest.split_once(':') {
        Some((type_id, class)) => (type_id, Some(class)),
        None => (rest, None),
    };
    let type_id = lforge_binary::parse_offset(type_id)
        .ok()
        .and_then(|id| u8::try_from(id).ok())
        .ok_or_else(usage)?;
    let class = match class {
        None => None,
        Some("hash64") => Some(Class::Hash64),
        Some("key32") => Some(Class::Key32),
        Some(_) => return Err(usage()),
    };
    Ok(Extension {
        extension: extension.to_string(),
        type_id,
        class,
    })
}

impl Extension {
    /// Applies the mapping to `types`: the extension selects the type and,
    /// when given, the type's key class.
    pub fn apply(&self, types: &mut Types) {
        types.insert_extension(self.extension.as_bytes(), self.type_id);
        if let Some(class) = self.class {
            types.insert_class(self.type_id, class);
        }
    }
}

/// The name tables and the address rules they are applied under.
struct Naming {
    sources: Vec<NameSource>,
    sidecar: bool,
    /// The entries of `sources` first, then the built-in ones.
    table: StringTable,
    /// Entries of `table` that `sources` contributed.
    local: usize,
    builtin: Builtin,
    prefix: MountPrefix,
    types: Types,
}

struct NameSource {
    path: PathBuf,
    kind: &'static str,
    namespace: Option<&'static str>,
    entries: usize,
    verified: usize,
    added: usize,
}

impl Naming {
    fn read(options: &Options, archive: &Path) -> Result<Self, String> {
        let tables = native::load_name_tables(archive, &options.candidates)?;
        let addressing = options.archive_path.is_some()
            || options.mount_prefix.is_some()
            || !options.extensions.is_empty();
        if tables.sources.is_empty() && addressing {
            return Err(format!(
                "--archive-path, --mount-prefix and --extension need a name table; \
                 pass --name-file or place one at {}",
                sidecar_path(archive).display()
            ));
        }
        let prefix = match (&options.mount_prefix, &options.archive_path) {
            (Some(mount), _) => MountPrefix::mounted(mount.as_bytes()).ok_or_else(|| {
                format!(
                    "'{mount}' is not a mount prefix: it must end in / or \\ and have at most {} bytes",
                    names::MAX_MOUNT_PREFIX_LEN
                )
            })?,
            (None, Some(archive)) => MountPrefix::from_archive_path(archive.as_bytes())
                .ok_or_else(|| format!("no mount prefix can be derived from '{archive}'"))?,
            (None, None) => MountPrefix::EMPTY,
        };
        let mut types = Types::default();
        for extension in &options.extensions {
            extension.apply(&mut types);
        }
        let sources = tables
            .sources
            .iter()
            .map(|source| NameSource {
                path: source.path.clone(),
                kind: source.kind,
                namespace: source.namespace,
                entries: source.entries,
                verified: source.verified,
                added: source.added,
            })
            .collect();
        Ok(Self {
            sources,
            sidecar: tables.sidecar,
            local: tables.local,
            table: tables.table,
            builtin: tables.builtin,
            prefix,
            types,
        })
    }
}

fn sidecar_path(archive: &Path) -> PathBuf {
    let mut name = archive.file_name().unwrap_or_default().to_os_string();
    name.push(".names.txt");
    archive.with_file_name(name)
}

pub fn run(path: &Path, options: &Options) -> Result<(), String> {
    let naming = Naming::read(options, path)?;
    // Open failures are command failures, not per-archive report states.
    let mut source =
        Source::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    rpf::read_header(&mut source).map_err(|err| format!("{}: {err}", path.display()))?;
    let report = report(path, options, &naming);
    let out = io::stdout().lock();
    let mut out = BufWriter::new(out);
    let result = if options.json {
        serde_json::to_writer_pretty(&mut out, &report)
            .map_err(io::Error::other)
            .and_then(|()| writeln!(out))
    } else {
        write_text(&report, &mut out)
    };
    result
        .and_then(|()| out.flush())
        .or_else(|err| match err.kind() {
            io::ErrorKind::BrokenPipe => Ok(()),
            _ => Err(err),
        })
        .map_err(|err| format!("cannot write output: {err}"))
}

fn range(range: &Range<usize>) -> Value {
    json!({ "start": range.start, "end": range.end })
}

fn prefix_json(prefix: &Prefix) -> Value {
    json!({
        "metadata_end": prefix.metadata_len,
        "primary_end": prefix.primary_len,
        "a_records": prefix.a_records,
        "b_size": prefix.b_len,
        "b_trailer_size": prefix.b_trailer_len,
        "columns": prefix.columns,
        "secondary_columns": prefix.secondary_columns,
        "rows": prefix.rows,
        "cell_width": prefix.cell_width,
        "flags": prefix.flags,
        "selector": prefix.selector,
        "trailer_length": prefix.trailer_len,
    })
}

/// The two competing secondary-area size models, reported as necessary
/// conditions. Header sizes alone do not select one.
fn secondary_models_json(prefix: &Prefix) -> Value {
    let cell = u64::from(prefix.cell_width);
    let d = u64::from(prefix.secondary_columns);
    let rows = u64::from(prefix.rows);
    let metadata_len = u64::from(prefix.metadata_len);
    let store_start = (u64::from(prefix.primary_len) + cell - 1) & !(cell - 1);
    let index_store = d
        .checked_mul(rows)
        .and_then(|l| l.checked_mul(cell))
        .and_then(|l| store_start.checked_add(l))
        .map(|end| (end + 7) & !7);
    let index_fits = index_store.is_some_and(|end| end <= metadata_len);
    let area = metadata_len.saturating_sub(store_start);
    let direct_cells = d.checked_mul(rows);
    let direct_fits = direct_cells.is_some_and(|cells| cells > 0 && area % cells == 0);
    json!({
        "columns_in_secondary_area": prefix.secondary_columns,
        "store_start": store_start,
        "index_store_model": {
            "fits": index_fits,
            "store_end": index_store.map(|end| json!(end)).unwrap_or(Value::Null),
        },
        "direct_value_model": {
            "fits": direct_fits,
            "area_bytes": area,
            "record_bytes": direct_cells.map(|cells| area / cells.max(1)),
        },
        "selected": "none: header sizes alone satisfy or fail both models without deciding between them",
    })
}

fn layout_json(layout: &Layout) -> Value {
    json!({
        "a_table": range(&layout.a_table),
        "b_block": range(&layout.b_block),
        "descriptors": range(&layout.descriptors),
        "primary_cells": range(&layout.primary_cells),
        "primary_pool": range(&layout.primary_pool),
        "secondary_cells": range(&layout.secondary_cells),
        "secondary_pool": range(&layout.secondary_pool),
    })
}

/// The validation chain's cipher passes, as far as the stored bytes tell.
fn passes_json(prefix: &Prefix, processing: Processing) -> Value {
    let static_pass = (prefix.selector != 0).then(|| {
        let index = prefix.selector >> 1;
        let kind = transform::static_kind(index);
        json!({
            "span_set": if prefix.selector & 1 != 0 { "A and B without the trailer" } else { "A and all of B" },
            "descriptor": index,
            "cipher_type": kind,
            "algorithm": match Algorithm::of(kind) {
                Ok(Algorithm::Identity) => "0 (no-op)".to_string(),
                Ok(Algorithm::Cbc) => "0x10 (CBC)".to_string(),
                Ok(Algorithm::Untraced(id)) => format!("{id:#x} (not analyzed)"),
                Err(err) => err.to_string(),
            },
        })
    });
    let archive_pass = match processing.archive_pass {
        Some(true) => json!("required: B sub-block 1 is present"),
        Some(false) => json!("not required: B sub-block 1 is absent"),
        None => json!("unknown: B sub-block 1 lies inside the static pass"),
    };
    let secondary = prefix.metadata_len > prefix.primary_len;
    json!({
        "static_pass": static_pass,
        "archive_pass": archive_pass,
        "secondary_area": if secondary { "non-empty, processed if the archive pass runs" } else { "empty" },
        "secondary_models": secondary_models_json(prefix),
        "signature": "not checked",
    })
}

fn field<T>(value: &Field<T>, show: impl Fn(&T) -> Value) -> Value {
    match value {
        Ok(None) => Value::Null,
        Ok(Some(value)) => show(value),
        Err(reason) => json!({ "malformed": reason }),
    }
}

fn hex<T: std::fmt::UpperHex>(value: T, digits: usize) -> String {
    format!("0x{value:0digits$X}")
}

/// Whether the entry's stored bytes can be read as they are, and why not.
fn raw_json(entry: &Entry, source: &Source, alternates: &[Option<Source>]) -> Value {
    match native::raw_state(entry, source, alternates) {
        native::RawState::Available { size } => json!({ "available": true, "size": size }),
        native::RawState::Unavailable { reason } => {
            json!({ "available": false, "reason": reason })
        }
    }
}

/// How the entry's contents can be obtained: one of the readability states.
/// This reports actual payload readability, not only raw-byte availability.
fn contents_json(
    entry: &Entry,
    source: &Source,
    alternates: &[Option<Source>],
    stream: Option<&lforge_rage9::rpf::metadata::provider::RecognizedSource>,
) -> Value {
    let state = native::contents_state(entry, source, alternates, stream);
    let mut value = json!({ "readable": state.readable, "state": state.state });
    if let Some(reason) = state.reason {
        value["reason"] = json!(reason);
    }
    value
}

fn entry_json(
    entry: &Entry,
    source: &Source,
    alternates: &[Option<Source>],
    names: &RowNames,
    stream: Option<&lforge_rage9::rpf::metadata::provider::RecognizedSource>,
) -> Value {
    let location = &entry.location;
    let mut value = json!({
        "row": entry.row,
        "layout": field(location, |l| json!(format!("{:?}", l.layout))),
        "type_id": field(location, |l| json!(l.type_id)),
        "payload_offset": field(location, |l| json!(l.payload_offset)),
        "stored_size": field(location, |l| json!(l.stored_len)),
        "logical_size": field(location, |l| json!(l.logical_len)),
        "mode": field(location, |l| json!(l.mode)),
        "name_hash": field(&entry.name_hash, |h| json!(hex(*h, 16))),
        "name_key": field(&entry.name_key, |k| json!(hex(*k, 8))),
        "chunks": field(&entry.chunks, |c| json!({ "encoding": c.encoding, "count": c.chunks.len() })),
        "payload_transform": match &entry.payload_transform {
            Ok(flag) => json!(flag),
            Err(reason) => json!({ "malformed": reason }),
        },
        "payload_cipher": match &entry.payload_cipher {
            Ok(None) => Value::Null,
            Ok(Some(cipher)) => crate::rows::cipher_json(cipher),
            Err(reason) => json!({ "malformed": reason }),
        },
        "read_source": match &entry.read_source {
            Ok(None) => json!("main"),
            Ok(Some(index)) => json!(index),
            Err(reason) => json!({ "malformed": reason }),
        },
        "raw": raw_json(entry, source, alternates),
        "contents": contents_json(entry, source, alternates, stream),
    });
    value["name_resolution"] = resolution_json(names);
    value["name"] = match names.display() {
        Some(name) => json!(name),
        None => Value::Null,
    };
    value["names"] = names
        .resolution
        .names()
        .iter()
        .map(|name| json!(names.shown(name)))
        .collect();
    value["ambiguous"] = json!(names.resolution.is_ambiguous());
    value
}

pub(crate) fn resolution_json(row: &RowNames) -> Value {
    let status = if row.resolution.is_ambiguous() {
        "ambiguous"
    } else if row.resolution.is_resolved() {
        "resolved"
    } else {
        "unresolved"
    };
    let namespace = match row.namespace {
        Namespace::Hash64 => json!("hash64"),
        Namespace::Key32 => json!("key32"),
        Namespace::Metadata32 => json!("metadata32"),
        Namespace::Mixed => json!("mixed"),
        Namespace::Unknown => Value::Null,
    };
    json!({
        "status": status,
        "ambiguous": row.resolution.is_ambiguous(),
        "namespace": namespace,
        "candidates": row
            .resolution
            .names()
            .iter()
            .map(|name| json!({
                "name": row.shown(name),
                "text": name.text,
                "provenance": name.provenance.text(),
                "algorithm": match name.algorithm {
                    Class::Hash64 => "hash64",
                    Class::Key32 => "key32",
                    Class::Metadata32 => "metadata32",
                },
                "verified": name.verified,
            }))
            .collect::<Vec<_>>(),
    })
}

fn report(path: &Path, options: &Options, naming: &Naming) -> Value {
    let unreadable = |reason: String| {
        json!({
            "format": "RPF9",
            "state": "unreadable",
            "authentication": { "status": "unavailable", "reason": reason },
            "entries": { "available": false, "reason": reason },
        })
    };
    let mut source = match Source::open(path) {
        Ok(source) => source,
        Err(err) => return unreadable(format!("cannot open {}: {err}", path.display())),
    };
    if let Err(err) = rpf::read_header(&mut source) {
        return unreadable(format!("{}: {err}", path.display()));
    }
    // The header, and at most the A table, decide whether the whole metadata
    // area is worth reading.
    let probe = match Stored::probe(&mut source.clone()) {
        Ok(probe) => probe,
        Err(err) => return unreadable(format!("{}: {err}", path.display())),
    };
    let prefix = probe.prefix;
    let mut report = json!({
        "format": "RPF9",
        "prefix": prefix_json(&prefix),
        "trailer": {
            "length": prefix.trailer_len,
            "payload_end": probe.payload_end,
            "contents": "undecoded",
        },
        "regions": layout_json(&probe.layout),
        "passes": passes_json(&prefix, probe.processing),
        "transformed": false,
        "verified": false,
        "authentication": { "status": "not_attempted" },
    });
    let (metadata, metadata_source, authentication, stream) = if probe.processing.is_none() {
        match Stored::read(&mut source, MAX_METADATA).and_then(Stored::decode) {
            Ok(metadata) => (metadata, source, Authentication::NotApplicable, None),
            Err(err) => {
                report["state"] = json!("stored");
                report["entries"] = json!({ "available": false, "reason": err.to_string() });
                return report;
            }
        }
    } else if options.executable.is_some() {
        match native::open_metadata(path, MAX_METADATA, options.executable.as_deref()) {
            Ok(opened) => (
                opened.metadata,
                opened.source,
                opened.authentication,
                opened.stream,
            ),
            Err(reason) => {
                report["state"] = json!("stored");
                report["authentication"] = json!({ "status": "unavailable", "reason": reason });
                report["entries"] = json!({ "available": false, "reason": reason });
                return report;
            }
        }
    } else {
        let reason = probe
            .unsupported()
            .unwrap_or_else(|| "the metadata is processed".to_string());
        report["state"] = json!("stored");
        report["authentication"] = json!({ "status": "unavailable", "reason": reason });
        report["entries"] = json!({
            "available": false,
            "reason": format!("{}; {reason}", Error::Transformed(probe.processing)),
        });
        return report;
    };
    report["state"] = json!("decoded");
    report["authentication"] = authentication_json(&authentication);
    if let Some(verification) = authentication.report() {
        report["transformed"] = json!(true);
        report["verified"] = json!(true);
        report["passes"]["signature"] = json!("verified");
        if let Some(pass) = verification.archive_pass {
            report["passes"]["archive_pass"] = json!(if pass {
                "required: B sub-block 1 is present"
            } else {
                "not required: B sub-block 1 is absent"
            });
        }
    }
    let alternates = Alternates::resolve(path, &metadata);
    report["entries"] = entries_json(
        &metadata,
        &metadata_source,
        &alternates,
        options,
        naming,
        stream.as_ref(),
    );
    report
}

fn authentication_json(authentication: &Authentication) -> Value {
    match authentication {
        Authentication::NotApplicable => json!({ "status": authentication.status() }),
        Authentication::Authenticated(report) => json!({
            "status": "authenticated",
            "outcome": report.outcome.to_string(),
            "stage": report.stage,
            "signature": report.signature.to_string(),
            "archive_pass": report.archive_pass,
            "candidates": report.candidates,
            "selected_candidate": report.selected_candidate,
        }),
    }
}

/// A summary of the archive's companion files, where it lists any.
fn companions_json(alternates: &Alternates) -> Option<Value> {
    if let Some(problem) = &alternates.problem {
        return Some(json!({ "available": false, "reason": problem }));
    }
    if alternates.records.is_empty() {
        return None;
    }
    let count =
        |kind: fn(&CompanionStatus) -> bool| alternates.statuses.iter().filter(|s| kind(s)).count();
    Some(json!({
        "records": alternates.records.len(),
        "available": count(|s| matches!(s, CompanionStatus::Available(_))),
        "missing": count(|s| matches!(s, CompanionStatus::Missing(_))),
        "invalid": count(|s| matches!(s, CompanionStatus::Invalid(_))),
        "unsupported": count(|s| matches!(s, CompanionStatus::Unsupported(_))),
    }))
}

fn entries_json(
    metadata: &Metadata,
    source: &Source,
    alternates: &Alternates,
    options: &Options,
    naming: &Naming,
    stream: Option<&lforge_rage9::rpf::metadata::provider::RecognizedSource>,
) -> Value {
    let entries: Vec<Entry> = metadata.entries().collect();
    let mut value = json!({
        "available": true,
        "source": "native_toc",
        "rows": entries.len(),
    });
    if let Some(companions) = companions_json(alternates) {
        value["companions"] = companions;
    }
    let resolved = Resolver::new(&naming.table, &naming.types, naming.prefix).resolve(&entries);
    let count = |provenance: Provenance, outcome: fn(&CandidateOutcome) -> bool| {
        resolved
            .candidates
            .iter()
            .filter(|candidate| candidate.provenance == provenance && outcome(&candidate.outcome))
            .count()
    };
    let unresolved = count(Provenance::CandidatePath, |outcome| {
        matches!(outcome, CandidateOutcome::Unresolved(_))
    });
    let unmatched = count(Provenance::CandidatePath, |outcome| {
        matches!(outcome, CandidateOutcome::NoRow)
    });
    let verified = resolved
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.index < naming.local
                && candidate.provenance == Provenance::UserMapping
                && candidate.verified
        })
        .count();
    let named = resolved
        .rows
        .iter()
        .filter(|row| !row.resolution.names().is_empty())
        .count();
    let candidates = naming.table.candidates();
    let mappings = naming.local - candidates;
    value["names"] = json!({
        "source": naming.sources.first().map(|source| source.path.to_string_lossy().into_owned()).unwrap_or_default(),
        "sources": naming
            .sources
            .iter()
            .map(|source| json!({
                "path": source.path.to_string_lossy(),
                "kind": source.kind,
                "namespace": source.namespace,
                "entries": source.entries,
                "verified": source.verified,
                "added": source.added,
            }))
            .collect::<Vec<_>>(),
        "sidecar": naming.sidecar,
        "entries": naming.local,
        "candidates": candidates,
        "mappings": mappings,
        "unresolved_candidates": unresolved,
        "unmatched_candidates": unmatched,
        "named_rows": named,
        "resolved_rows": resolved.rows.iter().filter(|row| row.resolution.is_resolved()).count(),
        "ambiguous_rows": resolved.rows.iter().filter(|row| row.resolution.is_ambiguous()).count(),
        "unresolved_rows": resolved.rows.len() - named,
        "verified_mappings": verified,
        "unconfirmed_mappings": mappings - verified,
        "skipped_lines": naming.table.skipped(),
        "duplicate_lines": naming.table.duplicates(),
        "truncated": naming.table.truncated(),
        "unusable_rows": resolved.unusable_rows,
        "builtin": {
            "entries": naming.builtin.table().entries().len(),
            "sources": naming
                .builtin
                .sources()
                .iter()
                .map(|source| json!({
                    "file": source.file,
                    "path": source.path.as_ref().map(|path| path.to_string_lossy().into_owned()),
                    "entries": source.entries,
                    "verified": source.verified,
                    "added": source.added,
                    "problem": source.problem,
                }))
                .collect::<Vec<_>>(),
        },
    });
    if options.entries {
        value["listed"] = entries
            .iter()
            .take(options.limit)
            .enumerate()
            .map(|(position, entry)| {
                entry_json(
                    entry,
                    source,
                    alternates.sources(),
                    &resolved.rows[position],
                    stream,
                )
            })
            .collect();
    }
    value
}

fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "-".to_string(),
        Value::Object(object) if object.contains_key("malformed") => "malformed".to_string(),
        other => other.to_string(),
    }
}

fn write_text(report: &Value, out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "format:      RPF9")?;
    writeln!(out, "state:       {}", text(&report["state"]))?;
    if let Value::Object(prefix) = &report["prefix"] {
        let p = |key: &str| prefix[key].as_u64().unwrap_or(0);
        writeln!(
            out,
            "metadata:    ends at {:#x}, primary area ends at {:#x}",
            p("metadata_end"),
            p("primary_end")
        )?;
        writeln!(
            out,
            "table:       {} rows, {} columns ({} secondary), {}-byte cells",
            p("rows"),
            p("columns"),
            p("secondary_columns"),
            p("cell_width")
        )?;
        writeln!(
            out,
            "A, B:        {} records, {} bytes ({} trailer)",
            p("a_records"),
            p("b_size"),
            p("b_trailer_size")
        )?;
        writeln!(
            out,
            "flags:       {:#04x}, selector {:#04x}",
            p("flags"),
            p("selector")
        )?;
    }
    if let Value::Object(regions) = &report["regions"] {
        writeln!(out, "regions:")?;
        for (name, region) in regions {
            writeln!(
                out,
                "  {name:<16} {:#x}..{:#x}",
                region["start"].as_u64().unwrap_or(0),
                region["end"].as_u64().unwrap_or(0)
            )?;
        }
    }
    let passes = &report["passes"];
    if passes.is_object() {
        match passes["static_pass"].as_object() {
            None => writeln!(out, "static pass: not required")?,
            Some(pass) => writeln!(
                out,
                "static pass: required, descriptor {}, cipher type {}, algorithm {}",
                pass["descriptor"],
                pass["cipher_type"],
                text(&pass["algorithm"])
            )?,
        }
        writeln!(out, "archive pass: {}", text(&passes["archive_pass"]))?;
        writeln!(out, "secondary:   {}", text(&passes["secondary_area"]))?;
        writeln!(out, "signature:   {}", text(&passes["signature"]))?;
        writeln!(
            out,
            "transformed: {}",
            if report["transformed"] == json!(true) {
                "yes"
            } else {
                "no"
            }
        )?;
        writeln!(
            out,
            "verified:    {}",
            if report["verified"] == json!(true) {
                "yes"
            } else {
                "no"
            }
        )?;
    }
    writeln!(
        out,
        "authentication: {}",
        text(&report["authentication"]["status"])
    )?;
    let entries = &report["entries"];
    if entries["available"] != json!(true) {
        writeln!(
            out,
            "entries:     unavailable: {}",
            text(&entries["reason"])
        )?;
        return Ok(());
    }
    writeln!(out, "entries:     {} rows", entries["rows"])?;
    if let Some(names) = entries["names"].as_object() {
        match names.get("error") {
            Some(error) => writeln!(out, "names:       not matched: {}", text(error))?,
            None => writeln!(
                out,
                "names:       {} of {} candidates unresolved, {} rows named, {} ambiguous \
                 ({} resolved, {} unresolved), {} unverified mappings, {} built-in mappings, \
                 {} skipped lines",
                names["unresolved_candidates"],
                names["candidates"],
                names["named_rows"],
                names["ambiguous_rows"],
                names["resolved_rows"],
                names["unresolved_rows"],
                names["unconfirmed_mappings"],
                names["builtin"]["entries"],
                names["skipped_lines"]
            )?,
        }
    }
    if let Some(companions) = entries["companions"].as_object() {
        match companions.get("reason") {
            Some(reason) => writeln!(out, "companions:  not read: {}", text(reason))?,
            None => writeln!(
                out,
                "companions:  {} ({} available, {} missing, {} invalid, {} unsupported)",
                companions["records"],
                companions["available"],
                companions["missing"],
                companions["invalid"],
                companions["unsupported"]
            )?,
        }
    }
    let Some(listed) = entries["listed"].as_array() else {
        return Ok(());
    };
    writeln!(out)?;
    writeln!(
        out,
        "{:>6} {:<6} {:>4} {:>14} {:>12} {:>12} {:>4} {:>6} {:<18} {:<11} raw",
        "row",
        "layout",
        "type",
        "offset",
        "stored",
        "logical",
        "mode",
        "source",
        "name",
        "contents"
    )?;
    for entry in listed {
        let name = match (&entry["name_hash"], &entry["name_key"]) {
            (Value::Null, Value::Null) => "-".to_string(),
            (Value::Null, key) => format!("key {}", text(key)),
            (hash, _) => text(hash),
        };
        let raw = match entry["raw"]["available"].as_bool() {
            Some(true) => "yes".to_string(),
            _ => text(&entry["raw"]["reason"]),
        };
        let contents = match entry["contents"]["state"].as_str() {
            Some("unsupported_transform") => "transform",
            Some("unsupported_compression") => "compression",
            Some("alternate_source") => "source",
            Some(state) => state,
            None => "-",
        };
        let number = |key: &str| match &entry[key] {
            Value::Number(n) => n
                .as_u64()
                .map_or_else(|| n.to_string(), |n| format!("{n:#x}")),
            other => text(other),
        };
        write!(
            out,
            "{:>6} {:<6} {:>4} {:>14} {:>12} {:>12} {:>4} {:>6} {:<18} {contents:<11} {raw}",
            entry["row"],
            text(&entry["layout"]),
            text(&entry["type_id"]),
            number("payload_offset"),
            number("stored_size"),
            number("logical_size"),
            text(&entry["mode"]),
            text(&entry["read_source"]),
            name,
        )?;
        if let Some(names) = entry["names"].as_array()
            && !names.is_empty()
        {
            let names: Vec<String> = names.iter().map(text).collect();
            let ambiguous = if entry["ambiguous"] == json!(true) {
                " (ambiguous)"
            } else {
                ""
            };
            write!(out, "  {}{ambiguous}", names.join(", "))?;
        }
        writeln!(out)?;
    }
    let rows = entries["rows"].as_u64().unwrap_or(0);
    if rows > listed.len() as u64 {
        writeln!(
            out,
            "... {} more rows, see --limit",
            rows - listed.len() as u64
        )?;
    }
    Ok(())
}
