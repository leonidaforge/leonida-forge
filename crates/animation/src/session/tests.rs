//! Animation-session tests on synthetic sources, skeletons and clip slices.
//!
//! The sources are built directly rather than decoded, so a test states the
//! stored timeline it means. Nothing here needs a game installation or a GPU.

use std::sync::Arc;

use glam::{Quat, Vec3};
use lforge_scene::{Bone, Skeleton};

use super::*;
use crate::{
    Channel, ClipError, PlaybackState, Provenance, SampleError, SampleRule, Samples, SourceTrack,
};

const BONE_A: u32 = 0x1111_0001;
const BONE_B: u32 = 0x1111_0002;

/// Ten stored samples 0.1 s apart; bone A turns 5 degrees per sample about Z.
fn source(key: u32) -> SourceAnimation {
    let rotations: Vec<Quat> = (0..10)
        .map(|index| Quat::from_rotation_z(index as f32 * 5f32.to_radians()))
        .collect();
    let translations: Vec<Vec3> = (0..10)
        .map(|index| Vec3::new(0.1 * index as f32, 0.0, 0.0))
        .collect();
    SourceAnimation {
        provenance: Provenance {
            key,
            at: 0xA0C0,
            name: Some("pack:/test.anim".to_string()),
            encodings: vec![0, 10],
        },
        duration: 0.9,
        frame_count: 10,
        sample_interval: 0.1,
        tracks: vec![
            SourceTrack {
                target: BONE_A,
                channel_key: lforge_rage9::clip::CHANNEL_BONE_ROTATION,
                channel: Channel::BoneRotation,
                samples: Samples::Rotations(rotations),
            },
            SourceTrack {
                target: BONE_B,
                channel_key: lforge_rage9::clip::CHANNEL_BONE_TRANSLATION,
                channel: Channel::BoneTranslation,
                samples: Samples::Translations(translations),
            },
            SourceTrack {
                target: 0x2222_0001,
                channel_key: 0x103C_A38A,
                channel: Channel::Other(0x103C_A38A),
                samples: Samples::Scalars(vec![1.0; 10]),
            },
            SourceTrack {
                target: 0xDEAD_BEEF,
                channel_key: lforge_rage9::clip::CHANNEL_BONE_ROTATION,
                channel: Channel::BoneRotation,
                samples: Samples::Rotations(vec![Quat::IDENTITY; 10]),
            },
        ],
        undecoded_tracks: 0,
        timing_consistent: true,
        issues: Vec::new(),
    }
}

fn bone(name: &str, index: usize, parent: Option<usize>, identifier: u32) -> Bone {
    Bone {
        name: Some(name.to_string()),
        index,
        parent,
        identifier: Some(identifier),
        identifier16: Some(index as u16),
        local_translation: Vec3::ZERO,
        local_rotation: Quat::IDENTITY,
        local_scale: Vec3::ONE,
        model_rotation: Quat::IDENTITY,
        model_position: Vec3::ZERO,
        inverse_bind: None,
    }
}

fn skeleton() -> Arc<Skeleton> {
    Arc::new(Skeleton {
        bones: vec![
            bone("SKEL_ROOT", 0, None, BONE_A),
            bone("SKEL_CHILD", 1, Some(0), BONE_B),
        ],
        roots: vec![0],
        max_depth: 2,
    })
}

/// A session over the middle of the source: samples 3 to 7 at rate 1.0.
fn session() -> AnimationSession {
    let slice = ClipSlice::new(0.3, 0.7, 1.0).unwrap();
    AnimationSession::new(Arc::new(source(0xAAAA_0001)), slice, skeleton()).unwrap()
}

#[test]
fn a_session_binds_its_slice_and_reports_the_range() {
    let session = session();
    assert_eq!(session.sample_range(), 3..=7);
    assert!((session.duration() - 0.4).abs() < 1e-6);
    assert_eq!(session.skeleton().bones.len(), 2);
    assert_eq!(session.state(), PlaybackState::Ready);
    assert_eq!(session.rule(), SampleRule::Stored);
}

#[test]
fn clip_local_zero_resolves_to_the_slice_start_sample() {
    let session = session();
    let sample = session.sample_at(0.0).unwrap();
    assert_eq!(sample.source_sample, 3);
    assert!((sample.source_time - 0.3).abs() < 1e-6);
    assert_eq!(sample.clip_time, 0.0);
}

#[test]
fn the_shape_of_the_bound_pose_is_the_source_rotation_at_that_sample() {
    let session = session();
    // Stored sample 3 turns bone A 15 degrees about Z from the bind pose.
    let sample = session.sample_at(0.0).unwrap();
    let delta = sample.pose.rotation(0).unwrap();
    let expected = Quat::from_rotation_z(15f32.to_radians());
    assert!(delta.abs_diff_eq(expected, 1e-5), "{delta:?}");
    assert_eq!(sample.affected_bones, vec![0, 1]);
}

#[test]
fn the_summary_separates_resolved_unresolved_and_unknown() {
    let session = session();
    let summary = session.summary();
    assert_eq!(summary.total_tracks, 4);
    assert_eq!(summary.rotation_tracks, 2);
    assert_eq!(summary.translation_tracks, 1);
    assert_eq!(summary.unknown_channel_tracks, 1);
    assert_eq!(summary.recognised_skeletal_tracks, 3);
    assert_eq!(summary.resolved_skeletal_tracks, 2);
    assert_eq!(summary.unresolved_skeletal_tracks, 1);
    assert_eq!(summary.distinct_unresolved_targets, 1);
    assert_eq!(summary.ambiguous_targets, 0);
    assert_eq!(summary.duplicate_bindings, 0);
    assert_eq!(summary.unique_driven_bones, 2);
    assert!(summary.supported());
    assert!(summary.partial());
}

#[test]
fn a_skeleton_with_no_matching_identifier_supports_no_pose() {
    let bare = Arc::new(Skeleton {
        bones: vec![bone("OTHER", 0, None, 0x7777_0001)],
        roots: vec![0],
        max_depth: 1,
    });
    let slice = ClipSlice::new(0.3, 0.7, 1.0).unwrap();
    let session =
        AnimationSession::new(Arc::new(source(1)), slice, bare).expect("the slice itself is valid");
    let summary = session.summary();
    assert!(!summary.supported());
    assert_eq!(summary.resolved_skeletal_tracks, 0);
    // The clip is still inspectable; sampling yields a reference pose.
    let sample = session.sample_at(0.0).unwrap();
    assert!(sample.pose.is_reference());
    assert!(sample.affected_bones.is_empty());
}

#[test]
fn an_empty_source_is_rejected() {
    let mut empty = source(1);
    empty.tracks.clear();
    empty.frame_count = 0;
    let slice = ClipSlice::new(0.0, 0.1, 1.0).unwrap();
    let error = AnimationSession::new(Arc::new(empty), slice, skeleton()).unwrap_err();
    assert_eq!(error, SampleError::Empty);
}

#[test]
fn a_slice_outside_the_source_is_rejected() {
    let slice = ClipSlice::new(0.5, 2.0, 1.0).unwrap();
    let error = AnimationSession::new(Arc::new(source(1)), slice, skeleton()).unwrap_err();
    assert!(matches!(
        error,
        SampleError::Slice(crate::ClipError::Slice { .. })
    ));
}

#[test]
fn a_rate_scaled_slice_maps_clip_time_onto_source_time() {
    // Source samples 2 to 8, replayed at twice the speed: 0.6 s of source in
    // 0.3 s of clip time.
    let slice = ClipSlice::new(0.2, 0.8, 2.0).unwrap();
    let session = AnimationSession::new(Arc::new(source(1)), slice, skeleton()).unwrap();
    assert!((session.duration() - 0.3).abs() < 1e-6);
    assert_eq!(session.sample_range(), 2..=8);
    assert_eq!(session.sample_at(0.0).unwrap().source_sample, 2);
    let middle = session.sample_at(0.15).unwrap();
    assert!((middle.source_time - 0.5).abs() < 1e-6);
    assert_eq!(middle.source_sample, 5);
    let end = session.sample_at(session.duration()).unwrap();
    assert!((end.source_time - 0.8).abs() < 1e-6);
    assert_eq!(end.source_sample, 8);
}

#[test]
fn stepping_moves_between_stored_samples_only() {
    let mut session = session();
    // Start at the first stored sample of the slice.
    session.seek(0.0, session.sample_endpoints().0);
    let first = session.sample().unwrap();
    assert_eq!(first.source_sample, 3);
    let next = session.step_sample(0.0, 1).unwrap();
    assert_eq!(next.source_sample, 4);
    let next = session.step_sample(0.0, 1).unwrap();
    assert_eq!(next.source_sample, 5);
    let back = session.step_sample(0.0, -1).unwrap();
    assert_eq!(back.source_sample, 4);
}

#[test]
fn stepping_stops_at_both_ends_of_the_slice() {
    let mut session = session();
    // Walk past the end.
    for _ in 0..20 {
        session.step_sample(0.0, 1).unwrap();
    }
    assert_eq!(session.sample().unwrap().source_sample, 7);
    assert!((session.position() - session.sample_endpoints().1).abs() < 1e-6);
    // Walk past the start.
    for _ in 0..20 {
        session.step_sample(0.0, -1).unwrap();
    }
    assert_eq!(session.sample().unwrap().source_sample, 3);
    assert!((session.position() - session.sample_endpoints().0).abs() < 1e-6);
    // Never outside the slice.
    let sample = session.sample().unwrap();
    assert!(session.sample_range().contains(&sample.source_sample));
}

#[test]
fn stepping_from_an_interpolated_position_lands_on_a_stored_sample() {
    let mut session = session();
    session.set_rule(SampleRule::Smooth);
    // 0.05 s past the first sample: between stored samples 3 and 4.
    session.seek(0.0, 0.05);
    let forward = session.step_sample(0.0, 1).unwrap();
    assert_eq!(forward.source_sample, 4);
    session.seek(0.0, 0.05);
    let backward = session.step_sample(0.0, -1).unwrap();
    assert_eq!(backward.source_sample, 3);
}

#[test]
fn changing_the_rule_keeps_the_position() {
    let mut session = session();
    session.seek(0.0, 0.15);
    let stored = session.sample().unwrap();
    session.set_rule(SampleRule::Smooth);
    let smooth = session.sample().unwrap();
    assert!((session.position() - 0.15).abs() < 1e-6);
    // The two rules report the sample they evaluate differently: stored
    // rounds to the nearest, smooth starts at the lower one of the pair.
    assert_eq!(stored.source_sample, 5);
    assert_eq!(smooth.source_sample, 4);
    assert_ne!(stored.pose, smooth.pose);
}

#[test]
fn stopping_returns_the_playhead_to_the_clip_start() {
    let mut session = session();
    session.play(0.0);
    session.advance(0.2);
    assert!(session.position() > 0.0);
    session.stop();
    assert_eq!(session.position(), 0.0);
    assert_eq!(session.state(), PlaybackState::Ready);
    assert_eq!(session.sample().unwrap().source_sample, 3);
}

#[test]
fn a_seek_evaluates_the_requested_clip_time_exactly() {
    let mut session = session();
    session.seek(5.0, 0.2);
    let sample = session.sample().unwrap();
    assert!((sample.source_time - 0.5).abs() < 1e-6);
    assert_eq!(sample.source_sample, 5);
}

#[test]
fn two_sessions_over_the_same_key_do_not_share_state() {
    let mut first = session();
    let second = session();
    first.seek(0.0, 0.3);
    first.set_rule(SampleRule::Smooth);
    first.set_speed(0.0, 2.0);
    assert_eq!(second.position(), 0.0);
    assert_eq!(second.rule(), SampleRule::Stored);
    assert_eq!(second.speed(), 1.0);
    assert_eq!(
        first.source().provenance.key,
        second.source().provenance.key
    );
}

#[test]
fn sampling_never_leaves_the_selected_slice() {
    let mut session = session();
    for position in [0.0, 0.05, 0.1, 0.25, 0.39, 0.4] {
        session.seek(0.0, position);
        let sample = session.sample().unwrap();
        assert!(
            session.sample_range().contains(&sample.source_sample),
            "position {position} sampled {}",
            sample.source_sample
        );
    }
}

#[test]
fn the_endpoint_sample_is_the_last_stored_sample_of_the_slice() {
    let session = session();
    let sample = session.sample_at(session.duration()).unwrap();
    assert_eq!(sample.source_sample, 7);
    assert!((sample.source_time - 0.7).abs() < 1e-6);
}

#[test]
fn a_slice_of_one_sample_reports_a_zero_duration_and_cannot_play() {
    let one = source(1);
    // Samples 4 to 4: a single stored sample, so the clip time span is zero.
    let slice = ClipSlice::new(0.4, 0.4, 1.0);
    assert!(matches!(slice, Err(ClipError::Slice { .. })));
    // Build the degenerate case through a slice whose ends differ by less than
    // one sample interval but still select one sample: 0.35 to 0.45.
    let slice = ClipSlice::new(0.35, 0.45, 1.0).unwrap();
    let session = AnimationSession::new(Arc::new(one), slice, skeleton()).unwrap();
    assert_eq!(session.sample_range(), 4..=4);
    assert!((session.sample_endpoints().0 - session.sample_endpoints().1).abs() < 1e-6);
    assert_eq!(session.sample_at(0.0).unwrap().source_sample, 4);
}
