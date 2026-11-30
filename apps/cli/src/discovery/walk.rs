//! Recursive installation traversal.
//!
//! A directory is searched for every regular file. Each one is classified by
//! its content, never by its name alone: an archive reader gets the first
//! look, then the PE reader, and anything else is scanned as a file. Inside an
//! archive every entry is processed, and an entry whose decoded payload is
//! itself a valid archive is entered: the format is established from the
//! bytes, never from the entry's name. The logical path keeps the whole
//! relationship, for example `D:\GTA VI\levels.rpf!/row:12`.
//!
//! A PE image is treated as a container whose entries are its file-backed
//! regions: headers, each section's raw data, the gaps between them and the
//! overlay past the last one. That way an executable is scanned over every
//! byte the file actually stores, and no stored byte is skipped because of a
//! section name.
//!
//! Each source owns one directory under the run's temporary root. It holds the
//! payloads that must be materialised to be reopened, and is removed once the
//! source's findings are committed. A failed source keeps its directory: a
//! rescan replaces it.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use lforge_binary::Source;
use lforge_binary::pe::ExecutableView;
use lforge_core::archive::{self, Format, Identified};
use lforge_core::zip as zip_archive;
use lforge_rage9::rpf::metadata::{ChunkTable, Entry, Error as MetadataError, Payload};
use lforge_rage9::rpf::names::{Class, Key};

use super::scan::{self, Input, ScanLimits};
use super::store::{InputIdentity, NewHash, Store, status};
use crate::native::{self, Alternates};

/// The metadata area one archive may have.
const MAX_METADATA: u64 = 256 * 1024 * 1024;
/// Entries one archive may expose.
const MAX_ARCHIVE_ENTRIES: u64 = 1 << 20;
/// Entries between progress lines while one archive is read.
const PROGRESS_ENTRIES: u64 = 10_000;

/// Caps one traversal.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Archives in one chain, counting the root.
    pub max_depth: usize,
    /// Archives opened in the whole run.
    pub max_archives: u64,
    /// Entries recorded in the whole run.
    pub max_entries: u64,
    /// Largest decoded entry that is scanned.
    pub max_entry_bytes: u64,
    /// Rows read at the same time within one archive.
    pub jobs: usize,
    pub scan: ScanLimits,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: 16,
            max_archives: 100_000,
            max_entries: 5_000_000,
            max_entry_bytes: 512 * 1024 * 1024,
            jobs: 1,
            scan: ScanLimits::default(),
        }
    }
}

impl Limits {
    fn entries_reached(&self, entries: u64) -> bool {
        entries >= self.max_entries
    }

    fn entry_limit(&self) -> String {
        format!("the entry limit of {} was reached", self.max_entries)
    }
}

/// What a source turned out to be, decided from its content.
#[derive(Debug, Clone)]
enum Plan {
    Archive(Format),
    /// A PE image, scanned as one entry per file-backed region.
    Executable,
    /// A file no archive reader accepted, scanned as one entry.
    File,
    /// An archive reader recognised the format and refused the structure.
    Unreadable(String),
}

impl Plan {
    fn name(&self) -> &'static str {
        match self {
            Plan::Archive(Format::Rpf9) => "rpf9",
            Plan::Archive(Format::Zip) => "zip",
            Plan::Executable => "pe",
            Plan::File => "file",
            Plan::Unreadable(_) => "unknown",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub archives_started: u64,
    pub archives_completed: u64,
    pub nested_archives: u64,
    pub entries: u64,
    pub bytes: u64,
    /// Byte runs this invocation excluded for being shorter than the scanner's
    /// minimum length. They were never candidates.
    pub excluded_short: u64,
    /// Time spent choosing a parser and reading candidates out of payload
    /// bytes, summed over every payload scanned.
    pub extract_seconds: f64,
    /// Time spent in the UTF-16 passes a binary payload needs.
    pub wide_seconds: f64,
    /// Time spent writing those candidates to the state, which the extraction
    /// time excludes.
    pub persist_seconds: f64,
    pub current_archive: String,
}

/// Why one payload could not be scanned.
#[derive(Debug)]
struct Failure {
    stage: &'static str,
    reason: String,
}

impl Failure {
    fn new(stage: &'static str, reason: impl Into<String>) -> Self {
        Self {
            stage,
            reason: reason.into(),
        }
    }

    fn cancelled() -> Self {
        Self::new("cancel", "cancelled")
    }

    fn is_cancel(&self) -> bool {
        self.stage == "cancel"
    }
}

/// The key class an RPF row type establishes for its name columns. Only the
/// types the research verified are assigned: type 0 stores a 64-bit name hash,
/// types 11, 14 and 255 a 32-bit key. Every other type stores its columns as
/// candidate keys: they are matched by width, so a name is only written when
/// the text reproduces the value, but the type does not establish the class.
fn row_class(type_id: Option<u8>) -> Option<Class> {
    match type_id {
        Some(0) => Some(Class::Hash64),
        Some(11 | 14 | 255) => Some(Class::Key32),
        _ => None,
    }
}

/// The identity of a root file, used to notice a changed input.
fn input_identity(path: &Path) -> Option<InputIdentity> {
    let metadata = fs::metadata(path).ok()?;
    let mtime = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    Some(InputIdentity {
        size: metadata.len(),
        mtime,
    })
}

pub struct Walker<'a> {
    store: &'a mut Store,
    limits: Limits,
    executable: Option<&'a Path>,
    temp_root: PathBuf,
    cancel: &'a AtomicBool,
    progress: Progress,
    /// When the time not yet recorded was last accounted for.
    active_at: std::time::Instant,
}

impl<'a> Walker<'a> {
    pub fn new(
        store: &'a mut Store,
        limits: Limits,
        executable: Option<&'a Path>,
        temp_root: &Path,
        cancel: &'a AtomicBool,
    ) -> Self {
        Self {
            store,
            limits,
            executable,
            temp_root: temp_root.to_path_buf(),
            cancel,
            progress: Progress::default(),
            active_at: std::time::Instant::now(),
        }
    }

    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// Scans one root source, named exactly as the caller gave it.
    pub fn scan_root(&mut self, path: &Path) -> Result<(), String> {
        let logical = path.to_string_lossy().into_owned();
        self.scan_source(path, &logical, 0, None)
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn note_progress(&self, logical: &str) {
        eprintln!(
            "progress:  {logical}: {} entries, {} MiB",
            self.progress.entries,
            self.progress.bytes / (1024 * 1024)
        );
    }

    /// Adds one scanned payload to the running totals. The two timings are the
    /// scan's own measurement, so an archive that spends its time persisting
    /// and one that spends it extracting can be told apart afterwards.
    fn note_scan(&mut self, found: &scan::Outcome) {
        self.progress.bytes += found.bytes;
        self.progress.excluded_short += found.excluded_short;
        self.progress.extract_seconds += found.extract_seconds;
        self.progress.wide_seconds += found.wide_seconds;
        self.progress.persist_seconds += found.persist_seconds;
    }

    fn scan_source(
        &mut self,
        path: &Path,
        logical: &str,
        depth: usize,
        parent_entry: Option<i64>,
    ) -> Result<(), String> {
        if self.cancelled() {
            return Err("cancelled".to_string());
        }
        let classified = classify(path);
        let format_name = classified.plan.name();
        // Only a root source has an identity of its own. A nested archive is
        // spooled to a temporary file whose modification time changes on every
        // run, so using it as the identity made every restart delete and re-read
        // every nested archive it touched.
        let identity = if depth == 0 {
            input_identity(path)
        } else {
            None
        };
        let (id, complete) = self.store.ensure_archive(
            logical,
            format_name,
            depth,
            parent_entry,
            depth == 0,
            identity,
        )?;
        if complete {
            return Ok(());
        }
        if self.progress.archives_started >= self.limits.max_archives {
            return Err(format!(
                "the archive limit of {} was reached",
                self.limits.max_archives
            ));
        }
        self.progress.archives_started += 1;
        self.progress.current_archive = logical.to_string();
        self.progress.nested_archives += u64::from(depth > 0);
        let plan = match classified.plan {
            Plan::Unreadable(reason) => {
                self.store
                    .finish_archive(id, status::FAILED, Some(&reason), 0, 0)?;
                eprintln!("failed:    {logical}: {reason}");
                return Ok(());
            }
            plan => plan,
        };
        // A source left in `scanning` was interrupted mid-read. Re-reading a
        // large nested archive costs hours, so keep what it stored and skip the
        // entries that already succeeded. Anything else is read from the start.
        let interrupted = self.store.archive_status(logical)?.as_deref() == Some(status::SCANNING);
        let skip = if interrupted {
            self.store.resume_archive(id)?
        } else {
            self.store.begin_archive(id)?;
            BTreeSet::new()
        };
        let temp_dir = self.temp_root.join(format!("archive-{id}"));
        if temp_dir.exists() {
            fs::remove_dir_all(&temp_dir)
                .map_err(|err| format!("cannot clear {}: {err}", temp_dir.display()))?;
        }
        fs::create_dir_all(&temp_dir)
            .map_err(|err| format!("cannot create {}: {err}", temp_dir.display()))?;
        let outcome = match plan {
            Plan::Archive(format) => match format {
                Format::Rpf9 => self.scan_rpf9(id, path, logical, depth, &temp_dir, &skip),
                Format::Zip => self.scan_zip(id, path, logical, depth, &temp_dir, &skip),
            },
            Plan::Executable => self.scan_executable(id, path, logical, depth, &temp_dir, &skip),
            Plan::File => self.scan_file(id, path, logical, depth, &temp_dir, &skip),
            Plan::Unreadable(_) => unreachable!("handled before the archive was begun"),
        };
        match outcome {
            Ok(_) => {
                let (entries, bytes, failures) = self.store.archive_totals(id)?;
                let state = if failures > 0 {
                    status::COMPLETE_WITH_FAILURES
                } else {
                    status::COMPLETE
                };
                // The archive is complete only once its findings are durable.
                // Matching is skipped when only hashes were collected: there is
                // no candidate to join against yet.
                self.store.flush()?;
                if !self.limits.scan.hashes_only {
                    // The invocation reconciles with a sweep once every archive
                    // is in, so a per-archive pass only has to cover what this
                    // archive added.
                    self.store.reconcile(false)?;
                }
                self.store.finish_archive(id, state, None, entries, bytes)?;
                self.progress.archives_completed += 1;
                if let Err(err) = fs::remove_dir_all(&temp_dir) {
                    eprintln!("warning:    {} was not removed: {err}", temp_dir.display());
                }
                eprintln!(
                    "archive:    {logical}: {entries} entries, {} bytes, {state}",
                    bytes
                );
                self.note_active()?;
                self.mark_root(logical, depth)?;
                Ok(())
            }
            Err(err) if err == "cancelled" => {
                self.store.flush()?;
                self.store
                    .finish_archive(id, status::PENDING, Some("cancelled"), 0, 0)?;
                self.note_active()?;
                self.mark_root(logical, depth)?;
                Err(err)
            }
            Err(err) => {
                self.store.flush()?;
                self.store
                    .finish_archive(id, status::FAILED, Some(&err), 0, 0)?;
                eprintln!("failed:     {logical}: {err}");
                self.note_active()?;
                self.mark_root(logical, depth)?;
                Ok(())
            }
        }
    }

    /// Adds the time spent since the last record of it.
    ///
    /// Recorded after each source rather than once at the end: a run that is
    /// killed has to report the time it actually worked, and an interval is
    /// added once so a nested archive cannot count twice.
    fn note_active(&mut self) -> Result<(), String> {
        let now = std::time::Instant::now();
        let delta = now.duration_since(self.active_at).as_secs_f64();
        self.active_at = now;
        self.store.add_active(delta)
    }

    /// Gives a root source the outcome of its own scan, as soon as it has one.
    /// A root that is not reached keeps the `pending` status the inventory
    /// gave it, so an interrupted run cannot look complete.
    fn mark_root(&mut self, logical: &str, depth: usize) -> Result<(), String> {
        if depth != 0 {
            return Ok(());
        }
        if let Some(state) = self.store.archive_status(logical)? {
            self.store.mark_root(logical, &state, None)?;
        }
        Ok(())
    }

    /// Records the last interval before the walker is dropped.
    pub fn finish_active(&mut self) -> Result<(), String> {
        self.note_active()
    }

    /// Scans a PE image: one entry per file-backed region.
    ///
    /// The regions cover the headers, every section's raw data, the gaps
    /// between them and the overlay past the last section, so every byte the
    /// file stores is read exactly once. Virtual space with no file content is
    /// never scanned, because it holds nothing.
    fn scan_executable(
        &mut self,
        archive: i64,
        path: &Path,
        logical: &str,
        depth: usize,
        temp_dir: &Path,
        skip: &BTreeSet<i64>,
    ) -> Result<(u64, u64, u64), String> {
        let view = ExecutableView::open(path)
            .map_err(|err| format!("cannot read the executable: {err}"))?;
        let regions = regions(&view);
        let mut bytes = 0u64;
        let mut failures = 0u64;
        for (ordinal, region) in regions.iter().enumerate() {
            if self.cancelled() {
                return Err("cancelled".to_string());
            }
            if skip.contains(&(ordinal as i64)) {
                continue;
            }
            if self.limits.entries_reached(self.progress.entries) {
                return Err(self.limits.entry_limit());
            }
            self.progress.entries += 1;
            let entry_logical = format!("{logical}!/region:{ordinal}");
            let entry_id = self.store.record_entry(
                archive,
                ordinal as i64,
                "region",
                Some(&region.name),
                None,
                &entry_logical,
                Some(region.len),
            )?;
            let mut file = match File::open(path) {
                Ok(file) => file,
                Err(err) => {
                    failures += 1;
                    self.store.finish_entry(
                        entry_id,
                        status::FAILED,
                        Some("storage"),
                        Some(&err.to_string()),
                        0,
                        0,
                        0,
                        0,
                        None,
                    )?;
                    continue;
                }
            };
            if let Err(err) = file.seek(SeekFrom::Start(region.start)) {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("storage"),
                    Some(&err.to_string()),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            let mut input = Input::File {
                file: &mut file,
                remaining: region.len,
            };
            let outcome = self.scan_payload(
                entry_id,
                &entry_logical,
                temp_dir,
                &format!("region-{ordinal}-nested"),
                &mut input,
                region.len,
                None,
                depth,
                &[],
                None,
                &mut failures,
            );
            drop(input);
            match outcome {
                Ok(Some(found)) => {
                    bytes += found.bytes;
                    self.note_scan(&found);
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        found.stage,
                        found.reason.as_deref(),
                        found.strings,
                        found.hashes,
                        found.rejected,
                        found.bytes,
                        Some(&found.format),
                    )?;
                }
                Ok(None) => {
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        Some("nested"),
                        Some("the region is an archive and was entered"),
                        0,
                        0,
                        0,
                        region.len,
                        None,
                    )?;
                }
                Err(err) if err.is_cancel() => return Err("cancelled".to_string()),
                Err(err) => {
                    failures += 1;
                    self.store.finish_entry(
                        entry_id,
                        status::FAILED,
                        Some(err.stage),
                        Some(&err.reason),
                        0,
                        0,
                        0,
                        0,
                        None,
                    )?;
                }
            }
        }
        Ok((regions.len() as u64, bytes, failures))
    }

    /// Scans a file no archive reader accepts, as one entry over the whole
    /// file. The extension only picks the text parser; the content still
    /// decides what the scanner does.
    fn scan_file(
        &mut self,
        archive: i64,
        path: &Path,
        logical: &str,
        depth: usize,
        temp_dir: &Path,
        skip: &BTreeSet<i64>,
    ) -> Result<(u64, u64, u64), String> {
        if skip.contains(&0) {
            return Ok((1, 0, 0));
        }
        if self.limits.entries_reached(self.progress.entries) {
            return Err(self.limits.entry_limit());
        }
        self.progress.entries += 1;
        let size = fs::metadata(path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?
            .len();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let entry_logical = format!("{logical}!/file");
        let entry_id = self.store.record_entry(
            archive,
            0,
            "file",
            name.as_deref(),
            None,
            &entry_logical,
            Some(size),
        )?;
        if size > self.limits.max_entry_bytes {
            self.store.finish_entry(
                entry_id,
                status::FAILED,
                Some("limit"),
                Some(&format!(
                    "the file is {size} bytes, more than the {} byte limit",
                    self.limits.max_entry_bytes
                )),
                0,
                0,
                0,
                0,
                None,
            )?;
            return Ok((1, 0, 1));
        }
        let mut file =
            File::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
        let mut input = Input::File {
            file: &mut file,
            remaining: size,
        };
        let extension = name.as_deref().and_then(extension_of);
        let mut failures = 0u64;
        let outcome = self.scan_payload(
            entry_id,
            &entry_logical,
            temp_dir,
            "file-nested",
            &mut input,
            size,
            extension.as_deref(),
            depth,
            &[],
            None,
            &mut failures,
        );
        drop(input);
        match outcome {
            Ok(Some(found)) => {
                self.note_scan(&found);
                self.store.finish_entry(
                    entry_id,
                    status::SCANNED,
                    found.stage,
                    found.reason.as_deref(),
                    found.strings,
                    found.hashes,
                    found.rejected,
                    found.bytes,
                    Some(&found.format),
                )?;
                Ok((1, found.bytes, failures))
            }
            Ok(None) => {
                self.store.finish_entry(
                    entry_id,
                    status::SCANNED,
                    Some("nested"),
                    Some("the file is an archive and was entered"),
                    0,
                    0,
                    0,
                    size,
                    None,
                )?;
                Ok((1, 0, failures))
            }
            Err(err) if err.is_cancel() => Err("cancelled".to_string()),
            Err(err) => {
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some(err.stage),
                    Some(&err.reason),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                Ok((1, 0, failures + 1))
            }
        }
    }

    fn scan_rpf9(
        &mut self,
        archive: i64,
        path: &Path,
        logical: &str,
        depth: usize,
        temp_dir: &Path,
        skip: &BTreeSet<i64>,
    ) -> Result<(u64, u64, u64), String> {
        let opened =
            native::open_metadata_cancellable(path, MAX_METADATA, self.executable, self.cancel)?;
        let alternates = Alternates::resolve(path, &opened.metadata);
        let entries: Vec<Entry> = opened.metadata.entries().collect();
        let mut bytes = 0u64;
        let mut failures = 0u64;
        // The rows to read, in table order. The limit and the progress count are
        // decided here, once, so the order the rows are scanned in cannot move
        // them.
        let mut rows: Vec<&Entry> = Vec::new();
        for entry in &entries {
            if skip.contains(&i64::from(entry.row)) {
                continue;
            }
            if self.progress.entries >= self.limits.max_entries {
                return Err(self.limits.entry_limit());
            }
            self.progress.entries += 1;
            if self.progress.entries.is_multiple_of(PROGRESS_ENTRIES) {
                self.note_progress(logical);
            }
            rows.push(entry);
        }
        let jobs = self.limits.jobs.min(rows.len());
        if jobs <= 1 {
            for entry in rows {
                let (row_bytes, row_failures) = self.scan_row(
                    archive,
                    entry,
                    &opened,
                    &alternates,
                    logical,
                    depth,
                    temp_dir,
                )?;
                bytes += row_bytes;
                failures += row_failures;
            }
        } else {
            let (row_bytes, row_failures) = self.scan_rows(
                archive,
                &rows,
                &opened,
                &alternates,
                logical,
                depth,
                temp_dir,
            )?;
            bytes += row_bytes;
            failures += row_failures;
        }
        Ok((entries.len() as u64, bytes, failures))
    }

    /// Reads the rows of one archive and stores what they held.
    ///
    /// A row is scanned on a worker thread whenever the state is not needed to
    /// read it: its payload is decoded and its strings are extracted there, and
    /// the writer only records the result. A row whose payload is itself an
    /// archive, or that needs the entry's own handling, comes back to the
    /// writer, which has the state, the temporary tree and the recursion.
    #[allow(clippy::too_many_arguments)]
    fn scan_rows(
        &mut self,
        archive: i64,
        rows: &[&Entry],
        opened: &native::Opened,
        alternates: &Alternates,
        logical: &str,
        depth: usize,
        temp_dir: &Path,
    ) -> Result<(u64, u64), String> {
        let limits = self.limits;
        let cancel = self.cancel;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let (sender, receiver) =
            std::sync::mpsc::sync_channel::<(usize, Worked)>(self.limits.jobs * 2);
        let mut bytes = 0u64;
        let mut failures = 0u64;
        std::thread::scope(|scope| -> Result<(), String> {
            for _ in 0..self.limits.jobs {
                let sender = sender.clone();
                let next = &next;
                scope.spawn(move || {
                    while !cancel.load(Ordering::Relaxed) {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(entry) = rows.get(index) else {
                            break;
                        };
                        let worked = work_row(entry, opened, alternates, limits, cancel);
                        if sender.send((index, worked)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(sender);
            while let Ok((index, worked)) = receiver.recv() {
                let entry = rows[index];
                match worked {
                    Worked::Scanned(scanned) => {
                        let (row_bytes, _) =
                            self.store_scanned(archive, entry, logical, scanned)?;
                        bytes += row_bytes;
                    }
                    Worked::Fallback => {
                        let (row_bytes, row_failures) = self.scan_row(
                            archive, entry, opened, alternates, logical, depth, temp_dir,
                        )?;
                        bytes += row_bytes;
                        failures += row_failures;
                    }
                }
            }
            Ok(())
        })?;
        if self.cancelled() {
            return Err("cancelled".to_string());
        }
        Ok((bytes, failures))
    }

    /// Records one row that a worker scanned.
    fn store_scanned(
        &mut self,
        archive: i64,
        entry: &Entry,
        logical: &str,
        scanned: Box<Scanned>,
    ) -> Result<(u64, u64), String> {
        let type_id = entry.type_id();
        let entry_logical = format!("{logical}!/row:{}", entry.row);
        let entry_id = self.store.record_entry(
            archive,
            i64::from(entry.row),
            "row",
            None,
            type_id,
            &entry_logical,
            None,
        )?;
        let Scanned {
            collected,
            outcome,
            hashes,
        } = *scanned;
        let mut sink = scan::StoreSink::new(self.store, entry_id);
        sink.replay(&collected)?;
        let discovered = hashes.len() as u64;
        self.note_scan(&outcome);
        self.store.finish_entry(
            entry_id,
            status::SCANNED,
            outcome.stage,
            outcome.reason.as_deref(),
            outcome.strings,
            discovered + outcome.hashes,
            outcome.rejected,
            outcome.bytes,
            Some(&outcome.format),
        )?;
        Ok((outcome.bytes, 0))
    }

    /// Scans one row and records it, for a row a worker did not take.
    #[allow(clippy::too_many_arguments)]
    fn scan_row(
        &mut self,
        archive: i64,
        entry: &Entry,
        opened: &native::Opened,
        alternates: &Alternates,
        logical: &str,
        depth: usize,
        temp_dir: &Path,
    ) -> Result<(u64, u64), String> {
        let mut bytes = 0u64;
        let mut failures = 0u64;
        {
            if self.cancelled() {
                return Err("cancelled".to_string());
            }
            let type_id = entry.type_id();
            let entry_logical = format!("{logical}!/row:{}", entry.row);
            let entry_id = self.store.record_entry(
                archive,
                i64::from(entry.row),
                "row",
                None,
                type_id,
                &entry_logical,
                None,
            )?;
            let mut hashes = Vec::new();
            let class = row_class(type_id);
            if let Ok(Some(hash)) = entry.name_hash {
                hashes.push(match class {
                    Some(Class::Hash64) => NewHash::stored(Key::Hash64(hash), "rpf_row", type_id),
                    _ => NewHash::candidate(Key::Hash64(hash), "rpf_row_hash64", type_id),
                });
            }
            if let Ok(Some(key)) = entry.name_key
                && key != 0
            {
                hashes.push(match class {
                    Some(Class::Key32) => NewHash::stored(Key::Key32(key), "rpf_row", type_id),
                    _ => NewHash::candidate(Key::Key32(key), "rpf_row_key32", type_id),
                });
            }
            let discovered = hashes.len() as u64;
            // A field that did not parse takes precedence: nothing downstream is
            // trustworthy.
            let malformed = [
                entry.location.as_ref().err(),
                entry.chunks.as_ref().err(),
                entry.payload_transform.as_ref().err(),
                entry.read_source.as_ref().err(),
            ]
            .into_iter()
            .flatten()
            .next()
            .cloned();
            // One open, not two. The reader this builds is the reader that gets
            // scanned: classifying the payload first opened it and threw it
            // away, so every entry paid for its chunk table twice.
            let payload: Result<Payload, (&'static str, String)> = match malformed {
                Some(reason) => Err(("structure", reason)),
                None => match entry.payload(&opened.source, alternates.sources()) {
                    Ok(payload) => Ok(payload),
                    Err(err) => match err {
                        MetadataError::Encoded { .. }
                            if matches!(entry.payload_transform, Ok(true)) =>
                        {
                            match opened.stream.as_ref() {
                                Some(stream) => native::transformed_payload(
                                    entry,
                                    &opened.source,
                                    alternates,
                                    stream,
                                )
                                .map_err(|reason| ("transform", reason)),
                                None => Err((
                                    "transform",
                                    "stored behind the payload transform; no key state is \
                                     available"
                                        .to_string(),
                                )),
                            }
                        }
                        other => Err((stage_for_error(&other), other.to_string())),
                    },
                },
            };
            let mut outcome = None;
            let mut failure: Option<(&'static str, String)> = None;
            match payload {
                Ok(payload) => {
                    let size = payload.len();
                    if size > self.limits.max_entry_bytes {
                        failure = Some((
                            "limit",
                            format!(
                                "the entry decodes to {size} bytes, more than the {} byte limit",
                                self.limits.max_entry_bytes
                            ),
                        ));
                    } else {
                        let mut input = Input::Payload(Box::new(payload));
                        let chunks = entry.chunks.as_ref().ok().and_then(|table| table.as_ref());
                        match self.scan_payload(
                            entry_id,
                            &entry_logical,
                            temp_dir,
                            &format!("row-{}", entry.row),
                            &mut input,
                            size,
                            None,
                            depth,
                            &hashes,
                            chunks,
                            &mut failures,
                        ) {
                            Ok(Some(found)) => outcome = Some(found),
                            Ok(None) => {}
                            Err(err) if err.is_cancel() => {
                                return Err("cancelled".to_string());
                            }
                            Err(err) => failure = Some((err.stage, err.reason)),
                        }
                    }
                }
                Err((stage, reason)) => failure = Some((stage, reason)),
            }
            match (outcome, failure) {
                (Some(outcome), _) => {
                    bytes += outcome.bytes;
                    self.note_scan(&outcome);
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        outcome.stage,
                        outcome.reason.as_deref(),
                        outcome.strings,
                        discovered + outcome.hashes,
                        outcome.rejected,
                        outcome.bytes,
                        Some(&outcome.format),
                    )?;
                }
                (None, Some((stage, reason))) => {
                    failures += 1;
                    if !hashes.is_empty() {
                        self.store.add_batch(entry_id, &[], &hashes)?;
                    }
                    self.store.finish_entry(
                        entry_id,
                        status::FAILED,
                        Some(stage),
                        Some(&reason),
                        0,
                        discovered,
                        0,
                        0,
                        None,
                    )?;
                }
                (None, None) => {
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        Some("nested"),
                        Some("the payload is an archive and was entered"),
                        0,
                        discovered,
                        0,
                        0,
                        None,
                    )?;
                }
            }
        }
        Ok((bytes, failures))
    }

    fn scan_zip(
        &mut self,
        archive: i64,
        path: &Path,
        logical: &str,
        depth: usize,
        temp_dir: &Path,
        skip: &BTreeSet<i64>,
    ) -> Result<(u64, u64, u64), String> {
        let mut source =
            Source::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
        let len = source.len();
        let zip = zip_archive::Archive::read(
            &mut source,
            &zip_archive::Limits {
                max_entries: MAX_ARCHIVE_ENTRIES,
                max_metadata: MAX_METADATA,
            },
            self.cancel,
        )
        .map_err(|err| err.to_string())?;
        let count = zip.len();
        let mut bytes = 0u64;
        let mut failures = 0u64;
        for index in 0..count {
            if self.cancelled() {
                return Err("cancelled".to_string());
            }
            if skip.contains(&(index as i64)) {
                continue;
            }
            if self.progress.entries >= self.limits.max_entries {
                return Err(format!(
                    "the entry limit of {} was reached",
                    self.limits.max_entries
                ));
            }
            self.progress.entries += 1;
            if self.progress.entries.is_multiple_of(PROGRESS_ENTRIES) {
                self.note_progress(logical);
            }
            let entry = &zip.entries[index];
            let name = (!entry.name.is_empty()).then(|| entry.name.clone());
            let entry_logical = format!("{logical}!/zip:{index}");
            let entry_id = self.store.record_entry(
                archive,
                index as i64,
                "zip",
                name.as_deref(),
                None,
                &entry_logical,
                Some(entry.uncompressed_size),
            )?;
            if entry.is_dir() {
                self.store.finish_entry(
                    entry_id,
                    status::SCANNED,
                    Some("directory"),
                    Some("a directory entry has no payload"),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            if entry.is_encrypted() {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("transform"),
                    Some("the entry is encrypted; its payload cannot be decoded"),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            if !entry.compression.is_supported() {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("compression"),
                    Some(&format!(
                        "compression method {} is not decoded by this build",
                        entry.compression.method()
                    )),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            let size = entry.uncompressed_size;
            if size > self.limits.max_entry_bytes {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("limit"),
                    Some(&format!(
                        "the entry decodes to {size} bytes, more than the {} byte limit",
                        self.limits.max_entry_bytes
                    )),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            let temp = temp_dir.join(format!("zip-{index}.bin"));
            if let Err(err) = decode_zip_entry(&zip, &mut source, len, entry, &temp, self.cancel) {
                failures += 1;
                self.store.finish_entry(
                    entry_id,
                    status::FAILED,
                    Some("decoding"),
                    Some(&err),
                    0,
                    0,
                    0,
                    0,
                    None,
                )?;
                continue;
            }
            let mut file = match File::open(&temp) {
                Ok(file) => file,
                Err(err) => {
                    failures += 1;
                    self.store.finish_entry(
                        entry_id,
                        status::FAILED,
                        Some("storage"),
                        Some(&err.to_string()),
                        0,
                        0,
                        0,
                        0,
                        None,
                    )?;
                    continue;
                }
            };
            let mut input = Input::File {
                file: &mut file,
                remaining: size,
            };
            let outcome = self.scan_payload(
                entry_id,
                &entry_logical,
                temp_dir,
                &format!("zip-{index}-nested"),
                &mut input,
                size,
                extension_of(entry.name.as_str()).as_deref(),
                depth,
                &[],
                None,
                &mut failures,
            );
            drop(input);
            drop(file);
            let _ = fs::remove_file(&temp);
            match outcome {
                Ok(Some(found)) => {
                    bytes += found.bytes;
                    self.note_scan(&found);
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        found.stage,
                        found.reason.as_deref(),
                        found.strings,
                        found.hashes,
                        found.rejected,
                        found.bytes,
                        Some(&found.format),
                    )?;
                }
                Ok(None) => {
                    self.store.finish_entry(
                        entry_id,
                        status::SCANNED,
                        Some("nested"),
                        Some("the payload is an archive and was entered"),
                        0,
                        0,
                        0,
                        size,
                        None,
                    )?;
                }
                Err(err) if err.is_cancel() => return Err("cancelled".to_string()),
                Err(err) => {
                    failures += 1;
                    self.store.finish_entry(
                        entry_id,
                        status::FAILED,
                        Some(err.stage),
                        Some(&err.reason),
                        0,
                        0,
                        0,
                        0,
                        None,
                    )?;
                }
            }
        }
        Ok((count as u64, bytes, failures))
    }

    /// Handles a payload whose prefix was not yet read: reads the prefix,
    /// enters a nested archive or scans the payload. `Ok(None)` means the
    /// payload was an archive and was entered.
    #[allow(clippy::too_many_arguments)]
    fn scan_payload(
        &mut self,
        entry_id: i64,
        entry_logical: &str,
        temp_dir: &Path,
        stem: &str,
        input: &mut Input<'_>,
        size: u64,
        extension: Option<&str>,
        depth: usize,
        extra: &[NewHash],
        chunks: Option<&ChunkTable>,
        failures: &mut u64,
    ) -> Result<Option<scan::Outcome>, Failure> {
        let prefix =
            scan::read_prefix(input, self.cancel).map_err(|err| Failure::new("decoding", err))?;
        if archive::signature(&prefix).is_some() {
            let temp = temp_dir.join(format!("{stem}.bin"));
            spool(input, &prefix, size, &temp, self.cancel)
                .map_err(|err| Failure::new("decoding", err))?;
            let identified = classify(&temp);
            match identified.plan {
                Plan::Archive(_) => {
                    if depth + 1 >= self.limits.max_depth {
                        let _ = fs::remove_file(&temp);
                        *failures += 1;
                        return Err(Failure::new(
                            "depth",
                            format!(
                                "the nesting depth limit of {} archives was reached",
                                self.limits.max_depth
                            ),
                        ));
                    }
                    let result = self.scan_source(&temp, entry_logical, depth + 1, Some(entry_id));
                    let _ = fs::remove_file(&temp);
                    result.map_err(|err| {
                        if err == "cancelled" {
                            Failure::cancelled()
                        } else {
                            Failure::new("structure", err)
                        }
                    })?;
                    if !extra.is_empty() {
                        self.store
                            .add_batch(entry_id, &[], extra)
                            .map_err(|err| Failure::new("storage", err))?;
                    }
                    return Ok(None);
                }
                reason => {
                    // The signature matched but the structure did not, or the
                    // entry is not an archive at all: scan the bytes.
                    let reason = match reason {
                        Plan::Unreadable(reason) => reason,
                        _ => "the payload is not an archive".to_string(),
                    };
                    let mut file = File::open(&temp).map_err(|err| {
                        Failure::new(
                            "storage",
                            format!("cannot reopen {}: {err}", temp.display()),
                        )
                    })?;
                    let mut nested = Input::File {
                        file: &mut file,
                        remaining: size,
                    };
                    let nested_prefix = scan::read_prefix(&mut nested, self.cancel)
                        .map_err(|err| Failure::new("decoding", err))?;
                    let outcome = scan::scan_input(
                        &mut scan::StoreSink::new(self.store, entry_id),
                        &mut nested,
                        nested_prefix,
                        Some(size),
                        extension,
                        self.limits.scan,
                        extra,
                        chunks,
                        self.cancel,
                    );
                    drop(nested);
                    drop(file);
                    let _ = fs::remove_file(&temp);
                    let mut outcome =
                        outcome.map_err(|(stage, reason)| Failure::new(stage, reason))?;
                    if outcome.stage.is_none() {
                        outcome.stage = Some("structure");
                        outcome.reason = Some(format!(
                            "the payload starts with an archive signature but is not a valid \
                             archive: {reason}"
                        ));
                    }
                    return Ok(Some(outcome));
                }
            }
        }
        let outcome = scan::scan_input(
            &mut scan::StoreSink::new(self.store, entry_id),
            input,
            prefix,
            Some(size),
            extension,
            self.limits.scan,
            extra,
            chunks,
            self.cancel,
        )
        .map_err(|(stage, reason)| Failure::new(stage, reason))?;
        Ok(Some(outcome))
    }
}

/// What one row needed, decided without the state.
enum Worked {
    /// Scanned away from the state, ready to be recorded.
    Scanned(Box<Scanned>),
    /// The writer has to read this row itself.
    Fallback,
}

/// One row's findings from a scan that never touched the state.
struct Scanned {
    collected: scan::Collected,
    outcome: scan::Outcome,
    hashes: Vec<NewHash>,
}

/// The keys a row's own name columns establish.
fn row_hashes(entry: &Entry) -> Vec<NewHash> {
    let type_id = entry.type_id();
    let class = row_class(type_id);
    let mut hashes = Vec::new();
    if let Ok(Some(hash)) = entry.name_hash {
        hashes.push(match class {
            Some(Class::Hash64) => NewHash::stored(Key::Hash64(hash), "rpf_row", type_id),
            _ => NewHash::candidate(Key::Hash64(hash), "rpf_row_hash64", type_id),
        });
    }
    if let Ok(Some(key)) = entry.name_key
        && key != 0
    {
        hashes.push(match class {
            Some(Class::Key32) => NewHash::stored(Key::Key32(key), "rpf_row", type_id),
            _ => NewHash::candidate(Key::Key32(key), "rpf_row_key32", type_id),
        });
    }
    hashes
}

/// Scans one row's payload without the state, so the work can run on a worker.
///
/// Anything that needs the state, the temporary tree or the recursion comes
/// back as [`Worked::Fallback`]: a payload that is itself an archive, one that
/// is stored behind the payload transform, one whose row is malformed, one past
/// the size limit, and one that fails to scan. The writer reads those the way it
/// always has, so there is still one implementation of the hard cases.
fn work_row(
    entry: &Entry,
    opened: &native::Opened,
    alternates: &Alternates,
    limits: Limits,
    cancel: &AtomicBool,
) -> Worked {
    let malformed = [
        entry.location.as_ref().err(),
        entry.chunks.as_ref().err(),
        entry.payload_transform.as_ref().err(),
        entry.read_source.as_ref().err(),
    ]
    .into_iter()
    .flatten()
    .next();
    if malformed.is_some() {
        return Worked::Fallback;
    }
    let payload = match entry.payload(&opened.source, alternates.sources()) {
        Ok(payload) => payload,
        Err(_) => return Worked::Fallback,
    };
    let size = payload.len();
    if size > limits.max_entry_bytes {
        return Worked::Fallback;
    }
    let hashes = row_hashes(entry);
    let mut input = Input::Payload(Box::new(payload));
    let prefix = match scan::read_prefix(&mut input, cancel) {
        Ok(prefix) => prefix,
        Err(_) => return Worked::Fallback,
    };
    if archive::signature(&prefix).is_some() {
        return Worked::Fallback;
    }
    let chunks = entry.chunks.as_ref().ok().and_then(|table| table.as_ref());
    let mut collected = scan::Collected::default();
    match scan::scan_input(
        &mut collected,
        &mut input,
        prefix,
        Some(size),
        None,
        limits.scan,
        &hashes,
        chunks,
        cancel,
    ) {
        Ok(outcome) => Worked::Scanned(Box::new(Scanned {
            collected,
            outcome,
            hashes,
        })),
        Err(_) => Worked::Fallback,
    }
}

fn extension_of(name: &str) -> Option<String> {
    crate::names::extension_of(name)
}

/// What the content says a file is.
///
/// The archive readers answer first because their signatures are the strictest
/// test available. A file whose bytes carry an archive signature but whose
/// structure does not hold is reported as unreadable rather than quietly
/// downgraded to a generic scan. Anything else is a PE image when the PE reader
/// accepts it, and a plain file otherwise. No step depends on the extension.
fn classify(path: &Path) -> Classified {
    let identified = {
        let mut source = match Source::open(path) {
            Ok(source) => source,
            Err(err) => {
                return Classified {
                    plan: Plan::Unreadable(format!("cannot open {}: {err}", path.display())),
                };
            }
        };
        match archive::identify(&mut source) {
            Ok(identified) => identified,
            Err(err) => {
                return Classified {
                    plan: Plan::Unreadable(format!("cannot read {}: {err}", path.display())),
                };
            }
        }
    };
    match identified {
        Identified::Archive(format) => Classified {
            plan: Plan::Archive(format),
        },
        Identified::Invalid { format, reason } => Classified {
            plan: Plan::Unreadable(format!(
                "{} is not a valid {format} archive: {reason}",
                path.display()
            )),
        },
        Identified::Unknown => match ExecutableView::open(path) {
            Ok(_) => Classified {
                plan: Plan::Executable,
            },
            Err(_) => Classified { plan: Plan::File },
        },
    }
}

struct Classified {
    plan: Plan,
}

/// What the content says a file is, as a label an inventory can hold. The same
/// classification the scan uses, so the inventory and the scan cannot disagree
/// about a file's kind.
pub fn kind_of(path: &Path) -> &'static str {
    classify(path).plan.name()
}

/// One contiguous run of bytes the executable file actually stores.
#[derive(Debug, Clone)]
struct Region {
    /// `headers`, `gap`, `overlay` or a section name.
    name: String,
    start: u64,
    len: u64,
}

/// The file-backed regions of an image, in offset order, without overlap.
///
/// The reader rejects overlapping sections and raw data past the end of the
/// file, so the runs can only meet. The gaps a linker leaves between sections
/// are real stored bytes and are scanned as their own region, and so is the
/// overlay past the last section.
fn regions(view: &ExecutableView) -> Vec<Region> {
    let mut spans: Vec<(u64, u64, String)> = view
        .sections()
        .iter()
        .filter_map(|section| {
            section
                .raw_range()
                .map(|range| (range.start, range.end, section.name().into_owned()))
        })
        .collect();
    spans.sort_by_key(|span| span.0);
    let mut regions = Vec::new();
    let mut cursor = 0u64;
    for (start, end, name) in spans {
        if start > cursor {
            let label = if cursor == 0 { "headers" } else { "gap" };
            regions.push(Region {
                name: label.to_string(),
                start: cursor,
                len: start - cursor,
            });
        }
        let start = start.max(cursor);
        if end > start {
            regions.push(Region {
                name,
                start,
                len: end - start,
            });
        }
        cursor = cursor.max(end);
    }
    if view.file_len() > cursor {
        regions.push(Region {
            name: "overlay".to_string(),
            start: cursor,
            len: view.file_len() - cursor,
        });
    }
    regions
}

fn spool(
    input: &mut Input<'_>,
    prefix: &[u8],
    size: u64,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut file =
        File::create(path).map_err(|err| format!("cannot create {}: {err}", path.display()))?;
    file.write_all(prefix)
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    let mut written = prefix.len() as u64;
    let mut buffer = vec![0u8; scan::CHUNK_BYTES];
    loop {
        let n = input.read(&mut buffer, cancel)?;
        if n == 0 {
            break;
        }
        written = written
            .checked_add(n as u64)
            .ok_or_else(|| "the decoded size overflowed".to_string())?;
        if written > size {
            return Err("the decoded payload is larger than its declared size".to_string());
        }
        file.write_all(&buffer[..n])
            .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    }
    if written != size {
        return Err(format!(
            "the decoded payload holds {written} bytes, not its declared {size}"
        ));
    }
    Ok(())
}

fn decode_zip_entry(
    archive: &zip_archive::Archive,
    source: &mut Source,
    len: u64,
    entry: &zip_archive::Entry,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut file =
        File::create(path).map_err(|err| format!("cannot create {}: {err}", path.display()))?;
    archive
        .decode_entry(
            source,
            len,
            entry,
            cancel,
            entry.uncompressed_size,
            &mut file,
        )
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// The failure stage an unreadable payload belongs to.
fn stage_for_error(error: &MetadataError) -> &'static str {
    match error {
        MetadataError::Encoded { .. } => "transform",
        MetadataError::Undecodable { .. } => "compression",
        MetadataError::ReadSource { .. } => "source",
        MetadataError::Invalid(_) => "structure",
        _ => "decoding",
    }
}

/// Every regular file under `root`, sorted, with whether a limit cut the walk.
/// A file root is returned as it is. Symbolic links are skipped.
///
/// The extension is not a filter. A file no reader accepts is still a source,
/// because an unknown file is scanned as a file rather than dropped from the
/// inventory.
pub fn discover_roots(
    root: &Path,
    max_depth: usize,
    max_archives: u64,
    cancel: &AtomicBool,
) -> Result<(Vec<PathBuf>, bool), String> {
    if root.is_file() {
        return Ok((vec![root.to_path_buf()], false));
    }
    if !root.is_dir() {
        return Err(format!("{} is not a file or a directory", root.display()));
    }
    let mut files = Vec::new();
    let mut truncated = false;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    'walk: while let Some((directory, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }
        if depth > max_depth {
            truncated = true;
            continue;
        }
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        let mut children: Vec<_> = entries.filter_map(Result::ok).collect();
        children.sort_by_key(|entry| entry.path());
        for child in children {
            let Ok(file_type) = child.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = child.path();
            if file_type.is_dir() {
                stack.push((path, depth + 1));
            } else if file_type.is_file() {
                files.push(path);
                if files.len() as u64 >= max_archives {
                    truncated = true;
                    break 'walk;
                }
            }
        }
    }
    files.sort();
    Ok((files, truncated))
}

#[cfg(test)]
mod tests;
