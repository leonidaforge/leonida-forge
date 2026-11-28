//! An external consumer of the animation decoding, binding and sampling API.
//!
//! The example reads bytes, not archives, and carries no game path. It decodes
//! one clip dictionary, enumerates its clips, decodes the animation a chosen
//! clip binds, binds the animation's tracks to a decoded skeleton, samples
//! poses and optionally renders them through the shared CPU and GPU skinning
//! path.
//!
//! ```text
//! animation-consumer --animation <file> [--list-clips] [--clip <name|hash>]
//!                    [--model <file>] [--member <index>] [--list-tracks]
//!                    [--time <t[,t...]>] [--rule stored|smooth]
//!                    [--outside reject|clamp|loop] [--render <directory>]
//!                    [--compare] [--include-inferred]
//! ```

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use glam::Vec3;
use lforge_animation::{Clip, SamplePolicy, SampleRule, Sampler, TimeOutside};
use lforge_model::NoTextures;
use lforge_rage9::clip::{self, Dictionary};
use lforge_renderer::{Background, GpuScene, OrbitCamera, Overlay, Renderer, SkinProbeVertex};
use lforge_scene::{
    DeformationPolicy, Pose, Scene, Skeleton, SkinningMatrices, deform_primitive_with,
};

struct Options {
    animation: PathBuf,
    model: Option<PathBuf>,
    member: Option<usize>,
    system_length: Option<usize>,
    clip: Option<String>,
    list_clips: bool,
    list_tracks: bool,
    times: Vec<f32>,
    rule: SampleRule,
    outside: TimeOutside,
    render: Option<PathBuf>,
    compare: bool,
    include_inferred: bool,
    timings: bool,
}

fn usage() -> String {
    [
        "usage: animation-consumer --animation <file> [options]",
        "",
        "--animation <file>      decoded clip dictionary bytes, as `lforge archive extract` writes",
        "--model <file>          decoded model bytes whose skeleton the clip binds to",
        "--member <index>        decode one drawable-dictionary member of the model",
        "--system-length <bytes> the model's system-segment length, when the boundary is ambiguous",
        "--clip <name|hash>      clip to sample; default: the first clip with an animation",
        "--list-clips            list every clip and its bindings",
        "--list-tracks           list the track targets and their resolution",
        "--time <t[,t...]>       times to sample, seconds; default: first, two interior, last",
        "--rule <stored|smooth>  stored sample evaluation (default) or interpolated",
        "--outside <reject|clamp|loop>",
        "                        how a time outside the clip is handled; default: reject",
        "--render <directory>    write authored, sampled, overlay and skeleton-only images",
        "--compare               compare the GPU skinning probe with the CPU reference",
        "--timings               report the time each stage takes",
        "--include-inferred      also deform inferred single-bone associations",
    ]
    .join("\n")
}

fn parse(
    options: &mut Options,
    args: &mut std::iter::Peekable<impl Iterator<Item = String>>,
) -> Result<(), String> {
    let Some(flag) = args.next() else {
        return Ok(());
    };
    match flag.as_str() {
        "--animation" => {
            options.animation = PathBuf::from(args.next().ok_or("--animation needs a file")?);
        }
        "--model" => {
            options.model = Some(PathBuf::from(args.next().ok_or("--model needs a file")?))
        }
        "--member" => {
            let value = args.next().ok_or("--member needs an index")?;
            options.member = Some(
                value
                    .parse()
                    .map_err(|_| format!("not an index: {value}"))?,
            );
        }
        "--system-length" => {
            let value = args.next().ok_or("--system-length needs a byte count")?;
            let parsed = value
                .strip_prefix("0x")
                .and_then(|hex| usize::from_str_radix(hex, 16).ok())
                .or_else(|| value.parse().ok())
                .ok_or_else(|| format!("not a byte count: {value}"))?;
            options.system_length = Some(parsed);
        }
        "--clip" => options.clip = Some(args.next().ok_or("--clip needs a name or hash")?),
        "--list-clips" => options.list_clips = true,
        "--list-tracks" => options.list_tracks = true,
        "--time" => {
            let value = args.next().ok_or("--time needs a list")?;
            options.times = value
                .split(',')
                .map(|part| part.trim().parse::<f32>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "--time needs comma-separated numbers".to_string())?;
        }
        "--rule" => {
            let value = args.next().ok_or("--rule needs a value")?;
            options.rule = match value.as_str() {
                "stored" => SampleRule::Stored,
                "smooth" => SampleRule::Smooth,
                other => return Err(format!("unknown rule {other}")),
            };
        }
        "--outside" => {
            let value = args.next().ok_or("--outside needs a value")?;
            options.outside = match value.as_str() {
                "reject" => TimeOutside::Reject,
                "clamp" => TimeOutside::Clamp,
                "loop" => TimeOutside::Loop,
                other => return Err(format!("unknown outside policy {other}")),
            };
        }
        "--render" => {
            options.render = Some(PathBuf::from(
                args.next().ok_or("--render needs a directory")?,
            ));
        }
        "--compare" => options.compare = true,
        "--include-inferred" => options.include_inferred = true,
        "--timings" => options.timings = true,
        "-h" | "--help" => return Err(usage()),
        other => return Err(format!("unknown option {other}\n\n{}", usage())),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// The system segment of a decoded resource.
fn system_segment(bytes: &[u8]) -> Option<&[u8]> {
    if let Some(split) = lforge_model::split_resource(bytes) {
        return Some(&bytes[..split.system_len]);
    }
    let map = lforge_rage9::resource::page_map_offset(bytes)? as usize;
    (bytes.get(map + 9) == Some(&0)).then_some(bytes)
}

fn run() -> Result<(), String> {
    let mut options = Options {
        animation: PathBuf::new(),
        model: None,
        member: None,
        system_length: None,
        clip: None,
        list_clips: false,
        list_tracks: false,
        times: Vec::new(),
        rule: SampleRule::Stored,
        outside: TimeOutside::Reject,
        render: None,
        compare: false,
        include_inferred: false,
        timings: false,
    };
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().is_none() {
        return Err(usage());
    }
    while args.peek().is_some() {
        parse(&mut options, &mut args)?;
    }
    if options.animation.as_os_str().is_empty() {
        return Err(format!("--animation is required\n\n{}", usage()));
    }

    let bytes = std::fs::read(&options.animation)
        .map_err(|err| format!("{}: {err}", options.animation.display()))?;
    let system = system_segment(&bytes)
        .ok_or("the animation file does not hold a system segment this decoder reads")?;
    let started = std::time::Instant::now();
    let dictionary = clip::read_dictionary(system).map_err(|err| format!("dictionary: {err}"))?;
    let dictionary_time = started.elapsed();
    report_dictionary(&dictionary);
    if options.list_clips {
        list_clips(&dictionary);
    }
    if dictionary.clips.is_empty() {
        return Err("the dictionary holds no clip".into());
    }
    let index = select_clip(&dictionary, options.clip.as_deref())?;
    let clip_entry = &dictionary.clips[index];
    if !clip_entry.sampling_eligible() {
        return Err(format!(
            "clip {index} ({}) has no animation this decoder can sample; form {}",
            clip_entry.name.as_deref().unwrap_or("unnamed"),
            clip_entry.form.name()
        ));
    }
    let animation_ref = clip_entry
        .bindings
        .iter()
        .find(|binding| binding.animation.is_some())
        .and_then(|binding| {
            dictionary
                .animations
                .iter()
                .find(|animation| animation.at == binding.animation.unwrap())
        })
        .ok_or("the clip's binding names no animation the dictionary holds")?;
    let started = std::time::Instant::now();
    let animation = clip::read_animation(system, animation_ref.at, animation_ref.key)
        .map_err(|err| format!("animation: {err}"))?;
    let animation_time = started.elapsed();
    report_animation(&animation);
    let started = std::time::Instant::now();
    let clip = Clip::from_native(&animation).map_err(|err| format!("clip: {err}"))?;
    let clip_time = started.elapsed();
    report_clip(&clip);

    let policy = DeformationPolicy {
        include_inferred: options.include_inferred,
    };
    let mut scene_and_skeleton: Option<(Scene, Skeleton)> = None;
    if let Some(path) = &options.model {
        let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
        let split = match options.system_length {
            Some(len) if len <= bytes.len() => lforge_model::ResourceSplit {
                system_len: len,
                support: 0,
            },
            Some(len) => {
                return Err(format!(
                    "--system-length {len} exceeds {} bytes",
                    bytes.len()
                ));
            }
            None => lforge_model::split_resource(&bytes).ok_or_else(|| {
                let reason = lforge_model::split_resource_reason(&bytes)
                    .err()
                    .map(|problem| problem.describe())
                    .unwrap_or_default();
                format!("the model does not split into a system and a graphics segment: {reason}")
            })?,
        };
        let (system, graphics) = bytes.split_at(split.system_len);
        let scene = match options.member {
            Some(index) => {
                lforge_model::decode_dictionary_member(system, graphics, index, &NoTextures)
                    .map_err(|err| format!("member {index}: {err}"))?
                    .scene
            }
            None => {
                lforge_model::decode(system, graphics, &NoTextures)
                    .map_err(|err| format!("{err}"))?
                    .scene
            }
        };
        let skeleton = scene
            .skeleton
            .clone()
            .ok_or("the decoded model carries no skeleton")?;
        println!(
            "model: {} bone(s), {} root(s), {} primitive(s), {} deformable under the {} policy",
            skeleton.bones.len(),
            skeleton.roots.len(),
            scene
                .meshes
                .iter()
                .map(|mesh| mesh.primitives.len())
                .sum::<usize>(),
            scene.deformable_primitive_count_under(policy),
            if options.include_inferred {
                "inferred-inclusive"
            } else {
                "explicit-only"
            }
        );
        scene_and_skeleton = Some((scene, skeleton));
    }
    let Some((scene, skeleton)) = scene_and_skeleton else {
        println!("no --model given, so no binding or pose is evaluated");
        return Ok(());
    };

    let sampler = Sampler::new(&clip, &skeleton);
    if options.timings {
        println!(
            "timings: dictionary {dictionary_time:?}, animation decode {animation_time:?}, clip copy {clip_time:?}"
        );
    }
    let binding = sampler.binding();
    println!(
        "binding: namespace {:?}, {} of {} track(s) resolved, {} unresolved, {} ambiguous, {} duplicate",
        binding.namespace,
        binding.resolved(),
        clip.tracks.len(),
        binding.unresolved.len(),
        binding.ambiguous.len(),
        binding.duplicate_bones.len()
    );
    println!(
        "binding provenance: {} bone name hash match(es), {} mismatch(es), {} bone(s) without an identifier",
        binding.provenance.name_hash_matches,
        binding.provenance.name_hash_mismatches,
        binding.provenance.missing_identifiers
    );
    for target in &binding.unresolved {
        println!("  unresolved target {target:#010x}");
    }
    for target in &binding.ambiguous {
        println!("  ambiguous target {target:#010x}");
    }
    if options.list_tracks {
        for (index, track) in clip.tracks.iter().enumerate() {
            let resolution = match binding.bones[index] {
                Some(bone) => format!("bone {bone}"),
                None => "not applied".to_string(),
            };
            println!(
                "  track {index}: target {:#010x} channel {} ({:#010x}) {} sample(s), {resolution}",
                track.target,
                match track.channel {
                    lforge_animation::Channel::BoneRotation => "rotation",
                    lforge_animation::Channel::BoneTranslation => "translation",
                    lforge_animation::Channel::Other(_) => "other",
                },
                track.channel_key,
                track.samples.len()
            );
        }
    }

    let sample_policy = SamplePolicy {
        rule: options.rule,
        outside: options.outside,
    };
    if options.timings {
        let started = std::time::Instant::now();
        let rounds = 100usize;
        let mut sink = 0.0f32;
        for round in 0..rounds {
            let time = clip.duration * (round as f32 / rounds as f32);
            let sample = sampler.sample(&skeleton, time, sample_policy).unwrap();
            let globals = sample.pose.globals(&skeleton).unwrap();
            let matrices = SkinningMatrices::build(&skeleton, &sample.pose).unwrap();
            sink += globals[0].model_position.x + matrices.matrices()[0].w_axis.x;
        }
        let elapsed = started.elapsed();
        println!(
            "timings: {rounds} samples with hierarchy and matrices in {elapsed:?} ({:.1} us each), sink {sink}",
            elapsed.as_secs_f64() * 1e6 / rounds as f64
        );
        let started = std::time::Instant::now();
        let single = sampler
            .sample(&skeleton, 0.0, sample_policy)
            .map_err(|err| format!("sample: {err}"))?;
        let one = started.elapsed();
        let started = std::time::Instant::now();
        let _ = SkinningMatrices::build(&skeleton, &single.pose)
            .map_err(|err| format!("skinning matrices: {err:?}"))?;
        println!(
            "timings: one sample {one:?}, matrices {:?}",
            started.elapsed()
        );
    }
    let times = if options.times.is_empty() {
        let duration = clip.duration;
        vec![0.0, duration / 3.0, duration * 2.0 / 3.0, duration]
    } else {
        options.times.clone()
    };
    let primitive_count = scene
        .meshes
        .iter()
        .map(|mesh| mesh.primitives.len())
        .sum::<usize>();
    let authored = scene.bounds.sanitized();
    let skeleton_bounds = skeleton.bounds().sanitized();
    let rig_camera = OrbitCamera::framing(skeleton_bounds, 900.0 / 700.0);
    let mut last_camera = None;
    for time in &times {
        let sample = sampler
            .sample(&skeleton, *time, sample_policy)
            .map_err(|err| format!("sample {time}: {err}"))?;
        let matrices = SkinningMatrices::build(&skeleton, &sample.pose)
            .map_err(|err| format!("skinning matrices: {err:?}"))?;
        let posed = sample
            .pose
            .globals(&skeleton)
            .map_err(|err| format!("pose: {err:?}"))?;
        let positions: Vec<Vec3> = posed.iter().map(|bone| bone.model_position).collect();
        let bounds = scene
            .posed_bounds_under(&sample.pose, policy)
            .map_err(|(_, _, err)| format!("posed bounds: {err:?}"))?
            .unwrap_or(authored);
        println!(
            "sample t={time:.4} s: {} bone(s) driven, {} unresolved target(s), {} unsupported channel(s)",
            sample.affected_bones.len(),
            sample.unresolved_targets.len(),
            sample.unsupported_channels.len()
        );
        println!(
            "  pose bounds {:?}..{:?}, reference bounds {:?}..{:?}",
            bounds.min.to_array(),
            bounds.max.to_array(),
            authored.min.to_array(),
            authored.max.to_array()
        );
        let mut total_moved = 0usize;
        let mut worst = 0.0f32;
        for entry in &scene.influences {
            let primitive = &scene.meshes[entry.mesh].primitives[entry.primitive];
            let deformed =
                match deform_primitive_with(primitive, &entry.influences, &matrices, policy) {
                    Ok(deformed) => deformed,
                    Err(err) => {
                        println!(
                            "  mesh {} primitive {}: stays authored ({err})",
                            entry.mesh, entry.primitive
                        );
                        continue;
                    }
                };
            let mut moved = 0usize;
            let mut primitive_worst = 0.0f32;
            for (index, vertex) in primitive.vertices.iter().enumerate() {
                let delta =
                    (Vec3::from(deformed.positions[index]) - Vec3::from(vertex.position)).length();
                if delta > 1e-6 {
                    moved += 1;
                }
                primitive_worst = primitive_worst.max(delta);
            }
            total_moved += moved;
            worst = worst.max(primitive_worst);
            if moved > 0 {
                println!(
                    "  mesh {} primitive {}: {moved} of {} vertices moved, worst {primitive_worst:.6} m",
                    entry.mesh,
                    entry.primitive,
                    primitive.vertices.len()
                );
            }
        }
        println!(
            "  deformation: {total_moved} of {primitive_count} primitive(s) vertex total moved, worst {worst:.6} m"
        );
        if options.compare {
            compare(&scene, &sample.pose, &matrices, &positions, policy)?;
        }
        if let Some(directory) = &options.render {
            let camera = OrbitCamera::framing(authored.union(bounds).sanitized(), 900.0 / 700.0);
            last_camera = Some(camera);
            render(
                &scene,
                &sample.pose,
                &matrices,
                &positions,
                directory,
                &format!("sample-{time:.4}"),
                policy,
                &camera,
            )?;
            render_with_overlay(
                &scene,
                &sample.pose,
                &matrices,
                &positions,
                directory,
                &format!("rig-{time:.4}"),
                policy,
                &rig_camera,
                true,
                false,
            )?;
        }
    }
    if let Some(directory) = &options.render {
        let camera = last_camera.unwrap_or_else(|| OrbitCamera::framing(authored, 900.0 / 700.0));
        let reference = Pose::reference(&skeleton);
        let matrices = SkinningMatrices::build(&skeleton, &reference)
            .map_err(|err| format!("skinning matrices: {err:?}"))?;
        let posed = reference
            .globals(&skeleton)
            .map_err(|err| format!("pose: {err:?}"))?;
        let positions: Vec<Vec3> = posed.iter().map(|bone| bone.model_position).collect();
        render(
            &scene, &reference, &matrices, &positions, directory, "authored", policy, &camera,
        )?;
        let first = sampler
            .sample(&skeleton, times[0], sample_policy)
            .map_err(|err| format!("sample: {err}"))?;
        let matrices = SkinningMatrices::build(&skeleton, &first.pose)
            .map_err(|err| format!("skinning matrices: {err:?}"))?;
        let posed = first
            .pose
            .globals(&skeleton)
            .map_err(|err| format!("pose: {err:?}"))?;
        let positions: Vec<Vec3> = posed.iter().map(|bone| bone.model_position).collect();
        render_with_overlay(
            &scene,
            &first.pose,
            &matrices,
            &positions,
            directory,
            "skeleton-overlay",
            policy,
            &rig_camera,
            true,
            true,
        )?;
        render_with_overlay(
            &scene,
            &first.pose,
            &matrices,
            &positions,
            directory,
            "skeleton-only",
            policy,
            &rig_camera,
            true,
            false,
        )?;
    }
    Ok(())
}

fn report_dictionary(dictionary: &Dictionary) {
    println!(
        "dictionary: {} ({}), {} clip(s), {} animation(s) in {} animation dictionary(ies), complete {}",
        dictionary.name.as_deref().unwrap_or("unnamed"),
        dictionary
            .key
            .map(|key| format!("{key:#010x}"))
            .unwrap_or_else(|| "no key".to_string()),
        dictionary.clips.len(),
        dictionary.animations.len(),
        dictionary.animation_dictionaries.len(),
        dictionary.complete
    );
    for issue in &dictionary.issues {
        println!("  issue: {issue}");
    }
    for entry in &dictionary.animation_dictionaries {
        println!(
            "  animation dictionary {:#010x}: {} animation(s), name {:?}",
            entry.key, entry.animation_count, entry.name
        );
    }
}

fn list_clips(dictionary: &Dictionary) {
    for (index, clip) in dictionary.clips.iter().enumerate() {
        println!(
            "  clip {index}: {:#010x} form {} name {:?} duration {} binding(s) {} eligible {}",
            clip.key,
            clip.form.name(),
            clip.name,
            clip.duration
                .map(|duration| format!("{duration:.6} s"))
                .unwrap_or_else(|| "unknown".to_string()),
            clip.bindings.len(),
            clip.sampling_eligible()
        );
        for (binding, entry) in clip.bindings.iter().enumerate() {
            println!(
                "    binding {binding}: animation {:#010x} at {} in {:.6}..{:.6} s rate {:.4} -> {:.6} s",
                entry.animation_key,
                entry
                    .animation
                    .map(|at| format!("+{at:#x}"))
                    .unwrap_or_else(|| "not stored".to_string()),
                entry.start_time,
                entry.end_time,
                entry.rate,
                entry.duration()
            );
        }
    }
}

fn select_clip(dictionary: &Dictionary, selector: Option<&str>) -> Result<usize, String> {
    let Some(selector) = selector else {
        return dictionary
            .clips
            .iter()
            .position(|clip| clip.sampling_eligible())
            .ok_or_else(|| "no clip is sampling eligible".to_string());
    };
    let mut by_hash = None;
    if let Some(hex) = selector.strip_prefix("0x")
        && let Ok(hash) = u32::from_str_radix(hex, 16)
    {
        by_hash = dictionary.clips.iter().position(|clip| clip.key == hash);
    }
    if let Some(index) = by_hash {
        return Ok(index);
    }
    let matches: Vec<usize> = dictionary
        .clips
        .iter()
        .enumerate()
        .filter(|(_, clip)| {
            clip.name
                .as_deref()
                .is_some_and(|name| name == selector || name.ends_with(selector))
        })
        .map(|(index, _)| index)
        .collect();
    match matches.as_slice() {
        [index] => Ok(*index),
        [] => Err(format!("no clip matches {selector}")),
        _ => Err(format!("{selector} matches {} clips", matches.len())),
    }
}

fn report_animation(animation: &clip::Animation) {
    println!(
        "animation: {:#010x} {:?} {} frame(s) over {:.6} s, {} track(s), {} block(s), timing consistent {}",
        animation.key,
        animation.name,
        animation.frame_count,
        animation.duration,
        animation.tracks.len(),
        animation.blocks.len(),
        animation.timing_consistent
    );
    if let Some(interval) = animation.sample_interval() {
        println!("  stored sample interval {interval:.6} s");
    }
    for block in &animation.blocks {
        println!(
            "  block +{:#x}: {} frame(s), stride {}, {} bit(s) per frame, classes {:?}, encodings {:?}, trailer {} byte(s), fast seek {}",
            block.at,
            block.frame_count,
            block.frame_stride,
            block.bits_per_frame,
            block.class_counts,
            block.encodings,
            block.trailer_bytes,
            block.fast_seek
        );
    }
    for issue in &animation.issues {
        println!("  issue: {issue}");
    }
}

fn report_clip(clip: &Clip) {
    let mut rotations = 0usize;
    let mut translations = 0usize;
    let mut others = 0usize;
    for track in &clip.tracks {
        match track.channel {
            lforge_animation::Channel::BoneRotation => rotations += 1,
            lforge_animation::Channel::BoneTranslation => translations += 1,
            lforge_animation::Channel::Other(_) => others += 1,
        }
    }
    println!(
        "clip: {} rotation track(s), {translations} translation track(s), {others} other channel(s), {} undecoded track(s), encodings {:?}",
        rotations, clip.undecoded_tracks, clip.provenance.encodings
    );
}

fn compare(
    scene: &Scene,
    pose: &Pose,
    matrices: &SkinningMatrices,
    positions: &[Vec3],
    policy: DeformationPolicy,
) -> Result<(), String> {
    let Some(entry) = scene
        .influences
        .iter()
        .find(|entry| policy.admits(&entry.influences))
    else {
        println!("gpu probe: no deformable primitive to compare");
        return Ok(());
    };
    let primitive = &scene.meshes[entry.mesh].primitives[entry.primitive];
    let cpu = deform_primitive_with(primitive, &entry.influences, matrices, policy)
        .map_err(|err| format!("deformation: {err:?}"))?;
    let probes: Vec<SkinProbeVertex> = primitive
        .vertices
        .iter()
        .zip(&entry.influences.per_vertex)
        .map(|(vertex, lanes)| {
            let mut joints = [0u32; 4];
            let mut weights = [0.0f32; 4];
            for (lane, influence) in lanes.iter().enumerate() {
                joints[lane] = u32::from(influence.bone);
                weights[lane] = influence.weight;
            }
            SkinProbeVertex {
                position: vertex.position,
                normal: vertex.normal,
                tangent: vertex.tangent.unwrap_or([0.0, 0.0, 0.0, 1.0]),
                joints,
                weights,
                mode: 0,
            }
        })
        .collect();
    let mut renderer = Renderer::new().map_err(|err| format!("renderer: {err}"))?;
    let adapter = renderer.adapter_info().clone();
    let samples = renderer
        .probe_skinning(matrices.matrices(), &probes)
        .map_err(|err| format!("probe: {err}"))?;
    let mut worst_position = 0.0f32;
    let mut worst_normal = 0.0f32;
    let mut worst_tangent = 0.0f32;
    for (index, sample) in samples.iter().enumerate() {
        worst_position = worst_position
            .max((Vec3::from(cpu.positions[index]) - Vec3::from(sample.position)).length());
        worst_normal =
            worst_normal.max((Vec3::from(cpu.normals[index]) - Vec3::from(sample.normal)).length());
        worst_tangent = worst_tangent.max(match &cpu.tangents {
            Some(tangents) => {
                let authored = tangents[index];
                let gpu = sample.tangent;
                Vec3::new(
                    authored[0] - gpu[0],
                    authored[1] - gpu[1],
                    authored[2] - gpu[2],
                )
                .length()
            }
            None => 0.0,
        });
    }
    println!(
        "gpu probe: {} ({}), {} vertices, worst position {worst_position:.3e} m, normal {worst_normal:.3e}, tangent {worst_tangent:.3e}; {} joint matrix(ies)",
        adapter.name,
        adapter.backend,
        samples.len(),
        positions.len()
    );
    if worst_position > 1e-4 || worst_normal > 1e-4 || worst_tangent > 1e-4 {
        return Err("the GPU and the CPU disagree beyond 1e-4".into());
    }

    // Raster comparison: the CPU-deformed vertices drawn through the static
    // path against the authored vertices drawn skinned, with one camera.
    let mut authored_scene = scene.clone();
    for entry in &scene.influences {
        if !policy.admits(&entry.influences) {
            continue;
        }
        let primitive = &scene.meshes[entry.mesh].primitives[entry.primitive];
        let deformed = deform_primitive_with(primitive, &entry.influences, matrices, policy)
            .map_err(|err| format!("deformation: {err:?}"))?;
        let target = &mut authored_scene.meshes[entry.mesh].primitives[entry.primitive];
        for (index, vertex) in target.vertices.iter_mut().enumerate() {
            vertex.position = deformed.positions[index];
            vertex.normal = deformed.normals[index];
            if let Some(tangents) = &deformed.tangents {
                vertex.tangent = Some(tangents[index]);
            }
        }
    }
    let (width, height) = (900u32, 700u32);
    let camera = OrbitCamera::framing(
        scene
            .posed_bounds_under(pose, policy)
            .map_err(|(_, _, err)| format!("posed bounds: {err:?}"))?
            .unwrap_or(scene.bounds)
            .sanitized(),
        width as f32 / height as f32,
    );
    let mut cpu_scene = renderer
        .upload_scene(&authored_scene)
        .map_err(|err| format!("upload: {err}"))?;
    cpu_scene.set_policy(policy);
    let cpu_frame = renderer
        .render(&cpu_scene, &camera, width, height, Background::DARK)
        .map_err(|err| format!("render: {err}"))?;
    let mut gpu_scene = renderer
        .upload_scene(scene)
        .map_err(|err| format!("upload: {err}"))?;
    renderer
        .update_pose(&mut gpu_scene, matrices.matrices(), positions)
        .map_err(|err| format!("pose upload: {err}"))?;
    gpu_scene.set_policy(policy);
    gpu_scene.set_pose_active(true);
    let gpu_frame = renderer
        .render(&gpu_scene, &camera, width, height, Background::DARK)
        .map_err(|err| format!("render: {err}"))?;
    let mut differing = 0usize;
    let mut worst_channel = 0u8;
    for (a, b) in cpu_frame.rgba8().iter().zip(gpu_frame.rgba8()) {
        if a != b {
            differing += 1;
            worst_channel = worst_channel.max(a.abs_diff(*b));
        }
    }
    println!(
        "raster cpu-deformed vs gpu-skinned: {differing} of {} channel(s) differ, worst channel delta {worst_channel}",
        cpu_frame.rgba8().len()
    );
    Ok(())
}

/// The pose a matrix set was built from is not carried here; the caller's
/// scene bounds frame the comparison, so this only names the input.

#[allow(clippy::too_many_arguments)]
fn render(
    scene: &Scene,
    pose: &Pose,
    matrices: &SkinningMatrices,
    positions: &[Vec3],
    directory: &Path,
    name: &str,
    policy: DeformationPolicy,
    camera: &OrbitCamera,
) -> Result<(), String> {
    render_with_overlay(
        scene, pose, matrices, positions, directory, name, policy, camera, false, true,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_with_overlay(
    scene: &Scene,
    pose: &Pose,
    matrices: &SkinningMatrices,
    positions: &[Vec3],
    directory: &Path,
    name: &str,
    policy: DeformationPolicy,
    camera: &OrbitCamera,
    overlay: bool,
    meshes: bool,
) -> Result<(), String> {
    let (width, height) = (900u32, 700u32);
    std::fs::create_dir_all(directory).map_err(|err| format!("{}: {err}", directory.display()))?;
    let mut renderer = Renderer::new().map_err(|err| format!("renderer: {err}"))?;
    let mut gpu: GpuScene = renderer
        .upload_scene(scene)
        .map_err(|err| format!("upload: {err}"))?;
    renderer
        .update_pose(&mut gpu, matrices.matrices(), positions)
        .map_err(|err| format!("pose upload: {err}"))?;
    gpu.set_policy(policy);
    gpu.set_pose_active(true);
    if !meshes {
        for mesh in 0..scene.meshes.len() {
            gpu.set_mesh_visible(mesh, false);
        }
    }
    let overlay = if overlay {
        Overlay::skeleton(None, true)
    } else {
        Overlay::NONE
    };
    let frame = renderer
        .render_with_overlay(&gpu, camera, width, height, Background::DARK, overlay)
        .map_err(|err| format!("render: {err}"))?;
    let image = image::RgbaImage::from_raw(width, height, frame.rgba8().to_vec())
        .ok_or("the frame does not fill the image")?;
    let path = directory.join(format!("{name}.png"));
    image
        .save(&path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    println!("wrote {}", path.display());
    let _ = pose;
    Ok(())
}
