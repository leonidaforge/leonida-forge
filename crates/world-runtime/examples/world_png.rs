//! Loads one bounded world scene from the installed game and writes a PNG.
//!
//! This is the diagnostic companion to the desktop viewer. It shares the same
//! runtime loader and renderer path, so a scene that renders here is the scene
//! the interactive window receives.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lforge_renderer::{Background, OrbitCamera, Renderer};
use lforge_world::{DiscoveryLimits, ProbeRequest};
use lforge_world_runtime::{SceneFilter, SceneProbe, WorldSceneRequest, load};
use serde::Deserialize;

#[derive(Deserialize)]
struct Spec {
    probes: Vec<SpecProbe>,
}

#[derive(Deserialize)]
struct SpecProbe {
    archive: String,
    at: [f32; 3],
    radius: f32,
    #[serde(default)]
    filter: SpecFilter,
}

#[derive(Deserialize, Default)]
struct SpecFilter {
    #[serde(default)]
    archetype_names: Vec<String>,
    #[serde(default)]
    positions: Vec<[f32; 3]>,
}

struct Options {
    game_root: PathBuf,
    spec: Option<PathBuf>,
    archive: Option<String>,
    at: [f32; 3],
    radius: f32,
    archetypes: Vec<String>,
    positions: Vec<[f32; 3]>,
    output: PathBuf,
    width: u32,
    height: u32,
    max_asset_bytes: u64,
    max_decoded_bytes: u64,
    cancel_after_ms: Option<u64>,
    scene_limits: lforge_world_runtime::SceneLimits,
    map_budget: usize,
    archive_budget: usize,
    support_budget: u64,
    textures: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_options()?;
    let executable = options.game_root.join("game_scarlett_master.exe");
    let archive_root = options.game_root.join("levels.rpf");
    let limits = DiscoveryLimits {
        max_archives: options.archive_budget,
        max_maps: options.map_budget,
        max_support_decoded_bytes: options.support_budget,
        ..DiscoveryLimits::default()
    };

    let probes = match &options.spec {
        Some(path) => {
            let text = std::fs::read_to_string(path)?;
            let spec: Spec = serde_json::from_str(&text)?;
            spec.probes
                .into_iter()
                .map(|probe| SceneProbe {
                    request: ProbeRequest {
                        archive: PathBuf::from(probe.archive),
                        at: probe.at,
                        radius: probe.radius,
                        executable: Some(executable.clone()),
                        limits,
                        content: lforge_world::ContentSelection::Streamed,
                    },
                    filter: SceneFilter {
                        archetype_names: probe.filter.archetype_names,
                        positions: probe.filter.positions,
                        ..SceneFilter::default()
                    },
                })
                .collect()
        }
        None => vec![SceneProbe {
            request: ProbeRequest {
                archive: PathBuf::from(
                    options
                        .archive
                        .clone()
                        .ok_or("--archive or --spec is required")?,
                ),
                at: options.at,
                radius: options.radius,
                executable: Some(executable.clone()),
                limits,
                content: lforge_world::ContentSelection::Streamed,
            },
            filter: SceneFilter {
                archetype_names: options.archetypes.clone(),
                positions: options.positions.clone(),
                ..SceneFilter::default()
            },
        }],
    };

    let request = WorldSceneRequest {
        probes,
        archive_root,
        executable,
        max_asset_bytes: options.max_asset_bytes,
        max_decoded_bytes: options.max_decoded_bytes,
        texture_root: options.textures.then(|| options.game_root.clone()),
        scene_limits: options.scene_limits,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(delay) = options.cancel_after_ms {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(delay));
            cancel.store(true, Ordering::Relaxed);
        });
    }
    let loaded = load(&request, &cancel)?;
    for report in &loaded.reports {
        println!(
            "probe {}: status {}, {} placements, {} resolved assets, {} terrain tiles",
            report.scope,
            report.status.name(),
            report.placements.len(),
            report.summary.resolved_assets,
            report.summary.terrain_tiles
        );
    }
    println!(
        "scene: {} selected, {} placed, {} unique assets, {} dictionary skipped, {} unresolved skipped, {} assets skipped",
        loaded.counts.selected,
        loaded.counts.placed,
        loaded.counts.unique_assets,
        loaded.counts.skipped_dictionary,
        loaded.counts.skipped_unresolved,
        loaded.counts.skipped_asset
    );
    println!(
        "geometry: {} meshes, {} materials, {} texture slots, {} vertices, {} triangles, bounds {:?}",
        loaded.counts.scene_meshes,
        loaded.counts.scene_materials,
        loaded.counts.scene_textures,
        loaded.counts.scene_vertices,
        loaded.counts.scene_triangles,
        loaded.scene.bounds
    );
    println!(
        "budget: {} / {} decoded bytes ({} asset, {} texture), {} cache hits, {} unique payloads",
        loaded.budget.decoded_bytes,
        loaded.budget.limit,
        loaded.budget.asset_bytes,
        loaded.budget.texture_bytes,
        loaded.budget.cache_hits,
        loaded.budget.unique_payloads
    );
    if let Some(textures) = loaded.textures {
        println!(
            "textures: {} lookups, {} resolved, {} unique, {} missing, {} failed, {} ambiguous, {} bytes",
            textures.lookups,
            textures.resolved,
            textures.unique,
            textures.missing,
            textures.failed,
            textures.ambiguous,
            textures.bytes
        );
    }
    for diagnostic in loaded.diagnostics.iter().take(20) {
        println!("diagnostic: {diagnostic}");
    }

    let mut renderer = Renderer::new()?;
    let gpu = renderer.upload_scene(&loaded.scene)?;
    let camera = OrbitCamera::framing(
        loaded.scene.bounds,
        options.width as f32 / options.height as f32,
    );
    let frame = renderer.render(
        &gpu,
        &camera,
        options.width,
        options.height,
        Background::DARK,
    )?;
    let image = image::RgbaImage::from_raw(options.width, options.height, frame.pixels)
        .ok_or("the frame size does not match its pixels")?;
    image.save(&options.output)?;
    println!(
        "wrote {} ({}x{})",
        options.output.display(),
        options.width,
        options.height
    );
    Ok(())
}

fn parse_options() -> Result<Options, Box<dyn std::error::Error>> {
    let mut options = Options {
        game_root: std::env::var_os("GTA6_ROOT")
            .map(PathBuf::from)
            .unwrap_or_default(),
        spec: None,
        archive: None,
        at: [0.0, 0.0, 0.0],
        radius: 40.0,
        archetypes: Vec::new(),
        positions: Vec::new(),
        output: PathBuf::from("world.png"),
        width: 1280,
        height: 720,
        max_asset_bytes: 64 * 1024 * 1024,
        max_decoded_bytes: 1024 * 1024 * 1024,
        cancel_after_ms: None,
        scene_limits: lforge_world_runtime::SceneLimits::default(),
        map_budget: 256,
        archive_budget: 4096,
        support_budget: 256 * 1024 * 1024,
        textures: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--game-root" => {
                options.game_root = args.next().ok_or("--game-root needs a path")?.into()
            }
            "--spec" => options.spec = Some(args.next().ok_or("--spec needs a path")?.into()),
            "--archive" => options.archive = Some(args.next().ok_or("--archive needs a path")?),
            "--at" => options.at = vector3(&args.next().ok_or("--at needs x,y,z")?)?,
            "--radius" => options.radius = args.next().ok_or("--radius needs a value")?.parse()?,
            "--archetype" => options
                .archetypes
                .push(args.next().ok_or("--archetype needs a name")?),
            "--position" => options
                .positions
                .push(vector3(&args.next().ok_or("--position needs x,y,z")?)?),
            "--out" => options.output = args.next().ok_or("--out needs a path")?.into(),
            "--size" => {
                let text = args.next().ok_or("--size needs WxH")?;
                let (width, height) = text.split_once('x').ok_or("--size needs WxH")?;
                options.width = width.parse()?;
                options.height = height.parse()?;
            }
            "--asset-budget" => {
                options.max_asset_bytes =
                    args.next().ok_or("--asset-budget needs bytes")?.parse()?
            }
            "--decoded-budget" => {
                options.max_decoded_bytes =
                    args.next().ok_or("--decoded-budget needs bytes")?.parse()?
            }
            "--max-instances" => {
                options.scene_limits.max_instances = args
                    .next()
                    .ok_or("--max-instances needs a count")?
                    .parse()?
            }
            "--cancel-after-ms" => {
                options.cancel_after_ms = Some(
                    args.next()
                        .ok_or("--cancel-after-ms needs milliseconds")?
                        .parse()?,
                )
            }
            "--map-budget" => {
                options.map_budget = args.next().ok_or("--map-budget needs a count")?.parse()?
            }
            "--archive-budget" => {
                options.archive_budget = args
                    .next()
                    .ok_or("--archive-budget needs a count")?
                    .parse()?
            }
            "--support-budget" => {
                options.support_budget =
                    args.next().ok_or("--support-budget needs bytes")?.parse()?
            }
            "--textures" => options.textures = true,
            other => return Err(format!("unexpected argument {other}").into()),
        }
    }
    if !options.game_root.is_dir() {
        return Err(format!("game root does not exist: {}", options.game_root.display()).into());
    }
    Ok(options)
}

fn vector3(text: &str) -> Result<[f32; 3], Box<dyn std::error::Error>> {
    let mut values = text.split(',').map(str::trim).map(str::parse::<f32>);
    let value = [
        values.next().ok_or("missing x")??,
        values.next().ok_or("missing y")??,
        values.next().ok_or("missing z")??,
    ];
    if values.next().is_some() {
        return Err("expected exactly three components".into());
    }
    Ok(value)
}
