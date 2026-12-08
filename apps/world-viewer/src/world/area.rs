//! Production area request and material presentation policy.

use std::path::{Path, PathBuf};

use lforge_scene::Scene;
use lforge_world_runtime::{
    ContentSelection, DiscoveryLimits, MapTier, ProbeRequest, SceneFilter, SceneLimits, SceneProbe,
    WorldSceneRequest,
};
use serde::Deserialize;

const DEFAULT_PLACEMENT_SCOPE: &str =
    "levels/americas/map/environment/island_01/city/sb1/sb1_metadata.rpf";
const DEFAULT_TERRAIN_SCOPE: &str =
    "levels/americas/map/terrain/n01_e01_n04_e04/n01_e01_n04_e04_metadata.rpf";
const DEFAULT_CENTER: [f32; 3] = [1890.0, 1160.0, 4.8];
const DEFAULT_PLACEMENT_RADIUS: f32 = 8.0;
const DEFAULT_TERRAIN_RADIUS: f32 = 80.0;
const DEFAULT_MAP_BUDGET: usize = 6_144;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WorldViewerConfig {
    pub game_root: Option<PathBuf>,
    pub executable: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct AreaOverride {
    placement_scopes: Option<Vec<String>>,
    terrain_scopes: Option<Vec<String>>,
    center: Option<[f32; 3]>,
    placement_radius: Option<f32>,
    terrain_radius: Option<f32>,
    map_budget: Option<usize>,
    content: Option<ContentSelection>,
}

impl AreaOverride {
    fn apply(&self, mut area: AreaConfig, root: Option<&Path>) -> AreaConfig {
        if let Some(scopes) = &self.placement_scopes {
            area.placement_scopes = scopes
                .iter()
                .map(|scope| expand_scope(root, scope))
                .collect();
        }
        if let Some(scopes) = &self.terrain_scopes {
            area.terrain_scopes = scopes
                .iter()
                .map(|scope| expand_scope(root, scope))
                .collect();
        }
        if let Some(center) = self.center {
            area.center = center;
        }
        if let Some(radius) = self.placement_radius {
            area.placement_radius = radius;
        }
        if let Some(radius) = self.terrain_radius {
            area.terrain_radius = radius;
        }
        if let Some(budget) = self.map_budget {
            area.map_budget = budget;
        }
        if let Some(content) = &self.content {
            area.content = content.clone();
        }
        area
    }
}

fn expand_scope(root: Option<&Path>, scope: &str) -> String {
    let scope = scope.trim();
    if scope.is_empty() || scope.contains('!') {
        return scope.to_string();
    }
    match root {
        Some(root) => format!("{}!{scope}", root.join("levels.rpf").display()),
        None => scope.to_string(),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ConfigSource {
    command_line: Option<WorldViewerConfig>,
    area: AreaOverride,
    textures: bool,
    settings_path: Option<PathBuf>,
}

#[derive(Deserialize)]
struct StoredSettings {
    gta_directory: Option<PathBuf>,
    executable: Option<PathBuf>,
}

impl ConfigSource {
    pub(crate) fn from_args(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut game_root = None;
        let mut executable = None;
        let mut area = AreaOverride::default();
        let mut textures = false;
        let mut content_mode: Option<String> = None;
        let mut content_sets: Vec<String> = Vec::new();
        let mut args = args.into_iter();
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--game-root" => {
                    game_root = Some(PathBuf::from(
                        args.next().ok_or("--game-root needs a directory")?,
                    ))
                }
                "--executable" => {
                    executable = Some(PathBuf::from(
                        args.next().ok_or("--executable needs a file")?,
                    ))
                }
                "--placement-scope" => {
                    let value = args
                        .next()
                        .ok_or("--placement-scope needs a metadata scope")?;
                    area.placement_scopes
                        .get_or_insert_with(Vec::new)
                        .extend(parse_scopes(&value));
                }
                "--terrain-scope" => {
                    let value = args
                        .next()
                        .ok_or("--terrain-scope needs a metadata scope, or an empty string")?;
                    area.terrain_scopes
                        .get_or_insert_with(Vec::new)
                        .extend(parse_scopes(&value));
                }
                "--center" => {
                    let value = args.next().ok_or("--center needs x,y,z")?;
                    area.center = Some(parse_coordinate(&value)?);
                }
                "--placement-radius" => {
                    let value = args.next().ok_or("--placement-radius needs a number")?;
                    area.placement_radius = Some(
                        value
                            .parse()
                            .map_err(|_| "--placement-radius needs a number")?,
                    );
                }
                "--terrain-radius" => {
                    let value = args.next().ok_or("--terrain-radius needs a number")?;
                    area.terrain_radius = Some(
                        value
                            .parse()
                            .map_err(|_| "--terrain-radius needs a number")?,
                    );
                }
                "--content" => content_mode = Some(args.next().ok_or("--content needs a mode")?),
                "--content-set" => {
                    content_sets.push(args.next().ok_or("--content-set needs a name hash")?)
                }
                "--map-budget" => {
                    let value = args.next().ok_or("--map-budget needs a number")?;
                    area.map_budget =
                        Some(value.parse().map_err(|_| "--map-budget needs a number")?);
                }
                "--textures" => textures = true,
                other => return Err(format!("unexpected argument {other}")),
            }
        }
        area.content = content_selection(content_mode.as_deref(), &content_sets)?;
        Ok(Self {
            command_line: (game_root.is_some() || executable.is_some()).then_some(
                WorldViewerConfig {
                    game_root,
                    executable,
                },
            ),
            area,
            textures,
            settings_path: default_settings_path(),
        })
    }

    pub(crate) fn current(&self) -> WorldViewerConfig {
        if let Some(config) = &self.command_line {
            return config.clone();
        }
        let Some(path) = &self.settings_path else {
            return WorldViewerConfig::default();
        };
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<StoredSettings>(&bytes).ok())
            .map(|settings| WorldViewerConfig {
                game_root: settings.gta_directory,
                executable: settings.executable,
            })
            .unwrap_or_default()
    }

    pub(crate) fn area(&self, host: &WorldViewerConfig) -> AreaConfig {
        let base = AreaConfig::for_game_root(host.game_root.as_deref());
        self.area.apply(base, host.game_root.as_deref())
    }

    pub(crate) fn textures(&self) -> bool {
        self.textures
    }
}

fn default_settings_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|path| path.join("Leonida Forge").join("settings.json"))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AreaConfig {
    /// Every placement metadata archive the area spans. One archive holds the
    /// maps of one cell, so a bounded area that crosses a cell boundary names
    /// one scope per cell.
    pub placement_scopes: Vec<String>,
    pub terrain_scopes: Vec<String>,
    pub center: [f32; 3],
    pub placement_radius: f32,
    pub terrain_radius: f32,
    pub map_budget: usize,
    pub content: ContentSelection,
}

impl AreaConfig {
    pub(crate) fn for_game_root(root: Option<&Path>) -> Self {
        let scope = |suffix: &str| match root {
            Some(root) => format!("{}!{suffix}", root.join("levels.rpf").display()),
            None => String::new(),
        };
        Self {
            placement_scopes: vec![scope(DEFAULT_PLACEMENT_SCOPE)],
            terrain_scopes: vec![scope(DEFAULT_TERRAIN_SCOPE)],
            center: DEFAULT_CENTER,
            placement_radius: DEFAULT_PLACEMENT_RADIUS,
            terrain_radius: DEFAULT_TERRAIN_RADIUS,
            map_budget: DEFAULT_MAP_BUDGET,
            content: ContentSelection::Streamed,
        }
    }

    pub(crate) fn validated(self) -> Result<Self, String> {
        if !self
            .placement_scopes
            .iter()
            .any(|scope| !scope.trim().is_empty())
        {
            return Err("A placement metadata scope is required.".into());
        }
        if !self.center.iter().all(|value| value.is_finite()) {
            return Err("The area center must contain three finite numbers.".into());
        }
        for (label, radius) in [
            ("placement", self.placement_radius),
            ("terrain", self.terrain_radius),
        ] {
            if !radius.is_finite() || radius <= 0.0 || radius > 5_000.0 {
                return Err(format!(
                    "The {label} radius must be greater than zero and at most 5000."
                ));
            }
        }
        if self.map_budget == 0 {
            return Err("The map budget must be greater than zero.".into());
        }
        Ok(self)
    }

    pub(crate) fn build_request(
        &self,
        host: &WorldViewerConfig,
        textures: bool,
    ) -> Result<WorldSceneRequest, String> {
        let game_root = host
            .game_root
            .as_deref()
            .ok_or("No GTA VI folder is selected.")?;
        if !game_root.is_dir() {
            return Err("The selected GTA VI folder is not available.".into());
        }
        let executable = host
            .executable
            .clone()
            .ok_or("No GTA VI executable is selected.")?;
        if !executable.is_file() {
            return Err("The selected GTA VI executable is not available.".into());
        }
        let archive_root = game_root.join("levels.rpf");
        if !archive_root.is_file() {
            return Err("The selected GTA VI folder does not contain levels.rpf.".into());
        }
        let limits = DiscoveryLimits {
            max_depth: 8,
            max_archives: 4_096,
            max_maps: self.map_budget,
            max_decoded_bytes: 2 * 1024 * 1024 * 1024,
            max_support_decoded_bytes: 1024 * 1024 * 1024,
        };
        let probe = |archive: String, radius: f32, terrain: Option<bool>| SceneProbe {
            request: ProbeRequest {
                archive: PathBuf::from(archive),
                at: self.center,
                radius,
                executable: Some(executable.clone()),
                limits,
                content: self.content.clone(),
            },
            filter: SceneFilter {
                // Placement scopes keep every authored tier. A lowlands scope
                // can consist almost entirely of LOD placements, and hiding
                // them would present an empty world. Terrain is different:
                // only HD tiles are rendered so overlapping LOD tiles do not
                // duplicate the ground.
                tiers: match terrain {
                    Some(true) => vec![MapTier::Hd],
                    _ => Vec::new(),
                },
                terrain,
                ..SceneFilter::default()
            },
        };
        let mut probes: Vec<SceneProbe> = self
            .placement_scopes
            .iter()
            .filter(|scope| !scope.trim().is_empty())
            .map(|scope| {
                probe(
                    expand_scope(Some(game_root), scope),
                    self.placement_radius,
                    None,
                )
            })
            .collect();
        probes.extend(
            self.terrain_scopes
                .iter()
                .filter(|scope| !scope.trim().is_empty())
                .map(|scope| {
                    probe(
                        expand_scope(Some(game_root), scope),
                        self.terrain_radius,
                        Some(true),
                    )
                }),
        );
        Ok(WorldSceneRequest {
            probes,
            archive_root,
            executable,
            max_asset_bytes: 64 * 1024 * 1024,
            max_decoded_bytes: 1024 * 1024 * 1024,
            texture_root: textures.then(|| game_root.to_path_buf()),
            scene_limits: SceneLimits::default(),
        })
    }
}

/// Replaces every texture binding on a private scene clone with a neutral
/// material. The runtime's authored scene remains untouched and no unresolved
/// texture is presented as resolved.
pub(crate) fn neutral_scene(mut scene: Scene) -> Scene {
    for material in &mut scene.materials {
        material.diffuse = None;
        material.normal = None;
        material.specular = None;
        material.bindings.clear();
        material.missing_texture = false;
        material.base_color = [0.72, 0.72, 0.74, 1.0];
        material.metallic = 0.0;
        material.roughness = 0.72;
        material.emissive = 0.0;
    }
    scene.textures.clear();
    scene
}

/// Resolves the optional content flags into one typed selection.
pub(crate) fn content_selection(
    mode: Option<&str>,
    sets: &[String],
) -> Result<Option<ContentSelection>, String> {
    let mut names = Vec::new();
    for text in sets {
        let text = text.trim();
        let (digits, radix) = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            Some(digits) => (digits, 16),
            None => (text, 10),
        };
        let value = u32::from_str_radix(digits, radix)
            .map_err(|_| "--content-set needs a 32-bit name hash".to_string())?;
        if !names.contains(&value) {
            names.push(value);
        }
    }
    let mode = match mode {
        Some(mode) => mode.trim().to_ascii_lowercase(),
        None if names.is_empty() => return Ok(None),
        None => "sets".to_string(),
    };
    match (mode.as_str(), names.is_empty()) {
        ("all", true) => Ok(Some(ContentSelection::All)),
        ("all", false) => Err("--content all already includes every map".into()),
        ("streamed", true) => Ok(Some(ContentSelection::Streamed)),
        ("streamed", false) | ("sets", false) => Ok(Some(ContentSelection::Sets(names))),
        ("sets", true) => Err("--content sets needs at least one --content-set".into()),
        _ => Err("--content needs streamed, all or sets".into()),
    }
}

/// Splits a scope field into the metadata archives it names.
///
/// One archive holds the maps of one cell, so a bounded area that crosses a
/// cell boundary names one scope per cell. Both the comma and the newline
/// separate entries, so a long list stays readable in the field.
pub(crate) fn parse_scopes(text: &str) -> Vec<String> {
    text.split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .map(str::to_string)
        .collect()
}

/// The text a scope field shows for a scope list.
pub(crate) fn format_scopes(scopes: &[String]) -> String {
    scopes.join(", ")
}

pub(crate) fn parse_coordinate(text: &str) -> Result<[f32; 3], String> {
    let values: Vec<f32> = text
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| "Enter three numbers as x,y,z.".to_string())?;
    if values.len() != 3 || !values.iter().all(|value| value.is_finite()) {
        return Err("Enter three finite numbers as x,y,z.".into());
    }
    Ok([values[0], values[1], values[2]])
}

#[cfg(test)]
mod tests {
    use lforge_scene::{
        Material, Mesh, Primitive, Texture, TextureBinding, TextureFormat, TextureSemantic, Vertex,
    };

    use super::*;

    #[test]
    fn content_flags_resolve_to_one_selection() {
        assert_eq!(content_selection(None, &[]).unwrap(), None);
        assert_eq!(
            content_selection(Some("all"), &[]).unwrap(),
            Some(ContentSelection::All)
        );
        assert_eq!(
            content_selection(Some("streamed"), &[]).unwrap(),
            Some(ContentSelection::Streamed)
        );
        assert_eq!(
            content_selection(None, &["0x1f4a8613".to_string()]).unwrap(),
            Some(ContentSelection::Sets(vec![0x1F4A_8613]))
        );
        assert_eq!(
            content_selection(Some("streamed"), &["524977683".to_string()]).unwrap(),
            Some(ContentSelection::Sets(vec![0x1F4A_8613]))
        );
        assert!(content_selection(Some("all"), &["1".to_string()]).is_err());
        assert!(content_selection(Some("sets"), &[]).is_err());
        assert!(content_selection(Some("bogus"), &[]).is_err());
        assert!(content_selection(Some("streamed"), &["zz".to_string()]).is_err());
    }

    fn temporary_game() -> (tempfile::TempDir, WorldViewerConfig) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("game");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("levels.rpf"), b"not an archive in this unit test").unwrap();
        let executable = root.join("game.exe");
        std::fs::write(&executable, b"synthetic executable").unwrap();
        (
            temp,
            WorldViewerConfig {
                game_root: Some(root),
                executable: Some(executable),
            },
        )
    }

    #[test]
    fn default_area_has_no_model_or_tile_selection() {
        let area = AreaConfig::for_game_root(Some(Path::new(r"C:\games\GTA VI")));
        assert!(area.placement_scopes[0].contains("sb1_metadata.rpf"));
        assert!(area.terrain_scopes[0].contains("n01_e01_n04_e04_metadata.rpf"));
        assert_eq!(area.center, DEFAULT_CENTER);
    }

    #[test]
    fn request_uses_hd_tiers_and_keeps_terrain_optional() {
        let (_temp, host) = temporary_game();
        let area = AreaConfig::for_game_root(host.game_root.as_deref());
        let request = area.build_request(&host, false).unwrap();
        assert_eq!(request.probes.len(), 2);
        assert!(request.probes[0].filter.tiers.is_empty());
        assert_eq!(request.probes[0].filter.terrain, None);
        assert_eq!(request.probes[0].request.limits.max_archives, 4_096);
        // The default budget covers a whole native city scope; the largest\n        // single built-up scope holds 5,761 placement maps.\n        assert_eq!(request.probes[0].request.limits.max_maps, 6_144);
        assert_eq!(request.probes[1].filter.tiers, vec![MapTier::Hd]);
        assert_eq!(request.probes[1].filter.terrain, Some(true));
        assert!(request.texture_root.is_none());
        assert_eq!(
            request.probes[0].request.content,
            ContentSelection::Streamed
        );

        let mut without_terrain = area;
        without_terrain.terrain_scopes.clear();
        let request = without_terrain.build_request(&host, true).unwrap();
        assert_eq!(request.probes.len(), 1);
        assert_eq!(request.texture_root, host.game_root.clone());
    }

    #[test]
    fn every_named_scope_becomes_one_probe() {
        let (_temp, host) = temporary_game();
        let mut area = AreaConfig::for_game_root(host.game_root.as_deref());
        // A scope that already names its archive root is used as written.
        area.placement_scopes
            .push("levels.rpf!next/cell.rpf".into());
        area.terrain_scopes
            .push("levels.rpf!next/terrain.rpf".into());
        let request = area.build_request(&host, false).unwrap();
        assert_eq!(request.probes.len(), 4);
        assert_eq!(
            request.probes[0].request.archive.to_string_lossy(),
            area.placement_scopes[0]
        );
        assert_eq!(
            request.probes[1].request.archive.to_string_lossy(),
            area.placement_scopes[1]
        );
        assert_eq!(request.probes[1].filter.terrain, None);
        assert_eq!(request.probes[1].request.radius, area.placement_radius);
        assert_eq!(
            request.probes[2].request.archive.to_string_lossy(),
            area.terrain_scopes[0]
        );
        assert_eq!(
            request.probes[3].request.archive.to_string_lossy(),
            area.terrain_scopes[1]
        );
        assert_eq!(request.probes[3].filter.terrain, Some(true));
        assert_eq!(request.probes[3].request.radius, area.terrain_radius);
        // An empty scope entry is not a probe.
        area.placement_scopes.push("  ".into());
        assert_eq!(area.build_request(&host, false).unwrap().probes.len(), 4);
    }

    #[test]
    fn content_selection_reaches_every_probe() {
        let (_temp, host) = temporary_game();
        let mut area = AreaConfig::for_game_root(host.game_root.as_deref());
        area.content = ContentSelection::Sets(vec![0x1F4A_8613]);
        let request = area.build_request(&host, false).unwrap();
        for probe in &request.probes {
            assert_eq!(
                probe.request.content,
                ContentSelection::Sets(vec![0x1F4A_8613])
            );
        }

        let source =
            ConfigSource::from_args(["--content-set".to_string(), "0x1f4a8613".to_string()])
                .unwrap();
        let area = source.area(&host);
        assert_eq!(area.content, ContentSelection::Sets(vec![0x1F4A_8613]));
    }

    #[test]
    fn the_map_budget_override_reaches_the_probes() {
        let (_temp, host) = temporary_game();
        let mut area = AreaConfig::for_game_root(host.game_root.as_deref());
        assert_eq!(area.map_budget, 6_144);
        area.map_budget = 3_200;
        let request = area.build_request(&host, false).unwrap();
        assert_eq!(request.probes[0].request.limits.max_maps, 3_200);
        assert!(area.clone().validated().is_ok());

        let source =
            ConfigSource::from_args(["--map-budget".to_string(), "3200".to_string()]).unwrap();
        assert_eq!(source.area(&host).map_budget, 3_200);
        assert!(ConfigSource::from_args(["--map-budget".to_string(), "zero".to_string()]).is_err());
    }

    #[test]
    fn command_line_paths_take_precedence_over_stored_settings() {
        let source = ConfigSource::from_args([
            "--game-root".to_string(),
            "C:/game".to_string(),
            "--executable".to_string(),
            "C:/game/game.exe".to_string(),
        ])
        .unwrap();
        let config = source.current();
        assert_eq!(config.game_root, Some(PathBuf::from("C:/game")));
        assert_eq!(config.executable, Some(PathBuf::from("C:/game/game.exe")));
    }

    #[test]
    fn command_line_area_overrides_the_default_scope() {
        let source = ConfigSource::from_args([
            "--game-root".to_string(),
            "C:/game".to_string(),
            "--executable".to_string(),
            "C:/game/game.exe".to_string(),
            "--placement-scope".to_string(),
            "levels/custom/metadata.rpf".to_string(),
            "--terrain-scope".to_string(),
            String::new(),
            "--center".to_string(),
            "-1.5, 2, 3.25".to_string(),
            "--placement-radius".to_string(),
            "200".to_string(),
            "--terrain-radius".to_string(),
            "80".to_string(),
            "--textures".to_string(),
        ])
        .unwrap();
        let area = source.area(&source.current());
        assert_eq!(
            area.placement_scopes,
            [format!(
                "{}!levels/custom/metadata.rpf",
                Path::new("C:/game").join("levels.rpf").display()
            )]
        );
        assert!(area.terrain_scopes.is_empty());
        assert_eq!(area.center, [-1.5, 2.0, 3.25]);
        assert_eq!(area.placement_radius, 200.0);
        assert_eq!(area.terrain_radius, 80.0);
        assert!(source.textures());
    }

    #[test]
    fn missing_installation_is_a_clear_error() {
        let area = AreaConfig::for_game_root(None);
        let error = area
            .build_request(&WorldViewerConfig::default(), false)
            .unwrap_err();
        assert!(error.contains("folder"));
    }

    #[test]
    fn coordinates_and_radii_are_validated() {
        assert_eq!(parse_coordinate("1, 2, 3").unwrap(), [1.0, 2.0, 3.0]);
        assert_eq!(parse_coordinate("1 2 3").unwrap(), [1.0, 2.0, 3.0]);
        assert!(parse_coordinate("1,2").is_err());
        assert!(parse_coordinate("1,NaN,3").is_err());
        let area = AreaConfig {
            placement_scopes: vec!["x!y".into()],
            terrain_scopes: Vec::new(),
            center: [0.0; 3],
            placement_radius: 0.0,
            terrain_radius: 1.0,
            map_budget: DEFAULT_MAP_BUDGET,
            content: ContentSelection::Streamed,
        };
        assert!(area.validated().is_err());
    }

    #[test]
    fn a_scope_list_is_split_on_commas_and_newlines() {
        assert_eq!(
            parse_scopes("a.rpf, b.rpf\nc.rpf"),
            vec![
                "a.rpf".to_string(),
                "b.rpf".to_string(),
                "c.rpf".to_string()
            ]
        );
        assert_eq!(parse_scopes("  "), Vec::<String>::new());
        assert_eq!(format_scopes(&parse_scopes("a.rpf,b.rpf")), "a.rpf, b.rpf");
        let source = ConfigSource::from_args([
            "--placement-scope".to_string(),
            "a.rpf,b.rpf".to_string(),
            "--placement-scope".to_string(),
            "c.rpf".to_string(),
        ])
        .unwrap();
        let area = source.area(&WorldViewerConfig::default());
        assert_eq!(area.placement_scopes.len(), 3);
    }

    #[test]
    fn neutral_presentation_keeps_geometry_but_clears_texture_bindings() {
        let scene = || Scene {
            textures: vec![Texture {
                name: "source".into(),
                width: 1,
                height: 1,
                format: TextureFormat::Rgba8Unorm,
                source_mip_levels: 1,
                data: vec![255; 4],
                source: String::new(),
            }],
            materials: vec![Material {
                diffuse: Some(0),
                normal: Some(0),
                specular: Some(0),
                bindings: vec![TextureBinding {
                    parameter: 1,
                    texture: 0,
                    semantic: TextureSemantic::Diffuse,
                }],
                ..Material::default()
            }],
            meshes: vec![{
                let mut mesh = Mesh::new("mesh");
                mesh.primitives.push(Primitive {
                    material: 0,
                    vertices: vec![Vertex {
                        position: [0.0; 3],
                        normal: [0.0, 0.0, 1.0],
                        tangent: None,
                        uv0: [0.0; 2],
                        uv1: None,
                        color: [1.0; 4],
                    }],
                    indices: vec![0],
                });
                mesh
            }],
            ..Scene::default()
        };
        let authored = scene();
        let neutral = neutral_scene(authored.clone());
        assert_eq!(neutral.meshes.len(), 1);
        assert!(neutral.textures.is_empty());
        let material = &neutral.materials[0];
        assert_eq!(material.diffuse, None);
        assert_eq!(material.normal, None);
        assert_eq!(material.specular, None);
        assert!(material.bindings.is_empty());
        assert!(!material.missing_texture);
        assert_eq!(authored.textures.len(), 1);
        assert_eq!(authored.materials[0].diffuse, Some(0));
    }
}
