//! Sampling, the shared skinning path and the GPU probe on one clip.

use glam::{Quat, Vec3};
use lforge_animation::{ClipSlice, SamplePolicy, Sampler, SourceAnimation};
use lforge_rage9::clip::{Animation, Block, Track, ValueType};
use lforge_scene::{
    Bone, DeformationPolicy, InfluenceStatus, MAX_INFLUENCES, Pose, Skeleton, SkinningMatrices,
    Vertex, VertexInfluence, VertexInfluences, deform_primitive,
};

const ROOT: &str = "SKEL_ROOT";
const CHILD: &str = "SKEL_L_Thigh";

fn bone(name: &str, index: usize, parent: Option<usize>, translation: Vec3) -> Bone {
    Bone {
        name: Some(name.to_owned()),
        index,
        parent,
        identifier: Some(lforge_rage9::rpf::names::joaat(name.as_bytes())),
        identifier16: Some(index as u16),
        local_translation: translation,
        local_rotation: Quat::IDENTITY,
        local_scale: Vec3::ONE,
        model_rotation: Quat::IDENTITY,
        model_position: translation,
        inverse_bind: None,
    }
}

fn skeleton() -> Skeleton {
    Skeleton {
        roots: vec![0],
        bones: vec![
            bone(ROOT, 0, None, Vec3::ZERO),
            bone(CHILD, 1, Some(0), Vec3::new(0.5, 0.0, 0.0)),
        ],
        max_depth: 2,
    }
}

/// A 90 degree quarter turn of the root over 0.2 s, plus a one metre lift.
fn source() -> SourceAnimation {
    let rotations: Vec<[f32; 4]> = (0..=2)
        .map(|step| {
            Quat::from_rotation_z(std::f32::consts::FRAC_PI_2 * step as f32 / 2.0).to_array()
        })
        .collect();
    let translations: Vec<[f32; 3]> = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.5], [0.0, 0.0, 1.0]];
    let native = Animation {
        key: 1,
        at: 0,
        name: Some("pack:/test.anim".to_owned()),
        flags: 0x0140,
        frame_count: 3,
        sequence_frames: 15,
        duration: 0.2,
        signature: 0,
        tracks: vec![
            Track {
                target: lforge_rage9::rpf::names::joaat(ROOT.as_bytes()),
                channel_key: lforge_rage9::clip::CHANNEL_BONE_ROTATION,
                channel: lforge_rage9::clip::Channel::BoneRotation,
                value: ValueType::Quaternion,
            },
            Track {
                target: lforge_rage9::rpf::names::joaat(CHILD.as_bytes()),
                channel_key: lforge_rage9::clip::CHANNEL_BONE_TRANSLATION,
                channel: lforge_rage9::clip::Channel::BoneTranslation,
                value: ValueType::Vector3,
            },
        ],
        samples: vec![
            lforge_rage9::clip::TrackValues::Quaternion(rotations),
            lforge_rage9::clip::TrackValues::Vector3(translations),
        ],
        blocks: vec![Block {
            at: 0,
            signature: 0,
            payload_size: 0,
            frame_count: 3,
            frame_stride: 0,
            bits_per_frame: 0,
            class_counts: [0; 11],
            trailer_bytes: 0,
            fast_seek: false,
            encodings: vec![0, 1],
        }],
        timing_consistent: true,
        issues: Vec::new(),
    };
    SourceAnimation::from_native(&native).unwrap()
}

fn sampler<'a>(source: &'a SourceAnimation, skeleton: &Skeleton) -> Sampler<'a> {
    let slice = ClipSlice::new(0.0, source.duration, 1.0).unwrap();
    Sampler::new(source, slice, skeleton).unwrap()
}

fn primitive() -> (lforge_scene::Primitive, VertexInfluences) {
    let vertex = |position: [f32; 3]| Vertex {
        position,
        normal: [0.0, 0.0, 1.0],
        tangent: Some([1.0, 0.0, 0.0, 1.0]),
        uv0: [0.0, 0.0],
        uv1: None,
        color: [1.0; 4],
    };
    let primitive = lforge_scene::Primitive {
        material: 0,
        vertices: vec![
            vertex([0.0, 0.0, 0.0]),
            vertex([1.0, 0.0, 0.0]),
            vertex([0.0, 1.0, 0.0]),
        ],
        indices: vec![0, 1, 2],
    };
    let influences = VertexInfluences {
        per_vertex: vec![
            [
                VertexInfluence {
                    bone: 1,
                    weight: 1.0,
                },
                VertexInfluence::NONE,
                VertexInfluence::NONE,
                VertexInfluence::NONE,
            ],
            [
                VertexInfluence {
                    bone: 1,
                    weight: 1.0,
                },
                VertexInfluence::NONE,
                VertexInfluence::NONE,
                VertexInfluence::NONE,
            ],
            [
                VertexInfluence {
                    bone: 0,
                    weight: 1.0,
                },
                VertexInfluence::NONE,
                VertexInfluence::NONE,
                VertexInfluence::NONE,
            ],
        ],
        bones: vec![0, 1],
        weighted: false,
        lanes: 1,
        max_influences: 1,
        resolution: lforge_scene::BoneResolution::DirectSkeleton,
        status: InfluenceStatus::Complete,
        inferred: false,
    };
    assert_eq!(MAX_INFLUENCES, 4);
    (primitive, influences)
}

#[test]
fn a_sampled_pose_deforms_geometry_through_the_shared_skinning_path() {
    let skeleton = skeleton();
    let clip = source();
    let sampler = sampler(&clip, &skeleton);
    let policy = SamplePolicy::default();
    let (primitive, influences) = primitive();

    let reference = Pose::reference(&skeleton);
    let reference_matrices = SkinningMatrices::build(&skeleton, &reference).unwrap();
    let authored = deform_primitive(&primitive, &influences, &reference_matrices).unwrap();
    for (index, vertex) in primitive.vertices.iter().enumerate() {
        assert!(
            (Vec3::from(authored.positions[index]) - Vec3::from(vertex.position)).length() < 1e-6
        );
    }

    let sample = sampler.sample(&skeleton, 0.2, policy).unwrap();
    let matrices = SkinningMatrices::build(&skeleton, &sample.pose).unwrap();
    let deformed = deform_primitive(&primitive, &influences, &matrices).unwrap();
    assert!(
        DeformationPolicy::EXPLICIT.admits(&influences),
        "a decoded influence set deforms under the default policy"
    );
    // The child's one metre lift carries its two vertices up.
    for index in 0..2 {
        let moved =
            Vec3::from(deformed.positions[index]) - Vec3::from(primitive.vertices[index].position);
        assert!(moved.z.abs() > 0.9, "vertex {index} moved {moved:?}");
    }
    // The root's quarter turn maps the authored +Y vertex onto -X.
    let root_vertex = Vec3::from(deformed.positions[2]);
    assert!(
        (root_vertex - Vec3::new(-1.0, 0.0, 0.0)).length() < 1e-5,
        "{root_vertex:?}"
    );

    // Mapping the same sample again reproduces the same deformation.
    let again = sampler.sample(&skeleton, 0.2, policy).unwrap();
    assert_eq!(again.pose, sample.pose);
    let again = deform_primitive(
        &primitive,
        &influences,
        &SkinningMatrices::build(&skeleton, &again.pose).unwrap(),
    )
    .unwrap();
    for index in 0..3 {
        assert!(
            (Vec3::from(again.positions[index]) - Vec3::from(deformed.positions[index])).length()
                < 1e-6
        );
    }
}

#[test]
#[ignore = "requires a GPU adapter; run explicitly"]
fn the_gpu_probe_matches_the_cpu_for_a_sampled_pose() {
    use lforge_renderer::{Renderer, SkinProbeVertex};
    let skeleton = skeleton();
    let clip = source();
    let sampler = sampler(&clip, &skeleton);
    let sample = sampler
        .sample(&skeleton, 0.1, SamplePolicy::default())
        .unwrap();
    let matrices = SkinningMatrices::build(&skeleton, &sample.pose).unwrap();
    let (primitive, influences) = primitive();
    let cpu = deform_primitive(&primitive, &influences, &matrices).unwrap();
    let probes: Vec<SkinProbeVertex> = primitive
        .vertices
        .iter()
        .zip(&influences.per_vertex)
        .map(|(vertex, lanes)| {
            let mut joints = [0u32; 4];
            let mut weights = [0.0f32; 4];
            for (lane, influence) in lanes.iter().enumerate() {
                joints[lane] = u32::from(influence.bone);
                weights[lane] = influence.weight;
            }
            SkinProbeVertex {
                position: vertex.position,
                normal: vertex.normal,
                tangent: vertex.tangent.unwrap_or([0.0, 0.0, 0.0, 1.0]),
                joints,
                weights,
                mode: 0,
            }
        })
        .collect();
    let renderer = Renderer::new().expect("a GPU adapter");
    let samples = renderer
        .probe_skinning(matrices.matrices(), &probes)
        .expect("a GPU probe");
    for (index, sample) in samples.iter().enumerate() {
        assert!(
            (Vec3::from(cpu.positions[index]) - Vec3::from(sample.position)).length() < 1e-4,
            "vertex {index}"
        );
        assert!(
            (Vec3::from(cpu.normals[index]) - Vec3::from(sample.normal)).length() < 1e-4,
            "vertex {index} normal"
        );
    }
}
