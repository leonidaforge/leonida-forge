//! Tests on the playback panel's non-visual behaviour.
//!
//! The panel is a thin layer over the tested session and controller; these
//! tests pin the parts it owns: the throttle that bounds sampling, and the
//! timeline mapping that turns a pointer position into clip time.

use super::*;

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
}

#[test]
fn the_sample_throttle_is_short_and_positive() {
    // The guard bounds sampling under bursts of redraws; it must be far below a
    // visible frame and above zero so it cannot divide anything.
    assert!(MIN_SAMPLE_INTERVAL > Duration::ZERO);
    assert!(MIN_SAMPLE_INTERVAL <= Duration::from_millis(16));
}

#[test]
fn the_offered_speeds_are_the_documented_set() {
    assert_eq!(SPEEDS, [0.25, 0.5, 1.0, 1.5, 2.0]);
}
