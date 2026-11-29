//! `lforge debug archive`: native table-of-contents and recovery-scan
//! diagnostics.
//!
//! Every command here reports implementation detail that a public archive
//! operation must not expose: raw offsets, internal row indices, resource page
//! structures, native metadata flags, parser and authentication diagnostics,
//! and recovery scan details. None of them is a general archive operation;
//! `lforge archive info|ls|search|inspect|extract` are.

use std::collections::BTreeMap;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

use clap::Subcommand;
use lforge_rage9::Status;
use lforge_rage9::resource::{Segment, Storage};
use lforge_rage9::rpf::{self, Index, Origin, Progress, Resource};
use serde_json::{Value, json};

use crate::metadata;

/// How the contents of an RPF9 archive are obtained, for users who expect a
/// file listing.
const RECOVERY_NOTE: &str = "The table of contents is encrypted and is not read. Entries are zlib \
     streams recovered from the data area; they have no original names or paths.";

const NOTHING_RECOVERED: &str = "No zlib streams were found, so no entries can be listed. This does not mean the archive is empty.";

/// The schema of an `archive scan` document. It reports what a recovery scan
/// of the data area found, which the public commands deliberately summarise.
const SCAN_SCHEMA: &str = "leonida-forge.archive-scan/1";

/// Resource streams are only listed after they inflated completely.
const TRANSPORT_NOTE: &str = "every stream inflated completely with a valid checksum";

#[derive(Subcommand)]
pub enum Command {
    /// Scan the data area and report what was recovered from it
    Scan {
        file: PathBuf,
        /// Neither read nor write the index cache
        #[arg(long)]
        no_cache: bool,
        /// List every recovered entry, not only the counts
        #[arg(long)]
        entries: bool,
        /// List the bytes that no stream or resource page accounts for
        #[arg(long)]
        regions: bool,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show the pages and checks of one reconstructed resource
    Resource {
        file: PathBuf,
        /// The resource id, or the id of one of its pages
        #[arg(value_parser = lforge_binary::parse_offset)]
        id: u64,
        /// Neither read nor write the index cache
        #[arg(long)]
        no_cache: bool,
        /// Walk the drawable structure of the reconstructed segments
        #[arg(long)]
        drawable: bool,
        /// Read the reconstructed segments as a texture dictionary
        #[arg(long)]
        dictionary: bool,
        /// With `--dictionary`, show one record in full
        #[arg(long, requires = "dictionary")]
        record: Option<u32>,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show the table of contents and its entries. Processed metadata is
    /// authenticated with a compatible executable before its entries are used
    Metadata {
        file: PathBuf,
        /// List the entries
        #[arg(long)]
        entries: bool,
        /// List at most this many entries
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// A local name table: candidate paths, `hash64:HASH<TAB>name` and
        /// `key32:HASH<TAB>name` mappings, or a `.lut` file. Repeatable.
        /// Defaults to `<archive>.names.txt` next to the archive when it exists.
        /// The built-in LUTs are always applied, and a `rpf9-hash64.lut` or
        /// `rpf9-key32.lut` beside the executable is read as well
        #[arg(long = "name-file", visible_alias = "candidates")]
        candidates: Vec<PathBuf>,
        /// The archive's own path, whose directory is the mount prefix
        #[arg(long, conflicts_with = "mount_prefix", requires = "candidates")]
        archive_path: Option<String>,
        /// The prefix the archive is mounted at, ending in a slash or backslash
        #[arg(long, requires = "candidates")]
        mount_prefix: Option<String>,
        /// Map an extension to a type ID and class: EXT=TYPE[:hash64|key32].
        /// Only rpf=0:hash64 is built in
        #[arg(long = "extension", value_parser = metadata::parse_extension, requires = "candidates")]
        extensions: Vec<metadata::Extension>,
        /// The executable to recognize the metadata key provider in. Required
        /// only for encrypted metadata
        #[arg(long = "exe", value_name = "PATH")]
        executable: Option<PathBuf>,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Probe the static cipher and A table with a local executable. The
    /// archive is read only, and no signature is verified
    Probe {
        file: PathBuf,
        /// The executable to recognize the key provider in
        #[arg(long = "exe", value_name = "PATH")]
        executable: PathBuf,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect the decoded contents of one native row or ZIP entry, and report
    /// parser internals the public report summarises
    Inspect {
        file: PathBuf,
        /// Descend into an archive stored in the previous one: `row:N` for a
        /// native RPF9 row, `zip:N` for a ZIP entry. Repeatable
        #[arg(long = "enter", value_name = "SELECTOR")]
        enters: Vec<crate::nested::Selector>,
        /// The row index of the entry in the last archive. A file given
        /// without `--row` or `--zip` is rejected: this command reads archive
        /// entries, not arbitrary files
        #[arg(long, conflicts_with = "zip")]
        row: Option<u32>,
        /// The ZIP entry index in the last archive
        #[arg(long, value_name = "INDEX", conflicts_with = "row")]
        zip: Option<usize>,
        /// Inspect the bytes as stored instead of the decoded payload
        #[arg(long)]
        raw: bool,
        /// The executable to recognize the metadata key provider in. Required
        /// only for encrypted metadata
        #[arg(long = "exe", value_name = "PATH")]
        executable: Option<PathBuf>,
        /// Records and entries included in the report
        #[arg(long, default_value_t = crate::inspect::DEFAULT_SAMPLE)]
        sample: usize,
        /// Read every block's storage class instead of the first sample
        #[arg(long)]
        blocks: bool,
        /// List every block's storage class and no records, so a large
        /// document can be examined block by block
        #[arg(long = "block-table", requires = "metadata_output")]
        block_table: bool,
        /// Decode every decodable block and report what fails
        #[arg(long)]
        verify: bool,
        /// A local name table used to name metadata structure and field
        /// hashes. Repeatable. Defaults to `<archive>.names.txt` when it
        /// exists, and the built-in tables always apply
        #[arg(long = "name-file", visible_alias = "candidates")]
        candidates: Vec<PathBuf>,
        /// Write the decoded metadata document of the selected row here
        #[arg(long = "metadata-output")]
        metadata_output: Option<PathBuf>,
        /// The RDS5 texture descriptor whose byte-level chain is reported
        #[arg(long, value_name = "DESCRIPTOR")]
        texture: Option<u32>,
        /// Where the reconstructed bytes of `--texture` are written
        #[arg(long, requires = "texture")]
        output: Option<PathBuf>,
        /// Write the metadata document as XML instead of JSON
        #[arg(long = "metadata-xml", requires = "metadata_output")]
        metadata_xml: bool,
        /// Replace the metadata document if it already exists
        #[arg(long)]
        overwrite: bool,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Count every entry of every reachable RPF9 archive by its classification
    Census {
        /// An archive file, or a directory searched recursively for .rpf files
        path: PathBuf,
        /// The executable to recognize the metadata key provider in. Required
        /// only for encrypted metadata
        #[arg(long = "exe", value_name = "PATH")]
        executable: Option<PathBuf>,
        /// Enter archives stored inside an archive
        #[arg(long)]
        recursive: bool,
        /// Classify from metadata only, reading no payload
        #[arg(long)]
        metadata_only: bool,
        /// Also write one record per entry
        #[arg(long)]
        entries: bool,
        /// Samples kept per combination
        #[arg(long, default_value_t = 3)]
        samples: usize,
        /// Where to write the census. Defaults to standard output
        #[arg(long)]
        output: Option<PathBuf>,
        /// Replace the output file if it already exists
        #[arg(long)]
        overwrite: bool,
        /// Archives in a chain, counting the root
        #[arg(long, default_value_t = 8)]
        max_depth: usize,
        /// Archives opened, roots included
        #[arg(long, default_value_t = 4096)]
        max_archives: u64,
        /// Entries classified
        #[arg(long, default_value_t = 2000000u64)]
        max_entries: u64,
        /// Largest nested archive copied to temporary storage
        #[arg(long, default_value_t = 2147483648u64)]
        max_nested_bytes: u64,
        /// Total bytes copied to temporary storage
        #[arg(long, default_value_t = 68719476736u64)]
        max_spool_bytes: u64,
        /// A journal of completed archives, so an interrupted run resumes
        #[arg(long)]
        journal: Option<PathBuf>,
        /// Binds the journal to one build, mode, rule set and limit set
        #[arg(long, default_value = "")]
        journal_identity: String,
        /// The name to report a single archive under, normally its path
        /// relative to the installation. Every sample chain starts with it
        #[arg(long)]
        root_name: Option<String>,
    },
    /// Print the engine's type-to-extension registry for all 256 ids
    Registry {
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Verify every entry of one chunk encoding by decoding it in full and
    /// hashing the result
    Verify {
        /// An archive file, or a directory searched recursively for .rpf files
        path: PathBuf,
        /// The name to report a single archive under, normally its
        /// installation-relative path
        #[arg(long)]
        root_name: Option<String>,
        /// Descend into an archive stored in the previous one before verifying
        /// its rows: `row:N` for a native RPF9 row
        #[arg(long = "enter", value_name = "SELECTOR")]
        enters: Vec<crate::nested::Selector>,
        /// The executable to recognize the metadata key provider in. Required
        /// only for encrypted metadata
        #[arg(long = "exe", value_name = "PATH")]
        executable: Option<PathBuf>,
        /// The chunk encoding to decode in full
        #[arg(long, default_value_t = 4)]
        encoding: u8,
        /// A stored representation to select instead of --encoding
        #[arg(long, value_name = "STORAGE", value_parser = [
            "chunked-2", "chunked-3", "chunked-4", "raw-deflate", "stored"
        ])]
        storage: Option<String>,
        /// Only rows with this payload-transform state
        #[arg(long, value_name = "BOOL")]
        transform: Option<bool>,
        /// Enter archives stored inside an archive
        #[arg(long)]
        recursive: bool,
        /// Where to write the record stream. Defaults to standard output
        #[arg(long)]
        output: Option<PathBuf>,
        /// Replace the output file if it already exists
        #[arg(long)]
        overwrite: bool,
        /// Archives in a chain, counting the root
        #[arg(long, default_value_t = crate::verify::Limits::default().max_depth)]
        max_depth: usize,
        /// Archives opened, roots included
        #[arg(long, default_value_t = crate::verify::Limits::default().max_archives)]
        max_archives: u64,
        /// Entries examined, all archives included
        #[arg(long, default_value_t = crate::verify::Limits::default().max_entries)]
        max_entries: u64,
        /// Largest nested archive copied to temporary storage
        #[arg(long, default_value_t = crate::verify::Limits::default().max_nested_bytes)]
        max_nested_bytes: u64,
        /// Total bytes copied to temporary storage
        #[arg(long, default_value_t = crate::verify::Limits::default().max_spool_bytes)]
        max_spool_bytes: u64,
    },
}

pub fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Scan {
            file,
            no_cache,
            entries,
            regions,
            json,
        } => scan(&file, no_cache, entries, regions, json),
        Command::Resource {
            file,
            id,
            no_cache,
            drawable,
            dictionary,
            record,
            json,
        } => resource(&file, id, no_cache, drawable, dictionary, record, json),
        Command::Registry { json } => crate::registry::run(json),
        Command::Verify {
            path,
            root_name,
            enters,
            executable,
            encoding,
            storage,
            transform,
            recursive,
            output,
            overwrite,
            max_depth,
            max_archives,
            max_entries,
            max_nested_bytes,
            max_spool_bytes,
        } => {
            let cancel = AtomicBool::new(false);
            crate::verify::run(
                &crate::verify::Options {
                    path,
                    root_name,
                    enters,
                    executable,
                    encoding,
                    storage: storage
                        .as_deref()
                        .map(|value| {
                            crate::verify::Storage::parse(value)
                                .ok_or_else(|| format!("unknown storage {value}"))
                        })
                        .transpose()?,
                    transform,
                    recursive,
                    output,
                    overwrite,
                    limits: crate::verify::Limits {
                        max_depth,
                        max_archives,
                        max_entries,
                        max_nested_bytes,
                        max_spool_bytes,
                    },
                },
                &cancel,
            )
        }
        Command::Census {
            path,
            executable,
            recursive,
            metadata_only,
            entries,
            samples,
            output,
            overwrite,
            max_depth,
            max_archives,
            max_entries,
            max_nested_bytes,
            max_spool_bytes,
            journal,
            journal_identity,
            root_name,
        } => {
            let cancel = AtomicBool::new(false);
            crate::census::run(
                &crate::census::Options {
                    path,
                    root_name,
                    executable,
                    recursive,
                    metadata_only,
                    entries,
                    samples,
                    output,
                    overwrite,
                    limits: crate::census::Limits {
                        max_depth,
                        max_archives,
                        max_entries,
                        max_nested_bytes,
                        max_spool_bytes,
                    },
                    journal,
                    journal_identity,
                },
                &cancel,
            )
        }
        Command::Metadata {
            file,
            entries,
            limit,
            candidates,
            archive_path,
            mount_prefix,
            extensions,
            executable,
            json,
        } => metadata::run(
            &file,
            &metadata::Options {
                entries,
                limit,
                candidates,
                archive_path,
                mount_prefix,
                extensions,
                executable,
                json,
            },
        ),
        Command::Inspect {
            file,
            enters,
            row,
            zip,
            raw,
            executable,
            sample,
            blocks,
            block_table,
            verify,
            candidates,
            metadata_output,
            metadata_xml,
            texture,
            output,
            overwrite,
            json,
        } => crate::inspect::archive(
            &file,
            executable.as_deref(),
            &enters,
            &crate::inspect::Selection { row, zip, raw },
            &crate::inspect::Options {
                sample,
                blocks,
                block_table,
                verify,
                texture,
                output,
                overwrite,
                json,
                names: candidates,
                metadata_names: None,
                metadata_output,
                metadata_xml,
            },
        ),
        Command::Probe {
            file,
            executable,
            json,
        } => crate::probe::run(&file, &executable, json),
    }
}

/// The stable identifier of an entry, page or region: its archive offset.
pub(crate) fn id(offset: u64) -> String {
    format!("0x{offset:010X}")
}

/// Loads the cached index or scans the archive, showing progress on a
/// terminal. Ctrl+C ends a scan without writing a cache file.
pub(crate) fn index(path: &Path, no_cache: bool) -> Result<(Index, Origin), String> {
    let mut source = lforge_binary::Source::open(path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    rpf::read_header(&mut source).map_err(|err| format!("{}: {err}", path.display()))?;

    let cache_dir = (!no_cache)
        .then(lforge_core::data_dir)
        .flatten()
        .map(|dir| dir.join("cache").join("rpf"));
    let progress = Progress::default();
    let cancel = AtomicBool::new(false);
    let show_progress = io::stderr().is_terminal();
    let (done, finished) = mpsc::channel::<()>();
    let result = thread::scope(|scope| {
        if show_progress {
            let progress = &progress;
            scope.spawn(move || crate::context::report_progress(&finished, progress));
        }
        let result = rpf::open(path, cache_dir.as_deref(), &progress, &cancel);
        drop(done);
        result
    });
    if show_progress && progress.total() > 0 && !cancel.load(Ordering::Relaxed) {
        eprint!("\r{:16}\r", "");
    }
    result.map_err(|err| format!("cannot index {}: {err}", path.display()))
}

fn counts(index: &Index) -> BTreeMap<(&'static str, &'static str), (u64, u64)> {
    let mut counts = BTreeMap::new();
    for entry in &index.entries {
        let count = counts
            .entry((entry.kind.name(), entry.status.name()))
            .or_insert((0, 0));
        count.0 += 1;
        count.1 += entry.len;
    }
    counts
}

#[derive(Default)]
struct ResourceSummary {
    complete: u64,
    partial: u64,
    unverified: u64,
    system_pages: u64,
    graphics_pages: u64,
    system_len: u64,
    graphics_len: u64,
}

fn resource_summary(index: &Index) -> ResourceSummary {
    let mut summary = ResourceSummary::default();
    for resource in &index.resources {
        match resource.status() {
            Status::Complete => summary.complete += 1,
            Status::Partial => summary.partial += 1,
            Status::Unverified => summary.unverified += 1,
        }
        let layout = &resource.layout;
        summary.system_pages += layout.segment_pages(Segment::System).count() as u64;
        summary.graphics_pages += layout.segment_pages(Segment::Graphics).count() as u64;
        summary.system_len += layout.segment_len(Segment::System);
        summary.graphics_len += layout.segment_len(Segment::Graphics);
    }
    summary
}

/// Reports what a recovery scan of the data area found: how many streams and
/// resources were recovered, how much of the data area they account for, and
/// optionally every recovered entry and every unrecovered region.
///
/// The public commands report the same archive without the scan internals: an
/// entry's kind, status and stream count, and the bytes no stream accounts
/// for, are recovery diagnostics rather than archive navigation.
fn scan(
    path: &Path,
    no_cache: bool,
    entries: bool,
    regions: bool,
    json: bool,
) -> Result<(), String> {
    let (index, origin) = index(path, no_cache)?;
    let header = &index.header;
    let percent = |part: u64| {
        if index.data_len() == 0 {
            0.0
        } else {
            part as f64 * 100.0 / index.data_len() as f64
        }
    };
    let counts = counts(&index);
    let resources = resource_summary(&index);
    let origin = match origin {
        Origin::Cache => "cache",
        Origin::Scan => "scan",
    };

    if json {
        let mut value = json!({
            "schema": SCAN_SCHEMA,
            "path": std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()).to_string_lossy(),
            "format": "RPF9",
            "size": index.archive_len,
            "toc_end": index.header.toc_end(),
            "data_start": header.data_start(),
            "header": lforge_binary::hex_bytes(header.bytes()),
            "table_of_contents": "encrypted, not read",
            "index_source": origin,
            "streams": index.streams.len(),
            "entry_count": index.entries.len(),
            "recovered_bytes": index.recovered_len(),
            "unrecovered_regions": index.regions.len(),
            "unrecovered_bytes": index.unrecovered_len(),
            "resources": {
                "count": index.resources.len(),
                "complete": resources.complete,
                "partial": resources.partial,
                "unverified": resources.unverified,
                "system_pages": resources.system_pages,
                "graphics_pages": resources.graphics_pages,
                "system_size": resources.system_len,
                "graphics_size": resources.graphics_len,
            },
            "by_kind": counts.iter().map(|((kind, status), (count, bytes))| json!({
                "kind": kind,
                "status": status,
                "count": count,
                "size": bytes,
            })).collect::<Vec<Value>>(),
        });
        if entries {
            value["entries"] = json!(entry_list_json(&index));
        }
        if regions {
            value["regions"] = json!(region_list_json(&index));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&value).expect("JSON value")
        );
        return Ok(());
    }

    println!("format:      RPF9");
    println!(
        "size:        {} bytes ({:#x})",
        index.archive_len, index.archive_len
    );
    println!("toc end:     {:#x}", header.toc_end());
    println!("data start:  {:#x}", header.data_start());
    for (row, bytes) in header.bytes().chunks(16).enumerate() {
        let label = if row == 0 { "header:" } else { "" };
        println!("{label:13}{}", lforge_binary::hex_bytes(bytes));
    }
    println!("index:       from {origin}");
    println!();
    println!("{RECOVERY_NOTE}");
    if index.entries.is_empty() {
        println!("{NOTHING_RECOVERED}");
    }
    println!();
    println!(
        "entries:     {} from {} streams, {:.1}% of the data area",
        index.entries.len(),
        index.streams.len(),
        percent(index.recovered_len())
    );
    println!(
        "unrecovered: {} regions, {} bytes ({:.1}%)",
        index.regions.len(),
        index.unrecovered_len(),
        percent(index.unrecovered_len())
    );
    if !index.resources.is_empty() {
        println!(
            "resources:   {} ({} complete, {} partial, {} unverified)",
            index.resources.len(),
            resources.complete,
            resources.partial,
            resources.unverified
        );
        println!(
            "             system {} bytes in {} pages, graphics {} bytes in {} pages",
            resources.system_len,
            resources.system_pages,
            resources.graphics_len,
            resources.graphics_pages
        );
    }
    if !counts.is_empty() {
        println!();
        println!(
            "{:<10} {:<11} {:>8} {:>14}",
            "kind", "status", "count", "bytes"
        );
        for ((kind, status), (count, bytes)) in &counts {
            println!("{kind:<10} {status:<11} {count:>8} {bytes:>14}");
        }
    }
    if entries {
        let out = io::stdout().lock();
        let mut out = BufWriter::new(out);
        write_entry_list(&index, &mut out)
            .and_then(|()| out.flush())
            .or_else(ignore_broken_pipe)
            .map_err(|err| format!("cannot write output: {err}"))?;
    }
    if regions {
        let out = io::stdout().lock();
        let mut out = BufWriter::new(out);
        write_region_list(&index, &mut out)
            .and_then(|()| out.flush())
            .or_else(ignore_broken_pipe)
            .map_err(|err| format!("cannot write output: {err}"))?;
    }
    Ok(())
}

/// Bytes reconstructed for a drawable walk or a dictionary read.
const MAX_RECONSTRUCT_BYTES: u64 = 64 * 1024 * 1024;

/// Reconstructs the two segments of a resource.
fn reconstruct_segments(
    path: &Path,
    index: &Index,
    resource: &Resource,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let entry = index
        .entry_at(resource.offset)
        .ok_or_else(|| "the resource has no entry to reconstruct".to_string())?;
    let source = lforge_binary::Source::open(path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    let mut bytes = Vec::new();
    rpf::read_entry(
        source,
        index,
        entry,
        MAX_RECONSTRUCT_BYTES,
        &mut bytes,
        &AtomicBool::new(false),
    )
    .map_err(|err| format!("the resource cannot be reconstructed: {err}"))?;
    let system_len = resource.layout.segment_len(Segment::System) as usize;
    if system_len > bytes.len() {
        return Err(format!(
            "the reconstructed resource is {} bytes, shorter than the {system_len} byte system segment",
            bytes.len()
        ));
    }
    let (system, graphics) = bytes.split_at(system_len);
    Ok((system.to_vec(), graphics.to_vec()))
}

/// Reconstructs the resource and walks its drawable structure.
fn inspect_drawable(
    path: &Path,
    index: &Index,
    resource: &Resource,
) -> Result<lforge_rage9::drawable::Report, String> {
    let (system, graphics) = reconstruct_segments(path, index, resource)?;
    lforge_rage9::drawable::inspect(&system, &graphics)
        .ok_or_else(|| "the resource does not have the drawable chain shape".to_string())
}

fn aabb_json(aabb: lforge_rage9::drawable::Aabb) -> Value {
    json!({ "min": aabb.min, "max": aabb.max })
}

fn drawable_json(report: &lforge_rage9::drawable::Report) -> Value {
    use lforge_rage9::drawable::GraphicsBase;
    let attributes = |buffer: &lforge_rage9::drawable::VertexBuffer| {
        buffer
            .attributes
            .iter()
            .map(|attribute| {
                json!({
                    "slot": attribute.slot,
                    "offset": attribute.offset,
                    "size": attribute.size,
                    "format": attribute.format,
                })
            })
            .collect::<Vec<Value>>()
    };
    let lod: Vec<Value> = report
        .lod
        .iter()
        .map(|slot| {
            json!({
                "slot": slot.slot,
                "model_count": slot.model_count,
                "capacity": slot.capacity,
                "shader_indices": slot.shader_indices,
                "models": slot.models.iter().map(|model| {
                    json!({
                        "offset": model.at,
                        "geometry_count": model.geometry_count,
                        "capacity": model.capacity,
                        "word_14": model.word_14,
                        "flags": model.flags,
                        "bounds": model.bounds.as_ref().map(|bounds| json!({
                            "offset": bounds.at,
                            "records": bounds.records,
                            "aggregate": aabb_json(bounds.aggregate),
                            "per_geometry": bounds.per_geometry.iter().map(|aabb| aabb_json(*aabb)).collect::<Vec<Value>>(),
                            "extra_min_equal": bounds.extra_min_equal,
                            "extra_max_equal": bounds.extra_max_equal,
                            "union_matches": bounds.union_matches,
                            "union_delta": bounds.union_delta,
                        })),
                        "geometries": model.geometries.iter().map(|geometry| {
                            json!({
                                "offset": geometry.at,
                                "word_30": geometry.word_30,
                                "vertex_buffer": geometry.vertex_buffer.as_ref().map(|buffer| json!({
                                    "offset": buffer.at,
                                    "elements": buffer.elements,
                                    "unit": buffer.unit,
                                    "word_0e": buffer.word_0e,
                                    "word_10": buffer.word_10,
                                    "graphics": buffer.graphics,
                                    "vertex_count": buffer.vertex_count,
                                    "packed_flags": buffer.packed_flags,
                                    "declared_bytes": buffer.declared_bytes,
                                    "attribute_bytes": buffer.attribute_bytes,
                                    "layout_end": buffer.layout_end,
                                    "prefix_gap": buffer.prefix_gap,
                                    "attributes": attributes(buffer),
                                    "declarations": buffer.declarations.iter().map(|declaration| json!({
                                        "format": declaration.format,
                                        "offset": declaration.offset,
                                        "matches_layout": declaration.matches_layout,
                                    })).collect::<Vec<Value>>(),
                                })),
                                "index": geometry.index.as_ref().map(|index| json!({
                                    "offset": index.at,
                                    "clusters": index.clusters,
                                    "count_a": index.count_a,
                                    "count_b": index.count_b,
                                    "count_word": index.count_word,
                                    "low_byte": index.low_byte,
                                    "high_byte": index.high_byte,
                                    "elements": index.elements,
                                    "unit": index.unit,
                                    "graphics": index.graphics,
                                    "in_bounds": index.in_bounds,
                                    "header": index.header,
                                    "header_matches": index.header_matches,
                                    "range": index.range.map(|range| json!({
                                        "segment": range.segment.name(),
                                        "offset": range.offset,
                                        "length": range.len,
                                    })),
                                })),
                            })
                        }).collect::<Vec<Value>>(),
                    })
                }).collect::<Vec<Value>>(),
            })
        })
        .collect();
    let graphics_base = match &report.graphics_base {
        GraphicsBase::Unique { base, supports } => json!({
            "state": "unique",
            "base": base,
            "supports": supports,
            "note": "the marker bytes are a sample observation, not a signature",
        }),
        GraphicsBase::Ambiguous { candidates } => json!({
            "state": "ambiguous",
            "candidates": candidates,
        }),
        GraphicsBase::Unavailable => json!({ "state": "unavailable" }),
    };
    json!({
        "status": report.status,
        "header": {
            "page_map": report.header.page_map,
            "shader_group": report.header.shader_group,
            "skeleton": report.header.skeleton,
            "name": report.header.name,
            "name_text": report.header.name_text,
            "list": report.header.list,
            "bounds": {
                "centre": report.header.bounds.centre,
                "radius": report.header.bounds.radius,
                "min": report.header.bounds.min,
                "max": report.header.bounds.max,
            },
            "lod_slots": report.header.lod_slots,
            "distances": report.header.distances,
            "flags": report.header.flags,
            "word_b8": report.header.word_a8_hi,
        },
        "lod": lod,
        "empty_slots": report.empty_slots,
        "graphics_base": graphics_base,
        "model_union": {
            "matches": report.model_union.matches,
            "delta": report.model_union.delta,
            "models": report.model_union.models,
            "trivial": report.model_union.trivial,
            "tolerance": lforge_rage9::drawable::AABB_TOLERANCE,
        },
        "header_union": report.header_union.map(|check| json!({
            "matches": check.matches,
            "delta": check.delta,
            "finite": check.finite,
            "note": "independent of the model check and never a failure; the research records no tolerance for this comparison, so the model tolerance is used as a display threshold",
        })),
        "materials": {
            "shaders": report.materials.shaders,
            "declared_slots": report.materials.declared_slots,
            "bound": report.materials.bound,
            "unbound": report.materials.unbound,
            "invalid": report.materials.invalid,
            "distinct_keys": report.materials.distinct_keys,
            "key_resolution": "not evaluated",
            "note": "keys are hashes; no dictionary record is selected",
        },
        "shader_group": report.shader_group.as_ref().map(|group| json!({
            "offset": group.at,
            "count": group.count,
            "capacity": group.capacity,
            "shaders": group.shaders.iter().map(|shader| json!({
                "offset": shader.at,
                "shader_hash": format!("0x{:08X}", shader.shader_hash),
                "marker": format!("0x{:08X}", shader.marker),
                "texture_parameters": shader.texture_parameters,
                "total_parameters": shader.total_parameters,
                "word_06": shader.word_06,
                "slots": shader.slots,
                "bound_slots": shader.bound_slots,
                "parameters": shader.parameters.iter().map(|parameter| json!({
                    "index": parameter.index,
                    "name_hash": format!("0x{:08X}", parameter.name_hash),
                    "packed": parameter.packed,
                    "class": parameter.class,
                    "slot": parameter.slot,
                    "texture": parameter.texture,
                })).collect::<Vec<Value>>(),
                "slot_states": shader.slot_states.iter().map(|slot| json!({
                    "index": slot.index,
                    "state": slot.state.name(),
                    "key": slot.key.map(|key| format!("0x{key:016X}")),
                })).collect::<Vec<Value>>(),
            })).collect::<Vec<Value>>(),
        })),
        "issues": report.issues.iter().map(|issue| issue.to_string()).collect::<Vec<String>>(),
        "limitations": [
            "layout slots and format codes are values, not semantics",
            "the 0x80-byte vertex prefix has no established meaning",
            "index descriptors are structural; no triangle is formed",
            "vertex positions are not decoded",
            "material hashes are candidates, not recovered names",
            "texture keys are not resolved to dictionary records",
        ],
    })
}

fn resource_json(index: &Index, resource: &Resource) -> Value {
    let layout = &resource.layout;
    let pages: Vec<Value> = index
        .resource_pages(resource)
        .map(|(page, streams)| {
            let offset = match page.storage {
                Storage::Raw { offset } => offset,
                Storage::Streams => streams.first().map_or(resource.offset, |s| s.offset),
            };
            let stored: u64 = match page.storage {
                Storage::Raw { .. } => page.len,
                Storage::Streams => streams.iter().map(|s| u64::from(s.stored_len)).sum(),
            };
            json!({
                "id": id(offset),
                "offset": offset,
                "segment": page.segment.name(),
                "size": page.len,
                "storage": page.storage.name(),
                "compressed_size": stored,
                "streams": page.stream_count,
            })
        })
        .collect();
    let pointers = layout.pointers;
    json!({
        "status": resource.status().name(),
        "transport": TRANSPORT_NOTE,
        "system_size": layout.segment_len(Segment::System),
        "graphics_size": layout.segment_len(Segment::Graphics),
        "page_map": match layout.page_map {
            Ok(map) => json!({
                "offset": map.offset,
                "system_pages": map.system_pages,
                "graphics_pages": map.graphics_pages,
            }),
            Err(_) => Value::Null,
        },
        "tag": layout.tag,
        "pages": pages,
        "pointers": {
            "system": pointers.system,
            "graphics": pointers.graphics,
            "system_outside": pointers.system_outside,
            "graphics_outside": pointers.graphics_outside,
            "all_checked": pointers.checked,
        },
        "issues": layout.issues().iter().map(|issue| issue.describe()).collect::<Vec<_>>(),
    })
}

/// Every recovered entry, with the resource record of the ones that hold a
/// resource.
fn entry_list_json(index: &Index) -> Vec<Value> {
    index
        .entries
        .iter()
        .map(|entry| {
            let mut value = json!({
                "id": id(entry.offset),
                "offset": entry.offset,
                "kind": entry.kind.name(),
                "extension": entry.kind.extension(),
                "extension_synthetic": entry.kind.extension_is_synthetic(),
                "status": entry.status.name(),
                "size": entry.len,
                "compressed_size": entry.stored_len,
                "streams": entry.stream_count(),
            });
            if let Some(resource) = index.resource_at(entry.offset) {
                value["resource"] = resource_json(index, resource);
            }
            value
        })
        .collect()
}

/// The bytes inside the data area that no stream or raw resource page accounts
/// for.
fn region_list_json(index: &Index) -> Vec<Value> {
    index
        .regions
        .iter()
        .map(|region| {
            json!({
                "id": id(region.offset),
                "offset": region.offset,
                "size": region.len,
            })
        })
        .collect()
}

fn write_entry_list(index: &Index, out: &mut impl Write) -> io::Result<()> {
    writeln!(out)?;
    writeln!(
        out,
        "{:<12} {:<10} {:<11} {:>12} {:>12} {:>7}",
        "id", "kind", "status", "size", "compressed", "streams"
    )?;
    for entry in &index.entries {
        writeln!(
            out,
            "{:<12} {:<10} {:<11} {:>12} {:>12} {:>7}",
            id(entry.offset),
            entry.kind.name(),
            entry.status.name(),
            entry.len,
            entry.stored_len,
            entry.stream_count()
        )?;
    }
    Ok(())
}

fn write_region_list(index: &Index, out: &mut impl Write) -> io::Result<()> {
    writeln!(out)?;
    writeln!(out, "{:<12} {:>12}", "id", "unrecovered")?;
    for region in &index.regions {
        writeln!(out, "{:<12} {:>12}", id(region.offset), region.len)?;
    }
    Ok(())
}

fn resource(
    path: &Path,
    offset: u64,
    no_cache: bool,
    drawable: bool,
    dictionary: bool,
    record: Option<u32>,
    json: bool,
) -> Result<(), String> {
    let (index, _) = index(path, no_cache)?;
    let resource = index
        .resource_at(offset)
        .or_else(|| index.page_at(offset).map(|(resource, ..)| resource))
        .ok_or_else(|| format!("no resource or resource page has the id {}", id(offset)))?;
    let drawable = if drawable {
        Some(inspect_drawable(path, &index, resource)?)
    } else {
        None
    };
    let dictionary = if dictionary {
        let (system, graphics) = reconstruct_segments(path, &index, resource)?;
        Some(
            lforge_core::dictionary::report(
                &system,
                graphics.len() as u64,
                record,
                lforge_core::dictionary::DEFAULT_RECORD_SAMPLE,
            )
            .map_err(|err| format!("the resource is not a texture dictionary: {err}"))?,
        )
    } else {
        None
    };
    let mut report = resource_json(&index, resource);
    if let Some(drawable_report) = &drawable {
        report
            .as_object_mut()
            .expect("object")
            .insert("drawable".into(), drawable_json(drawable_report));
    }
    if let Some(dictionary_report) = &dictionary {
        report
            .as_object_mut()
            .expect("object")
            .insert("dictionary".into(), dictionary_report.clone());
    }
    if json {
        let mut value = json!({ "id": id(resource.offset), "offset": resource.offset });
        value
            .as_object_mut()
            .expect("object")
            .extend(report.as_object().expect("object").clone());
        println!(
            "{}",
            serde_json::to_string_pretty(&value).expect("JSON value")
        );
        return Ok(());
    }

    let layout = &resource.layout;
    let segment = |segment: Segment| {
        let pages = layout.segment_pages(segment).count();
        format!(
            "{} bytes in {pages} {}",
            layout.segment_len(segment),
            if pages == 1 { "page" } else { "pages" }
        )
    };
    println!("resource:    {}", id(resource.offset));
    println!("status:      {}", resource.status().name());
    println!("transport:   {TRANSPORT_NOTE}");
    println!("system:      {}", segment(Segment::System));
    println!("graphics:    {}", segment(Segment::Graphics));
    match layout.page_map {
        Ok(map) => println!(
            "page map:    at {:#x}, declares {} system and {} graphics pages",
            map.offset, map.system_pages, map.graphics_pages
        ),
        Err(err) => println!("page map:    {}", err.describe()),
    }
    if let Some(tag) = layout.tag {
        println!("tag:         0DRP {tag:#04x}");
    }
    let pointers = layout.pointers;
    println!(
        "pointers:    {} system, {} graphics; {} and {} outside{}",
        pointers.system,
        pointers.graphics,
        pointers.system_outside,
        pointers.graphics_outside,
        if pointers.checked {
            ""
        } else {
            " (not all checked)"
        }
    );
    println!();
    println!(
        "{:<12} {:<9} {:<8} {:>12} {:>12} {:>7}",
        "page", "segment", "storage", "size", "compressed", "streams"
    );
    for (page, streams) in index.resource_pages(resource) {
        let (offset, stored) = match page.storage {
            Storage::Raw { offset } => (offset, page.len),
            Storage::Streams => (
                streams.first().map_or(resource.offset, |s| s.offset),
                streams.iter().map(|s| u64::from(s.stored_len)).sum(),
            ),
        };
        println!(
            "{:<12} {:<9} {:<8} {:>12} {:>12} {:>7}",
            id(offset),
            page.segment.name(),
            page.storage.name(),
            page.len,
            stored,
            page.stream_count
        );
    }
    if let Some(tail) = layout.tail {
        println!();
        println!("warning: {}", tail.describe());
    }
    let issues = layout.issues();
    if !issues.is_empty() {
        println!();
        for issue in issues {
            println!("warning: {}", issue.describe());
        }
    }
    if let Some(drawable) = &drawable {
        println!();
        println!("drawable:    {}", drawable.status);
        let models: usize = drawable.lod.iter().map(|slot| slot.models.len()).sum();
        let geometries: usize = drawable
            .lod
            .iter()
            .flat_map(|slot| slot.models.iter())
            .map(|model| model.geometries.len())
            .sum();
        println!(
            "             {} populated LOD slots, {models} models, {geometries} geometries",
            drawable.lod.len()
        );
        match &drawable.graphics_base {
            lforge_rage9::drawable::GraphicsBase::Unique { base, supports } => {
                println!("graphics:    base {base:#x} from {supports} distinct pointers");
            }
            lforge_rage9::drawable::GraphicsBase::Ambiguous { candidates } => {
                println!("graphics:    {candidates} candidate bases; the base is not established");
            }
            lforge_rage9::drawable::GraphicsBase::Unavailable => {
                println!("graphics:    no base is supported by two distinct pointers");
            }
        }
        if let Some(group) = &drawable.shader_group {
            println!(
                "shaders:     {} of {} slots",
                group.shaders.len(),
                group.count
            );
            for shader in &group.shaders {
                println!(
                    "             at {:#x}: marker {:#010X}, {} texture of {} parameters, {} of {} slots bound",
                    shader.at,
                    shader.marker,
                    shader.texture_parameters,
                    shader.total_parameters,
                    shader.bound_slots,
                    shader.slots
                );
            }
        }
        for issue in &drawable.issues {
            println!("warning: drawable: {issue}");
        }
        println!(
            "bounds:      model union {} (delta {:.6}), header union {}",
            if drawable.model_union.matches {
                "matches"
            } else {
                "differs"
            },
            drawable.model_union.delta,
            match drawable.header_union {
                Some(check) if check.matches => "matches",
                Some(_) => "differs (not a failure)",
                None => "not evaluated",
            }
        );
        println!(
            "materials:   {} bound, {} unbound, {} invalid of {} slots; keys not resolved",
            drawable.materials.bound,
            drawable.materials.unbound,
            drawable.materials.invalid,
            drawable.materials.declared_slots
        );
    }
    if let Some(dictionary) = &dictionary {
        println!();
        let empty = dictionary["empty"].as_bool().unwrap_or(false);
        if empty {
            println!("dictionary:  empty; no hash or value array");
        } else {
            println!(
                "dictionary:  {} hashes of {} capacity, {} records; allocation partition {}",
                dictionary["hash_count"],
                dictionary["hash_capacity"],
                dictionary["value_count"],
                if dictionary["checks"]["partition_ok"].as_bool() == Some(true) {
                    "agrees"
                } else {
                    "does not agree"
                }
            );
        }
        if let Some(record) = dictionary.get("record") {
            println!("             record {}", record["index"]);
            println!(
                "             {} × {}, format {}, {} mip levels",
                record["width"], record["height"], record["format_id"], record["mip_levels"]
            );
            println!(
                "             name {} {}",
                record["name"]["variant"].as_str().unwrap_or("-"),
                record["name"]["check"].as_str().unwrap_or("-")
            );
        } else if let Some(items) = dictionary["records"]["items"].as_array() {
            for record in items {
                println!(
                    "             {:<4} at {} {} × {} format {:<3} {} mip  name {}",
                    record["index"],
                    record["offset"].as_str().unwrap_or("-"),
                    record["width"],
                    record["height"],
                    record["format_id"],
                    record["mip_levels"],
                    record["name"]["check"].as_str().unwrap_or("-"),
                );
            }
        }
    }
    Ok(())
}

/// Piping into `head` closes stdout early; that is not a failure.
pub(crate) fn ignore_broken_pipe(err: io::Error) -> io::Result<()> {
    if err.kind() == io::ErrorKind::BrokenPipe {
        Ok(())
    } else {
        Err(err)
    }
}
