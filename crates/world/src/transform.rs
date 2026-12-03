use glam::{Mat4, Quat, Vec3};

/// The transform contract consumed by a future renderer.
///
/// The stored quaternion is `(x, y, z, w)` and is the inverse of the render
/// orientation in the verified sample. `rotation` here is already conjugated.
/// `matrix` applies scale, then rotation, then translation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransformError {
    NonFinite,
    ZeroQuaternion,
    NonUnitQuaternion(String),
    ZeroScale,
}

impl TransformError {
    pub fn text(&self) -> &'static str {
        match self {
            Self::NonFinite => "a transform component is not finite",
            Self::ZeroQuaternion => "the stored rotation is a zero quaternion",
            Self::NonUnitQuaternion(_) => "the stored rotation is not unit length",
            Self::ZeroScale => "the stored scale has a zero component",
        }
    }
}

impl Transform {
    /// Validates and converts one stored placement transform.
    pub fn from_stored(
        translation: [f32; 3],
        rotation: [f32; 4],
        scale: [f32; 3],
    ) -> Result<Self, TransformError> {
        if !translation.iter().all(|value| value.is_finite())
            || !rotation.iter().all(|value| value.is_finite())
            || !scale.iter().all(|value| value.is_finite())
        {
            return Err(TransformError::NonFinite);
        }
        if scale.iter().any(|value| value.abs() < 1e-6) {
            return Err(TransformError::ZeroScale);
        }
        let quaternion = Quat::from_xyzw(rotation[0], rotation[1], rotation[2], rotation[3]);
        let norm = quaternion.length();
        if norm < 1e-6 {
            return Err(TransformError::ZeroQuaternion);
        }
        if (norm - 1.0).abs() > 1e-3 {
            return Err(TransformError::NonUnitQuaternion(format!(
                "norm is {norm:.6}"
            )));
        }
        let render = quaternion.normalize().conjugate();
        Ok(Self {
            translation,
            rotation: [render.x, render.y, render.z, render.w],
            scale,
        })
    }

    pub fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(
            Vec3::from(self.scale),
            Quat::from_xyzw(
                self.rotation[0],
                self.rotation[1],
                self.rotation[2],
                self.rotation[3],
            ),
            Vec3::from(self.translation),
        )
    }

    pub fn point(&self, local: [f32; 3]) -> [f32; 3] {
        let point = self.matrix().transform_point3(Vec3::from(local));
        [point.x, point.y, point.z]
    }

    pub fn direction(&self, local: [f32; 3]) -> [f32; 3] {
        let direction = self.matrix().transform_vector3(Vec3::from(local));
        [direction.x, direction.y, direction.z]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_inverse_yaw_becomes_the_render_yaw() {
        // Stored inverse of a +90 degree yaw around Z.
        let half = std::f32::consts::FRAC_PI_4;
        let stored = [0.0, 0.0, -half.sin(), half.cos()];
        let transform = Transform::from_stored([1.0, 2.0, 3.0], stored, [1.0, 1.0, 1.0]).unwrap();
        let forward = transform.direction([1.0, 0.0, 0.0]);
        assert!((forward[0] - 0.0).abs() < 1e-5, "{forward:?}");
        assert!((forward[1] - 1.0).abs() < 1e-5, "{forward:?}");
        assert!((forward[2] - 0.0).abs() < 1e-5, "{forward:?}");
    }

    #[test]
    fn scale_then_rotation_then_translation_is_the_contract() {
        let half = std::f32::consts::FRAC_PI_4;
        let stored = [0.0, 0.0, -half.sin(), half.cos()];
        let transform = Transform::from_stored([10.0, 0.0, 0.0], stored, [2.0, 3.0, 4.0]).unwrap();
        let point = transform.point([1.0, 0.0, 0.0]);
        assert!((point[0] - 10.0).abs() < 1e-5, "{point:?}");
        assert!((point[1] - 2.0).abs() < 1e-5, "{point:?}");
        assert!((point[2] - 0.0).abs() < 1e-5, "{point:?}");
    }

    #[test]
    fn zero_quaternion_is_refused_not_repaired() {
        assert_eq!(
            Transform::from_stored([0.0; 3], [0.0; 4], [1.0; 3]),
            Err(TransformError::ZeroQuaternion)
        );
    }

    #[test]
    fn zero_scale_is_refused_not_repaired() {
        let half = std::f32::consts::FRAC_PI_4;
        let stored = [0.0, 0.0, half.sin(), half.cos()];
        assert_eq!(
            Transform::from_stored([0.0; 3], stored, [1.0, 0.0, 1.0]),
            Err(TransformError::ZeroScale)
        );
    }

    #[test]
    fn a_non_unit_quaternion_is_refused() {
        assert!(matches!(
            Transform::from_stored([0.0; 3], [0.0, 0.0, 0.0, 2.0], [1.0; 3]),
            Err(TransformError::NonUnitQuaternion(_))
        ));
    }
}
