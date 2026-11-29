//! Deterministic playback-clock tests.
//!
//! Every test supplies its own time values. Nothing here sleeps, waits for a
//! render callback or depends on the scheduler, so the expected numbers are
//! exact.

use super::*;

fn controller(duration: f32) -> PlaybackController {
    let mut controller = PlaybackController::new();
    controller.load(duration);
    controller
}

#[test]
fn a_new_controller_is_empty() {
    let controller = PlaybackController::new();
    assert_eq!(controller.state(), PlaybackState::Empty);
    assert!(!controller.is_loaded());
    assert_eq!(controller.position(), 0.0);
    assert_eq!(controller.duration(), 0.0);
    assert_eq!(controller.speed(), 1.0);
    assert!(!controller.looping());
}

#[test]
fn loading_a_clip_prepares_it_without_playing() {
    let controller = controller(2.0);
    assert_eq!(controller.state(), PlaybackState::Ready);
    assert!(controller.is_loaded());
    assert!(!controller.is_playing());
    assert_eq!(controller.duration(), 2.0);
    assert_eq!(controller.position(), 0.0);
}

#[test]
fn clearing_returns_to_empty_and_keeps_the_user_policy() {
    let mut controller = controller(2.0);
    controller.set_looping(true);
    controller.set_speed(0.0, 1.5);
    controller.clear();
    assert_eq!(controller.state(), PlaybackState::Empty);
    assert!(controller.looping());
    assert_eq!(controller.speed(), 1.5);
}

#[test]
fn play_pause_and_resume_keep_the_position_exact() {
    let mut controller = controller(4.0);
    controller.play(10.0);
    assert_eq!(controller.state(), PlaybackState::Playing);
    controller.advance(11.0);
    assert!((controller.position() - 1.0).abs() < 1e-6);
    controller.pause(11.0);
    assert_eq!(controller.state(), PlaybackState::Paused);
    assert!((controller.position() - 1.0).abs() < 1e-6);
    // A paused clock does not advance however much time passes.
    assert!(!controller.advance(50.0));
    assert!((controller.position() - 1.0).abs() < 1e-6);
    // Resuming anchors at the new time, so the pause contributes no drift.
    controller.play(50.0);
    controller.advance(51.0);
    assert!((controller.position() - 2.0).abs() < 1e-6);
}

#[test]
fn ten_seconds_of_playback_is_the_same_at_any_frame_opportunity_count() {
    let mut one = controller(20.0);
    let mut ten = controller(20.0);
    let mut sixty = controller(20.0);
    one.play(0.0);
    ten.play(0.0);
    sixty.play(0.0);
    one.advance(10.0);
    for step in 1..=10 {
        ten.advance(step as f64);
    }
    for step in 1..=600 {
        sixty.advance(step as f64 / 60.0);
    }
    assert!((one.position() - 10.0).abs() < 1e-5);
    assert!((ten.position() - 10.0).abs() < 1e-5);
    assert!((sixty.position() - 10.0).abs() < 1e-5);
}

#[test]
fn a_late_callback_does_not_change_the_rate() {
    let mut controller = controller(10.0);
    controller.play(0.0);
    // The renderer missed a second of frames; the logical position is still
    // derived from the anchor rather than advanced by one frame per callback.
    controller.advance(1.0);
    controller.advance(2.0);
    assert!((controller.position() - 2.0).abs() < 1e-6);
}

#[test]
fn stop_returns_to_the_start() {
    let mut controller = controller(2.0);
    controller.play(0.0);
    controller.advance(1.5);
    controller.stop();
    assert_eq!(controller.state(), PlaybackState::Ready);
    assert_eq!(controller.position(), 0.0);
    // A stopped controller stays put until played again.
    controller.advance(100.0);
    assert_eq!(controller.position(), 0.0);
}

#[test]
fn a_seek_while_paused_moves_the_playhead_without_playing() {
    let mut controller = controller(4.0);
    controller.seek(0.0, 1.25);
    assert_eq!(controller.state(), PlaybackState::Ready);
    assert!((controller.position() - 1.25).abs() < 1e-6);
}

#[test]
fn a_seek_while_playing_reanchors_the_clock() {
    let mut controller = controller(4.0);
    controller.play(0.0);
    controller.advance(1.0);
    controller.seek(1.0, 3.0);
    assert!((controller.position() - 3.0).abs() < 1e-6);
    controller.advance(1.5);
    assert!((controller.position() - 3.5).abs() < 1e-6);
}

#[test]
fn a_seek_is_clamped_to_the_clip() {
    let mut controller = controller(2.0);
    controller.seek(0.0, -5.0);
    assert_eq!(controller.position(), 0.0);
    controller.seek(0.0, 99.0);
    assert_eq!(controller.position(), 2.0);
}

#[test]
fn the_exact_endpoint_is_reached_and_then_the_clock_stops() {
    let mut controller = controller(1.0);
    controller.play(0.0);
    controller.advance(1.0);
    assert_eq!(controller.position(), 1.0);
    // Exactly at the endpoint the clip has not overrun, so it is still playing.
    assert_eq!(controller.state(), PlaybackState::Playing);
    controller.advance(2.0);
    assert_eq!(controller.state(), PlaybackState::Ended);
    assert_eq!(controller.position(), 1.0);
    // The final pose stays; the clock does no further work.
    assert!(!controller.advance(500.0));
    assert_eq!(controller.position(), 1.0);
}

#[test]
fn play_after_the_end_restarts_from_the_beginning() {
    let mut controller = controller(1.0);
    controller.play(0.0);
    controller.advance(2.0);
    assert_eq!(controller.state(), PlaybackState::Ended);
    controller.play(2.0);
    assert_eq!(controller.state(), PlaybackState::Playing);
    assert_eq!(controller.position(), 0.0);
    controller.advance(2.5);
    assert!((controller.position() - 0.5).abs() < 1e-6);
}

#[test]
fn seeking_back_from_the_end_leaves_the_ended_state() {
    let mut controller = controller(1.0);
    controller.play(0.0);
    controller.advance(2.0);
    controller.seek(2.0, 0.25);
    assert_eq!(controller.state(), PlaybackState::Paused);
    assert!((controller.position() - 0.25).abs() < 1e-6);
}

#[test]
fn looping_wraps_within_the_clip() {
    let mut controller = controller(2.0);
    controller.set_looping(true);
    controller.play(0.0);
    controller.advance(3.0);
    assert_eq!(controller.state(), PlaybackState::Playing);
    assert!((controller.position() - 1.0).abs() < 1e-6);
}

#[test]
fn looping_handles_several_complete_loops_in_one_elapsed_interval() {
    let mut controller = controller(2.0);
    controller.set_looping(true);
    controller.play(0.0);
    // 25.5 s over a 2 s loop is 12 complete loops and a 1.5 s remainder.
    controller.advance(25.5);
    assert!((controller.position() - 1.5).abs() < 1e-5);
    assert_eq!(controller.state(), PlaybackState::Playing);
    // Reaching the endpoint exactly does not wrap yet; the next interval does.
    controller.advance(26.0);
    assert!((controller.position() - 2.0).abs() < 1e-5);
    controller.advance(26.5);
    assert!((controller.position() - 0.5).abs() < 1e-5);
    assert_eq!(controller.state(), PlaybackState::Playing);
}

#[test]
fn a_speed_change_keeps_the_logical_position() {
    let mut controller = controller(10.0);
    controller.play(0.0);
    controller.advance(1.0);
    controller.set_speed(1.0, 2.0);
    assert!((controller.position() - 1.0).abs() < 1e-6);
    controller.advance(2.0);
    assert!((controller.position() - 3.0).abs() < 1e-6);
    // A speed change is measured from the moment it is made: the interval
    // before it runs at the old speed, the interval after it at the new one.
    controller.set_speed(2.0, 0.5);
    assert!((controller.position() - 3.0).abs() < 1e-6);
    controller.advance(3.0);
    assert!((controller.position() - 3.5).abs() < 1e-6);
}

#[test]
fn speed_changes_while_paused_apply_to_the_next_play() {
    let mut controller = controller(10.0);
    controller.set_speed(0.0, 2.0);
    controller.play(0.0);
    controller.advance(1.0);
    assert!((controller.position() - 2.0).abs() < 1e-6);
}

#[test]
fn the_speed_is_bounded_and_non_finite_speed_is_ignored() {
    let mut controller = controller(10.0);
    controller.set_speed(0.0, 1000.0);
    assert_eq!(controller.speed(), MAX_SPEED);
    controller.set_speed(0.0, 0.0);
    assert_eq!(controller.speed(), MIN_SPEED);
    controller.set_speed(0.0, f32::NAN);
    assert_eq!(controller.speed(), 1.0);
}

#[test]
fn a_non_finite_time_is_ignored() {
    let mut controller = controller(4.0);
    controller.play(0.0);
    assert!(!controller.advance(f64::NAN));
    assert_eq!(controller.position(), 0.0);
    // A negative elapsed interval is a clock that went backwards; it cannot
    // rewind the playhead.
    assert!(!controller.advance(-5.0));
}

#[test]
fn a_zero_duration_clip_never_advances() {
    let mut controller = controller(0.0);
    assert_eq!(controller.state(), PlaybackState::Ready);
    controller.play(0.0);
    assert_eq!(controller.state(), PlaybackState::Ended);
    assert_eq!(controller.position(), 0.0);
    assert!(!controller.advance(10.0));
    // Looping a zero-duration clip must not divide by zero.
    controller.set_looping(true);
    controller.play(0.0);
    assert_eq!(controller.state(), PlaybackState::Ended);
    assert_eq!(controller.position(), 0.0);
}

#[test]
fn a_non_finite_duration_loads_as_zero() {
    for duration in [f32::NAN, f32::INFINITY, -1.0] {
        let controller = controller(duration);
        assert_eq!(controller.duration(), 0.0);
        assert_eq!(controller.state(), PlaybackState::Ready);
    }
}
