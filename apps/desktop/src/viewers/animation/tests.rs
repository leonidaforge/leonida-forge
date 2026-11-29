//! Tests on the Animation Viewer's reporting helpers.

use glam::{Quat, Vec3};
use lforge_animation::Samples;

use super::*;

#[test]
fn a_constant_track_is_named_constant_and_a_moving_one_is_not() {
    let constant = Samples::Rotations(vec![Quat::IDENTITY; 4]);
    assert!(describe_value(&constant).contains("constant"));
    let moving = Samples::Rotations(vec![
        Quat::IDENTITY,
        Quat::from_rotation_z(0.2),
        Quat::IDENTITY,
        Quat::IDENTITY,
    ]);
    assert!(describe_value(&moving).contains("animated"));
    let single = Samples::Scalars(vec![1.0]);
    assert!(describe_value(&single).contains("animated"));
}

#[test]
fn an_undecoded_track_reports_its_type_without_inventing_values() {
    let samples = Samples::Undecoded { value_type: 9 };
    assert!(describe_value(&samples).contains("undecoded value type 0x9"));
    assert_eq!(stored_value(&samples, 0), None);
}

#[test]
fn stored_values_are_read_by_source_sample_index() {
    let samples = Samples::Translations(vec![Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 2.0, 3.0)]);
    assert_eq!(
        stored_value(&samples, 0).as_deref(),
        Some("(0.00000, 0.00000, 0.00000)")
    );
    assert_eq!(
        stored_value(&samples, 1).as_deref(),
        Some("(1.00000, 2.00000, 3.00000)")
    );
    // Past the last stored sample there is no value to report.
    assert_eq!(stored_value(&samples, 2), None);
}

#[test]
fn a_rotation_is_reported_with_all_four_components() {
    let samples = Samples::Rotations(vec![Quat::from_rotation_z(1.0)]);
    let text = stored_value(&samples, 0).expect("one stored sample");
    assert!(text.starts_with('('));
    assert_eq!(text.matches(',').count(), 3);
}
