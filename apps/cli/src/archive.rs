//! `lforge archive`: the public archive command group.
//!
//! Every subcommand shares one access strategy, owned by the group's optional
//! `--exe` argument. With a usable executable the native table of contents is
//! resolved and authenticated first; without one, or when that resolution
//! fails, entries are recovered from the data area. The commands differ only
//! in what they do with the entries they find.
//!
//! Canonical paths are the entry identities everywhere: in listings, in search
//! results, in diagnostics, and as the address every other command accepts.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use clap::{Args, Subcommand};
use lforge_core::access::{
    self, Archive, ArchiveEntry, Authentication, Mode, NestedLimits, PayloadSource, Provenance,
};
use lforge_core::resource::{self, ResourcePath};
use serde_json::{Value, json};

use crate::CliError;
use crate::context::Context;
use crate::output::{self, Target};

/// The schema of an `archive info` document.
const INFO_SCHEMA: &str = "leonida-forge.archive-info/2";
/// The schema of an `archive ls` document.
const LIST_SCHEMA: &str = "leonida-forge.archive-list/2";
/// The schema of an `archive search` document.
const SEARCH_SCHEMA: &str = "leonida-forge.archive-search/2";
/// The schema of an `archive inspect` document.
const INSPECT_SCHEMA: &str = "leonida-forge.archive-inspect/2";
/// The schema of an `archive extract` report.
const EXTRACT_SCHEMA: &str = "leonida-forge.archive-extract/2";

/// The largest payload one extraction writes.
const MAX_OUTPUT: u64 = output::MAX_OUTPUT;
/// The largest payload one inspection decodes.
const MAX_INSPECT: u64 = 512 * 1024 * 1024;
/// The most nested archives one traversal opens.
const MAX_NESTED_ARCHIVES: usize = 4096;

/// Why recovery cannot be treated as a complete inventory.
const RECOVERY_LIMITATION: &str = "recovery reads the archive's data area, so it cannot find every \
     original entry; it does not establish authenticity";

/// The options the whole archive group shares.
///
/// The executable belongs to the group, not to an individual subcommand, so
/// every archive operation is configured the same way.
#[derive(Args)]
pub struct GroupOptions {
    /// A local GTA VI executable. When supplied, the native table of contents
    /// is resolved and authenticated before any recovery is attempted.
    #[arg(long, global = true, value_name = "PATH")]
    pub exe: Option<PathBuf>,
    /// The directory in which a bare archive file name in a canonical path is
    /// found
    #[arg(long, global = true, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// Neither read nor write the recovery index cache
    #[arg(long, global = true)]
    pub no_cache: bool,
    /// A name table or LUT used to resolve entry names. Repeatable
    #[arg(long = "name-file", global = true, value_name = "FILE")]
    pub name_files: Vec<PathBuf>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Show an archive's format, size and access mode, or one entry's metadata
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
        /// The deepest archive level a recursive listing enters
        #[arg(long, default_value_t = 8)]
        depth: usize,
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
        /// The deepest archive level a recursive search enters
        #[arg(long, default_value_t = 8)]
        depth: usize,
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
        /// The deepest archive level a recursive inspection enters
        #[arg(long, default_value_t = 8)]
        depth: usize,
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
        /// The deepest archive level a recursive extraction enters
        #[arg(long, default_value_t = 8)]
        depth: usize,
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
    let context = Context::new(
        options.exe.as_deref(),
        options.root.as_deref(),
        options.no_cache,
    )?;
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

/// The access block every document carries. It states how entries were found,
/// whether the native metadata authenticated, and why recovery was used.
fn access_json(archive: &Archive) -> Value {
    let mut value = json!({
        "mode": archive.mode().code(),
        "access": archive.mode().text(),
        "authenticated": matches!(archive.authentication(), Some(Authentication::Authenticated(_))),
    });
    if let Some(authentication) = archive.authentication() {
        value["authentication"] = crate::rows::authentication_json(authentication);
    }
    if let Some(fallback) = archive.fallback() {
        value["fallback"] = json!({
            "kind": fallback.kind.code(),
            "reason": fallback.kind.text(),
            "detail": fallback.reason,
        });
        value["limitations"] = json!([RECOVERY_LIMITATION]);
    }
    value
}

/// One entry, in whichever mode found it. The canonical path is the identity;
/// the row index and the archive offset are diagnostic metadata only.
fn entry_json(path: &ResourcePath, entry: &ArchiveEntry) -> Value {
    let mut value = json!({
        "path": path.display(),
        "identity": path.identity(),
        "name": entry.id.name,
        "hash": entry.key.map(|key| key.canonical()),
        "type_id": entry.type_id,
        "extension": entry.extension,
        "provenance": entry.provenance.code(),
        "authenticated": entry.provenance.authenticated(),
        "size": {
            "logical": entry.logical_size,
            "stored": entry.stored_size,
        },
        "readable": entry.readable(),
        "readability": entry.readability.state,
        "completeness": entry.completeness.map(|complete| complete.code()),
        "kind": entry.kind,
        "row": entry.row,
        "offset": entry.offset,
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
        // Archive-level information is cheap: a recovery scan is not spent just
        // to report that recovery is the access mode.
        let archive = context.open_named(text, true)?;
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
    println!("provenance:   {}", entry.provenance.code());
    if let Some(complete) = entry.completeness {
        println!("completeness: {}", complete.code());
    }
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
    let entries = archive
        .native()
        .map(|opened| opened.metadata.rows() as usize)
        .or_else(|| archive.recovery().map(|index| index.entries.len()));
    if json {
        let mut document = json!({
            "schema": INFO_SCHEMA,
            "archive": path,
            "format": "RPF9",
            "size": size,
            "access": access_json(archive),
        });
        if let Some(entries) = entries {
            document["entries"] = json!(entries);
        }
        print_json(&document)?;
        return Ok(());
    }
    println!("archive:      {path}");
    println!("format:       RPF9");
    println!("size:         {size} bytes");
    println!("access:       {}", archive.mode().text());
    if let Some(authentication) = archive.authentication() {
        println!("authentication: {}", authentication.status());
    }
    if let Some(fallback) = archive.fallback() {
        println!("reason:       {}", fallback.kind.text());
        println!("detail:       {}", fallback.reason);
        println!("note:         {RECOVERY_LIMITATION}");
    }
    match entries {
        Some(entries) => println!("entries:      {entries}"),
        None => println!("entries:      not enumerated"),
    }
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
    mode: Mode,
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
    depth: usize,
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
    if selection.single
        && entries.first().is_some_and(|entry| {
            entry.is_archive_type() || entry.provenance == Provenance::Recovered
        })
    {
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
        0,
        if recursive { depth } else { 0 },
        &mut limits,
        &mut traversal,
    );
    let total = traversal.rows.len();
    let offset = offset.min(total);
    let limit = limit.unwrap_or(total);
    let shown: Vec<&Row> = traversal.rows[offset..].iter().take(limit).collect();
    let truncated = traversal.truncated || offset + shown.len() < total;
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
            "truncated": truncated,
            "nested_archives": traversal.opened,
            "skipped": traversal.skipped,
            "entries": entries,
        });
        print_json(&document)?;
        return Ok(());
    }
    println!("archive:  {base}");
    println!("access:   {}", archive.mode().text());
    if let Some(fallback) = archive.fallback() {
        println!("reason:   {}", fallback.kind.text());
    }
    println!();
    for row in &shown {
        let extension = row.entry.extension.as_deref().unwrap_or("-");
        println!(
            "{:<8} {:<9} {:<6} {:>12}  {}",
            row.entry.provenance.code(),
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
    if archive.mode() == Mode::Recovery {
        println!("note: {RECOVERY_LIMITATION}");
    }
    for skipped in &traversal.skipped {
        println!("skipped: {skipped}");
    }
    Ok(())
}

/// Appends `entries` to `traversal`, then enters the archives among them when
/// `depth_left` allows it. One archive that cannot be entered never changes
/// the access mode of another.
#[allow(clippy::too_many_arguments)]
fn descend(
    context: &Context,
    names: &[PathBuf],
    archive: &Archive,
    entries: Vec<ArchiveEntry>,
    depth: usize,
    depth_left: usize,
    limits: &mut NestedLimits,
    traversal: &mut Traversal,
) {
    for entry in entries {
        let path = archive.entry_path(&entry);
        let enterable = depth_left > 0
            && (entry.is_archive_type() || entry.provenance == Provenance::Recovered);
        traversal.rows.push(Row {
            path,
            entry: entry.clone(),
            depth,
            archive: archive.path.archive_display(),
            mode: archive.mode(),
        });
        if !enterable {
            continue;
        }
        if traversal.opened >= MAX_NESTED_ARCHIVES {
            traversal.truncated = true;
            continue;
        }
        match context.open_child(archive, &entry, *limits) {
            Ok((child, spent)) => {
                limits.spooled += spent;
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
                descend(
                    context,
                    names,
                    &child,
                    child_entries,
                    depth + 1,
                    depth_left - 1,
                    limits,
                    traversal,
                );
            }
            Err(reason) => traversal.skipped.push(format!(
                "{}: {reason}",
                archive.entry_path(&entry).display()
            )),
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
    depth: usize,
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
    let single = target.is_file();
    let (archives, walk_truncated) = access::collect_archives(
        target,
        access::ScanLimits {
            max_depth: 32,
            max_archives: MAX_NESTED_ARCHIVES,
        },
        &cancel,
    )?;
    let mut rows: Vec<Row> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut truncated = walk_truncated;
    let mut opened = 0usize;
    let mut complete = true;
    for file in &archives {
        let archive = match context.open(file, false) {
            Ok(archive) => archive,
            Err(reason) => {
                skipped.push(format!("{}: {reason}", file.display()));
                continue;
            }
        };
        opened += 1;
        complete &= archive.mode() == Mode::Native;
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
            0,
            if recursive { depth } else { 0 },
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
    let output_truncated = offset + shown.len() < total;
    if json {
        let entries: Vec<Value> = shown
            .iter()
            .map(|row| {
                let mut value = entry_json(&row.path, &row.entry);
                value["archive"] = json!(row.archive);
                value["depth"] = json!(row.depth);
                value["archive_mode"] = json!(row.mode.code());
                value
            })
            .collect();
        let mut document = json!({
            "schema": SEARCH_SCHEMA,
            "root": target.display().to_string(),
            "archives": opened,
            "complete_enumeration": complete,
            "matched": total,
            "offset": offset,
            "limit": limit,
            "returned": entries.len(),
            "truncated": output_truncated || truncated,
            "skipped": skipped,
            "entries": entries,
        });
        if !complete {
            document["limitations"] = json!([RECOVERY_LIMITATION]);
        }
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
            "{:<9} {:<6} {:>12}  {}",
            row.entry.provenance.code(),
            row.entry.extension.as_deref().unwrap_or("-"),
            size_text(row.entry.logical_size),
            row.path.display()
        );
    }
    for skipped in &skipped {
        println!("skipped: {skipped}");
    }
    if !complete {
        println!("note: {RECOVERY_LIMITATION}");
        if total == 0 {
            println!(
                "note: a recovery-based search found no match, which does not establish that the \
                 archive has no matching entry"
            );
        }
    }
    if truncated {
        println!("stopped: a traversal limit was reached");
    }
    if single {
        // The root is a file, so the archive count above is the file itself.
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
    payload: PayloadSource,
    report: lforge_core::inspect::Report,
}

impl Inspected {
    /// The inspection as a document, without the entry's own fields.
    fn json(&self, representation: &str) -> Value {
        json!({
            "representation": representation,
            "bytes": self.bytes,
            "payload": payload_json(&self.payload),
            "format": self.report.format.map(|format| format.json()),
            "structure": self.report.structure,
            "failure": self.report.failure.as_ref().map(|failure| json!({
                "stage": failure.stage,
                "message": failure.message,
            })),
        })
    }
}

/// Which layer produced the bytes, for the documents that report it.
fn payload_json(payload: &PayloadSource) -> Value {
    let mut value = json!({ "source": payload.code() });
    if let Some(failure) = payload.native_failure() {
        value["native_failure"] = json!(failure);
    }
    value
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
    let (written, payload) = if raw {
        let bytes = archive.write_raw(entry, file, MAX_INSPECT, &cancel)?;
        (bytes, PayloadSource::Native)
    } else {
        let content = archive.write_entry(entry, file, MAX_INSPECT, &cancel)?;
        (content.bytes, content.payload)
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
        payload,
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

/// Inspects `entries`, then the archives among them while `depth_left` allows.
///
/// One archive that cannot be entered never stops the traversal or changes
/// another archive's access mode, and one entry that cannot be decoded never
/// hides the entries after it. The budget bounds the work, not the honesty of
/// the report: a stopped traversal says so.
#[allow(clippy::too_many_arguments)]
fn inspect_entries(
    context: &Context,
    names: &[PathBuf],
    archive: &Archive,
    entries: Vec<ArchiveEntry>,
    depth: usize,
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
    for entry in entries {
        if inspection.rows.len() >= limit {
            inspection.truncated = true;
            return;
        }
        let path = archive.entry_path(&entry);
        let result = inspect_entry(archive, &entry, raw, sample, blocks, verify, scratch);
        inspection.rows.push(InspectedRow {
            path,
            entry: entry.clone(),
            depth,
            archive: archive.path.archive_display(),
            result,
        });
        let enterable = depth_left > 0
            && (entry.is_archive_type() || entry.provenance == Provenance::Recovered);
        if !enterable {
            continue;
        }
        if inspection.opened >= MAX_NESTED_ARCHIVES {
            inspection.truncated = true;
            continue;
        }
        match context.open_child(archive, &entry, *limits) {
            Ok((child, spent)) => {
                limits.spooled += spent;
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
                inspect_entries(
                    context,
                    names,
                    &child,
                    child_entries,
                    depth + 1,
                    depth_left - 1,
                    limit,
                    raw,
                    sample,
                    blocks,
                    verify,
                    scratch,
                    limits,
                    inspection,
                );
                if inspection.truncated {
                    return;
                }
            }
            Err(reason) => inspection.skipped.push(format!(
                "{}: {reason}",
                archive.entry_path(&entry).display()
            )),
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
    depth: usize,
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
        0,
        depth,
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
        let mut document = json!({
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
        if archive.mode() == Mode::Recovery {
            document["limitations"] = json!([RECOVERY_LIMITATION]);
        }
        print_json(&document)?;
        return finish_inspection(&inspection, &archive, false);
    }
    println!("archive:  {}", archive.path.archive_display());
    println!("access:   {}", archive.mode().text());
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
                    "{:<9} {:>10}  {:<26}  {}",
                    row.entry.provenance.code(),
                    inspected.bytes,
                    format,
                    row.path.display()
                );
            }
            Err(_) => println!(
                "{:<9} {:>10}  {:<26}  {}",
                row.entry.provenance.code(),
                "-",
                "failed",
                row.path.display()
            ),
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
    finish_inspection(&inspection, &archive, true)
}

/// The exit status a recursive inspection reports: a run that inspected
/// nothing but reported failures failed, and a run that inspected some entries
/// and failed others is partial. A run whose every failure is a content this
/// build recognises but does not decode is unsupported instead.
fn finish_inspection(
    inspection: &Inspection,
    archive: &Archive,
    text: bool,
) -> Result<(), CliError> {
    let inspected = inspection.inspected();
    let failed = inspection.rows.len() - inspected;
    if text && archive.mode() == Mode::Recovery {
        println!("note: {RECOVERY_LIMITATION}");
    }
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
    println!("provenance:     {}", entry.provenance.code());
    println!("payload:        {}", inspected.payload.code());
    if let Some(failure) = inspected.payload.native_failure() {
        println!("native failure: {failure}");
    }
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
    depth: usize,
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
            depth,
            0,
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
        self.entries.push(json!({
            "path": path,
            "provenance": entry.provenance.code(),
            "error": reason,
        }));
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
#[allow(clippy::too_many_arguments)]
fn extract_entries(
    context: &Context,
    names: &[PathBuf],
    archive: &Archive,
    entries: Vec<ArchiveEntry>,
    recursive: bool,
    depth_limit: usize,
    depth: usize,
    limits: &mut NestedLimits,
    opened: &mut usize,
    target: &mut Target,
    overwrite: bool,
    raw: bool,
    report: &mut ExtractReport,
) {
    for entry in entries {
        let path = archive.entry_path(&entry);
        let components = path.components();
        let fallback = format!("recovered-0x{:010X}", entry.offset.unwrap_or_default());
        let enterable = recursive
            && depth < depth_limit
            && (entry.is_archive_type() || entry.provenance == Provenance::Recovered);
        if enterable {
            if *opened >= MAX_NESTED_ARCHIVES {
                report.truncated = true;
            } else {
                match context.open_child(archive, &entry, *limits) {
                    Ok((child, spent)) => {
                        limits.spooled += spent;
                        *opened += 1;
                        let child_entries = match context.tables(child.origin(), names) {
                            Ok(tables) => child.entries(&tables),
                            Err(reason) => {
                                report.fail_at(&child.path.archive_display(), reason);
                                continue;
                            }
                        };
                        if child_entries.is_empty() {
                            // An archive with no recovered entry still leaves
                            // the directory that stands for it.
                            if let Err(reason) = target.directory_for(&components, &fallback) {
                                report.fail(&entry, &path.display(), reason);
                                continue;
                            }
                            report.written += 1;
                            report.entries.push(json!({
                                "path": path.display(),
                                "provenance": entry.provenance.code(),
                                "output": target
                                    .directory_for(&components, &fallback)
                                    .map(|directory| directory.display().to_string())
                                    .unwrap_or_default(),
                                "bytes": 0,
                                "representation": "directory",
                            }));
                        }
                        extract_entries(
                            context,
                            names,
                            &child,
                            child_entries,
                            recursive,
                            depth_limit,
                            depth + 1,
                            limits,
                            opened,
                            target,
                            overwrite,
                            raw,
                            report,
                        );
                        continue;
                    }
                    Err(reason) => report.note(&path.display(), reason.to_string()),
                }
            }
        }
        match target.path_for(&components, &fallback) {
            Ok(destination) => {
                let cancel = AtomicBool::new(false);
                let mut payload = PayloadSource::Native;
                let written = output::write_file(&destination, overwrite, |writer| {
                    if raw {
                        archive.write_raw(&entry, writer, MAX_OUTPUT, &cancel)
                    } else {
                        let content = archive.write_entry(&entry, writer, MAX_OUTPUT, &cancel)?;
                        payload = content.payload;
                        Ok(content.bytes)
                    }
                });
                match written {
                    Ok(bytes) => {
                        report.written += 1;
                        let mut entry_doc = json!({
                            "path": path.display(),
                            "provenance": entry.provenance.code(),
                            "output": destination.display().to_string(),
                            "bytes": bytes,
                            "representation": if raw { "stored" } else { "decoded" },
                        });
                        if !raw {
                            entry_doc["payload"] = payload_json(&payload);
                        }
                        report.entries.push(entry_doc);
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
