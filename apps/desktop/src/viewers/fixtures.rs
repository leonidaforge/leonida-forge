//! Synthetic sources, skeletons and scenes for the viewer unit tests.
//!
//! Nothing here is decoded: a test that wants a stored timeline of ten samples
//! states it directly. The builders are shared by the playback panel, the
//! Animation Viewer and the Drawable Dictionary Viewer tests so one shape of
//! data is asserted everywhere.

use std::sync::Arc;

use glam::{Quat, Vec3};
use lforge_animation::{Channel, Samples, SourceAnimation, SourceLocation, SourceTrack};
use lforge_scene::{Bone, Material, Mesh, Primitive, Scene, Skeleton, Vertex};

/// The bone the fixture source rotates.
pub(crate) const BONE_A: u32 = 0x1111_0001;
/// The bone the fixture source translates.
pub(crate) const BONE_B: u32 = 0x1111_0002;

/// Ten stored samples 0.1 s apart.
///
/// Bone A turns 5 degrees per sample about Z, bone B moves 0.1 m per sample
/// along X. A third track carries a scalar channel this build does not apply,
/// and a fourth names a target no fixture skeleton holds.
pub(crate) fn source(key: u32) -> SourceAnimation {
    let rotations: Vec<Quat> = (0..10)
        .map(|index| Quat::from_rotation_z(index as f32 * 5f32.to_radians()))
        .collect();
    let translations: Vec<Vec3> = (0..10)
        .map(|index| Vec3::new(0.1 * index as f32, 0.0, 0.0))
        .collect();
    SourceAnimation {
        origin: SourceLocation {
            key,
            at: 0xA0C0,
            name: Some("pack:/fixture.anim".to_string()),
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

/// The two-bone skeleton the fixture source binds to.
pub(crate) fn skeleton() -> Arc<Skeleton> {
    Arc::new(Skeleton {
        bones: vec![
            bone("SKEL_ROOT", 0, None, BONE_A),
            bone("SKEL_CHILD", 1, Some(0), BONE_B),
        ],
        roots: vec![0],
        max_depth: 2,
    })
}

/// A second skeleton that shares no identifier with the fixture source, so a
/// member that carries it binds nothing.
pub(crate) fn foreign_skeleton() -> Arc<Skeleton> {
    Arc::new(Skeleton {
        bones: vec![
            bone("OTHER_ROOT", 0, None, 0x3333_0001),
            bone("OTHER_CHILD", 1, Some(0), 0x3333_0002),
        ],
        roots: vec![0],
        max_depth: 2,
    })
}

fn vertex(x: f32) -> Vertex {
    Vertex {
        position: [x, 0.0, 0.0],
        normal: [0.0, 0.0, 1.0],
        tangent: None,
        uv0: [0.0, 0.0],
        uv1: None,
        color: [1.0, 1.0, 1.0, 1.0],
    }
}

/// A one-mesh scene with the requested skeleton.
pub(crate) fn scene(with_skeleton: bool) -> Scene {
    let mut mesh = Mesh::new("fixture");
    mesh.primitives.push(Primitive {
        material: 0,
        vertices: vec![vertex(0.0), vertex(1.0), vertex(0.0)],
        indices: vec![0, 1, 2],
    });
    let mut scene = Scene {
        meshes: vec![mesh],
        materials: vec![Material::default()],
        ..Scene::default()
    };
    scene.skeleton = with_skeleton.then(|| (*skeleton()).clone());
    scene.recompute_bounds();
    scene
}

/// A scene with no geometry and only a skeleton, the shape a skeleton-only
/// resource produces.
pub(crate) fn skeleton_only_scene() -> Scene {
    Scene {
        skeleton: Some((*skeleton()).clone()),
        ..Scene::default()
    }
}
