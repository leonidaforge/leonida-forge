//! Tests on the playback panel's non-visual behaviour.
//!
//! The panel is a thin shell over [`PlaybackCore`]. These tests drive the core
//! with an explicit clock and synthetic sources, so every claim about the
//! clock, the endpoints, the counters and the binding lifecycle is asserted
//! without a window, a GPU, a game install or a real-time sleep. The pointer
//! mapping test covers the one piece of arithmetic the panel owns itself.

use super::*;
use lforge_animation::PlaybackState;
use lforge_scene::Pose;

use crate::viewers::fixtures;

/// A slice covering stored samples 2..=6, which is 0.4 s of clip time.
fn slice() -> ClipSlice {
    ClipSlice::new(0.2, 0.6, 1.0).expect("a slice")
}

fn core_with_clip() -> PlaybackCore {
    let mut core = PlaybackCore::new();
    core.attach(fixtures::skeleton(), "fixture model".to_string());
    core.set_clip(
        Arc::new(fixtures::source(0xAAAA_0001)),
        slice(),
        "fixture clip".to_string(),
    )
    .expect("a session");
    core
}

#[test]
fn the_timeline_maps_pointer_positions_onto_the_clip() {
    let mut panel = PlaybackPanel::new();
    panel.timeline_bounds = Some(Bounds::new(
        Point {
            x: px(100.),
            y: px(40.),
        },
        gpui::size(px(400.), px(22.)),
    ));
    let fraction = |x: f32| {
        panel.fraction_at(Point {
            x: px(x),
            y: px(50.),
        })
    };
    assert_eq!(fraction(100.0), Some(0.0));
    assert_eq!(fraction(300.0), Some(0.5));
    assert_eq!(fraction(500.0), Some(1.0));
    // A pointer outside the bar clamps instead of seeking past the clip.
    assert_eq!(fraction(20.0), Some(0.0));
    assert_eq!(fraction(900.0), Some(1.0));
}

#[test]
fn a_panel_without_a_painted_timeline_maps_nothing() {
    let panel = PlaybackPanel::new();
    assert_eq!(
        panel.fraction_at(Point {
            x: px(10.),
            y: px(10.)
        }),
        None
    );
}

#[test]
fn a_default_panel_has_no_clip_and_no_session() {
    let panel = PlaybackPanel::new();
    assert!(!panel.has_clip());
    assert!(panel.session().is_none());
    assert!(panel.source().is_none());
    assert!(!panel.is_playing());
    assert_eq!(panel.counters(), PanelCounters::default());
}

#[test]
fn the_sample_throttle_is_short_and_positive() {
    // The guard bounds sampling under bursts of redraws; it must be far below a
    // visible frame and above zero so it cannot divide anything.
    assert!(MIN_SAMPLE_INTERVAL > Duration::ZERO);
    assert!(MIN_SAMPLE_INTERVAL <= Duration::from_millis(16));
}

#[test]
fn a_session_binds_the_slice_of_the_attached_skeleton() {
    let core = core_with_clip();
    let session = core.session().expect("a session");
    assert_eq!(session.sample_range(), 2..=6);
    assert!((session.duration() - 0.4).abs() < 1e-6);
    assert_eq!(session.skeleton().bones.len(), 2);
    assert_eq!(core.counters().session_builds, 1);
}

#[test]
fn the_first_sample_is_the_first_stored_sample_of_the_slice() {
    let mut core = core_with_clip();
    core.resample().expect("a frame");
    let sample = core.sample().expect("a sample");
    assert_eq!(sample.source_sample, 2);
    assert!((sample.source_time - 0.2).abs() < 1e-6);
    assert_eq!(sample.clip_time, 0.0);
    assert_eq!(sample.rule, SampleRule::Stored);
    assert!(!sample.interpolated);
}

#[test]
fn the_sample_reports_the_delta_the_pose_applied() {
    let mut core = core_with_clip();
    core.seek(0.0, 0.0);
    core.resample().expect("a frame");
    let sample = core.sample().expect("a sample");
    // Track 0 is the rotation on bone A; stored sample 2 turns it 10 degrees.
    let applied = sample.applied[0].expect("a resolved rotation track");
    let expected = glam::Quat::from_rotation_z(10f32.to_radians());
    assert!(applied.rotation.abs_diff_eq(expected, 1e-5), "{applied:?}");
    // Track 1 is the translation on bone B; stored sample 2 moved it 0.2 m.
    let translation = sample.applied[1].expect("a resolved translation track");
    assert!((translation.translation.x - 0.2).abs() < 1e-5);
    // Track 2 carries a channel this build does not interpret, and track 3
    // names a target no fixture bone carries.
    assert!(sample.applied[2].is_none());
    assert!(sample.applied[3].is_none());
    assert_eq!(sample.applied.len(), 4);
}

#[test]
fn a_smooth_sample_says_which_rule_produced_it() {
    let mut core = core_with_clip();
    core.set_rule(SampleRule::Smooth);
    core.seek(0.0, 0.15);
    core.resample().expect("a frame");
    let sample = core.sample().expect("a sample");
    assert_eq!(sample.rule, SampleRule::Smooth);
    assert!(sample.interpolated);
    assert_eq!(sample.source_sample, 3);
}

#[test]
fn the_clock_follows_elapsed_time_not_the_number_of_callbacks() {
    let mut core = core_with_clip();
    core.play(100.0);
    assert!(core.advance(100.25));
    assert!((core.session().unwrap().position() - 0.25).abs() < 1e-6);
    // One late callback covering the rest of the clip lands on the endpoint.
    core.advance(100.75);
    assert!((core.session().unwrap().position() - 0.4).abs() < 1e-6);
    assert_eq!(core.session().unwrap().state(), PlaybackState::Ended);
}

#[test]
fn many_small_steps_and_one_late_step_reach_the_same_position() {
    let mut stepped = core_with_clip();
    stepped.play(0.0);
    for step in 1..=10 {
        stepped.advance(f64::from(step) / 100.0);
    }
    let mut late = core_with_clip();
    late.play(0.0);
    late.advance(0.1);
    assert!(
        (stepped.session().unwrap().position() - late.session().unwrap().position()).abs() < 1e-6
    );
    assert!((late.session().unwrap().position() - 0.1).abs() < 1e-6);
}

#[test]
fn a_speed_change_keeps_the_position_and_reanchors() {
    let mut core = core_with_clip();
    core.play(0.0);
    core.advance(0.1);
    let before = core.session().unwrap().position();
    core.set_speed(0.1, 2.0);
    assert!((core.session().unwrap().position() - before).abs() < 1e-6);
    core.advance(0.2);
    // Half the time at twice the speed is the same distance.
    assert!((core.session().unwrap().position() - (before + 0.2)).abs() < 1e-6);
}

#[test]
fn a_pause_holds_the_position_and_a_resume_does_not_jump() {
    let mut core = core_with_clip();
    core.play(0.0);
    core.advance(0.15);
    core.pause(0.15);
    let paused = core.session().unwrap().position();
    assert!((paused - 0.15).abs() < 1e-6);
    assert_eq!(core.session().unwrap().state(), PlaybackState::Paused);
    // A late resume call still starts from the paused position.
    core.play(50.0);
    assert!((core.session().unwrap().position() - paused).abs() < 1e-6);
    core.advance(50.05);
    assert!((core.session().unwrap().position() - (paused + 0.05)).abs() < 1e-6);
}

#[test]
fn a_finished_clip_keeps_its_last_sample_and_play_restarts_at_zero() {
    let mut core = core_with_clip();
    core.play(0.0);
    core.advance(1.0);
    core.resample().expect("an endpoint frame");
    let sample = core.sample().expect("a sample");
    assert_eq!(sample.source_sample, 6);
    assert_eq!(core.session().unwrap().state(), PlaybackState::Ended);
    // A further advance changes nothing: the endpoint is sticky.
    assert!(!core.advance(2.0));
    assert!((core.session().unwrap().position() - 0.4).abs() < 1e-6);
    core.play(3.0);
    assert!((core.session().unwrap().position() - 0.0).abs() < 1e-6);
    assert_eq!(core.session().unwrap().state(), PlaybackState::Playing);
}

#[test]
fn stop_returns_to_the_first_stored_sample() {
    let mut core = core_with_clip();
    core.play(0.0);
    core.advance(0.2);
    core.stop();
    assert_eq!(core.session().unwrap().state(), PlaybackState::Ready);
    core.resample().expect("a frame");
    assert_eq!(core.sample().expect("a sample").source_sample, 2);
}

#[test]
fn looping_wraps_inside_the_slice_in_bounded_time() {
    let mut core = core_with_clip();
    core.set_looping(true);
    core.play(0.0);
    // One call spanning an hour of clip time must still land inside the slice.
    assert!(core.advance(3_600.0));
    let position = core.session().unwrap().position();
    assert!((0.0..0.4).contains(&position), "{position}");
    assert_eq!(core.session().unwrap().state(), PlaybackState::Playing);
}

#[test]
fn stepping_from_an_interpolated_position_lands_on_a_stored_sample() {
    let mut core = core_with_clip();
    core.set_rule(SampleRule::Smooth);
    core.seek(0.0, 0.13);
    core.resample().expect("an interpolated frame");
    core.step(0.0, 1);
    core.resample().expect("a stepped frame");
    let sample = core.sample().expect("a sample");
    // Clip time 0.13 sits between stored samples 3 and 4, so a step forward
    // lands on sample 4 and not on the next interpolated position.
    assert_eq!(sample.source_sample, 4);
    assert!((sample.source_time - 0.4).abs() < 1e-6);
}

#[test]
fn stepping_at_either_end_stays_inside_the_slice() {
    let mut core = core_with_clip();
    for _ in 0..20 {
        core.step(0.0, 1);
    }
    core.resample().expect("a frame");
    assert_eq!(core.sample().expect("a sample").source_sample, 6);
    for _ in 0..20 {
        core.step(0.0, -1);
    }
    core.resample().expect("a frame");
    assert_eq!(core.sample().expect("a sample").source_sample, 2);
}

#[test]
fn an_idle_core_samples_nothing_and_grants_nothing() {
    let mut core = core_with_clip();
    core.resample().expect("an initial frame");
    let settled = core.counters();
    for _ in 0..20 {
        assert!(!core.advance(1.0));
    }
    assert_eq!(core.counters(), settled);
    assert!(!core.is_playing());
}

#[test]
fn an_ended_core_does_not_sample_again() {
    let mut core = core_with_clip();
    core.play(0.0);
    core.advance(10.0);
    let settled = core.counters();
    for _ in 0..20 {
        assert!(!core.advance(11.0));
    }
    assert_eq!(core.counters(), settled);
    assert_eq!(core.session().unwrap().state(), PlaybackState::Ended);
}

#[test]
fn replacing_the_target_rebuilds_the_session_against_the_new_skeleton() {
    let mut core = core_with_clip();
    assert_eq!(core.counters().session_builds, 1);
    core.attach(fixtures::foreign_skeleton(), "other model".to_string());
    assert_eq!(core.counters().session_builds, 2);
    let session = core.session().expect("a rebuilt session");
    // The new skeleton holds no identifier the source names, so the binding
    // resolves nothing and the pose stays at the reference pose.
    let summary = session.summary();
    assert_eq!(summary.resolved_skeletal_tracks, 0);
    assert!(!summary.supported());
    core.resample().expect("a frame");
    assert_eq!(core.sample().expect("a sample").applied, vec![None; 4]);
}

#[test]
fn detaching_keeps_the_clip_for_a_later_target() {
    let mut core = core_with_clip();
    core.detach();
    assert!(core.session().is_none());
    assert!(core.has_clip());
    core.attach(fixtures::skeleton(), "fixture model".to_string());
    assert!(core.session().is_some());
    assert_eq!(core.counters().session_builds, 2);
}

#[test]
fn clearing_the_clip_drops_the_session_and_the_sample() {
    let mut core = core_with_clip();
    core.resample().expect("a frame");
    core.clear_clip();
    assert!(!core.has_clip());
    assert!(core.session().is_none());
    assert!(core.sample().is_none());
    assert!(core.error().is_none());
}

#[test]
fn a_slice_outside_the_source_is_refused_with_a_reason() {
    let mut core = PlaybackCore::new();
    core.attach(fixtures::skeleton(), "fixture model".to_string());
    let outcome = core.set_clip(
        Arc::new(fixtures::source(0xAAAA_0001)),
        ClipSlice::new(2.0, 3.0, 1.0).expect("a syntactically valid slice"),
        "outside".to_string(),
    );
    assert!(outcome.is_err());
    assert!(
        core.error()
            .is_some_and(|error| error.contains("cannot be sampled"))
    );
    assert!(core.session().is_none());
}

#[test]
fn two_cores_keep_independent_sessions() {
    let mut first = core_with_clip();
    let mut second = PlaybackCore::new();
    second.attach(fixtures::foreign_skeleton(), "other".to_string());
    second
        .set_clip(
            Arc::new(fixtures::source(0xBBBB_0002)),
            slice(),
            "other clip".to_string(),
        )
        .expect("a session");
    first.play(0.0);
    first.advance(0.2);
    assert!((first.session().unwrap().position() - 0.2).abs() < 1e-6);
    assert!((second.session().unwrap().position() - 0.0).abs() < 1e-6);
    assert_eq!(second.source().unwrap().provenance.key, 0xBBBB_0002);
    assert_eq!(first.source().unwrap().provenance.key, 0xAAAA_0001);
}

#[test]
fn a_reference_pose_is_what_an_unbound_skeleton_holds() {
    let mut core = core_with_clip();
    core.attach(fixtures::foreign_skeleton(), "other".to_string());
    core.resample().expect("a frame");
    let sample = core.session().unwrap().sample().expect("a sample");
    assert!(sample.pose.is_reference());
    let reference = Pose::reference(core.skeleton().expect("a skeleton"));
    assert_eq!(sample.pose, reference);
}

#[test]
fn the_offered_speeds_are_the_documented_set() {
    assert_eq!(SPEEDS, [0.25, 0.5, 1.0, 1.5, 2.0]);
}
