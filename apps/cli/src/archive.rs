//! `lforge archive`: the public archive command group.
//!
//! Every subcommand reads the archive's own table of contents, owned by the
//! group's optional `--exe` argument. An unencrypted table is decoded directly;
//! a processed table is authenticated with the executable that produced it.
//! The commands differ only in what they do with the entries they find.
//!
//! Canonical paths are the entry identities everywhere: in listings, in search
//! results, in diagnostics, and as the address every other command accepts.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use clap::{Args, Subcommand};
use lforge_core::access::{self, Archive, ArchiveEntry, Authentication, NestedLimits};
use lforge_core::resource::{self, ResourcePath};
use serde_json::{Value, json};

use crate::CliError;
use crate::context::Context;
use crate::output::{self, Target};

/// The schema of an `archive info` document.
const INFO_SCHEMA: &str = "leonida-forge.archive-info/3";
/// The schema of an `archive ls` document. Version 4 separates traversal
/// completeness from output completeness.
const LIST_SCHEMA: &str = "leonida-forge.archive-list/4";
/// The schema of an `archive search` document. Version 4 separates traversal
/// completeness from output completeness.
const SEARCH_SCHEMA: &str = "leonida-forge.archive-search/4";
/// The schema of an `archive inspect` document. Version 4 adds `outcome`.
const INSPECT_SCHEMA: &str = "leonida-forge.archive-inspect/4";
/// The schema of an `archive extract` report.
const EXTRACT_SCHEMA: &str = "leonida-forge.archive-extract/3";

/// The largest payload one inspection decodes.
const MAX_INSPECT: u64 = 512 * 1024 * 1024;

/// The options the whole archive group shares.
///
/// The executable belongs to the group, not to an individual subcommand, so
/// every archive operation is configured the same way.
#[derive(Args)]
pub struct GroupOptions {
    /// A local GTA VI executable. A processed table of contents requires it.
    #[arg(long, global = true, value_name = "PATH")]
    pub exe: Option<PathBuf>,
    /// The directory in which a bare archive file name in a canonical path is
    /// found
    #[arg(long, global = true, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// A name table or LUT used to resolve entry names. Repeatable
    #[arg(long = "name-file", global = true, value_name = "FILE")]
    pub name_files: Vec<PathBuf>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Show an archive's format, size and authentication, or one entry's metadata
    Info {
        /// An archive file, or a canonical entry path
        path: String,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// List entries, a folder inside an archive, or nested archives
    Ls {
        /// An archive file, or a canonical folder path inside one
        path: String,
        /// Enter archives stored in the selection and list their entries too
        #[arg(long)]
        recursive: bool,
        /// The deepest archive level a recursive listing enters. Omit to enter
        /// every nested archive
        #[arg(long)]
        depth: Option<usize>,
        /// The first entry to show
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// The most entries to show
        #[arg(long)]
        limit: Option<usize>,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Search entries by name, path, hash, type, extension or readability
    Search {
        /// An .rpf file, or a directory searched recursively for .rpf files
        #[arg(value_name = "PATH")]
        target: PathBuf,
        /// A case-insensitive substring of an entry name
        #[arg(long)]
        name: Option<String>,
        /// A case-insensitive substring of a canonical path
        #[arg(long)]
        path: Option<String>,
        /// A stored hash64 (16 hexadecimal digits) or key32 (8 digits)
        #[arg(long, value_parser = crate::rows::parse_hash)]
        hash: Option<lforge_rage9::rpf::names::Key>,
        /// An RPF9 type id
        #[arg(long = "type", value_name = "TYPE")]
        type_id: Option<u8>,
        /// A confirmed extension, without the dot
        #[arg(long)]
        extension: Option<String>,
        /// Whether the payload is readable: true or false
        #[arg(long, value_name = "BOOL", value_parser = clap::value_parser!(bool))]
        readable: Option<bool>,
        /// A case-insensitive substring of an archive's canonical path
        #[arg(long)]
        archive: Option<String>,
        /// Enter archives stored inside an archive and search their entries too
        #[arg(long)]
        recursive: bool,
        /// The deepest archive level a recursive search enters. Omit to enter
        /// every nested archive
        #[arg(long)]
        depth: Option<usize>,
        /// The first match to show
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// The most matches to show
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect the decoded contents of one entry, without extracting it
    Inspect {
        /// A canonical entry path, or a folder path inside an archive
        path: String,
        /// Inspect the bytes as stored instead of the decoded payload
        #[arg(long)]
        raw: bool,
        /// Records and entries included in the report
        #[arg(long, default_value_t = lforge_core::inspect::DEFAULT_SAMPLE)]
        sample: usize,
        /// Read every block's storage class instead of the first sample
        #[arg(long)]
        blocks: bool,
        /// Decode every decodable block and report what failed
        #[arg(long)]
        verify: bool,
        /// Inspect the selection's entries, entering archives stored in it
        #[arg(long)]
        recursive: bool,
        /// The deepest archive level a recursive inspection enters. Omit to
        /// enter every nested archive
        #[arg(long)]
        depth: Option<usize>,
        /// The most entries a recursive inspection reports; 0 reports every one
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Print as JSON
        #[arg(long)]
        json: bool,
    },
    /// Extract one entry, a folder subtree, or every entry of an archive
    Extract {
        /// The canonical paths to extract
        #[arg(required = true)]
        paths: Vec<String>,
        /// The directory the files are written into
        #[arg(long)]
        output: PathBuf,
        /// Enter archives stored in the selection and extract their entries too
        #[arg(long)]
        recursive: bool,
        /// The deepest archive level a recursive extraction enters. Omit to
        /// enter every nested archive
        #[arg(long)]
        depth: Option<usize>,
        /// Replace an existing file instead of refusing to write it
        #[arg(long)]
        overwrite: bool,
        /// Write the stored bytes instead of the decoded payload
        #[arg(long)]
        raw: bool,
        /// Print the machine-readable report
        #[arg(long)]
        json: bool,
    },
}

pub fn run(options: GroupOptions, command: Command) -> Result<(), CliError> {
    let context = Context::new(options.exe.as_deref(), options.root.as_deref())?;
    let names = &options.name_files;
    match command {
        Command::Info { path, json } => info(&context, names, &path, json),
        Command::Ls {
            path,
            recursive,
            depth,
            offset,
            limit,
            json,
        } => ls(
            &context, names, &path, recursive, depth, offset, limit, json,
        ),
        Command::Search {
            target,
            name,
            path,
            hash,
            type_id,
            extension,
            readable,
            archive,
            recursive,
            depth,
            offset,
            limit,
            json,
        } => search(
            &context,
            names,
            &target,
            &Filters {
                name,
                path,
                hash,
                type_id,
                extension,
                readable,
                archive,
            },
            recursive,
            depth,
            offset,
            limit,
            json,
        ),
        Command::Inspect {
            path,
            raw,
            sample,
            blocks,
            verify,
            recursive,
            depth,
            limit,
            json,
        } => inspect(
            &context, names, &path, raw, sample, blocks, verify, recursive, depth, limit, json,
        ),
        Command::Extract {
            paths,
            output,
            recursive,
            depth,
            overwrite,
            raw,
            json,
        } => extract(
            &context, names, &paths, &output, recursive, depth, overwrite, raw, json,
        ),
    }
}

/// The access block every document carries. It states which table of contents
/// was read and whether its processing was authenticated.
fn access_json(archive: &Archive) -> Value {
    let authentication = archive.authentication();
    json!({
        "mode": "native",
        "access": "Native TOC",
        "authenticated": matches!(authentication, Authentication::Authenticated(_)),
        "authentication": crate::rows::authentication_json(authentication),
    })
}

/// One entry. The canonical path is the identity; the row index is diagnostic
/// metadata only.
fn entry_json(path: &ResourcePath, entry: &ArchiveEntry) -> Value {
    let mut value = json!({
        "path": path.display(),
        "identity": path.identity(),
        "name": entry.id.name,
        "hash": entry.key.map(|key| key.canonical()),
        "type_id": entry.type_id,
        "extension": entry.extension,
        "size": {
            "logical": entry.logical_size,
            "stored": entry.stored_size,
        },
        "readable": entry.readable(),
        "readability": entry.readability.state,
        "row": entry.row,
    });
    if let Some(reason) = &entry.readability.reason {
        value["readability_reason"] = json!(reason);
    }
    if let Some(limitation) = access::entry_limitation(entry) {
        value["limitation"] = json!(limitation);
    }
    value
}

fn info(context: &Context, names: &[PathBuf], text: &str, json: bool) -> Result<(), CliError> {
    let (_, components) = resource::split_canonical(text)
        .ok_or_else(|| CliError::failure(format!("'{text}' is not a canonical path")))?;
    if components.is_empty() {
        let archive = context.open_named(text)?;
        return archive_info(&archive, json);
    }
    let resolved = context.resolve(text, names).map_err(unresolved_error)?;
    let Some(entry) = resolved.entry.as_ref() else {
        return archive_info(&resolved.archive, json);
    };
    let path = resolved.archive.entry_path(entry);
    if json {
        let document = json!({
            "schema": INFO_SCHEMA,
            "access": access_json(&resolved.archive),
            "entry": entry_json(&path, entry),
        });
        print_json(&document)?;
        return Ok(());
    }
    println!("path:         {}", path.display());
    println!("identity:     {}", path.identity());
    println!("name:         {}", entry.id.name.as_deref().unwrap_or("-"));
    println!(
        "type:         {}",
        entry
            .type_id
            .map(|type_id| type_id.to_string())
            .unwrap_or_else(|| "-".to_string())
    );
    println!(
        "extension:    {}",
        entry.extension.as_deref().unwrap_or("-")
    );
    println!("logical size: {}", size_text(entry.logical_size));
    println!("stored size:  {}", size_text(entry.stored_size));
    println!(
        "readable:     {}",
        entry
            .readable()
            .map(|readable| readable.to_string())
            .unwrap_or_else(|| format!("not attempted ({})", entry.readability.state))
    );
    for limitation in path.limitations() {
        println!("limitation:   {limitation}");
    }
    Ok(())
}

fn archive_info(archive: &Archive, json: bool) -> Result<(), CliError> {
    let path = archive.path.archive_display();
    let size = archive.source().len();
    let entries = archive.native().metadata.rows() as usize;
    if json {
        let document = json!({
            "schema": INFO_SCHEMA,
            "archive": path,
            "format": "RPF9",
            "size": size,
            "access": access_json(archive),
            "entries": entries,
        });
        print_json(&document)?;
        return Ok(());
    }
    println!("archive:      {path}");
    println!("format:       RPF9");
    println!("size:         {size} bytes");
    println!("access:       Native TOC");
    println!("authentication: {}", archive.authentication().status());
    println!("entries:      {entries}");
    Ok(())
}

fn size_text(size: Option<u64>) -> String {
    size.map(|size| size.to_string())
        .unwrap_or_else(|| "-".to_string())
}

/// One row of a listing or search: the entry, its canonical path, and how deep
/// in the archive chain it was found.
struct Row {
    path: ResourcePath,
    entry: ArchiveEntry,
    depth: usize,
    archive: String,
}

/// A traversal's side effects: entries that could not be entered, and whether
/// a budget stopped it.
#[derive(Default)]
struct Traversal {
    rows: Vec<Row>,
    skipped: Vec<String>,
    opened: usize,
    truncated: bool,
}

#[allow(clippy::too_many_arguments)]
fn ls(
    context: &Context,
    names: &[PathBuf],
    text: &str,
    recursive: bool,
    depth: Option<usize>,
    offset: usize,
    limit: Option<usize>,
    json: bool,
) -> Result<(), CliError> {
    let selection = context.select(text, names).map_err(unresolved_error)?;
    let mut archive = selection.archive;
    let mut entries = selection.entries;
    let mut base = if let Some(prefix) = &selection.prefix {
        format!("{}!{prefix}", archive.path.archive_display())
    } else {
        archive.path.archive_display()
    };
    // A path that names an archive selects what is inside it, not the entry
    // that stores it.
    if selection.single && entries.first().is_some_and(ArchiveEntry::is_archive_type) {
        let entry = entries.first().expect("one entry").clone();
        let (child, _) = context.open_child(&archive, &entry, NestedLimits::default())?;
        base = child.path.archive_display();
        archive = child;
        let tables = context.tables(archive.origin(), names)?;
        entries = archive.entries(&tables);
    }
    let mut traversal = Traversal::default();
    let mut limits = NestedLimits::default();
    descend(
        context,
        names,
        &archive,
        entries,
        if recursive {
            depth.unwrap_or(usize::MAX)
        } else {
            0
        },
        &mut limits,
        &mut traversal,
    );
    let total = traversal.rows.len();
    let offset = offset.min(total);
    let limit = limit.unwrap_or(total);
    let shown: Vec<&Row> = traversal.rows[offset..].iter().take(limit).collect();
    let output_complete = offset + shown.len() == total;
    let traversal_complete = !traversal.truncated && traversal.skipped.is_empty();
    if json {
        let entries: Vec<Value> = shown
            .iter()
            .map(|row| {
                let mut value = entry_json(&row.path, &row.entry);
                value["archive"] = json!(row.archive);
                value["depth"] = json!(row.depth);
                value
            })
            .collect();
        let document = json!({
            "schema": LIST_SCHEMA,
            "archive": base,
            "access": access_json(&archive),
            "total": total,
            "offset": offset,
            "limit": limit,
            "returned": entries.len(),
            "traversal_complete": traversal_complete,
            "traversal_limit_reached": traversal.truncated,
            "output_complete": output_complete,
            "nested_archives": traversal.opened,
            "skipped": traversal.skipped,
            "entries": entries,
        });
        print_json(&document)?;
        return Ok(());
    }
    println!("archive:  {base}");
    println!("access:   Native TOC");
    println!();
    for row in &shown {
        let extension = row.entry.extension.as_deref().unwrap_or("-");
        println!(
            "{:<9} {:<6} {:>12}  {}",
            row.entry
                .type_id
                .map_or("".to_string(), |id| id.to_string()),
            extension,
            size_text(row.entry.logical_size),
            row.path.display()
        );
    }
    println!();
    println!("showing {} of {} entries", shown.len(), total);
    print_traversal_state(
        traversal_complete,
        traversal.truncated,
        traversal.opened,
        &traversal.skipped,
        true,
    );
    for skipped in &traversal.skipped {
        println!("skipped: {skipped}");
    }
    Ok(())
}

/// Prints whether the traversal itself completed, separately from how many
/// rows the output shows. A skipped branch is incomplete traversal: the
/// recursion was asked for every entry below the archive and could not read
/// one. A bound that stopped the traversal is named as such. `nested` selects
/// the noun for `opened`: `archive ls` counts nested archives, while
/// `archive search` counts every opened archive, roots included.
fn print_traversal_state(
    complete: bool,
    limit_reached: bool,
    opened: usize,
    skipped: &[String],
    nested: bool,
) {
    if limit_reached {
        println!("traversal:   incomplete (a traversal limit was reached)");
    } else if !skipped.is_empty() {
        println!(
            "traversal:   incomplete ({} branches skipped)",
            skipped.len()
        );
    } else {
        println!(
            "traversal:   complete ({} opened)",
            opened_archives(opened, nested)
        );
    }
    debug_assert_eq!(complete, !limit_reached && skipped.is_empty());
}

/// The count and noun for opened archives, with the singular used for one.
fn opened_archives(count: usize, nested: bool) -> String {
    let noun = if nested { "nested archive" } else { "archive" };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

/// An archive on the traversal stack: the caller's root or an opened child.
enum WalkArchive<'a> {
    Root(&'a Archive),
    Child(Box<Archive>),
}

impl WalkArchive<'_> {
    fn get(&self) -> &Archive {
        match self {
            Self::Root(archive) => archive,
            Self::Child(archive) => archive,
        }
    }
}

struct DescendFrame<'a> {
    archive: WalkArchive<'a>,
    entries: Vec<ArchiveEntry>,
    next: usize,
    depth: usize,
    depth_left: usize,
}

/// Appends `entries` to `traversal`, then enters the archives among them when
/// `depth_left` allows it. The explicit stack keeps a deep tree from growing
/// the call stack, and an archive that cannot be entered never changes the
/// access mode of another.
#[allow(clippy::too_many_arguments)]
fn descend(
    context: &Context,
    names: &[PathBuf],
    archive: &Archive,
    entries: Vec<ArchiveEntry>,
    depth_left: usize,
    limits: &mut NestedLimits,
    traversal: &mut Traversal,
) {
    let mut stack = vec![DescendFrame {
        archive: WalkArchive::Root(archive),
        entries,
        next: 0,
        depth: 0,
        depth_left,
    }];
    while let Some(frame) = stack.last_mut() {
        let Some(entry) = frame.entries.get(frame.next).cloned() else {
            stack.pop();
            continue;
        };
        frame.next += 1;
        let archive = frame.archive.get();
        let path = archive.entry_path(&entry);
        let depth = frame.depth;
        let enterable = frame.depth_left > 0 && entry.is_archive_type();
        traversal.rows.push(Row {
            path: path.clone(),
            entry: entry.clone(),
            depth,
            archive: archive.path.archive_display(),
        });
        if !enterable {
            continue;
        }
        match context.open_child(archive, &entry, *limits) {
            Ok((child, spent)) => {
                limits.spooled = limits.spooled.saturating_add(spent);
                traversal.opened += 1;
                let child_entries = match context.tables(child.origin(), names) {
                    Ok(tables) => child.entries(&tables),
                    Err(reason) => {
                        traversal
                            .skipped
                            .push(format!("{}: {reason}", child.path.archive_display()));
                        continue;
                    }
                };
                let depth_left = frame.depth_left - 1;
                stack.push(DescendFrame {
                    archive: WalkArchive::Child(Box::new(child)),
                    entries: child_entries,
                    next: 0,
                    depth: depth + 1,
                    depth_left,
                });
            }
            Err(reason) => traversal
                .skipped
                .push(format!("{}: {reason}", path.display())),
        }
    }
}

/// The filters `archive search` applies. Every one of them must match.
struct Filters {
    name: Option<String>,
    path: Option<String>,
    hash: Option<lforge_rage9::rpf::names::Key>,
    type_id: Option<u8>,
    extension: Option<String>,
    readable: Option<bool>,
    archive: Option<String>,
}

impl Filters {
    fn matches(&self, row: &Row) -> bool {
        if let Some(name) = &self.name {
            let needle = name.to_ascii_lowercase();
            let entry = &row.entry;
            let named = entry
                .id
                .name
                .as_deref()
                .is_some_and(|name| name.to_ascii_lowercase().contains(&needle))
                || entry.id.file_label().to_ascii_lowercase().contains(&needle);
            if !named {
                return false;
            }
        }
        if let Some(path) = &self.path
            && !row
                .path
                .display()
                .to_ascii_lowercase()
                .contains(&path.to_ascii_lowercase())
        {
            return false;
        }
        if let Some(hash) = self.hash
            && row.entry.key != Some(hash)
        {
            return false;
        }
        if let Some(type_id) = self.type_id
            && row.entry.type_id != Some(type_id)
        {
            return false;
        }
        if let Some(extension) = &self.extension {
            let confirmed = row
                .entry
                .extension
                .as_deref()
                .is_some_and(|confirmed| confirmed.eq_ignore_ascii_case(extension));
            if !confirmed {
                return false;
            }
        }
        if let Some(readable) = self.readable
            && row.entry.readable() != Some(readable)
        {
            return false;
        }
        if let Some(archive) = &self.archive
            && !row
                .archive
                .to_ascii_lowercase()
                .contains(&archive.to_ascii_lowercase())
        {
            return false;
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn search(
    context: &Context,
    names: &[PathBuf],
    target: &std::path::Path,
    filters: &Filters,
    recursive: bool,
    depth: Option<usize>,
    offset: usize,
    limit: usize,
    json: bool,
) -> Result<(), CliError> {
    let cancel = AtomicBool::new(false);
    if !target.exists() {
        return Err(CliError::failure(format!(
            "cannot open {}: no such file or directory",
            target.display()
        )));
    }
    let (archives, walk_truncated) =
        access::collect_archives(target, access::ScanLimits::unlimited(), &cancel)?;
    let mut rows: Vec<Row> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut truncated = walk_truncated;
    let mut opened = 0usize;
    for file in &archives {
        let archive = match context.open(file) {
            Ok(archive) => archive,
            Err(reason) => {
                skipped.push(format!("{}: {reason}", file.display()));
                continue;
            }
        };
        opened += 1;
        let tables = match context.tables(archive.origin(), names) {
            Ok(tables) => tables,
            Err(reason) => {
                skipped.push(format!("{}: {reason}", file.display()));
                continue;
            }
        };
        let entries = archive.entries(&tables);
        let mut traversal = Traversal::default();
        let mut limits = NestedLimits::default();
        descend(
            context,
            names,
            &archive,
            entries,
            if recursive {
                depth.unwrap_or(usize::MAX)
            } else {
                0
            },
            &mut limits,
            &mut traversal,
        );
        opened += traversal.opened;
        truncated |= traversal.truncated;
        skipped.extend(traversal.skipped);
        rows.extend(traversal.rows);
    }
    let matched: Vec<&Row> = rows.iter().filter(|row| filters.matches(row)).collect();
    let total = matched.len();
    let shown: Vec<&&Row> = matched.iter().skip(offset).take(limit).collect();
    let output_complete = offset + shown.len() == total;
    let traversal_complete = !truncated && skipped.is_empty();
    if json {
        let entries: Vec<Value> = shown
            .iter()
            .map(|row| {
                let mut value = entry_json(&row.path, &row.entry);
                value["archive"] = json!(row.archive);
                value["depth"] = json!(row.depth);
                value
            })
            .collect();
        let document = json!({
            "schema": SEARCH_SCHEMA,
            "root": target.display().to_string(),
            "archives": opened,
            "matched": total,
            "offset": offset,
            "limit": limit,
            "returned": entries.len(),
            "traversal_complete": traversal_complete,
            "traversal_limit_reached": truncated,
            "output_complete": output_complete,
            "skipped": skipped,
            "entries": entries,
        });
        print_json(&document)?;
        return Ok(());
    }
    println!(
        "{} of {} matched entries shown ({} matched in {} archives)",
        shown.len(),
        total,
        total,
        opened
    );
    for row in &shown {
        println!(
            "{:<6} {:>12}  {}",
            row.entry.extension.as_deref().unwrap_or("-"),
            size_text(row.entry.logical_size),
            row.path.display()
        );
    }
    print_traversal_state(traversal_complete, truncated, opened, &skipped, false);
    for skipped in &skipped {
        println!("skipped: {skipped}");
    }
    Ok(())
}

/// The command error for a canonical path that named no single entry.
///
/// A path that does not resolve is not a failure of the archive, and a caller
/// that scripts the tool needs to tell the two apart.
fn unresolved_error(err: access::ResolveError) -> CliError {
    match &err {
        access::ResolveError::Missing { .. }
        | access::ResolveError::Ambiguous { .. }
        | access::ResolveError::NotAnArchive { .. } => CliError::unresolved(err.to_string()),
        _ => CliError::failure(err.to_string()),
    }
}

/// The error one entry's read produces.
///
/// A payload whose storage or transform this build recognises but does not
/// decode is unsupported, not a failure; the two exit codes have to stay
/// distinguishable for a caller that decides what to retry.
fn entry_error(entry: &ArchiveEntry, reason: String) -> CliError {
    if entry_is_unsupported(entry) {
        CliError::unsupported(reason)
    } else {
        CliError::failure(reason)
    }
}

/// Whether the entry's state says the content is recognised and not supported.
fn entry_is_unsupported(entry: &ArchiveEntry) -> bool {
    matches!(
        entry.readability.state,
        "unsupported_transform" | "unsupported_compression"
    )
}

/// Temporary storage one inspection decodes into. Reused across the entries of
/// a recursive run, so a run does not create one file per entry.
struct Scratch {
    file: std::fs::File,
}

impl Scratch {
    fn new() -> Result<Self, CliError> {
        let file = tempfile::tempfile()
            .map_err(|err| CliError::failure(format!("cannot create temporary storage: {err}")))?;
        Ok(Self { file })
    }
}

/// What one entry's inspection found.
struct Inspected {
    bytes: u64,
    report: lforge_core::inspect::Report,
}

impl Inspected {
    /// The inspection as a document, without the entry's own fields.
    fn json(&self, representation: &str) -> Value {
        json!({
            "representation": representation,
            "bytes": self.bytes,
            "outcome": self.report.outcome().name(),
            "format": self.report.format.map(|format| format.json()),
            "structure": self.report.structure,
            "failure": self.report.failure.as_ref().map(|failure| json!({
                "stage": failure.stage,
                "message": failure.message,
            })),
        })
    }
}

/// Decodes one entry into `scratch` and inspects it there. The scratch file is
/// truncated first, so a long traversal never grows with the bytes it decodes.
fn inspect_entry(
    archive: &Archive,
    entry: &ArchiveEntry,
    raw: bool,
    sample: usize,
    blocks: bool,
    verify: bool,
    scratch: &mut Scratch,
) -> Result<Inspected, String> {
    use std::io::{Seek, SeekFrom};
    let cancel = AtomicBool::new(false);
    let file = &mut scratch.file;
    file.seek(SeekFrom::Start(0))
        .map_err(|err| err.to_string())?;
    file.set_len(0).map_err(|err| err.to_string())?;
    let written = if raw {
        archive.write_raw(entry, file, Some(MAX_INSPECT), &cancel)?
    } else {
        archive
            .write_entry(entry, file, Some(MAX_INSPECT), &cancel)?
            .bytes
    };
    file.seek(SeekFrom::Start(0))
        .map_err(|err| err.to_string())?;
    let options = lforge_core::inspect::Options {
        sample,
        blocks,
        verify,
        texture: None,
    };
    let report = lforge_core::inspect::inspect(file, written, &options, &cancel)?;
    Ok(Inspected {
        bytes: written,
        report,
    })
}

/// One entry a recursive inspection reached, and what inspecting it found.
struct InspectedRow {
    path: ResourcePath,
    entry: ArchiveEntry,
    depth: usize,
    archive: String,
    result: Result<Inspected, String>,
}

/// The side effects of a recursive inspection: what it inspected, what it could
/// not enter, and whether a budget stopped it.
#[derive(Default)]
struct Inspection {
    rows: Vec<InspectedRow>,
    skipped: Vec<String>,
    opened: usize,
    truncated: bool,
}

impl Inspection {
    fn inspected(&self) -> usize {
        self.rows.iter().filter(|row| row.result.is_ok()).count()
    }
}

struct InspectFrame<'a> {
    archive: WalkArchive<'a>,
    entries: Vec<ArchiveEntry>,
    next: usize,
    depth: usize,
    depth_left: usize,
}

/// Inspects `entries`, then the archives among them while `depth_left` allows.
///
/// One archive that cannot be entered never stops the traversal or changes
/// another archive's access mode, and one entry that cannot be decoded never
/// hides the entries after it. The report budget bounds the work, not the
/// honesty of the report: a stopped traversal says so.
#[allow(clippy::too_many_arguments)]
fn inspect_entries(
    context: &Context,
    names: &[PathBuf],
    archive: &Archive,
    entries: Vec<ArchiveEntry>,
    depth_left: usize,
    limit: usize,
    raw: bool,
    sample: usize,
    blocks: bool,
    verify: bool,
    scratch: &mut Scratch,
    limits: &mut NestedLimits,
    inspection: &mut Inspection,
) {
    let mut stack = vec![InspectFrame {
        archive: WalkArchive::Root(archive),
        entries,
        next: 0,
        depth: 0,
        depth_left,
    }];
    while let Some(frame) = stack.last_mut() {
        if inspection.rows.len() >= limit {
            inspection.truncated = true;
            return;
        }
        let Some(entry) = frame.entries.get(frame.next).cloned() else {
            stack.pop();
            continue;
        };
        frame.next += 1;
        let archive = frame.archive.get();
        let path = archive.entry_path(&entry);
        let depth = frame.depth;
        let result = inspect_entry(archive, &entry, raw, sample, blocks, verify, scratch);
        inspection.rows.push(InspectedRow {
            path: path.clone(),
            entry: entry.clone(),
            depth,
            archive: archive.path.archive_display(),
            result,
        });
        if frame.depth_left == 0 || !entry.is_archive_type() {
            continue;
        }
        match context.open_child(archive, &entry, *limits) {
            Ok((child, spent)) => {
                limits.spooled = limits.spooled.saturating_add(spent);
                inspection.opened += 1;
                let child_entries = match context.tables(child.origin(), names) {
                    Ok(tables) => child.entries(&tables),
                    Err(reason) => {
                        inspection
                            .skipped
                            .push(format!("{}: {reason}", child.path.archive_display()));
                        continue;
                    }
                };
                let depth_left = frame.depth_left - 1;
                stack.push(InspectFrame {
                    archive: WalkArchive::Child(Box::new(child)),
                    entries: child_entries,
                    next: 0,
                    depth: depth + 1,
                    depth_left,
                });
            }
            Err(reason) => inspection
                .skipped
                .push(format!("{}: {reason}", path.display())),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn inspect(
    context: &Context,
    names: &[PathBuf],
    text: &str,
    raw: bool,
    sample: usize,
    blocks: bool,
    verify: bool,
    recursive: bool,
    depth: Option<usize>,
    limit: usize,
    json: bool,
) -> Result<(), CliError> {
    let selection = context.select(text, names).map_err(unresolved_error)?;
    let archive = selection.archive;
    let mut scratch = Scratch::new()?;
    let representation = if raw { "stored" } else { "decoded" };
    if !recursive {
        if !selection.single || selection.entries.len() != 1 {
            return Err(CliError::failure(format!(
                "'{text}' selects {} entries; inspect one canonical entry path, or pass --recursive",
                selection.entries.len()
            )));
        }
        let entry = &selection.entries[0];
        let path = archive.entry_path(entry);
        let inspected = inspect_entry(&archive, entry, raw, sample, blocks, verify, &mut scratch)
            .map_err(|reason| entry_error(entry, reason))?;
        if json {
            let mut document = inspected.json(representation);
            document["schema"] = json!(INSPECT_SCHEMA);
            document["access"] = access_json(&archive);
            document["entry"] = entry_json(&path, entry);
            document["recursive"] = json!(false);
            print_json(&document)?;
            return Ok(());
        }
        print_inspection_text(&path, entry, representation, &inspected);
        return Ok(());
    }
    let limit = if limit == 0 { usize::MAX } else { limit };
    let mut inspection = Inspection::default();
    let mut limits = NestedLimits::default();
    inspect_entries(
        context,
        names,
        &archive,
        selection.entries,
        depth.unwrap_or(usize::MAX),
        limit,
        raw,
        sample,
        blocks,
        verify,
        &mut scratch,
        &mut limits,
        &mut inspection,
    );
    let total = inspection.rows.len();
    if json {
        let entries: Vec<Value> = inspection
            .rows
            .iter()
            .map(|row| {
                let mut value = entry_json(&row.path, &row.entry);
                value["archive"] = json!(row.archive);
                value["depth"] = json!(row.depth);
                value["inspection"] = match &row.result {
                    Ok(inspected) => inspected.json(representation),
                    Err(reason) => json!({
                        "representation": representation,
                        "error": reason,
                    }),
                };
                value
            })
            .collect();
        let document = json!({
            "schema": INSPECT_SCHEMA,
            "archive": archive.path.archive_display(),
            "access": access_json(&archive),
            "recursive": true,
            "returned": entries.len(),
            "inspected": inspection.inspected(),
            "failed": total - inspection.inspected(),
            "truncated": inspection.truncated,
            "nested_archives": inspection.opened,
            "skipped": inspection.skipped,
            "entries": entries,
        });
        print_json(&document)?;
        return finish_inspection(&inspection);
    }
    println!("archive:  {}", archive.path.archive_display());
    println!("access:   Native TOC");
    println!();
    for row in &inspection.rows {
        match &row.result {
            Ok(inspected) => {
                let format = inspected
                    .report
                    .format
                    .map(|format| format!("{} ({})", format.name, format.support))
                    .unwrap_or_else(|| "unrecognised".to_string());
                println!(
                    "{:>10}  {:<26}  {}",
                    inspected.bytes,
                    format,
                    row.path.display()
                );
            }
            Err(_) => println!("{:>10}  {:<26}  {}", "-", "failed", row.path.display()),
        }
        if let Err(reason) = &row.result {
            println!("          {reason}");
        }
    }
    println!();
    println!(
        "inspected {} entries ({} failed)",
        inspection.inspected(),
        total - inspection.inspected()
    );
    if inspection.truncated {
        println!("stopped: the entry budget was reached; pass --limit 0 for every entry");
    }
    for skipped in &inspection.skipped {
        println!("skipped: {skipped}");
    }
    finish_inspection(&inspection)
}

/// The exit status a recursive inspection reports: a run that inspected
/// nothing but reported failures failed, and a run that inspected some entries
/// and failed others is partial. A run whose every failure is a content this
/// build recognises but does not decode is unsupported instead.
fn finish_inspection(inspection: &Inspection) -> Result<(), CliError> {
    let inspected = inspection.inspected();
    let failed = inspection.rows.len() - inspected;
    if failed == 0 {
        return Ok(());
    }
    let reason = inspection
        .rows
        .iter()
        .find_map(|row| row.result.as_ref().err().cloned())
        .unwrap_or_else(|| "the entry could not be inspected".to_string());
    let unsupported = inspection
        .rows
        .iter()
        .filter(|row| row.result.is_err() && entry_is_unsupported(&row.entry))
        .count();
    if inspected == 0 {
        if unsupported == failed {
            return Err(CliError::unsupported(format!(
                "no entry could be inspected; {failed} hold a content this build does not decode: {reason}"
            )));
        }
        return Err(CliError::failure(format!(
            "no entry could be inspected ({failed} failed): {reason}"
        )));
    }
    Err(CliError::partial(format!(
        "{inspected} entries inspected, {failed} failed: {reason}"
    )))
}

fn print_inspection_text(
    path: &ResourcePath,
    entry: &ArchiveEntry,
    representation: &str,
    inspected: &Inspected,
) {
    println!("path:           {}", path.display());
    println!(
        "name:           {}",
        entry.id.name.as_deref().unwrap_or("-")
    );
    println!(
        "extension:      {}",
        entry.extension.as_deref().unwrap_or("-")
    );
    println!("representation: {representation}");
    println!("bytes:          {}", inspected.bytes);
    match inspected.report.format {
        Some(format) => {
            println!("format:         {} ({})", format.name, format.support);
            println!("detail:         {}", format.detail);
        }
        None => println!("format:         unrecognised"),
    }
    if let Some(failure) = &inspected.report.failure {
        println!("failure:        {} at {}", failure.message, failure.stage);
    }
    if inspected
        .report
        .format
        .is_some_and(|format| format.id == "rpf9")
    {
        println!(
            "note:           this entry is an archive; `archive ls \"{}\"` lists it",
            path.display()
        );
    }
    println!("use --json for the parsed structure");
}

#[allow(clippy::too_many_arguments)]
fn extract(
    context: &Context,
    names: &[PathBuf],
    paths: &[String],
    output_dir: &std::path::Path,
    recursive: bool,
    depth: Option<usize>,
    overwrite: bool,
    raw: bool,
    json: bool,
) -> Result<(), CliError> {
    // The installation is read only. Refuse an output inside the directory
    // that holds the executable used for access. The directory usually does
    // not exist yet, so the comparison resolves the part of it that does.
    if let Some(install) = context.executable_dir()
        && let Some(install) = output::resolved(&install)
        && let Some(target) = output::resolved(output_dir)
        && target.starts_with(&install)
    {
        return Err(CliError::failure(format!(
            "{} is inside the game installation ({}); extraction never writes there",
            output_dir.display(),
            install.display()
        )));
    }
    let mut target = Target::new(output_dir)?;
    let mut report = ExtractReport::default();
    let mut limits = NestedLimits::default();
    let mut opened = 0usize;
    for text in paths {
        let selection = match context.select(text, names) {
            Ok(selection) => selection,
            Err(reason) => return Err(unresolved_error(reason)),
        };
        let entries = selection.entries;
        extract_entries(
            context,
            names,
            &selection.archive,
            entries,
            recursive,
            depth.unwrap_or(usize::MAX),
            &mut limits,
            &mut opened,
            &mut target,
            overwrite,
            raw,
            &mut report,
        );
    }
    if json {
        let document = json!({
            "schema": EXTRACT_SCHEMA,
            "output": output_dir.display().to_string(),
            "representation": if raw { "stored" } else { "decoded" },
            "written": report.written,
            "failed": report.failed,
            "truncated": report.truncated,
            "notes": report.notes,
            "entries": report.entries,
        });
        print_json(&document)?;
    } else {
        for entry in &report.entries {
            match (
                entry.get("output").and_then(Value::as_str),
                entry.get("error").and_then(Value::as_str),
            ) {
                (Some(output), _) => println!(
                    "wrote {} -> {output}",
                    entry["path"].as_str().unwrap_or("?")
                ),
                (None, Some(error)) => {
                    println!("failed {}: {error}", entry["path"].as_str().unwrap_or("?"))
                }
                _ => {}
            }
        }
        println!("{} written, {} failed", report.written, report.failed);
        if report.truncated {
            println!("stopped: a traversal limit was reached");
        }
        for note in &report.notes {
            println!(
                "note: {} was written as its own bytes: {}",
                note["path"].as_str().unwrap_or("?"),
                note["reason"].as_str().unwrap_or("")
            );
        }
    }
    if report.failed == 0 {
        return Ok(());
    }
    let reason = report
        .first_error
        .clone()
        .unwrap_or_else(|| "the entry could not be written".to_string());
    if report.written == 0 {
        if report.unsupported == report.failed {
            return Err(CliError::unsupported(format!(
                "no entry could be extracted; the {reason}"
            )));
        }
        return Err(CliError::failure(format!(
            "no entry could be extracted ({} failed): {reason}",
            report.failed
        )));
    }
    Err(CliError::partial(format!(
        "{} entries written, {} failed: {reason}",
        report.written, report.failed
    )))
}

#[derive(Default)]
struct ExtractReport {
    written: u64,
    failed: u64,
    /// The failures whose content this build recognises but does not decode.
    unsupported: u64,
    truncated: bool,
    /// The first failure, so the final error says why nothing was written.
    first_error: Option<String>,
    entries: Vec<Value>,
    /// Things the caller should know that are not failures, such as an
    /// archive that could not be entered and was written as its own bytes.
    notes: Vec<Value>,
}

impl ExtractReport {
    fn fail(&mut self, entry: &ArchiveEntry, path: &str, reason: String) {
        self.failed += 1;
        if entry_is_unsupported(entry) {
            self.unsupported += 1;
        }
        if self.first_error.is_none() {
            self.first_error = Some(reason.clone());
        }
        self.entries.push(json!({ "path": path, "error": reason }));
    }

    /// A failure that belongs to no single entry, such as a child archive that
    /// could not be listed.
    fn fail_at(&mut self, path: &str, reason: String) {
        self.failed += 1;
        if self.first_error.is_none() {
            self.first_error = Some(reason.clone());
        }
        self.entries.push(json!({ "path": path, "error": reason }));
    }

    fn note(&mut self, path: &str, reason: String) {
        self.notes.push(json!({ "path": path, "reason": reason }));
    }
}

/// Extracts `entries`, then the entries of the archives among them.
///
/// An entered archive is written as the directory tree of its entries, not as
/// a file beside them: a file and a directory of the same canonical name
/// cannot both exist, and the entries are what a recursive extraction asks
/// for. An archive that cannot be entered is written as its own bytes and
/// reported as a note.
struct ExtractFrame<'a> {
    archive: WalkArchive<'a>,
    entries: Vec<ArchiveEntry>,
    next: usize,
    depth: usize,
}

#[allow(clippy::too_many_arguments)]
fn extract_entries(
    context: &Context,
    names: &[PathBuf],
    archive: &Archive,
    entries: Vec<ArchiveEntry>,
    recursive: bool,
    depth_limit: usize,
    limits: &mut NestedLimits,
    opened: &mut usize,
    target: &mut Target,
    overwrite: bool,
    raw: bool,
    report: &mut ExtractReport,
) {
    let mut stack = vec![ExtractFrame {
        archive: WalkArchive::Root(archive),
        entries,
        next: 0,
        depth: 0,
    }];
    while let Some(frame) = stack.last_mut() {
        let Some(entry) = frame.entries.get(frame.next).cloned() else {
            stack.pop();
            continue;
        };
        frame.next += 1;
        let archive = frame.archive.get();
        let path = archive.entry_path(&entry);
        let components = path.components();
        let fallback = entry.id.file_label();
        let depth = frame.depth;
        let enterable = recursive && depth < depth_limit && entry.is_archive_type();
        if enterable {
            match context.open_child(archive, &entry, *limits) {
                Ok((child, spent)) => {
                    limits.spooled = limits.spooled.saturating_add(spent);
                    *opened += 1;
                    let child_entries = match context.tables(child.origin(), names) {
                        Ok(tables) => child.entries(&tables),
                        Err(reason) => {
                            report.fail_at(&child.path.archive_display(), reason);
                            continue;
                        }
                    };
                    if child_entries.is_empty() {
                        // An archive with no entry still leaves the directory
                        // that stands for it.
                        if let Err(reason) = target.directory_for(&components, &fallback) {
                            report.fail(&entry, &path.display(), reason);
                            continue;
                        }
                        report.written += 1;
                        report.entries.push(json!({
                            "path": path.display(),
                            "output": target
                                .directory_for(&components, &fallback)
                                .map(|directory| directory.display().to_string())
                                .unwrap_or_default(),
                            "bytes": 0,
                            "representation": "directory",
                        }));
                        continue;
                    }
                    stack.push(ExtractFrame {
                        archive: WalkArchive::Child(Box::new(child)),
                        entries: child_entries,
                        next: 0,
                        depth: depth + 1,
                    });
                    continue;
                }
                Err(reason) => report.note(&path.display(), reason.to_string()),
            }
        }
        match target.path_for(&components, &fallback) {
            Ok(destination) => {
                let cancel = AtomicBool::new(false);
                let written = output::write_file(&destination, overwrite, |writer| {
                    if raw {
                        archive.write_raw(&entry, writer, None, &cancel)
                    } else {
                        archive
                            .write_entry(&entry, writer, None, &cancel)
                            .map(|content| content.bytes)
                    }
                });
                match written {
                    Ok(bytes) => {
                        report.written += 1;
                        report.entries.push(json!({
                            "path": path.display(),
                            "output": destination.display().to_string(),
                            "bytes": bytes,
                            "representation": if raw { "stored" } else { "decoded" },
                        }));
                    }
                    Err(reason) => {
                        report.fail(&entry, &path.display(), reason);
                    }
                }
            }
            Err(reason) => {
                report.fail(&entry, &path.display(), reason);
            }
        }
    }
}

fn print_json(value: &Value) -> Result<(), CliError> {
    let text =
        serde_json::to_string_pretty(value).map_err(|err| CliError::failure(err.to_string()))?;
    println!("{text}");
    Ok(())
}
