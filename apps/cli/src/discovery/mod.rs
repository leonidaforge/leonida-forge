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
mod structured;
mod walk;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use clap::Subcommand;
use lforge_rage9::rpf::names::{Class, Key, Lut};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::CliError;
use store::{DOCUMENT_SCHEMA, Namespace, Stats, Store};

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
        /// Write the name tables here when the scan ends
        #[arg(long)]
        lut: Option<PathBuf>,
        /// Directory holding the tables to compare against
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
        /// Rows of one archive read at the same time
        #[arg(long, default_value_t = 1)]
        jobs: usize,
        /// Largest payload parsed as a document
        #[arg(long, default_value_t = 64 * 1024 * 1024)]
        max_document_bytes: u64,
        /// Largest payload read whole so its decoded structures can be read
        #[arg(long, default_value_t = 64 * 1024 * 1024)]
        max_structured_bytes: u64,
        /// Collect hashes only, without scanning a single string
        #[arg(long)]
        hashes_only: bool,
        #[arg(long, default_value_t = 100_000)]
        max_strings: usize,
        /// Print the final summary as JSON
        #[arg(long)]
        json: bool,
    },
    /// List the installation inventory and what each file was classified as
    Inventory {
        /// The files under this path, classified by content
        #[arg(long)]
        path: Option<PathBuf>,
        /// Read the persisted inventory of this state instead
        #[arg(long)]
        state: Option<PathBuf>,
        /// Directory levels searched for root files
        #[arg(long, default_value_t = 32)]
        max_directory_depth: usize,
        #[arg(long, default_value_t = 100_000)]
        max_archives: u64,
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
        /// Add the tables in this directory first
        #[arg(long)]
        merge: Option<PathBuf>,
        #[arg(long)]
        overwrite: bool,
        #[arg(long)]
        json: bool,
    },
    /// Record keys and names that this installation did not produce
    Import {
        #[arg(long)]
        state: PathBuf,
        /// One JSON object per line: text, namespace (hash64 or key32) and hash
        #[arg(long)]
        records: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Replay payload files through the pipeline and time each stage
    Bench {
        /// Directory of payload files, replayed in name order
        #[arg(long)]
        payloads: PathBuf,
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        temp: PathBuf,
        /// Stop after this many payloads; 0 reads all of them
        #[arg(long, default_value_t = 0)]
        limit: usize,
        /// Largest decoded entry that is scanned
        #[arg(long, default_value_t = 512 * 1024 * 1024)]
        max_entry_bytes: u64,
        /// Largest payload parsed as a document
        #[arg(long, default_value_t = 64 * 1024 * 1024)]
        max_document_bytes: u64,
        /// Largest payload read whole so its decoded structures can be read
        #[arg(long, default_value_t = 64 * 1024 * 1024)]
        max_structured_bytes: u64,
        #[arg(long, default_value_t = 100_000)]
        max_strings: usize,
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: Command) -> Result<(), CliError> {
    let json = command.json();
    match dispatch(command) {
        Ok(()) => Ok(()),
        Err(failure) => {
            // One document per invocation: a command that wrote its report
            // before failing must not be followed by a second one, because a
            // reader of stdout would then have two JSON values to parse.
            if json && !failure.reported {
                print_json(&json!({
                    "schema": DOCUMENT_SCHEMA,
                    "kind": "error",
                    "error": failure.error.message,
                }))?;
            }
            Err(failure.error)
        }
    }
}

/// A command failure, and whether the command already wrote its report.
struct Failure {
    error: CliError,
    reported: bool,
}

impl Failure {
    fn failed(message: impl Into<String>) -> Self {
        CliError::failure(message).into()
    }

    fn partial(message: impl Into<String>) -> Self {
        CliError::partial(message).into()
    }

    /// Marks that the command wrote its report before returning this.
    fn reported(self) -> Self {
        Self {
            reported: true,
            ..self
        }
    }
}

impl From<CliError> for Failure {
    fn from(error: CliError) -> Self {
        Self {
            error,
            reported: false,
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        CliError::failure(message).into()
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        CliError::failure(message).into()
    }
}

impl Command {
    fn json(&self) -> bool {
        match self {
            Command::Scan { json, .. }
            | Command::Status { json, .. }
            | Command::Failures { json, .. }
            | Command::Retry { json, .. }
            | Command::Reconcile { json, .. }
            | Command::Export { json, .. }
            | Command::Import { json, .. }
            | Command::Bench { json, .. }
            | Command::Inventory { json, .. } => *json,
        }
    }
}

fn dispatch(command: Command) -> Result<(), Failure> {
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
            jobs,
            max_document_bytes,
            max_structured_bytes,
            hashes_only,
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
                jobs: jobs.max(1),
                scan: scan::ScanLimits {
                    max_document_bytes,
                    max_structured_bytes,
                    hashes_only,
                    max_strings,
                    ..scan::ScanLimits::default()
                },
            },
            max_directory_depth,
            json,
        ),
        Command::Inventory {
            path,
            state,
            max_directory_depth,
            max_archives,
            json,
        } => inventory(
            path.as_deref(),
            state.as_deref(),
            max_directory_depth,
            max_archives,
            json,
        )
        .map_err(Failure::from),
        Command::Status { state, json } => status(&state, json).map_err(Failure::from),
        Command::Failures { state, limit, json } => {
            failures(&state, limit, json).map_err(Failure::from)
        }
        Command::Retry { state, json } => retry(&state, json).map_err(Failure::from),
        Command::Reconcile { state, json } => reconcile(&state, json).map_err(Failure::from),
        Command::Export {
            state,
            output,
            merge,
            overwrite,
            json,
        } => export(&state, &output, merge.as_deref(), overwrite, json).map_err(Failure::from),
        Command::Import {
            state,
            records,
            json,
        } => import(&state, &records, json).map_err(Failure::from),
        Command::Bench {
            payloads,
            state,
            temp,
            limit,
            max_entry_bytes,
            max_document_bytes,
            max_structured_bytes,
            max_strings,
            json,
        } => bench(
            &payloads,
            &state,
            &temp,
            limit,
            scan::ScanLimits {
                max_document_bytes,
                max_structured_bytes,
                max_strings,
                ..scan::ScanLimits::default()
            },
            max_entry_bytes,
            json,
        )
        .map_err(Failure::from),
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
) -> Result<(), Failure> {
    let baseline_dir = baseline;
    let baseline = match baseline {
        Some(directory) => Some(read_baseline(directory)?),
        None => None,
    };
    let started = Instant::now();
    let mut store = Store::open(
        state,
        arguments.first().map(PathBuf::as_path),
        new_run,
        true,
    )?;
    if let Some(baseline) = &baseline {
        let keys: Vec<Key> = baseline.keys.iter().copied().collect();
        store.add_baseline(&keys)?;
    }
    let cancel = AtomicBool::new(false);
    // One input row per argument, so a later invocation can tell which
    // arguments were analysed and which were not.
    let mut inputs: Vec<Input> = Vec::new();
    let mut roots = BTreeSet::new();
    for argument in arguments {
        let (found, cut) =
            walk::discover_roots(argument, max_directory_depth, limits.max_archives, &cancel)?;
        inputs.push(Input {
            argument: argument.to_string_lossy().into_owned(),
            files: found
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            truncated: cut,
            directory: argument.is_dir(),
        });
        roots.extend(found);
    }
    let roots: Vec<PathBuf> = roots.into_iter().collect();
    // One inventory row per root file, written before any of them is scanned,
    // so a file that the walk has not reached yet is still in the inventory
    // with its kind and its identity.
    let specs: Vec<store::RootSpec> = roots
        .iter()
        .map(|path| store::RootSpec {
            path: path.to_string_lossy().into_owned(),
            kind: walk::kind_of(path),
            size: fs::metadata(path).ok().map(|meta| meta.len()),
            mtime: fs::metadata(path)
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_secs() as i64),
        })
        .collect();
    let discovered_truncated = inputs.iter().any(|input| input.truncated);
    store.record_roots(&specs, !discovered_truncated)?;
    let temp_root = temp.join(format!("run-{}", store.run().id));
    fs::create_dir_all(&temp_root)
        .map_err(|err| format!("cannot create {}: {err}", temp_root.display()))?;
    let cleaned = clean_completed(&store, &temp_root)?;
    let run = store.run().clone();
    eprintln!(
        "run {}: {} ({} archives under {} input(s))",
        run.id,
        run.root,
        roots.len(),
        inputs.len()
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
        let progress = walker.progress();
        eprintln!(
            "progress:  {} archives, {} nested, {} entries, {}",
            progress.archives_started,
            progress.nested_archives,
            progress.entries,
            human_bytes(progress.bytes)
        );
    }
    let progress = walker.progress().clone();
    walker.finish_active()?;
    drop(walker);
    // Each root file carries the outcome of its own scan. A file the walk did
    // not reach keeps the `pending` status the inventory gave it, so an
    // interrupted run cannot look complete.
    for path in &roots {
        let logical = path.to_string_lossy().into_owned();
        if let Some(status) = store.archive_status(&logical)? {
            store.mark_root(&logical, &status, None)?;
        }
    }
    let matched = store.reconcile(true)?;
    store.add_excluded_short(progress.excluded_short)?;
    let stats = store.stats()?;
    let roots_complete = stats.roots == stats.roots_complete;
    let visited_everything = !cancelled
        && stopped.is_none()
        && !discovered_truncated
        && roots_complete
        && stats.archives_pending == 0
        && stats.archives_failed == 0;
    // A run that visited every entry but could not read some of them is not
    // complete: the difference is the answer to "was this installation
    // covered", so it must not hide behind one status.
    let complete = visited_everything && stats.failures == 0;
    let run_status = if cancelled {
        "cancelled"
    } else if complete {
        "complete"
    } else if visited_everything {
        "complete_with_failures"
    } else {
        "incomplete"
    };
    store.finish_run(run_status)?;
    let mut exported = Vec::new();
    if let Some(directory) = lut {
        exported = store.export(directory, overwrite, baseline_dir)?;
    }
    let invocation = Invocation {
        seconds: started.elapsed().as_secs_f64(),
        archives_started: progress.archives_started,
        entries: progress.entries,
        bytes: progress.bytes,
        extract_seconds: progress.extract_seconds,
        wide_seconds: progress.wide_seconds,
        persist_seconds: progress.persist_seconds,
    };
    let document = summary(
        &store,
        &stats,
        &inputs,
        discovered_truncated,
        matched,
        &temp_root,
        cleaned,
        &exported,
        baseline.as_ref(),
        invocation,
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
        Err(Failure::failed(format!("the scan stopped: {reason}")).reported())
    } else if visited_everything {
        // Partial completion: the installation was covered, but some entries
        // could not be read, so the export is incomplete.
        Err(Failure::partial(format!(
            "the scan is complete with failures: {} unreadable entries, {} archives with \
             failures; publish only a partial export",
            stats.failures, stats.archives_with_failures
        ))
        .reported())
    } else {
        Err(Failure::partial(format!(
            "the scan is incomplete: {} inputs complete of {}, {} archives pending, {} failed, \
             discovery truncated: {}",
            stats.roots_complete,
            stats.roots,
            stats.archives_pending,
            stats.archives_failed,
            discovered_truncated
        ))
        .reported())
    }
}

/// One path the invocation was asked to analyse.
#[derive(Debug, Clone)]
struct Input {
    argument: String,
    /// Every regular file the walk found under this argument.
    files: Vec<String>,
    truncated: bool,
    directory: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct Invocation {
    seconds: f64,
    archives_started: u64,
    entries: u64,
    bytes: u64,
    /// Summed time in the format-aware extraction, over every payload.
    extract_seconds: f64,
    /// Summed time in the UTF-16 passes over binary payloads.
    wide_seconds: f64,
    /// Summed time writing candidates to the state.
    persist_seconds: f64,
}

/// Replays payload files through the production scan path and times each
/// stage, so a throughput claim rests on measured bytes rather than on the
/// counters of an earlier invocation.
#[allow(clippy::too_many_arguments)]
fn bench(
    payloads: &Path,
    state: &Path,
    temp: &Path,
    limit: usize,
    limits: scan::ScanLimits,
    max_entry_bytes: u64,
    json: bool,
) -> Result<(), String> {
    let mut paths: Vec<PathBuf> = fs::read_dir(payloads)
        .map_err(|err| format!("cannot read {}: {err}", payloads.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    if limit > 0 {
        paths.truncate(limit);
    }
    if paths.is_empty() {
        return Err(format!("{} holds no payload files", payloads.display()));
    }
    fs::create_dir_all(temp).map_err(|err| format!("cannot create {}: {err}", temp.display()))?;
    let started = Instant::now();
    let mut store = Store::open(state, Some(Path::new("bench")), true, true)?;
    let (archive, _) = store.ensure_archive("bench", "bench", 0, None, true, None)?;
    store.begin_archive(archive)?;
    let cancel = AtomicBool::new(false);
    let mut seconds = BenchSeconds::default();
    let mut totals = BenchTotals::default();
    let mut failures = 0u64;
    for (ordinal, path) in paths.iter().enumerate() {
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_string);
        let size = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        let entry = store.record_entry(
            archive,
            ordinal as i64,
            "payload",
            None,
            None,
            &path.display().to_string(),
            Some(size),
        )?;
        if size > max_entry_bytes {
            failures += 1;
            store.finish_entry(
                entry,
                store::status::FAILED,
                Some("limit"),
                Some(&format!(
                    "the payload is {size} bytes, more than the {max_entry_bytes} byte limit"
                )),
                0,
                0,
                0,
                0,
                None,
            )?;
            continue;
        }
        let mut file =
            fs::File::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
        let mut input = scan::Input::File {
            file: &mut file,
            remaining: size,
        };
        let reading = Instant::now();
        let prefix = scan::read_prefix(&mut input, &cancel)?;
        seconds.read += reading.elapsed().as_secs_f64();
        match scan::scan_input(
            &mut scan::StoreSink::new(&mut store, entry),
            &mut input,
            prefix,
            Some(size),
            extension.as_deref(),
            limits,
            &[],
            None,
            &cancel,
        ) {
            Ok(outcome) => {
                totals.payloads += 1;
                totals.bytes += outcome.bytes;
                totals.strings += outcome.strings;
                totals.rejected += outcome.rejected;
                totals.hashes += outcome.hashes;
                seconds.extract += outcome.extract_seconds;
                seconds.persist += outcome.persist_seconds;
                store.finish_entry(
                    entry,
                    store::status::SCANNED,
                    outcome.stage,
                    outcome.reason.as_deref(),
                    outcome.strings,
                    outcome.hashes,
                    outcome.rejected,
                    outcome.bytes,
                    Some(&outcome.format),
                )?;
            }
            Err((stage, reason)) => {
                failures += 1;
                store.finish_entry(
                    entry,
                    store::status::FAILED,
                    Some(stage),
                    Some(&reason),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
            }
        }
    }
    let flushing = Instant::now();
    let flushed = store.flush()?;
    seconds.flush = flushing.elapsed().as_secs_f64();
    let matching = Instant::now();
    let matched = store.reconcile(true)?;
    seconds.reconcile = matching.elapsed().as_secs_f64();
    seconds.total = started.elapsed().as_secs_f64();
    store.finish_archive(
        archive,
        store::status::COMPLETE,
        None,
        totals.payloads,
        totals.bytes,
    )?;
    let database_bytes = state_size(state);
    let document = json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "bench",
        "payloads": totals.payloads,
        "failed_payloads": failures,
        "bytes": totals.bytes,
        "strings": totals.strings,
        "rejected": totals.rejected,
        "hashes": totals.hashes,
        "new_candidates": flushed.new_candidates,
        "new_keys": flushed.new_matches,
        "occurrences": flushed.occurrences,
        "new_hashes": flushed.new_hashes,
        "matches": matched,
        "seconds": {
            "read": seconds.read,
            "extract": seconds.extract,
            "persist": seconds.persist,
            "flush": seconds.flush,
            "reconcile": seconds.reconcile,
            "total": seconds.total,
        },
        "throughput": {
            "bytes_per_second": ratio(totals.bytes as f64, seconds.total),
            "strings_per_second": ratio(totals.strings as f64, seconds.total),
            "payloads_per_second": ratio(totals.payloads as f64, seconds.total),
        },
        "database_bytes": database_bytes,
    });
    if json {
        print_json(&document)?;
    } else {
        println!(
            "replayed {} payloads, {}, {} strings ({} rejected), {} hashes",
            totals.payloads,
            human_bytes(totals.bytes),
            totals.strings,
            totals.rejected,
            totals.hashes
        );
        println!(
            "seconds:    read {:.2}, extract {:.2}, persist {:.2}, flush {:.2}, reconcile {:.2}, \
             total {:.2}",
            seconds.read,
            seconds.extract,
            seconds.persist,
            seconds.flush,
            seconds.reconcile,
            seconds.total
        );
        println!(
            "throughput: {}/s of decoded payload, {} strings/s, database {}",
            human_bytes(ratio(totals.bytes as f64, seconds.total) as u64),
            ratio(totals.strings as f64, seconds.total) as u64,
            human_bytes(database_bytes)
        );
    }
    Ok(())
}

#[derive(Debug, Default)]
struct BenchSeconds {
    read: f64,
    extract: f64,
    persist: f64,
    flush: f64,
    reconcile: f64,
    total: f64,
}

#[derive(Debug, Default)]
struct BenchTotals {
    payloads: u64,
    bytes: u64,
    strings: u64,
    rejected: u64,
    hashes: u64,
}

fn ratio(value: f64, seconds: f64) -> f64 {
    if seconds > 0.0 { value / seconds } else { 0.0 }
}

/// The state file with its write-ahead log and shared-memory index.
fn state_size(state: &Path) -> u64 {
    let mut total = 0;
    for suffix in ["", "-wal", "-shm"] {
        let path = if suffix.is_empty() {
            state.to_path_buf()
        } else {
            PathBuf::from(format!("{}{suffix}", state.display()))
        };
        total += fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    }
    total
}

fn status(state: &Path, json: bool) -> Result<(), String> {
    let store = Store::open(state, None, false, false)?;
    let stats = store.stats()?;
    let roots = store.roots()?;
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
            "active_seconds": run.active_seconds,
            "inventory_complete": run.inventory_complete,
        },
        "complete": run.status == "complete",
        "roots": roots.iter().map(|root| json!({
            "path": root.path,
            "kind": root.kind,
            "size": root.size,
            "mtime": root.mtime,
            "status": root.status,
            "reason": root.reason,
        })).collect::<Vec<_>>(),
        "stats": stats_json(&stats),
    });
    if json {
        print_json(&document)?;
    } else {
        println!("run:        {} ({})", run.id, run.root);
        println!("state:      {}", run.status);
        println!(
            "active:     {:.1} s, inventory complete: {}",
            run.active_seconds, run.inventory_complete
        );
        for root in &roots {
            println!(
                "input:      {} [{}]{}",
                root.path,
                root.status,
                root.reason
                    .as_deref()
                    .map(|reason| format!(": {reason}"))
                    .unwrap_or_default()
            );
        }
        print_stats(&stats);
    }
    Ok(())
}

fn failures(state: &Path, limit: usize, json: bool) -> Result<(), String> {
    let store = Store::open(state, None, false, false)?;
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

/// Lists what the installation holds, either by walking a path now or by
/// reading the inventory a run persisted before it scanned anything.
///
/// The kind of each file comes from its content, not from its extension: the
/// archive readers answer first, then the PE reader, and anything else is a
/// file. Walking does not write to a state file, so an inventory can be taken
/// while a scan is running.
fn inventory(
    path: Option<&Path>,
    state: Option<&Path>,
    max_directory_depth: usize,
    max_archives: u64,
    json: bool,
) -> Result<(), String> {
    let (source, files) = match (path, state) {
        (Some(path), None) => {
            let cancel = AtomicBool::new(false);
            let (files, truncated) =
                walk::discover_roots(path, max_directory_depth, max_archives, &cancel)?;
            let files: Vec<Value> = files
                .iter()
                .map(|file| {
                    json!({
                        "path": file.to_string_lossy(),
                        "kind": walk::kind_of(file),
                        "size": fs::metadata(file).map(|meta| meta.len()).ok(),
                    })
                })
                .collect();
            (
                json!({
                    "path": path.to_string_lossy(),
                    "truncated": truncated,
                }),
                files,
            )
        }
        (None, Some(state)) => {
            let store = Store::open(state, None, false, false)?;
            let files: Vec<Value> = store
                .roots()?
                .into_iter()
                .map(|root| {
                    json!({
                        "path": root.path,
                        "kind": root.kind,
                        "size": root.size,
                        "status": root.status,
                        "reason": root.reason,
                    })
                })
                .collect();
            (
                json!({
                    "state": state.to_string_lossy(),
                    "inventory_complete": store.run().inventory_complete,
                }),
                files,
            )
        }
        (Some(_), Some(_)) => {
            return Err("give either --path or --state, not both".to_string());
        }
        (None, None) => {
            return Err("give --path to walk a directory or --state to read a run".to_string());
        }
    };
    let mut by_kind: BTreeMap<&str, u64> = BTreeMap::new();
    for file in &files {
        if let Some(kind) = file["kind"].as_str() {
            *by_kind.entry(kind_key(kind)).or_default() += 1;
        }
    }
    let total: u64 = files.iter().filter_map(|file| file["size"].as_u64()).sum();
    let document = json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "inventory",
        "source": source,
        "files": files.len(),
        "bytes": total,
        "by_kind": by_kind,
        "entries": files,
    });
    if json {
        print_json(&document)?;
    } else {
        println!("source:     {source}");
        for (kind, count) in &by_kind {
            println!("{kind:<10}  {count}");
        }
        println!("files:      {}", files.len());
        println!("bytes:      {}", human_bytes(total));
    }
    Ok(())
}

/// The label an inventory counts a kind under. `kind_of` returns a static
/// string, so this only exists to keep the counter keyed by the label itself.
fn kind_key(kind: &str) -> &str {
    kind
}

fn retry(state: &Path, json: bool) -> Result<(), String> {
    let mut store = Store::open(state, None, false, true)?;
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
    let mut store = Store::open(state, None, false, true)?;
    let added = store.reconcile(true)?;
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

/// Records keys and names that this installation did not produce.
///
/// The input is one JSON object per line: `{"text": ..., "namespace": ...,
/// "hash": "0x..."}`. A line whose namespace is not one of ours is counted and
/// skipped rather than guessed at.
fn import(state: &Path, records: &Path, json_out: bool) -> Result<(), String> {
    let body = fs::read_to_string(records)
        .map_err(|err| format!("cannot read {}: {err}", records.display()))?;
    let mut parsed = Vec::new();
    let mut skipped = 0u64;
    for (index, line) in body.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let record: Value =
            serde_json::from_str(line).map_err(|err| format!("line {}: {err}", index + 1))?;
        let Some(text) = record["text"].as_str().filter(|text| !text.is_empty()) else {
            skipped += 1;
            continue;
        };
        let namespace = match record["namespace"].as_str() {
            Some("hash64") => Namespace::Known(Class::Hash64),
            Some("key32") => Namespace::Known(Class::Key32),
            Some("metadata32") => Namespace::Metadata32,
            _ => {
                skipped += 1;
                continue;
            }
        };
        let Some(value) = record["hash"].as_str().and_then(parse_hash_text) else {
            skipped += 1;
            continue;
        };
        if namespace.width() < 64 && value > u64::from(u32::MAX) {
            skipped += 1;
            continue;
        }
        parsed.push(store::ExternalRecord {
            text: text.to_string(),
            namespace,
            value,
        });
    }
    let mut store = Store::open(state, None, false, true)?;
    let counts = store.import_records(&parsed)?;
    let stats = store.stats()?;
    let document = json!({
        "schema": DOCUMENT_SCHEMA,
        "kind": "import",
        "records": counts.records,
        "skipped": skipped,
        "unheld_keys": counts.unknown,
        "observed_keys": counts.observed,
        "new_texts": counts.new_texts,
        "consistent": counts.consistent,
        "matches": counts.matches,
        "stats": stats_json(&stats),
    });
    if json_out {
        print_json(&document)?;
    } else {
        println!(
            "imported {} record(s): {} new texts, {} values the installation holds, {} it does \
             not, {} consistent with our functions, {counts_matches} new match record(s), \
             {skipped} skipped",
            counts.records,
            counts.new_texts,
            counts.observed,
            counts.unknown,
            counts.consistent,
            counts_matches = counts.matches
        );
        print_stats(&stats);
    }
    Ok(())
}

/// The number a `0x`-prefixed hexadecimal literal holds.
fn parse_hash_text(text: &str) -> Option<u64> {
    let body = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    (!body.is_empty() && body.len() <= 16)
        .then(|| u64::from_str_radix(body, 16).ok())
        .flatten()
}

fn export(
    state: &Path,
    output_dir: &Path,
    merge: Option<&Path>,
    overwrite: bool,
    json: bool,
) -> Result<(), String> {
    let store = Store::open(state, None, false, false)?;
    let files = store.export(output_dir, overwrite, merge)?;
    let values: Vec<Value> = files
        .iter()
        .map(|file| {
            json!({
                "path": file.path,
                "namespace": file.namespace,
                "algorithm": file.algorithm,
                "keys": file.keys,
                "named_keys": file.named_keys,
                "name_records": file.name_records,
                "string_records": file.string_records,
                "unnamed": file.unnamed,
                "ambiguous_keys": file.ambiguous_keys,
                "collision_keys": file.collision_keys,
                "invalid_filenames": file.invalid_filenames,
                "unused_variants": file.unused_variants,
                "unsafe_texts": file.unsafe_texts,
                "uses": file.by_use,
                "rejected": file.rejected,
                "concatenated": file.concatenated,
                "duplicates": file.duplicates,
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
                "{}: {} keys ({} with text: {} name records, {} string records; {} unnamed; \
                 {} ambiguous, {} collisions)",
                file.path,
                file.keys,
                file.named_keys,
                file.name_records,
                file.string_records,
                file.unnamed,
                file.ambiguous_keys,
                file.collision_keys
            );
            if file.invalid_filenames > 0 || file.unsafe_texts > 0 {
                println!(
                    "  excluded: {} invalid filenames, {} unsafe texts, {} unused variants",
                    file.invalid_filenames, file.unsafe_texts, file.unused_variants
                );
            }
            let uses: Vec<String> = ["filename", "identifier", "text", "unknown"]
                .into_iter()
                .filter_map(|word| file.by_use.get(word).map(|count| format!("{word} {count}")))
                .collect();
            println!("  uses: {}", uses.join(", "));
            if file.rejected > 0 {
                println!(
                    "  rejected: {} text(s) that do not reproduce their key or do not fit a line",
                    file.rejected
                );
            }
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
    inputs: &[Input],
    discovery_truncated: bool,
    matched: u64,
    temp_root: &Path,
    cleaned: u64,
    exported: &[store::ExportFile],
    baseline: Option<&Baseline>,
    invocation: Invocation,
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
            "active_seconds": run.active_seconds,
            "inventory_complete": run.inventory_complete,
        },
        "discovery": {
            "inputs": inputs.iter().map(|input| json!({
                "path": input.argument,
                "kind": if input.directory { "directory" } else { "path" },
                "files": input.files.len(),
                "truncated": input.truncated,
            })).collect::<Vec<_>>(),
            "directory_walk_truncated": discovery_truncated,
            "stopped": stopped,
            "seconds": invocation.seconds,
            "scan_seconds": {
                "extract": invocation.extract_seconds,
                "wide": invocation.wide_seconds,
                "persist": invocation.persist_seconds,
                "flush": store.flush_seconds(),
            },
            "archives_started": invocation.archives_started,
            "archives_per_second": if invocation.seconds > 0.0 {
                (invocation.archives_started as f64 / invocation.seconds) as u64
            } else { 0 },
            "bytes_per_second": if invocation.seconds > 0.0 {
                (invocation.bytes as f64 / invocation.seconds) as u64
            } else { 0 },
            "entries_per_second": if invocation.seconds > 0.0 {
                (invocation.entries as f64 / invocation.seconds) as u64
            } else { 0 },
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
            "algorithm": file.algorithm,
            "keys": file.keys,
            "named_keys": file.named_keys,
            "name_records": file.name_records,
            "string_records": file.string_records,
            "unnamed": file.unnamed,
            "ambiguous_keys": file.ambiguous_keys,
            "collision_keys": file.collision_keys,
            "invalid_filenames": file.invalid_filenames,
            "unused_variants": file.unused_variants,
            "unsafe_texts": file.unsafe_texts,
            "concatenated": file.concatenated,
            "duplicates": file.duplicates,
        })).collect::<Vec<_>>(),
    }))
}

#[derive(Debug, Default)]
struct Baseline {
    keys: BTreeSet<Key>,
    named: BTreeSet<Key>,
    unnamed: BTreeSet<Key>,
    files: Vec<BaselineFile>,
}

/// One baseline file as it was read: what it held and its content digest.
#[derive(Debug, Clone)]
struct BaselineFile {
    name: String,
    version: u8,
    records: usize,
    sha256: String,
}

fn read_baseline(directory: &Path) -> Result<Baseline, String> {
    if !directory.is_dir() {
        return Err(format!(
            "{} is not a directory holding name tables",
            directory.display()
        ));
    }
    let mut baseline = Baseline::default();
    for name in Class::ALL.map(Class::lut_file) {
        let path = directory.join(name);
        if !path.is_file() {
            continue;
        }
        let bytes = fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        let digest = Sha256::digest(&bytes);
        let lut = Lut::parse(&bytes).map_err(|err| format!("{}: {err}", path.display()))?;
        for entry in lut.entries() {
            baseline.keys.insert(entry.hash);
            baseline.named.insert(entry.hash);
        }
        for string in lut.strings() {
            baseline.keys.insert(string.hash);
        }
        baseline.unnamed.extend(lut.unnamed().iter().copied());
        baseline.keys.extend(lut.unnamed().iter().copied());
        baseline.files.push(BaselineFile {
            name: name.to_string(),
            version: if !lut.strings().is_empty() {
                3
            } else if !lut.unnamed().is_empty() {
                2
            } else {
                1
            },
            records: lut.entries().len() + lut.strings().len() + lut.unnamed().len(),
            sha256: digest.iter().map(|byte| format!("{byte:02x}")).collect(),
        });
    }
    if baseline.keys.is_empty() && baseline.unnamed.is_empty() {
        return Err(format!(
            "{} holds no table named after a hash algorithm",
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
    let unresolved = store.unmatched_keys()?.len();
    Ok(json!({
        "keys": baseline.keys.len(),
        "named": baseline.named.len(),
        "unnamed": baseline.unnamed.len(),
        "files": baseline.files.iter().map(|file| json!({
            "name": file.name,
            "version": file.version,
            "records": file.records,
            "sha256": file.sha256,
        })).collect::<Vec<_>>(),
        "known_hashes_encountered": discovered.intersection(&baseline.keys).count(),
        "new_hashes": discovered.difference(&baseline.keys).count(),
        "previously_unresolved_resolved": named.intersection(&baseline.unnamed).count(),
        "still_unresolved": unresolved,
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
        "roots": {
            "total": stats.roots,
            "complete": stats.roots_complete,
            "failed": stats.roots_failed,
        },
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
            "baseline_keys": stats.baseline_keys,
            "unclassified_values": stats.unclassified_values,
            "candidate_keys": stats.candidate_keys,
            "by_method": stats.hashes_by_method,
            "by_confidence": stats.hashes_by_confidence,
            "resolved": stats.resolved_hashes,
            "unresolved": stats.unresolved_hashes,
            "metadata32": {
                "unique": stats.metadata_hashes,
                "matched": stats.metadata_matched,
            },
        },
        "strings": {
            "unique": stats.strings,
            "path_like": stats.path_like_strings,
            "matched": stats.matched_strings,
            "rejected": stats.strings_rejected,
            "excluded_short": stats.excluded_short,
        },
        "matches": {
            "records": stats.matches,
            "keys": stats.matched_keys,
            "baseline_keys": stats.matched_baseline_keys,
            "named_keys": stats.named_keys,
            "filename_keys": stats.filename_keys,
            "string_keys": stats.string_keys,
            "unnamed_keys": stats.unnamed_keys,
            "name_records": stats.name_records,
            "string_records": stats.string_records,
            "ambiguous_keys": stats.ambiguous_keys,
            "collision_keys": stats.collisions,
        },
        "failures": stats.failures,
    })
}

fn print_stats(stats: &Stats) {
    println!(
        "inputs:     {} total, {} complete, {} failed",
        stats.roots, stats.roots_complete, stats.roots_failed
    );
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
        "hashes:     {} occurrences, {} unique ({} hash64, {} key32), {} baseline, \
         {} candidate, {} unclassified values, {} resolved, {} unresolved",
        stats.hashes,
        stats.unique_hashes,
        stats.unique_hash64,
        stats.unique_key32,
        stats.baseline_keys,
        stats.candidate_keys,
        stats.unclassified_values,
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
        "strings:    {} unique, {} path-like, {} matched, {} runs rejected by the shape policy",
        stats.strings, stats.path_like_strings, stats.matched_strings, stats.strings_rejected
    );
    println!(
        "matches:    {} records, {} keys ({} named: {} filename, {} string; {} unnamed; \
         {} ambiguous, {} collisions)",
        stats.matches,
        stats.matched_keys,
        stats.named_keys,
        stats.filename_keys,
        stats.string_keys,
        stats.unnamed_keys,
        stats.ambiguous_keys,
        stats.collisions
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
        "discovery:  {} inputs, directory walk truncated: {}",
        document["discovery"]["inputs"]
            .as_array()
            .map(|inputs| inputs.len())
            .unwrap_or(0),
        document["discovery"]["directory_walk_truncated"]
    );
    println!(
        "time:       {:.1} s total, {:.1} s extracting, {:.1} s in wide text, {:.1} s persisting \
         ({:.1} s writing), {:.1} s elsewhere",
        document["discovery"]["seconds"].as_f64().unwrap_or(0.0),
        document["discovery"]["scan_seconds"]["extract"]
            .as_f64()
            .unwrap_or(0.0),
        document["discovery"]["scan_seconds"]["wide"]
            .as_f64()
            .unwrap_or(0.0),
        document["discovery"]["scan_seconds"]["persist"]
            .as_f64()
            .unwrap_or(0.0),
        document["discovery"]["scan_seconds"]["flush"]
            .as_f64()
            .unwrap_or(0.0),
        (document["discovery"]["seconds"].as_f64().unwrap_or(0.0)
            - document["discovery"]["scan_seconds"]["extract"]
                .as_f64()
                .unwrap_or(0.0)
            - document["discovery"]["scan_seconds"]["wide"]
                .as_f64()
                .unwrap_or(0.0)
            - document["discovery"]["scan_seconds"]["persist"]
                .as_f64()
                .unwrap_or(0.0))
    );
    for file in document["export"].as_array().into_iter().flatten() {
        println!(
            "export:     {} ({} keys: {} with text, {} unnamed)",
            file["path"].as_str().unwrap_or("?"),
            file["keys"],
            file["named_keys"],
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
        let store = Store::open(
            &temp.path().join("s.sqlite"),
            Some(Path::new("r")),
            true,
            true,
        )
        .unwrap();
        let files = store.export(&temp.path().join("lut"), false, None).unwrap();
        assert_eq!(files.len(), 3);
        assert!(temp.path().join("lut/murmur3-x64-128.lut").is_file());
    }
}
