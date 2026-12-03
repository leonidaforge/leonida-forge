//! `lforge names metadata`: the identifier inventory of decoded metadata, the
//! candidate names outside those payloads that reproduce the identifiers, and
//! the coverage a name file achieves.
//!
//! The workflow is three steps because the third needs the first two:
//!
//! 1. `inventory` decodes every metadata resource under a root and writes what
//!    the decoder establishes as a stored identifier.
//! 2. `build` reads that inventory and offers candidate strings from the
//!    sources the caller selects. A text that names nothing in the inventory is
//!    not stored, which is what keeps the pass bounded.
//! 3. `coverage` measures a name file against an inventory without another
//!    scan, so a source can be added or dropped and remeasured cheaply.
//!
//! Nothing here writes into a tracked file: the inventory and the name file are
//! the caller's own artifacts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use clap::Subcommand;
use lforge_binary::pe::ExecutableView;
use lforge_core::metadata::{self, Document};
use lforge_rage9::odrp::Document as OdrpDocument;
use lforge_rage9::psin::pso::{
    ArrayElements, Content, Document as PsoDocument, FieldValue, PoolEntry, PoolKind, Record, Value,
};
use lforge_rage9::rpf::names::{
    Limits as StringLimits, StringTable, extract_identifiers, extract_strings,
};
use lforge_rage9::schema::Source as NameSource;
use lforge_rage9::schema::{Catalog, Category, Coverage, Inventory, Resource};
use serde_json::{Value as Json, json};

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
    /// zero, so this is the tail evidence a narrower width rests on.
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
pub fn unresolved_fields(
    document: &PsoDocument,
) -> BTreeMap<(u32, &'static str), UnresolvedEvidence> {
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

use crate::native::{self, Alternates, Opened, ScanLimits};
use crate::output;

/// The schema of an identifier inventory document.
const INVENTORY_SCHEMA: &str = "leonida-forge.metadata-identifiers/1";
/// The largest metadata area one archive may store.
const MAX_METADATA: u64 = 256 * 1024 * 1024;
/// The largest payload one row may decode to.
const MAX_PAYLOAD: u64 = 64 * 1024 * 1024;
/// The most spooled bytes the nested walk may borrow.
const MAX_SPOOL_BYTES: u64 = 1024 * 1024 * 1024;
/// How much of a row is read before its signature decides whether to read the
/// rest. `0DRP` carries its tag at `+0x10`, so 32 bytes cover every format.
const HEAD_BYTES: u64 = 32;
/// The largest stored inventory this build reads.
const MAX_INVENTORY_BYTES: u64 = 512 * 1024 * 1024;
/// The largest name table, name list or seed file this build reads.
const MAX_NAME_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// How much of a file is read to find its declaration.
const SNIFF_BYTES: u64 = 4096;
/// The most one executable section contributes to the metadata source.
const MAX_SECTION_BYTES: u64 = 64 * 1024 * 1024;
/// The most an executable contributes over every section.
const MAX_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Subcommand)]
pub enum Command {
    /// Decode the metadata resources under a root and write their identifier
    /// inventory
    Inventory {
        /// An .rpf file or a directory searched recursively for .rpf files
        root: PathBuf,
        /// A local GTA VI executable; authenticates processed metadata
        #[arg(long = "exe")]
        exe: Option<PathBuf>,
        /// Where to write the inventory
        #[arg(long)]
        output: PathBuf,
        /// Replace an existing inventory
        #[arg(long)]
        overwrite: bool,
        /// Row types to consider, comma-separated. Empty considers every row,
        /// so a metadata payload is never missed because of its declared type
        #[arg(long, value_delimiter = ',')]
        types: Vec<u8>,
        /// Collect what the decoded documents' blocks and fields hold, so an
        /// unsupported type is reported with the storage shape it appeared in
        #[arg(long)]
        storage: bool,
        /// Enter archives stored inside rows
        #[arg(long)]
        recursive: bool,
        #[arg(long, default_value_t = 64)]
        max_archives: usize,
        #[arg(long, default_value_t = 16)]
        max_depth: usize,
        /// The most rows the walk examines
        #[arg(long, default_value_t = 1_000_000)]
        max_rows: u64,
        /// Print the summary as JSON
        #[arg(long)]
        json: bool,
    },
    /// Offer candidate names from the selected sources and write a name file
    Build {
        /// The inventory `inventory` wrote
        #[arg(long)]
        inventory: PathBuf,
        /// Where to write the metadata name file
        #[arg(long)]
        output: PathBuf,
        /// Replace an existing name file
        #[arg(long)]
        overwrite: bool,
        /// A name table to offer as dictionary candidates
        #[arg(long = "dictionary")]
        dictionaries: Vec<PathBuf>,
        /// A name list documented for an earlier RAGE generation
        #[arg(long = "previous-generation")]
        previous: Vec<PathBuf>,
        /// An identity someone established, with its basis, in a schema name
        /// file
        #[arg(long = "seed")]
        seeds: Vec<PathBuf>,
        /// A local GTA VI executable whose initialized sections offer
        /// candidates
        #[arg(long = "exe")]
        exe: Option<PathBuf>,
        /// An .rpf file or a directory whose RBF0 and 0DRP payloads offer
        /// candidates
        #[arg(long)]
        root: Option<PathBuf>,
        /// Row types to consider for the document sources. Use the same set
        /// the inventory was built from
        #[arg(long, value_delimiter = ',')]
        types: Vec<u8>,
        /// Which sources to offer, comma-separated: dictionary, executable,
        /// rbf0, rbf0-text, odrp-text, previous-generation, seeded
        #[arg(long, value_delimiter = ',', default_value = "dictionary")]
        sources: Vec<String>,
        #[arg(long, default_value_t = 64)]
        max_archives: usize,
        #[arg(long, default_value_t = 16)]
        max_depth: usize,
        #[arg(long, default_value_t = 1_000_000)]
        max_strings: usize,
        /// The most rows the document walk examines
        #[arg(long, default_value_t = 1_000_000)]
        max_rows: u64,
        /// Print the summary as JSON
        #[arg(long)]
        json: bool,
    },
    /// Measure a name file against an inventory, without decoding anything
    Coverage {
        #[arg(long)]
        inventory: PathBuf,
        /// Metadata name files or plain name lists
        #[arg(long = "names")]
        names: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Inventory {
            root,
            exe,
            output,
            overwrite,
            types,
            storage,
            recursive,
            max_archives,
            max_depth,
            max_rows,
            json,
        } => {
            let cancel = AtomicBool::new(false);
            let limits = WalkLimits {
                archives: ScanLimits {
                    max_depth,
                    max_archives,
                },
                max_depth,
                max_rows,
                recursive,
            };
            let (inventory, report, storage) =
                collect(&root, exe.as_deref(), &types, limits, &cancel, storage)?;
            let document = inventory_json(&inventory, &report, storage.as_ref());
            let bytes = serde_json::to_vec_pretty(&document)
                .map_err(|err| format!("cannot serialise the inventory: {err}"))?;
            output::ensure_not_input(&output, &[root.as_path()])?;
            let written = output::write_file(&output, overwrite, |writer| {
                writer
                    .write_all(&bytes)
                    .map_err(|err| output::write_error(&output, err))?;
                Ok(bytes.len() as u64)
            })?;
            let summary =
                inventory_summary(&inventory, &report, storage.as_ref(), &output, written);
            if json {
                print_json(&summary)
            } else {
                print_inventory_text(&summary)
            }
        }
        Command::Build {
            inventory,
            output,
            overwrite,
            dictionaries,
            previous,
            seeds,
            exe,
            root,
            types,
            sources,
            max_archives,
            max_depth,
            max_strings,
            max_rows,
            json,
        } => {
            let inventory = read_inventory(&inventory)?;
            let config = BuildConfig {
                dictionaries,
                previous,
                seeds,
                exe,
                root,
                types,
                sources,
                max_archives,
                max_depth,
                max_strings,
                max_rows,
            };
            let (catalog, report) = build(&inventory, &config)?;
            let text = catalog.to_text();
            output::write_file(&output, overwrite, |writer| {
                writer
                    .write_all(text.as_bytes())
                    .map_err(|err| output::write_error(&output, err))?;
                Ok(text.len() as u64)
            })?;
            let summary = coverage_json(
                &inventory,
                &catalog,
                &output,
                text.len() as u64,
                Some(&report),
            );
            if json {
                print_json(&summary)
            } else {
                print_coverage_text(&summary)
            }
        }
        Command::Coverage {
            inventory,
            names,
            json,
        } => {
            let inventory = read_inventory(&inventory)?;
            let mut catalog = Catalog::new();
            for path in &names {
                catalog.merge(read_names(path)?);
            }
            let summary = coverage_json(&inventory, &catalog, &PathBuf::new(), 0, None);
            if json {
                print_json(&summary)
            } else {
                print_coverage_text(&summary)
            }
        }
    }
}

fn print_json(value: &Json) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(value).map_err(|err| err.to_string())?
    );
    Ok(())
}

// ---------------------------------------------------------------- the walk

#[derive(Debug, Clone, Copy)]
struct WalkLimits {
    archives: ScanLimits,
    max_depth: usize,
    max_rows: u64,
    recursive: bool,
}

/// What one decoded document offered the walk.
struct DocumentRef<'a> {
    archive: &'a str,
    row: u32,
}

/// What a row held. Every row of every archive is examined, so a metadata
/// payload is never missed because its row declares another type; `--types`
/// narrows that set when the caller wants one.
#[derive(Debug)]
enum Decoded {
    /// The payload's own bytes name no format this build decodes.
    NotMetadata,
    Document {
        format: &'static str,
        document: Box<Document>,
    },
    /// A metadata signature this build recognises and could not decode.
    Undecodable {
        format: &'static str,
        reason: String,
    },
}

#[derive(Debug, Default)]
struct WalkReport {
    archives: u64,
    /// Every row examined.
    rows: u64,
    /// Rows whose payload carries a metadata signature, by format.
    signatures: BTreeMap<&'static str, u64>,
    documents: u64,
    /// Documents that decoded, by format.
    decoded: BTreeMap<&'static str, u64>,
    /// Why a row could not be read or decoded, by reason.
    skipped: BTreeMap<String, u64>,
    truncated: bool,
}

impl WalkReport {
    fn signatures_total(&self) -> u64 {
        self.signatures.values().sum()
    }

    /// Rows read that hold no metadata payload.
    fn not_metadata(&self) -> u64 {
        self.rows - self.signatures_total()
    }

    /// Metadata payloads that did not decode.
    fn undecodable(&self) -> u64 {
        self.signatures_total() - self.documents
    }
}

/// The archive's label: its path relative to the root, `/`-separated. A file
/// root strips to nothing, so the archive is named by itself.
fn relative(root: &Path, path: &Path) -> String {
    let stripped = path.strip_prefix(root).unwrap_or(path);
    let name = if stripped.as_os_str().is_empty() {
        path.file_name().unwrap_or(stripped.as_os_str())
    } else {
        stripped.as_os_str()
    };
    Path::new(name).to_string_lossy().replace('\\', "/")
}

fn collect(
    root: &Path,
    executable: Option<&Path>,
    types: &[u8],
    limits: WalkLimits,
    cancel: &AtomicBool,
    storage: bool,
) -> Result<(Inventory, WalkReport, Option<StorageReport>), String> {
    let mut inventory = Inventory::new();
    let mut collected = storage.then(StorageReport::default);
    let report = walk(
        root,
        executable,
        types,
        limits,
        cancel,
        &mut |reference, document| {
            let resource = inventory.note_resource(Resource {
                archive: reference.archive.to_string(),
                row: reference.row,
                format: document.format(),
            });
            if let Some(collected) = collected.as_mut() {
                collected.note(reference, document);
            }
            match document {
                Document::Pso(inner) => {
                    inventory.collect(&inner.structures, &inner.enums, resource);
                }
                Document::Odrp(inner) => {
                    inventory.collect(&inner.structures, &inner.enums, resource);
                }
                Document::Pmap(inner) => {
                    inventory.collect_pmap(inner, resource);
                }
                Document::Rbf0(_) => {}
            }
        },
    )?;
    Ok((inventory, report, collected))
}

/// What the population's blocks and fields hold.
///
/// Aggregated by format so an unsupported type is reported with the lengths,
/// reasons and one resource it appeared in, rather than as a bare count. The
/// walk already decodes every document; this only reads what the decoder
/// established.
#[derive(Debug, Default)]
struct StorageReport {
    decoded: u64,
    partial: u64,
    failed: u64,
    formats: BTreeMap<&'static str, FormatStorage>,
}

#[derive(Debug, Default)]
struct FormatStorage {
    records: u64,
    pools: u64,
    elements: u64,
    unsupported: u64,
    unresolved: u64,
    /// Arrays and maps whose element or entry type is not decoded: their span
    /// resolved, so the block was reached, but the elements were not read.
    undecoded_containers: u64,
    /// Every array and the ones whose elements were read.
    arrays: u64,
    arrays_decoded: u64,
    /// Empty arrays whose element type no width is established for.
    arrays_empty_unknown_type: u64,
    /// Every map and the ones whose entries were read.
    maps: u64,
    maps_decoded: u64,
    /// Elements read from arrays, and elements whose stride is established and
    /// whose value is kept as bytes.
    array_elements: u64,
    array_elements_kept: u64,
    /// Field values whose stored width is established and whose meaning is not.
    opaque_fields: u64,
    /// Bit sets wider than one 64-bit word, kept whole.
    bitsets_wide: u64,
    /// Map entries whose target record was not decoded.
    map_entries_unavailable: u64,
    /// The opaque representations, by complete type word.
    opaque_field_types: BTreeMap<u32, lforge_core::pso::OpaqueField>,
    /// One resource per container fault category, so the population total can
    /// be opened and looked at.
    fault_examples: BTreeMap<&'static str, Vec<String>>,
    /// Every stored field value, by complete type word and representation.
    field_kinds: BTreeMap<u32, BTreeMap<&'static str, u64>>,
    /// The resources that reported an unresolved reference, bounded.
    reference_examples: Vec<String>,
    /// The resources a value limit cut short, bounded, so the count can be
    /// opened and looked at.
    truncated_examples: Vec<String>,
    /// Container failures by the stable category the decoder reports.
    container_faults: BTreeMap<&'static str, u64>,
    /// Pools whose element values are kept as bytes.
    opaque_pools: u64,
    /// Pools whose decoded prefix is shorter than its element count.
    truncated_pools: u64,
    truncated_documents: u64,
    unsupported_types: BTreeMap<u32, UnsupportedType>,
    unknown_fields: BTreeMap<(u32, &'static str), FieldEvidence>,
}

/// What a survey kept for one unresolved type word: the bounded evidence, and
/// the resources it was seen in, so a reader can open one and look.
#[derive(Debug, Default)]
struct FieldEvidence {
    evidence: UnresolvedEvidence,
    resources: Vec<String>,
}

/// One unsupported block type, with every storage shape it was observed in.
///
/// `categories` is the aggregation key: a report groups by it, and `reasons`
/// keeps the per-occurrence text beside it, bounded by [`MAX_REASONS`].
#[derive(Debug, Default)]
struct UnsupportedType {
    blocks: u64,
    lengths: BTreeMap<u32, u64>,
    categories: BTreeMap<&'static str, u64>,
    reasons: BTreeMap<String, u64>,
    examples: Vec<String>,
}

/// The most resources named per unsupported type, so one large report cannot
/// grow with the population.
const MAX_EXAMPLES: usize = 6;
/// The most distinct per-occurrence texts kept beside a category, so a report
/// cannot grow with the population while the detail stays available.
const MAX_REASONS: usize = 12;

impl StorageReport {
    fn note(&mut self, reference: &DocumentRef<'_>, document: &Document) {
        match document.status() {
            "decoded" => self.decoded += 1,
            "partial" => self.partial += 1,
            _ => self.failed += 1,
        }
        let format = self.formats.entry(document.format()).or_default();
        match document {
            Document::Pso(inner) => {
                for block in &inner.blocks {
                    format.note_block(block.id, block.len, &block.content, reference);
                }
                // The counts the document states, not a second walk of the
                // same values: a report and a document cannot disagree.
                let counts = lforge_core::pso::counts(inner);
                format.absorb_counts(&counts);
                if counts.truncated {
                    format.note_truncated(reference);
                }
                format.note_faults(&counts.container_faults, reference);
                format.note_references(counts.unresolved_references, reference);
                format.note_fields(unresolved_fields(inner), reference);
                format.note_opaque(lforge_core::pso::opaque_fields(inner));
                format.note_kinds(lforge_core::pso::field_kinds(inner));
            }
            Document::Odrp(inner) => {
                for block in &inner.blocks {
                    format.note_block(block.id, block.len, &block.content, reference);
                }
                let counts = lforge_core::odrp::counts(inner);
                format.absorb_counts_odrp(&counts);
                format.note_faults(&counts.container_faults, reference);
                format.note_references(counts.unresolved_references as usize, reference);
                format.note_fields(
                    unresolved_in_contents(inner.blocks.iter().map(|block| &block.content)),
                    reference,
                );
                format.note_opaque(lforge_core::pso::opaque_in_contents(
                    inner.blocks.iter().map(|block| &block.content),
                ));
                format.note_kinds(lforge_core::pso::field_kinds_in_contents(
                    inner.blocks.iter().map(|block| &block.content),
                ));
                if inner.truncated {
                    format.truncated_documents += 1;
                    format.note_truncated(reference);
                }
            }
            Document::Rbf0(_) => {}
            Document::Pmap(inner) => {
                // The counts the document states, so the report and the
                // document cannot disagree.
                let counts = lforge_core::pmap::counts(inner);
                format.records += counts.instance_blocks as u64;
                format.unresolved += counts.name_references_unresolved as u64;
                format.note_references(counts.name_references_unresolved, reference);
                for block in &inner.blocks {
                    let lforge_rage9::psin::pmap::Content::Opaque { reason } = &block.content
                    else {
                        continue;
                    };
                    // A block no grammar reads is an unsupported block, whether
                    // its id is below 0x100 or its shape does not divide into
                    // records. The id keys the report the same way an LSCH type
                    // word does.
                    format.unsupported += 1;
                    let (category, detail) = match reason {
                        Some(reason) => ("pmap_opaque_block", Some(reason.clone())),
                        None => ("pmap_no_grammar", None),
                    };
                    let entry = format.unsupported_types.entry(block.block.id).or_default();
                    entry.blocks += 1;
                    *entry.lengths.entry(block.block.len).or_default() += 1;
                    *entry.categories.entry(category).or_default() += 1;
                    if let Some(detail) = detail {
                        *entry.reasons.entry(detail).or_default() += 1;
                    }
                    if entry.examples.len() < MAX_EXAMPLES {
                        let example = format!("{}!{}", reference.archive, reference.row);
                        if !entry.examples.contains(&example) {
                            entry.examples.push(example);
                        }
                    }
                }
                if inner.status() == "partial" {
                    format.truncated_documents += 1;
                    format.note_truncated(reference);
                }
            }
        }
    }
}

impl FormatStorage {
    fn note_block(&mut self, id: u32, len: u32, content: &Content, reference: &DocumentRef<'_>) {
        match content {
            Content::Records { .. } => self.records += 1,
            Content::Pool { .. } => self.pools += 1,
            Content::Elements { .. } => self.elements += 1,
            // A block kept as stored, or read as array headers, is a pool of
            // established elements; it is counted with the element blocks.
            Content::Words { .. } => self.elements += 1,
            Content::ArrayHeaders { .. } => self.elements += 1,
            Content::Unsupported { category, reason } => {
                self.unsupported += 1;
                let entry = self.unsupported_types.entry(id).or_default();
                entry.blocks += 1;
                *entry.lengths.entry(len).or_default() += 1;
                *entry.categories.entry(category).or_default() += 1;
                if entry.reasons.len() < MAX_REASONS || entry.reasons.contains_key(reason) {
                    *entry.reasons.entry(reason.clone()).or_default() += 1;
                }
                let example = format!("{}!{}", reference.archive, reference.row);
                if entry.examples.len() < MAX_EXAMPLES && !entry.examples.contains(&example) {
                    entry.examples.push(example);
                }
            }
        }
    }

    /// The completeness counts one resource states, by stable category.
    fn absorb_counts_odrp(&mut self, counts: &lforge_core::odrp::Counts) {
        self.unresolved += u64::from(counts.unresolved_references);
        self.undecoded_containers += counts.undecoded_containers as u64;
        self.arrays += counts.arrays as u64;
        self.arrays_decoded += counts.arrays_decoded as u64;
        self.arrays_empty_unknown_type += counts.arrays_empty_unknown_type as u64;
        self.maps += counts.maps as u64;
        self.maps_decoded += counts.maps_decoded as u64;
        self.array_elements += counts.array_elements as u64;
        self.array_elements_kept += counts.array_elements_kept as u64;
        self.opaque_fields += counts.opaque_fields as u64;
        self.bitsets_wide += counts.bitsets_wide as u64;
        self.map_entries_unavailable += counts.map_entries_unavailable as u64;
        for kind in lforge_rage9::psin::pso::ContainerFaultKind::ALL {
            let count = counts.container_faults[kind.index()] as u64;
            if count > 0 {
                *self.container_faults.entry(kind.category()).or_default() += count;
            }
        }
        self.opaque_pools += counts.opaque_pools as u64;
        self.truncated_pools += counts.truncated_pools as u64;
    }

    /// The completeness counts one document states, by stable category.
    fn absorb_counts(&mut self, counts: &lforge_core::pso::Counts) {
        self.unresolved += counts.unresolved_references as u64;
        self.undecoded_containers += counts.undecoded_containers as u64;
        self.arrays += counts.arrays as u64;
        self.arrays_decoded += counts.arrays_decoded as u64;
        self.arrays_empty_unknown_type += counts.arrays_empty_unknown_type as u64;
        self.maps += counts.maps as u64;
        self.maps_decoded += counts.maps_decoded as u64;
        self.array_elements += counts.array_elements as u64;
        self.array_elements_kept += counts.array_elements_kept as u64;
        self.opaque_fields += counts.opaque_fields as u64;
        self.bitsets_wide += counts.bitsets_wide as u64;
        self.map_entries_unavailable += counts.map_entries_unavailable as u64;
        for kind in lforge_rage9::psin::pso::ContainerFaultKind::ALL {
            let count = counts.container_faults[kind.index()] as u64;
            if count > 0 {
                *self.container_faults.entry(kind.category()).or_default() += count;
            }
        }
        self.opaque_pools += counts.opaque_pools as u64;
        self.truncated_pools += counts.truncated_pools as u64;
        if counts.truncated {
            self.truncated_documents += 1;
        }
    }

    /// One resource whose read a value limit cut short, bounded.
    fn note_truncated(&mut self, reference: &DocumentRef<'_>) {
        let example = format!("{}!{}", reference.archive, reference.row);
        if self.truncated_examples.len() < MAX_EXAMPLES
            && !self.truncated_examples.contains(&example)
        {
            self.truncated_examples.push(example);
        }
    }

    /// The values a document's records hold whose type its decoder could not
    /// read, by complete type word and reason, with the evidence the survey
    /// gathered. Counted from the decoded values, not from the schema: a
    /// structure field has no width and is still read whole.
    fn note_fields(
        &mut self,
        words: BTreeMap<(u32, &'static str), UnresolvedEvidence>,
        reference: &DocumentRef<'_>,
    ) {
        let example = format!("{}!{}", reference.archive, reference.row);
        for (key, evidence) in words {
            let entry = self.unknown_fields.entry(key).or_default();
            entry.evidence.merge(&evidence);
            if entry.resources.len() < MAX_EXAMPLES && !entry.resources.contains(&example) {
                entry.resources.push(example.clone());
            }
        }
    }

    /// The values a document's records hold whose stored width is established
    /// and whose meaning is not, by complete type word.
    fn note_opaque(&mut self, words: BTreeMap<u32, lforge_core::pso::OpaqueField>) {
        for (word, field) in words {
            let entry =
                self.opaque_field_types
                    .entry(word)
                    .or_insert(lforge_core::pso::OpaqueField {
                        fields: 0,
                        width: field.width,
                    });
            entry.fields += field.fields;
        }
    }

    /// Every stored field value by complete type word and representation.
    fn note_kinds(&mut self, words: BTreeMap<u32, BTreeMap<&'static str, usize>>) {
        for (word, kinds) in words {
            let entry = self.field_kinds.entry(word).or_default();
            for (kind, count) in kinds {
                *entry.entry(kind).or_default() += count as u64;
            }
        }
    }

    /// One example resource per container fault category, bounded.
    fn note_faults(
        &mut self,
        faults: &[usize; lforge_rage9::psin::pso::ContainerFaultKind::COUNT],
        reference: &DocumentRef<'_>,
    ) {
        let example = format!("{}!{}", reference.archive, reference.row);
        for kind in lforge_rage9::psin::pso::ContainerFaultKind::ALL {
            if faults[kind.index()] == 0 {
                continue;
            }
            let list = self.fault_examples.entry(kind.category()).or_default();
            if list.len() < MAX_EXAMPLES && !list.contains(&example) {
                list.push(example.clone());
            }
        }
    }

    /// The resources that reported an unresolved reference, bounded, so the
    /// figure can be traced to the documents that produced it.
    fn note_references(&mut self, count: usize, reference: &DocumentRef<'_>) {
        if count == 0 {
            return;
        }
        let example = format!("{}!{}", reference.archive, reference.row);
        if self.reference_examples.len() < MAX_EXAMPLES
            && !self.reference_examples.contains(&example)
        {
            self.reference_examples.push(example);
        }
    }
}

fn storage_json(storage: &StorageReport) -> Json {
    let formats: serde_json::Map<String, Json> = storage
        .formats
        .iter()
        .map(|(format, data)| {
            let unsupported: Vec<Json> = data
                .unsupported_types
                .iter()
                .map(|(id, entry)| {
                    let lengths: BTreeMap<String, Json> = entry
                        .lengths
                        .iter()
                        .map(|(len, count)| (len.to_string(), json!(count)))
                        .collect();
                    json!({
                        "type": format!("0x{id:08X}"),
                        "blocks": entry.blocks,
                        "lengths": lengths,
                        "categories": entry.categories,
                        "reasons": entry.reasons,
                        "examples": entry.examples,
                    })
                })
                .collect();
            let unknown: Vec<Json> = data
                .unknown_fields
                .iter()
                .map(|((word, category), entry)| {
                    let evidence = &entry.evidence;
                    let extents: BTreeMap<String, Json> = evidence
                        .extents
                        .iter()
                        .map(|(extent, count)| {
                            (
                                extent
                                    .map_or_else(|| "none".to_string(), |value| value.to_string()),
                                json!(count),
                            )
                        })
                        .collect();
                    let auxiliaries: BTreeMap<String, Json> = evidence
                        .auxiliaries
                        .iter()
                        .map(|(auxiliary, count)| (format!("0x{auxiliary:08X}"), json!(count)))
                        .collect();
                    let structures: BTreeMap<String, Json> = evidence
                        .structures
                        .iter()
                        .map(|(structure, count)| (format!("0x{structure:08X}"), json!(count)))
                        .collect();
                    let samples: Vec<Json> = evidence
                        .samples
                        .iter()
                        .map(|sample| {
                            json!({
                                "structure": format!("0x{:08X}", sample.structure),
                                "field": format!("0x{:08X}", sample.field),
                                "offset": sample.offset,
                                "extent": sample.extent,
                                "auxiliary": format!("0x{:08X}", sample.auxiliary),
                                "bytes": hex_bytes(&sample.raw),
                                "rawLength": sample.raw_len,
                            })
                        })
                        .collect();
                    json!({
                        "typeWord": format!("0x{word:08X}"),
                        "code": format!("0x{:04X}", word & 0xffff),
                        "qualifier": format!("0x{:04X}", word >> 16),
                        "category": category,
                        "fields": evidence.fields,
                        "resources": entry.resources,
                        "extents": extents,
                        "droppedExtents": evidence.dropped_extents,
                        "tails": evidence.tails.iter().map(|(width, (zero, nonzero))| {
                            json!({ "width": width, "zero": zero, "nonzero": nonzero })
                        }).collect::<Vec<Json>>(),
                        "auxiliaries": auxiliaries,
                        "droppedAuxiliaries": evidence.dropped_auxiliaries,
                        "structures": structures,
                        "droppedStructures": evidence.dropped_structures,
                        "samples": samples,
                    })
                })
                .collect();
            let opaque: Vec<Json> = data
                .opaque_field_types
                .iter()
                .map(|(word, field)| {
                    json!({
                        "typeWord": format!("0x{word:08X}"),
                        "code": format!("0x{:04X}", word & 0xffff),
                        "qualifier": format!("0x{:04X}", word >> 16),
                        "width": field.width,
                        "fields": field.fields,
                    })
                })
                .collect();
            let kinds: Vec<Json> = data
                .field_kinds
                .iter()
                .map(|(word, kinds)| {
                    json!({
                        "typeWord": format!("0x{word:08X}"),
                        "code": format!("0x{:04X}", word & 0xffff),
                        "qualifier": format!("0x{:04X}", word >> 16),
                        "kinds": kinds,
                    })
                })
                .collect();
            (
                format.to_string(),
                json!({
                    "records": data.records,
                    "pools": data.pools,
                    "elements": data.elements,
                    "unsupportedBlocks": data.unsupported,
                    "unresolvedReferences": data.unresolved,
                    "undecodedContainers": data.undecoded_containers,
                    "containerFaults": data.container_faults,
                    "containerFaultExamples": data.fault_examples,
                    "unresolvedReferenceExamples": data.reference_examples,
                    "truncatedDocumentExamples": data.truncated_examples,
                    "arrays": data.arrays,
                    "arraysDecoded": data.arrays_decoded,
                    "arraysEmptyUnknownType": data.arrays_empty_unknown_type,
                    "maps": data.maps,
                    "mapsDecoded": data.maps_decoded,
                    "arrayElements": data.array_elements,
                    "arrayElementsKept": data.array_elements_kept,
                    "opaqueFields": data.opaque_fields,
                    "bitsetsWide": data.bitsets_wide,
                    "mapEntriesUnavailable": data.map_entries_unavailable,
                    "opaquePools": data.opaque_pools,
                    "truncatedPools": data.truncated_pools,
                    "truncatedDocuments": data.truncated_documents,
                    "unsupportedTypes": unsupported,
                    "unknownFieldTypes": unknown,
                    "opaqueFieldTypes": opaque,
                    "fieldKinds": kinds,
                }),
            )
        })
        .collect();
    json!({
        "documents": {
            "decoded": storage.decoded,
            "partial": storage.partial,
            "failed": storage.failed,
        },
        "formats": formats,
    })
}

/// Examines every row under `root`, calling `visit` with each document that
/// decodes.
#[allow(clippy::too_many_arguments)]
fn walk(
    root: &Path,
    executable: Option<&Path>,
    types: &[u8],
    limits: WalkLimits,
    cancel: &AtomicBool,
    visit: &mut dyn FnMut(&DocumentRef<'_>, &Document),
) -> Result<WalkReport, String> {
    let (paths, mut truncated) = native::collect_archives(root, limits.archives, cancel)?;
    let mut report = WalkReport::default();
    for path in paths {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }
        let opened =
            match native::open_metadata_cancellable(&path, MAX_METADATA, executable, cancel) {
                Ok(opened) => opened,
                Err(reason) => {
                    *report.skipped.entry(reason).or_default() += 1;
                    continue;
                }
            };
        report.archives += 1;
        let alternates = Alternates::resolve(&path, &opened.metadata);
        let name = relative(root, &path);
        walk_archive(
            &opened,
            alternates.sources(),
            &name,
            0,
            executable,
            types,
            limits,
            cancel,
            visit,
            &mut report,
        )?;
        truncated |= report.truncated;
    }
    report.truncated = truncated;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn walk_archive(
    opened: &Opened,
    alternates: &[Option<lforge_binary::Source>],
    name: &str,
    depth: usize,
    executable: Option<&Path>,
    types: &[u8],
    limits: WalkLimits,
    cancel: &AtomicBool,
    visit: &mut dyn FnMut(&DocumentRef<'_>, &Document),
    report: &mut WalkReport,
) -> Result<(), String> {
    let entries: Vec<_> = opened.metadata.entries().collect();
    for entry in &entries {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }
        if report.rows >= limits.max_rows {
            report.truncated = true;
            break;
        }
        report.rows += 1;
        let selected = types.is_empty() || entry.type_id().is_some_and(|id| types.contains(&id));
        if selected {
            match decode_entry(entry, opened, alternates) {
                Ok(Decoded::NotMetadata) => {}
                Ok(Decoded::Document { format, document }) => {
                    *report.signatures.entry(format).or_default() += 1;
                    *report.decoded.entry(format).or_default() += 1;
                    report.documents += 1;
                    let reference = DocumentRef {
                        archive: name,
                        row: entry.row,
                    };
                    visit(&reference, &document);
                }
                Ok(Decoded::Undecodable { format, reason }) => {
                    *report.signatures.entry(format).or_default() += 1;
                    *report.skipped.entry(skip_reason(&reason)).or_default() += 1;
                }
                Err(reason) => *report.skipped.entry(skip_reason(&reason)).or_default() += 1,
            }
        }
        if !limits.recursive || depth + 1 >= limits.max_depth || entry.type_id() != Some(0) {
            continue;
        }
        if report.archives >= limits.archives.max_archives as u64 {
            report.truncated = true;
            break;
        }
        let nested_limits = native::NestedLimits {
            max_nested_bytes: MAX_METADATA,
            max_spool_bytes: MAX_SPOOL_BYTES,
            spooled: 0,
        };
        match native::open_nested(
            entry,
            opened,
            alternates,
            &format!("{name}!{}", entry.row),
            nested_limits,
            executable,
            cancel,
        ) {
            Ok((nested, _)) => {
                let nested_name = format!("{name}!{}", entry.row);
                report.archives += 1;
                walk_archive(
                    &nested,
                    &[],
                    &nested_name,
                    depth + 1,
                    executable,
                    types,
                    limits,
                    cancel,
                    visit,
                    report,
                )?;
            }
            Err(err) => {
                *report
                    .skipped
                    .entry(skip_reason(&err.to_string()))
                    .or_default() += 1
            }
        }
    }
    Ok(())
}

/// The metadata format a payload's own bytes name, if any. `0DRP` sits at
/// `+0x10`; the container magics are at zero.
fn signature(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"PSIN") {
        return Some("pso");
    }
    if head.starts_with(b"RBF0") {
        return Some("rbf0");
    }
    if head.get(lforge_rage9::odrp::TAG_OFFSET..lforge_rage9::odrp::TAG_OFFSET + 4)
        == Some(lforge_rage9::odrp::TAG.as_slice())
    {
        return Some("0drp");
    }
    None
}

/// Reads one row far enough to see whether it holds a metadata payload, and
/// decodes it when it does. Reading the head first means a row of another kind
/// costs sixteen bytes, not its whole payload.
fn decode_entry(
    entry: &lforge_rage9::rpf::metadata::Entry,
    opened: &Opened,
    alternates: &[Option<lforge_binary::Source>],
) -> Result<Decoded, String> {
    // A row stored behind the payload transform is only readable through the
    // provider stream the executable establishes. Refusing it here would drop
    // resources the decoder can actually read.
    let mut payload = match entry.payload(&opened.source, alternates) {
        Ok(payload) => payload,
        Err(err) => match (&opened.stream, &entry.payload_transform) {
            (Some(stream), Ok(true)) => {
                let transform = stream
                    .stream_transform(entry, &opened.source, alternates)
                    .map_err(|err| format!("row {}: {err}", entry.row))?;
                entry
                    .transformed_payload(&opened.source, alternates, transform)
                    .map_err(|err| format!("row {}: {err}", entry.row))?
            }
            _ => return Err(err.to_string()),
        },
    };
    let cancel = AtomicBool::new(false);
    let mut bytes = Vec::new();
    // Reading a short head is success: the point is only to see the magic.
    read_until(&mut payload, &mut bytes, HEAD_BYTES, &cancel, entry.row)?;
    let Some(format) = signature(&bytes) else {
        return Ok(Decoded::NotMetadata);
    };
    let complete = read_until(&mut payload, &mut bytes, MAX_PAYLOAD, &cancel, entry.row)?;
    if !complete {
        return Err("payload over the decode limit".to_string());
    }
    let split = if format == "0drp" {
        opened
            .metadata
            .chunk_table(entry.row)
            .ok()
            .flatten()
            .and_then(|table| {
                lforge_rage9::rpf::resource::page_split(
                    &mut std::io::Cursor::new(bytes.as_slice()),
                    bytes.len() as u64,
                    &table,
                    lforge_rage9::rpf::RESOURCE_SYSTEM_LIMIT,
                )
                .ok()
            })
    } else {
        None
    };
    match metadata::decode_with_split(&bytes, split) {
        Ok(document) => Ok(Decoded::Document {
            // The document names its own format, so a PMAP row is reported as
            // PMAP rather than under the container's magic.
            format: document.format(),
            document: Box::new(document),
        }),
        Err(error) => {
            // A PSIN container of either family is counted under the family the
            // decoder tried, so a PMAP failure is not reported as an LSCH one.
            let format = match error {
                metadata::Error::Pmap(_) => "pmap",
                _ => format,
            };
            Ok(Decoded::Undecodable {
                format,
                reason: error.to_string(),
            })
        }
    }
}

/// Reads until `limit` bytes are held or the payload ends. `Ok(false)` means
/// the payload is longer than `limit`, so the caller decides whether that is a
/// refusal or expected. Reaching the limit exactly is settled by one more
/// byte, so a payload of exactly `limit` bytes is not refused.
fn read_until(
    payload: &mut lforge_rage9::rpf::metadata::Payload,
    bytes: &mut Vec<u8>,
    limit: u64,
    cancel: &AtomicBool,
    row: u32,
) -> Result<bool, String> {
    let mut buffer = vec![0u8; output::BUFFER];
    while (bytes.len() as u64) < limit {
        let take = (limit - bytes.len() as u64).min(buffer.len() as u64) as usize;
        let read = payload
            .read_cancellable(&mut buffer[..take], cancel)
            .map_err(|err| format!("row {row}: {err}"))?;
        if read == 0 {
            return Ok(true);
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    let mut probe = [0u8; 1];
    let read = payload
        .read_cancellable(&mut probe, cancel)
        .map_err(|err| format!("row {row}: {err}"))?;
    if read == 0 {
        return Ok(true);
    }
    // The byte that settled the question is payload, so it is kept.
    bytes.extend_from_slice(&probe[..read]);
    Ok(false)
}

/// A skip reason without the row number, so the report counts reasons rather
/// than rows.
fn skip_reason(reason: &str) -> String {
    // A per-row failure arrives as `row 1234: ...`; counting those verbatim
    // would give one report key per failing row.
    let reason = strip_row_prefix(reason);
    if reason.contains("payload transform") {
        "payload transform unavailable".to_string()
    } else if reason.contains("decode limit") {
        "payload over the decode limit".to_string()
    } else if reason.contains("cannot be read") || reason.contains("cannot read") {
        "payload unreadable".to_string()
    } else {
        reason.to_string()
    }
}

/// Drops a leading `row <digits>: `, which is the only part of a failure
/// message that varies per row.
fn strip_row_prefix(reason: &str) -> &str {
    let Some(rest) = reason.strip_prefix("row ") else {
        return reason;
    };
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    match rest.get(digits..) {
        Some(after) if digits > 0 => after.strip_prefix(": ").unwrap_or(after),
        _ => reason,
    }
}

// ------------------------------------------------------------- inventory I/O

fn walk_json(report: &WalkReport) -> Json {
    json!({
        "archives": report.archives,
        "rows": report.rows,
        "signatures": report.signatures,
        "decoded": report.decoded,
        "notMetadata": report.not_metadata(),
        "undecodable": report.undecodable(),
        "skipped": report.skipped,
        "truncated": report.truncated,
    })
}

fn inventory_json(
    inventory: &Inventory,
    report: &WalkReport,
    storage: Option<&StorageReport>,
) -> Json {
    let categories: BTreeMap<&str, Json> = inventory
        .by_category()
        .into_iter()
        .map(|(category, (distinct, occurrences))| {
            (
                category.name(),
                json!({ "distinct": distinct, "occurrences": occurrences }),
            )
        })
        .collect();
    let resources: Vec<Json> = inventory
        .resources()
        .iter()
        .map(|resource| {
            json!({
                "archive": resource.archive,
                "row": resource.row,
                "format": resource.format,
            })
        })
        .collect();
    let identifiers: Vec<Json> = inventory
        .identifiers()
        .map(|identifier| {
            let categories: BTreeMap<&str, u64> = identifier
                .categories
                .iter()
                .map(|(category, count)| (category.name(), *count))
                .collect();
            json!({
                "hash": format!("0x{:08X}", identifier.hash),
                "occurrences": identifier.occurrences,
                "categories": categories,
                "owners": identifier
                    .owners
                    .iter()
                    .map(|owner| format!("0x{owner:08X}"))
                    .collect::<Vec<String>>(),
                "resources": identifier.resources,
            })
        })
        .collect();
    json!({
        "schema": INVENTORY_SCHEMA,
        "domain": "metadata32",
        "documents": inventory.documents(),
        "resources": resources.len(),
        "occurrences": inventory.occurrences(),
        "distinct": inventory.len(),
        "generatedStructures": inventory.generated(),
        "generatedRange": inventory.generated_range().map(|(low, high)| json!({
            "low": format!("0x{low:08X}"),
            "high": format!("0x{high:08X}"),
        })),
        "lowestIdentifier": inventory.lowest_hash().map(|hash| format!("0x{hash:08X}")),
        "truncated": inventory.truncated(),
        "truncation": inventory.truncation_reasons(),
        "categories": categories,
        "walk": walk_json(report),
        "storage": storage.map(storage_json),
        "resourceList": resources,
        "identifiers": identifiers,
    })
}

fn read_inventory(path: &Path) -> Result<Inventory, String> {
    let bytes = read_bounded(path, MAX_INVENTORY_BYTES)?;
    let document: Json = serde_json::from_slice(&bytes)
        .map_err(|err| format!("{} is not an inventory document: {err}", path.display()))?;
    let schema = document
        .get("schema")
        .and_then(Json::as_str)
        .unwrap_or_default();
    if schema != INVENTORY_SCHEMA {
        return Err(format!(
            "{} declares schema '{schema}'; this build reads {INVENTORY_SCHEMA}",
            path.display()
        ));
    }
    // A stored inventory states the domain its hashes belong to, and this build
    // will not resolve 32-bit words from another domain as identifiers.
    let domain = document
        .get("domain")
        .and_then(Json::as_str)
        .unwrap_or_default();
    if domain != lforge_rage9::schema::catalog::DOMAIN {
        return Err(format!(
            "{} declares domain '{domain}'; this build reads {}",
            path.display(),
            lforge_rage9::schema::catalog::DOMAIN
        ));
    }
    let mut inventory = Inventory::new();
    let documents = document
        .get("documents")
        .and_then(Json::as_u64)
        .unwrap_or_default();
    // A resource entry that cannot be read is an error, not a row to skip: the
    // stored identifiers refer to resources by index, so dropping one would
    // point every later identifier at the wrong archive.
    let mut resources: Vec<Resource> = Vec::new();
    if let Some(list) = document.get("resourceList").and_then(Json::as_array) {
        for (index, resource) in list.iter().enumerate() {
            let archive = resource
                .get("archive")
                .and_then(Json::as_str)
                .ok_or_else(|| malformed_resource(path, index, "no archive label"))?;
            let row = resource
                .get("row")
                .and_then(Json::as_u64)
                .and_then(|row| u32::try_from(row).ok())
                .ok_or_else(|| malformed_resource(path, index, "no row"))?;
            // The decoder reports three formats; anything else is a stored
            // inventory this build did not write.
            let format = match resource.get("format").and_then(Json::as_str) {
                Some("rbf0") => "rbf0",
                Some("0drp") => "0drp",
                Some("pso") => "pso",
                _ => return Err(malformed_resource(path, index, "no format")),
            };
            resources.push(Resource {
                archive: archive.to_string(),
                row,
                format,
            });
        }
    }
    inventory.restore(documents, resources);
    let generated = document
        .get("generatedStructures")
        .and_then(Json::as_u64)
        .unwrap_or_default();
    let generated_range = document.get("generatedRange").and_then(|range| {
        let low = parse_hash(range.get("low")?.as_str()?)?;
        let high = parse_hash(range.get("high")?.as_str()?)?;
        Some((low, high))
    });
    let truncated = document
        .get("truncated")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let truncation: Vec<&str> = document
        .get("truncation")
        .and_then(Json::as_array)
        .map(|reasons| reasons.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();
    inventory.restore_totals(
        generated,
        generated_range,
        truncated && truncation.is_empty(),
    );
    for reason in truncation {
        inventory.restore_truncation(reason);
    }
    let identifiers = document
        .get("identifiers")
        .and_then(Json::as_array)
        .ok_or_else(|| format!("{} holds no identifiers array", path.display()))?;
    for identifier in identifiers {
        let hash = identifier
            .get("hash")
            .and_then(Json::as_str)
            .and_then(parse_hash)
            .ok_or_else(|| format!("{} holds a malformed identifier", path.display()))?;
        let categories = identifier
            .get("categories")
            .and_then(Json::as_object)
            .ok_or_else(|| format!("{} holds an identifier with no categories", path.display()))?;
        let mut restored = Vec::new();
        for (name, count) in categories {
            let category = Category::ALL
                .into_iter()
                .find(|category| category.name() == name)
                .ok_or_else(|| format!("'{name}' is not an identifier category"))?;
            restored.push((category, count.as_u64().unwrap_or(1)));
        }
        let owners: Vec<u32> = identifier
            .get("owners")
            .and_then(Json::as_array)
            .map(|owners| {
                owners
                    .iter()
                    .filter_map(Json::as_str)
                    .filter_map(parse_hash)
                    .collect()
            })
            .unwrap_or_default();
        let resources: Vec<u32> = identifier
            .get("resources")
            .and_then(Json::as_array)
            .map(|resources| {
                resources
                    .iter()
                    .filter_map(Json::as_u64)
                    .filter_map(|value| u32::try_from(value).ok())
                    .collect()
            })
            .unwrap_or_default();
        inventory.restore_identifier(hash, &restored, &owners, &resources);
    }
    Ok(inventory)
}

fn parse_hash(text: &str) -> Option<u32> {
    let value = text.strip_prefix("0x")?;
    (value.len() == 8)
        .then(|| u32::from_str_radix(value, 16).ok())
        .flatten()
}

/// Stored bytes as uppercase hex, as a survey reports a sample.
fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

fn malformed_resource(path: &Path, index: usize, reason: &str) -> String {
    format!(
        "{} holds a malformed resource at index {index}: {reason}",
        path.display()
    )
}

// ------------------------------------------------------------------- build

/// What the executable source may spend.
#[derive(Debug, Clone, Copy)]
struct ExecutableLimits {
    max_strings: usize,
    max_strings_per_section: usize,
}

/// Everything a build measured beyond the catalog itself.
#[derive(Debug, Default)]
struct BuildReports {
    walk: Option<WalkReport>,
    executable: Option<ExecutableReport>,
    /// Each `--previous-generation` file and how many names it offered, so a
    /// caller's own licensed list is measured one file at a time.
    previous: Vec<(String, u64)>,
}

struct BuildConfig {
    dictionaries: Vec<PathBuf>,
    previous: Vec<PathBuf>,
    seeds: Vec<PathBuf>,
    exe: Option<PathBuf>,
    root: Option<PathBuf>,
    types: Vec<u8>,
    sources: Vec<String>,
    max_archives: usize,
    max_depth: usize,
    max_strings: usize,
    max_rows: u64,
}

impl BuildConfig {
    fn wants(&self, name: &str) -> Result<bool, String> {
        let known = [
            "dictionary",
            "executable",
            "rbf0",
            "rbf0-text",
            "odrp-text",
            "previous-generation",
            "seeded",
        ];
        for source in &self.sources {
            if !known.contains(&source.as_str()) {
                return Err(format!(
                    "'{source}' is not a source; expected one of {}",
                    known.join(", ")
                ));
            }
        }
        Ok(self.sources.iter().any(|source| source == name))
    }
}

fn build(inventory: &Inventory, config: &BuildConfig) -> Result<(Catalog, BuildReports), String> {
    let mut catalog = Catalog::new();
    let mut reports = BuildReports::default();
    // A path given for a source the caller did not select would otherwise be
    // read by nothing, and nothing in the report would say so.
    if !config.seeds.is_empty() && !config.wants("seeded")? {
        return Err("--seed needs 'seeded' in --sources".to_string());
    }
    if !config.previous.is_empty() && !config.wants("previous-generation")? {
        return Err("--previous-generation needs it in --sources".to_string());
    }
    if config.wants("dictionary")? {
        for path in &config.dictionaries {
            let table = read_name_table(path)?;
            for entry in table.entries() {
                catalog.note_scanned(NameSource::Dictionary);
                catalog.insert_name_in(inventory, &entry.name, NameSource::Dictionary);
                for component in entry.name.split(['/', '\\']) {
                    catalog.insert_name_in(inventory, component, NameSource::Dictionary);
                }
            }
        }
    }
    if config.wants("previous-generation")? {
        for path in &config.previous {
            let names = read_name_list(path)?;
            let mut offered = 0u64;
            for name in names {
                catalog.note_scanned(NameSource::PreviousGeneration);
                catalog.insert_name_in(inventory, &name, NameSource::PreviousGeneration);
                offered += 1;
            }
            reports.previous.push((path.display().to_string(), offered));
        }
    }
    if config.wants("seeded")? {
        for path in &config.seeds {
            let seed = Catalog::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
            for hash in seed
                .identifiers()
                .filter(|hash| inventory.contains(*hash))
                .collect::<Vec<u32>>()
            {
                for candidate in seed.lookup(hash).iter() {
                    // A seed keeps the provenance it states. Re-attributing it
                    // would credit one source with another's text.
                    for source in &candidate.sources {
                        match (&candidate.basis, *source) {
                            (Some(basis), NameSource::Adjudicated) => {
                                catalog.insert_adjudicated(hash, &candidate.text, basis);
                            }
                            _ => {
                                catalog.insert_in(inventory, &candidate.text, *source);
                            }
                        }
                    }
                }
            }
        }
    }
    if config.wants("executable")? {
        let Some(path) = config.exe.as_deref() else {
            return Err("the executable source needs --exe".to_string());
        };
        reports.executable = Some(harvest_executable(
            &mut catalog,
            inventory,
            path,
            &ExecutableLimits {
                max_strings: config.max_strings,
                max_strings_per_section: config.max_strings.min(200_000),
            },
        )?);
    }
    let rbf0 = config.wants("rbf0")?;
    let rbf0_text = config.wants("rbf0-text")?;
    let odrp_text = config.wants("odrp-text")?;
    if rbf0 || rbf0_text || odrp_text {
        let Some(root) = config.root.as_deref() else {
            return Err("the rbf0, rbf0-text and odrp-text sources need --root".to_string());
        };
        reports.walk = Some(harvest_documents(
            &mut catalog,
            inventory,
            root,
            config,
            rbf0,
            rbf0_text,
            odrp_text,
        )?);
    }
    catalog.retain(inventory);
    Ok((catalog, reports))
}

/// Reads a caller's file, refusing one larger than `limit`. Nothing this
/// workflow reads is streamed through an unbounded allocation.
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;

    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Err(format!(
            "{} is larger than the {limit} byte limit",
            path.display()
        ));
    }
    Ok(bytes)
}

/// Reads at most `limit` bytes, without refusing a longer file. Used to look at
/// a file's declaration before choosing the reader for it.
fn peek(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;

    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(limit).read_to_end(&mut bytes))
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    Ok(bytes)
}

fn read_name_table(path: &Path) -> Result<StringTable, String> {
    let bytes = read_bounded(path, MAX_NAME_FILE_BYTES)?;
    Ok(StringTable::parse(&bytes, false))
}

fn read_name_list(path: &Path) -> Result<Vec<String>, String> {
    let bytes = read_bounded(path, MAX_NAME_FILE_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8", path.display()))?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect())
}

fn read_names(path: &Path) -> Result<Catalog, String> {
    // A schema name file goes through the reader that enforces its size limit
    // and its declared domain. The declaration is looked for far enough in to
    // survive a caller's own comment lines above it.
    let head = peek(path, SNIFF_BYTES)?;
    if lforge_rage9::schema::catalog::is_catalog(&head) {
        return Catalog::read(path).map_err(|err| format!("{}: {err}", path.display()));
    }
    let bytes = read_bounded(path, MAX_NAME_FILE_BYTES)?;
    let table = StringTable::parse(&bytes, false);
    Ok(Catalog::from_table(&table))
}

/// What the executable offered, so the report can state how much of it the
/// metadata policy kept.
#[derive(Debug, Default)]
struct ExecutableReport {
    sections: u64,
    skipped_sections: u64,
    bytes: u64,
    /// Strings the path-shaped rule keeps. Measured for comparison only; the
    /// metadata source does not use them.
    path_shaped: u64,
    /// Identifier-shaped strings the metadata rule keeps.
    identifiers: u64,
    /// Sections where a byte or string cap stopped extraction, so the source is
    /// a floor rather than a total.
    capped_sections: u64,
    sensitive: u64,
}

/// Offers identifier-shaped strings from the executable's initialized
/// sections.
///
/// The path-shaped harvester cannot see a schema identifier: it requires a
/// `.`, `/` or `\`, and `CTuningFile` has none. This reuses the same scanners
/// with the identifier shape, so the extraction machinery is shared and only
/// the acceptance rule differs.
fn harvest_executable(
    catalog: &mut Catalog,
    inventory: &Inventory,
    path: &Path,
    limits: &ExecutableLimits,
) -> Result<ExecutableReport, String> {
    let view = ExecutableView::open(path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    let mut report = ExecutableReport::default();
    let mut offered = 0usize;
    for section in view.sections() {
        if !section.is_initialized() || !section.is_readable() {
            continue;
        }
        let name = section.name().to_string();
        if crate::names::skip_section(&name) {
            report.skipped_sections += 1;
            continue;
        }
        let range = section.virtual_range();
        let len = range.end.saturating_sub(range.start);
        if len == 0 {
            continue;
        }
        if report.bytes >= MAX_EXECUTABLE_BYTES {
            report.capped_sections += 1;
            break;
        }
        let take = len
            .min(MAX_SECTION_BYTES)
            .min(MAX_EXECUTABLE_BYTES.saturating_sub(report.bytes));
        let Ok(bytes) = view.read_rva(range.start, take as usize) else {
            report.skipped_sections += 1;
            continue;
        };
        // A section's virtual size can exceed the bytes the image actually
        // holds; only a cap that cut readable bytes is worth reporting.
        if take < len && bytes.len() as u64 == take {
            report.capped_sections += 1;
        }
        report.sections += 1;
        report.bytes += bytes.len() as u64;
        let cap = limits.max_strings_per_section;
        report.path_shaped += extract_strings(
            &bytes,
            StringLimits {
                min_len: 4,
                max_len: 512,
                max_strings: cap,
            },
        )
        .len() as u64;
        let identifiers = extract_identifiers(
            &bytes,
            StringLimits {
                // A schema identifier can be two characters (`ID` is one in the
                // measured population) and none observed is long.
                min_len: 2,
                max_len: 64,
                max_strings: cap,
            },
        );
        if identifiers.len() >= cap {
            report.capped_sections += 1;
        }
        report.identifiers += identifiers.len() as u64;
        for candidate in identifiers {
            if offered >= limits.max_strings {
                report.capped_sections += 1;
                return Ok(report);
            }
            if crate::names::sensitive_candidate(&candidate) {
                report.sensitive += 1;
                continue;
            }
            offered += 1;
            catalog.note_scanned(NameSource::Executable);
            catalog.insert_in(inventory, &candidate, NameSource::Executable);
        }
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn harvest_documents(
    catalog: &mut Catalog,
    inventory: &Inventory,
    root: &Path,
    config: &BuildConfig,
    rbf0: bool,
    rbf0_text: bool,
    odrp_text: bool,
) -> Result<WalkReport, String> {
    let cancel = AtomicBool::new(false);
    let limits = WalkLimits {
        archives: ScanLimits {
            max_depth: config.max_depth,
            max_archives: config.max_archives,
        },
        max_depth: config.max_depth,
        max_rows: config.max_rows,
        recursive: true,
    };
    // The inventory's own row-type selection is reused, so the document sources
    // offer text from exactly the population the inventory measured.
    walk(
        root,
        config.exe.as_deref(),
        &config.types,
        limits,
        &cancel,
        &mut |_, document| match document {
            Document::Rbf0(inner) => {
                if rbf0 {
                    for name in inner.names.iter().flatten() {
                        catalog.note_scanned(NameSource::Rbf0Identifier);
                        catalog.insert_name_in(inventory, name, NameSource::Rbf0Identifier);
                    }
                }
                if rbf0_text {
                    collect_rbf0_texts(inner, &mut |text| {
                        catalog.note_scanned(NameSource::Rbf0Text);
                        catalog.insert_name_in(inventory, text, NameSource::Rbf0Text);
                    });
                }
            }
            Document::Odrp(inner) => {
                if odrp_text {
                    collect_odrp_texts(inner, &mut |text| {
                        catalog.note_scanned(NameSource::OdrpText);
                        catalog.insert_name_in(inventory, text, NameSource::OdrpText);
                    });
                }
            }
            Document::Pso(_) => {}
            Document::Pmap(_) => {}
        },
    )
}

/// Every text value an `RBF0` document stores: attribute values, field values
/// and text nodes, in document order.
///
/// An `RBF0` document's own names are [`Source::Rbf0Identifier`]; this is the
/// text the tree carries, which is display data and rarely an identifier.
fn collect_rbf0_texts(document: &lforge_rage9::rbf0::Document, sink: &mut dyn FnMut(&str)) {
    for element in document.walk() {
        for attribute in &element.attributes {
            if let Some((text, _)) = attribute.value.text() {
                sink(text);
            }
        }
        for field in element.fields() {
            if let Some((text, _)) = field.value.text() {
                sink(text);
            }
        }
        for text in element.texts() {
            if let Some((text, _)) = text.text() {
                sink(text);
            }
        }
    }
}

/// Every text value a `0DRP` resource holds, in block order, without
/// materialising the document's records twice.
fn collect_odrp_texts(document: &OdrpDocument, sink: &mut dyn FnMut(&str)) {
    let mut stack: Vec<&Record> = Vec::new();
    for block in &document.blocks {
        match &block.content {
            Content::Records { records, .. } => stack.extend(records.iter()),
            // A text pool holds strings no decoded record has to reference, so
            // the pool itself is a source in its own right.
            Content::Pool {
                kind: PoolKind::Text,
                entries,
                ..
            } => {
                for entry in entries {
                    if let PoolEntry::Text(text) = entry {
                        sink(text);
                    }
                }
            }
            _ => {}
        }
    }
    while let Some(record) = stack.pop() {
        for value in &record.fields {
            match &value.value {
                Value::Text(text) => {
                    if let Ok(text) = &text.text {
                        sink(text);
                    }
                }
                Value::Structure(inner) => stack.push(inner),
                Value::Array(array) => {
                    if let Ok(ArrayElements::Records { records }) = &array.elements {
                        stack.extend(records.iter());
                    }
                }
                Value::Map(map) => {
                    // The entries are block records, and the stack is seeded
                    // with every block record, so expanding them here would
                    // read the same values twice.
                    let _ = map;
                }
                _ => {}
            }
        }
    }
}

// ------------------------------------------------------------------ reports

fn inventory_summary(
    inventory: &Inventory,
    report: &WalkReport,
    storage: Option<&StorageReport>,
    output: &Path,
    written: u64,
) -> Json {
    let categories: BTreeMap<&str, Json> = inventory
        .by_category()
        .into_iter()
        .map(|(category, (distinct, occurrences))| {
            (
                category.name(),
                json!({ "distinct": distinct, "occurrences": occurrences }),
            )
        })
        .collect();
    json!({
        "schema": INVENTORY_SCHEMA,
        "output": output.display().to_string(),
        "bytes": written,
        "documents": inventory.documents(),
        "resources": inventory.resources().len(),
        "distinct": inventory.len(),
        "occurrences": inventory.occurrences(),
        "generatedStructures": inventory.generated(),
        "generatedRange": inventory.generated_range().map(|(low, high)| json!({
            "low": format!("0x{low:08X}"),
            "high": format!("0x{high:08X}"),
        })),
        "lowestIdentifier": inventory.lowest_hash().map(|hash| format!("0x{hash:08X}")),
        "truncated": inventory.truncated(),
        "truncation": inventory.truncation_reasons(),
        "categories": categories,
        "walk": walk_json(report),
        "storage": storage.map(storage_json),
    })
}

fn categories_json(coverage: &Coverage) -> Json {
    let mut out = serde_json::Map::new();
    for category in &coverage.categories {
        out.insert(
            category.category.name().to_string(),
            json!({
                "distinct": category.total.distinct,
                "occurrences": category.total.occurrences,
                "unresolved": { "distinct": category.unresolved.distinct, "occurrences": category.unresolved.occurrences },
                "unique": { "distinct": category.unique.distinct, "occurrences": category.unique.occurrences },
                "ambiguous": { "distinct": category.ambiguous.distinct, "occurrences": category.ambiguous.occurrences },
                "verified": { "distinct": category.verified.distinct, "occurrences": category.verified.occurrences },
            }),
        );
    }
    Json::Object(out)
}

fn executable_json(report: &ExecutableReport) -> Json {
    json!({
        "sections": report.sections,
        "skippedSections": report.skipped_sections,
        "bytes": report.bytes,
        "pathShaped": report.path_shaped,
        "identifiers": report.identifiers,
        "cappedSections": report.capped_sections,
        "sensitive": report.sensitive,
        "note": "the path-shaped count is what an archive-path policy keeps; the metadata source uses the identifier shape",
    })
}

fn coverage_json(
    inventory: &Inventory,
    catalog: &Catalog,
    output: &Path,
    bytes: u64,
    reports: Option<&BuildReports>,
) -> Json {
    let coverage = catalog.coverage(inventory);
    // How many texts a source offered is measured while it runs. A catalog read
    // from a name file measured nothing, so it does not claim a source offered
    // nothing.
    let measured = lforge_rage9::schema::Source::ALL
        .iter()
        .any(|source| catalog.scanned(*source) > 0);
    let contributions: Vec<Json> = catalog
        .contributions(inventory)
        .into_iter()
        .map(|contribution| {
            let mut record = json!({
                "source": contribution.source.name(),
                "first": contribution.first,
                "firstOccurrences": contribution.first_occurrences,
                "corroborated": contribution.corroborated,
                "alternative": contribution.alternative,
            });
            if measured {
                record["texts"] = json!(contribution.texts);
            }
            record
        })
        .collect();
    json!({
        "schema": "leonida-forge.metadata-coverage/1",
        "output": output.display().to_string(),
        "bytes": bytes,
        "domain": "metadata32",
        "inventory": {
            "documents": inventory.documents(),
            "resources": inventory.resources().len(),
            "distinct": coverage.distinct,
            "occurrences": coverage.occurrences,
        },
        "catalog": {
            "hashes": catalog.len(),
            "candidates": catalog.candidates(),
            "truncated": catalog.truncated()
                || reports.is_some_and(|reports| reports.walk.as_ref().is_some_and(|walk| walk.truncated)),
        },
        "walk": reports.and_then(|reports| reports.walk.as_ref()).map(walk_json),
        "executable": reports
            .and_then(|reports| reports.executable.as_ref())
            .map(executable_json),
        "previousGeneration": reports.map(|reports| {
            reports
                .previous
                .iter()
                .map(|(file, names)| json!({ "file": file, "names": names }))
                .collect::<Vec<Json>>()
        }),
        "statuses": {
            "unresolved": { "distinct": coverage.unresolved.distinct, "occurrences": coverage.unresolved.occurrences },
            "unique": { "distinct": coverage.unique.distinct, "occurrences": coverage.unique.occurrences },
            "ambiguous": { "distinct": coverage.ambiguous.distinct, "occurrences": coverage.ambiguous.occurrences },
            "verified": { "distinct": coverage.verified.distinct, "occurrences": coverage.verified.occurrences },
        },
        "coverage": {
            "byDistinct": coverage.by_distinct(),
            "byOccurrence": coverage.by_occurrence(),
        },
        "categories": categories_json(&coverage),
        "contributions": contributions,
    })
}

fn print_inventory_text(summary: &Json) -> Result<(), String> {
    println!(
        "decoded {} documents from {} resources",
        summary["documents"], summary["resources"]
    );
    println!(
        "{} distinct identifiers over {} occurrences; {} generated helper structures",
        summary["distinct"], summary["occurrences"], summary["generatedStructures"]
    );
    if let Some(categories) = summary["categories"].as_object() {
        for (name, counts) in categories {
            println!(
                "  {name:<22} {:>8} distinct {:>10} occurrences",
                counts["distinct"], counts["occurrences"]
            );
        }
    }
    if summary["truncated"] == json!(true) {
        let reasons = summary["truncation"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Json::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        println!("a read limit cut the inventory short: {reasons}");
    }
    println!("wrote {}", summary["output"].as_str().unwrap_or_default());
    Ok(())
}

fn print_coverage_text(summary: &Json) -> Result<(), String> {
    let inventory = &summary["inventory"];
    println!(
        "{} distinct identifiers over {} occurrences, from {} documents",
        inventory["distinct"], inventory["occurrences"], inventory["documents"]
    );
    let statuses = &summary["statuses"];
    for (name, counts) in [
        ("unresolved", &statuses["unresolved"]),
        ("unique", &statuses["unique"]),
        ("ambiguous", &statuses["ambiguous"]),
        ("verified", &statuses["verified"]),
    ] {
        println!(
            "  {name:<12} {:>8} distinct {:>12} occurrences",
            counts["distinct"], counts["occurrences"]
        );
    }
    println!(
        "coverage {:.2}% of distinct identifiers, {:.2}% of occurrences",
        summary["coverage"]["byDistinct"].as_f64().unwrap_or(0.0) * 100.0,
        summary["coverage"]["byOccurrence"].as_f64().unwrap_or(0.0) * 100.0
    );
    if let Some(categories) = summary["categories"].as_object() {
        for (name, counts) in categories {
            let distinct = counts["distinct"].as_u64().unwrap_or(0);
            let named = counts["unique"]["distinct"].as_u64().unwrap_or(0)
                + counts["ambiguous"]["distinct"].as_u64().unwrap_or(0)
                + counts["verified"]["distinct"].as_u64().unwrap_or(0);
            let share = if distinct == 0 {
                0.0
            } else {
                named as f64 / distinct as f64 * 100.0
            };
            println!("  {name:<22} {named:>8}/{distinct:<8} {share:>6.2}% distinct");
        }
    }
    if let Some(contributions) = summary["contributions"].as_array() {
        for contribution in contributions {
            let first = contribution["first"].as_u64().unwrap_or(0);
            if first == 0 && contribution["corroborated"] == json!(0) {
                continue;
            }
            println!(
                "  {:<20} {:>8} first {:>10} occurrences  {:>6} corroborated  {:>6} alternative",
                contribution["source"].as_str().unwrap_or_default(),
                first,
                contribution["firstOccurrences"].as_u64().unwrap_or(0),
                contribution["corroborated"].as_u64().unwrap_or(0),
                contribution["alternative"].as_u64().unwrap_or(0)
            );
        }
    }
    if !summary["output"].as_str().unwrap_or_default().is_empty() {
        println!(
            "wrote {} ({} bytes)",
            summary["output"].as_str().unwrap_or_default(),
            summary["bytes"]
        );
    }
    Ok(())
}
