//! The shared state of one CLI invocation.
//!
//! The executable is opened once, the name tables are read once per archive
//! file, and one access strategy is applied to every archive, nested ones
//! included. Commands ask this context for an archive or for a canonical path
//! selection; they never decide the access mode themselves.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use lforge_core::access::{
    self, AccessOptions, Archive, ArchiveEntry, ExecutableContext, NameTables, Resolved,
};
use lforge_core::resource;
use lforge_rage9::rpf::Progress;

/// What a canonical path or archive argument selected.
pub struct Selection {
    /// The archive the selection is in.
    pub archive: Archive,
    /// The folder prefix inside the archive, when the path named a folder.
    pub prefix: Option<String>,
    /// The entries the path selects.
    pub entries: Vec<ArchiveEntry>,
    /// Whether the path named exactly one entry.
    pub single: bool,
}

pub struct Context {
    /// The executable context, when one was supplied and could be opened.
    executable: Option<ExecutableContext>,
    /// Why the supplied executable could not be used. Native access is not
    /// attempted when this is set; the archive is read through recovery and
    /// the reason is reported.
    executable_error: Option<String>,
    /// The directory used to find a root file named by a canonical path.
    root_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    cancel: AtomicBool,
    tables: RefCell<HashMap<PathBuf, Rc<NameTables>>>,
}

impl Context {
    /// Opens the executable once. A supplied executable that cannot be read is
    /// not a usage error: it is reported as the reason recovery was used.
    pub fn new(
        executable: Option<&Path>,
        root_dir: Option<&Path>,
        no_cache: bool,
    ) -> Result<Self, String> {
        let (executable, executable_error) = match executable {
            Some(path) => match ExecutableContext::open(path) {
                Ok(context) => (Some(context), None),
                Err(err) => (None, Some(err.to_string())),
            },
            None => (None, None),
        };
        let cache_dir = (!no_cache)
            .then(lforge_core::data_dir)
            .flatten()
            .map(|dir| dir.join("cache").join("rpf"));
        Ok(Self {
            executable,
            executable_error,
            root_dir: root_dir.map(Path::to_path_buf),
            cache_dir,
            cancel: AtomicBool::new(false),
            tables: RefCell::new(HashMap::new()),
        })
    }

    /// The executable path as the caller supplied it.
    pub fn executable_path(&self) -> Option<&Path> {
        self.executable.as_ref().map(|context| context.path())
    }

    fn options<'a>(&'a self, progress: &'a Progress, lazy: bool) -> AccessOptions<'a> {
        AccessOptions {
            executable: self.executable.as_ref(),
            executable_error: self.executable_error.as_deref(),
            cache_dir: self.cache_dir.as_deref(),
            progress,
            cancel: &self.cancel,
            lazy_recovery: lazy,
        }
    }

    /// Opens the archive a canonical path with no entry component names.
    ///
    /// `lazy` skips a recovery scan, for a caller that needs the access mode
    /// but not the entries.
    pub fn open_named(&self, text: &str, lazy: bool) -> Result<Archive, String> {
        let (root, components) = resource::split_canonical(text)
            .ok_or_else(|| format!("'{text}' is not a canonical path"))?;
        if !components.is_empty() {
            return Err(format!(
                "'{text}' names an entry; this operation takes an archive path"
            ));
        }
        let file = self.locate(&root)?;
        self.open(&file, lazy)
    }

    /// Opens an entry of `archive` as another archive, with the same
    /// executable and the same access strategy.
    pub fn open_child(
        &self,
        archive: &Archive,
        entry: &ArchiveEntry,
        limits: lforge_core::access::NestedLimits,
    ) -> Result<(Archive, u64), String> {
        let progress = Progress::default();
        let options = self.options(&progress, false);
        self.with_progress(&progress, || {
            archive
                .open_child(entry, limits, &options)
                .map_err(|err| err.to_string())
        })
    }

    /// The directory that holds the supplied executable, if one is usable.
    /// Archive output must stay outside it: the installation is read only.
    pub fn executable_dir(&self) -> Option<PathBuf> {
        self.executable_path()
            .and_then(|path| path.parent())
            .map(Path::to_path_buf)
    }

    /// Opens `file` with the shared access strategy.
    ///
    /// `lazy` skips a recovery scan, for a caller that needs the access mode
    /// but not the entries.
    pub fn open(&self, file: &Path, lazy: bool) -> Result<Archive, String> {
        let progress = Progress::default();
        let options = self.options(&progress, lazy);
        let path = resource::ResourcePath::root(access::canonical_root(file));
        self.with_progress(&progress, || {
            Archive::open_file(file, path, &options).map_err(|err| err.to_string())
        })
    }

    /// Shows the scan fraction on a terminal while an archive is opened. The
    /// thread ends when the open returns.
    fn with_progress<T>(&self, progress: &Progress, open: impl FnOnce() -> T) -> T {
        let show = io::stderr().is_terminal();
        if !show {
            return open();
        }
        let (done, finished) = mpsc::channel::<()>();
        let result = thread::scope(|scope| {
            let progress = &*progress;
            scope.spawn(move || report_progress(&finished, progress));
            let result = open();
            drop(done);
            result
        });
        if progress.total() > 0 && !self.cancel.load(Ordering::Relaxed) {
            eprint!("\r{:16}\r", "");
        }
        result
    }

    /// The name tables that apply to archives read from `origin`, read once.
    pub fn tables(&self, origin: &Path, name_files: &[PathBuf]) -> Result<Rc<NameTables>, String> {
        if let Some(tables) = self.tables.borrow().get(origin) {
            return Ok(Rc::clone(tables));
        }
        let tables = Rc::new(access::load_name_tables(origin, name_files)?);
        self.tables
            .borrow_mut()
            .insert(origin.to_path_buf(), Rc::clone(&tables));
        Ok(tables)
    }

    /// Finds the file a canonical path's root component names. A path is used
    /// as given; a bare file name is looked for in the configured root
    /// directory.
    fn locate(&self, root: &str) -> Result<PathBuf, String> {
        let candidate = PathBuf::from(root);
        if candidate.is_file() {
            return Ok(candidate);
        }
        if let Some(directory) = &self.root_dir {
            let joined = directory.join(root);
            if joined.is_file() {
                return Ok(joined);
            }
        }
        Err(format!(
            "cannot open {root}: no such file (a canonical path starts with the archive file)"
        ))
    }

    /// Resolves a canonical path to the archive and entry it names.
    pub fn resolve(
        &self,
        text: &str,
        name_files: &[PathBuf],
    ) -> Result<Resolved, access::ResolveError> {
        let (root, components) = resource::split_canonical(text)
            .ok_or_else(|| unresolved(format!("'{text}' is not a canonical path")))?;
        let file = self.locate(&root).map_err(unresolved)?;
        let tables = self.tables(&file, name_files).map_err(unresolved)?;
        let progress = Progress::default();
        let options = self.options(&progress, false);
        self.with_progress(&progress, || {
            access::resolve_path(&file, &components, &tables, &options)
        })
    }

    /// Selects the entries a canonical path names: one entry, a folder
    /// subtree, or the whole archive.
    pub fn select(
        &self,
        text: &str,
        name_files: &[PathBuf],
    ) -> Result<Selection, access::ResolveError> {
        let (root, components) = resource::split_canonical(text)
            .ok_or_else(|| unresolved(format!("'{text}' is not a canonical path")))?;
        let file = self.locate(&root).map_err(unresolved)?;
        let tables = self.tables(&file, name_files).map_err(unresolved)?;
        let (last, ancestors) = match components.split_last() {
            Some((last, ancestors)) => (Some(last), ancestors),
            None => (None, &[][..]),
        };
        let progress = Progress::default();
        let options = self.options(&progress, false);
        let mut resolved = self.with_progress(&progress, || {
            access::resolve_path(&file, ancestors, &tables, &options)
        })?;
        // The ancestors name archives, so the last one is entered as well:
        // the selection is made in the archive it holds, not in its parent.
        let mut archive = resolved.archive;
        if let Some(entry) = resolved.entry.take() {
            let (child, _) = self
                .open_child(
                    &archive,
                    &entry,
                    lforge_core::access::NestedLimits::default(),
                )
                .map_err(access::ResolveError::Nested)?;
            archive = child;
        }
        let entries = archive.entries(&tables);
        let Some((component, occurrence)) = last else {
            return Ok(Selection {
                archive,
                prefix: None,
                entries,
                single: false,
            });
        };
        let exact: Vec<ArchiveEntry> = entries
            .iter()
            .filter(|entry| access::matches_component(entry, component, *occurrence))
            .cloned()
            .collect();
        match exact.len() {
            1 => {
                return Ok(Selection {
                    archive,
                    prefix: None,
                    entries: exact,
                    single: true,
                });
            }
            0 => {}
            _ => {
                return Err(access::ResolveError::Ambiguous {
                    archive: archive.path.archive_display(),
                    component: component.clone(),
                    candidates: exact.iter().map(ArchiveEntry::display).collect(),
                });
            }
        }
        // A folder prefix selects a subtree. Native names carry their own
        // folders; a recovered entry has no folder at all.
        let needle = format!("{}/", component.replace('\\', "/").to_ascii_lowercase());
        let subtree: Vec<ArchiveEntry> = entries
            .into_iter()
            .filter(|entry| {
                entry
                    .display()
                    .replace('\\', "/")
                    .to_ascii_lowercase()
                    .starts_with(&needle)
            })
            .collect();
        if subtree.is_empty() {
            return Err(access::ResolveError::Missing {
                archive: archive.path.archive_display(),
                component: component.clone(),
                mode: archive.mode(),
            });
        }
        Ok(Selection {
            archive,
            prefix: Some(component.clone()),
            entries: subtree,
            single: false,
        })
    }
}

/// A failure that happens before any archive is opened, in the shape a caller
/// that reports `ResolveError` understands.
fn unresolved(reason: String) -> access::ResolveError {
    access::ResolveError::Root(reason)
}

/// Reports scan progress until the workload drops its sender.
///
/// A disconnected channel is the signal to stop, not a reason to retry: a loop
/// that treats every `recv_timeout` error alike would spin at full speed after
/// the work returned and never let its thread be joined.
pub(crate) fn report_progress(finished: &mpsc::Receiver<()>, progress: &Progress) {
    loop {
        match finished.recv_timeout(Duration::from_millis(200)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if let Some(fraction) = progress.fraction() {
            eprint!("\rindexing {:5.1}%", fraction * 100.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// The progress thread must end when the workload finishes. A loop that
    /// retries on a disconnected channel burns a core and never returns, which
    /// hangs the process on any terminal that shows progress.
    #[test]
    fn the_progress_reporter_stops_when_the_work_returns() {
        let (done, finished) = mpsc::channel::<()>();
        let progress = Progress::default();
        let (report, ended) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            report_progress(&finished, &progress);
            let _ = report.send(());
        });
        drop(done);
        match ended.recv_timeout(Duration::from_secs(5)) {
            Ok(()) => worker.join().expect("the reporter thread"),
            Err(_) => panic!("the progress reporter did not stop when its sender was dropped"),
        }
    }
}
