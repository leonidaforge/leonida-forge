//! Runtime assembly of a bounded world scene from game archives.
//!
//! This crate deliberately holds no persistent state. Every scene is decoded
//! from the installed game while the caller is running, and every map, asset
//! and texture it produces is released with the returned value. The scene is
//! bounded by the caller's [`ProbeRequest`] limits and by a single decoded
//! asset budget.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lforge_core::access::{
    self, AccessOptions, Archive, ExecutableContext, NameTables, NestedLimits,
};
use lforge_core::resource::ResourcePath;
use lforge_model::{self as model, TextureProvider};
use lforge_scene::Scene;
use lforge_texture::StoreSet;
use lforge_world::{AssetKind, Placement, ProbeError, ProbeReport, run_probe_with_cancel};
pub use lforge_world::{DiscoveryLimits, ProbeRequest};

/// How the runtime chooses placements from the resolver report.
///
/// An empty filter includes every resolved placement. When either list is
/// non-empty, a placement is included when its archetype name is listed or its
/// position matches one of the listed coordinates. This lets a caller assemble
/// a small, explicit scene without changing the resolver's support scope.
#[derive(Clone, Debug, Default)]
pub struct SceneFilter {
    pub archetype_names: Vec<String>,
    pub positions: Vec<[f32; 3]>,
}

impl SceneFilter {
    fn includes(&self, placement: &Placement) -> bool {
        if self.archetype_names.is_empty() && self.positions.is_empty() {
            return true;
        }
        if let Some(name) = placement.archetype_name.as_resolved()
            && self.archetype_names.iter().any(|wanted| wanted == name)
        {
            return true;
        }
        self.positions.iter().any(|wanted| {
            (placement.position[0] - wanted[0]).abs() < 1e-3
                && (placement.position[1] - wanted[1]).abs() < 1e-3
                && (placement.position[2] - wanted[2]).abs() < 1e-3
        })
    }
}

/// One probe and the placements it contributes to the scene.
#[derive(Clone, Debug)]
pub struct SceneProbe {
    pub request: ProbeRequest,
    pub filter: SceneFilter,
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
    /// Maximum bytes for one decoded asset.
    pub max_asset_bytes: u64,
    /// Optional game root whose `data/ttdb` holds texture stores; `None` uses
    /// neutral material colours.
    pub texture_root: Option<PathBuf>,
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
                "the decoded asset budget must be positive".into(),
            ));
        }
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
        Ok(())
    }
}

/// The assembled scene plus the evidence needed to explain it.
pub struct WorldScene {
    pub scene: Scene,
    pub reports: Vec<ProbeReport>,
    pub counts: SceneCounts,
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneCounts {
    pub selected: usize,
    pub placed: usize,
    pub skipped_unresolved: usize,
    pub skipped_dictionary: usize,
    pub unique_assets: usize,
    pub terrain_instances: usize,
}

/// Why a runtime scene could not be assembled.
#[derive(Debug)]
pub enum LoadError {
    InvalidRequest(String),
    Probe(ProbeError),
    Archive(String),
    Decode(String),
    Cancelled,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(reason) => f.write_str(reason),
            Self::Probe(error) => write!(f, "resolver failed: {error}"),
            Self::Archive(reason) => write!(f, "asset archive error: {reason}"),
            Self::Decode(reason) => write!(f, "asset decode error: {reason}"),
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

struct Stores(Option<StoreSet>);

impl TextureProvider for Stores {
    fn resolve(&self, reference: &model::TextureReference) -> model::TextureResolution {
        let Some(stores) = &self.0 else {
            return model::TextureResolution::Missing;
        };
        match stores.find(reference.key64).as_slice() {
            [] => model::TextureResolution::Missing,
            [(store_index, texture_index)] => {
                let store = match stores.open(*store_index) {
                    Ok(store) => store,
                    Err(error) => return model::TextureResolution::Failed(error.to_string()),
                };
                let Some(info) = store.textures().get(*texture_index as usize) else {
                    return model::TextureResolution::Failed(
                        "texture descriptor disappeared".into(),
                    );
                };
                match store.level(*texture_index, 0, &AtomicBool::new(false)) {
                    Ok(level) => model::TextureResolution::Resolved(model::ResolvedTexture {
                        level,
                        source: info.dimensions().to_string(),
                    }),
                    Err(error) => model::TextureResolution::Failed(error.to_string()),
                }
            }
            candidates => model::TextureResolution::Ambiguous(
                candidates
                    .iter()
                    .map(|(store, texture)| format!("{store}#{texture}"))
                    .collect(),
            ),
        }
    }
}

/// Loads one bounded scene from the installed game.
pub fn load(request: &WorldSceneRequest, cancel: &AtomicBool) -> Result<WorldScene, LoadError> {
    request.validate()?;

    let stores = match &request.texture_root {
        Some(root) => Some(
            StoreSet::scan(&root.join("data").join("ttdb"))
                .map_err(|error| LoadError::Archive(format!("cannot scan textures: {error}")))?,
        ),
        None => None,
    };
    let provider = Stores(stores);
    load_with_provider(request, &provider, cancel)
}

/// Loads one bounded scene with a caller-supplied texture provider.
pub fn load_with_provider(
    request: &WorldSceneRequest,
    provider: &dyn TextureProvider,
    cancel: &AtomicBool,
) -> Result<WorldScene, LoadError> {
    request.validate()?;
    let reader = AssetReader::open(&request.archive_root, &request.executable, cancel)?;

    let mut reports = Vec::with_capacity(request.probes.len());
    let mut scene = Scene::default();
    let mut cache: HashMap<String, Arc<Scene>> = HashMap::new();
    let mut counts = SceneCounts::default();
    let mut diagnostics = Vec::new();

    for scene_probe in &request.probes {
        if cancel.load(Ordering::Relaxed) {
            return Err(LoadError::Cancelled);
        }
        let report = run_probe_with_cancel(&scene_probe.request, cancel)?;
        for placement in &report.placements {
            if !scene_probe.filter.includes(placement) {
                continue;
            }
            counts.selected += 1;
            if placement.map.path.display().contains("terrain") {
                counts.terrain_instances += 1;
            }
            append_placement(
                &reader,
                provider,
                cancel,
                &mut scene,
                &mut cache,
                &mut counts,
                &mut diagnostics,
                placement,
                request.max_asset_bytes,
            )?;
        }
        reports.push(report);
    }

    if counts.placed == 0 {
        return Err(LoadError::Decode(
            "no resolved placement produced geometry".into(),
        ));
    }
    counts.unique_assets = cache.len();
    diagnostics.extend(
        scene
            .validate()
            .into_iter()
            .map(|diagnostic| diagnostic.reason),
    );
    scene.recompute_bounds();

    Ok(WorldScene {
        scene,
        reports,
        counts,
        diagnostics,
    })
}

#[allow(clippy::too_many_arguments)]
fn append_placement(
    reader: &AssetReader,
    provider: &dyn TextureProvider,
    cancel: &AtomicBool,
    scene: &mut Scene,
    cache: &mut HashMap<String, Arc<Scene>>,
    counts: &mut SceneCounts,
    diagnostics: &mut Vec<String>,
    placement: &Placement,
    max_asset_bytes: u64,
) -> Result<(), LoadError> {
    let Some(transform) = placement.transform.as_resolved() else {
        counts.skipped_unresolved += 1;
        diagnostics.push(format!(
            "placement at {:?} has no valid transform: {}",
            placement.position,
            placement
                .transform
                .reason()
                .unwrap_or("the transform is not resolved")
        ));
        return Ok(());
    };
    let Some(asset) = placement.asset.as_resolved() else {
        counts.skipped_unresolved += 1;
        diagnostics.push(format!(
            "placement at {:?} has no resolved asset: {}",
            placement.position,
            placement
                .asset
                .reason()
                .unwrap_or("the asset is not resolved")
        ));
        return Ok(());
    };
    if asset.kind == AssetKind::DrawableDictionary {
        counts.skipped_dictionary += 1;
        diagnostics.push(format!(
            "drawable dictionary {} is resolved but not decoded at runtime",
            asset.resource.path.display()
        ));
        return Ok(());
    }

    let key = asset.resource.identity();
    let source = if let Some(source) = cache.get(&key) {
        Arc::clone(source)
    } else {
        let bytes = reader.read_asset(&asset.resource, max_asset_bytes, cancel)?;
        let decoded = decode_asset(asset.kind, &bytes, provider).map_err(|error| {
            LoadError::Decode(format!("{}: {error}", asset.resource.path.display()))
        })?;
        let source = Arc::new(decoded);
        cache.insert(key, Arc::clone(&source));
        source
    };

    append_scene(scene, &source, transform.matrix());
    counts.placed += 1;
    Ok(())
}

fn append_scene(target: &mut Scene, source: &Scene, transform: glam::Mat4) {
    let texture_base = target.textures.len();
    target.textures.extend(source.textures.iter().cloned());
    let material_base = target.materials.len();
    for material in &source.materials {
        let mut material = material.clone();
        material.diffuse = material.diffuse.map(|index| index + texture_base);
        material.normal = material.normal.map(|index| index + texture_base);
        material.specular = material.specular.map(|index| index + texture_base);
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

fn decode_asset(
    kind: AssetKind,
    bytes: &[u8],
    provider: &dyn TextureProvider,
) -> Result<Scene, String> {
    let split =
        model::split_resource(bytes).ok_or_else(|| "resource has no split payload".to_string())?;
    let system = &bytes[..split.system_len];
    let graphics = &bytes[split.system_len..];
    match kind {
        AssetKind::Fragment => model::decode_fragment(system, graphics, provider)
            .map(|decoded| decoded.scene)
            .map_err(|error| error.to_string()),
        AssetKind::Drawable => model::decode(system, graphics, provider)
            .map(|decoded| decoded.scene)
            .map_err(|error| error.to_string()),
        AssetKind::DrawableDictionary => {
            Err("drawable dictionaries need an explicit member selection".into())
        }
    }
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
        max_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, LoadError> {
        let components = resource.path.components();
        if components.is_empty() {
            return Err(LoadError::Archive("resource path is empty".into()));
        }
        let options = AccessOptions {
            executable: Some(&self.executable),
            executable_error: None,
            cancel,
        };
        let mut current: Option<Archive> = None;
        for component in &components[..components.len() - 1] {
            if cancel.load(Ordering::Relaxed) {
                return Err(LoadError::Cancelled);
            }
            let archive = current.as_ref().unwrap_or(&self.root);
            let entry = archive
                .entries(&self.tables)
                .into_iter()
                .find(|entry| access::matches_component(entry, component, None))
                .ok_or_else(|| {
                    LoadError::Archive(format!(
                        "archive component not found: {}",
                        resource.path.archive_display()
                    ))
                })?;
            let (child, _) = archive
                .open_child(&entry, NestedLimits::default(), &options)
                .map_err(|error| {
                    if cancel.load(Ordering::Relaxed) {
                        LoadError::Cancelled
                    } else {
                        LoadError::Archive(error.to_string())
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
                LoadError::Archive(format!("asset not found: {}", resource.path.display()))
            })?;
        let mut bytes = Vec::new();
        archive
            .write_entry(&entry, &mut bytes, max_bytes, cancel)
            .map_err(|error| {
                if cancel.load(Ordering::Relaxed) {
                    LoadError::Cancelled
                } else {
                    LoadError::Archive(error)
                }
            })?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use lforge_world::{
        MapTier, Placement, ProbeRequest, Resolution, UnresolvedReason, probe::HierarchyStatus,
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
        };
        assert!(filter.includes(&placement(Some("chair"), [0.0; 3])));
        assert!(filter.includes(&placement(None, [10.0, 20.0, 3.0])));
        assert!(!filter.includes(&placement(Some("table"), [0.0; 3])));
    }

    #[test]
    fn request_without_probes_is_rejected() {
        let request = WorldSceneRequest {
            probes: Vec::new(),
            archive_root: PathBuf::from("missing.rpf"),
            executable: PathBuf::from("missing.exe"),
            max_asset_bytes: 1,
            texture_root: None,
        };
        let error = load(&request, &AtomicBool::new(false))
            .err()
            .expect("request must fail");
        assert!(matches!(error, LoadError::InvalidRequest(_)));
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
                },
                filter: SceneFilter::default(),
            }],
            archive_root: PathBuf::from("missing.rpf"),
            executable: PathBuf::from("missing.exe"),
            max_asset_bytes: 1,
            texture_root: None,
        };
        let error = load(&request, &AtomicBool::new(false))
            .err()
            .expect("request must fail");
        assert!(matches!(error, LoadError::InvalidRequest(_)));
    }
}
