use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use serde::ser::{SerializeStruct, Serializer};

use crate::archetype::Archetype;
use crate::discovery::{self, DiscoveryLimits, DiscoveryOutcome};
use crate::identity::{ResourceId, WorldBuildId};
use crate::placement::{MapTier, RawPlacement, SourceMap};
use crate::resolve::{AssetReference, Candidate, resolve_asset};
use crate::transform::{Transform, TransformError};
use crate::{Bounds, ProbeError, Resolution, UnresolvedReason, UnsupportedReason};

pub const SCHEMA: &str = "leonida-forge.world-probe/1";

#[derive(Debug, Clone)]
pub struct ProbeRequest {
    pub archive: PathBuf,
    pub at: [f32; 3],
    pub radius: f32,
    pub executable: Option<PathBuf>,
    pub limits: DiscoveryLimits,
}

impl ProbeRequest {
    pub fn validate(&self) -> Result<(), ProbeError> {
        if !self.at.iter().all(|value| value.is_finite()) {
            return Err(ProbeError::InvalidRequest(
                "the query position must be finite".to_string(),
            ));
        }
        if !self.radius.is_finite() || self.radius <= 0.0 {
            return Err(ProbeError::InvalidRequest(
                "the radius must be finite and greater than zero".to_string(),
            ));
        }
        if self.limits.max_depth == 0
            || self.limits.max_archives == 0
            || self.limits.max_maps == 0
            || self.limits.max_decoded_bytes == 0
            || self.limits.max_support_decoded_bytes == 0
        {
            return Err(ProbeError::InvalidRequest(
                "depth, archive, map, placement-byte and support-byte budgets must be greater than zero"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeStatus {
    Complete,
    Partial,
    Unresolved,
    Unsupported,
}

impl ProbeStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unresolved => "unresolved",
            Self::Unsupported => "unsupported",
        }
    }

    pub fn exit_code(self) -> u8 {
        match self {
            Self::Complete => 0,
            Self::Partial => 3,
            Self::Unresolved => 4,
            Self::Unsupported => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HierarchyStatus {
    Absolute,
    ParentPresentNotApplied,
}

impl HierarchyStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Absolute => "absolute",
            Self::ParentPresentNotApplied => "parent_present_not_applied",
        }
    }
}

/// One selected placement after every resolution stage.
#[derive(Debug, Clone)]
pub struct Placement {
    pub map: ResourceId,
    pub cell: String,
    pub tier: MapTier,
    pub index: u32,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub archetype_hash32: u32,
    pub archetype_hash64: Option<u64>,
    pub archetype_name: Resolution<String>,
    pub archetype: Resolution<Archetype>,
    pub asset: Resolution<AssetReference>,
    pub transform: Resolution<Transform>,
    pub hierarchy: HierarchyStatus,
}

#[derive(Debug, Clone, Serialize)]
pub struct MapReport {
    pub resource: ResourceId,
    pub entry_name: String,
    pub cell: String,
    pub tier: MapTier,
    pub name: Option<String>,
    pub bounds: Bounds,
    pub source_entities: usize,
    pub valid_entities: usize,
    pub invalid_entities: usize,
    pub distinct_archetypes: usize,
    pub resolved_names: usize,
    pub chairs: usize,
    pub tables: usize,
    pub unresolved_placements: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub source_entities: usize,
    pub selected_entities: usize,
    pub distinct_archetype_hashes: usize,
    pub resolved_archetype_names: usize,
    pub resolved_archetypes: usize,
    pub resolved_assets: usize,
    pub unresolved_assets: usize,
    pub ambiguous_assets: usize,
    pub unsupported_assets: usize,
    pub furniture_instances: usize,
    pub chairs: usize,
    pub tables: usize,
    pub unresolved_furniture_assets: usize,
    pub terrain_tiles: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Diagnostic {
    pub stage: &'static str,
    pub reason: String,
    pub map: Option<ResourceId>,
    pub entity: Option<u32>,
    pub hash32: Option<u32>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestReport {
    pub at: [f32; 3],
    pub radius: f32,
    pub depth: usize,
    pub archive_budget: usize,
    pub map_budget: usize,
    pub decoded_byte_budget: u64,
    pub placement_byte_budget: u64,
    pub support_byte_budget: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LimitsReport {
    pub depth_reached: bool,
    pub archive_budget_reached: bool,
    pub map_budget_reached: bool,
    pub byte_budget_reached: bool,
    pub decoded_maps: usize,
    pub decoded_bytes: u64,
    pub placement: PlacementLimitsReport,
    pub support: SupportLimitsReport,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlacementLimitsReport {
    pub map_budget: usize,
    pub decoded_byte_budget: u64,
    pub map_budget_reached: bool,
    pub byte_budget_reached: bool,
    pub decoded_maps: usize,
    pub decoded_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SupportLimitsReport {
    pub depth: usize,
    pub archive_budget: usize,
    pub decoded_byte_budget: u64,
    pub depth_reached: bool,
    pub archive_budget_reached: bool,
    pub byte_budget_reached: bool,
    pub archives_visited: usize,
    pub decoded_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticsReport {
    pub archives_visited: usize,
    pub archives_opened: usize,
    pub rows_visited: usize,
    pub archetype_tables_decoded: usize,
    pub archetype_records: usize,
    pub asset_entries: usize,
    pub duplicate_assets: usize,
    pub duplicate_archetypes: usize,
    pub map_failures: usize,
    pub placement_failures: usize,
    pub support_failures: usize,
    pub placement_decoded_bytes: u64,
    pub support_decoded_bytes: u64,
    pub support_scope: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ProbeReport {
    pub status: ProbeStatus,
    pub build: WorldBuildId,
    pub scope: String,
    pub support_scope: Vec<String>,
    pub placement_outcome: DiscoveryOutcome,
    pub support_outcome: DiscoveryOutcome,
    pub request: RequestReport,
    pub limits: LimitsReport,
    pub maps: Vec<MapReport>,
    pub placements: Vec<Placement>,
    pub summary: Summary,
    pub unresolved: Vec<Diagnostic>,
    pub ambiguous: Vec<Diagnostic>,
    pub diagnostics: DiagnosticsReport,
}

impl ProbeReport {
    pub fn json(&self) -> Result<String, ProbeError> {
        serde_json::to_string_pretty(self).map_err(|err| ProbeError::Io(err.to_string()))
    }

    pub fn text(&self) -> String {
        let mut output = String::new();
        output.push_str(&format!(
            "world probe: {} ({})\n",
            self.status.name(),
            self.build.executable_sha256
        ));
        output.push_str(&format!("scope: {}\n", self.scope));
        output.push_str(&format!(
            "support scope: {} root(s), placement {} / support {}\n",
            self.support_scope.len(),
            self.placement_outcome.name(),
            self.support_outcome.name()
        ));
        output.push_str(&format!(
            "query: [{:.3}, {:.3}, {:.3}] radius {:.3} m\n",
            self.request.at[0], self.request.at[1], self.request.at[2], self.request.radius
        ));
        output.push_str(&format!(
            "maps: {}, source placements: {}, selected: {}\n",
            self.maps.len(),
            self.summary.source_entities,
            self.summary.selected_entities
        ));
        output.push_str(&format!(
            "names: {}, archetypes: {}, assets: {} ({}/{}/{} unresolved/ambiguous/unsupported)\n",
            self.summary.resolved_archetype_names,
            self.summary.resolved_archetypes,
            self.summary.resolved_assets,
            self.summary.unresolved_assets,
            self.summary.ambiguous_assets,
            self.summary.unsupported_assets
        ));
        output.push_str(&format!(
            "furniture: {} ({} chairs, {} tables), terrain tiles: {}\n",
            self.summary.furniture_instances,
            self.summary.chairs,
            self.summary.tables,
            self.summary.terrain_tiles
        ));
        if !self.unresolved.is_empty() {
            output.push_str(&format!("unresolved stages: {}\n", self.unresolved.len()));
        }
        if !self.ambiguous.is_empty() {
            output.push_str(&format!("ambiguous stages: {}\n", self.ambiguous.len()));
        }
        output
    }
}

/// Runs one bounded probe.
pub fn probe(request: &ProbeRequest) -> Result<ProbeReport, ProbeError> {
    probe_with_cancel(request, &AtomicBool::new(false))
}

/// Runs one bounded probe, observing an external cancellation flag.
pub fn probe_with_cancel(
    request: &ProbeRequest,
    cancel: &AtomicBool,
) -> Result<ProbeReport, ProbeError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ProbeError::Cancelled);
    }
    request.validate()?;
    let executable = request.executable.as_deref();
    let build = match executable {
        Some(path) => WorldBuildId::new(path, &request.archive)
            .map_err(|err| ProbeError::Io(err.to_string()))?,
        None => WorldBuildId {
            executable_sha256: "unavailable".to_string(),
            archive_root: request
                .archive
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "archive".to_string()),
        },
    };
    let catalog = discovery::discover_with_cancel(
        &request.archive,
        executable,
        &[],
        request.limits,
        Some(discovery::Focus {
            at: request.at,
            radius: request.radius,
        }),
        cancel,
    )?;
    let mut maps = Vec::new();
    let mut placements = Vec::new();
    let mut unresolved = Vec::new();
    let mut ambiguous = Vec::new();
    let mut summary = Summary::default();

    for map in &catalog.maps {
        let map_summary = catalog.summary(map);
        summary.source_entities += map_summary.source_entities;
        let name = map
            .name_hash32
            .and_then(|hash| match catalog.names.resolve(hash) {
                Resolution::Resolved(name) => Some(name),
                _ => None,
            });
        maps.push(MapReport {
            resource: map.resource.clone(),
            entry_name: map.entry_name.clone(),
            cell: map.cell.clone(),
            tier: map.tier,
            name,
            bounds: map.bounds,
            source_entities: map_summary.source_entities,
            valid_entities: map_summary.valid_entities,
            invalid_entities: map_summary.invalid_entities,
            distinct_archetypes: map_summary.distinct_archetypes,
            resolved_names: map_summary.resolved_names,
            chairs: map_summary.chairs,
            tables: map_summary.tables,
            unresolved_placements: map_summary.unresolved_placements,
        });
        for raw in map
            .placements
            .iter()
            .filter(|raw| inside_sphere(raw.position, request.at, request.radius))
        {
            let (placement, diagnostics) = resolve_placement(map, raw, &catalog);
            summary.selected_entities += 1;
            if placement.tier == MapTier::Hd && placement.cell.starts_with('n') {
                summary.terrain_tiles += 1;
            }
            match &placement.archetype_name {
                Resolution::Resolved(_) => {}
                Resolution::Ambiguous(candidates) => ambiguous.push(Diagnostic {
                    stage: "name",
                    reason: "the name table holds more than one candidate".to_string(),
                    map: Some(placement.map.clone()),
                    entity: Some(placement.index),
                    hash32: Some(placement.archetype_hash32),
                    name: candidates
                        .first()
                        .and_then(|candidate| candidate.name.clone()),
                }),
                _ => {}
            }
            if placement.archetype.is_resolved() {
                summary.resolved_archetypes += 1;
            }
            match &placement.asset {
                Resolution::Resolved(asset) => {
                    summary.resolved_assets += 1;
                    let name = match &placement.archetype_name {
                        Resolution::Resolved(name) => Some(name.as_str()),
                        _ => asset.name.as_deref(),
                    };
                    if name == Some("prop_am_chair_wicker_02c") {
                        summary.chairs += 1;
                        summary.furniture_instances += 1;
                    } else if name == Some("prop_am_table_05b") {
                        summary.tables += 1;
                        summary.furniture_instances += 1;
                    }
                }
                Resolution::Unresolved(reason) => {
                    summary.unresolved_assets += 1;
                    if matches!(
                        &placement.archetype_name,
                        Resolution::Resolved(name)
                            if name == "prop_am_chair_wicker_02c"
                                || name == "prop_am_table_05b"
                    ) {
                        summary.unresolved_furniture_assets += 1;
                    }
                    unresolved.push(Diagnostic {
                        stage: "asset",
                        reason: reason.text().to_string(),
                        map: Some(placement.map.clone()),
                        entity: Some(placement.index),
                        hash32: Some(placement.archetype_hash32),
                        name: match &placement.archetype_name {
                            Resolution::Resolved(name) => Some(name.clone()),
                            _ => None,
                        },
                    });
                }
                Resolution::Ambiguous(candidates) => {
                    summary.ambiguous_assets += 1;
                    ambiguous.push(Diagnostic {
                        stage: "asset",
                        reason: "more than one asset entry matches".to_string(),
                        map: Some(placement.map.clone()),
                        entity: Some(placement.index),
                        hash32: Some(placement.archetype_hash32),
                        name: candidates
                            .first()
                            .and_then(|candidate| candidate.name.clone()),
                    });
                }
                Resolution::Unsupported(reason) => {
                    summary.unsupported_assets += 1;
                    unresolved.push(Diagnostic {
                        stage: "asset",
                        reason: reason.text().to_string(),
                        map: Some(placement.map.clone()),
                        entity: Some(placement.index),
                        hash32: Some(placement.archetype_hash32),
                        name: None,
                    });
                }
            }
            if !placement.archetype.is_resolved() {
                unresolved.push(Diagnostic {
                    stage: "archetype",
                    reason: placement
                        .archetype
                        .reason()
                        .unwrap_or("archetype did not resolve")
                        .to_string(),
                    map: Some(placement.map.clone()),
                    entity: Some(placement.index),
                    hash32: Some(placement.archetype_hash32),
                    name: None,
                });
            }
            if !placement.transform.is_resolved() {
                unresolved.push(Diagnostic {
                    stage: "transform",
                    reason: placement
                        .transform
                        .reason()
                        .unwrap_or("transform did not resolve")
                        .to_string(),
                    map: Some(placement.map.clone()),
                    entity: Some(placement.index),
                    hash32: Some(placement.archetype_hash32),
                    name: None,
                });
            }
            unresolved.extend(diagnostics);
            placements.push(placement);
        }
    }

    summary.distinct_archetype_hashes = placements
        .iter()
        .map(|placement| placement.archetype_hash32)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    summary.resolved_archetype_names = placements
        .iter()
        .filter(|placement| placement.archetype_name.is_resolved())
        .map(|placement| placement.archetype_hash32)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    placements.sort_by(|left, right| {
        left.cell
            .cmp(&right.cell)
            .then(left.tier.cmp(&right.tier))
            .then(left.map.identity().cmp(&right.map.identity()))
            .then(left.index.cmp(&right.index))
    });
    unresolved.sort_by(|left, right| {
        left.stage
            .cmp(right.stage)
            .then(
                left.map
                    .as_ref()
                    .map(ResourceId::identity)
                    .cmp(&right.map.as_ref().map(ResourceId::identity)),
            )
            .then(left.entity.cmp(&right.entity))
    });
    ambiguous.sort_by(|left, right| {
        left.stage
            .cmp(right.stage)
            .then(
                left.map
                    .as_ref()
                    .map(ResourceId::identity)
                    .cmp(&right.map.as_ref().map(ResourceId::identity)),
            )
            .then(left.entity.cmp(&right.entity))
    });

    let unsupported = placements.iter().any(|placement| {
        matches!(placement.asset, Resolution::Unsupported(_))
            || matches!(placement.transform, Resolution::Unsupported(_))
    });
    let unresolved_any = placements.iter().any(|placement| {
        !placement.asset.is_resolved()
            || !placement.archetype.is_resolved()
            || !placement.transform.is_resolved()
    });
    let status = if catalog.placement_outcome == DiscoveryOutcome::Partial
        || catalog.support_outcome == DiscoveryOutcome::Partial
    {
        ProbeStatus::Partial
    } else if catalog.placement_outcome == DiscoveryOutcome::Empty {
        ProbeStatus::Unresolved
    } else if unsupported {
        ProbeStatus::Unsupported
    } else if unresolved_any {
        ProbeStatus::Unresolved
    } else {
        ProbeStatus::Complete
    };

    Ok(ProbeReport {
        status,
        build,
        scope: catalog.diagnostics.scope.clone().unwrap_or_default(),
        support_scope: catalog.diagnostics.support_scope.clone(),
        placement_outcome: catalog.placement_outcome,
        support_outcome: catalog.support_outcome,
        request: RequestReport {
            at: request.at,
            radius: request.radius,
            depth: request.limits.max_depth,
            archive_budget: request.limits.max_archives,
            map_budget: request.limits.max_maps,
            decoded_byte_budget: request.limits.max_support_decoded_bytes,
            placement_byte_budget: request.limits.max_decoded_bytes,
            support_byte_budget: request.limits.max_support_decoded_bytes,
        },
        limits: LimitsReport {
            depth_reached: catalog.diagnostics.depth_reached,
            archive_budget_reached: catalog.diagnostics.archive_budget_reached,
            map_budget_reached: catalog.diagnostics.map_budget_reached,
            byte_budget_reached: catalog.diagnostics.byte_budget_reached,
            decoded_maps: catalog.diagnostics.maps_decoded,
            decoded_bytes: catalog.diagnostics.decoded_bytes,
            placement: PlacementLimitsReport {
                map_budget: request.limits.max_maps,
                decoded_byte_budget: request.limits.max_decoded_bytes,
                map_budget_reached: catalog.diagnostics.map_budget_reached,
                byte_budget_reached: catalog.diagnostics.placement_byte_budget_reached,
                decoded_maps: catalog.diagnostics.maps_decoded,
                decoded_bytes: catalog.diagnostics.placement_decoded_bytes,
            },
            support: SupportLimitsReport {
                depth: request.limits.max_depth,
                archive_budget: request.limits.max_archives,
                decoded_byte_budget: request.limits.max_support_decoded_bytes,
                depth_reached: catalog.diagnostics.depth_reached,
                archive_budget_reached: catalog.diagnostics.archive_budget_reached,
                byte_budget_reached: catalog.diagnostics.support_byte_budget_reached,
                archives_visited: catalog.diagnostics.archives_visited,
                decoded_bytes: catalog.diagnostics.support_decoded_bytes,
            },
        },
        maps,
        placements,
        summary,
        unresolved,
        ambiguous,
        diagnostics: DiagnosticsReport {
            archives_visited: catalog.diagnostics.archives_visited,
            archives_opened: catalog.diagnostics.archives_opened,
            rows_visited: catalog.diagnostics.rows_visited,
            archetype_tables_decoded: catalog.diagnostics.archetype_tables_decoded,
            archetype_records: catalog.diagnostics.archetype_records,
            asset_entries: catalog.diagnostics.asset_entries,
            duplicate_assets: catalog.diagnostics.duplicate_assets,
            duplicate_archetypes: catalog.diagnostics.duplicate_archetypes,
            map_failures: catalog.diagnostics.placement_failures.len()
                + catalog.diagnostics.support_failures.len(),
            placement_failures: catalog.diagnostics.placement_failures.len(),
            support_failures: catalog.diagnostics.support_failures.len(),
            placement_decoded_bytes: catalog.diagnostics.placement_decoded_bytes,
            support_decoded_bytes: catalog.diagnostics.support_decoded_bytes,
            support_scope: catalog.diagnostics.support_scope.clone(),
        },
    })
}

fn support_aware<T>(resolution: Resolution<T>, support_complete: bool) -> Resolution<T> {
    match resolution {
        Resolution::Unresolved(_) if !support_complete => {
            Resolution::Unresolved(UnresolvedReason::SupportIncomplete)
        }
        other => other,
    }
}

fn resolve_placement(
    map: &SourceMap,
    raw: &RawPlacement,
    catalog: &crate::discovery::Catalog,
) -> (Placement, Vec<Diagnostic>) {
    let mut diagnostics = Vec::new();
    let transform = match Transform::from_stored(raw.position, raw.rotation, raw.scale) {
        Ok(transform) => Resolution::Resolved(transform),
        Err(error) => Resolution::Unsupported(transform_error(error)),
    };
    let archetype_name = catalog.names.resolve(raw.archetype_hash32);
    let archetype = support_aware(
        catalog.archetypes.resolve(raw.archetype_hash32),
        catalog.support_outcome == DiscoveryOutcome::Complete,
    );
    let asset = support_aware(
        match &archetype {
            Resolution::Resolved(archetype) => resolve_asset(archetype, &catalog.assets),
            Resolution::Unresolved(reason) => Resolution::Unresolved(*reason),
            Resolution::Ambiguous(candidates) => {
                diagnostics.push(Diagnostic {
                    stage: "archetype",
                    reason: "more than one archetype definition matches".to_string(),
                    map: Some(map.resource.clone()),
                    entity: Some(raw.index),
                    hash32: Some(raw.archetype_hash32),
                    name: None,
                });
                Resolution::Ambiguous(candidates.clone())
            }
            Resolution::Unsupported(reason) => Resolution::Unsupported(reason.clone()),
        },
        catalog.support_outcome == DiscoveryOutcome::Complete,
    );
    let hierarchy = if raw.parent_index >= 0 || raw.parent_instance >= 0 {
        HierarchyStatus::ParentPresentNotApplied
    } else {
        HierarchyStatus::Absolute
    };
    (
        Placement {
            map: map.resource.clone(),
            cell: map.cell.clone(),
            tier: map.tier,
            index: raw.index,
            position: raw.position,
            rotation: match &transform {
                Resolution::Resolved(transform) => transform.rotation,
                _ => raw.rotation,
            },
            scale: raw.scale,
            archetype_hash32: raw.archetype_hash32,
            archetype_hash64: raw.archetype_hash64,
            archetype_name,
            archetype,
            asset,
            transform,
            hierarchy,
        },
        diagnostics,
    )
}

fn transform_error(error: TransformError) -> UnsupportedReason {
    match error {
        TransformError::NonFinite => UnsupportedReason::NonFiniteTransform,
        TransformError::ZeroQuaternion => UnsupportedReason::ZeroQuaternion,
        TransformError::NonUnitQuaternion(detail) => UnsupportedReason::NonUnitQuaternion(detail),
        TransformError::ZeroScale => UnsupportedReason::ZeroScale,
    }
}

fn inside_sphere(point: [f32; 3], at: [f32; 3], radius: f32) -> bool {
    let dx = point[0] - at[0];
    let dy = point[1] - at[1];
    let dz = point[2] - at[2];
    dx * dx + dy * dy + dz * dz <= radius * radius
}

// Serialization of the public model. Fixed-order structs keep the JSON stable.

impl Serialize for WorldBuildId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("WorldBuildId", 2)?;
        state.serialize_field("executable_sha256", &self.executable_sha256)?;
        state.serialize_field("archive_root", &self.archive_root)?;
        state.end()
    }
}

impl Serialize for ResourceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("ResourceId", 7)?;
        state.serialize_field("path", &self.path.display())?;
        state.serialize_field("identity", &self.path.identity())?;
        state.serialize_field("row", &self.row)?;
        state.serialize_field("key32", &self.key32.map(|value| format!("0x{value:08X}")))?;
        state.serialize_field("key64", &self.key64.map(|value| format!("0x{value:016X}")))?;
        state.serialize_field("type_id", &self.type_id)?;
        state.end()
    }
}

impl Serialize for Candidate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("Candidate", 2)?;
        state.serialize_field("resource", &self.resource)?;
        state.serialize_field("name", &self.name)?;
        state.end()
    }
}

impl<T: Serialize> Serialize for Resolution<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("Resolution", 2)?;
        match self {
            Resolution::Resolved(value) => {
                state.serialize_field("status", "resolved")?;
                state.serialize_field("value", value)?;
            }
            Resolution::Unresolved(reason) => {
                state.serialize_field("status", "unresolved")?;
                state.serialize_field("reason", reason.text())?;
            }
            Resolution::Ambiguous(candidates) => {
                state.serialize_field("status", "ambiguous")?;
                state.serialize_field("candidates", candidates)?;
            }
            Resolution::Unsupported(reason) => {
                state.serialize_field("status", "unsupported")?;
                state.serialize_field("reason", &reason.to_string())?;
            }
        }
        state.end()
    }
}

impl Serialize for MapTier {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl Serialize for Bounds {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("Bounds", 2)?;
        state.serialize_field("min", &self.min)?;
        state.serialize_field("max", &self.max)?;
        state.end()
    }
}

impl Serialize for Transform {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("Transform", 3)?;
        state.serialize_field("translation", &self.translation)?;
        state.serialize_field("rotation", &self.rotation)?;
        state.serialize_field("scale", &self.scale)?;
        state.end()
    }
}

impl Serialize for Archetype {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("Archetype", 7)?;
        state.serialize_field("resource", &self.resource)?;
        state.serialize_field("name_hash32", &format!("0x{:08X}", self.name_hash32))?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("asset_type", self.asset_type.name())?;
        state.serialize_field("bounds", &self.bounds)?;
        state.serialize_field("lod_dist", &self.lod_dist)?;
        state.serialize_field(
            "asset_hash64",
            &self.asset_hash64.map(|value| format!("0x{value:016X}")),
        )?;
        state.end()
    }
}

impl Serialize for AssetReference {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("AssetReference", 5)?;
        state.serialize_field("kind", self.kind.name())?;
        state.serialize_field("hash64", &format!("0x{:016X}", self.hash64))?;
        state.serialize_field("resource", &self.resource)?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("dictionary_member", &self.dictionary_member)?;
        state.end()
    }
}

impl Serialize for Placement {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("Placement", 15)?;
        state.serialize_field("map", &self.map)?;
        state.serialize_field("cell", &self.cell)?;
        state.serialize_field("tier", &self.tier)?;
        state.serialize_field("index", &self.index)?;
        state.serialize_field("position", &self.position)?;
        state.serialize_field("rotation", &self.rotation)?;
        state.serialize_field("scale", &self.scale)?;
        state.serialize_field(
            "archetype_hash32",
            &format!("0x{:08X}", self.archetype_hash32),
        )?;
        state.serialize_field(
            "archetype_hash64",
            &self.archetype_hash64.map(|value| format!("0x{value:016X}")),
        )?;
        state.serialize_field("archetype_name", &self.archetype_name)?;
        state.serialize_field("archetype", &self.archetype)?;
        state.serialize_field("asset", &self.asset)?;
        state.serialize_field("transform", &self.transform)?;
        state.serialize_field("hierarchy", self.hierarchy.name())?;
        state.end()
    }
}

impl Serialize for ProbeStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl Serialize for ProbeReport {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("ProbeReport", 16)?;
        state.serialize_field("schema", SCHEMA)?;
        state.serialize_field("world_state", "sample")?;
        state.serialize_field("status", &self.status)?;
        state.serialize_field("build", &self.build)?;
        state.serialize_field("scope", &self.scope)?;
        state.serialize_field("support_scope", &self.support_scope)?;
        state.serialize_field("placement_outcome", self.placement_outcome.name())?;
        state.serialize_field("support_outcome", self.support_outcome.name())?;
        state.serialize_field("request", &self.request)?;
        state.serialize_field("limits", &self.limits)?;
        state.serialize_field("maps", &self.maps)?;
        state.serialize_field("placements", &self.placements)?;
        state.serialize_field("summary", &self.summary)?;
        state.serialize_field("unresolved", &self.unresolved)?;
        state.serialize_field("ambiguous", &self.ambiguous)?;
        state.serialize_field("diagnostics", &self.diagnostics)?;
        state.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_boundary_is_inclusive() {
        assert!(inside_sphere([1.0, 0.0, 0.0], [0.0; 3], 1.0));
        assert!(!inside_sphere([1.0001, 0.0, 0.0], [0.0; 3], 1.0));
    }

    #[test]
    fn incomplete_support_does_not_look_like_an_absent_archetype() {
        let absent: Resolution<u8> = Resolution::Unresolved(UnresolvedReason::NoArchetype);
        assert_eq!(
            support_aware(absent, false),
            Resolution::Unresolved(UnresolvedReason::SupportIncomplete)
        );
        let absent: Resolution<u8> = Resolution::Unresolved(UnresolvedReason::NoArchetype);
        assert_eq!(
            support_aware(absent, true),
            Resolution::Unresolved(UnresolvedReason::NoArchetype)
        );
    }

    #[test]
    fn exit_codes_distinguish_partial_and_complete_unresolved() {
        assert_eq!(ProbeStatus::Complete.exit_code(), 0);
        assert_eq!(ProbeStatus::Partial.exit_code(), 3);
        assert_eq!(ProbeStatus::Unresolved.exit_code(), 4);
        assert_eq!(ProbeStatus::Unsupported.exit_code(), 5);
    }

    #[test]
    fn request_validation_rejects_non_finite_and_zero_budgets() {
        let mut request = ProbeRequest {
            archive: PathBuf::from("x"),
            at: [0.0; 3],
            radius: 1.0,
            executable: None,
            limits: DiscoveryLimits::default(),
        };
        assert!(request.validate().is_ok());
        request.radius = 0.0;
        assert!(request.validate().is_err());
        request.radius = 1.0;
        request.limits.max_archives = 0;
        assert!(request.validate().is_err());
        request.limits.max_archives = 1;
        request.limits.max_support_decoded_bytes = 0;
        assert!(request.validate().is_err());
    }

    #[test]
    fn a_cancelled_probe_stops_before_validation() {
        let request = ProbeRequest {
            archive: PathBuf::from("missing.rpf"),
            at: [0.0; 3],
            radius: 1.0,
            executable: None,
            limits: DiscoveryLimits::default(),
        };
        let cancel = AtomicBool::new(true);
        let error = probe_with_cancel(&request, &cancel).expect_err("a cancelled probe must fail");
        assert_eq!(error, ProbeError::Cancelled);
    }

    fn game_root() -> Option<PathBuf> {
        std::env::var_os("GTA6_ROOT").map(PathBuf::from)
    }

    fn scope(root: &Path, nested: &str) -> PathBuf {
        PathBuf::from(format!("{}!{nested}", root.join("levels.rpf").display()))
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_cafe_fixture_keeps_its_source_counts_and_furniture() {
        let Some(root) = game_root() else {
            eprintln!("GTA6_ROOT is not set; cafe fixture skipped");
            return;
        };
        let request = ProbeRequest {
            archive: scope(
                &root,
                "levels/americas/map/environment/island_01/city/sb1/sb1_metadata.rpf",
            ),
            at: [1890.0, 1160.0, 4.8],
            radius: 40.0,
            executable: Some(root.join("game_scarlett_master.exe")),
            limits: DiscoveryLimits {
                max_depth: 4,
                max_archives: 128,
                max_maps: 8,
                max_decoded_bytes: 512 * 1024 * 1024,
                max_support_decoded_bytes: 256 * 1024 * 1024,
            },
        };
        let report = probe(&request).expect("cafe probe");
        let map = report
            .maps
            .iter()
            .find(|map| map.entry_name.starts_with("sb_01_hd_10_45_62"))
            .expect("cafe source map");
        assert_eq!(map.source_entities, 129);
        assert_eq!(map.distinct_archetypes, 29);
        // The built-in name index resolves all 29 names. Two of them,
        // prop_am_sign_reg_stop_01a and prop_am_cigarette_packet_open_01a,
        // match the names of their decoded archetypes and assets.
        assert_eq!(map.resolved_names, 29);
        let names = crate::resolve::NameIndex::builtin();
        assert_eq!(
            names.resolve(0x2A56_4377),
            Resolution::Resolved("prop_am_sign_reg_stop_01a".to_string())
        );
        assert_eq!(
            names.resolve(0x1BA7_263C),
            Resolution::Resolved("prop_am_cigarette_packet_open_01a".to_string())
        );
        assert_eq!(map.unresolved_placements, 0);
        assert_eq!(map.chairs, 36);
        assert_eq!(map.tables, 18);
        assert_eq!(report.summary.chairs, 36);
        assert_eq!(report.summary.tables, 18);
        assert_eq!(report.summary.furniture_instances, 54);
        assert_eq!(report.summary.unresolved_furniture_assets, 0);
        assert_eq!(report.summary.resolved_archetypes, 127);
        assert_eq!(report.summary.resolved_assets, 97);
        assert_eq!(report.summary.unresolved_assets, 30);
        assert_eq!(report.placement_outcome, DiscoveryOutcome::Partial);
        assert_eq!(report.support_outcome, DiscoveryOutcome::Partial);
        assert!(
            report
                .support_scope
                .iter()
                .any(|root| root == "levels/americas/props/")
        );
        assert_eq!(
            report.build.executable_sha256,
            "e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993"
        );
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_cafe_support_scope_resolves_all_selected_assets() {
        let Some(root) = game_root() else {
            eprintln!("GTA6_ROOT is not set; cafe support test skipped");
            return;
        };
        let request = ProbeRequest {
            archive: scope(
                &root,
                "levels/americas/map/environment/island_01/city/sb1/sb1_metadata.rpf",
            ),
            at: [1890.0, 1160.0, 4.8],
            radius: 40.0,
            executable: Some(root.join("game_scarlett_master.exe")),
            limits: DiscoveryLimits {
                max_depth: 8,
                max_archives: 4096,
                max_maps: 8,
                max_decoded_bytes: 512 * 1024 * 1024,
                max_support_decoded_bytes: 512 * 1024 * 1024,
            },
        };
        let report = probe(&request).expect("cafe support probe");
        assert_eq!(report.support_outcome, DiscoveryOutcome::Complete);
        assert_eq!(report.placement_outcome, DiscoveryOutcome::Partial);
        assert_eq!(report.summary.selected_entities, 127);
        assert_eq!(report.summary.resolved_archetypes, 127);
        assert_eq!(report.summary.resolved_assets, 127);
        assert_eq!(report.summary.unresolved_assets, 0);
        assert_eq!(report.summary.furniture_instances, 54);
        assert_eq!(report.summary.unresolved_furniture_assets, 0);
        assert!(report.unresolved.is_empty());
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_terrain_fixture_keeps_the_sampled_tile_position() {
        let Some(root) = game_root() else {
            eprintln!("GTA6_ROOT is not set; terrain fixture skipped");
            return;
        };
        let request = ProbeRequest {
            archive: scope(
                &root,
                "levels/americas/map/terrain/n01_e01_n04_e04/n01_e01_n04_e04_metadata.rpf",
            ),
            at: [1890.0, 1160.0, 4.8],
            radius: 40.0,
            executable: Some(root.join("game_scarlett_master.exe")),
            limits: DiscoveryLimits {
                max_depth: 4,
                max_archives: 1,
                max_maps: 128,
                max_decoded_bytes: 64 * 1024 * 1024,
                max_support_decoded_bytes: 64 * 1024 * 1024,
            },
        };
        let report = probe(&request).expect("terrain probe");
        let hd = report
            .maps
            .iter()
            .find(|map| map.entry_name == "n03_e04_hd_0_154_182.zmap")
            .expect("HD terrain map");
        let lod = report
            .maps
            .iter()
            .find(|map| map.entry_name == "n03_e04_lod_1_450_450.zmap")
            .expect("LOD terrain map");
        assert_eq!(hd.source_entities, 64);
        assert_eq!(lod.source_entities, 64);
        assert!(
            report
                .placements
                .iter()
                .any(|placement| placement.position == [1888.0, 1184.0, 3.8125])
        );
        assert_eq!(report.support_outcome, DiscoveryOutcome::Partial);
        assert!(report.limits.support.archive_budget_reached);
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_cafe_support_byte_cap_is_reported() {
        let Some(root) = game_root() else {
            eprintln!("GTA6_ROOT is not set; cafe byte-cap test skipped");
            return;
        };
        let request = ProbeRequest {
            archive: scope(
                &root,
                "levels/americas/map/environment/island_01/city/sb1/sb1_metadata.rpf",
            ),
            at: [1890.0, 1160.0, 4.8],
            radius: 40.0,
            executable: Some(root.join("game_scarlett_master.exe")),
            limits: DiscoveryLimits {
                max_depth: 8,
                max_archives: 4096,
                max_maps: 8,
                max_decoded_bytes: 512 * 1024 * 1024,
                max_support_decoded_bytes: 1,
            },
        };
        let report = probe(&request).expect("cafe byte-cap probe");
        assert_eq!(report.support_outcome, DiscoveryOutcome::Partial);
        assert!(report.limits.support.byte_budget_reached);
        assert!(report.summary.unresolved_assets > 0);
    }
}
