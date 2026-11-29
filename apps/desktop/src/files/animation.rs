//! Reading native animation dictionaries for the viewers.
//!
//! A clip dictionary is a RAGE resource whose system segment is what the native
//! decoder reads. The split comes from the archive's own page table whenever it
//! is available, and only a standalone file without that table falls back to
//! the inferred boundary, which is reported rather than hidden.
//!
//! Decoding is deliberately split in two: [`load_dictionary`] walks the clips,
//! bindings and animation references without decoding a single source
//! animation, and [`decode_source`] decodes exactly one when the viewer asks for
//! it. That keeps opening a dictionary cheap and makes the decoded source the
//! viewer's own state, keyed by record offset as well as key.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use lforge_rage9::clip::{self, Animation, Dictionary};

use super::{Access, open_binary_with, resource_split_with};

/// The largest animation resource the loader materialises, in bytes.
const MAX_ANIMATION_BYTES: u64 = 256 << 20;

/// One decoded clip dictionary.
pub struct LoadedAnimation {
    pub dictionary: Dictionary,
    /// The resource's display name, from its path.
    pub name: String,
    /// Whether the archive's native page table supplied the system boundary.
    pub exact_layout: bool,
}

/// Where the system segment ends, and whether the archive stated it.
struct Segments {
    bytes: Vec<u8>,
    system_len: usize,
    exact: bool,
}

/// Walks a dictionary without decoding any source animation.
pub fn load_dictionary(
    path: &Path,
    access: &Access,
    cancel: &AtomicBool,
) -> Result<LoadedAnimation, String> {
    let segments = read_segments(path, access, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("the animation load was cancelled".into());
    }
    let system = &segments.bytes[..segments.system_len];
    let dictionary = clip::read_dictionary(system)
        .map_err(|err| format!("not a clip dictionary this build reads: {err}"))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Animation".to_string());
    Ok(LoadedAnimation {
        dictionary,
        name,
        exact_layout: segments.exact,
    })
}

/// Decodes one source animation record of the same resource.
///
/// `at` is the record offset and `key` the record key. Both are stored in the
/// dictionary's animation references, so the caller never reconstructs them.
pub fn decode_source(
    path: &Path,
    access: &Access,
    cancel: &AtomicBool,
    at: u32,
    key: u32,
) -> Result<Animation, String> {
    let segments = read_segments(path, access, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("the animation load was cancelled".into());
    }
    let system = &segments.bytes[..segments.system_len];
    clip::read_animation(system, at, key)
        .map_err(|err| format!("animation {key:#010x} at +{at:#x}: {err}"))
}

fn read_segments(path: &Path, access: &Access, cancel: &AtomicBool) -> Result<Segments, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("the animation load was cancelled".into());
    }
    let binary = open_binary_with(path, access)
        .map_err(|err| format!("could not open the resource: {err}"))?;
    let source = binary.source;
    let declared = source.len();
    if declared > MAX_ANIMATION_BYTES {
        return Err(format!(
            "the resource is {declared} bytes, more than the {MAX_ANIMATION_BYTES}-byte animation limit"
        ));
    }
    let bytes = super::read_with(path, access)
        .map_err(|err| format!("could not read the decoded payload: {err}"))?;
    if bytes.len() as u64 > MAX_ANIMATION_BYTES {
        return Err(format!(
            "the decoded payload is {} bytes, more than the {MAX_ANIMATION_BYTES}-byte animation limit",
            bytes.len()
        ));
    }
    let native = resource_split_with(path, access, &source)
        .map_err(|err| format!("the native resource layout is invalid: {err}"))?;
    let (system_len, exact) = match native {
        Some(split) => {
            let system_len = usize::try_from(split.system_len)
                .map_err(|_| "the system segment length overflows".to_string())?;
            (system_len, true)
        }
        None => {
            // A standalone payload has no page table. The inferred boundary is
            // the same one the model path uses and is reported to the viewer.
            let split = lforge_model::split_resource(&bytes).ok_or_else(|| {
                let reason = lforge_model::split_resource_reason(&bytes)
                    .err()
                    .map(|problem| problem.describe())
                    .unwrap_or_default();
                format!(
                    "no native page metadata is available and the system/graphics boundary cannot be inferred: {reason}"
                )
            })?;
            (split.system_len, false)
        }
    };
    if system_len > bytes.len() {
        return Err(format!(
            "the system segment is {system_len:#x} bytes, past the {} decoded bytes",
            bytes.len()
        ));
    }
    Ok(Segments {
        bytes,
        system_len,
        exact,
    })
}

/// A short label for one clip form.
pub fn form_label(form: clip::ClipForm) -> &'static str {
    match form {
        clip::ClipForm::Path => "clip",
        clip::ClipForm::Motion => "motion",
    }
}

/// Turns a typed resource path into the filesystem path the archive layer reads.
///
/// `packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft` is the canonical
/// form; the archive layer reads the same resource as
/// `<root>\packs.rpf\0x7966580C5FE53CBD.rpf\0xC9888B65009B33B7.zft`, so the
/// separators are translated and a relative path is rooted at the installation
/// folder when one is known. No path is guessed: an unresolvable input returns
/// nothing.
pub fn resolve_resource_path(gta_root: Option<&Path>, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let normalised = trimmed.replace('!', std::path::MAIN_SEPARATOR_STR);
    let path = PathBuf::from(&normalised);
    if path.is_absolute() {
        return Some(path);
    }
    gta_root.map(|root| root.join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resource_that_is_not_a_dictionary_is_named() {
        // The decoder's own rejection is what the viewer reports, so a payload
        // without the dictionary head cannot be mistaken for an empty one.
        let error = clip::read_dictionary(&[0u8; 16]).unwrap_err();
        assert!(error.to_string().contains("clip dictionary"));
    }

    #[test]
    fn the_form_labels_are_the_two_established_forms() {
        assert_eq!(form_label(clip::ClipForm::Path), "clip");
        assert_eq!(form_label(clip::ClipForm::Motion), "motion");
    }

    #[test]
    fn a_canonical_path_is_translated_and_rooted() {
        let root = Path::new(r"D:\GTA VI");
        let resolved = resolve_resource_path(
            Some(root),
            "packs.rpf!0x7966580C5FE53CBD.rpf!0xC9888B65009B33B7.zft",
        )
        .expect("a relative canonical path resolves under the root");
        assert_eq!(
            resolved,
            root.join(r"packs.rpf\0x7966580C5FE53CBD.rpf\0xC9888B65009B33B7.zft")
        );
        // An absolute path is used as it stands, whatever the root.
        let absolute = resolve_resource_path(Some(root), r"E:\elsewhere\file.zcd")
            .expect("an absolute path resolves");
        assert_eq!(absolute, Path::new(r"E:\elsewhere\file.zcd"));
        // Quoted paths, as a shell or the clipboard may carry them, are accepted.
        assert_eq!(
            resolve_resource_path(Some(root), "\"packs.rpf!x.zcd\""),
            Some(root.join(r"packs.rpf\x.zcd"))
        );
        // Nothing is guessed from an empty or relative path without a root.
        assert_eq!(resolve_resource_path(None, ""), None);
        assert_eq!(resolve_resource_path(None, "packs.rpf!x.zcd"), None);
    }

    /// The real-resource acceptance path, minus the window.
    ///
    /// It drives the same loader, decoder and session the viewers use, against
    /// the verified native reference dictionary and skeleton, and asserts the
    /// stored times rather than display rounding.
    ///
    /// ```text
    /// LF_TEST_ANIMATION=D:\GTA VI\anim.rpf\anim\ingame\gameplay\vehicles\clip_car.rpf\0x559D556C608E3C24.zcd
    /// LF_TEST_MODEL=D:\GTA VI\packs.rpf\0x7966580C5FE53CBD.rpf\0xC9888B65009B33B7.zft
    /// LF_TEST_EXECUTABLE=D:\GTA VI\game_scarlett_master.exe
    /// ```
    #[test]
    #[ignore = "requires LF_TEST_ANIMATION, LF_TEST_MODEL and LF_TEST_EXECUTABLE"]
    fn the_reference_dictionary_and_skeleton_drive_a_session() {
        use std::sync::Arc;

        use lforge_animation::{AnimationSession, ClipSlice, SampleRule, SourceAnimation};

        let animation_path =
            PathBuf::from(std::env::var("LF_TEST_ANIMATION").expect("LF_TEST_ANIMATION"));
        let model_path = PathBuf::from(std::env::var("LF_TEST_MODEL").expect("LF_TEST_MODEL"));
        let executable = std::env::var("LF_TEST_EXECUTABLE").expect("LF_TEST_EXECUTABLE");
        let access = Access::with(Arc::new(
            crate::files::Executable::open(Path::new(&executable)).expect("executable"),
        ));
        let cancel = AtomicBool::new(false);

        // 1. The dictionary enumerates without decoding a source animation.
        let document = load_dictionary(&animation_path, &access, &cancel).expect("dictionary");
        assert_eq!(
            document.dictionary.name.as_deref(),
            Some("gameplay@vehicles@car@align@suv@default@rear_left@normal@narrow_door")
        );
        assert_eq!(document.dictionary.clips.len(), 2);
        assert_eq!(document.dictionary.animations.len(), 3);
        assert!(document.dictionary.complete);
        assert!(document.exact_layout);

        // 2. The primary clip binds three source intervals.
        let clip = document
            .dictionary
            .clips
            .iter()
            .find(|clip| clip.name.as_deref() == Some("pack:/walk_right_rf_90.clip"))
            .expect("the primary clip");
        assert_eq!(clip.bindings.len(), 3);
        assert!((clip.duration.expect("a stored duration") - 1.8333334).abs() < 1e-6);
        let expected = [
            (2.866_667f32, 4.7f32, 1.0f32),
            (2.933_333, 4.8, 1.018_182),
            (3.0, 4.9, 1.036_364),
        ];
        for (slot, (start, end, rate)) in expected.iter().enumerate() {
            let binding = clip.bindings[slot];
            assert!(
                (binding.start_time - start).abs() < 1e-5,
                "binding {slot} start"
            );
            assert!((binding.end_time - end).abs() < 1e-5, "binding {slot} end");
            assert!((binding.rate - rate).abs() < 1e-5, "binding {slot} rate");
            assert!(binding.animation.is_some());
            assert!((binding.duration() - 1.833_333).abs() < 1e-5);
        }

        // 3. The primary source decodes to the stored timeline.
        let primary = clip.bindings[0];
        let native = decode_source(
            &animation_path,
            &access,
            &cancel,
            primary.animation.expect("a source record"),
            primary.animation_key,
        )
        .expect("the primary source");
        assert_eq!(native.key, 0xDFC8_0BC1);
        assert_eq!(native.frame_count, 142);
        assert_eq!(native.tracks.len(), 143);
        assert!((native.duration - 4.7).abs() < 1e-6);
        let interval = native.sample_interval().expect("a sample interval");
        assert!((interval - 1.0 / 30.0).abs() < 1e-7);
        let source = Arc::new(SourceAnimation::from_native(&native).expect("a reusable source"));

        // 4. The reference skeleton loads and binds.
        let model = crate::files::model::load_with_cancel(&model_path, &access, None, &cancel)
            .expect("the reference model");
        let skeleton = Arc::new(model.scene.skeleton.clone().expect("a skeleton"));
        assert_eq!(skeleton.bones.len(), 596);
        assert_eq!(skeleton.roots.len(), 16);

        let slice = ClipSlice::from_binding(&primary).expect("the primary slice");
        assert_eq!(slice.sample_range(&source).expect("a range"), 86..=141);
        let mut session =
            AnimationSession::new(source.clone(), slice, skeleton.clone()).expect("a session");
        let summary = session.summary();
        assert_eq!(summary.total_tracks, 143);
        assert_eq!(summary.rotation_tracks, 64);
        assert_eq!(summary.translation_tracks, 31);
        assert_eq!(summary.unknown_channel_tracks, 48);
        assert_eq!(summary.recognised_skeletal_tracks, 95);
        assert_eq!(summary.resolved_skeletal_tracks, 92);
        assert_eq!(summary.unresolved_skeletal_tracks, 3);
        assert_eq!(summary.distinct_unresolved_targets, 2);
        assert_eq!(summary.unique_driven_bones, 65);
        assert!(summary.supported());
        assert!(summary.partial());

        // 5. Clip time maps onto the stored source samples.
        let first = session.sample_at(0.0).expect("the first sample");
        assert_eq!(first.source_sample, 86);
        assert!((first.source_time - 2.866_667).abs() < 1e-5);
        let middle = session.sample_at(0.9).expect("the middle sample");
        assert_eq!(middle.source_sample, 113);
        assert!((middle.source_time - 3.766_667).abs() < 1e-5);
        let end = session
            .sample_at(session.duration())
            .expect("the final sample");
        assert_eq!(end.source_sample, 141);
        assert!((end.source_time - 4.7).abs() < 1e-5);

        // 6. Stepping stays inside the selected interval.
        session.seek(0.0, session.sample_endpoints().0);
        for _ in 0..80 {
            session.step_sample(0.0, 1).expect("a step");
        }
        assert_eq!(session.sample().expect("a sample").source_sample, 141);
        for _ in 0..80 {
            session.step_sample(0.0, -1).expect("a step");
        }
        assert_eq!(session.sample().expect("a sample").source_sample, 86);

        // 7. The other bindings select their own intervals and rates.
        for (slot, (first, last)) in [(1usize, (44usize, 72usize)), (2, (30, 49))] {
            let binding = clip.bindings[slot];
            let slice = ClipSlice::from_binding(&binding).expect("a slice");
            let other_source = if binding.animation_key == native.key {
                source.clone()
            } else {
                let other = decode_source(
                    &animation_path,
                    &access,
                    &cancel,
                    binding.animation.expect("a source record"),
                    binding.animation_key,
                )
                .expect("the sibling source");
                Arc::new(SourceAnimation::from_native(&other).expect("a reusable source"))
            };
            assert_eq!(
                slice.sample_range(&other_source).expect("a range"),
                first..=last
            );
            let other =
                AnimationSession::new(other_source, slice, skeleton.clone()).expect("session");
            assert!((other.duration() - 1.833_333).abs() < 1e-5);
            assert_eq!(other.sample_at(0.0).expect("a sample").source_sample, first);
            assert_eq!(
                other
                    .sample_at(other.duration())
                    .expect("a sample")
                    .source_sample,
                last
            );
        }

        // 8. Playback advances from the anchor, not per frame.
        session.stop();
        session.set_rule(SampleRule::Smooth);
        session.play(0.0);
        session.advance(0.9);
        assert!((session.position() - 0.9).abs() < 1e-5);
        let smooth = session.sample().expect("a smooth sample");
        assert!((smooth.source_time - 3.766_667).abs() < 1e-4);
        session.set_looping(true);
        session.advance(2.0 * 1.833_333 + 0.25);
        assert!((session.position() - 0.25).abs() < 1e-3);
    }

    /// Playback samples deform the reference model.
    ///
    /// The same loader, session and skinning path the viewers use, on the
    /// reference clip dictionary and the rigged reference model. The frames are
    /// printed so the acceptance report can quote them.
    #[test]
    #[ignore = "requires LF_TEST_ANIMATION, LF_TEST_MODEL and LF_TEST_EXECUTABLE"]
    fn playback_samples_deform_a_real_model() {
        use std::sync::Arc;

        use lforge_animation::{AnimationSession, ClipSlice, SourceAnimation};
        use lforge_scene::{DeformationPolicy, SkinningMatrices};

        let animation_path =
            PathBuf::from(std::env::var("LF_TEST_ANIMATION").expect("LF_TEST_ANIMATION"));
        let model_path = PathBuf::from(std::env::var("LF_TEST_MODEL").expect("LF_TEST_MODEL"));
        let executable = std::env::var("LF_TEST_EXECUTABLE").expect("LF_TEST_EXECUTABLE");
        let access = Access::with(Arc::new(
            crate::files::Executable::open(Path::new(&executable)).expect("executable"),
        ));
        let cancel = AtomicBool::new(false);

        let model = crate::files::model::load_with_cancel(&model_path, &access, None, &cancel)
            .expect("the reference model");
        let scene = model.scene;
        let skeleton = Arc::new(scene.skeleton.clone().expect("a skeleton"));
        let policy = DeformationPolicy::EXPLICIT;
        assert!(scene.supports_deformation_under(policy));

        let document = load_dictionary(&animation_path, &access, &cancel).expect("dictionary");
        let clip = document
            .dictionary
            .clips
            .iter()
            .find(|clip| clip.name.as_deref() == Some("pack:/walk_right_rf_90.clip"))
            .expect("the primary clip");
        let binding = clip.bindings[0];
        let native = decode_source(
            &animation_path,
            &access,
            &cancel,
            binding.animation.expect("a source record"),
            binding.animation_key,
        )
        .expect("the primary source");
        let source = Arc::new(SourceAnimation::from_native(&native).expect("a reusable source"));
        let slice = ClipSlice::from_binding(&binding).expect("the primary slice");
        let session = AnimationSession::new(source, slice, skeleton.clone()).expect("a session");

        let entry = scene
            .influences
            .iter()
            .find(|entry| entry.influences.deformable())
            .expect("a deformable primitive");
        let primitive = &scene.meshes[entry.mesh].primitives[entry.primitive];
        let steps = 8;
        let mut previous: Option<Vec<glam::Vec3>> = None;
        let mut distinct = 0usize;
        let mut travelled = 0.0f32;
        for step in 0..steps {
            let clip_time = session.duration() * (step as f32 / (steps - 1) as f32);
            let sample = session.sample_at(clip_time).expect("a sample");
            let matrices = match SkinningMatrices::build(&skeleton, &sample.pose) {
                Ok(matrices) => matrices,
                Err(problem) => panic!("matrices at {clip_time}: {problem}"),
            };
            let deformed = match lforge_scene::deform_primitive_with(
                primitive,
                &entry.influences,
                &matrices,
                policy,
            ) {
                Ok(deformed) => deformed,
                Err(problem) => panic!("deformation at {clip_time}: {problem}"),
            };
            let mut worst = 0.0f32;
            for (index, position) in deformed.positions.iter().enumerate() {
                let position = glam::Vec3::from(*position);
                assert!(position.is_finite(), "vertex {index} at {clip_time}");
                if let Some(previous) = &previous {
                    worst = worst.max((position - previous[index]).length());
                }
            }
            if previous.is_some() {
                travelled = travelled.max(worst);
                if worst > 1e-4 {
                    distinct += 1;
                }
            }
            println!(
                "clip {clip_time:.4}s source sample {} -> {} vertex(es), step movement {worst:.6} m",
                sample.source_sample,
                deformed.positions.len()
            );
            previous = Some(
                deformed
                    .positions
                    .iter()
                    .map(|position| glam::Vec3::from(*position))
                    .collect(),
            );
        }
        println!(
            "distinct frames {distinct} of {}, largest step {travelled:.6} m",
            steps - 1
        );
        assert_eq!(
            previous.expect("a final frame").len(),
            primitive.vertices.len()
        );
        assert!(distinct > 0, "the clip moved nothing");
    }

    /// Every verified binding of the reference clip, through the desktop
    /// session owner the viewers use.
    ///
    /// This is the path the playback panel runs: the dictionary loader, one
    /// decoded source per binding, `AnimationSession::new` against the model
    /// skeleton, and the sampled deltas a viewport receives.
    #[test]
    #[ignore = "requires LF_TEST_ANIMATION, LF_TEST_MODEL and LF_TEST_EXECUTABLE"]
    fn every_reference_binding_binds_through_the_desktop_session() {
        use std::sync::Arc;

        use lforge_animation::ClipSlice;
        use lforge_scene::Pose;
        use crate::viewers::PlaybackCore;

        let animation_path =
            PathBuf::from(std::env::var("LF_TEST_ANIMATION").expect("LF_TEST_ANIMATION"));
        let model_path = PathBuf::from(std::env::var("LF_TEST_MODEL").expect("LF_TEST_MODEL"));
        let executable = std::env::var("LF_TEST_EXECUTABLE").expect("LF_TEST_EXECUTABLE");
        let access = Access::with(Arc::new(
            crate::files::Executable::open(Path::new(&executable)).expect("executable"),
        ));
        let cancel = AtomicBool::new(false);

        let document = load_dictionary(&animation_path, &access, &cancel).expect("dictionary");
        let clip = document
            .dictionary
            .clips
            .iter()
            .find(|clip| clip.name.as_deref() == Some("pack:/walk_right_rf_90.clip"))
            .expect("the primary clip");
        // Three sampleable bindings: the picker must not choose one.
        let sampleable: Vec<usize> = clip
            .bindings
            .iter()
            .enumerate()
            .filter(|(_, binding)| binding.animation.is_some())
            .map(|(slot, _)| slot)
            .collect();
        assert_eq!(sampleable, vec![0, 1, 2]);
        assert_eq!(crate::viewers::solo_binding(&sampleable), None);

        let model = crate::files::model::load_with_cancel(&model_path, &access, None, &cancel)
            .expect("the reference model");
        let skeleton = Arc::new(model.scene.skeleton.clone().expect("a skeleton"));
        let reference_pose = Pose::reference(&skeleton);

        let expected = [
            (0usize, 86usize, 141usize),
            (1, 44, 72),
            (2, 30, 49),
        ];
        for (slot, first_sample, last_sample) in expected {
            let binding = clip.bindings[slot];
            let native = decode_source(
                &animation_path,
                &access,
                &cancel,
                binding.animation.expect("a source record"),
                binding.animation_key,
            )
            .expect("the bound source");
            let source = Arc::new(
                lforge_animation::SourceAnimation::from_native(&native)
                    .expect("a reusable source"),
            );
            let slice = ClipSlice::from_binding(&binding).expect("the binding's slice");
            let interval = native.sample_interval().expect("a sample interval");
            println!(
                "binding {slot}: key {:#010x} at +{:#x}, rate {:.6}, clip {:.6} s, source {:.6} s, {} sample(s) {:.6} s apart, samples {}..={}",
                binding.animation_key,
                binding.animation.expect("a record"),
                binding.rate,
                binding.duration(),
                native.duration,
                native.frame_count,
                interval,
                first_sample,
                last_sample
            );

            let mut core = PlaybackCore::new();
            core.attach(skeleton.clone(), "ambient_femalebody.#ft".to_string());
            core.set_clip(source, slice, format!("binding {slot}"))
                .expect("the binding binds to this skeleton");

            let (range, duration, bones, summary, start_pose) = {
                let session = core.session().expect("a session");
                (
                    session.sample_range(),
                    session.duration(),
                    session.binding().bones.clone(),
                    session.summary(),
                    session.sample_at(0.0).expect("a direct sample").pose,
                )
            };
            assert_eq!(range, first_sample..=last_sample);
            assert!((duration - 1.833_333).abs() < 1e-5);
            assert_eq!(summary.total_tracks, native.tracks.len());
            if slot == 0 {
                // The primary binding binds the 143-track animation the
                // acceptance numbers describe.
                assert_eq!(summary.resolved_skeletal_tracks, 92);
                assert_eq!(summary.unresolved_skeletal_tracks, 3);
                assert_eq!(summary.unknown_channel_tracks, 48);
                assert_eq!(summary.unique_driven_bones, 65);
                assert!(summary.partial());
            }

            // The playhead starts on the first stored sample of the slice.
            core.resample().expect("a frame");
            let first = core.sample().expect("a sample").clone();
            assert_eq!(first.source_sample, first_sample);
            assert!((first.clip_time - 0.0).abs() < 1e-6);
            assert_eq!(first.applied.len(), native.tracks.len());
            println!(
                "  summary: {} track(s), {} rotation, {} translation, {} unknown, {} resolved, {} driven bone(s), {} applied at the first sample",
                summary.total_tracks,
                summary.rotation_tracks,
                summary.translation_tracks,
                summary.unknown_channel_tracks,
                summary.resolved_skeletal_tracks,
                summary.unique_driven_bones,
                first.applied.iter().filter(|delta| delta.is_some()).count()
            );

            // The pose the viewport receives carries that exact delta.
            if summary.supported() {
                assert!(
                    first.applied.iter().any(Option::is_some),
                    "binding {slot} resolved tracks but applied none"
                );
                assert_ne!(
                    start_pose, reference_pose,
                    "binding {slot} left the pose at rest"
                );
                let (track, delta) = first
                    .applied
                    .iter()
                    .enumerate()
                    .find_map(|(index, delta)| delta.map(|delta| (index, delta)))
                    .expect("an applied delta");
                let bone_index = bones[track].expect("a resolved bone");
                assert_eq!(start_pose.delta(bone_index), Some(delta));
            } else {
                // A binding that resolves nothing is still valid data; it must
                // leave the pose at the reference pose rather than force a bone.
                assert!(first.applied.iter().all(Option::is_none));
                assert!(start_pose.is_reference());
            }

            // The endpoint is the last stored sample, reached by the binding's
            // own rate and not by a rounded duration.
            core.seek(0.0, duration);
            core.resample().expect("an endpoint frame");
            let last = core.sample().expect("a sample").clone();
            assert_eq!(last.source_sample, last_sample);
            let expected_source = binding.start_time + duration * binding.rate;
            assert!(
                (last.source_time - expected_source).abs() < 1e-3,
                "binding {slot}: {} against {expected_source}",
                last.source_time
            );
            assert!(interval > 0.0);
        }
    }

    /// The other verified resources, through the same loader.
    ///
    /// ```text
    /// LF_TEST_ZPM=D:\GTA VI\anim.rpf\anim\motions\gameplay\traversal\generic\jump.rpf\0xE4CFCAA3A1A454D6.zpm
    /// LF_TEST_MULTIBLOCK=D:\GTA VI\anim.rpf\anim\ingame\gameplay\vehicles\clip_car.rpf\0xBC48F896691FA193.zcd
    /// LF_TEST_VAN=D:\GTA VI\anim.rpf\anim\ingame\gameplay\vehicles\clip_car.rpf\0x199559D08BBFEF52.zcd
    /// LF_TEST_PEACOCK=D:\GTA VI\levels.rpf\levels\americas\props\furniture\am_ornaments.rpf\0x0781E13426B493CF.zft
    /// ```
    #[test]
    #[ignore = "requires LF_TEST_ZPM, LF_TEST_MULTIBLOCK, LF_TEST_VAN, LF_TEST_PEACOCK and LF_TEST_EXECUTABLE"]
    fn the_other_reference_resources_load_through_the_same_loader() {
        use std::sync::Arc;

        use lforge_animation::{AnimationSession, ClipSlice, SourceAnimation};
        use lforge_rage9::clip::ClipForm;

        let executable = std::env::var("LF_TEST_EXECUTABLE").expect("LF_TEST_EXECUTABLE");
        let access = Access::with(Arc::new(
            crate::files::Executable::open(Path::new(&executable)).expect("executable"),
        ));
        let cancel = AtomicBool::new(false);

        // A motion dictionary is structurally readable and cannot be sampled.
        let zpm = load_dictionary(
            Path::new(&std::env::var("LF_TEST_ZPM").expect("LF_TEST_ZPM")),
            &access,
            &cancel,
        )
        .expect("the jump motion dictionary");
        assert_eq!(zpm.dictionary.clips.len(), 2);
        assert!(
            zpm.dictionary
                .clips
                .iter()
                .all(|clip| clip.form == ClipForm::Motion && !clip.sampling_eligible()),
            "every motion clip is enumerated and none is sampling eligible"
        );
        assert!(zpm.dictionary.animations.is_empty());

        // The two-block source keeps its one timeline.
        let multiblock = load_dictionary(
            Path::new(&std::env::var("LF_TEST_MULTIBLOCK").expect("LF_TEST_MULTIBLOCK")),
            &access,
            &cancel,
        )
        .expect("the van shelter dictionary");
        let reference = multiblock
            .dictionary
            .animations
            .iter()
            .find(|animation| animation.key == 0xDFC8_0BC1)
            .expect("the multi-block animation");
        assert_eq!(reference.at, 0x6B_BB0);
        let native = decode_source(
            Path::new(&std::env::var("LF_TEST_MULTIBLOCK").expect("LF_TEST_MULTIBLOCK")),
            &access,
            &cancel,
            reference.at,
            reference.key,
        )
        .expect("the multi-block source");
        assert_eq!(native.frame_count, 1_023);
        assert_eq!(
            native
                .blocks
                .iter()
                .map(|block| block.frame_count)
                .collect::<Vec<_>>(),
            vec![512, 512]
        );
        assert!(native.timing_consistent);
        let source = SourceAnimation::from_native(&native).expect("a reusable source");
        assert_eq!(source.sample_count(), 1_023);
        assert_eq!(source.tracks.len(), 147);

        // The van dictionary carries the two other verified animations.
        let van_path = std::env::var("LF_TEST_VAN").expect("LF_TEST_VAN");
        let van = load_dictionary(Path::new(&van_path), &access, &cancel)
            .expect("the van exit dictionary");
        let walk = van
            .dictionary
            .animations
            .iter()
            .find(|animation| animation.key == 0x0D93_6757)
            .expect("the six-track walk source");
        let walk_native = decode_source(Path::new(&van_path), &access, &cancel, walk.at, walk.key)
            .expect("the walk source");
        assert_eq!(walk_native.frame_count, 522);
        assert_eq!(
            walk_native
                .blocks
                .iter()
                .map(|block| block.frame_count)
                .collect::<Vec<_>>(),
            vec![272, 251]
        );
        assert_eq!(walk_native.tracks.len(), 6);
        let exit = van
            .dictionary
            .animations
            .iter()
            .find(|animation| animation.key == 0x7151_2ED9)
            .expect("the exit source");
        // The same key sits at another record offset here than in the shelter
        // dictionary, which is why the viewers key a decoded source by record
        // and not by animation key.
        assert_ne!(exit.at, 0x6B_9F0);
        let shelter_exit = multiblock
            .dictionary
            .animations
            .iter()
            .find(|animation| animation.key == 0x7151_2ED9)
            .expect("the exit source in the shelter dictionary");
        assert_eq!(shelter_exit.at, 0x6B_9F0);
        let exit_native = decode_source(Path::new(&van_path), &access, &cancel, exit.at, exit.key)
            .expect("the exit source decodes");
        // The same key is a 38-frame record here and a 469-frame record in the
        // shelter dictionary: identity is the resource and the record offset.
        assert_eq!(exit_native.frame_count, 38);
        let shelter_exit_native = decode_source(
            Path::new(&std::env::var("LF_TEST_MULTIBLOCK").expect("LF_TEST_MULTIBLOCK")),
            &access,
            &cancel,
            shelter_exit.at,
            shelter_exit.key,
        )
        .expect("the shelter's exit source decodes");
        assert_eq!(shelter_exit_native.frame_count, 469);

        // An incompatible skeleton binds conservatively: no track is forced.
        let peacock_path = std::env::var("LF_TEST_PEACOCK").expect("LF_TEST_PEACOCK");
        let peacock =
            crate::files::model::load_with_cancel(Path::new(&peacock_path), &access, None, &cancel)
                .expect("the peacock model");
        let skeleton = Arc::new(peacock.scene.skeleton.clone().expect("a skeleton"));
        assert_eq!(skeleton.bones.len(), 10);
        let primary_dictionary = load_dictionary(
            Path::new(&std::env::var("LF_TEST_ANIMATION").expect("LF_TEST_ANIMATION")),
            &access,
            &cancel,
        )
        .expect("the primary dictionary");
        let clip = primary_dictionary
            .dictionary
            .clips
            .iter()
            .find(|clip| clip.name.as_deref() == Some("pack:/walk_right_rf_90.clip"))
            .expect("the primary clip");
        let binding = clip.bindings[0];
        let native = decode_source(
            Path::new(&std::env::var("LF_TEST_ANIMATION").expect("LF_TEST_ANIMATION")),
            &access,
            &cancel,
            binding.animation.expect("a source record"),
            binding.animation_key,
        )
        .expect("the primary source");
        let source = Arc::new(SourceAnimation::from_native(&native).expect("a reusable source"));
        let slice = ClipSlice::from_binding(&binding).expect("a slice");
        let session =
            AnimationSession::new(source, slice, skeleton).expect("the slice itself is valid");
        let summary = session.summary();
        assert!(!summary.supported(), "{summary:?}");
        assert_eq!(summary.resolved_skeletal_tracks, 0);
        let sample = session.sample_at(0.0).expect("a reference sample");
        assert!(sample.pose.is_reference());
    }
}
