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
    /// Counters published while the run works, for a caller that shows them.
    /// A run reports through the sink and here; the sink stays authoritative.
    pub activity: Option<&'a Activity>,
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
            activity: None,
        }
    }
}

/// Counters a run keeps current while it works.
///
/// A root archive can take minutes, and the sink only hears about it when it
/// finishes, so a caller that wants a live display reads these instead. They
/// are a running view, not the result: the [`Summary`] and the rows decide what
/// the run found.
#[derive(Debug, Default)]
pub struct Activity {
    roots_total: AtomicUsize,
    roots_started: AtomicUsize,
    roots_done: AtomicUsize,
    archives_opened: AtomicUsize,
    matched: AtomicUsize,
    skipped: AtomicUsize,
    current: Mutex<Option<String>>,
}

/// What [`Activity`] held at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivitySnapshot {
    /// Root archives the scope holds, known before the first one is opened.
    pub roots_total: usize,
    /// Roots a worker has taken on.
    pub roots_started: usize,
    /// Roots whose results have been handed to the sink.
    pub roots_done: usize,
    /// Root and nested archives opened so far.
    pub archives_opened: usize,
    /// Entries that matched so far.
    pub matched: usize,
    /// Branches that could not be read so far.
    pub skipped: usize,
    /// The archive a worker is inside now, empty when none is.
    pub current: String,
}

impl Activity {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> ActivitySnapshot {
        ActivitySnapshot {
            roots_total: self.roots_total.load(Ordering::Relaxed),
            roots_started: self.roots_started.load(Ordering::Relaxed),
            roots_done: self.roots_done.load(Ordering::Relaxed),
            archives_opened: self.archives_opened.load(Ordering::Relaxed),
            matched: self.matched.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            current: self
                .current
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .clone()
                .unwrap_or_default(),
        }
    }

    fn begin(&self, roots: usize) {
        self.roots_total.store(roots, Ordering::Relaxed);
        self.roots_started.store(0, Ordering::Relaxed);
        self.roots_done.store(0, Ordering::Relaxed);
        self.archives_opened.store(0, Ordering::Relaxed);
        self.matched.store(0, Ordering::Relaxed);
        self.skipped.store(0, Ordering::Relaxed);
        *self.current.lock().unwrap_or_else(|err| err.into_inner()) = None;
    }

    fn root_handed_over(&self, done: usize) {
        self.roots_done.store(done, Ordering::Relaxed);
    }

    fn root_taken(&self) {
        self.roots_started.fetch_add(1, Ordering::Relaxed);
    }

    fn opened(&self) {
        self.archives_opened.fetch_add(1, Ordering::Relaxed);
    }

    fn match_found(&self) {
        self.matched.fetch_add(1, Ordering::Relaxed);
    }

    fn branch_skipped(&self) {
        self.skipped.fetch_add(1, Ordering::Relaxed);
    }

    /// Names what the caller would see in a status line right now.
    fn entering(&self, path: &str) {
        let short = path.rsplit(['!', '/', '\\']).next().unwrap_or(path);
        let mut slot = self.current.lock().unwrap_or_else(|err| err.into_inner());
        *slot = Some(short.to_string());
    }

    fn finished(&self) {
        *self.current.lock().unwrap_or_else(|err| err.into_inner()) = None;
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
    if let Some(activity) = options.activity {
        activity.begin(archives.len());
    }
    // Set when the sink stops the run or a limit is reached, so workers stop
    // waiting for a hand-over that will never come.
    let quit = AtomicBool::new(false);
    let sweep = Sweep {
        archives: &archives,
        filters,
        options,
        cancel,
        quit: &quit,
    };
    if workers == 1 {
        sweep_in_order(&sweep, sink, &mut summary);
    } else {
        sweep_in_parallel(&sweep, sink, &mut summary, workers);
    }
    summary.complete = !summary.cancelled
        && !summary.limit_reached
        && !summary.truncated
        && summary.skipped.is_empty();
    if let Some(activity) = options.activity {
        activity.finished();
    }
    Ok(summary)
}

/// Reads every root archive on this thread, handing each result to the sink
/// before the next one is read.
/// What both sweeps read from.
struct Sweep<'a, 'b> {
    archives: &'a [PathBuf],
    filters: &'a Filters,
    options: &'b SearchOptions<'b>,
    cancel: &'a AtomicBool,
    quit: &'a AtomicBool,
}

/// Reads every root archive on this thread, handing each result to the sink
/// before the next one is read.
fn sweep_in_order(
    sweep: &Sweep<'_, '_>,
    sink: &mut dyn FnMut(Event) -> Flow,
    summary: &mut Summary,
) {
    let archives = sweep.archives;
    for (index, file) in archives.iter().enumerate() {
        if sweep.cancel.load(Ordering::Relaxed) {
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
        if let Some(activity) = sweep.options.activity {
            activity.root_taken();
        }
        let part = read_root(
            file,
            &archive_name,
            sweep.filters,
            sweep.options,
            sink,
            sweep.cancel,
            sweep.quit,
        );
        let stopped = part.stopped;
        merge(summary, part.summary);
        if let Some(activity) = sweep.options.activity {
            activity.root_handed_over(index + 1);
        }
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
    sweep: &Sweep<'_, '_>,
    sink: &mut dyn FnMut(Event) -> Flow,
    summary: &mut Summary,
    workers: usize,
) {
    let archives = sweep.archives;
    let cancel = sweep.cancel;
    let quit = sweep.quit;
    let options = sweep.options;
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
                    if cancel.load(Ordering::Relaxed) || quit.load(Ordering::Relaxed) {
                        return;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= total {
                        return;
                    }
                    // Wait for the sink to get within the window. The wait has
                    // a deadline so a cancelled or stopped run leaves promptly.
                    let mut guard = shared.lock().unwrap_or_else(|err| err.into_inner());
                    while index >= guard.handed + window {
                        if cancel.load(Ordering::Relaxed) || quit.load(Ordering::Relaxed) {
                            return;
                        }
                        let (held, _) = ready
                            .wait_timeout(guard, Duration::from_millis(20))
                            .unwrap_or_else(|err| err.into_inner());
                        guard = held;
                    }
                    drop(guard);
                    if let Some(activity) = options.activity {
                        activity.root_taken();
                    }
                    let file = &archives[index];
                    let archive_name = canonical_root(file);
                    let mut run = RootRun::default();
                    {
                        let events = &mut run.events;
                        let mut buffer = |event: Event| {
                            events.push(event);
                            Flow::Continue
                        };
                        let part = read_root(
                            file,
                            &archive_name,
                            sweep.filters,
                            options,
                            &mut buffer,
                            cancel,
                            quit,
                        );
                        run.summary = part.summary;
                        run.stopped = part.stopped;
                    }
                    if quit.load(Ordering::Relaxed) {
                        return;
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
            if let Some(activity) = options.activity {
                activity.root_handed_over(index + 1);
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
        // Whatever ended the loop, workers must not wait for a hand-over that
        // will not happen.
        quit.store(true, Ordering::Release);
        ready.notify_all();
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
    quit: &AtomicBool,
) -> RootReport {
    let mut summary = Summary::default();
    let access_options = AccessOptions {
        executable: options.executable,
        executable_error: options.executable_error,
        cancel,
    };
    let root_path = ResourcePath::root(canonical_root(file));
    if let Some(activity) = options.activity {
        activity.entering(archive_name);
    }
    let archive = match Archive::open_file(file, root_path, &access_options) {
        Ok(archive) => archive,
        Err(err) => {
            summary.skipped.push(format!("{}: {err}", file.display()));
            if let Some(activity) = options.activity {
                activity.branch_skipped();
            }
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
    if let Some(activity) = options.activity {
        activity.opened();
    }
    let names = match access::load_name_tables(file, options.name_files) {
        Ok(names) => names,
        Err(reason) => {
            summary
                .skipped
                .push(format!("{}: {reason}", file.display()));
            if let Some(activity) = options.activity {
                activity.branch_skipped();
            }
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
            quit,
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
    /// Set when the run ends early for a reason other than cancellation.
    quit: &'c AtomicBool,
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
            if self.quit.load(Ordering::Relaxed) {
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
                if let Some(activity) = self.options.activity {
                    activity.match_found();
                }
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
                    if let Some(activity) = self.options.activity {
                        activity.opened();
                        activity.entering(&path.display().to_string());
                    }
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
                    if let Some(activity) = self.options.activity {
                        activity.branch_skipped();
                    }
                    (self.sink)(Event::Skipped {
                        archive: archive.path.archive_display(),
                        error: message,
                    });
                }
            }
        }
    }
}
