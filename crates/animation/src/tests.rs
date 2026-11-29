//! Tests on a hand-built clip, skeleton and sampler.

use super::*;
use glam::Vec3;
use lforge_rage9::clip::{Animation, Block, Track, ValueType};
use lforge_scene::Bone;

const ROOT: u32 = 0x6686_685C;
const CHILD: u32 = 0x3314_F242;

fn bone(name: &str, index: usize, parent: Option<usize>) -> Bone {
    Bone {
        name: Some(name.to_owned()),
        index,
        parent,
        identifier: Some(lforge_rage9::rpf::names::joaat(name.as_bytes())),
        identifier16: Some(index as u16),
        local_translation: Vec3::ZERO,
        local_rotation: Quat::IDENTITY,
        local_scale: Vec3::ONE,
        model_rotation: Quat::IDENTITY,
        model_position: Vec3::ZERO,
        inverse_bind: None,
    }
}

fn skeleton() -> Skeleton {
    Skeleton {
        bones: vec![bone("SKEL_ROOT", 0, None), bone("SKEL_L_Thigh", 1, Some(0))],
        roots: vec![0],
        max_depth: 2,
    }
}

fn native_animation(
    tracks: Vec<Track>,
    samples: Vec<TrackValues>,
    frames: u16,
    duration: f32,
) -> Animation {
    Animation {
        key: 0xAAAA_0001,
        at: 0,
        name: Some("pack:/test.anim".to_owned()),
        flags: 0x0140,
        frame_count: frames,
        sequence_frames: 15,
        duration,
        signature: 0x5EED,
        tracks,
        samples,
        blocks: vec![Block {
            at: 0,
            signature: 0,
            payload_size: 0,
            frame_count: frames,
            frame_stride: 0,
            bits_per_frame: 0,
            class_counts: [0; 11],
            trailer_bytes: 0,
            fast_seek: false,
            encodings: vec![4, 7],
        }],
        timing_consistent: true,
        issues: Vec::new(),
    }
}

fn rotation_track() -> Track {
    Track {
        target: ROOT,
        channel_key: clip::CHANNEL_BONE_ROTATION,
        channel: NativeChannel::BoneRotation,
        value: ValueType::Quaternion,
    }
}

fn translation_track() -> Track {
    Track {
        target: CHILD,
        channel_key: clip::CHANNEL_BONE_TRANSLATION,
        channel: NativeChannel::BoneTranslation,
        value: ValueType::Vector3,
    }
}

/// A source animation whose root rotates from 0 to 90 degrees about Z over
/// 0.2 s and whose child translates one metre along X over the same span.
fn source() -> SourceAnimation {
    let rotations = [
        Quat::IDENTITY,
        Quat::from_rotation_z(std::f32::consts::FRAC_PI_4),
        Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
    ];
    let translations = [
        Vec3::ZERO,
        Vec3::new(0.5, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
    ];
    let native = native_animation(
        vec![rotation_track(), translation_track()],
        vec![
            TrackValues::Quaternion(rotations.iter().map(|value| value.to_array()).collect()),
            TrackValues::Vector3(translations.iter().map(|value| value.to_array()).collect()),
        ],
        3,
        0.2,
    );
    SourceAnimation::from_native(&native).unwrap()
}

/// A sampler over the whole timeline of `source`, which is what a slice that
/// starts at zero and covers the full duration selected.
fn sampler<'a>(source: &'a SourceAnimation, skeleton: &Skeleton) -> Sampler<'a> {
    Sampler::new(
        source,
        ClipSlice::new(0.0, source.duration, 1.0).unwrap(),
        skeleton,
    )
    .unwrap()
}

#[test]
fn a_native_animation_becomes_a_source_animation() {
    let clip = source();
    assert_eq!(clip.provenance.key, 0xAAAA_0001);
    assert_eq!(clip.provenance.name.as_deref(), Some("pack:/test.anim"));
    assert_eq!(clip.provenance.encodings, vec![4, 7]);
    assert_eq!(clip.frame_count, 3);
    assert!((clip.sample_interval - 0.1).abs() < 1e-6);
    assert_eq!(clip.sample_count(), 3);
    assert_eq!(clip.tracks.len(), 2);
    assert!(clip.timing_consistent);
}

#[test]
fn binding_resolves_identifiers_and_reports_unresolved_targets() {
    let clip = source();
    let binding = bind(&clip, &skeleton());
    assert_eq!(binding.namespace, TargetNamespace::SkeletonIdentifier);
    assert_eq!(binding.bones, vec![Some(0), Some(1)]);
    assert!(binding.complete());
    assert_eq!(binding.provenance.name_hash_matches, 2);
    assert_eq!(binding.provenance.name_hash_mismatches, 0);

    let mut unknown = clip.clone();
    unknown.tracks[0].target = 0xDEAD_BEEF;
    let binding = bind(&unknown, &skeleton());
    assert_eq!(binding.bones[0], None);
    assert_eq!(binding.unresolved, vec![0xDEAD_BEEF]);
    assert!(!binding.complete());
}

#[test]
fn an_ambiguous_target_is_not_assigned_to_a_bone() {
    let mut skeleton = skeleton();
    skeleton.bones[1].identifier = Some(ROOT);
    let clip = source();
    let binding = bind(&clip, &skeleton);
    assert_eq!(binding.bones[0], None);
    assert_eq!(binding.bones[1], None);
    assert_eq!(binding.ambiguous, vec![ROOT]);
}

#[test]
fn two_tracks_on_one_channel_report_a_duplicate_bone() {
    let mut clip = source();
    let mut duplicate = clip.tracks[0].clone();
    duplicate.target = ROOT;
    clip.tracks.push(duplicate);
    let binding = bind(&clip, &skeleton());
    assert_eq!(binding.duplicate_bones, vec![ROOT]);
    assert_eq!(binding.bones[2], Some(0));
}

#[test]
fn an_absolute_local_rotation_becomes_the_bind_delta() {
    let mut skeleton = skeleton();
    skeleton.bones[0].local_rotation = Quat::from_rotation_z(0.3);
    let clip = source();
    let sampler = sampler(&clip, &skeleton);
    let sample = sampler
        .sample(&skeleton, 0.0, SamplePolicy::default())
        .unwrap();
    // The first stored rotation is identity, so the delta is the inverse of the
    // bind rotation and the posed result is identity.
    let posed = sample.pose.globals(&skeleton).unwrap();
    assert!(posed[0].model_rotation.abs_diff_eq(Quat::IDENTITY, 1e-6));
    let delta = sample.pose.rotation(0).unwrap();
    assert!(delta.abs_diff_eq(Quat::from_rotation_z(-0.3), 1e-6));
}

#[test]
fn a_missing_translation_keeps_the_bind_translation() {
    let mut skeleton = skeleton();
    skeleton.bones[1].local_translation = Vec3::new(0.0, 1.0, 0.0);
    let native = native_animation(
        vec![rotation_track()],
        vec![TrackValues::Quaternion(vec![
            Quat::IDENTITY.to_array(),
            Quat::IDENTITY.to_array(),
            Quat::IDENTITY.to_array(),
        ])],
        3,
        0.2,
    );
    let clip = SourceAnimation::from_native(&native).unwrap();
    let sampler = sampler(&clip, &skeleton);
    let sample = sampler
        .sample(&skeleton, 0.1, SamplePolicy::default())
        .unwrap();
    assert!(sample.pose.is_reference());
    let posed = sample.pose.globals(&skeleton).unwrap();
    assert!((posed[1].model_position - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-6);
}

#[test]
fn sampling_is_repeatable_in_any_order() {
    let skeleton = skeleton();
    let clip = source();
    let sampler = sampler(&clip, &skeleton);
    let policy = SamplePolicy {
        rule: SampleRule::Smooth,
        outside: TimeOutside::Reject,
    };
    let a = sampler.sample(&skeleton, 0.05, policy).unwrap();
    let b = sampler.sample(&skeleton, 0.15, policy).unwrap();
    let a2 = sampler.sample(&skeleton, 0.05, policy).unwrap();
    assert_eq!(a.pose, a2.pose);
    assert_ne!(a.pose, b.pose);
    let ga = a.pose.globals(&skeleton).unwrap();
    let gb = b.pose.globals(&skeleton).unwrap();
    assert!(ga[0].model_rotation.angle_between(gb[0].model_rotation) > 0.5);
    sampler.sample(&skeleton, 0.05, policy).unwrap();
    let a3 = sampler.sample(&skeleton, 0.05, policy).unwrap();
    assert_eq!(a.pose, a3.pose);
}

#[test]
fn stored_rule_returns_stored_samples() {
    let skeleton = skeleton();
    let clip = source();
    let sampler = sampler(&clip, &skeleton);
    let policy = SamplePolicy {
        rule: SampleRule::Stored,
        outside: TimeOutside::Reject,
    };
    let first = sampler.sample(&skeleton, 0.0, policy).unwrap();
    let middle = sampler.sample(&skeleton, 0.1, policy).unwrap();
    let last = sampler.sample(&skeleton, 0.2, policy).unwrap();
    let g1 = first.pose.globals(&skeleton).unwrap();
    let g2 = middle.pose.globals(&skeleton).unwrap();
    let g3 = last.pose.globals(&skeleton).unwrap();
    assert!(g1[0].model_rotation.abs_diff_eq(Quat::IDENTITY, 1e-6));
    assert!(
        g2[0]
            .model_rotation
            .abs_diff_eq(Quat::from_rotation_z(std::f32::consts::FRAC_PI_4), 1e-6)
    );
    assert!(
        g3[0]
            .model_rotation
            .abs_diff_eq(Quat::from_rotation_z(std::f32::consts::FRAC_PI_2), 1e-6)
    );
    // A time between two samples rounds to the nearest stored sample.
    let between = sampler.sample(&skeleton, 0.06, policy).unwrap();
    assert_eq!(between.pose, middle.pose);
}

#[test]
fn smooth_sampling_takes_the_shortest_quaternion_path() {
    let skeleton = skeleton();
    // Two samples that describe the same orientation with opposite signs must
    // not produce a half turn between them.
    let native = native_animation(
        vec![rotation_track()],
        vec![TrackValues::Quaternion(vec![
            Quat::IDENTITY.to_array(),
            (-Quat::IDENTITY).to_array(),
        ])],
        2,
        0.1,
    );
    let clip = SourceAnimation::from_native(&native).unwrap();
    let sampler = sampler(&clip, &skeleton);
    let sample = sampler
        .sample(
            &skeleton,
            0.05,
            SamplePolicy {
                rule: SampleRule::Smooth,
                outside: TimeOutside::Reject,
            },
        )
        .unwrap();
    let posed = sample.pose.globals(&skeleton).unwrap();
    assert!(posed[0].model_rotation.abs_diff_eq(Quat::IDENTITY, 1e-5));
}

#[test]
fn outside_policies_are_explicit() {
    let skeleton = skeleton();
    let clip = source();
    let sampler = sampler(&clip, &skeleton);
    let reject = SamplePolicy {
        rule: SampleRule::Stored,
        outside: TimeOutside::Reject,
    };
    assert_eq!(
        sampler.sample(&skeleton, -0.1, reject),
        Err(SampleError::BeforeStart { time: -0.1 })
    );
    assert!(matches!(
        sampler.sample(&skeleton, 0.3, reject),
        Err(SampleError::PastEnd { .. })
    ));
    let clamp = SamplePolicy {
        rule: SampleRule::Stored,
        outside: TimeOutside::Clamp,
    };
    let start = sampler.sample(&skeleton, 0.0, clamp).unwrap();
    let before = sampler.sample(&skeleton, -1.0, clamp).unwrap();
    assert_eq!(start.pose, before.pose);
    let end = sampler.sample(&skeleton, 0.2, clamp).unwrap();
    let past = sampler.sample(&skeleton, 5.0, clamp).unwrap();
    assert_eq!(end.pose, past.pose);
    let wrap = SamplePolicy {
        rule: SampleRule::Stored,
        outside: TimeOutside::Loop,
    };
    let wrapped = sampler.sample(&skeleton, 0.3, wrap).unwrap();
    let first = sampler.sample(&skeleton, 0.1, wrap).unwrap();
    assert_eq!(wrapped.pose, first.pose);
    assert_eq!(
        sampler.sample(&skeleton, f32::NAN, clamp),
        Err(SampleError::NonFiniteTime)
    );
}

#[test]
fn a_parent_rotation_moves_its_child_through_the_pose() {
    let skeleton = skeleton();
    let clip = source();
    let sampler = sampler(&clip, &skeleton);
    let sample = sampler
        .sample(&skeleton, 0.2, SamplePolicy::default())
        .unwrap();
    let posed = sample.pose.globals(&skeleton).unwrap();
    // The child sits at the origin with a one metre local translation at the
    // last sample; the parent's quarter turn carries it onto +Y.
    assert!((posed[1].model_position - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-5);
    assert_eq!(sample.affected_bones, vec![0, 1]);
}

#[test]
fn non_rotation_quaternions_are_rejected() {
    let native = native_animation(
        vec![rotation_track()],
        vec![TrackValues::Quaternion(vec![
            [2.0, 0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0, 0.0],
            [2.0, 0.0, 0.0, 0.0],
        ])],
        3,
        0.2,
    );
    assert!(matches!(
        SourceAnimation::from_native(&native),
        Err(ClipError::NotARotation { .. })
    ));
}

#[test]
fn an_uninterpreted_channel_is_reported_not_applied() {
    let native = native_animation(
        vec![Track {
            target: 0,
            channel_key: 0x103C_A38A,
            channel: NativeChannel::Other(0x103C_A38A),
            value: ValueType::Quaternion,
        }],
        vec![TrackValues::Quaternion(vec![
            Quat::IDENTITY.to_array(),
            Quat::IDENTITY.to_array(),
            Quat::IDENTITY.to_array(),
        ])],
        3,
        0.2,
    );
    let clip = SourceAnimation::from_native(&native).unwrap();
    let skeleton = skeleton();
    let sampler = sampler(&clip, &skeleton);
    let sample = sampler
        .sample(&skeleton, 0.1, SamplePolicy::default())
        .unwrap();
    assert!(sample.pose.is_reference());
    assert_eq!(sample.unsupported_channels, vec![0x103C_A38A]);
    assert!(sample.affected_bones.is_empty());
}

/// Nine stored samples 0.1 s apart, each a further 10 degrees about Z, so the
/// stored sample index of any time is its tenth of a second.
fn long_source() -> SourceAnimation {
    let rotations: Vec<_> = (0..9)
        .map(|index| Quat::from_rotation_z(index as f32 * std::f32::consts::PI / 18.0).to_array())
        .collect();
    let native = native_animation(
        vec![rotation_track()],
        vec![TrackValues::Quaternion(rotations)],
        9,
        0.8,
    );
    SourceAnimation::from_native(&native).unwrap()
}

#[test]
fn a_slice_evaluates_its_own_interval_only() {
    let skeleton = skeleton();
    let clip = long_source();
    let whole = sampler(&clip, &skeleton);
    assert_eq!(whole.duration(), 0.8);
    assert_eq!(whole.sample_range(), 0..=8);

    let slice = ClipSlice::new(0.3, 0.6, 1.0).unwrap();
    let part = Sampler::new(&clip, slice, &skeleton).unwrap();
    assert!((part.duration() - 0.3).abs() < 1e-6);
    assert_eq!(part.sample_range(), 3..=6);

    let policy = SamplePolicy {
        rule: SampleRule::Stored,
        outside: TimeOutside::Reject,
    };
    let start = part.sample(&skeleton, 0.0, policy).unwrap();
    assert_eq!(start.source_sample, 3);
    assert!((start.source_time - 0.3).abs() < 1e-6);
    assert_eq!(start.clip_time, 0.0);

    let end = part.sample(&skeleton, 0.3, policy).unwrap();
    assert_eq!(end.source_sample, 6);
    assert!((end.source_time - 0.6).abs() < 1e-6);

    // Clip time 0 is the slice start, not the source start: the two poses must
    // differ, because the source has already rotated by 30 degrees there.
    let source_start = whole.sample(&skeleton, 0.0, policy).unwrap();
    let ga = start.pose.globals(&skeleton).unwrap();
    let gb = source_start.pose.globals(&skeleton).unwrap();
    let angle = ga[0]
        .model_rotation
        .angle_between(gb[0].model_rotation)
        .to_degrees();
    assert!((angle - 30.0).abs() < 1e-3, "{angle}");
}

#[test]
fn a_slice_rate_maps_clip_time_onto_source_time() {
    let skeleton = skeleton();
    let clip = long_source();
    // Source seconds per clip second: twice as fast, so the 0.4 s interval
    // plays back in 0.2 s.
    let slice = ClipSlice::new(0.2, 0.6, 2.0).unwrap();
    let part = Sampler::new(&clip, slice, &skeleton).unwrap();
    assert!((part.duration() - 0.2).abs() < 1e-6);
    assert!((part.slice().source_time(0.0) - 0.2).abs() < 1e-6);
    assert!((part.slice().source_time(0.1) - 0.4).abs() < 1e-6);
    assert!((part.slice().source_time(0.2) - 0.6).abs() < 1e-6);
    assert!((part.slice().clip_time(0.5) - 0.15).abs() < 1e-6);
    assert!((part.slice().clip_sample_interval(&clip).unwrap() - 0.05).abs() < 1e-6);

    let policy = SamplePolicy {
        rule: SampleRule::Smooth,
        outside: TimeOutside::Reject,
    };
    let middle = part.sample(&skeleton, 0.1, policy).unwrap();
    assert_eq!(middle.source_sample, 4);
    let g = middle.pose.globals(&skeleton).unwrap();
    assert!(
        g[0].model_rotation
            .abs_diff_eq(Quat::from_rotation_z(std::f32::consts::PI / 4.5), 1e-5),
        "{:?}",
        g[0].model_rotation
    );
    assert!((part.clip_time_of(4) - 0.1).abs() < 1e-5);
}

#[test]
fn a_slice_must_stay_inside_its_source() {
    let clip = long_source();
    assert!(matches!(
        ClipSlice::new(0.0, 0.4, 0.0),
        Err(ClipError::Slice { .. })
    ));
    assert!(matches!(
        ClipSlice::new(0.4, 0.4, 1.0),
        Err(ClipError::Slice { .. })
    ));
    assert!(matches!(
        ClipSlice::new(f32::NAN, 0.4, 1.0),
        Err(ClipError::Slice { .. })
    ));
    assert_eq!(
        ClipSlice::new(0.0, 0.4, 1.0).unwrap().sample_range(&clip),
        Ok(0..=4)
    );

    // The slack absorbs float division, so a boundary that lands exactly on a
    // sample index is never dropped either side.
    let nudged = ClipSlice::new(0.300_001, 0.599_999, 1.0).unwrap();
    assert_eq!(nudged.sample_range(&clip), Ok(3..=6));

    // An interval outside the source is rejected, not clamped to its edge.
    assert!(matches!(
        ClipSlice::new(0.7, 0.9, 1.0).unwrap().sample_range(&clip),
        Err(ClipError::Slice { .. })
    ));
    assert!(matches!(
        ClipSlice::new(0.9, 1.0, 1.0).unwrap().sample_range(&clip),
        Err(ClipError::Slice { .. })
    ));
    assert!(matches!(
        ClipSlice::new(-0.1, 0.2, 1.0).unwrap().sample_range(&clip),
        Err(ClipError::Slice { .. })
    ));
    let skeleton_for_bounds = skeleton();
    assert_eq!(
        Sampler::new(
            &clip,
            ClipSlice::new(0.9, 1.0, 1.0).unwrap(),
            &skeleton_for_bounds
        )
        .unwrap_err()
        .to_string(),
        "the clip slice is unusable: interval 0.900000..1.000000 s is outside the source's 0..0.800000 s"
    );

    let skeleton = skeleton();
    let slice = ClipSlice::new(0.3, 0.6, 1.0).unwrap();
    let part = Sampler::new(&clip, slice, &skeleton).unwrap();
    assert_eq!(
        part.sample(
            &skeleton,
            0.35,
            SamplePolicy {
                rule: SampleRule::Stored,
                outside: TimeOutside::Reject,
            }
        ),
        Err(SampleError::PastEnd {
            time: 0.35,
            duration: part.duration(),
        })
    );
}
