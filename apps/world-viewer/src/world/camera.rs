//! Free-flight camera math for the World Viewer.

use std::collections::HashSet;

use glam::camera::rh::{proj, view};
use glam::{Mat4, Vec3};
use lforge_renderer::CameraView;

pub(crate) const MIN_SPEED: f32 = 1.0;
pub(crate) const MAX_SPEED: f32 = 2_000.0;
const FOV_Y: f32 = 45f32.to_radians();
const NEAR: f32 = 0.05;
const FAR: f32 = 100_000.0;
const MAX_PITCH: f32 = std::f32::consts::FRAC_PI_2 - 0.01;
const FAST_MULTIPLIER: f32 = 4.0;
const LOOK_SENSITIVITY: f32 = 0.004;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MoveKey {
    Forward,
    Back,
    Left,
    Right,
    Down,
    Up,
}

impl MoveKey {
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            "w" => Some(Self::Forward),
            "s" => Some(Self::Back),
            "a" => Some(Self::Left),
            "d" => Some(Self::Right),
            "q" => Some(Self::Down),
            "e" => Some(Self::Up),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FreeCamera {
    pub position: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub speed: f32,
}

impl FreeCamera {
    pub(crate) fn looking_at(eye: Vec3, target: Vec3) -> Self {
        let direction = (target - eye).normalize_or_zero();
        let (yaw, pitch) = if direction == Vec3::ZERO {
            (0.0, 0.0)
        } else {
            (direction.y.atan2(direction.x), direction.z.asin())
        };
        Self {
            position: finite_or(eye, Vec3::ZERO),
            yaw: yaw.rem_euclid(std::f32::consts::TAU),
            pitch: pitch.clamp(-MAX_PITCH, MAX_PITCH),
            speed: 20.0,
        }
    }

    pub(crate) fn forward(&self) -> Vec3 {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        Vec3::new(cos_pitch * cos_yaw, cos_pitch * sin_yaw, sin_pitch)
    }

    pub(crate) fn right(&self) -> Vec3 {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        Vec3::new(-sin_yaw, cos_yaw, 0.0)
    }

    pub(crate) fn orbit(&mut self, dx: f32, dy: f32) {
        if dx.is_finite() {
            self.yaw = (self.yaw + dx * LOOK_SENSITIVITY).rem_euclid(std::f32::consts::TAU);
        }
        if dy.is_finite() {
            self.pitch = (self.pitch - dy * LOOK_SENSITIVITY).clamp(-MAX_PITCH, MAX_PITCH);
        }
    }

    pub(crate) fn change_speed(&mut self, wheel_delta: f32) {
        if !wheel_delta.is_finite() {
            return;
        }
        self.speed = (self.speed * (-wheel_delta * 0.002).exp()).clamp(MIN_SPEED, MAX_SPEED);
    }

    pub(crate) fn move_by(&mut self, keys: &HashSet<MoveKey>, fast: bool, dt: f32) {
        let mut direction = Vec3::ZERO;
        if keys.contains(&MoveKey::Forward) {
            direction += self.forward();
        }
        if keys.contains(&MoveKey::Back) {
            direction -= self.forward();
        }
        if keys.contains(&MoveKey::Right) {
            direction += self.right();
        }
        if keys.contains(&MoveKey::Left) {
            direction -= self.right();
        }
        if keys.contains(&MoveKey::Up) {
            direction += Vec3::Z;
        }
        if keys.contains(&MoveKey::Down) {
            direction -= Vec3::Z;
        }
        if direction == Vec3::ZERO || !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let multiplier = if fast { FAST_MULTIPLIER } else { 1.0 };
        self.position += direction.normalize() * self.speed * multiplier * dt.min(0.25);
    }

    pub(crate) fn go_to(&mut self, position: Vec3) {
        if position.is_finite() {
            self.position = position;
        }
    }

    pub(crate) fn view_projection(&self, aspect: f32) -> Mat4 {
        let aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            1.0
        };
        let view = view::look_at_mat4(self.position, self.position + self.forward(), Vec3::Z);
        let projection = proj::directx::perspective(FOV_Y, aspect, NEAR, FAR);
        projection * view
    }

    pub(crate) fn camera_view(&self, aspect: f32) -> CameraView {
        CameraView::new(self.position, self.view_projection(aspect))
    }
}

fn finite_or(value: Vec3, fallback: Vec3) -> Vec3 {
    if value.is_finite() { value } else { fallback }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(keys: &[MoveKey]) -> HashSet<MoveKey> {
        keys.iter().copied().collect()
    }

    #[test]
    fn looking_at_points_at_the_target() {
        let camera = FreeCamera::looking_at(Vec3::new(10.0, 20.0, 30.0), Vec3::ZERO);
        let to_target = (-Vec3::new(10.0, 20.0, 30.0)).normalize();
        assert!(camera.forward().dot(to_target) > 0.999);
        assert!(camera.view_projection(16.0 / 9.0).is_finite());
    }

    #[test]
    fn forward_right_and_vertical_movement_follow_the_camera() {
        let camera = FreeCamera::looking_at(Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0));
        assert!(camera.forward().dot(Vec3::X) > 0.999);
        assert!(camera.right().dot(Vec3::Y) > 0.999);

        let mut moved = camera.clone();
        moved.move_by(&keys(&[MoveKey::Forward, MoveKey::Up]), false, 0.25);
        assert!((moved.position - Vec3::new(3.535534, 0.0, 3.535534)).length() < 1e-4);

        let mut fast = camera.clone();
        fast.move_by(&keys(&[MoveKey::Forward]), true, 0.25);
        assert!((fast.position - Vec3::new(20.0, 0.0, 0.0)).length() < 1e-4);
    }

    #[test]
    fn diagonal_movement_is_normalized_and_negative_dt_is_ignored() {
        let mut camera = FreeCamera::looking_at(Vec3::ZERO, Vec3::X);
        camera.move_by(&keys(&[MoveKey::Forward, MoveKey::Right]), false, 0.25);
        assert!((camera.position.length() - 5.0).abs() < 1e-4);
        let before = camera.position;
        camera.move_by(&keys(&[MoveKey::Forward]), false, -1.0);
        assert_eq!(camera.position, before);
    }

    #[test]
    fn pitch_is_clamped_and_speed_is_bounded() {
        let mut camera = FreeCamera::looking_at(Vec3::ZERO, Vec3::X);
        camera.orbit(0.0, 100_000.0);
        assert_eq!(camera.pitch, -MAX_PITCH);
        camera.orbit(0.0, -100_000.0);
        assert_eq!(camera.pitch, MAX_PITCH);
        camera.change_speed(f32::INFINITY);
        assert_eq!(camera.speed, 20.0);
        camera.change_speed(-1_000_000.0);
        assert_eq!(camera.speed, MAX_SPEED);
        camera.change_speed(1_000_000.0);
        assert_eq!(camera.speed, MIN_SPEED);
    }

    #[test]
    fn non_finite_navigation_is_ignored() {
        let mut camera = FreeCamera::looking_at(Vec3::ONE, Vec3::ZERO);
        let before = camera.position;
        camera.go_to(Vec3::new(f32::NAN, 0.0, 0.0));
        assert_eq!(camera.position, before);
    }
}
