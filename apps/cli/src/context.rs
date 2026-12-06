//! The shared state of one CLI invocation.
//!
//! The executable is opened once, the name tables are read once per archive
//! file, and the same table-of-contents access is applied to every archive,
//! nested ones included. Commands ask this context for an archive or for a
//! canonical path selection; they never decide the access mode themselves.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use lforge_core::access::{
    self, AccessOptions, Archive, ArchiveEntry, ExecutableContext, NameTables, Resolved,
};
use lforge_core::resource;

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
    /// Why the supplied executable could not be used. Archive access fails
    /// with this reason instead of guessing at a processed table.
    executable_error: Option<String>,
    /// The directory used to find a root file named by a canonical path.
    root_dir: Option<PathBuf>,
    cancel: AtomicBool,
    tables: RefCell<HashMap<PathBuf, Rc<NameTables>>>,
}

impl Context {
    /// Opens the executable once. A supplied executable that cannot be read is
    /// reported when an archive needs it.
    pub fn new(executable: Option<&Path>, root_dir: Option<&Path>) -> Result<Self, String> {
        let (executable, executable_error) = match executable {
            Some(path) => match ExecutableContext::open(path) {
                Ok(context) => (Some(context), None),
                Err(err) => (None, Some(err.to_string())),
            },
            None => (None, None),
        };
        Ok(Self {
            executable,
            executable_error,
            root_dir: root_dir.map(Path::to_path_buf),
            cancel: AtomicBool::new(false),
            tables: RefCell::new(HashMap::new()),
        })
    }

    /// The executable path as the caller supplied it.
    pub fn executable_path(&self) -> Option<&Path> {
        self.executable.as_ref().map(|context| context.path())
    }

    pub(crate) fn options(&self) -> AccessOptions<'_> {
        AccessOptions {
            executable: self.executable.as_ref(),
            executable_error: self.executable_error.as_deref(),
            cancel: &self.cancel,
        }
    }

    /// Opens the archive a canonical path with no entry component names.
    pub fn open_named(&self, text: &str) -> Result<Archive, String> {
        let (root, components) = resource::split_canonical(text)
            .ok_or_else(|| format!("'{text}' is not a canonical path"))?;
        if !components.is_empty() {
            return Err(format!(
                "'{text}' names an entry; this operation takes an archive path"
            ));
        }
        let file = self.locate(&root)?;
        self.open(&file)
    }

    /// Opens an entry of `archive` as another archive, with the same
    /// executable and the same table-of-contents access.
    pub fn open_child(
        &self,
        archive: &Archive,
        entry: &ArchiveEntry,
        limits: lforge_core::access::NestedLimits,
    ) -> Result<(Archive, u64), String> {
        let options = self.options();
        archive
            .open_child(entry, limits, &options)
            .map_err(|err| err.to_string())
    }

    /// The directory that holds the supplied executable, if one is usable.
    /// Archive output must stay outside it: the installation is read only.
    pub fn executable_dir(&self) -> Option<PathBuf> {
        self.executable_path()
            .and_then(|path| path.parent())
            .map(Path::to_path_buf)
    }

    /// Opens `file` and reads its table of contents.
    pub fn open(&self, file: &Path) -> Result<Archive, String> {
        let options = self.options();
        let path = resource::ResourcePath::root(access::canonical_root(file));
        Archive::open_file(file, path, &options).map_err(|err| err.to_string())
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
        let options = self.options();
        access::resolve_path(&file, &components, &tables, &options)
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
        let options = self.options();
        let mut resolved = access::resolve_path(&file, ancestors, &tables, &options)?;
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
        // A folder prefix selects a subtree.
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
