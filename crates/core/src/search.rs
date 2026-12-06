//! Archive search shared by the CLI and the desktop.
//!
//! One run opens every archive of a scope and streams matches to a sink. Root
//! archives can be read on several threads while the sink still receives them
//! in scope order. Nested archives are entered within one spool budget, and a
//! match limit or cancellation stops the walk with a summary that says what
//! happened. Nothing is indexed or persisted.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use lforge_rage9::rpf::names::Key;

use crate::access::{
    self, AccessOptions, Archive, ArchiveEntry, ExecutableContext, NameTables, NestedLimits,
    ScanLimits, canonical_root, collect_archives,
};
use crate::resource::ResourcePath;

/// One row a search matched.
#[derive(Debug, Clone)]
pub struct Row {
    pub path: ResourcePath,
    pub entry: ArchiveEntry,
    /// How many archives were entered to reach it; 0 is the root archive.
    pub depth: usize,
    /// The archive it was listed from, as a display path.
    pub archive: String,
}

impl Row {
    /// The extension the row is shown with: the type's confirmed extension,
    /// or the one in the resolved name.
    pub fn extension(&self) -> Option<String> {
        if let Some(extension) = &self.entry.extension {
            return Some(extension.clone());
        }
        let label = self.entry.id.file_label();
        let (_, extension) = label.rsplit_once('.')?;
        (!extension.is_empty()).then(|| extension.to_ascii_lowercase())
    }
}

/// The type groups a search may filter by. Unknown entries fall into
/// [`TypeGroup::Other`] and stay searchable by name and label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeGroup {
    Models,
    Scripts,
    Audio,
    Video,
    Textures,
    Other,
}

impl TypeGroup {
    pub const ALL: [TypeGroup; 6] = [
        TypeGroup::Models,
        TypeGroup::Scripts,
        TypeGroup::Audio,
        TypeGroup::Video,
        TypeGroup::Textures,
        TypeGroup::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TypeGroup::Models => "models",
            TypeGroup::Scripts => "scripts",
            TypeGroup::Audio => "audio",
            TypeGroup::Video => "video",
            TypeGroup::Textures => "textures",
            TypeGroup::Other => "other",
        }
    }

    /// The extensions this group claims. A row is in the group when either its
    /// type or its resolved name carries one of them.
    fn extensions(self) -> &'static [&'static str] {
        match self {
            TypeGroup::Models => &[
                "mrf", "zmf", "zdr", "zdd", "zbn", "zbd", "zpd", "zbs", "zsd", "zsc", "zcs",
                "zvert", "zld", "zpmd", "zpm", "zed", "zpt", "ztyp", "zldb", "zjd", "znv", "znvs",
                "zpl", "znd", "zvr", "zwr", "znh", "zfd", "zsm", "zsma", "zcg", "zfbs", "zcps",
                "zsp", "ztsl", "zmmd", "zfid", "zmsk", "zhdat", "znmd", "zsmm", "zascd", "zrd",
                "zsmam", "zkit", "zcgc", "zcov",
            ],
            TypeGroup::Scripts => &["zscript", "zascript", "zsma", "zsm", "rdb"],
            TypeGroup::Audio => &["awc", "wav", "mp3", "ogg", "wem"],
            TypeGroup::Video => &["bk2", "bik", "wmv", "mp4"],
            TypeGroup::Textures => &["ztd", "ttp", "ttd", "dds", "ytd", "png", "jpg", "jpeg"],
            TypeGroup::Other => &[],
        }
    }

    /// Whether `row` belongs to this group. `Other` holds rows that no other
    /// group claims.
    pub fn contains(self, row: &Row) -> bool {
        if self == TypeGroup::Other {
            return TypeGroup::ALL
                .iter()
                .filter(|group| **group != TypeGroup::Other)
                .all(|group| !group.contains(row));
        }
        let declared = self.extensions();
        row.extension()
            .is_some_and(|extension| declared.contains(&extension.as_str()))
    }
}

/// The filters a search applies. Every one that is set must match.
#[derive(Debug, Clone, Default)]
pub struct Filters {
    pub name: Option<String>,
    pub path: Option<String>,
    pub hash: Option<Key>,
    pub type_id: Option<u8>,
    pub extension: Option<String>,
    pub readable: Option<bool>,
    pub archive: Option<String>,
    pub group: Option<TypeGroup>,
}

impl Filters {
    pub fn matches(&self, row: &Row) -> bool {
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
        if let Some(group) = self.group
            && !group.contains(row)
        {
            return false;
        }
        true
    }
}

/// What one run may spend.
pub struct SearchOptions<'a> {
    /// Enter archives stored inside an archive.
    pub recursive: bool,
    /// The deepest archive level to enter. `None` enters every nested archive.
    pub depth: Option<usize>,
    pub nested: NestedLimits,
    /// Stop after this many matches. `None` reports every match.
    pub max_matches: Option<usize>,
    /// The executable that may authenticate a processed table of contents.
    pub executable: Option<&'a ExecutableContext>,
    /// Why a supplied executable could not be opened.
    pub executable_error: Option<&'a str>,
    /// Name files to read beside each archive's own table, in order.
    pub name_files: &'a [PathBuf],
    /// Root archives read at once. One reads them one after another, in scope
    /// order. Values above one keep the output order: results are handed to
    /// the sink root by root, exactly as a single reader would produce them.
    pub workers: usize,
}

impl Default for SearchOptions<'_> {
    fn default() -> Self {
        Self {
            recursive: true,
            depth: None,
            nested: NestedLimits::default(),
            max_matches: None,
            executable: None,
            executable_error: None,
            name_files: &[],
            workers: 1,
        }
    }
}

/// What a search reports while it runs.
#[derive(Debug, Clone)]
pub enum Event {
    /// One archive file is about to be read.
    ArchiveStarted { archive: String },
    /// Boxed: a row is far larger than the other events and the sink hands
    /// it on by value.
    Match(Box<Row>),
    /// One archive or branch could not be read. The run continues.
    Skipped { archive: String, error: String },
    /// `archives_done` of `total` archive files were read.
    Progress { archives_done: usize, total: usize },
}

/// Whether the sink wants the search to continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Stop,
}

/// What a completed run did.
#[derive(Debug, Clone, Default)]
pub struct Summary {
    /// The whole scope was read.
    pub complete: bool,
    /// The caller cancelled the run.
    pub cancelled: bool,
    /// A match limit stopped the run.
    pub limit_reached: bool,
    /// A scan or spool limit cut the walk short.
    pub truncated: bool,
    /// Every branch that could not be read, with its archive.
    pub skipped: Vec<String>,
    /// Root and nested archives opened.
    pub archives_opened: usize,
    pub matched: usize,
}

/// Searches `scope` for entries matching `filters`.
///
/// `scope` is an archive file or a directory of `.rpf` files. Every archive
/// is opened through its own table of contents. A branch that cannot be read
/// is reported and skipped; the run stays partial rather than failing.
pub fn search(
    scope: &Path,
    filters: &Filters,
    options: &SearchOptions<'_>,
    sink: &mut dyn FnMut(Event) -> Flow,
    cancel: &AtomicBool,
) -> Result<Summary, String> {
    let mut summary = Summary::default();
    let (archives, walk_truncated) = match collect_archives(scope, ScanLimits::unlimited(), cancel)
    {
        Ok(found) => found,
        Err(reason) if cancel.load(Ordering::Relaxed) || reason == "cancelled" => {
            summary.cancelled = true;
            return Ok(summary);
        }
        Err(reason) => return Err(reason),
    };
    summary.truncated = walk_truncated;
    // The scope's archive count is known before the first one is opened, so a
    // caller can show it while the first table of contents is authenticated.
    sink(Event::Progress {
        archives_done: 0,
        total: archives.len(),
    });
    let workers = options.workers.max(1).min(archives.len().max(1));
    if workers == 1 {
        sweep_in_order(&archives, filters, options, sink, cancel, &mut summary);
    } else {
        sweep_in_parallel(
            &archives,
            filters,
            options,
            sink,
            cancel,
            &mut summary,
            workers,
        );
    }
    summary.complete = !summary.cancelled
        && !summary.limit_reached
        && !summary.truncated
        && summary.skipped.is_empty();
    Ok(summary)
}

/// Reads every root archive on this thread, handing each result to the sink
/// before the next one is read.
fn sweep_in_order(
    archives: &[PathBuf],
    filters: &Filters,
    options: &SearchOptions<'_>,
    sink: &mut dyn FnMut(Event) -> Flow,
    cancel: &AtomicBool,
    summary: &mut Summary,
) {
    for (index, file) in archives.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        let archive_name = canonical_root(file);
        if (sink)(Event::ArchiveStarted {
            archive: archive_name.clone(),
        }) == Flow::Stop
        {
            summary.limit_reached = true;
            break;
        }
        let part = read_root(file, &archive_name, filters, options, sink, cancel);
        let stopped = part.stopped;
        merge(summary, part.summary);
        (sink)(Event::Progress {
            archives_done: index + 1,
            total: archives.len(),
        });
        if stopped {
            summary.limit_reached = true;
            break;
        }
    }
}

/// Reads root archives on several threads but hands the results to the sink in
/// scope order, so a run with workers produces the rows, the skipped list and
/// the counts of a run without them.
fn sweep_in_parallel(
    archives: &[PathBuf],
    filters: &Filters,
    options: &SearchOptions<'_>,
    sink: &mut dyn FnMut(Event) -> Flow,
    cancel: &AtomicBool,
    summary: &mut Summary,
    workers: usize,
) {
    let total = archives.len();
    // Each worker may run ahead of the row being handed over, but only within
    // this window, which bounds rows held for roots the sink has not reached.
    let window = (workers * 2).max(1);
    let next = AtomicUsize::new(0);
    let shared = Mutex::new(Slots {
        runs: (0..total).map(|_| None).collect(),
        handed: 0,
    });
    let ready = Condvar::new();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= total {
                        return;
                    }
                    // Wait for the sink to get within the window. The wait has
                    // a deadline so a cancelled run leaves promptly.
                    let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
                    while index >= guard.handed + window {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let (held, _) = ready
                            .wait_timeout(guard, Duration::from_millis(20))
                            .unwrap_or_else(|err| err.into_inner());
                        guard = held;
                    }
                    drop(guard);
                    let file = &archives[index];
                    let archive_name = canonical_root(file);
                    let mut run = RootRun::default();
                    {
                        let events = &mut run.events;
                        let mut buffer = |event: Event| {
                            events.push(event);
                            Flow::Continue
                        };
                        let part =
                            read_root(file, &archive_name, filters, options, &mut buffer, cancel);
                        run.summary = part.summary;
                        run.stopped = part.stopped;
                    }
                    let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
                    guard.runs[index] = Some(run);
                    drop(guard);
                    ready.notify_all();
                }
            });
        }
        for index in 0..total {
            let run = {
                let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
                loop {
                    if let Some(run) = guard.runs[index].take() {
                        break Some(run);
                    }
                    // Cancelling does not wait for roots still being read.
                    if cancel.load(Ordering::Relaxed) {
                        break None;
                    }
                    let (held, _) = ready
                        .wait_timeout(guard, Duration::from_millis(20))
                        .unwrap_or_else(|err| err.into_inner());
                    guard = held;
                }
            };
            let Some(run) = run else {
                summary.cancelled = true;
                break;
            };
            let stopped = run.stopped;
            let mut stop = false;
            for event in run.events {
                if (sink)(event) == Flow::Stop {
                    stop = true;
                    break;
                }
            }
            merge(summary, run.summary);
            {
                let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
                guard.handed = index + 1;
            }
            ready.notify_all();
            if stop {
                summary.limit_reached = true;
                break;
            }
            (sink)(Event::Progress {
                archives_done: index + 1,
                total,
            });
            if stopped {
                summary.limit_reached = true;
                break;
            }
        }
    });
}

/// Root results ready to be handed over, and how many roots the sink has seen.
struct Slots {
    runs: Vec<Option<RootRun>>,
    handed: usize,
}

/// What one root archive produced.
#[derive(Default)]
struct RootRun {
    events: Vec<Event>,
    summary: Summary,
    stopped: bool,
}

/// One root archive's counts and whether it stopped early.
struct RootReport {
    summary: Summary,
    stopped: bool,
}

/// Opens one root archive and walks it, reporting through `sink`.
fn read_root(
    file: &Path,
    archive_name: &str,
    filters: &Filters,
    options: &SearchOptions<'_>,
    sink: &mut dyn FnMut(Event) -> Flow,
    cancel: &AtomicBool,
) -> RootReport {
    let mut summary = Summary::default();
    let access_options = AccessOptions {
        executable: options.executable,
        executable_error: options.executable_error,
        cancel,
    };
    let root_path = ResourcePath::root(canonical_root(file));
    let archive = match Archive::open_file(file, root_path, &access_options) {
        Ok(archive) => archive,
        Err(err) => {
            summary.skipped.push(format!("{}: {err}", file.display()));
            sink(Event::Skipped {
                archive: archive_name.to_string(),
                error: err.to_string(),
            });
            return RootReport {
                summary,
                stopped: false,
            };
        }
    };
    summary.archives_opened += 1;
    let names = match access::load_name_tables(file, options.name_files) {
        Ok(names) => names,
        Err(reason) => {
            summary
                .skipped
                .push(format!("{}: {reason}", file.display()));
            sink(Event::Skipped {
                archive: archive_name.to_string(),
                error: reason,
            });
            return RootReport {
                summary,
                stopped: false,
            };
        }
    };
    let walk_stopped = {
        let mut walk = Walk {
            filters,
            options,
            sink,
            cancel,
            summary: &mut summary,
            stopped: false,
        };
        walk.descend(&archive, &names);
        walk.stopped
    };
    RootReport {
        summary,
        stopped: walk_stopped,
    }
}

/// Folds one root archive's counts into the run's.
fn merge(into: &mut Summary, from: Summary) {
    into.cancelled |= from.cancelled;
    into.limit_reached |= from.limit_reached;
    into.truncated |= from.truncated;
    into.archives_opened += from.archives_opened;
    into.matched += from.matched;
    into.skipped.extend(from.skipped);
}

struct Frame<'a> {
    archive: ArchiveRef<'a>,
    entries: Vec<ArchiveEntry>,
    next: usize,
    depth: usize,
    depth_left: usize,
}

/// Every row of one archive, in listing order, with nested archives entered
/// within `depth`. This is the single traversal the listing and the search
/// share.
#[derive(Debug, Default)]
pub struct Traversal {
    pub rows: Vec<Row>,
    pub skipped: Vec<String>,
    pub opened: usize,
    pub truncated: bool,
}

/// Walks `archive` and returns its rows. A branch that cannot be read is
/// reported in [`Traversal::skipped`] and never stops the walk.
pub fn traverse(
    archive: &Archive,
    names: &NameTables,
    recursive: bool,
    depth: Option<usize>,
    nested: NestedLimits,
    options: &AccessOptions<'_>,
) -> Traversal {
    let mut traversal = Traversal::default();
    let depth_left = if recursive {
        depth.unwrap_or(usize::MAX)
    } else {
        0
    };
    let mut limits = nested;
    let mut stack = vec![Frame {
        archive: ArchiveRef::Root(archive),
        entries: archive.entries(names),
        next: 0,
        depth: 0,
        depth_left,
    }];
    while let Some(frame) = stack.last_mut() {
        if options.cancel.load(Ordering::Relaxed) {
            traversal.truncated = true;
            break;
        }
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
        match archive.open_child(&entry, limits, options) {
            Ok((child, spent)) => {
                limits.spooled = limits.spooled.saturating_add(spent);
                traversal.opened += 1;
                let child_entries = child.entries(names);
                let depth_left = frame.depth_left - 1;
                stack.push(Frame {
                    archive: ArchiveRef::Child(Box::new(child)),
                    entries: child_entries,
                    next: 0,
                    depth: depth + 1,
                    depth_left,
                });
            }
            Err(err) => traversal.skipped.push(format!("{}: {err}", path.display())),
        }
    }
    traversal
}

enum ArchiveRef<'a> {
    Root(&'a Archive),
    Child(Box<Archive>),
}

impl ArchiveRef<'_> {
    fn get(&self) -> &Archive {
        match self {
            ArchiveRef::Root(archive) => archive,
            ArchiveRef::Child(archive) => archive,
        }
    }
}

struct Walk<'a, 'b, 'c> {
    filters: &'a Filters,
    options: &'b SearchOptions<'b>,
    sink: &'c mut dyn FnMut(Event) -> Flow,
    cancel: &'c AtomicBool,
    summary: &'c mut Summary,
    stopped: bool,
}

impl Walk<'_, '_, '_> {
    fn descend(&mut self, archive: &Archive, names: &NameTables) {
        let mut limits = self.options.nested;
        let depth_left = if self.options.recursive {
            self.options.depth.unwrap_or(usize::MAX)
        } else {
            0
        };
        let mut stack = vec![Frame {
            archive: ArchiveRef::Root(archive),
            entries: archive.entries(names),
            next: 0,
            depth: 0,
            depth_left,
        }];
        while let Some(frame) = stack.last_mut() {
            if self.cancel.load(Ordering::Relaxed) {
                self.summary.cancelled = true;
                self.stopped = true;
                return;
            }
            if self.stopped {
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
            let enterable = frame.depth_left > 0 && entry.is_archive_type();
            let row = Row {
                path: path.clone(),
                entry: entry.clone(),
                depth,
                archive: archive.path.archive_display(),
            };
            if self.filters.matches(&row) {
                self.summary.matched += 1;
                if (self.sink)(Event::Match(Box::new(row))) == Flow::Stop {
                    self.stopped = true;
                    return;
                }
                if self
                    .options
                    .max_matches
                    .is_some_and(|max| self.summary.matched >= max)
                {
                    self.stopped = true;
                    self.summary.limit_reached = true;
                    return;
                }
            }
            if !enterable {
                continue;
            }
            let options = AccessOptions {
                executable: self.options.executable,
                executable_error: self.options.executable_error,
                cancel: self.cancel,
            };
            match archive.open_child(&entry, limits, &options) {
                Ok((child, spent)) => {
                    limits.spooled = limits.spooled.saturating_add(spent);
                    self.summary.archives_opened += 1;
                    let child_entries = child.entries(names);
                    let depth_left = frame.depth_left - 1;
                    stack.push(Frame {
                        archive: ArchiveRef::Child(Box::new(child)),
                        entries: child_entries,
                        next: 0,
                        depth: depth + 1,
                        depth_left,
                    });
                }
                Err(err) => {
                    if self.cancel.load(Ordering::Relaxed) {
                        self.summary.cancelled = true;
                        self.stopped = true;
                        return;
                    }
                    let message = format!("{}: {err}", path.display());
                    self.summary.skipped.push(message.clone());
                    (self.sink)(Event::Skipped {
                        archive: archive.path.archive_display(),
                        error: message,
                    });
                }
            }
        }
    }
}
