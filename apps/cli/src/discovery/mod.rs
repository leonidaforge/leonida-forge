//! `lforge discovery`: the recursive archive-wide string and hash pipeline.
//!
//! The commands share one SQLite state file per run. `scan` walks every
//! supported archive under a directory, opens each nested archive it finds,
//! extracts candidates through a format-aware parser and records every key.
//! Matching runs inside the scan and again at the end; the LUT is written only
//! from keys and names that the state holds.
//!
//! Everything the scan produces is durable before an archive is marked
//! complete. An interrupted scan resumes where it stopped, and a completed
//! archive is not read again.

mod scan;
mod store;
mod walk;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use clap::Subcommand;
use lforge_rage9::rpf::names::{Class, Key, Lut};
use serde_json::{Value, json};

use store::{DOCUMENT_SCHEMA, Stats, Store};

#[derive(Subcommand)]
pub enum Command {
    /// Scan directories or archives recursively and record strings and keys
    Scan {
        /// Directories or archives to scan; directories are searched for
        /// .rpf and .zip files
        #[arg(required = true, num_args = 1..)]
        roots: Vec<PathBuf>,
        /// SQLite state file that holds the run
        #[arg(long)]
        state: PathBuf,
        /// Disposable temporary directory
        #[arg(long)]
        temp: PathBuf,
        /// Executable that authenticates processed RPF9 metadata
        #[arg(long)]
        executable: Option<PathBuf>,
        /// Write rpf9-hash64.lut and rpf9-key32.lut here when the scan ends
        #[arg(long)]
        lut: Option<PathBuf>,
        /// Directory holding the previous rpf9-*.lut pair to compare against
        #[arg(long)]
        baseline: Option<PathBuf>,
        /// Replace LUT files that already exist
        #[arg(long)]
        overwrite: bool,
        /// Start a new run instead of resuming an unfinished one
        #[arg(long)]
        new_run: bool,
        /// Archives in one nesting chain, counting the root
        #[arg(long, default_value_t = 16)]
        max_depth: usize,
        /// Directory levels searched for root archives
        #[arg(long, default_value_t = 32)]
        max_directory_depth: usize,
        #[arg(long, default_value_t = 100_000)]
        max_archives: u64,
        #[arg(long, default_value_t = 5_000_000)]
        max_entries: u64,
        /// Largest decoded entry that is scanned
        #[arg(long, default_value_t = 512 * 1024 * 1024)]
        max_entry_bytes: u64,
        /// Largest payload parsed as a document
        #[arg(long, default_value_t = 64 * 1024 * 1024)]
        max_document_bytes: u64,
        #[arg(long, default_value_t = 100_000)]
        max_strings: usize,
        /// Print the final summary as JSON
        #[arg(long)]
        json: bool,
    },
    /// Report the run's progress and counters
    Status {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List the entries and archives that failed or are unsupported
    Failures {
        #[arg(long)]
        state: PathBuf,
        /// Show at most this many records; 0 shows every record
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Reset failed archives so the next scan reads them again
    Retry {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Run the global string-to-key matching pass again
    Reconcile {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Write the canonical LUT pair from the state
    Export {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        output: PathBuf,
        /// Add the rpf9-*.lut pair in this directory first
        #[arg(long)]
        merge: Option<PathBuf>,
        #[arg(long)]
        overwrite: bool,
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Scan {
            roots,
            state,
            temp,
            executable,
            lut,
            baseline,
            overwrite,
            new_run,
            max_depth,
            max_directory_depth,
            max_archives,
            max_entries,
            max_entry_bytes,
            max_document_bytes,
            max_strings,
            json,
        } => scan(
            &roots,
            &state,
            &temp,
            executable.as_deref(),
            lut.as_deref(),
            baseline.as_deref(),
            overwrite,
            new_run,
            walk::Limits {
                max_depth,
                max_archives,
                max_entries,
                max_entry_bytes,
                scan: scan::ScanLimits {
                    max_document_bytes,
                    max_strings,
                    ..scan::ScanLimits::default()
                },
            },
            max_directory_depth,
            json,
        ),
        Command::Status { state, json } => status(&state, json),
        Command::Failures { state, limit, json } => failures(&state, limit, json),
        Command::Retry { state, json } => retry(&state, json),
        Command::Reconcile { state, json } => reconcile(&state, json),
        Command::Export {
            state,
            output,
            merge,
            overwrite,
            json,
        } => export(&state, &output, merge.as_deref(), overwrite, json),
    }
}

#[allow(clippy::too_many_arguments)]
fn scan(
    arguments: &[PathBuf],
    state: &Path,
    temp: &Path,
    executable: Option<&Path>,
    lut: Option<&Path>,
    baseline: Option<&Path>,
    overwrite: bool,
    new_run: bool,
    limits: walk::Limits,
    max_directory_depth: usize,
    json: bool,
) -> Result<(), String> {
    let baseline_dir = baseline;
    let baseline = match baseline {
        Some(directory) => Some(read_baseline(directory)?),
        None => None,
    };
    let started = Instant::now();
    let mut store = Store::open(state, arguments.first().map(PathBuf::as_path), new_run)?;
    let cancel = AtomicBool::new(false);
    let mut roots = BTreeSet::new();
    let mut discovery_truncated = false;
    for argument in arguments {
        let (found, cut) =
            walk::discover_roots(argument, max_directory_depth, limits.max_archives, &cancel)?;
        roots.extend(found);
        discovery_truncated |= cut;
    }
    let roots: Vec<PathBuf> = roots.into_iter().collect();
    if roots.is_empty() {
        return Err("no .rpf or .zip archive was found".to_string());
    }
    let temp_root = temp.join(format!("run-{}", store.run().id));
    fs::create_dir_all(&temp_root)
        .map_err(|err| format!("cannot create {}: {err}", temp_root.display()))?;
    let cleaned = clean_completed(&store, &temp_root)?;
    let run = store.run().clone();
    eprintln!(
        "run {}: {} ({} root archives)",
        run.id,
        run.root,
        roots.len()
    );
    let mut walker = walk::Walker::new(&mut store, limits, executable, &temp_root, &cancel);
    let mut cancelled = false;
    let mut stopped: Option<String> = None;
    for path in &roots {
        match walker.scan_root(path) {
            Ok(()) => {}
            Err(err) if err == "cancelled" => {
                cancelled = true;
                break;
            }
            Err(err) => {
                stopped = Some(err);
                break;
            }
        }
        let progress = walker.progress().clone();
        eprintln!(
            "progress:  {} archives, {} nested, {} entries, {}",
            progress.archives_started,
            progress.nested_archives,
            progress.entries,
            human_bytes(progress.bytes)
        );
    }
    drop(walker);
    let matched = store.reconcile()?;
    let stats = store.stats()?;
    let complete = !cancelled
        && stopped.is_none()
        && !discovery_truncated
        && stats.archives_pending == 0
        && stats.archives_failed == 0;
    store.finish_run(if cancelled {
        "cancelled"
    } else if complete {
        "complete"
    } else {
        "incomplete"
    })?;
    let mut exported = Vec::new();
    if let Some(directory) = lut {
        exported = store.export(directory, overwrite, baseline_dir)?;
    }
    let document = summary(
        &store,
        &stats,
        &roots,
        discovery_truncated,
        matched,
        &temp_root,
        cleaned,
        &exported,
        baseline.as_ref(),
        started.elapsed().as_secs_f64(),
        stopped.as_deref(),
    )?;
    if json {
        print_json(&document)?;
    } else {
        print_summary(&document);
    }
    if complete {
        Ok(())
    } else if let Some(reason) = stopped {
        Err(format!("the scan stopped: {reason}"))
    } else {
        Err(format!(
            "the scan is incomplete: {} archives pending, {} failed, discovery truncated: {}",
            stats.archives_pending, stats.archives_failed, discovery_truncated
        ))
    }
}

fn status(state: &Path, json: bool) -> Result<(), String> {
    let store = Store::open(state, None, false)?;
    let stats = store.stats()?;
    let run = store.run();
    let document = json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "status",
        "run": {
            "id": run.id,
            "root": run.root,
            "started_at": run.started_at,
            "finished_at": run.finished_at,
            "status": run.status,
        },
        "stats": stats_json(&stats),
    });
    if json {
        print_json(&document)?;
    } else {
        println!("run:        {} ({})", run.id, run.root);
        println!("state:      {}", run.status);
        print_stats(&stats);
    }
    Ok(())
}

fn failures(state: &Path, limit: usize, json: bool) -> Result<(), String> {
    let store = Store::open(state, None, false)?;
    let rows = store.failures(limit)?;
    let values: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "archive": row.archive,
                "entry": row.entry,
                "kind": row.kind,
                "stage": row.stage,
                "reason": row.reason,
                "status": row.status,
            })
        })
        .collect();
    let document = json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "failures",
        "count": values.len(),
        "limit": limit,
        "failures": values,
    });
    if json {
        print_json(&document)?;
    } else if rows.is_empty() {
        println!("no failed or unsupported entries");
    } else {
        for row in &rows {
            println!(
                "{} [{}] {}: {}",
                row.archive, row.status, row.stage, row.reason
            );
            if let Some(entry) = &row.entry {
                println!("    {entry}");
            }
        }
    }
    Ok(())
}

fn retry(state: &Path, json: bool) -> Result<(), String> {
    let mut store = Store::open(state, None, false)?;
    let reset = store.retry_failed()?;
    let document = json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "retry",
        "archives_reset": reset,
    });
    if json {
        print_json(&document)?;
    } else {
        println!("reset {reset} archive(s); the next scan reads them again");
    }
    Ok(())
}

fn reconcile(state: &Path, json: bool) -> Result<(), String> {
    let mut store = Store::open(state, None, false)?;
    let added = store.reconcile()?;
    let stats = store.stats()?;
    let document = json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "reconcile",
        "new_matches": added,
        "stats": stats_json(&stats),
    });
    if json {
        print_json(&document)?;
    } else {
        println!("{added} new match record(s)");
        print_stats(&stats);
    }
    Ok(())
}

fn export(
    state: &Path,
    output_dir: &Path,
    merge: Option<&Path>,
    overwrite: bool,
    json: bool,
) -> Result<(), String> {
    let store = Store::open(state, None, false)?;
    let files = store.export(output_dir, overwrite, merge)?;
    let values: Vec<Value> = files
        .iter()
        .map(|file| {
            json!({
                "path": file.path,
                "namespace": file.namespace,
                "keys": file.keys,
                "named": file.named,
                "unnamed": file.unnamed,
                "ambiguous_keys": file.ambiguous,
            })
        })
        .collect();
    let document = json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "export",
        "files": values,
    });
    if json {
        print_json(&document)?;
    } else {
        for file in &files {
            println!(
                "{}: {} keys ({} named, {} unnamed, {} ambiguous)",
                file.path, file.keys, file.named, file.unnamed, file.ambiguous
            );
        }
    }
    Ok(())
}

/// Removes the temporary directories of archives whose findings are committed.
fn clean_completed(store: &Store, temp_root: &Path) -> Result<u64, String> {
    let complete = store.completed_archive_ids()?;
    let mut removed = 0;
    for id in complete {
        let directory = temp_root.join(format!("archive-{id}"));
        if directory.exists() {
            fs::remove_dir_all(&directory)
                .map_err(|err| format!("cannot remove {}: {err}", directory.display()))?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[allow(clippy::too_many_arguments)]
fn summary(
    store: &Store,
    stats: &Stats,
    roots: &[PathBuf],
    discovery_truncated: bool,
    matched: u64,
    temp_root: &Path,
    cleaned: u64,
    exported: &[store::ExportFile],
    baseline: Option<&Baseline>,
    seconds: f64,
    stopped: Option<&str>,
) -> Result<Value, String> {
    let run = store.run();
    let (remaining_directories, remaining_bytes) = temp_usage(temp_root);
    let baseline_value = match baseline {
        Some(baseline) => baseline_json(store, baseline)?,
        None => Value::Null,
    };
    Ok(json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "summary",
        "run": {
            "id": run.id,
            "root": run.root,
            "started_at": run.started_at,
            "finished_at": run.finished_at,
            "status": run.status,
        },
        "discovery": {
            "root_archives": roots.len(),
            "directory_walk_truncated": discovery_truncated,
            "stopped": stopped,
            "seconds": seconds,
            "bytes_per_second": if seconds > 0.0 { (stats.bytes as f64 / seconds) as u64 } else { 0 },
            "entries_per_second": if seconds > 0.0 { (stats.entries_discovered as f64 / seconds) as u64 } else { 0 },
        },
        "stats": stats_json(stats),
        "baseline": baseline_value,
        "last_reconcile_added": matched,
        "temp": {
            "root": temp_root.display().to_string(),
            "completed_directories_removed": cleaned,
            "remaining_directories": remaining_directories,
            "remaining_bytes": remaining_bytes,
        },
        "export": exported.iter().map(|file| json!({
            "path": file.path,
            "namespace": file.namespace,
            "keys": file.keys,
            "named": file.named,
            "unnamed": file.unnamed,
            "ambiguous_keys": file.ambiguous,
        })).collect::<Vec<_>>(),
    }))
}

#[derive(Debug, Default)]
struct Baseline {
    keys: BTreeSet<Key>,
    named: BTreeSet<Key>,
    unnamed: BTreeSet<Key>,
}

fn read_baseline(directory: &Path) -> Result<Baseline, String> {
    if !directory.is_dir() {
        return Err(format!(
            "{} is not a directory holding rpf9-*.lut files",
            directory.display()
        ));
    }
    let mut baseline = Baseline::default();
    for name in ["rpf9-hash64.lut", "rpf9-key32.lut"] {
        let path = directory.join(name);
        if !path.is_file() {
            continue;
        }
        let lut = Lut::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        for entry in lut.entries() {
            baseline.keys.insert(entry.hash);
            baseline.named.insert(entry.hash);
        }
        baseline.unnamed.extend(lut.unnamed().iter().copied());
    }
    if baseline.keys.is_empty() && baseline.unnamed.is_empty() {
        return Err(format!(
            "{} holds neither rpf9-hash64.lut nor rpf9-key32.lut",
            directory.display()
        ));
    }
    Ok(baseline)
}

fn baseline_json(store: &Store, baseline: &Baseline) -> Result<Value, String> {
    let mut discovered = BTreeSet::new();
    let mut named = BTreeSet::new();
    for class in [Class::Hash64, Class::Key32] {
        discovered.extend(store.discovered_keys(class)?);
        named.extend(store.named_keys(class)?);
    }
    Ok(json!({
        "keys": baseline.keys.len(),
        "named": baseline.named.len(),
        "unnamed": baseline.unnamed.len(),
        "known_hashes_encountered": discovered.intersection(&baseline.keys).count(),
        "new_hashes": discovered.difference(&baseline.keys).count(),
        "previously_unresolved_resolved": named.intersection(&baseline.unnamed).count(),
        "still_unresolved": discovered.difference(&named).count(),
    }))
}

fn temp_usage(root: &Path) -> (u64, u64) {
    let mut directories = 0;
    let mut bytes = 0;
    let Ok(entries) = fs::read_dir(root) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        directories += 1;
        bytes += directory_size(&entry.path());
    }
    (directories, bytes)
}

fn directory_size(directory: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    let mut bytes = 0;
    for entry in entries.flatten() {
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => bytes += directory_size(&entry.path()),
            Ok(kind) if kind.is_file() => {
                bytes += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            }
            _ => {}
        }
    }
    bytes
}

fn stats_json(stats: &Stats) -> Value {
    json!({
        "archives": {
            "discovered": stats.archives_discovered,
            "completed": stats.archives_completed,
            "complete_with_failures": stats.archives_with_failures,
            "failed": stats.archives_failed,
            "pending": stats.archives_pending,
            "nested": stats.nested_archives,
        },
        "entries": {
            "discovered": stats.entries_discovered,
            "scanned": stats.entries_scanned,
            "failed": stats.entries_failed,
            "unsupported": stats.entries_unsupported,
            "pending": stats.entries_pending,
        },
        "bytes": stats.bytes,
        "hashes": {
            "occurrences": stats.hashes,
            "unique": stats.unique_hashes,
            "unique_hash64": stats.unique_hash64,
            "unique_key32": stats.unique_key32,
            "by_method": stats.hashes_by_method,
            "by_confidence": stats.hashes_by_confidence,
            "resolved": stats.resolved_hashes,
            "unresolved": stats.unresolved_hashes,
        },
        "strings": {
            "unique": stats.strings,
            "path_like": stats.path_like_strings,
            "matched": stats.matched_strings,
        },
        "matches": {
            "records": stats.matches,
            "keys": stats.matched_keys,
            "ambiguous_keys": stats.ambiguous_keys,
            "collision_keys": stats.collisions,
        },
        "failures": stats.failures,
    })
}

fn print_stats(stats: &Stats) {
    println!(
        "archives:   {} discovered, {} complete, {} complete with failures, {} failed, {} pending \
         ({} nested)",
        stats.archives_discovered,
        stats.archives_completed,
        stats.archives_with_failures,
        stats.archives_failed,
        stats.archives_pending,
        stats.nested_archives
    );
    println!(
        "entries:    {} discovered, {} scanned, {} failed, {} unsupported, {} pending",
        stats.entries_discovered,
        stats.entries_scanned,
        stats.entries_failed,
        stats.entries_unsupported,
        stats.entries_pending
    );
    println!("bytes:      {}", human_bytes(stats.bytes));
    println!(
        "hashes:     {} occurrences, {} unique ({} hash64, {} key32), {} resolved, {} unresolved",
        stats.hashes,
        stats.unique_hashes,
        stats.unique_hash64,
        stats.unique_key32,
        stats.resolved_hashes,
        stats.unresolved_hashes
    );
    let methods: Vec<String> = stats
        .hashes_by_method
        .iter()
        .map(|(method, count)| format!("{method} {count}"))
        .collect();
    if !methods.is_empty() {
        println!("methods:    {}", methods.join(", "));
    }
    let confidence: Vec<String> = stats
        .hashes_by_confidence
        .iter()
        .map(|(confidence, count)| format!("{confidence} {count}"))
        .collect();
    if !confidence.is_empty() {
        println!("confidence: {}", confidence.join(", "));
    }
    println!(
        "strings:    {} unique, {} path-like, {} matched",
        stats.strings, stats.path_like_strings, stats.matched_strings
    );
    println!(
        "matches:    {} records, {} keys, {} ambiguous keys, {} collision keys",
        stats.matches, stats.matched_keys, stats.ambiguous_keys, stats.collisions
    );
}

fn print_summary(document: &Value) {
    let run = &document["run"];
    println!(
        "run:        {} ({})",
        run["id"],
        run["root"].as_str().unwrap_or("?")
    );
    println!("state:      {}", run["status"].as_str().unwrap_or("?"));
    println!(
        "discovery:  {} root archives, directory walk truncated: {}",
        document["discovery"]["root_archives"], document["discovery"]["directory_walk_truncated"]
    );
    for file in document["export"].as_array().into_iter().flatten() {
        println!(
            "export:     {} ({} keys, {} named, {} unnamed)",
            file["path"].as_str().unwrap_or("?"),
            file["keys"],
            file["named"],
            file["unnamed"]
        );
    }
    println!(
        "temp:       {} completed archive directories removed",
        document["temp"]["completed_directories_removed"]
    );
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn print_json(value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|err| err.to_string())?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_human_readable() {
        assert_eq!(human_bytes(999), "999.0 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(3 * 1024 * 1024), "3.0 MiB");
    }

    #[test]
    fn empty_output_directories_are_created() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(&temp.path().join("s.sqlite"), Some(Path::new("r")), true).unwrap();
        let files = store.export(&temp.path().join("lut"), false, None).unwrap();
        assert_eq!(files.len(), 2);
        assert!(temp.path().join("lut/rpf9-hash64.lut").is_file());
    }
}
