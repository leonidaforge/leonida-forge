//! `lforge debug archive`: native table-of-contents, resource and parser
//! diagnostics.
//!
//! Every command here reports implementation detail that a public archive
//! operation must not expose: raw offsets, internal row indices, resource page
//! structures, native metadata flags, and parser and authentication
//! diagnostics. None of them is a general archive operation;
//! `lforge archive info|ls|search|inspect|extract` are.
//!
//! The table of contents is the only source of entries. Nothing here scans a
//! data area to guess what an archive holds. `archive inspect` owns the
//! documented raw, sampling, block and verification options; the diagnostic
//! report keeps them only as hidden compatibility switches for its own schema.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use clap::Subcommand;
use lforge_rage9::resource::Segment;
use serde_json::{Value, json};

use crate::native::{self, Alternates};

#[derive(Subcommand)]
pub enum Command {
    /// Show the pages and checks of one native resource row
    Resource {
        file: PathBuf,
        /// The payload offset of the resource row, or of one of its chunks
        #[arg(
            value_parser = lforge_binary::parse_offset,
            required_unless_present = "row",
            conflicts_with = "row"
        )]
        id: Option<u64>,
        /// The native row index of the resource
        #[arg(long, conflicts_with = "id")]
        row: Option<u32>,
        /// The executable to recognize the metadata key provider in. Required
        /// only for encrypted metadata
        #[arg(long = "exe", value_name = "PATH")]
        executable: Option<PathBuf>,
        /// Walk the drawable structure of the decoded segments
        #[arg(long)]
        drawable: bool,
        /// Read the decoded segments as a texture dictionary
        #[arg(long)]
        dictionary: bool,
        /// With `--dictionary`, show one record in full
        #[arg(long, requires = "dictionary")]
        record: Option<u32>,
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
        #[arg(long, hide = true)]
        raw: bool,
        /// The executable to recognize the metadata key provider in. Required
        /// only for encrypted metadata
        #[arg(long = "exe", value_name = "PATH")]
        executable: Option<PathBuf>,
        /// Records and entries included in the diagnostic report
        #[arg(long, hide = true, default_value_t = crate::inspect::DEFAULT_SAMPLE)]
        sample: usize,
        /// Read every block's storage class instead of the first sample
        #[arg(long, hide = true)]
        blocks: bool,
        /// List every block's storage class and no records, so a large
        /// document can be examined block by block
        #[arg(long = "block-table", requires = "metadata_output")]
        block_table: bool,
        /// Decode every decodable block and report what fails
        #[arg(long, hide = true)]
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
        Command::Resource {
            file,
            id,
            row,
            executable,
            drawable,
            dictionary,
            record,
            json,
        } => resource(
            &file,
            id,
            row,
            executable.as_deref(),
            drawable,
            dictionary,
            record,
            json,
        ),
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

/// The stable identifier of an entry or page: its archive offset.
fn id(offset: u64) -> String {
    format!("0x{offset:010X}")
}

/// The largest table-of-contents area one archive access reads.
const MAX_METADATA: u64 = 256 * 1024 * 1024;

/// Bytes read from one resource row.
const MAX_RECONSTRUCT_BYTES: u64 = 64 * 1024 * 1024;

/// The native row a requested payload offset names. A resource is first looked
/// for by the offset its location record declares; a chunk offset selects the
/// row that stores that chunk.
fn find_resource(
    metadata: &lforge_rage9::rpf::metadata::Metadata,
    id: u64,
) -> Option<lforge_rage9::rpf::metadata::Entry> {
    let mut chunk_match = None;
    for entry in metadata.entries() {
        let Ok(Some(location)) = &entry.location else {
            continue;
        };
        if location.payload_offset == id {
            return Some(entry);
        }
        let Ok(Some(table)) = &entry.chunks else {
            continue;
        };
        let prefix = table.stored_prefix(location.stored_len).unwrap_or(0);
        let mut at = location.payload_offset.saturating_add(prefix);
        for chunk in &table.chunks {
            if at == id {
                chunk_match.get_or_insert(entry.clone());
                break;
            }
            at = at.saturating_add(u64::from(chunk.stored_len));
        }
    }
    chunk_match
}

/// Reads the decoded payload of one row through the shared access strategies.
fn read_row(
    path: &Path,
    opened: &native::Opened,
    entry: &lforge_rage9::rpf::metadata::Entry,
) -> Result<Vec<u8>, String> {
    let alternates = Alternates::resolve(path, &opened.metadata);
    let mut payload = match entry.payload(&opened.source, alternates.sources()) {
        Ok(payload) => payload,
        Err(err) => match (&opened.stream, &entry.payload_transform) {
            (Some(stream), Ok(true)) => {
                native::transformed_payload(entry, &opened.source, &alternates, stream)?
            }
            _ => return Err(format!("row {} cannot be read: {err}", entry.row)),
        },
    };
    let cancel = AtomicBool::new(false);
    let mut buffer = vec![0u8; crate::output::BUFFER];
    let mut bytes = Vec::new();
    loop {
        match payload.read_cancellable(&mut buffer, &cancel) {
            Ok(0) => break,
            Ok(read) => {
                bytes.extend_from_slice(&buffer[..read]);
                if bytes.len() as u64 > MAX_RECONSTRUCT_BYTES {
                    return Err(format!(
                        "row {} decodes to more than the {MAX_RECONSTRUCT_BYTES} byte limit",
                        entry.row
                    ));
                }
            }
            Err(err) => return Err(format!("row {} cannot be decoded: {err}", entry.row)),
        }
    }
    Ok(bytes)
}

/// Walks the drawable structure of decoded resource segments.
fn inspect_drawable(
    system: &[u8],
    graphics: &[u8],
) -> Result<lforge_rage9::drawable::Report, String> {
    lforge_rage9::drawable::inspect(system, graphics)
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

fn resource_json(
    entry: &lforge_rage9::rpf::metadata::Entry,
    table: &lforge_rage9::rpf::metadata::ChunkTable,
    split: lforge_rage9::rpf::resource::PageSplit,
    map: lforge_rage9::resource::PageMap,
) -> Value {
    let location = entry
        .location
        .as_ref()
        .ok()
        .and_then(|location| location.as_ref());
    let payload_offset = location.map_or(0, |location| location.payload_offset);
    let stored_len = location.map_or(0, |location| location.stored_len);
    let lengths: Vec<u64> = table
        .chunks
        .iter()
        .map(|chunk| u64::from(chunk.logical_len))
        .collect();
    let mut groups = lforge_rage9::resource::group_pages(&lengths);
    let declared = usize::from(map.system_pages) + usize::from(map.graphics_pages);
    // A page of exactly the split length is indistinguishable from the start
    // of a split page; the map decides between the two readings.
    if groups.len() != declared && lengths.len() == declared {
        groups = lengths.iter().map(|&len| (1, len)).collect();
    }
    let prefix = table.stored_prefix(stored_len).unwrap_or(0);
    let mut pages = Vec::new();
    let mut chunk = 0usize;
    let mut stored = payload_offset.saturating_add(prefix);
    for (index, (streams, len)) in groups.iter().enumerate() {
        let segment = if index < usize::from(map.system_pages) {
            Segment::System
        } else {
            Segment::Graphics
        };
        pages.push(json!({
            "index": index,
            "segment": segment.name(),
            "offset": stored,
            "size": len,
            "streams": streams,
        }));
        for _ in 0..*streams {
            stored = stored.saturating_add(u64::from(table.chunks[chunk].stored_len));
            chunk += 1;
        }
    }
    json!({
        "row": entry.row,
        "status": "complete",
        "system_size": split.system_len,
        "graphics_size": split.graphics_len,
        "page_map": {
            "offset": map.offset,
            "system_pages": map.system_pages,
            "graphics_pages": map.graphics_pages,
        },
        "encoding": table.encoding,
        "chunks": table.chunks.len(),
        "pages": pages,
        "issues": [],
    })
}

#[allow(clippy::too_many_arguments)]
fn resource(
    path: &Path,
    id_value: Option<u64>,
    row: Option<u32>,
    executable: Option<&Path>,
    drawable: bool,
    dictionary: bool,
    record: Option<u32>,
    json: bool,
) -> Result<(), String> {
    let opened = native::open_metadata(path, MAX_METADATA, executable)?;
    let entry = if let Some(row) = row {
        opened
            .metadata
            .entry(row)
            .map_err(|err| format!("row {row}: {err}"))?
    } else {
        let id_value = id_value.expect("clap requires an id when no row is given");
        find_resource(&opened.metadata, id_value)
            .ok_or_else(|| format!("no native row has a payload at {}", id(id_value)))?
    };
    let row = entry.row;
    let table = opened
        .metadata
        .chunk_table(row)
        .map_err(|err| format!("row {row}: {err}"))?
        .ok_or_else(|| format!("row {row} has no chunk table, so it is not a resource"))?;
    let bytes = read_row(path, &opened, &entry)?;
    let split = lforge_rage9::rpf::resource::page_split(
        &mut Cursor::new(bytes.as_slice()),
        bytes.len() as u64,
        &table,
        lforge_rage9::rpf::RESOURCE_SYSTEM_LIMIT,
    )
    .map_err(|err| format!("row {row} does not split into resource pages: {err}"))?;
    let system_len = usize::try_from(split.system_len)
        .map_err(|_| format!("row {row} declares a system segment this build cannot address"))?;
    if system_len > bytes.len() {
        return Err(format!(
            "row {row} decoded to {} bytes, shorter than the {system_len} byte system segment",
            bytes.len()
        ));
    }
    let (system, graphics) = bytes.split_at(system_len);
    let map_offset = lforge_rage9::resource::page_map_offset(system)
        .ok_or_else(|| format!("row {row} has no page-map pointer in its system segment"))?;
    let map = lforge_rage9::resource::PageMap::parse(
        map_offset,
        &system[usize::try_from(map_offset).map_err(|_| {
            format!("row {row} declares a page-map offset this build cannot address")
        })?..],
    )
    .map_err(|err| {
        format!(
            "row {row}: the page map at {map_offset:#x}: {}",
            err.describe()
        )
    })?;
    let drawable = if drawable {
        Some(inspect_drawable(system, graphics)?)
    } else {
        None
    };
    let dictionary = if dictionary {
        Some(
            lforge_core::dictionary::report(
                system,
                graphics.len() as u64,
                record,
                lforge_core::dictionary::DEFAULT_RECORD_SAMPLE,
            )
            .map_err(|err| format!("the resource is not a texture dictionary: {err}"))?,
        )
    } else {
        None
    };
    let payload_offset = entry
        .location
        .as_ref()
        .ok()
        .and_then(|location| location.as_ref())
        .map_or(0, |location| location.payload_offset);
    let mut report = resource_json(&entry, &table, split, map);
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
        let mut value = json!({ "id": id(payload_offset), "offset": payload_offset });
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

    println!("resource:    {}", id(payload_offset));
    println!("row:         {row}");
    println!("status:      complete");
    println!("system:      {} bytes", split.system_len);
    println!("graphics:    {} bytes", split.graphics_len);
    println!(
        "page map:    at {:#x}, declares {} system and {} graphics pages",
        map.offset, map.system_pages, map.graphics_pages
    );
    println!();
    println!(
        "{:<8} {:<9} {:>12} {:>12} {:>7}",
        "page", "segment", "offset", "size", "streams"
    );
    if let Some(pages) = report["pages"].as_array() {
        for page in pages {
            println!(
                "{:<8} {:<9} {:>12} {:>12} {:>7}",
                page["index"].as_u64().unwrap_or(0),
                page["segment"].as_str().unwrap_or("-"),
                id(page["offset"].as_u64().unwrap_or(0)),
                page["size"].as_u64().unwrap_or(0),
                page["streams"].as_u64().unwrap_or(0)
            );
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
