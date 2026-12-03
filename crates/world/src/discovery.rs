use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use lforge_core::access::{
    self, AccessOptions, Archive, ArchiveEntry, ExecutableContext, NameTables, NestedLimits,
};
use lforge_core::resource::{self, ResourcePath};

use crate::ProbeError;
use crate::archetype::decode_archetypes;
use crate::document::decode_odrp;
use crate::identity::ResourceId;
use crate::placement::{SourceMap, SourceMapSummary, decode_source_map};
use crate::resolve::{ArchetypeIndex, AssetEntry, AssetIndex, NameIndex};

pub type MapData = SourceMap;
pub type MapSummary = SourceMapSummary;
type ScopeComponents = Vec<(String, Option<usize>)>;

/// Hard bounds for one probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveryLimits {
    pub max_depth: usize,
    pub max_archives: usize,
    pub max_maps: usize,
    pub max_decoded_bytes: u64,
}

impl Default for DiscoveryLimits {
    fn default() -> Self {
        Self {
            max_depth: 4,
            max_archives: 64,
            max_maps: 256,
            max_decoded_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Optional query volume used to focus support discovery on the placements a
/// caller will actually select. Discovery without a focus follows every name
/// observed in the decoded maps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Focus {
    pub at: [f32; 3],
    pub radius: f32,
}

impl Focus {
    fn contains(self, position: [f32; 3]) -> bool {
        let dx = position[0] - self.at[0];
        let dy = position[1] - self.at[1];
        let dz = position[2] - self.at[2];
        dx * dx + dy * dy + dz * dz <= self.radius * self.radius
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryOutcome {
    Complete,
    Partial,
    Empty,
}

#[derive(Debug, Clone, Default)]
pub struct DiscoveryDiagnostics {
    pub scope: Option<String>,
    pub archives_visited: usize,
    pub archives_opened: usize,
    pub rows_visited: usize,
    pub maps_decoded: usize,
    pub map_failures: Vec<String>,
    pub archetype_tables_decoded: usize,
    pub archetype_records: usize,
    pub asset_entries: usize,
    pub decoded_bytes: u64,
    pub depth_reached: bool,
    pub archive_budget_reached: bool,
    pub map_budget_reached: bool,
    pub byte_budget_reached: bool,
    pub duplicate_assets: usize,
    pub duplicate_archetypes: usize,
    pub map_ms: u128,
    pub support_ms: u128,
    pub elapsed_ms: u128,
}

/// The transient catalog one probe builds and consumes.
pub struct Catalog {
    pub maps: Vec<SourceMap>,
    pub archetypes: ArchetypeIndex,
    pub assets: AssetIndex,
    pub names: NameIndex,
    pub diagnostics: DiscoveryDiagnostics,
    pub outcome: DiscoveryOutcome,
}

impl Catalog {
    pub fn summary(&self, map: &SourceMap) -> SourceMapSummary {
        map.summary(|hash| match self.names.resolve(hash) {
            crate::Resolution::Resolved(name) => Some(name),
            _ => None,
        })
    }
}

/// Discovers maps and supporting resources for one bounded query.
pub fn discover(
    archive: &Path,
    executable: Option<&Path>,
    cells: &[String],
    limits: DiscoveryLimits,
    focus: Option<Focus>,
) -> Result<Catalog, ProbeError> {
    let started = std::time::Instant::now();
    if limits.max_archives == 0 || limits.max_maps == 0 || limits.max_decoded_bytes == 0 {
        return Err(ProbeError::InvalidRequest(
            "depth, archive, map and byte budgets must be greater than zero".to_string(),
        ));
    }
    if limits.max_depth == 0 {
        return Err(ProbeError::InvalidRequest(
            "the depth budget must be greater than zero".to_string(),
        ));
    }
    let cancel = AtomicBool::new(false);
    let executable_context = match executable {
        Some(path) => {
            Some(ExecutableContext::open(path).map_err(|err| ProbeError::Open(err.to_string()))?)
        }
        None => None,
    };
    let (root_file, components) = split_scope(archive)?;
    let root_name = root_file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    let tables = access::load_name_tables(&root_file, &[]).map_err(ProbeError::Open)?;
    let options = AccessOptions {
        executable: executable_context.as_ref(),
        executable_error: None,
        cancel: &cancel,
    };
    let scope_path = ResourcePath::root(root_name.clone());
    let scope = open_scope(&root_file, &scope_path, &components, &tables, &options)?;

    let mut diagnostics = DiscoveryDiagnostics {
        scope: Some(scope.path.display()),
        ..DiscoveryDiagnostics::default()
    };
    let mut maps = Vec::new();
    let mut decoded_bytes = 0u64;
    let mut map_budget_reached = false;
    let scope_entries = scope.entries(&tables);
    diagnostics.rows_visited += scope_entries.len();
    let mut map_entries: Vec<ArchiveEntry> = scope_entries
        .into_iter()
        .filter(|entry| entry.type_id == Some(73))
        .collect();
    map_entries.sort_by_key(|entry| entry.row);
    for entry in map_entries {
        if maps.len() >= limits.max_maps {
            map_budget_reached = true;
            break;
        }
        let estimated = entry.logical_size.unwrap_or(0);
        if decoded_bytes.saturating_add(estimated) > limits.max_decoded_bytes {
            diagnostics.byte_budget_reached = true;
            break;
        }
        let resource = ResourceId::from_entry(&scope, &entry);
        match decode_odrp(&scope, &entry, limits.max_decoded_bytes, &cancel) {
            Ok(document) => match decode_source_map(&document, resource, entry.display()) {
                Ok(map) => {
                    decoded_bytes = decoded_bytes.saturating_add(estimated.max(1));
                    diagnostics.maps_decoded += 1;
                    maps.push(map);
                }
                Err(reason) => diagnostics
                    .map_failures
                    .push(format!("{}: {reason}", entry.display())),
            },
            Err(reason) => diagnostics.map_failures.push(reason),
        }
    }

    diagnostics.map_ms = started.elapsed().as_millis();
    let mut catalog = Catalog {
        maps,
        archetypes: ArchetypeIndex::default(),
        assets: AssetIndex::default(),
        names: NameIndex::builtin(),
        diagnostics,
        outcome: DiscoveryOutcome::Empty,
    };
    if catalog.maps.is_empty() {
        catalog.diagnostics.elapsed_ms = started.elapsed().as_millis();
        catalog.outcome = if catalog.diagnostics.map_failures.is_empty() {
            DiscoveryOutcome::Empty
        } else {
            DiscoveryOutcome::Partial
        };
        return Ok(catalog);
    }

    let selected_cells: HashSet<String> = cells
        .iter()
        .cloned()
        .chain(catalog.maps.iter().map(|map| map.cell.clone()))
        .collect();
    let hints = archetype_hints(&catalog, focus);
    let support_started = std::time::Instant::now();
    discover_support(
        SupportRequest {
            root_file: &root_file,
            tables: &tables,
            executable: executable_context.as_ref(),
            cancel: &cancel,
            selected_cells: &selected_cells,
            hints: &hints,
            limits,
        },
        &mut catalog,
    )?;
    catalog.diagnostics.support_ms = support_started.elapsed().as_millis();
    catalog.diagnostics.decoded_bytes += decoded_bytes;
    catalog.diagnostics.map_budget_reached =
        map_budget_reached || catalog.diagnostics.map_budget_reached;
    catalog.diagnostics.duplicate_assets = catalog.assets.duplicates();
    catalog.diagnostics.duplicate_archetypes = catalog.archetypes.duplicates();
    catalog.diagnostics.asset_entries = catalog.assets.len();
    catalog.outcome = if catalog.diagnostics.archive_budget_reached
        || catalog.diagnostics.depth_reached
        || catalog.diagnostics.map_budget_reached
        || catalog.diagnostics.byte_budget_reached
        || !catalog.diagnostics.map_failures.is_empty()
    {
        DiscoveryOutcome::Partial
    } else {
        DiscoveryOutcome::Complete
    };
    catalog.diagnostics.elapsed_ms = started.elapsed().as_millis();
    Ok(catalog)
}

fn split_scope(archive: &Path) -> Result<(PathBuf, ScopeComponents), ProbeError> {
    let text = archive.to_string_lossy();
    if let Some((root, components)) = resource::split_canonical(&text) {
        return Ok((PathBuf::from(root), components));
    }
    if archive.is_file() {
        return Ok((archive.to_path_buf(), Vec::new()));
    }
    if archive.is_dir() {
        let candidate = archive.join("levels.rpf");
        if candidate.is_file() {
            return Ok((candidate, Vec::new()));
        }
        return Err(ProbeError::Open(format!(
            "{} contains no levels.rpf",
            archive.display()
        )));
    }
    Err(ProbeError::Open(format!(
        "{} is not an archive file or directory",
        archive.display()
    )))
}

fn open_scope(
    root_file: &Path,
    root_path: &ResourcePath,
    components: &[(String, Option<usize>)],
    tables: &NameTables,
    options: &AccessOptions<'_>,
) -> Result<Archive, ProbeError> {
    let mut archive = Archive::open_file(root_file, root_path.clone(), options)
        .map_err(|err| ProbeError::Scope(err.to_string()))?;
    for (component, occurrence) in components {
        let entries = archive.entries(tables);
        let found: Vec<ArchiveEntry> = entries
            .into_iter()
            .filter(|entry| access::matches_component(entry, component, *occurrence))
            .collect();
        let entry = match found.as_slice() {
            [entry] => entry.clone(),
            [] => {
                return Err(ProbeError::Scope(format!(
                    "'{component}' is not an entry of {}",
                    archive.path.display()
                )));
            }
            many => {
                return Err(ProbeError::Scope(format!(
                    "'{component}' is ambiguous in {}: {}",
                    archive.path.display(),
                    many.iter()
                        .map(ArchiveEntry::display)
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        };
        if !entry.is_archive_type() {
            return Err(ProbeError::Scope(format!(
                "'{component}' is not a nested archive"
            )));
        }
        let (child, _) = archive
            .open_child(&entry, NestedLimits::default(), options)
            .map_err(|err| ProbeError::Scope(err.to_string()))?;
        archive = child;
    }
    Ok(archive)
}

fn archetype_hints(catalog: &Catalog, focus: Option<Focus>) -> Vec<String> {
    let mut hints = HashSet::new();
    for map in &catalog.maps {
        for placement in &map.placements {
            if focus.is_some_and(|focus| !focus.contains(placement.position)) {
                continue;
            }
            if let crate::Resolution::Resolved(name) =
                catalog.names.resolve(placement.archetype_hash32)
            {
                for token in name.split(|character: char| !character.is_ascii_alphanumeric()) {
                    let token = token.to_ascii_lowercase();
                    if token.len() >= 4
                        && !matches!(
                            token.as_str(),
                            "prop"
                                | "props"
                                | "lod"
                                | "slod"
                                | "metadata"
                                | "instances"
                                | "placement"
                                | "batch"
                                | "batchlod"
                                | "long"
                        )
                    {
                        hints.insert(token);
                    }
                }
            }
        }
    }
    let mut hints: Vec<String> = hints.into_iter().collect();
    hints.sort();
    hints
}

struct SupportRequest<'a> {
    root_file: &'a Path,
    tables: &'a NameTables,
    executable: Option<&'a ExecutableContext>,
    cancel: &'a AtomicBool,
    selected_cells: &'a HashSet<String>,
    hints: &'a [String],
    limits: DiscoveryLimits,
}

fn discover_support(request: SupportRequest<'_>, catalog: &mut Catalog) -> Result<(), ProbeError> {
    let SupportRequest {
        root_file,
        tables,
        executable,
        cancel,
        selected_cells,
        hints,
        limits,
    } = request;
    let options = AccessOptions {
        executable,
        executable_error: None,
        cancel,
    };
    let root_name = root_file
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    let root = Archive::open_file(root_file, ResourcePath::root(root_name), &options)
        .map_err(|err| ProbeError::Open(err.to_string()))?;
    let mut queue = VecDeque::new();
    queue.push_back((root, 0usize));
    let mut visited = 1usize;
    catalog.diagnostics.archives_opened = 1;
    while let Some((archive, depth)) = queue.pop_front() {
        let mut entries = archive.entries(tables);
        entries.sort_by_key(|entry| priority(entry, selected_cells, hints));
        catalog.diagnostics.rows_visited += entries.len();
        for entry in &entries {
            let resource = ResourceId::from_entry(&archive, entry);
            if !entry.is_archive_type() {
                catalog.assets.insert(AssetEntry {
                    resource: resource.clone(),
                    name: Some(entry.display()),
                    type_id: entry.type_id,
                });
            } else if depth < limits.max_depth && should_visit(entry, selected_cells, hints) {
                if visited >= limits.max_archives {
                    catalog.diagnostics.archive_budget_reached = true;
                } else {
                    match archive.open_child(entry, NestedLimits::default(), &options) {
                        Ok((child, _)) => {
                            visited += 1;
                            queue.push_back((child, depth + 1));
                        }
                        Err(error) => catalog
                            .diagnostics
                            .map_failures
                            .push(format!("{}: {error}", entry.display())),
                    }
                }
            } else if depth >= limits.max_depth && should_visit(entry, selected_cells, hints) {
                catalog.diagnostics.depth_reached = true;
            }
            if entry.type_id == Some(74) {
                let estimated = entry.logical_size.unwrap_or(0);
                if catalog.diagnostics.decoded_bytes.saturating_add(estimated)
                    > limits.max_decoded_bytes
                {
                    catalog.diagnostics.byte_budget_reached = true;
                    continue;
                }
                match decode_odrp(&archive, entry, limits.max_decoded_bytes, cancel) {
                    Ok(document) => {
                        let (definitions, invalid) = decode_archetypes(&document, resource);
                        catalog.diagnostics.archetype_tables_decoded += 1;
                        catalog.diagnostics.archetype_records += definitions.len();
                        catalog.diagnostics.decoded_bytes = catalog
                            .diagnostics
                            .decoded_bytes
                            .saturating_add(estimated.max(1));
                        catalog.diagnostics.map_failures.extend(invalid);
                        for definition in definitions {
                            catalog.archetypes.insert(definition);
                        }
                    }
                    Err(reason) => catalog.diagnostics.map_failures.push(reason),
                }
            }
        }
    }
    catalog.diagnostics.archives_visited = visited;
    catalog.diagnostics.archives_opened = visited;
    Ok(())
}

fn entry_name(entry: &ArchiveEntry) -> String {
    entry
        .id
        .name
        .clone()
        .unwrap_or_else(|| entry.display())
        .to_ascii_lowercase()
}

fn should_visit(entry: &ArchiveEntry, selected_cells: &HashSet<String>, hints: &[String]) -> bool {
    let name = entry_name(entry);
    let hint_match = hints.iter().any(|hint| name.contains(hint));
    let cell_match = selected_cells
        .iter()
        .any(|cell| name.contains(&cell.to_ascii_lowercase()));
    if !hints.is_empty() {
        return hint_match || cell_match;
    }
    name.contains("_metadata") || name.contains("/props/") || cell_match
}

fn priority(entry: &ArchiveEntry, selected_cells: &HashSet<String>, hints: &[String]) -> u8 {
    let name = entry_name(entry);
    if hints.iter().any(|hint| name.contains(hint))
        || selected_cells
            .iter()
            .any(|cell| name.contains(&cell.to_ascii_lowercase()))
    {
        0
    } else if name.contains("_metadata") {
        1
    } else if name.contains("/props/") {
        2
    } else {
        3
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archetype::{AssetType, decode_archetypes};

    fn game_root() -> Option<PathBuf> {
        std::env::var_os("GTA6_ROOT").map(PathBuf::from)
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_sampled_lod_binding_is_80_of_80() {
        let Some(root) = game_root() else {
            eprintln!("GTA6_ROOT is not set; LOD binding test skipped");
            return;
        };
        let executable = root.join("game_scarlett_master.exe");
        let context = ExecutableContext::open(&executable).expect("executable");
        let cancel = AtomicBool::new(false);
        let options = AccessOptions {
            executable: Some(&context),
            executable_error: None,
            cancel: &cancel,
        };
        let scope_text = format!(
            "{}!levels/americas/map/terrain/n01_e01_n04_e04/n01_e01_n04_e04_metadata.rpf",
            root.join("levels.rpf").display()
        );
        let (scope_file, components) = split_scope(Path::new(&scope_text)).expect("scope path");
        let tables = access::load_name_tables(&scope_file, &[]).expect("name tables");
        let scope = open_scope(
            &scope_file,
            &ResourcePath::root(scope_file.file_name().unwrap().to_string_lossy()),
            &components,
            &tables,
            &options,
        )
        .expect("metadata archive");
        let entries = scope.entries(&tables);
        let ztyp_entry = entries
            .iter()
            .find(|entry| entry.row == Some(87))
            .expect("row 87");
        let document =
            decode_odrp(&scope, ztyp_entry, 64 * 1024 * 1024, &cancel).expect("ztyp document");
        let (definitions, invalid) =
            decode_archetypes(&document, ResourceId::from_entry(&scope, ztyp_entry));
        assert!(invalid.is_empty(), "{invalid:?}");
        assert_eq!(definitions.len(), 80);
        assert!(
            definitions
                .iter()
                .all(|definition| definition.asset_type == AssetType::DrawableDictionary)
        );

        let group_text = format!(
            "{}!levels/americas/map/terrain/n01_e01_n04_e04/n01_e01_n04_e04.rpf",
            root.join("levels.rpf").display()
        );
        let (group_file, group_components) =
            split_scope(Path::new(&group_text)).expect("group path");
        let group = open_scope(
            &group_file,
            &ResourcePath::root(group_file.file_name().unwrap().to_string_lossy()),
            &group_components,
            &tables,
            &options,
        )
        .expect("group archive");
        let mut dictionaries = std::collections::HashMap::new();
        for entry in group.entries(&tables) {
            if let Some(lforge_rage9::rpf::names::Key::Hash64(hash)) = entry.key {
                dictionaries.insert(hash, entry.display());
            }
        }
        let mut matched = 0;
        for definition in &definitions {
            if let Some(hash) = definition.drawable_dictionary64
                && dictionaries.contains_key(&hash)
            {
                matched += 1;
            }
        }
        assert_eq!(matched, 80);
        let target = definitions
            .iter()
            .find(|definition| definition.name_hash32 == 0x478E_2B15)
            .expect("target archetype");
        let target_name = dictionaries
            .get(&target.drawable_dictionary64.expect("dictionary"))
            .expect("target dictionary");
        assert_eq!(target_name, "n03_e04_001_slod_children.zdd");
        assert_eq!(
            lforge_rage9::rpf::names::joaat(b"n03_e04_001_lod"),
            0x478E_2B15
        );
    }

    #[test]
    #[ignore = "requires GTA6_ROOT and the sampled build"]
    fn the_sampled_terrain_tile_position_is_absolute() {
        let Some(root) = game_root() else {
            eprintln!("GTA6_ROOT is not set; terrain position test skipped");
            return;
        };
        let executable = root.join("game_scarlett_master.exe");
        let context = ExecutableContext::open(&executable).expect("executable");
        let cancel = AtomicBool::new(false);
        let options = AccessOptions {
            executable: Some(&context),
            executable_error: None,
            cancel: &cancel,
        };
        let scope_text = format!(
            "{}!levels/americas/map/terrain/n01_e01_n04_e04/n01_e01_n04_e04_metadata.rpf",
            root.join("levels.rpf").display()
        );
        let (scope_file, components) = split_scope(Path::new(&scope_text)).expect("scope path");
        let tables = access::load_name_tables(&scope_file, &[]).expect("name tables");
        let scope = open_scope(
            &scope_file,
            &ResourcePath::root(scope_file.file_name().unwrap().to_string_lossy()),
            &components,
            &tables,
            &options,
        )
        .expect("metadata archive");
        let entry = scope
            .entries(&tables)
            .into_iter()
            .find(|entry| entry.display() == "n03_e04_hd_0_154_182.zmap")
            .expect("terrain map");
        let document =
            decode_odrp(&scope, &entry, 64 * 1024 * 1024, &cancel).expect("terrain document");
        let map = decode_source_map(
            &document,
            ResourceId::from_entry(&scope, &entry),
            entry.display(),
        )
        .expect("terrain source map");
        assert_eq!(map.source_entities, 64);
        assert_eq!(map.placements.len(), 64);
        assert!(
            map.placements
                .iter()
                .any(|placement| placement.position == [1888.0, 1120.0, 3.625])
        );
    }
}
