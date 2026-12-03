//! Diagnostic scene probe for world placement records.
//!
//! It loads a placements JSON, decodes each listed asset, places each instance
//! at its stored transform and renders one image.
//!
//! Placements JSON:
//!
//! ```json
//! {
//!   "assets": {
//!     "prop_am_chair_wicker_02c": "<path to .zft or .zdr>"
//!   },
//!   "instances": [
//!     {
//!       "asset": "prop_am_chair_wicker_02c",
//!       "position": [1883.45, 1170.86, 4.05],
//!       "rotation": [0.0, 0.0, -0.2117, 0.9773],
//!       "scale": [1.0, 1.0, 1.0]
//!     }
//!   ]
//! }
//! ```
//!
//! Rotation is the stored `(x, y, z, w)` quaternion. The stored value is the
//! inverse of the render orientation, so the default path conjugates it.
//! `--raw-rotation` renders the stored value unchanged.
//!
//! Usage:
//!   cargo run -p lforge-model --example world_scene -- \
//!     <placements.json> <output.png> [--game-root <dir>] [--raw-rotation] \
//!     [--target <x,y,z>] [--distance <m>] [--yaw <rad>] [--pitch <rad>] \
//!     [--zoom <factor>] [--size <WxH>]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use glam::{Mat4, Quat, Vec3};
use lforge_model::{self as model, TextureProvider, TextureReference, TextureResolution};
use lforge_renderer::{Background, OrbitCamera, Renderer};
use lforge_texture::StoreSet;
use serde_json::Value;

struct Stores(Option<std::sync::Arc<StoreSet>>);

impl TextureProvider for Stores {
    fn resolve(&self, reference: &TextureReference) -> TextureResolution {
        let Some(stores) = &self.0 else {
            return TextureResolution::Missing;
        };
        let candidates = stores.find(reference.key64);
        match candidates.as_slice() {
            [] => TextureResolution::Missing,
            [(store_index, texture_index)] => {
                let store = match stores.open(*store_index) {
                    Ok(store) => store,
                    Err(err) => return TextureResolution::Failed(err.to_string()),
                };
                let Some(info) = store.textures().get(*texture_index as usize) else {
                    return TextureResolution::Failed("the descriptor disappeared".into());
                };
                match store.level(
                    *texture_index,
                    0,
                    &std::sync::atomic::AtomicBool::new(false),
                ) {
                    Ok(level) => TextureResolution::Resolved(model::ResolvedTexture {
                        level,
                        source: info.dimensions().to_string(),
                    }),
                    Err(err) => TextureResolution::Failed(err.to_string()),
                }
            }
            _ => TextureResolution::Ambiguous(
                candidates
                    .iter()
                    .map(|(store_index, texture_index)| format!("{store_index}#{texture_index}"))
                    .collect(),
            ),
        }
    }
}

fn load(path: &Path, provider: &dyn TextureProvider) -> Result<lforge_scene::Scene, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let split = model::split_resource(&bytes)
        .ok_or_else(|| format!("{}: no graphics segment", path.display()))?
        .system_len;
    let (system, graphics) = bytes.split_at(split);
    if model::is_fragment(system, graphics) {
        model::decode_fragment(system, graphics, provider)
            .map(|fragment| fragment.scene)
            .map_err(|err| err.to_string())
    } else {
        model::decode(system, graphics, provider)
            .map(|decoded| decoded.scene)
            .map_err(|err| err.to_string())
    }
}

fn number(value: &Value, name: &str) -> Result<f32, String> {
    value
        .as_f64()
        .map(|value| value as f32)
        .ok_or_else(|| format!("{name} is not a number"))
}

fn vector<const N: usize>(value: &Value, name: &str) -> Result<[f32; N], String> {
    let array = value
        .as_array()
        .ok_or_else(|| format!("{name} is not an array"))?;
    if array.len() != N {
        return Err(format!("{name} needs {N} components"));
    }
    let mut output = [0.0; N];
    for (index, item) in array.iter().enumerate() {
        output[index] = number(item, name)?;
    }
    Ok(output)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let placements_path = PathBuf::from(args.next().ok_or("missing placements json")?);
    let output = PathBuf::from(args.next().ok_or("missing output png")?);
    let mut game_root = None;
    let mut raw_rotation = false;
    let mut target = None;
    let mut distance = None;
    let mut yaw = None;
    let mut pitch = None;
    let mut zoom = 1.0f32;
    let mut width = 1280u32;
    let mut height = 720u32;
    while let Some(argument) = args.next() {
        let argument = argument.to_string_lossy().into_owned();
        match argument.as_str() {
            "--game-root" => {
                game_root = Some(PathBuf::from(
                    args.next().ok_or("--game-root needs a path")?,
                ));
            }
            "--raw-rotation" => raw_rotation = true,
            "--zoom" => {
                zoom = args
                    .next()
                    .ok_or("--zoom needs a factor")?
                    .to_string_lossy()
                    .parse()?;
            }
            "--target" => {
                let text = args
                    .next()
                    .ok_or("--target needs x,y,z")?
                    .to_string_lossy()
                    .into_owned();
                let values: Vec<f32> = text
                    .split(',')
                    .map(|value| value.parse())
                    .collect::<Result<_, _>>()?;
                if values.len() != 3 {
                    return Err("--target needs x,y,z".into());
                }
                target = Some(Vec3::new(values[0], values[1], values[2]));
            }
            "--distance" => {
                distance = Some(
                    args.next()
                        .ok_or("--distance needs a value")?
                        .to_string_lossy()
                        .parse::<f32>()?,
                );
            }
            "--yaw" => {
                yaw = Some(
                    args.next()
                        .ok_or("--yaw needs a value")?
                        .to_string_lossy()
                        .parse::<f32>()?,
                );
            }
            "--pitch" => {
                pitch = Some(
                    args.next()
                        .ok_or("--pitch needs a value")?
                        .to_string_lossy()
                        .parse::<f32>()?,
                );
            }
            "--size" => {
                let text = args
                    .next()
                    .ok_or("--size needs WxH")?
                    .to_string_lossy()
                    .into_owned();
                let (w, h) = text.split_once('x').ok_or("--size needs WxH")?;
                width = w.parse()?;
                height = h.parse()?;
            }
            other => return Err(format!("unexpected argument {other}").into()),
        }
    }

    let text = std::fs::read_to_string(&placements_path)?;
    let document: Value = serde_json::from_str(&text)?;
    let assets = document["assets"].as_object().ok_or("missing assets")?;
    let instances = document["instances"]
        .as_array()
        .ok_or("missing instances")?;

    let stores = match &game_root {
        Some(root) => Some(std::sync::Arc::new(StoreSet::scan(
            &root.join("data").join("ttdb"),
        )?)),
        None => None,
    };
    let provider = Stores(stores);

    let mut cache: HashMap<String, lforge_scene::Scene> = HashMap::new();
    for (name, path) in assets {
        let path = path
            .as_str()
            .ok_or_else(|| format!("asset {name} path is not a string"))?;
        let scene = load(Path::new(path), &provider)?;
        println!(
            "asset {name}: {} meshes, {} materials, {} vertices, {} triangles, bounds {:?}",
            scene.meshes.len(),
            scene.materials.len(),
            scene.vertex_count(),
            scene.triangle_count(),
            scene.bounds
        );
        cache.insert(name.clone(), scene);
    }

    let mut scene = lforge_scene::Scene::new();
    let mut placed = 0usize;
    let mut skipped = 0usize;
    for instance in instances {
        let name = instance["asset"]
            .as_str()
            .ok_or("instance asset is not a string")?;
        let Some(source) = cache.get(name) else {
            skipped += 1;
            continue;
        };
        let position = vector::<3>(&instance["position"], "position")?;
        let rotation = vector::<4>(&instance["rotation"], "rotation")?;
        let scale = vector::<3>(&instance["scale"], "scale")?;
        let mut quaternion = Quat::from_xyzw(rotation[0], rotation[1], rotation[2], rotation[3]);
        if quaternion.length_squared() < 1e-6 {
            quaternion = Quat::IDENTITY;
        } else {
            quaternion = quaternion.normalize();
            if !raw_rotation {
                quaternion = quaternion.conjugate();
            }
        }
        let scale = Vec3::new(
            if scale[0].abs() < 1e-6 { 1.0 } else { scale[0] },
            if scale[1].abs() < 1e-6 { 1.0 } else { scale[1] },
            if scale[2].abs() < 1e-6 { 1.0 } else { scale[2] },
        );
        let transform =
            Mat4::from_scale_rotation_translation(scale, quaternion, Vec3::from(position));
        model::append_scene(&mut scene, source, transform);
        placed += 1;
    }
    scene.recompute_bounds();
    println!(
        "scene: {placed} instances, {skipped} skipped, {} meshes, {} materials, {} vertices, {} triangles, bounds {:?}",
        scene.meshes.len(),
        scene.materials.len(),
        scene.vertex_count(),
        scene.triangle_count(),
        scene.bounds
    );

    let mut renderer = Renderer::new()?;
    let gpu = renderer.upload_scene(&scene)?;
    let mut camera = OrbitCamera::framing(scene.bounds, width as f32 / height as f32);
    if let (Some(target), Some(distance)) = (target, distance) {
        camera.target = target;
        camera.distance = distance;
        camera.yaw = yaw.unwrap_or(camera.yaw);
        camera.pitch = pitch.unwrap_or(camera.pitch);
        camera.near = (distance * 0.01).clamp(0.01, 1.0);
        camera.far = distance * 100.0;
    } else {
        camera.zoom(zoom);
    }
    let frame = renderer.render(&gpu, &camera, width, height, Background::DARK)?;
    let image = image::RgbaImage::from_raw(width, height, frame.pixels)
        .ok_or("the frame size does not match its pixels")?;
    image.save(&output)?;
    println!("wrote {} ({}x{})", output.display(), width, height);
    Ok(())
}
