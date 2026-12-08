//! Runtime assembly of a bounded world scene from game archives.
//!
//! This crate deliberately holds no persistent state. Every scene is decoded
//! from the installed game while the caller is running, and every map, asset
//! and texture it produces is released with the returned value. The scene is
//! bounded by the caller's [`ProbeRequest`] limits, per-asset and aggregate
//! decoded-byte budgets, and expanded-scene limits.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lforge_core::access::{
    self, AccessOptions, Archive, ArchiveEntry, ExecutableContext, NameTables, NestedLimits,
};
use lforge_core::resource::ResourcePath;
use lforge_model::{self as model, TextureProvider};
use lforge_scene::Scene;
use lforge_texture::StoreSet;
use lforge_world::{AssetKind, Placement, ProbeError, ProbeReport, run_probe_with_cancel};
pub use lforge_world::{
    ContentSelection, ContentSetReport, DiscoveryLimits, MapTier, ProbeRequest, ProbeStatus,
};

mod identity;

/// How the runtime chooses placements from the resolver report.
///
/// An empty filter includes every resolved placement. When either list is
/// non-empty, a placement is included when its archetype name is listed or its
/// position matches one of the listed coordinates. This lets a caller assemble
/// a small, explicit scene without changing the resolver's support scope.
/// `tiers` restricts the selected map tier, and `terrain` selects or excludes
/// terrain maps without naming individual tiles.
#[derive(Clone, Debug, Default)]
pub struct SceneFilter {
    pub archetype_names: Vec<String>,
    pub positions: Vec<[f32; 3]>,
    pub tiers: Vec<lforge_world::MapTier>,
    pub terrain: Option<bool>,
}

impl SceneFilter {
    fn includes(&self, placement: &Placement) -> bool {
        let has_name_or_position_filter =
            !self.archetype_names.is_empty() || !self.positions.is_empty();
        let name_matches = placement
            .archetype_name
            .as_resolved()
            .is_some_and(|name| self.archetype_names.iter().any(|wanted| wanted == name));
        let position_matches = self.positions.iter().any(|wanted| {
            (placement.position[0] - wanted[0]).abs() < 1e-3
                && (placement.position[1] - wanted[1]).abs() < 1e-3
                && (placement.position[2] - wanted[2]).abs() < 1e-3
        });
        if has_name_or_position_filter && !name_matches && !position_matches {
            return false;
        }
        if !self.tiers.is_empty() && !self.tiers.contains(&placement.tier) {
            return false;
        }
        let terrain = placement.map.path.display().contains("terrain");
        if self.terrain.is_some_and(|wanted| wanted != terrain) {
            return false;
        }
        true
    }
}

/// One probe and the placements it contributes to the scene.
#[derive(Clone, Debug)]
pub struct SceneProbe {
    pub request: ProbeRequest,
    pub filter: SceneFilter,
}

/// Hard bounds on the assembled scene.
///
/// These are counts of the expanded scene the renderer receives, not source
/// archive bytes. Zero is rejected because a scene with no capacity is not a
/// useful runtime request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneLimits {
    pub max_instances: usize,
    pub max_vertices: u64,
    pub max_triangles: u64,
    pub max_indices: u64,
    pub max_materials: usize,
    pub max_textures: usize,
}

impl Default for SceneLimits {
    fn default() -> Self {
        Self {
            max_instances: 100_000,
            max_vertices: 50_000_000,
            max_triangles: 50_000_000,
            max_indices: 150_000_000,
            max_materials: 1_000_000,
            max_textures: 1_000_000,
        }
    }
}

impl SceneLimits {
    fn validate(self) -> Result<(), LoadError> {
        if self.max_instances == 0
            || self.max_vertices == 0
            || self.max_triangles == 0
            || self.max_indices == 0
            || self.max_materials == 0
            || self.max_textures == 0
        {
            return Err(LoadError::InvalidRequest(
                "scene instance, vertex, triangle, index, material and texture limits must be positive"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// One runtime load request.
#[derive(Clone, Debug)]
pub struct WorldSceneRequest {
    /// Each probe contributes its resolved placements. The requests must use
    /// the same archive root as [`Self::archive_root`].
    pub probes: Vec<SceneProbe>,
    /// The archive file the asset paths are relative to. Usually `levels.rpf`.
    pub archive_root: PathBuf,
    /// The game executable that supplies canonical names and access tables.
    pub executable: PathBuf,
    /// Maximum bytes for one decoded asset payload.
    pub max_asset_bytes: u64,
    /// Maximum cumulative bytes for unique decoded asset payloads and external
    /// texture payloads. Cache hits add no bytes.
    pub max_decoded_bytes: u64,
    /// Optional game root whose `data/ttdb` holds texture stores; `None` uses
    /// neutral material colours.
    pub texture_root: Option<PathBuf>,
    /// Hard bounds on the expanded scene.
    pub scene_limits: SceneLimits,
}

impl WorldSceneRequest {
    fn validate(&self) -> Result<(), LoadError> {
        if self.probes.is_empty() {
            return Err(LoadError::InvalidRequest(
                "at least one probe request is required".into(),
            ));
        }
        if self.max_asset_bytes == 0 {
            return Err(LoadError::InvalidRequest(
                "the per-asset decoded byte budget must be positive".into(),
            ));
        }
        if self.max_decoded_bytes == 0 {
            return Err(LoadError::InvalidRequest(
                "the aggregate decoded byte budget must be positive".into(),
            ));
        }
        self.scene_limits.validate()?;
        if !self.archive_root.is_file() {
            return Err(LoadError::InvalidRequest(format!(
                "archive root does not exist: {}",
                self.archive_root.display()
            )));
        }
        if !self.executable.is_file() {
            return Err(LoadError::InvalidRequest(format!(
                "executable does not exist: {}",
                self.executable.display()
            )));
        }
        let root = std::fs::canonicalize(&self.archive_root).map_err(|error| {
            LoadError::InvalidRequest(format!(
                "cannot resolve archive root {}: {error}",
                self.archive_root.display()
            ))
        })?;
        for probe in &self.probes {
            let scope = probe.request.archive.to_string_lossy();
            let scope_root = scope
                .split_once('!')
                .map_or(probe.request.archive.as_path(), |(root, _)| Path::new(root));
            let resolved = std::fs::canonicalize(scope_root).map_err(|error| {
                LoadError::InvalidRequest(format!(
                    "cannot resolve probe archive {}: {error}",
                    probe.request.archive.display()
                ))
            })?;
            if resolved != root {
                return Err(LoadError::InvalidRequest(format!(
                    "probe archive {} does not belong to the request archive root",
                    probe.request.archive.display()
                )));
            }
        }
        Ok(())
    }
}

/// The assembled scene plus the evidence needed to explain it.
pub struct WorldScene {
    pub scene: Scene,
    pub reports: Vec<ProbeReport>,
    pub counts: SceneCounts,
    pub budget: BudgetReport,
    pub textures: Option<TextureUsageReport>,
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneCounts {
    pub selected: usize,
    pub placed: usize,
    pub skipped_unresolved: usize,
    /// Dictionary placements whose dictionary was readable but did not yield
    /// the one member the archetype names. The reason names the member key.
    pub skipped_dictionary: usize,
    /// Placements whose asset was missing, unreadable or unsupported. The
    /// rest of the area still loads and the reason is in the diagnostics.
    pub skipped_asset: usize,
    /// Decoded assets: a drawable, a fragment or one dictionary member. Two
    /// members of one dictionary count as two assets.
    pub unique_assets: usize,
    /// Resource payloads read from the archive. Every member of a dictionary
    /// shares one payload, so this stays below the asset count when
    /// dictionaries are loaded.
    pub unique_payloads: usize,
    /// Placements a later probe offered again. Two scopes can name the same
    /// map, and the placement is contributed once.
    pub duplicate_placements: usize,
    pub cache_hits: usize,
    pub terrain_instances: usize,
    pub scene_meshes: u64,
    pub scene_vertices: u64,
    pub scene_triangles: u64,
    pub scene_indices: u64,
    pub scene_materials: u64,
    pub scene_textures: u64,
}

/// Byte accounting for one scene load.
///
/// `asset_bytes` and `texture_bytes` are cumulative unique payload bytes. They
/// do not describe the retained decoded `Scene`, GPU memory or peak process
/// memory. `cache_hits` counts placements that reused a decoded asset and added
/// no payload bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BudgetReport {
    pub limit: u64,
    pub asset_bytes: u64,
    pub texture_bytes: u64,
    pub decoded_bytes: u64,
    pub cache_hits: usize,
    /// Asset payloads the budget charged. A drawable dictionary is one
    /// payload however many of its members a load decodes.
    pub unique_payloads: usize,
}

/// External texture-provider outcomes for one load.
///
/// These counters describe provider lookups, not the expanded scene's texture
/// slots. Embedded textures are included in [`SceneCounts::scene_textures`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureUsageReport {
    pub lookups: u64,
    pub resolved: u64,
    pub unique: u64,
    pub missing: u64,
    pub failed: u64,
    pub ambiguous: u64,
    pub bytes: u64,
    pub limit_hit: bool,
}

/// Why a runtime scene could not be assembled.
#[derive(Debug)]
pub enum LoadError {
    InvalidRequest(String),
    Probe(ProbeError),
    Archive(String),
    Decode(String),
    Budget(String),
    Cancelled,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(reason) => f.write_str(reason),
            Self::Probe(error) => write!(f, "resolver failed: {error}"),
            Self::Archive(reason) => write!(f, "asset archive error: {reason}"),
            Self::Decode(reason) => write!(f, "asset decode error: {reason}"),
            Self::Budget(reason) => write!(f, "resource budget exceeded: {reason}"),
            Self::Cancelled => f.write_str("the scene load was cancelled"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<ProbeError> for LoadError {
    fn from(value: ProbeError) -> Self {
        match value {
            ProbeError::Cancelled => Self::Cancelled,
            other => Self::Probe(other),
        }
    }
}

struct DecodeBudget {
    limit: u64,
    used: Mutex<u64>,
    asset_used: Mutex<u64>,
    hit: AtomicBool,
}

impl DecodeBudget {
    fn new(limit: u64) -> Self {
        Self {
            limit,
            used: Mutex::new(0),
            asset_used: Mutex::new(0),
            hit: AtomicBool::new(false),
        }
    }

    fn remaining(&self) -> u64 {
        let used = *self.used.lock().unwrap_or_else(|error| error.into_inner());
        self.limit.saturating_sub(used)
    }

    fn reserve(&self, bytes: u64, asset: bool) -> Result<(), String> {
        let mut used = self.used.lock().unwrap_or_else(|error| error.into_inner());
        let next = used.checked_add(bytes).ok_or_else(|| {
            self.hit.store(true, Ordering::Relaxed);
            format!("the decoded byte count overflows at {used} + {bytes}")
        })?;
        if next > self.limit {
            self.hit.store(true, Ordering::Relaxed);
            return Err(format!(
                "the decoded byte total would be {next}, over the {} byte limit",
                self.limit
            ));
        }
        *used = next;
        if asset {
            let mut assets = self
                .asset_used
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *assets = assets.checked_add(bytes).unwrap_or(u64::MAX);
        }
        Ok(())
    }

    fn reserve_asset(&self, bytes: u64) -> Result<(), String> {
        self.reserve(bytes, true)
    }

    fn reserve_texture(&self, bytes: u64) -> Result<(), String> {
        self.reserve(bytes, false)
    }

    fn used(&self) -> u64 {
        *self.used.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn asset_used(&self) -> u64 {
        *self
            .asset_used
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn limit_hit(&self) -> bool {
        self.hit.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct TextureUsage {
    lookups: AtomicU64,
    resolved: AtomicU64,
    unique: Mutex<HashSet<u64>>,
    missing: AtomicU64,
    failed: AtomicU64,
    ambiguous: AtomicU64,
    bytes: AtomicU64,
    limit_hit: AtomicBool,
}

impl TextureUsage {
    fn report(&self) -> TextureUsageReport {
        TextureUsageReport {
            lookups: self.lookups.load(Ordering::Relaxed),
            resolved: self.resolved.load(Ordering::Relaxed),
            unique: self
                .unique
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .len() as u64,
            missing: self.missing.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            ambiguous: self.ambiguous.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            limit_hit: self.limit_hit.load(Ordering::Relaxed),
        }
    }
}

struct Stores<'a> {
    stores: Option<StoreSet>,
    sources: Option<TextureSources>,
    budget: Arc<DecodeBudget>,
    usage: Arc<TextureUsage>,
    cancel: &'a AtomicBool,
}

struct DictionarySlot {
    archive: Arc<Archive>,
    entry: ArchiveEntry,
    system_len: u64,
    path: String,
}

/// The native texture dictionaries and the duplicate table the game ships
/// beside the world archives.
///
/// A drawable's 32-bit name hash is only meaningful inside a dictionary, so a
/// reference that has no global store key is looked up here by that hash. The
/// duplicate table maps referenced keys to the stored key that holds the same
/// texture.
struct TextureSources {
    dictionaries: DictionaryCatalog,
    duplicates: Option<lforge_texture::DuplicateTable>,
}

struct DictionaryCatalog {
    slots: Vec<DictionarySlot>,
    by_hash: HashMap<u32, Vec<(u32, u32)>>,
}

impl TextureSources {
    /// The duplicate table's path inside `textures.rpf`.
    const DUPLICATES: &'static str = "ttdb/globalduplicates.ztdup";

    fn scan(
        game_root: &Path,
        executable: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<Self>, String> {
        // World texture dictionaries live in `textures.rpf`. The type-5 rows
        // in `data.rpf` are scaleform UI dictionaries; indexing them would put
        // unrelated names in the same 32-bit hash namespace and cost a full
        // nested-archive traversal, so they are deliberately outside this
        // declared search.
        let root = game_root.join("textures.rpf");
        if !root.is_file() {
            return Ok(None);
        }
        let AssetReader {
            root: archive,
            tables,
            executable: context,
        } = AssetReader::open(&root, executable, cancel).map_err(|error| error.to_string())?;
        let mut catalog = DictionaryCatalog {
            slots: Vec::new(),
            by_hash: HashMap::new(),
        };
        let mut visited = HashSet::new();
        visited.insert(archive.path.display());
        let archive = Arc::new(archive);
        let duplicates = Self::load_duplicates(&archive, &tables, cancel);
        walk_dictionaries(
            Arc::clone(&archive),
            &tables,
            &context,
            0,
            cancel,
            &mut catalog,
            &mut visited,
        )?;
        Ok(Some(Self {
            dictionaries: catalog,
            duplicates,
        }))
    }

    /// Reads and parses the duplicate table when `textures.rpf` carries one. A
    /// missing or unreadable table is not fatal: the references it would have
    /// translated stay unresolved, and the reason is logged.
    fn load_duplicates(
        archive: &Archive,
        tables: &NameTables,
        cancel: &AtomicBool,
    ) -> Option<lforge_texture::DuplicateTable> {
        let entry = archive.entries(tables).into_iter().find(|entry| {
            let path = entry.display().to_string();
            path.ends_with(Self::DUPLICATES)
        })?;
        let mut bytes = Vec::new();
        if let Err(error) = archive.write_entry(&entry, &mut bytes, 64 * 1024 * 1024, cancel) {
            log::warn!("skipping duplicate table {}: {error}", entry.display());
            return None;
        }
        match lforge_texture::DuplicateTable::from_bytes(&bytes) {
            Ok(table) => {
                if table.conflicts() > 0 {
                    log::warn!(
                        "the duplicate table {} declares {} keys with different targets; those keys stay untranslated",
                        entry.display(),
                        table.conflicts()
                    );
                }
                Some(table)
            }
            Err(error) => {
                log::warn!("skipping duplicate table {}: {error}", entry.display());
                None
            }
        }
    }

    fn find(&self, hash: u32) -> &[(u32, u32)] {
        self.dictionaries.find(hash)
    }

    fn open(
        &self,
        slot: usize,
        cancel: &AtomicBool,
    ) -> Result<lforge_texture::DictionaryStore, String> {
        self.dictionaries.open(slot, cancel)
    }
}

impl DictionaryCatalog {
    fn find(&self, hash: u32) -> &[(u32, u32)] {
        self.by_hash.get(&hash).map_or(&[], Vec::as_slice)
    }

    fn open(
        &self,
        slot: usize,
        cancel: &AtomicBool,
    ) -> Result<lforge_texture::DictionaryStore, String> {
        let slot = self
            .slots
            .get(slot)
            .ok_or_else(|| "the dictionary index is stale".to_string())?;
        let mut bytes = Vec::new();
        slot.archive
            .write_entry(&slot.entry, &mut bytes, u64::MAX, cancel)
            .map_err(|error| format!("{}: {error}", slot.path))?;
        lforge_texture::DictionaryStore::from_bytes(bytes, slot.system_len)
            .map_err(|error| format!("{}: {error}", slot.path))
    }
}

fn walk_dictionaries(
    archive: Arc<Archive>,
    tables: &NameTables,
    executable: &ExecutableContext,
    depth: u32,
    cancel: &AtomicBool,
    catalog: &mut DictionaryCatalog,
    visited: &mut HashSet<String>,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    for entry in archive.entries(tables) {
        if entry.type_id == Some(5) {
            let (split, bytes) = match archive.resource_split_bytes(&entry, cancel) {
                Ok(split) => split,
                Err(error) => {
                    log::warn!("skipping texture dictionary {}: {error}", entry.display());
                    continue;
                }
            };
            let system_len = usize::try_from(split.system_len)
                .map_err(|_| "the dictionary system segment is not addressable".to_string())?;
            let hashes =
                match lforge_core::dictionary::hashes(&bytes[..system_len], split.graphics_len) {
                    Ok(hashes) => hashes,
                    Err(error) => {
                        log::warn!("skipping texture dictionary {}: {error}", entry.display());
                        continue;
                    }
                };
            let slot = u32::try_from(catalog.slots.len())
                .map_err(|_| "the dictionary index does not fit u32".to_string())?;
            let path = archive.entry_path(&entry).display();
            catalog.slots.push(DictionarySlot {
                archive: archive.clone(),
                entry,
                system_len: split.system_len,
                path,
            });
            for (hash, texture) in hashes {
                catalog
                    .by_hash
                    .entry(hash)
                    .or_default()
                    .push((slot, texture));
            }
        } else if entry.is_archive_type() && depth < 8 {
            let child_path = archive.entry_path(&entry).display();
            if !visited.insert(child_path.clone()) {
                continue;
            }
            let options = AccessOptions {
                executable: Some(executable),
                executable_error: None,
                cancel,
            };
            match archive.open_child(&entry, NestedLimits::default(), &options) {
                Ok((child, _)) => {
                    walk_dictionaries(
                        Arc::new(child),
                        tables,
                        executable,
                        depth + 1,
                        cancel,
                        catalog,
                        visited,
                    )?;
                }
                Err(error) => {
                    log::warn!(
                        "skipping nested texture archive {}: {error}",
                        entry.display()
                    );
                }
            }
        }
    }
    Ok(())
}

impl Stores<'_> {
    /// Resolves a reference whose 64-bit store key is absent. The 32-bit hash
    /// is only unique inside one dictionary, so more than one hit is reported
    /// as ambiguous rather than resolved by preference. A `None` hash is a
    /// missing reference, not a licence to guess one.
    fn resolve_dictionary(&self, reference: &model::TextureReference) -> model::TextureResolution {
        let Some(hash) = reference.hash32 else {
            self.usage.missing.fetch_add(1, Ordering::Relaxed);
            return model::TextureResolution::Missing;
        };
        let Some(sources) = &self.sources else {
            self.usage.missing.fetch_add(1, Ordering::Relaxed);
            return model::TextureResolution::Missing;
        };
        let hits = sources.find(hash);
        if std::env::var_os("LFORGE_TEXTURE_TRACE").is_some() {
            let candidates = hits
                .iter()
                .map(|(slot, texture)| {
                    format!(
                        "{}#{texture}",
                        sources.dictionaries.slots[*slot as usize].path
                    )
                })
                .collect::<Vec<_>>();
            eprintln!(
                "dictionary key=0x{:016X} hash=0x{hash:08X} hits={:?}",
                reference.key64, candidates
            );
        }
        match hits {
            [] => {
                self.usage.missing.fetch_add(1, Ordering::Relaxed);
                model::TextureResolution::Missing
            }
            [(slot, texture)] => {
                let store = match sources.open(*slot as usize, self.cancel) {
                    Ok(store) => store,
                    Err(error) => {
                        self.usage.failed.fetch_add(1, Ordering::Relaxed);
                        return model::TextureResolution::Failed(error);
                    }
                };
                match store.level(*texture, 0, 0, self.cancel) {
                    Ok(level) => {
                        let bytes = level.data.len() as u64;
                        let first = self
                            .usage
                            .unique
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .insert(reference.key64);
                        if first {
                            if let Err(error) = self.budget.reserve_texture(bytes) {
                                self.usage.limit_hit.store(true, Ordering::Relaxed);
                                self.usage
                                    .unique
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .remove(&reference.key64);
                                return model::TextureResolution::Failed(error);
                            }
                            self.usage.bytes.fetch_add(bytes, Ordering::Relaxed);
                        }
                        self.usage.resolved.fetch_add(1, Ordering::Relaxed);
                        model::TextureResolution::Resolved(model::ResolvedTexture {
                            level,
                            source: format!(
                                "{}#{texture}",
                                sources.dictionaries.slots[*slot as usize].path
                            ),
                        })
                    }
                    Err(error) => {
                        self.usage.failed.fetch_add(1, Ordering::Relaxed);
                        model::TextureResolution::Failed(error.to_string())
                    }
                }
            }
            candidates => {
                self.usage.ambiguous.fetch_add(1, Ordering::Relaxed);
                model::TextureResolution::Ambiguous(
                    candidates
                        .iter()
                        .map(|(slot, texture)| format!("{slot}#{texture}"))
                        .collect(),
                )
            }
        }
    }
}

impl TextureProvider for Stores<'_> {
    fn resolve(&self, reference: &model::TextureReference) -> model::TextureResolution {
        self.usage.lookups.fetch_add(1, Ordering::Relaxed);
        let tracing = std::env::var_os("LFORGE_TEXTURE_TRACE").is_some();
        let Some(stores) = &self.stores else {
            self.usage.missing.fetch_add(1, Ordering::Relaxed);
            return model::TextureResolution::Missing;
        };
        let store_hits = stores.find(reference.key64);
        if tracing && store_hits.is_empty() {
            let hash = reference
                .hash32
                .map_or_else(|| "none".to_string(), |hash| format!("0x{hash:08X}"));
            eprintln!(
                "store miss material={} parameter=0x{:08X} key=0x{:016X} hash={hash}",
                reference.material, reference.parameter, reference.key64
            );
        }
        match store_hits.as_slice() {
            [] => {
                // A referenced key can be a duplicate entry that the native
                // table maps to the stored descriptor key. The translation is
                // a declared relationship, so the stored key keeps the
                // authority the reference key had.
                if let Some(stored) = self
                    .sources
                    .as_ref()
                    .and_then(|sources| sources.duplicates.as_ref())
                    .and_then(|duplicates| duplicates.find(reference.key64))
                {
                    if tracing {
                        eprintln!(
                            "duplicate key=0x{:016X} -> stored=0x{stored:016X}",
                            reference.key64
                        );
                    }
                    match stores.find(stored).as_slice() {
                        [(store_index, texture_index)] => {
                            return self.resolve_stored(
                                stores,
                                *store_index,
                                *texture_index,
                                stored,
                            );
                        }
                        [] => {
                            log::warn!(
                                "duplicate table maps 0x{:016X} to 0x{stored:016X}, which no store indexes",
                                reference.key64
                            );
                        }
                        candidates => {
                            if let Some(resolved) =
                                self.resolve_identical(stores, candidates, stored)
                            {
                                return resolved;
                            }
                            self.usage.ambiguous.fetch_add(1, Ordering::Relaxed);
                            return model::TextureResolution::Ambiguous(
                                candidates
                                    .iter()
                                    .map(|(store, texture)| format!("{store}#{texture}"))
                                    .collect(),
                            );
                        }
                    }
                }
                self.resolve_dictionary(reference)
            }
            [(store_index, texture_index)] => {
                self.resolve_stored(stores, *store_index, *texture_index, reference.key64)
            }
            candidates => {
                if tracing {
                    let listed = candidates
                        .iter()
                        .map(|(store, texture)| {
                            let path = stores.path(*store).map_or_else(
                                || format!("{store}"),
                                |path| path.display().to_string(),
                            );
                            format!("{path}#{texture}")
                        })
                        .collect::<Vec<_>>();
                    eprintln!(
                        "store ambiguous material={} parameter=0x{:08X} key=0x{:016X} candidates={listed:?}",
                        reference.material, reference.parameter, reference.key64
                    );
                }
                if let Some(resolved) = self.resolve_identical(stores, candidates, reference.key64)
                {
                    return resolved;
                }
                self.usage.ambiguous.fetch_add(1, Ordering::Relaxed);
                model::TextureResolution::Ambiguous(
                    candidates
                        .iter()
                        .map(|(store, texture)| format!("{store}#{texture}"))
                        .collect(),
                )
            }
        }
    }
}

impl Stores<'_> {
    /// Decodes one descriptor and accounts for it. `effective_key` is the key
    /// whose payload the texture is, so two references that duplicate the same
    /// stored texture count its bytes once.
    fn resolve_stored(
        &self,
        stores: &StoreSet,
        store_index: usize,
        texture_index: u32,
        effective_key: u64,
    ) -> model::TextureResolution {
        let store = match stores.open(store_index) {
            Ok(store) => store,
            Err(error) => {
                self.usage.failed.fetch_add(1, Ordering::Relaxed);
                return model::TextureResolution::Failed(error.to_string());
            }
        };
        let Some(info) = store.textures().get(texture_index as usize) else {
            self.usage.failed.fetch_add(1, Ordering::Relaxed);
            return model::TextureResolution::Failed("texture descriptor disappeared".into());
        };
        match store.level(texture_index, 0, self.cancel) {
            Ok(level) => {
                let bytes = level.data.len() as u64;
                let first = self
                    .usage
                    .unique
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(effective_key);
                if first {
                    if let Err(error) = self.budget.reserve_texture(bytes) {
                        self.usage.limit_hit.store(true, Ordering::Relaxed);
                        self.usage
                            .unique
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .remove(&effective_key);
                        return model::TextureResolution::Failed(error);
                    }
                    self.usage.bytes.fetch_add(bytes, Ordering::Relaxed);
                }
                self.usage.resolved.fetch_add(1, Ordering::Relaxed);
                model::TextureResolution::Resolved(model::ResolvedTexture {
                    level,
                    source: info.dimensions().to_string(),
                })
            }
            Err(error) => {
                // The global key stays authoritative. A 32-bit dictionary hash
                // is a different namespace, so a failed global decode is not
                // retried through the dictionaries.
                self.usage.failed.fetch_add(1, Ordering::Relaxed);
                model::TextureResolution::Failed(error.to_string())
            }
        }
    }

    /// Resolves a key that several stores index when every candidate is the
    /// same texture. Equality is compared on the descriptor fields that change
    /// interpretation and on every decoded level the descriptor exposes, so a
    /// candidate with other dimensions, another format or another mip chain
    /// keeps the reference ambiguous even when its level 0 bytes agree.
    fn resolve_identical(
        &self,
        stores: &StoreSet,
        candidates: &[(usize, u32)],
        effective_key: u64,
    ) -> Option<model::TextureResolution> {
        let tracing = std::env::var_os("LFORGE_TEXTURE_TRACE").is_some();
        let mut descriptors = Vec::with_capacity(candidates.len());
        let mut opened = Vec::with_capacity(candidates.len());
        for (store_index, texture_index) in candidates {
            let store = stores.open(*store_index).ok()?;
            let info = store.textures().get(*texture_index as usize)?.clone();
            descriptors.push(info);
            opened.push(store);
        }
        let verdict = identity::compare(
            &descriptors,
            |candidate, level| {
                opened[candidate]
                    .level(candidates[candidate].1, level, self.cancel)
                    .map_err(|error| error.to_string())
            },
            self.cancel,
            self.budget.remaining(),
        );
        if tracing {
            let note = verdict
                .reason()
                .unwrap_or_else(|| "every candidate is the same texture".into());
            let first = &descriptors[0];
            eprintln!(
                "store identity key=0x{effective_key:016X} candidates={} levels={} format={} {}x{} verdict={verdict:?} {note}",
                candidates.len(),
                first.levels.len(),
                first.format.name,
                first.width,
                first.height
            );
        }
        match verdict {
            identity::Verdict::Identical => {
                let (store_index, texture_index) = candidates[0];
                Some(self.resolve_stored(stores, store_index, texture_index, effective_key))
            }
            identity::Verdict::Cancelled => Some(model::TextureResolution::Failed(
                "the load was cancelled during a texture comparison".into(),
            )),
            _ => None,
        }
    }
}

/// Loads one bounded scene from the installed game.
pub fn load(request: &WorldSceneRequest, cancel: &AtomicBool) -> Result<WorldScene, LoadError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(LoadError::Cancelled);
    }
    request.validate()?;

    let stores = match &request.texture_root {
        Some(root) => Some(
            StoreSet::scan(&root.join("data").join("ttdb"))
                .map_err(|error| LoadError::Archive(format!("cannot scan textures: {error}")))?,
        ),
        None => None,
    };
    let sources = match &request.texture_root {
        Some(root) => {
            TextureSources::scan(root, &request.executable, cancel).map_err(LoadError::Archive)?
        }
        None => None,
    };
    let budget = Arc::new(DecodeBudget::new(request.max_decoded_bytes));
    let usage = Arc::new(TextureUsage::default());
    if cancel.load(Ordering::Relaxed) {
        return Err(LoadError::Cancelled);
    }
    let provider = Stores {
        stores,
        sources,
        budget: budget.clone(),
        usage: usage.clone(),
        cancel,
    };
    let mut scene = load_inner(request, &provider, cancel, budget.clone())?;
    scene.textures = Some(usage.report());
    Ok(scene)
}

/// Loads one bounded scene with a caller-supplied texture provider.
///
/// Texture payloads resolved by a caller-supplied provider are outside this
/// crate's byte accounting; [`WorldScene::textures`] is `None` in that case.
pub fn load_with_provider(
    request: &WorldSceneRequest,
    provider: &dyn TextureProvider,
    cancel: &AtomicBool,
) -> Result<WorldScene, LoadError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(LoadError::Cancelled);
    }
    request.validate()?;
    let budget = Arc::new(DecodeBudget::new(request.max_decoded_bytes));
    load_inner(request, provider, cancel, budget)
}

fn load_inner(
    request: &WorldSceneRequest,
    provider: &dyn TextureProvider,
    cancel: &AtomicBool,
    budget: Arc<DecodeBudget>,
) -> Result<WorldScene, LoadError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(LoadError::Cancelled);
    }
    let reader = AssetReader::open(&request.archive_root, &request.executable, cancel)?;

    let mut reports = Vec::with_capacity(request.probes.len());
    let mut scene = Scene::default();
    let mut assets: HashMap<AssetCacheKey, Arc<DecodedAsset>> = HashMap::new();
    let mut payloads: HashMap<PayloadKey, Arc<Payload>> = HashMap::new();
    let mut contributed: HashSet<(String, u32)> = HashSet::new();
    let mut counts = SceneCounts::default();
    let mut diagnostics = Vec::new();
    let archive_root_identity = request
        .archive_root
        .canonicalize()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| request.archive_root.to_string_lossy().into_owned());
    let mut executable_identity: Option<String> = None;

    for scene_probe in &request.probes {
        if cancel.load(Ordering::Relaxed) {
            return Err(LoadError::Cancelled);
        }
        let report = run_probe_with_cancel(&scene_probe.request, cancel)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(LoadError::Cancelled);
        }
        if let Some(identity) = &executable_identity {
            if identity != &report.build.executable_sha256 {
                return Err(LoadError::InvalidRequest(
                    "probes resolved against different game executable builds".into(),
                ));
            }
        } else {
            executable_identity = Some(report.build.executable_sha256.clone());
        }
        let probe_build = format!("{}|{archive_root_identity}", report.build.executable_sha256);
        for placement in &report.placements {
            if !scene_probe.filter.includes(placement) {
                continue;
            }
            // Scopes can overlap, so a placement is contributed once. Its
            // identity is the map resource and the entity index inside it: two
            // coincident entities of one map are two placements.
            if !first_sighting(&mut contributed, placement) {
                counts.duplicate_placements = counts.duplicate_placements.saturating_add(1);
                continue;
            }
            counts.selected = counts.selected.saturating_add(1);
            if placement.map.path.display().contains("terrain") {
                counts.terrain_instances = counts.terrain_instances.saturating_add(1);
            }
            let result = append_placement(
                &reader,
                provider,
                cancel,
                &budget,
                &mut scene,
                &mut assets,
                &mut payloads,
                &mut counts,
                &mut diagnostics,
                placement,
                request.max_asset_bytes,
                request.scene_limits,
                &probe_build,
            );
            if let Err(error) = result {
                if cancel.load(Ordering::Relaxed) {
                    return Err(LoadError::Cancelled);
                }
                return Err(error);
            }
            if let Ok(PlacementOutcome::Skipped(reason)) = result {
                counts.skipped_asset = counts.skipped_asset.saturating_add(1);
                diagnostics.push(reason);
            }
        }
        reports.push(report);
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(LoadError::Cancelled);
    }
    if budget.limit_hit() {
        return Err(LoadError::Budget(
            "the decoded asset or texture budget was exhausted".into(),
        ));
    }
    if counts.placed == 0 {
        return Err(LoadError::Decode(
            "no resolved placement produced geometry".into(),
        ));
    }
    counts.unique_assets = assets.len();
    diagnostics.extend(
        scene
            .validate()
            .into_iter()
            .map(|diagnostic| diagnostic.reason),
    );
    scene.recompute_bounds();
    counts.scene_meshes = scene.meshes.len() as u64;
    counts.scene_vertices = scene.vertex_count() as u64;
    counts.scene_triangles = scene.triangle_count() as u64;
    counts.scene_indices = scene
        .meshes
        .iter()
        .flat_map(|mesh| &mesh.primitives)
        .map(|primitive| primitive.indices.len() as u64)
        .sum();
    counts.scene_materials = scene.materials.len() as u64;
    counts.scene_textures = scene.textures.len() as u64;
    let decoded_bytes = budget.used();
    let asset_bytes = budget.asset_used();
    let texture_bytes = decoded_bytes.saturating_sub(asset_bytes);
    let budget_report = BudgetReport {
        limit: request.max_decoded_bytes,
        asset_bytes,
        texture_bytes,
        decoded_bytes,
        cache_hits: counts.cache_hits,
        unique_payloads: counts.unique_payloads,
    };

    Ok(WorldScene {
        scene,
        reports,
        counts,
        budget: budget_report,
        textures: None,
        diagnostics,
    })
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct AssetCacheKey {
    build: String,
    identity: String,
    kind: &'static str,
    /// The dictionary member a placement selects. Two members of one
    /// dictionary differ only here, so they never share a decoded asset.
    member: Option<u32>,
    max_asset_bytes: u64,
}

impl AssetCacheKey {
    fn new(build: &str, asset: &lforge_world::AssetReference, max_asset_bytes: u64) -> Self {
        let resource = &asset.resource;
        Self {
            build: build.to_string(),
            identity: format!(
                "{}|row:{}|key32:{:?}|key64:{:?}|type:{:?}",
                resource.path.identity(),
                resource.row,
                resource.key32,
                resource.key64,
                resource.type_id
            ),
            kind: asset.kind.name(),
            member: asset.dictionary_member_key,
            max_asset_bytes,
        }
    }
}

/// One readable resource payload. Several placements can name the same
/// payload: every member of a drawable dictionary lives in one, and repeated
/// placements of one drawable resolve to one.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct PayloadKey {
    build: String,
    identity: String,
    max_asset_bytes: u64,
}

impl PayloadKey {
    fn new(build: &str, resource: &lforge_world::ResourceId, max_asset_bytes: u64) -> Self {
        Self {
            build: build.to_string(),
            identity: format!(
                "{}|row:{}|key32:{:?}|key64:{:?}|type:{:?}",
                resource.path.identity(),
                resource.row,
                resource.key32,
                resource.key64,
                resource.type_id
            ),
            max_asset_bytes,
        }
    }
}

/// A payload whose system and graphics boundary has been resolved once.
struct Payload {
    bytes: Vec<u8>,
    system_len: usize,
}

impl Payload {
    fn new(content: AssetContent) -> Result<Self, String> {
        let system_len = resource_system_len(&content.bytes, content.split.as_ref())?;
        Ok(Self {
            bytes: content.bytes,
            system_len,
        })
    }

    fn system(&self) -> &[u8] {
        &self.bytes[..self.system_len]
    }

    fn graphics(&self) -> &[u8] {
        &self.bytes[self.system_len..]
    }
}

/// Why a payload did not produce a scene.
enum DecodeFailure {
    /// The resource itself is not a decodable asset of the named kind.
    Asset(String),
    /// The dictionary is readable but does not yield the selected member.
    DictionaryMember(String),
}

fn decode_asset(
    asset: &lforge_world::AssetReference,
    payload: &Payload,
    provider: &dyn TextureProvider,
) -> Result<Scene, DecodeFailure> {
    let system = payload.system();
    let graphics = payload.graphics();
    match asset.kind {
        AssetKind::Fragment => model::decode_fragment(system, graphics, provider)
            .map(|decoded| decoded.scene)
            .map_err(|error| DecodeFailure::Asset(error.to_string())),
        AssetKind::Drawable => model::decode(system, graphics, provider)
            .map(|decoded| decoded.scene)
            .map_err(|error| DecodeFailure::Asset(error.to_string())),
        AssetKind::DrawableDictionary => {
            decode_dictionary_member(asset, system, graphics, provider)
        }
    }
}

/// Decodes the one dictionary member a dictionary placement names.
///
/// The member is selected by the key the dictionary's own key table stores,
/// which the archetype name supplies. Nothing here falls back to the first
/// member, a name resemblance or the dictionary as a whole: a key the table
/// does not resolve to exactly one drawable member is a reported failure.
fn decode_dictionary_member(
    asset: &lforge_world::AssetReference,
    system: &[u8],
    graphics: &[u8],
    provider: &dyn TextureProvider,
) -> Result<Scene, DecodeFailure> {
    let Some(key) = asset.dictionary_member_key else {
        return Err(DecodeFailure::DictionaryMember(
            "the archetype named no dictionary member key".into(),
        ));
    };
    let info = model::dictionary_info(system, graphics)
        .ok_or_else(|| DecodeFailure::Asset("the resource is not a drawable dictionary".into()))?;
    let member = model::select_member(&info, key).map_err(|error| {
        DecodeFailure::DictionaryMember(format!("member key 0x{key:08X}: {error}"))
    })?;
    model::decode_dictionary_member(system, graphics, member.index, provider)
        .map(|decoded| decoded.scene)
        .map_err(|error| {
            DecodeFailure::DictionaryMember(format!(
                "member key 0x{key:08X} (position {}, {}): {error}",
                member.index,
                member.name.as_deref().unwrap_or("unnamed")
            ))
        })
}

struct DecodedAsset {
    scene: Scene,
    vertices: u64,
    triangles: u64,
    indices: u64,
    materials: u64,
    textures: u64,
}

impl DecodedAsset {
    fn new(scene: Scene) -> Self {
        let vertices = scene.vertex_count() as u64;
        let triangles = scene.triangle_count() as u64;
        let indices = scene
            .meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
            .map(|primitive| primitive.indices.len() as u64)
            .sum();
        let materials = scene.materials.len() as u64;
        let textures = scene.textures.len() as u64;
        Self {
            scene,
            vertices,
            triangles,
            indices,
            materials,
            textures,
        }
    }
}

fn ensure_scene_limits(
    limits: SceneLimits,
    instances: usize,
    vertices: u64,
    triangles: u64,
    indices: u64,
    materials: u64,
    textures: u64,
) -> Result<(), LoadError> {
    if instances > limits.max_instances {
        return Err(LoadError::Budget(format!(
            "the scene would hold {instances} instances, over the {} instance limit",
            limits.max_instances
        )));
    }
    if vertices > limits.max_vertices {
        return Err(LoadError::Budget(format!(
            "the scene would hold {vertices} vertices, over the {} vertex limit",
            limits.max_vertices
        )));
    }
    if triangles > limits.max_triangles {
        return Err(LoadError::Budget(format!(
            "the scene would hold {triangles} triangles, over the {} triangle limit",
            limits.max_triangles
        )));
    }
    if indices > limits.max_indices {
        return Err(LoadError::Budget(format!(
            "the scene would hold {indices} indices, over the {} index limit",
            limits.max_indices
        )));
    }
    if materials > limits.max_materials as u64 {
        return Err(LoadError::Budget(format!(
            "the scene would hold {materials} materials, over the {} material limit",
            limits.max_materials
        )));
    }
    if textures > limits.max_textures as u64 {
        return Err(LoadError::Budget(format!(
            "the scene would hold {textures} textures, over the {} texture limit",
            limits.max_textures
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_placement(
    reader: &AssetReader,
    provider: &dyn TextureProvider,
    cancel: &AtomicBool,
    budget: &DecodeBudget,
    scene: &mut Scene,
    assets: &mut HashMap<AssetCacheKey, Arc<DecodedAsset>>,
    payloads: &mut HashMap<PayloadKey, Arc<Payload>>,
    counts: &mut SceneCounts,
    diagnostics: &mut Vec<String>,
    placement: &Placement,
    max_asset_bytes: u64,
    scene_limits: SceneLimits,
    build: &str,
) -> Result<PlacementOutcome, LoadError> {
    let Some(transform) = placement.transform.as_resolved() else {
        counts.skipped_unresolved = counts.skipped_unresolved.saturating_add(1);
        diagnostics.push(format!(
            "placement at {:?} has no valid transform: {}",
            placement.position,
            placement
                .transform
                .reason()
                .unwrap_or("the transform is not resolved")
        ));
        return Ok(PlacementOutcome::Reported);
    };
    let Some(asset) = placement.asset.as_resolved() else {
        counts.skipped_unresolved = counts.skipped_unresolved.saturating_add(1);
        diagnostics.push(format!(
            "placement at {:?} has no resolved asset: {}",
            placement.position,
            placement
                .asset
                .reason()
                .unwrap_or("the asset is not resolved")
        ));
        return Ok(PlacementOutcome::Reported);
    };

    let key = AssetCacheKey::new(build, asset, max_asset_bytes);
    let source = if let Some(source) = assets.get(&key) {
        counts.cache_hits = counts.cache_hits.saturating_add(1);
        Arc::clone(source)
    } else {
        // One resource payload can serve several placements: a drawable
        // dictionary holds every member in one payload, and neighbouring
        // placements often share a drawable. The payload is read and its bytes
        // are charged once; the member decode is charged only in scene counts.
        let payload_key = PayloadKey::new(build, &asset.resource, max_asset_bytes);
        let payload = match payloads.get(&payload_key) {
            Some(payload) => Arc::clone(payload),
            None => {
                let remaining = budget.remaining();
                if remaining == 0 {
                    return Err(LoadError::Budget(
                        "no aggregate decoded bytes remain for the next asset".into(),
                    ));
                }
                let content =
                    match reader.read_asset(&asset.resource, max_asset_bytes, remaining, cancel) {
                        Ok(content) => content,
                        Err(AssetProblem::Asset(reason)) => {
                            return Ok(PlacementOutcome::Skipped(format!(
                                "{}: {reason}",
                                asset.resource.path.display()
                            )));
                        }
                        Err(AssetProblem::Fatal(error)) => return Err(error),
                    };
                budget
                    .reserve_asset(content.decoded_bytes)
                    .map_err(LoadError::Budget)?;
                counts.unique_payloads = counts.unique_payloads.saturating_add(1);
                let payload = match Payload::new(content) {
                    Ok(payload) => Arc::new(payload),
                    Err(reason) => {
                        return Ok(PlacementOutcome::Skipped(format!(
                            "{}: {reason}",
                            asset.resource.path.display()
                        )));
                    }
                };
                // A dictionary serves several members from one payload, so it
                // is kept for the rest of the load. A drawable or fragment is
                // one asset, and an asset-cache hit covers a repeat placement.
                if asset.kind == AssetKind::DrawableDictionary {
                    payloads.insert(payload_key, Arc::clone(&payload));
                }
                payload
            }
        };
        let decoded = match decode_asset(asset, &payload, provider) {
            Ok(decoded) => decoded,
            // One unreadable or unsupported asset must not hide the rest of
            // the area. The placement is reported instead.
            Err(DecodeFailure::Asset(error)) => {
                return Ok(PlacementOutcome::Skipped(format!(
                    "{}: {error}",
                    asset.resource.path.display()
                )));
            }
            // The dictionary is readable but does not yield the member the
            // archetype names. The message names the key, never a substitute.
            Err(DecodeFailure::DictionaryMember(error)) => {
                counts.skipped_dictionary = counts.skipped_dictionary.saturating_add(1);
                diagnostics.push(format!("{}: {error}", asset.resource.path.display()));
                return Ok(PlacementOutcome::Reported);
            }
        };
        let source = Arc::new(DecodedAsset::new(decoded));
        assets.insert(key, Arc::clone(&source));
        source
    };

    let instances = counts
        .placed
        .checked_add(1)
        .ok_or_else(|| LoadError::Budget("the scene instance count overflowed".into()))?;
    let vertices = counts
        .scene_vertices
        .checked_add(source.vertices)
        .ok_or_else(|| LoadError::Budget("the scene vertex count overflowed".into()))?;
    let triangles = counts
        .scene_triangles
        .checked_add(source.triangles)
        .ok_or_else(|| LoadError::Budget("the scene triangle count overflowed".into()))?;
    let indices = counts
        .scene_indices
        .checked_add(source.indices)
        .ok_or_else(|| LoadError::Budget("the scene index count overflowed".into()))?;
    let materials = counts
        .scene_materials
        .checked_add(source.materials)
        .ok_or_else(|| LoadError::Budget("the scene material count overflowed".into()))?;
    let textures = counts
        .scene_textures
        .checked_add(source.textures)
        .ok_or_else(|| LoadError::Budget("the scene texture count overflowed".into()))?;
    ensure_scene_limits(
        scene_limits,
        instances,
        vertices,
        triangles,
        indices,
        materials,
        textures,
    )?;

    append_scene(scene, &source.scene, transform.matrix());
    counts.placed = instances;
    counts.scene_vertices = vertices;
    counts.scene_triangles = triangles;
    counts.scene_indices = indices;
    counts.scene_materials = materials;
    counts.scene_textures = textures;
    Ok(PlacementOutcome::Placed)
}

/// Whether this placement has not been contributed yet.
///
/// Two scopes can decode the same map, and then they offer the same entities.
/// Position, archetype and appearance are shared by genuinely distinct
/// entities, so identity is the native placement: the map resource it belongs
/// to and its index inside that map.
fn first_sighting(seen: &mut HashSet<(String, u32)>, placement: &Placement) -> bool {
    seen.insert((placement.map.path.identity(), placement.index))
}

fn append_scene(target: &mut Scene, source: &Scene, transform: glam::Mat4) {
    let texture_base = target.textures.len();
    target.textures.extend(source.textures.iter().cloned());
    let material_base = target.materials.len();
    for material in &source.materials {
        let mut material = material.clone();
        material.diffuse = material.diffuse.map(|index| index + texture_base);
        material.dirt_diffuse = material.dirt_diffuse.map(|index| index + texture_base);
        material.normal = material.normal.map(|index| index + texture_base);
        material.specular = material.specular.map(|index| index + texture_base);
        for binding in &mut material.bindings {
            binding.texture += texture_base;
        }
        target.materials.push(material);
    }
    for mesh in &source.meshes {
        let mut mesh = mesh.clone();
        mesh.transform = transform * mesh.transform;
        for primitive in &mut mesh.primitives {
            primitive.material += material_base;
        }
        target.meshes.push(mesh);
    }
    target
        .diagnostics
        .extend(source.diagnostics.iter().cloned());
}

/// The system segment length of a resource payload.
///
/// A resource row declares its boundary in the page map, and that answer wins.
/// The content heuristic in [`model::split_resource`] is the fallback for a
/// payload whose row carries no chunk table.
fn resource_system_len(
    bytes: &[u8],
    declared: Option<&access::PageSplit>,
) -> Result<usize, String> {
    let system_len = match declared {
        Some(split) => split.system_len,
        None => {
            model::split_resource(bytes)
                .ok_or_else(|| "resource has no split payload".to_string())?
                .system_len as u64
        }
    };
    let payload_len = bytes.len() as u64;
    if system_len > payload_len {
        return Err(format!(
            "the system segment is {system_len} bytes, longer than the {payload_len}-byte payload"
        ));
    }
    Ok(system_len as usize)
}

/// Why one placement could not contribute to the scene.
enum AssetProblem {
    /// The asset itself is missing, unreadable or over the per-asset limit.
    /// Other placements can still be placed.
    Asset(String),
    /// The request as a whole cannot continue.
    Fatal(LoadError),
}

/// Classifies a declared-split problem by whose fault it is.
///
/// A malformed page map belongs to the row, so the placement is reported and
/// the rest of the area still loads. An unreadable chunk table belongs to the
/// archive's metadata, which no row can work around.
fn split_problem(problem: access::SplitProblem, display: &str) -> AssetProblem {
    match problem {
        access::SplitProblem::Row(reason) => AssetProblem::Asset(format!("{display}: {reason}")),
        access::SplitProblem::Metadata(reason) => AssetProblem::Fatal(LoadError::Archive(reason)),
    }
}

/// Classifies a read that reached a byte limit.
///
/// The per-asset cap is a property of the asset, so the placement is reported.
/// The aggregate budget is a property of the request: when it is the smaller
/// bound the remaining area cannot be decoded either, so the load stops.
fn limit_problem(
    display: &str,
    max_bytes: u64,
    max_asset_bytes: u64,
    detail: &str,
) -> AssetProblem {
    if max_bytes < max_asset_bytes {
        AssetProblem::Fatal(LoadError::Budget(format!("{display}: {detail}")))
    } else {
        AssetProblem::Asset(format!("{display}: {detail}"))
    }
}

/// What one placement contributed.
enum PlacementOutcome {
    Placed,
    /// The placement was skipped for a reason that names the asset.
    Skipped(String),
    /// The placement was skipped and its counter was already updated.
    Reported,
}

struct AssetReader {
    root: Archive,
    tables: NameTables,
    executable: ExecutableContext,
}

impl AssetReader {
    fn open(root: &Path, executable: &Path, cancel: &AtomicBool) -> Result<Self, LoadError> {
        let tables = access::load_name_tables(root, &[]).map_err(LoadError::Archive)?;
        let context = ExecutableContext::open(executable)
            .map_err(|error| LoadError::Archive(error.to_string()))?;
        let name = root
            .file_name()
            .ok_or_else(|| LoadError::Archive("archive root has no file name".into()))?
            .to_string_lossy()
            .into_owned();
        let options = AccessOptions {
            executable: Some(&context),
            executable_error: None,
            cancel,
        };
        let archive =
            Archive::open_file(root, ResourcePath::root(name), &options).map_err(|error| {
                if cancel.load(Ordering::Relaxed) {
                    LoadError::Cancelled
                } else {
                    LoadError::Archive(error.to_string())
                }
            })?;
        Ok(Self {
            root: archive,
            tables,
            executable: context,
        })
    }

    fn read_asset(
        &self,
        resource: &lforge_world::ResourceId,
        max_asset_bytes: u64,
        remaining_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<AssetContent, AssetProblem> {
        let components = resource.path.components();
        if components.is_empty() {
            return Err(AssetProblem::Asset("resource path is empty".into()));
        }
        let max_bytes = max_asset_bytes.min(remaining_bytes);
        if max_bytes == 0 {
            return Err(AssetProblem::Fatal(LoadError::Budget(
                "no aggregate decoded bytes remain for the next asset".into(),
            )));
        }
        let options = AccessOptions {
            executable: Some(&self.executable),
            executable_error: None,
            cancel,
        };
        let mut current: Option<Archive> = None;
        for component in &components[..components.len() - 1] {
            if cancel.load(Ordering::Relaxed) {
                return Err(AssetProblem::Fatal(LoadError::Cancelled));
            }
            let archive = current.as_ref().unwrap_or(&self.root);
            let entry = archive
                .entries(&self.tables)
                .into_iter()
                .find(|entry| access::matches_component(entry, component, None))
                .ok_or_else(|| {
                    AssetProblem::Asset(format!(
                        "archive component not found: {}",
                        resource.path.archive_display()
                    ))
                })?;
            let (child, _) = archive
                .open_child(&entry, NestedLimits::default(), &options)
                .map_err(|error| {
                    if cancel.load(Ordering::Relaxed) {
                        AssetProblem::Fatal(LoadError::Cancelled)
                    } else {
                        AssetProblem::Asset(format!("{}: {error}", entry.display()))
                    }
                })?;
            current = Some(child);
        }

        let archive = current.as_ref().unwrap_or(&self.root);
        let final_component = components.last().expect("non-empty components");
        let entry = archive
            .entries(&self.tables)
            .into_iter()
            .find(|entry| access::matches_component(entry, final_component, None))
            .ok_or_else(|| {
                AssetProblem::Asset(format!("asset not found: {}", resource.path.display()))
            })?;
        if let Some(declared) = entry.logical_size
            && declared > max_bytes
        {
            let detail = format!(
                "declares {declared} bytes, over the {max_bytes} byte {}",
                if max_bytes < max_asset_bytes {
                    "aggregate budget left"
                } else {
                    "asset limit"
                }
            );
            return Err(limit_problem(
                &resource.path.display().to_string(),
                max_bytes,
                max_asset_bytes,
                &detail,
            ));
        }
        let mut bytes = Vec::new();
        let written = archive
            .write_entry(&entry, &mut bytes, max_bytes, cancel)
            .map_err(|error| {
                if cancel.load(Ordering::Relaxed) {
                    AssetProblem::Fatal(LoadError::Cancelled)
                } else if error.contains("output limit") {
                    limit_problem(
                        &resource.path.display().to_string(),
                        max_bytes,
                        max_asset_bytes,
                        &format!("exceeds the {max_bytes} byte limit"),
                    )
                } else {
                    AssetProblem::Asset(format!("{}: {error}", entry.display()))
                }
            })?;
        // A paged resource declares its own system/graphics boundary. A
        // payload whose row carries no chunk table reports `None`, and the
        // decoder then infers the boundary from the content.
        let split = match archive.resource_page_split(&entry, &bytes) {
            Ok(split) => split,
            Err(problem) => {
                return Err(split_problem(problem, &resource.path.display().to_string()));
            }
        };
        Ok(AssetContent {
            bytes,
            decoded_bytes: written.bytes,
            split,
        })
    }
}

/// One placement's decoded asset payload and the split its row declares.
struct AssetContent {
    bytes: Vec<u8>,
    decoded_bytes: u64,
    split: Option<access::PageSplit>,
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use glam::Mat4;
    use lforge_scene::{
        Material, Mesh, Primitive, Texture, TextureBinding, TextureFormat, TextureSemantic, Vertex,
    };
    use lforge_world::{
        AssetReference, MapTier, Placement, ProbeRequest, Resolution, UnresolvedReason,
        probe::HierarchyStatus,
    };

    use super::*;

    fn placement(name: Option<&str>, position: [f32; 3]) -> Placement {
        Placement {
            map: lforge_world::ResourceId {
                path: ResourcePath::root("levels.rpf"),
                row: 0,
                key32: None,
                key64: None,
                type_id: None,
            },
            cell: String::new(),
            tier: MapTier::Hd,
            index: 0,
            position,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            archetype_hash32: 0,
            archetype_hash64: None,
            archetype_name: match name {
                Some(name) => Resolution::Resolved(name.to_string()),
                None => Resolution::Unresolved(UnresolvedReason::NameUnresolved),
            },
            archetype: Resolution::Unresolved(UnresolvedReason::NoArchetype),
            asset: Resolution::Unresolved(UnresolvedReason::NoAsset),
            transform: Resolution::Unresolved(UnresolvedReason::InvalidTransform),
            hierarchy: HierarchyStatus::Absolute,
        }
    }

    #[test]
    fn empty_filter_includes_every_placement() {
        assert!(SceneFilter::default().includes(&placement(None, [1.0, 2.0, 3.0])));
    }

    #[test]
    fn filter_matches_name_or_position() {
        let filter = SceneFilter {
            archetype_names: vec!["chair".into()],
            positions: vec![[10.0, 20.0, 3.0]],
            ..SceneFilter::default()
        };
        assert!(filter.includes(&placement(Some("chair"), [0.0; 3])));
        assert!(filter.includes(&placement(None, [10.0, 20.0, 3.0])));
        assert!(!filter.includes(&placement(Some("table"), [0.0; 3])));
    }

    #[test]
    fn filter_selects_hd_terrain_without_naming_tiles() {
        let mut terrain = placement(None, [0.0; 3]);
        terrain.map.path = ResourcePath::root("levels.rpf!levels/terrain.rpf");
        terrain.tier = MapTier::Hd;
        let filter = SceneFilter {
            tiers: vec![MapTier::Hd],
            terrain: Some(true),
            ..SceneFilter::default()
        };
        assert!(filter.includes(&terrain));
        let mut lod = terrain.clone();
        lod.tier = MapTier::Lod;
        assert!(!filter.includes(&lod));
        let mut prop = placement(None, [0.0; 3]);
        prop.tier = MapTier::Hd;
        assert!(!filter.includes(&prop));
        let no_terrain = SceneFilter {
            terrain: Some(false),
            ..SceneFilter::default()
        };
        assert!(no_terrain.includes(&prop));
        assert!(!no_terrain.includes(&terrain));
    }

    #[test]
    fn a_pre_cancelled_request_does_not_validate_or_open_archives() {
        let request = WorldSceneRequest {
            probes: Vec::new(),
            archive_root: PathBuf::from("missing.rpf"),
            executable: PathBuf::from("missing.exe"),
            max_asset_bytes: 1,
            max_decoded_bytes: 1,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        };
        let error = load(&request, &AtomicBool::new(true))
            .err()
            .expect("a cancelled request must fail");
        assert!(matches!(error, LoadError::Cancelled));
    }

    #[test]
    fn request_rejects_zero_aggregate_and_scene_limits() {
        let mut request = WorldSceneRequest {
            probes: vec![SceneProbe {
                request: ProbeRequest {
                    archive: PathBuf::from("missing.rpf"),
                    at: [0.0; 3],
                    radius: 1.0,
                    executable: None,
                    limits: DiscoveryLimits::default(),
                    content: lforge_world::ContentSelection::Streamed,
                },
                filter: SceneFilter::default(),
            }],
            archive_root: PathBuf::from("missing.rpf"),
            executable: PathBuf::from("missing.exe"),
            max_asset_bytes: 1,
            max_decoded_bytes: 1,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        };
        request.max_decoded_bytes = 0;
        assert!(matches!(
            request.validate(),
            Err(LoadError::InvalidRequest(_))
        ));
        request.max_decoded_bytes = 1;
        request.scene_limits.max_textures = 0;
        assert!(matches!(
            request.validate(),
            Err(LoadError::InvalidRequest(_))
        ));
    }

    #[test]
    fn request_rejects_probe_scopes_outside_the_archive_root() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let other = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("README.md");
        let probe = |archive: PathBuf| SceneProbe {
            request: ProbeRequest {
                archive,
                at: [0.0; 3],
                radius: 1.0,
                executable: None,
                limits: DiscoveryLimits::default(),
                content: lforge_world::ContentSelection::Streamed,
            },
            filter: SceneFilter::default(),
        };
        let mut request = WorldSceneRequest {
            probes: vec![probe(PathBuf::from(format!("{}!nested", root.display())))],
            archive_root: root,
            executable: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
            max_asset_bytes: 1,
            max_decoded_bytes: 1,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        };
        request
            .validate()
            .expect("a nested probe under the root is valid");
        request.probes[0].request.archive = PathBuf::from(format!("{}!nested", other.display()));
        assert!(matches!(
            request.validate(),
            Err(LoadError::InvalidRequest(_))
        ));
    }

    #[test]
    fn request_without_probes_is_rejected() {
        let request = WorldSceneRequest {
            probes: Vec::new(),
            archive_root: PathBuf::from("missing.rpf"),
            executable: PathBuf::from("missing.exe"),
            max_asset_bytes: 1,
            max_decoded_bytes: 1,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        };
        let error = load(&request, &AtomicBool::new(false))
            .err()
            .expect("request must fail");
        assert!(matches!(error, LoadError::InvalidRequest(_)));
    }

    #[test]
    fn aggregate_budget_charges_assets_and_textures_and_reports_exhaustion() {
        let budget = DecodeBudget::new(10);
        assert_eq!(budget.remaining(), 10);
        budget.reserve_asset(6).expect("six asset bytes");
        budget.reserve_texture(4).expect("four texture bytes");
        assert_eq!(budget.used(), 10);
        assert_eq!(budget.asset_used(), 6);
        assert_eq!(budget.remaining(), 0);
        assert!(budget.reserve_asset(1).is_err());
        assert!(budget.limit_hit());
    }

    #[test]
    fn aggregate_budget_rejects_overflow() {
        let budget = DecodeBudget::new(u64::MAX);
        budget.reserve_asset(1).expect("one asset byte");
        assert!(budget.reserve_texture(u64::MAX).is_err());
        assert!(budget.limit_hit());
    }

    #[test]
    fn scene_limits_accept_the_boundary_and_reject_expansion() {
        let limits = SceneLimits {
            max_instances: 2,
            max_vertices: 10,
            max_triangles: 10,
            max_indices: 30,
            max_materials: 2,
            max_textures: 2,
        };
        assert!(ensure_scene_limits(limits, 2, 10, 10, 30, 2, 2).is_ok());
        let error = ensure_scene_limits(limits, 3, 10, 10, 30, 2, 2)
            .expect_err("instance limit must reject");
        assert!(matches!(error, LoadError::Budget(_)));
        let error =
            ensure_scene_limits(limits, 2, 11, 10, 30, 2, 2).expect_err("vertex limit must reject");
        assert!(matches!(error, LoadError::Budget(_)));
    }

    #[test]
    fn cache_identity_includes_build_resource_and_kind() {
        let resource = lforge_world::ResourceId {
            path: ResourcePath::root("levels.rpf"),
            row: 7,
            key32: Some(3),
            key64: Some(4),
            type_id: Some(2),
        };
        let asset = AssetReference {
            kind: lforge_world::AssetKind::Drawable,
            hash64: 4,
            resource: resource.clone(),
            name: None,
            dictionary_member_key: None,
        };
        let key = AssetCacheKey::new("build-a", &asset, 1024);
        assert_eq!(key, AssetCacheKey::new("build-a", &asset, 1024));
        assert_ne!(key, AssetCacheKey::new("build-b", &asset, 1024));
        let mut other = asset.clone();
        other.kind = lforge_world::AssetKind::Fragment;
        assert_ne!(key, AssetCacheKey::new("build-a", &other, 1024));
        let mut other = asset.clone();
        other.resource.row = 8;
        assert_ne!(key, AssetCacheKey::new("build-a", &other, 1024));
    }

    fn vertex(position: [f32; 3]) -> Vertex {
        Vertex {
            position,
            normal: [0.0, 0.0, 1.0],
            tangent: None,
            uv0: [0.0, 0.0],
            uv1: None,
            color: [1.0; 4],
        }
    }

    fn texture(name: &str) -> Texture {
        Texture {
            name: name.to_string(),
            width: 1,
            height: 1,
            format: TextureFormat::Rgba8Unorm,
            source_mip_levels: 1,
            data: vec![0; 4],
            source: String::new(),
        }
    }

    #[test]
    fn transform_and_material_texture_remapping_preserve_authored_sidedness() {
        let mut target = Scene::default();
        target.textures.push(texture("target"));
        target.materials.push(Material {
            diffuse: Some(0),
            double_sided: false,
            ..Material::default()
        });
        let mut source = Scene::default();
        source.textures.push(texture("source"));
        source.materials.push(Material {
            diffuse: Some(0),
            dirt_diffuse: Some(0),
            normal: Some(0),
            specular: Some(0),
            double_sided: false,
            bindings: vec![TextureBinding {
                parameter: 1,
                texture: 0,
                semantic: TextureSemantic::Diffuse,
            }],
            ..Material::default()
        });
        source.meshes.push(Mesh {
            name: "source".into(),
            primitives: vec![Primitive {
                material: 0,
                vertices: vec![vertex([0.0, 0.0, 0.0]), vertex([1.0, 0.0, 0.0])],
                indices: vec![0, 1, 0],
            }],
            transform: Mat4::from_translation(glam::Vec3::new(1.0, 2.0, 3.0)),
        });
        let transform = Mat4::from_scale_rotation_translation(
            glam::Vec3::new(2.0, 3.0, 4.0),
            glam::Quat::from_rotation_z(0.5),
            glam::Vec3::new(4.0, 5.0, 6.0),
        );
        append_scene(&mut target, &source, transform);
        assert_eq!(target.meshes.len(), 1);
        assert_eq!(target.textures.len(), 2);
        assert_eq!(target.materials[1].diffuse, Some(1));
        assert_eq!(target.materials[1].dirt_diffuse, Some(1));
        assert_eq!(target.materials[1].normal, Some(1));
        assert_eq!(target.materials[1].specular, Some(1));
        assert_eq!(target.materials[1].bindings[0].texture, 1);
        assert!(!target.materials[1].double_sided);
        assert_eq!(target.meshes[0].primitives[0].material, 1);
        assert_eq!(
            target.meshes[0].transform,
            transform * source.meshes[0].transform
        );
    }

    fn one_page_split(system_len: u64) -> access::PageSplit {
        access::PageSplit {
            system_len,
            graphics_len: 0x100,
            system_pages: 1,
            graphics_pages: 1,
        }
    }

    #[test]
    fn a_declared_page_split_is_used_when_the_content_has_no_marker() {
        // A drawable whose graphics segment carries no mesh-blob marker cannot
        // be split by the content heuristic. Its page map still declares the
        // boundary, so the declared answer is used.
        let bytes = vec![0u8; 0x400];
        assert!(model::split_resource(&bytes).is_none());
        assert_eq!(
            resource_system_len(&bytes, Some(&one_page_split(0x180))),
            Ok(0x180)
        );
        assert!(resource_system_len(&bytes, None).is_err());
    }

    #[test]
    fn a_declared_split_longer_than_the_payload_is_refused() {
        let bytes = vec![0u8; 0x100];
        let problem = resource_system_len(&bytes, Some(&one_page_split(0x180)))
            .expect_err("a split past the payload is invalid");
        assert!(problem.contains("longer than"), "{problem}");
    }

    fn reference(kind: AssetKind, member: Option<u32>) -> AssetReference {
        AssetReference {
            kind,
            hash64: 0x1234,
            resource: lforge_world::ResourceId {
                path: ResourcePath::root("levels.rpf"),
                row: 0,
                key32: None,
                key64: Some(0x1234),
                type_id: Some(kind.expected_type()),
            },
            name: None,
            dictionary_member_key: member,
        }
    }

    fn payload(bytes: Vec<u8>) -> Payload {
        Payload::new(AssetContent {
            bytes,
            decoded_bytes: 0,
            split: Some(one_page_split(0x180)),
        })
        .expect("the payload splits")
    }

    #[test]
    fn an_unsupported_payload_reports_a_decode_error_rather_than_a_split_error() {
        // Zeroed bytes have a declared split but no drawable root. The failure
        // names the parse, so a caller can skip this placement and keep the
        // rest of the area.
        let problem = decode_asset(
            &reference(AssetKind::Drawable, None),
            &payload(vec![0u8; 0x400]),
            &NoTex,
        )
        .expect_err("zeroed bytes hold no drawable");
        match problem {
            DecodeFailure::Asset(reason) => {
                assert!(!reason.contains("no split payload"), "{reason}")
            }
            DecodeFailure::DictionaryMember(reason) => {
                panic!("a drawable is not a dictionary member: {reason}")
            }
        }
    }

    #[test]
    fn a_dictionary_placement_without_a_member_key_is_reported() {
        let problem = decode_asset(
            &reference(AssetKind::DrawableDictionary, None),
            &payload(vec![0u8; 0x400]),
            &NoTex,
        )
        .expect_err("a dictionary placement needs a key");
        match problem {
            DecodeFailure::DictionaryMember(reason) => {
                assert!(reason.contains("member key"), "{reason}")
            }
            DecodeFailure::Asset(reason) => panic!("the key is the problem: {reason}"),
        }
    }

    #[test]
    fn a_dictionary_payload_that_is_not_a_dictionary_is_an_asset_problem() {
        let problem = decode_asset(
            &reference(AssetKind::DrawableDictionary, Some(0x1234_5678)),
            &payload(vec![0u8; 0x400]),
            &NoTex,
        )
        .expect_err("zeroed bytes hold no dictionary");
        match problem {
            DecodeFailure::Asset(reason) => {
                assert!(reason.contains("drawable dictionary"), "{reason}")
            }
            DecodeFailure::DictionaryMember(reason) => {
                panic!("the payload is unreadable, not a missing member: {reason}")
            }
        }
    }

    #[test]
    fn a_payload_split_longer_than_the_payload_is_refused_before_decoding() {
        let problem = match Payload::new(AssetContent {
            bytes: vec![0u8; 0x100],
            decoded_bytes: 0,
            split: Some(one_page_split(0x180)),
        }) {
            Ok(_) => panic!("the declared split is longer than the payload"),
            Err(problem) => problem,
        };
        assert!(problem.contains("longer than"), "{problem}");
    }

    #[test]
    fn two_members_of_one_dictionary_do_not_share_a_decoded_asset() {
        let dictionary = reference(AssetKind::DrawableDictionary, Some(0x89F3_67D1));
        let sibling = reference(AssetKind::DrawableDictionary, Some(0xA825_B289));
        let plain = reference(AssetKind::Drawable, None);
        let key = |asset: &AssetReference| AssetCacheKey::new("build", asset, 1024);
        assert_ne!(key(&dictionary), key(&sibling));
        assert_ne!(key(&dictionary), key(&plain));
        assert_eq!(key(&dictionary), key(&dictionary));
        // One payload serves both members.
        let payload_key = |asset: &AssetReference| PayloadKey::new("build", &asset.resource, 1024);
        assert_eq!(payload_key(&dictionary), payload_key(&sibling));
    }

    #[test]
    fn an_overlapping_scope_contributes_no_placement_twice() {
        let mut seen = HashSet::new();
        let first = placement(Some("chair"), [1.0, 2.0, 3.0]);
        let mut second = first.clone();
        second.position = [1.0, 2.0, 3.0];
        assert!(first_sighting(&mut seen, &first));
        // The same map and entity index is the same native placement, even
        // when a second scope offers it again.
        assert!(!first_sighting(&mut seen, &second));
        // Another entity of the same map is a different placement, and so is
        // the same index of another map.
        let mut other_index = first.clone();
        other_index.index = 1;
        assert!(first_sighting(&mut seen, &other_index));
        let mut other_map = first.clone();
        other_map.map.path = other_map
            .map
            .path
            .clone()
            .push(lforge_core::resource::EntryId::new(
                None,
                Some(73),
                Some("b".into()),
            ));
        assert!(first_sighting(&mut seen, &other_map));
    }

    #[test]
    fn a_malformed_page_map_is_reported_as_an_asset_problem() {
        let problem = split_problem(
            access::SplitProblem::Row("bad page map".into()),
            "asset.zdr",
        );
        match problem {
            AssetProblem::Asset(reason) => {
                assert!(reason.starts_with("asset.zdr: "), "{reason}");
                assert!(reason.contains("bad page map"), "{reason}");
            }
            AssetProblem::Fatal(error) => panic!("a row fault must not stop the area: {error}"),
        }
    }

    #[test]
    fn unreadable_row_metadata_stops_the_load() {
        let problem = split_problem(access::SplitProblem::Metadata("toc".into()), "asset.zdr");
        assert!(matches!(
            problem,
            AssetProblem::Fatal(LoadError::Archive(_))
        ));
    }

    #[test]
    fn the_per_asset_cap_is_reported_but_the_aggregate_budget_stops_the_load() {
        let asset = limit_problem("asset.zdr", 1_024, 1_024, "exceeds the limit");
        assert!(matches!(asset, AssetProblem::Asset(_)));
        let aggregate = limit_problem("asset.zdr", 1_024, 4_096, "exceeds the limit");
        assert!(matches!(
            aggregate,
            AssetProblem::Fatal(LoadError::Budget(_))
        ));
    }

    struct NoTex;

    impl TextureProvider for NoTex {
        fn resolve(&self, _reference: &model::TextureReference) -> model::TextureResolution {
            model::TextureResolution::Missing
        }
    }

    /// The standalone viewer's default café request: the placement scope with
    /// no archetype filter plus the terrain probe, at the radius the
    /// interactive viewer uses.
    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_unfiltered_cafe_area_places_every_supported_resource() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; unfiltered cafe fixture skipped");
            return;
        };
        let request = unfiltered_cafe_request(&root);
        // Before the declared page split was preferred, the area failed at
        // levels.rpf!...sb1_merged.rpf!0x0432653945C36229.zdr, whose graphics
        // segment carries no mesh-blob marker. The resource declares a
        // 7,728-byte system page and a 2,336-byte graphics page.
        let loaded = load(&request, &AtomicBool::new(false)).expect("unfiltered cafe area");
        assert_eq!(loaded.counts.selected, 143);
        // The area used to skip one dictionary-backed placement. It now selects
        // that placement's member in `sb_01_water_slod_children.zdd`.
        assert_eq!(loaded.counts.placed, 143);
        assert_eq!(loaded.counts.skipped_dictionary, 0);
        assert_eq!(loaded.counts.skipped_asset, 0, "{:?}", loaded.diagnostics);
        assert!(loaded.counts.scene_materials > 0);
    }

    /// The standalone viewer's default café selection with no archetype filter.
    fn unfiltered_cafe_request(root: &Path) -> WorldSceneRequest {
        let executable = root.join("game_scarlett_master.exe");
        let scope =
            |nested: &str| PathBuf::from(format!("{}!{nested}", root.join("levels.rpf").display()));
        let limits = DiscoveryLimits {
            max_depth: 8,
            max_archives: 4_096,
            max_maps: 2_048,
            max_decoded_bytes: 2 * 1024 * 1024 * 1024,
            max_support_decoded_bytes: 1024 * 1024 * 1024,
        };
        let probe = |archive: PathBuf, radius: f32, terrain: Option<bool>| SceneProbe {
            request: ProbeRequest {
                archive,
                at: [1890.0, 1160.0, 4.8],
                radius,
                executable: Some(executable.clone()),
                limits,
                content: lforge_world::ContentSelection::Streamed,
            },
            filter: SceneFilter {
                tiers: match terrain {
                    Some(true) => vec![MapTier::Hd],
                    _ => Vec::new(),
                },
                terrain,
                ..SceneFilter::default()
            },
        };
        WorldSceneRequest {
            probes: vec![
                probe(
                    scope("levels/americas/map/environment/island_01/city/sb1/sb1_metadata.rpf"),
                    40.0,
                    None,
                ),
                probe(
                    scope(
                        "levels/americas/map/terrain/n01_e01_n04_e04/n01_e01_n04_e04_metadata.rpf",
                    ),
                    80.0,
                    Some(true),
                ),
            ],
            archive_root: root.join("levels.rpf"),
            executable,
            max_asset_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 1024 * 1024 * 1024,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        }
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn a_one_byte_aggregate_budget_stops_the_area_load() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; aggregate budget fixture skipped");
            return;
        };
        let mut request = unfiltered_cafe_request(&root);
        request.max_decoded_bytes = 1;
        let error = match load(&request, &AtomicBool::new(false)) {
            Ok(_) => panic!("a one-byte budget must stop the load"),
            Err(error) => error,
        };
        assert!(matches!(error, LoadError::Budget(_)), "{error}");
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn a_running_area_load_stops_when_the_caller_cancels() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; cancellation fixture skipped");
            return;
        };
        let request = unfiltered_cafe_request(&root);
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&cancel);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(4));
            trigger.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let result = load(&request, &cancel);
        handle.join().expect("the cancel thread joins");
        match result {
            Err(LoadError::Cancelled) => {}
            Err(error) => panic!("expected a cancellation, got {error}"),
            Ok(_) => panic!("expected a cancellation, the area loaded"),
        }
        eprintln!("cancelled after {:?}", started.elapsed());
    }

    fn cafe_request(root: &Path) -> WorldSceneRequest {
        let scope =
            |nested: &str| PathBuf::from(format!("{}!{nested}", root.join("levels.rpf").display()));
        WorldSceneRequest {
            probes: vec![
                SceneProbe {
                    request: ProbeRequest {
                        archive: scope(
                            "levels/americas/map/environment/island_01/city/sb1/sb1_metadata.rpf",
                        ),
                        at: [1890.0, 1160.0, 4.8],
                        radius: 40.0,
                        executable: Some(root.join("game_scarlett_master.exe")),
                        limits: DiscoveryLimits {
                            max_depth: 8,
                            max_archives: 4096,
                            max_maps: 128,
                            max_decoded_bytes: 2 * 1024 * 1024 * 1024,
                            max_support_decoded_bytes: 1024 * 1024 * 1024,
                        },
                        content: lforge_world::ContentSelection::Streamed,
                    },
                    filter: SceneFilter {
                        archetype_names: vec![
                            "prop_am_chair_wicker_02c".into(),
                            "prop_am_table_05b".into(),
                        ],
                        positions: Vec::new(),
                        ..SceneFilter::default()
                    },
                },
                SceneProbe {
                    request: ProbeRequest {
                        archive: scope(
                            "levels/americas/map/terrain/n01_e01_n04_e04/n01_e01_n04_e04_metadata.rpf",
                        ),
                        at: [1890.0, 1160.0, 4.8],
                        radius: 80.0,
                        executable: Some(root.join("game_scarlett_master.exe")),
                        limits: DiscoveryLimits {
                            max_depth: 8,
                            max_archives: 4096,
                            max_maps: 128,
                            max_decoded_bytes: 2 * 1024 * 1024 * 1024,
                            max_support_decoded_bytes: 1024 * 1024 * 1024,
                        },
                        content: lforge_world::ContentSelection::Streamed,
                    },
                    filter: SceneFilter {
                        archetype_names: Vec::new(),
                        positions: vec![
                            [1888.0, 1120.0, 3.625],
                            [1952.0, 1120.0, 5.375],
                            [1888.0, 1184.0, 3.8125],
                            [1952.0, 1184.0, 4.1875],
                        ],
                        ..SceneFilter::default()
                    },
                },
            ],
            archive_root: root.join("levels.rpf"),
            executable: root.join("game_scarlett_master.exe"),
            max_asset_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 1024 * 1024 * 1024,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        }
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_recovered_cafe_fixture_matches_the_original_geometry() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; runtime cafe fixture skipped");
            return;
        };
        let request = cafe_request(&root);
        let loaded = load(&request, &AtomicBool::new(false)).expect("native fixture");
        let chairs = loaded.reports[0]
            .placements
            .iter()
            .filter(|placement| {
                matches!(
                    &placement.archetype_name,
                    Resolution::Resolved(name) if name == "prop_am_chair_wicker_02c"
                )
            })
            .count();
        let tables = loaded.reports[0]
            .placements
            .iter()
            .filter(|placement| {
                matches!(
                    &placement.archetype_name,
                    Resolution::Resolved(name) if name == "prop_am_table_05b"
                )
            })
            .count();
        for expected in [
            [1888.0, 1120.0, 3.625],
            [1952.0, 1120.0, 5.375],
            [1888.0, 1184.0, 3.8125],
            [1952.0, 1184.0, 4.1875],
        ] {
            assert!(
                loaded.reports[1]
                    .placements
                    .iter()
                    .any(|placement| placement.position[0..3]
                        .iter()
                        .zip(expected)
                        .all(|(actual, expected)| (actual - expected).abs() < 1e-3)),
                "missing terrain tile at {expected:?}"
            );
        }
        assert_eq!(chairs, 36);
        assert_eq!(tables, 18);
        assert_eq!(loaded.counts.selected, 58);
        assert_eq!(loaded.counts.placed, 58);
        assert_eq!(loaded.counts.unique_assets, 6);
        assert_eq!(loaded.counts.cache_hits, 52);
        assert_eq!(loaded.counts.terrain_instances, 4);
        assert_eq!(loaded.counts.scene_meshes, 94);
        assert_eq!(loaded.counts.scene_vertices, 291_197);
        assert_eq!(loaded.counts.scene_triangles, 328_096);
        assert_eq!(loaded.counts.scene_materials, 330);
        assert_eq!(loaded.counts.scene_textures, 58);
        assert_eq!(loaded.budget.asset_bytes, loaded.budget.decoded_bytes);
        assert!(loaded.diagnostics.is_empty());
    }

    #[test]
    #[ignore = "requires GTA6_ROOT, the sampled build and the texture archives"]
    fn the_cafe_texture_fixture_resolves_external_dictionaries() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; runtime cafe texture fixture skipped");
            return;
        };
        let mut request = cafe_request(&root);
        request.texture_root = Some(root.clone());
        let loaded = load(&request, &AtomicBool::new(false)).expect("native texture fixture");
        assert_eq!(loaded.counts.selected, 58);
        assert_eq!(loaded.counts.placed, 58);
        assert_eq!(loaded.counts.unique_assets, 6);
        assert_eq!(loaded.counts.terrain_instances, 4);
        assert_eq!(loaded.counts.scene_meshes, 94);
        assert_eq!(loaded.counts.scene_vertices, 291_197);
        assert_eq!(loaded.counts.scene_triangles, 328_096);
        assert_eq!(loaded.counts.scene_materials, 330);
        // Every reference resolves: six referenced keys belong to the native
        // duplicate table, which maps each to the stored descriptor that holds
        // the texture. The count is the resolved textures plus the 334
        // embedded ones, so it rises by eight over the pre-duplicate baseline.
        assert_eq!(loaded.counts.scene_textures, 1250);
        let textures = loaded.textures.expect("texture accounting");
        eprintln!("texture report: {textures:?}");
        assert_eq!(textures.lookups, 916);
        assert_eq!(textures.resolved, 916);
        assert_eq!(textures.unique, 432);
        assert_eq!(textures.missing, 0);
        assert_eq!(textures.failed, 0);
        assert_eq!(textures.ambiguous, 0);
        assert_eq!(textures.bytes, 241_385_552);
        assert!(!textures.limit_hit);
        // The duplicate table also supplies two diffuse references that used to
        // be missing, so two materials that drew the checker now sample a
        // texture. The eight that remain all use shader 0x360E396B, whose
        // sixteen texture parameters are named by no table in the install.
        // Five of those slots are sRGB, so the format marks colour data without
        // saying which slot is the albedo, and no slot is bound to a parameter
        // this build names.
        let no_diffuse = loaded
            .scene
            .materials
            .iter()
            .filter(|material| material.diffuse.is_none())
            .count();
        let dirt = loaded
            .scene
            .materials
            .iter()
            .filter(|material| material.dirt_diffuse.is_some())
            .count();
        let checker = loaded
            .scene
            .materials
            .iter()
            .filter(|material| material.diffuse.is_none() && material.dirt_diffuse.is_none())
            .count();
        assert_eq!(no_diffuse, 101);
        assert_eq!(dirt, 93);
        assert_eq!(checker, 8);
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_lowlands_fixture_places_every_dictionary_member() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; runtime lowlands fixture skipped");
            return;
        };
        let archive = PathBuf::from(format!(
            "{}!levels/americas/map/environment/island_01/lo_lowlands/lo_spl/lo_spl_metadata.rpf",
            root.join("levels.rpf").display()
        ));
        let request = WorldSceneRequest {
            probes: vec![SceneProbe {
                request: ProbeRequest {
                    archive,
                    at: [-1631.57, 3979.15, 37.97],
                    radius: 200.0,
                    executable: Some(root.join("game_scarlett_master.exe")),
                    limits: DiscoveryLimits {
                        max_depth: 8,
                        max_archives: 4096,
                        max_maps: 2048,
                        max_decoded_bytes: 2 * 1024 * 1024 * 1024,
                        max_support_decoded_bytes: 1024 * 1024 * 1024,
                    },
                    content: lforge_world::ContentSelection::Streamed,
                },
                filter: SceneFilter::default(),
            }],
            archive_root: root.join("levels.rpf"),
            executable: root.join("game_scarlett_master.exe"),
            max_asset_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 4 * 1024 * 1024 * 1024,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        };
        let loaded = load(&request, &AtomicBool::new(false)).expect("native lowlands fixture");

        // Every placement in this area is now placed. The area used to skip
        // twelve dictionary-backed placements; each one selects one member of
        // its dictionary, and the eight dictionaries that serve them add
        // 108,040 vertices and 70,269 triangles over the pre-dictionary
        // baseline of 1,401,281 and 1,241,932.
        assert_eq!(loaded.counts.selected, 119);
        assert_eq!(loaded.counts.placed, 119);
        assert_eq!(loaded.counts.skipped_dictionary, 0);
        assert_eq!(loaded.counts.skipped_asset, 0);
        assert_eq!(loaded.counts.unique_assets, 81);
        assert_eq!(loaded.counts.unique_payloads, 77);
        assert_eq!(loaded.counts.cache_hits, 38);
        assert_eq!(loaded.counts.scene_vertices, 1_509_321);
        assert_eq!(loaded.counts.scene_triangles, 1_312_201);
        assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
        // The twelve anchors carry a member key, and the keys are the
        // archetype names: two placements of one dictionary select different
        // members, so the keys cannot be interchangeable.
        let keys: Vec<u32> = loaded.reports[0]
            .placements
            .iter()
            .filter_map(|placement| placement.asset.as_resolved())
            .filter(|asset| asset.kind == AssetKind::DrawableDictionary)
            .filter_map(|asset| asset.dictionary_member_key)
            .collect();
        assert_eq!(keys.len(), 12);
        let unique: std::collections::BTreeSet<u32> = keys.iter().copied().collect();
        assert_eq!(unique.len(), 12, "{keys:08X?}");
    }

    /// The same lowlands selection with texture resolution enabled. It is a
    /// separate fixture from the geometry one above, which keeps textures off.
    #[test]
    #[ignore = "requires GTA6_ROOT and the texture archives"]
    fn the_textured_lowlands_fixture_reports_its_texture_coverage() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; textured lowlands fixture skipped");
            return;
        };
        let archive = PathBuf::from(format!(
            "{}!levels/americas/map/environment/island_01/lo_lowlands/lo_spl/lo_spl_metadata.rpf",
            root.join("levels.rpf").display()
        ));
        let request = WorldSceneRequest {
            probes: vec![SceneProbe {
                request: ProbeRequest {
                    archive,
                    at: [-1631.57, 3979.15, 37.97],
                    radius: 200.0,
                    executable: Some(root.join("game_scarlett_master.exe")),
                    limits: DiscoveryLimits {
                        max_depth: 8,
                        max_archives: 4096,
                        max_maps: 2048,
                        max_decoded_bytes: 2 * 1024 * 1024 * 1024,
                        max_support_decoded_bytes: 1024 * 1024 * 1024,
                    },
                    content: lforge_world::ContentSelection::Streamed,
                },
                filter: SceneFilter::default(),
            }],
            archive_root: root.join("levels.rpf"),
            executable: root.join("game_scarlett_master.exe"),
            max_asset_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 4 * 1024 * 1024 * 1024,
            texture_root: Some(root.clone()),
            scene_limits: SceneLimits::default(),
        };
        let loaded = load(&request, &AtomicBool::new(false)).expect("textured lowlands fixture");
        let textures = loaded.textures.expect("texture accounting");
        eprintln!("textured lowlands report: {textures:?}");
        assert_eq!(loaded.counts.skipped_asset, 0, "{:?}", loaded.diagnostics);
        // The twelve dictionary members that now load carry their own
        // materials, so the fixture covers 135 more references than the
        // pre-dictionary baseline of 1,156 lookups, 725 unique textures and
        // 290,940,848 bytes. Every reference still resolves.
        assert_eq!(textures.lookups, 1291);
        // Six keys are indexed by both a maps store and the terrain store with
        // the same suffix. Their level-0 payloads are byte-identical, so the
        // stores hold one texture and the reference resolves instead of
        // staying ambiguous.
        assert_eq!(textures.resolved, 1291);
        assert_eq!(textures.unique, 820);
        assert_eq!(textures.missing, 0);
        assert_eq!(textures.failed, 0);
        assert_eq!(textures.ambiguous, 0);
        assert_eq!(textures.bytes, 294_771_568);
        assert!(!textures.limit_hit);
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_complete_cafe_scope_includes_maps_that_reach_beyond_the_area() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; complete cafe scope fixture skipped");
            return;
        };
        let mut request = unfiltered_cafe_request(&root);
        request.probes.truncate(1);
        request.probes[0].request.limits.max_maps = 6_144;
        let loaded = load(&request, &AtomicBool::new(false)).expect("complete cafe scope");
        let composition = &loaded.reports[0].composition;
        eprintln!(
            "scope: {} maps in scope, {} decoded, {} selected placements, {} placed",
            composition.maps_in_scope,
            composition.maps_decoded,
            loaded.counts.selected,
            loaded.counts.placed
        );
        // The scope holds 3,132 placement maps behind 3,351 archive rows, so
        // the 2,048-map baseline of the older fixture truncated the scope
        // rather than covering it: the complete scope contributes 174
        // placements where the truncated one contributed 143.
        assert_eq!(composition.maps_in_scope, 3_132);
        assert_eq!(composition.maps_decoded, 3_132);
        assert_eq!(loaded.counts.selected, 174);
        assert_eq!(loaded.counts.placed, 174);
        assert!(loaded.counts.skipped_dictionary == 0);
        assert!(loaded.counts.skipped_asset == 0, "{:?}", loaded.diagnostics);

        // Selection is by entity position, so a map contributes even when its
        // own bounds reach far beyond the requested area.
        let bounds: HashMap<String, lforge_world::Bounds> = loaded.reports[0]
            .maps
            .iter()
            .map(|map| (map.resource.path.identity(), map.bounds))
            .collect();
        let centre = request.probes[0].request.at;
        let radius = request.probes[0].request.radius;
        let mut from_wide_maps = 0;
        let mut widest = 0.0f32;
        for placement in &loaded.reports[0].placements {
            let Some(map) = bounds.get(&placement.map.path.identity()) else {
                continue;
            };
            let reach = (0..3)
                .map(|axis| {
                    (map.min[axis] - centre[axis])
                        .abs()
                        .max((map.max[axis] - centre[axis]).abs())
                })
                .fold(0.0f32, f32::max);
            if reach > radius * 2.0 {
                from_wide_maps += 1;
                widest = widest.max(reach);
            }
        }
        eprintln!(
            "placements from maps reaching over twice the radius: {from_wide_maps}, widest reach {widest}"
        );
        assert!(from_wide_maps > 0, "every contributing map fitted the area");
    }

    #[test]
    fn request_with_missing_archive_root_is_rejected() {
        let request = WorldSceneRequest {
            probes: vec![SceneProbe {
                request: ProbeRequest {
                    archive: PathBuf::from("missing.rpf"),
                    at: [0.0; 3],
                    radius: 1.0,
                    executable: None,
                    limits: DiscoveryLimits::default(),
                    content: lforge_world::ContentSelection::Streamed,
                },
                filter: SceneFilter::default(),
            }],
            archive_root: PathBuf::from("missing.rpf"),
            executable: PathBuf::from("missing.exe"),
            max_asset_bytes: 1,
            max_decoded_bytes: 1,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        };
        let error = load(&request, &AtomicBool::new(false))
            .err()
            .expect("request must fail");
        assert!(matches!(error, LoadError::InvalidRequest(_)));
    }

    /// A built-up area that straddles the boundary between two terrain cell
    /// groups. The groups hold their own tiles, so the area is coherent only
    /// when both scopes are loaded.
    fn boundary_area_request(root: &Path) -> WorldSceneRequest {
        let scope =
            |nested: &str| PathBuf::from(format!("{}!{nested}", root.join("levels.rpf").display()));
        let executable = root.join("game_scarlett_master.exe");
        let limits = DiscoveryLimits {
            max_depth: 8,
            max_archives: 4_096,
            max_maps: 6_144,
            max_decoded_bytes: 2 * 1024 * 1024 * 1024,
            max_support_decoded_bytes: 1024 * 1024 * 1024,
        };
        let terrain = |nested: &str| SceneProbe {
            request: ProbeRequest {
                archive: scope(nested),
                at: [2040.0, 1160.0, 4.8],
                radius: 200.0,
                executable: Some(executable.clone()),
                limits,
                content: lforge_world::ContentSelection::Streamed,
            },
            filter: SceneFilter {
                tiers: vec![MapTier::Hd],
                terrain: Some(true),
                ..SceneFilter::default()
            },
        };
        WorldSceneRequest {
            probes: vec![
                terrain("levels/americas/map/terrain/n01_e01_n04_e04/n01_e01_n04_e04_metadata.rpf"),
                terrain("levels/americas/map/terrain/n01_e05_n04_e08/n01_e05_n04_e08_metadata.rpf"),
            ],
            archive_root: root.join("levels.rpf"),
            executable,
            max_asset_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 1024 * 1024 * 1024,
            texture_root: None,
            scene_limits: SceneLimits::default(),
        }
    }

    /// The world-space box of one mesh: its vertices under the mesh transform.
    fn world_box(mesh: &lforge_scene::Mesh) -> ([f32; 3], [f32; 3]) {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for primitive in &mesh.primitives {
            for vertex in &primitive.vertices {
                let point = mesh
                    .transform
                    .transform_point3(glam::Vec3::from_array(vertex.position));
                for axis in 0..3 {
                    min[axis] = min[axis].min(point[axis]);
                    max[axis] = max[axis].max(point[axis]);
                }
            }
        }
        (min, max)
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_two_terrain_scopes_of_a_boundary_area_meet_at_the_shared_edge() {
        let Some(root) = std::env::var_os("GTA6_ROOT").map(PathBuf::from) else {
            eprintln!("GTA6_ROOT is not set; boundary terrain fixture skipped");
            return;
        };
        let request = boundary_area_request(&root);
        let loaded = load(&request, &AtomicBool::new(false)).expect("native boundary area");
        // Both scopes contribute, and neither scope's tiles were taken twice.
        assert_eq!(loaded.reports.len(), 2);
        for report in &loaded.reports {
            assert_eq!(report.status, lforge_world::ProbeStatus::Complete);
            assert!(
                report.placements.iter().any(|placement| {
                    placement.tier == MapTier::Hd && placement.position[0] != 0.0
                }),
                "a terrain scope contributed no tile"
            );
        }
        assert_eq!(loaded.counts.duplicate_placements, 0);
        assert_eq!(loaded.counts.placed, loaded.counts.selected);
        let positions: Vec<[f32; 3]> = loaded
            .reports
            .iter()
            .flat_map(|report| &report.placements)
            .filter(|placement| placement.tier == MapTier::Hd)
            .map(|placement| placement.position)
            .collect();
        eprintln!("boundary tiles: {} {positions:?}", positions.len());
        let mut boxes: Vec<([f32; 3], [f32; 3])> = Vec::new();
        for mesh in &loaded.scene.meshes {
            let (min, max) = world_box(mesh);
            if min[0].is_finite() {
                boxes.push((min, max));
            }
        }
        let left = boxes
            .iter()
            .filter(|(_, max)| max[0] <= 2048.0 + 1e-3)
            .map(|(_, max)| max[0])
            .fold(f32::NEG_INFINITY, f32::max);
        let right = boxes
            .iter()
            .filter(|(min, _)| min[0] >= 2048.0 - 1e-3)
            .map(|(min, _)| min[0])
            .fold(f32::INFINITY, f32::min);
        eprintln!("boundary seam: left edge {left} right edge {right}");
        assert!(
            left.is_finite() && right.is_finite(),
            "one side has no geometry"
        );
        assert!(
            (right - left).abs() < 0.5,
            "the shared edge does not meet: {left} then {right}"
        );
    }
}
