//! Renderer-independent scene data.
//!
//! Asset decoders produce these types; a graphics backend consumes them. The
//! crate has no graphics or UI dependency, so an offscreen exporter and the
//! desktop viewer can share one decoded scene model.

mod pose;
mod skin;

use glam::{Mat4, Quat, Vec3};

pub use pose::{Pose, PoseDelta, PoseError, PosedBone, bind_transform, check_supported};
pub use skin::{
    BoneResolution, DeformError, DeformationPolicy, DeformedPrimitive, InfluenceStatus,
    MAX_INFLUENCES, SkinningMatrices, VertexInfluence, VertexInfluences, deform_primitive,
    deform_primitive_with, deformed_bounds, deformed_bounds_with, influenced_centroid,
};

/// One bone of a decoded skeleton, in model space.
///
/// The decoder resolves local transforms into model-space transforms and keeps
/// both, because the viewer shows the local values while the overlay draws the
/// resolved pose. `parent` indexes [`Skeleton::bones`]; a root has none.
#[derive(Debug, Clone, PartialEq)]
pub struct Bone {
    /// The stored name, when the resource carries one. Never invented.
    pub name: Option<String>,
    /// Position in the stored bone array.
    pub index: usize,
    pub parent: Option<usize>,
    /// The stored 32-bit per-bone key, when the resource carries the array.
    /// Its hash function is not established, so it is a key, not a name hash.
    pub identifier: Option<u32>,
    /// The stored 16-bit per-bone key.
    pub identifier16: Option<u16>,
    pub local_translation: Vec3,
    pub local_rotation: Quat,
    pub local_scale: Vec3,
    /// Model-space rotation: the parent rotation composed with the local one.
    pub model_rotation: Quat,
    /// Model-space bone position.
    pub model_position: Vec3,
    /// The stored inverse bind matrix, when the resource carries one and it
    /// validated against the resolved model transform.
    pub inverse_bind: Option<Mat4>,
}

impl Bone {
    /// The model-space transform: translation, rotation and scale.
    pub fn model_transform(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(
            self.local_scale.max(Vec3::splat(f32::EPSILON)),
            self.model_rotation,
            self.model_position,
        )
    }
}

/// An optional skeleton attached to a scene.
///
/// A skeleton is metadata about a static pose. Nothing here deforms geometry:
/// the decoded vertex positions are the bind pose, so a static scene draws them
/// unchanged.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Skeleton {
    pub bones: Vec<Bone>,
    /// Bones without a parent, in index order.
    pub roots: Vec<usize>,
    /// Number of bones on the longest parent chain.
    pub max_depth: usize,
}

impl Skeleton {
    pub fn is_empty(&self) -> bool {
        self.bones.is_empty()
    }

    pub fn bone(&self, index: usize) -> Option<&Bone> {
        self.bones.get(index)
    }

    /// The model-space position of a bone.
    pub fn bone_position(&self, index: usize) -> Option<Vec3> {
        self.bones.get(index).map(|bone| bone.model_position)
    }

    /// Bounds of the bone positions. Empty when there are no bones.
    pub fn bounds(&self) -> Aabb {
        Aabb::from_points(self.bones.iter().map(|bone| bone.model_position))
    }
}

/// Which bones one primitive's vertices reference.
///
/// `bones` holds validated indices into [`Skeleton::bones`]. `weighted` is true
/// when at least one vertex blends more than one bone. `declared_bone_count` is
/// the geometry record's own bone count, which can exceed the indices actually
/// used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimitiveBones {
    pub mesh: usize,
    pub primitive: usize,
    pub bones: Vec<usize>,
    pub weighted: bool,
    pub declared_bone_count: Option<u16>,
}

/// One primitive's resolved per-vertex influences.
///
/// The associations above answer which bones a geometry references; this
/// answers how strongly, per vertex, and whether the data may deform geometry.
/// A primitive without an entry here is inspected as authored geometry and is
/// never assigned fabricated influences.
#[derive(Debug, Clone, PartialEq)]
pub struct PrimitiveInfluences {
    pub mesh: usize,
    pub primitive: usize,
    pub influences: VertexInfluences,
}

/// A vertex in RAGE model space (Z up, metres).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    /// Tangent with the handedness in `w`; `None` when the mesh has no
    /// tangent stream. Normal mapping falls back to screen-space derivatives.
    pub tangent: Option<[f32; 4]>,
    pub uv0: [f32; 2],
    pub uv1: Option<[f32; 2]>,
    pub color: [f32; 4],
}

impl Vertex {
    pub const ATTRIBUTES: usize = 6;
}

/// A triangle list with one material.
#[derive(Debug, Clone, PartialEq)]
pub struct Primitive {
    pub material: usize,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
}

impl Primitive {
    /// Drops triangles with an index outside the vertex buffer or with
    /// repeated corners. A trailing partial triangle is dropped as well.
    pub fn validate_indices(&mut self) -> usize {
        let len = self.vertices.len() as u32;
        let before = self.indices.len() / 3;
        let mut valid = Vec::with_capacity(self.indices.len());
        for triangle in self.indices.as_chunks::<3>().0 {
            if triangle.iter().all(|index| *index < len)
                && triangle[0] != triangle[1]
                && triangle[1] != triangle[2]
                && triangle[0] != triangle[2]
            {
                valid.extend_from_slice(triangle);
            }
        }
        self.indices = valid;
        before - self.indices.len() / 3
    }
}

/// A mesh: primitives that share a local transform.
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub name: String,
    pub primitives: Vec<Primitive>,
    /// Local to model-space transform. Decoded drawables use the identity.
    pub transform: Mat4,
}

impl Mesh {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            primitives: Vec::new(),
            transform: Mat4::IDENTITY,
        }
    }
}

/// How a material treats alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlphaMode {
    #[default]
    Opaque,
    /// Alpha below 0.5 is discarded, the rest is opaque.
    Mask,
    /// Alpha is blended. Drawn after opaque geometry.
    Blend,
}

/// The semantic role of a bound texture, where one was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureSemantic {
    Diffuse,
    Normal,
    Specular,
    /// The second specular slot. The viewer binds it but keeps the first
    /// specular map as the one the shader samples.
    Specular2,
    /// A diffuse texture of the shader's dirt layer. The native compositing
    /// of the clean and dirty layers is not established, so this role is
    /// distinct from [`Self::Diffuse`] and only feeds the preview.
    DirtDiffuse,
    Unknown,
}

/// One texture parameter of a material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureBinding {
    /// The material's parameter name hash.
    pub parameter: u32,
    /// Index into [`Scene::textures`].
    pub texture: usize,
    pub semantic: TextureSemantic,
}

/// A material as the renderer needs it. The decoder fills what the format
/// establishes and leaves the rest at neutral preview defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    pub name: String,
    pub base_color: [f32; 4],
    pub diffuse: Option<usize>,
    /// A dirt-layer diffuse texture, kept apart from [`Self::diffuse`] because
    /// the shader blends it with the clean surface rather than replacing it.
    pub dirt_diffuse: Option<usize>,
    pub normal: Option<usize>,
    pub specular: Option<usize>,
    pub alpha_mode: AlphaMode,
    pub double_sided: bool,
    pub bumpiness: f32,
    pub uv_set: u32,
    /// Metalness in 0..=1. Zero is a dielectric.
    pub metallic: f32,
    /// Roughness in 0..=1. One is fully diffuse.
    pub roughness: f32,
    /// Emissive weight, zero for surfaces that do not glow.
    pub emissive: f32,
    /// A declared texture could not be resolved. The viewer shows a checker
    /// instead of presenting the material as fully textured.
    pub missing_texture: bool,
    pub bindings: Vec<TextureBinding>,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_color: [1.0; 4],
            diffuse: None,
            dirt_diffuse: None,
            normal: None,
            specular: None,
            alpha_mode: AlphaMode::Opaque,
            double_sided: false,
            bumpiness: 1.0,
            uv_set: 0,
            metallic: 0.0,
            roughness: 0.6,
            emissive: 0.0,
            missing_texture: false,
            bindings: Vec::new(),
        }
    }
}

/// A pixel format as decoded from the asset. Compressed formats carry the
/// block bytes in GPU order, so a compatible backend uploads them unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureFormat {
    Rgba8Unorm,
    Rgba8UnormSrgb,
    Bgra8Unorm,
    Bgra8UnormSrgb,
    R8Unorm,
    Rg8Unorm,
    R16Unorm,
    Rgba16Unorm,
    R16Float,
    Rgba16Float,
    R32Float,
    Rgb10a2Unorm,
    Bc1Unorm,
    Bc1UnormSrgb,
    Bc3Unorm,
    Bc3UnormSrgb,
    Bc4Unorm,
    Bc5Unorm,
    Bc6hUf16,
    Bc7Unorm,
    Bc7UnormSrgb,
}

impl TextureFormat {
    /// Texels per block edge (1 for uncompressed formats).
    pub fn block_dim(self) -> u32 {
        match self {
            Self::Bc1Unorm
            | Self::Bc1UnormSrgb
            | Self::Bc3Unorm
            | Self::Bc3UnormSrgb
            | Self::Bc4Unorm
            | Self::Bc5Unorm
            | Self::Bc6hUf16
            | Self::Bc7Unorm
            | Self::Bc7UnormSrgb => 4,
            _ => 1,
        }
    }

    /// Bytes of one block (one texel for uncompressed formats).
    pub fn bytes_per_block(self) -> u32 {
        match self {
            Self::Rgba8Unorm | Self::Rgba8UnormSrgb | Self::Bgra8Unorm | Self::Bgra8UnormSrgb => 4,
            Self::R8Unorm => 1,
            Self::Rg8Unorm | Self::R16Unorm | Self::R16Float => 2,
            Self::Rgba16Unorm | Self::Rgba16Float => 8,
            Self::R32Float | Self::Rgb10a2Unorm => 4,
            Self::Bc1Unorm | Self::Bc1UnormSrgb | Self::Bc4Unorm => 8,
            Self::Bc3Unorm
            | Self::Bc3UnormSrgb
            | Self::Bc5Unorm
            | Self::Bc6hUf16
            | Self::Bc7Unorm
            | Self::Bc7UnormSrgb => 16,
        }
    }

    pub fn is_compressed(self) -> bool {
        self.block_dim() > 1
    }

    /// Whether the stored values are sRGB encoded.
    pub fn is_srgb(self) -> bool {
        matches!(
            self,
            Self::Rgba8UnormSrgb
                | Self::Bgra8UnormSrgb
                | Self::Bc1UnormSrgb
                | Self::Bc3UnormSrgb
                | Self::Bc7UnormSrgb
        )
    }

    /// Bytes needed for a surface of `width` x `height`, without mips.
    pub fn surface_bytes(self, width: u32, height: u32) -> Option<usize> {
        let dim = self.block_dim();
        let blocks_x = width.div_ceil(dim);
        let blocks_y = height.div_ceil(dim);
        let bytes = usize::try_from(blocks_x)
            .ok()?
            .checked_mul(usize::try_from(blocks_y).ok()?)?
            .checked_mul(self.bytes_per_block() as usize)?;
        Some(bytes)
    }
}

/// A decoded texture, already untiled. Only mip 0 is stored; the original
/// mip count is kept for diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct Texture {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub format: TextureFormat,
    /// Mip levels in the source. Only level 0 is present in `data`.
    pub source_mip_levels: u32,
    pub data: Vec<u8>,
    /// Where the texture came from, for diagnostics.
    pub source: String,
}

impl Texture {
    pub fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 {
            return Err("texture has a zero dimension".into());
        }
        let expected = self
            .format
            .surface_bytes(self.width, self.height)
            .ok_or_else(|| "texture size overflows".to_string())?;
        if self.data.len() != expected {
            return Err(format!(
                "texture has {} bytes, {} x {} {:?} needs {}",
                self.data.len(),
                self.width,
                self.height,
                self.format,
                expected
            ));
        }
        Ok(())
    }

    /// Tightly packed RGBA8 mip 0. Compressed textures must be decoded first;
    /// the asset layer only calls this for formats it can expand.
    pub fn rgba8(&self) -> Option<Vec<u8>> {
        match self.format {
            TextureFormat::Rgba8Unorm | TextureFormat::Rgba8UnormSrgb => Some(self.data.clone()),
            TextureFormat::Bgra8Unorm | TextureFormat::Bgra8UnormSrgb => {
                let mut out = self.data.clone();
                for pixel in out.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                Some(out)
            }
            _ => None,
        }
    }
}

/// A diagnostic produced while decoding an asset. It never changes the
/// rendering result silently: the viewer shows the material as a fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub mesh: Option<String>,
    pub material: Option<String>,
    pub reference: Option<String>,
    pub reason: String,
}

impl Diagnostic {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            mesh: None,
            material: None,
            reference: None,
            reason: reason.into(),
        }
    }

    pub fn with_material(mut self, material: impl Into<String>) -> Self {
        self.material = Some(material.into());
        self
    }

    pub fn with_mesh(mut self, mesh: impl Into<String>) -> Self {
        self.mesh = Some(mesh.into());
        self
    }

    pub fn with_reference(mut self, reference: impl Into<String>) -> Self {
        self.reference = Some(reference.into());
        self
    }
}

/// Axis-aligned bounds in model space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub const EMPTY: Self = Self {
        min: Vec3::splat(f32::INFINITY),
        max: Vec3::splat(f32::NEG_INFINITY),
    };

    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Self {
        let mut bounds = Self::EMPTY;
        for point in points {
            bounds = bounds.extend(point);
        }
        bounds
    }

    pub fn extend(self, point: Vec3) -> Self {
        Self {
            min: self.min.min(point),
            max: self.max.max(point),
        }
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    pub fn is_empty(self) -> bool {
        self.min.x > self.max.x || self.min.y > self.max.y || self.min.z > self.max.z
    }

    pub fn is_finite(self) -> bool {
        self.min.is_finite() && self.max.is_finite()
    }

    pub fn center(self) -> Vec3 {
        if self.is_empty() {
            Vec3::ZERO
        } else {
            (self.min + self.max) * 0.5
        }
    }

    pub fn size(self) -> Vec3 {
        if self.is_empty() {
            Vec3::ZERO
        } else {
            self.max - self.min
        }
    }

    /// Radius of the sphere around [`Self::center`] that holds the box.
    pub fn radius(self) -> f32 {
        self.size().length() * 0.5
    }

    /// A finite box for display, even when the scene holds no vertices.
    pub fn sanitized(self) -> Self {
        if self.is_empty() || !self.is_finite() {
            Self {
                min: Vec3::splat(-0.5),
                max: Vec3::splat(0.5),
            }
        } else {
            let size = self.size();
            let pad = size.max_element().max(1.0) * 1e-5;
            Self {
                min: self.min - Vec3::splat(pad),
                max: self.max + Vec3::splat(pad),
            }
        }
    }
}

/// A complete renderable scene.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub textures: Vec<Texture>,
    pub bounds: Aabb,
    pub diagnostics: Vec<Diagnostic>,
    /// The optional skeleton. A scene without one is complete as a static
    /// drawable; absence is not a decoding failure.
    pub skeleton: Option<Skeleton>,
    /// The bones each primitive's vertices reference, where the resource
    /// carries a validated influence stream.
    pub associations: Vec<PrimitiveBones>,
    /// The resolved per-vertex influences of each primitive that carries a
    /// verified stream. A primitive without an entry stays ordinary authored
    /// geometry.
    pub influences: Vec<PrimitiveInfluences>,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            meshes: Vec::new(),
            materials: Vec::new(),
            textures: Vec::new(),
            bounds: Aabb::EMPTY,
            diagnostics: Vec::new(),
            skeleton: None,
            associations: Vec::new(),
            influences: Vec::new(),
        }
    }
}

impl Scene {
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes bounds from the vertices, applying each mesh's transform.
    pub fn recompute_bounds(&mut self) {
        let mut bounds = Aabb::EMPTY;
        for mesh in &self.meshes {
            for primitive in &mesh.primitives {
                for vertex in &primitive.vertices {
                    let point = mesh.transform.transform_point3(Vec3::from(vertex.position));
                    bounds = bounds.extend(point);
                }
            }
        }
        self.bounds = bounds;
    }

    pub fn vertex_count(&self) -> usize {
        self.meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
            .map(|primitive| primitive.vertices.len())
            .sum()
    }

    pub fn triangle_count(&self) -> usize {
        self.meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
            .map(|primitive| primitive.indices.len() / 3)
            .sum()
    }

    /// Bounds of the skeleton bones, when the scene carries one.
    pub fn skeleton_bounds(&self) -> Option<Aabb> {
        let bounds = self.skeleton.as_ref()?.bounds();
        (!bounds.is_empty() && bounds.is_finite()).then_some(bounds)
    }

    /// The verified influences of one primitive, when it has any.
    pub fn influences_for(&self, mesh: usize, primitive: usize) -> Option<&VertexInfluences> {
        self.influences
            .iter()
            .find(|entry| entry.mesh == mesh && entry.primitive == primitive)
            .map(|entry| &entry.influences)
    }

    /// Whether any primitive can be deformed by a pose under the default policy,
    /// which admits decoded associations only.
    pub fn supports_deformation(&self) -> bool {
        self.supports_deformation_under(DeformationPolicy::EXPLICIT)
    }

    /// Whether any primitive can be deformed by a pose under `policy`.
    pub fn supports_deformation_under(&self, policy: DeformationPolicy) -> bool {
        self.skeleton.is_some()
            && self
                .influences
                .iter()
                .any(|entry| policy.admits(&entry.influences))
    }

    /// The number of primitives the default policy admits.
    pub fn deformable_primitive_count(&self) -> usize {
        self.deformable_primitive_count_under(DeformationPolicy::EXPLICIT)
    }

    /// The number of primitives `policy` admits.
    pub fn deformable_primitive_count_under(&self, policy: DeformationPolicy) -> usize {
        self.influences
            .iter()
            .filter(|entry| policy.admits(&entry.influences))
            .count()
    }

    /// The number of primitives associated only by inference.
    pub fn inferred_primitive_count(&self) -> usize {
        self.influences
            .iter()
            .filter(|entry| entry.influences.deformable() && entry.influences.inferred())
            .count()
    }

    /// Bounds of every deformable primitive at a pose.
    ///
    /// This is the CPU reference evaluation a viewer may request explicitly. It
    /// skips primitives that are not deformable and returns `None` when nothing
    /// could be evaluated.
    pub fn posed_bounds(&self, pose: &Pose) -> Result<Option<Aabb>, (usize, usize, DeformError)> {
        self.posed_bounds_under(pose, DeformationPolicy::EXPLICIT)
    }

    /// [`Scene::posed_bounds`] under an explicit policy.
    pub fn posed_bounds_under(
        &self,
        pose: &Pose,
        policy: DeformationPolicy,
    ) -> Result<Option<Aabb>, (usize, usize, DeformError)> {
        let Some(skeleton) = self.skeleton.as_ref() else {
            return Ok(None);
        };
        let matrices = match SkinningMatrices::build(skeleton, pose) {
            Ok(matrices) => matrices,
            Err(_) => return Ok(None),
        };
        let mut bounds = Aabb::EMPTY;
        let mut evaluated = false;
        for entry in &self.influences {
            let Some(mesh) = self.meshes.get(entry.mesh) else {
                continue;
            };
            let Some(primitive) = mesh.primitives.get(entry.primitive) else {
                continue;
            };
            match skin::deformed_bounds_with(primitive, &entry.influences, &matrices, policy) {
                Ok(primitive_bounds) => {
                    if !primitive_bounds.is_empty() {
                        bounds = bounds.union(primitive_bounds);
                        evaluated = true;
                    }
                }
                // A primitive the policy excludes is not an error: it simply
                // stays on the authored path.
                Err(DeformError::InferredExcluded) => continue,
                Err(err) => return Err((entry.mesh, entry.primitive, err)),
            }
        }
        Ok(evaluated.then_some(bounds))
    }

    /// Authored bounds of the primitives `policy` does not deform.
    ///
    /// A pose moves admitted geometry only, so every other primitive stays
    /// where it was authored: a primitive with unsupported influences, one the
    /// policy excludes by inference, and one that declares no influences at
    /// all. A posed view that framed itself on the deformed bounds alone would
    /// crop them.
    pub fn authored_bounds_outside(&self, policy: DeformationPolicy) -> Aabb {
        let mut bounds = Aabb::EMPTY;
        for (mesh_index, mesh) in self.meshes.iter().enumerate() {
            for (primitive_index, primitive) in mesh.primitives.iter().enumerate() {
                let deforms = self.influences.iter().any(|entry| {
                    entry.mesh == mesh_index
                        && entry.primitive == primitive_index
                        && policy.admits(&entry.influences)
                });
                if deforms {
                    continue;
                }
                bounds = bounds.union(Aabb::from_points(
                    primitive
                        .vertices
                        .iter()
                        .map(|vertex| Vec3::from(vertex.position)),
                ));
            }
        }
        bounds
    }

    /// Drops primitives whose material index or indices are out of range.
    pub fn validate(&mut self) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        let materials = self.materials.len();
        for mesh in &mut self.meshes {
            let name = mesh.name.clone();
            for primitive in &mut mesh.primitives {
                if primitive.material >= materials {
                    diagnostics.push(
                        Diagnostic::new(format!(
                            "primitive refers to material {} of {}",
                            primitive.material, materials
                        ))
                        .with_mesh(name.clone()),
                    );
                    primitive.material = 0;
                }
                let dropped = primitive.validate_indices();
                if dropped > 0 {
                    diagnostics.push(
                        Diagnostic::new(format!(
                            "dropped {dropped} triangles with indices outside the vertex buffer"
                        ))
                        .with_mesh(name.clone()),
                    );
                }
            }
        }
        if self.materials.is_empty() {
            self.materials.push(Material::default());
        }
        let primitives_before: usize = self.meshes.iter().map(|mesh| mesh.primitives.len()).sum();
        self.meshes.retain_mut(|mesh| {
            mesh.primitives.retain(|primitive| {
                !primitive.vertices.is_empty() && !primitive.indices.is_empty()
            });
            !mesh.primitives.is_empty()
        });
        let primitives_after: usize = self.meshes.iter().map(|mesh| mesh.primitives.len()).sum();
        // Removing a mesh or a primitive shifts the mesh and primitive indices
        // that an influence entry names. Dropping the entries is honest; keeping
        // them would silently bind a primitive to another primitive's weights.
        if primitives_before != primitives_after && !self.influences.is_empty() {
            self.influences.clear();
            diagnostics.push(Diagnostic::new(
                "the influence entries were dropped because validation removed a primitive",
            ));
        }
        self.recompute_bounds();
        diagnostics
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle(positions: [[f32; 3]; 3]) -> Primitive {
        Primitive {
            material: 0,
            vertices: positions
                .map(|position| Vertex {
                    position,
                    normal: [0.0, 0.0, 1.0],
                    tangent: None,
                    uv0: [0.0, 0.0],
                    uv1: None,
                    color: [1.0; 4],
                })
                .to_vec(),
            indices: vec![0, 1, 2],
        }
    }

    /// One primitive's influence set: three vertices on bone 0 at unit weight.
    fn one_bone(inferred: bool) -> VertexInfluences {
        let mut lanes = [VertexInfluence::NONE; MAX_INFLUENCES];
        lanes[0] = VertexInfluence {
            bone: 0,
            weight: 1.0,
        };
        VertexInfluences {
            per_vertex: vec![lanes; 3],
            bones: vec![0],
            weighted: false,
            lanes: if inferred { 0 } else { 1 },
            max_influences: 1,
            resolution: BoneResolution::DirectSkeleton,
            status: InfluenceStatus::Complete,
            inferred,
        }
    }

    /// Framing a posed view must keep the geometry the pose cannot move.
    #[test]
    fn authored_bounds_outside_holds_the_primitives_a_pose_does_not_move() {
        let mut scene = Scene::new();
        let mut mesh = Mesh::new("pair");
        // Primitive 0 deforms; primitive 1 sits far away and has no influence.
        mesh.primitives.push(triangle([
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
        ]));
        mesh.primitives.push(triangle([
            [10.0, 0.0, 0.0],
            [11.0, 0.0, 0.0],
            [10.0, 1.0, 0.0],
        ]));
        scene.meshes.push(mesh);
        scene.influences.push(PrimitiveInfluences {
            mesh: 0,
            primitive: 0,
            influences: one_bone(false),
        });
        let outside = scene.authored_bounds_outside(DeformationPolicy::EXPLICIT);
        assert_eq!(outside.min, Vec3::new(10.0, 0.0, 0.0));
        assert_eq!(outside.max, Vec3::new(11.0, 1.0, 0.0));

        // An inferred association is outside the default policy, so both
        // primitives keep their authored bounds until inference is asked for.
        scene.influences[0].influences = one_bone(true);
        let outside = scene.authored_bounds_outside(DeformationPolicy::EXPLICIT);
        assert_eq!(outside.min, Vec3::ZERO);
        assert_eq!(outside.max, Vec3::new(11.0, 1.0, 0.0));
        let outside = scene.authored_bounds_outside(DeformationPolicy::WITH_INFERRED);
        assert_eq!(outside.min, Vec3::new(10.0, 0.0, 0.0));
    }

    #[test]
    fn bounds_cover_every_vertex() {
        let mut scene = Scene::new();
        let mut mesh = Mesh::new("triangle");
        mesh.primitives.push(triangle([
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 2.0, 3.0],
        ]));
        scene.meshes.push(mesh);
        scene.recompute_bounds();
        assert_eq!(scene.bounds.min, Vec3::ZERO);
        assert_eq!(scene.bounds.max, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(scene.bounds.center(), Vec3::new(0.5, 1.0, 1.5));
    }

    #[test]
    fn empty_bounds_sanitize_to_a_unit_box() {
        let bounds = Aabb::EMPTY.sanitized();
        assert!(bounds.is_finite());
        assert_eq!(bounds.size(), Vec3::ONE);
    }

    #[test]
    fn indices_outside_the_vertex_buffer_are_dropped() {
        let mut primitive = triangle([[0.0; 3], [1.0; 3], [2.0; 3]]);
        primitive.indices.extend([0, 1, 99, 0, 1]);
        assert_eq!(primitive.validate_indices(), 1);
        assert_eq!(primitive.indices, [0, 1, 2]);
    }

    #[test]
    fn surface_bytes_round_up_to_whole_blocks() {
        assert_eq!(TextureFormat::Bc1Unorm.surface_bytes(1, 1), Some(8));
        assert_eq!(TextureFormat::Bc7Unorm.surface_bytes(5, 9), Some(96));
        assert_eq!(TextureFormat::Rgba8Unorm.surface_bytes(3, 2), Some(24));
    }

    #[test]
    fn validation_replaces_a_missing_material_and_removes_empty_meshes() {
        let mut scene = Scene::new();
        let mut mesh = Mesh::new("empty");
        let mut primitive = triangle([[0.0; 3]; 3]);
        primitive.material = 7;
        mesh.primitives.push(primitive);
        scene.meshes.push(mesh);
        let diagnostics = scene.validate();
        assert_eq!(scene.materials.len(), 1);
        assert_eq!(scene.meshes[0].primitives[0].material, 0);
        assert!(diagnostics.iter().any(|d| d.reason.contains("material 7")));

        scene.meshes[0].primitives[0].indices.clear();
        scene.validate();
        assert!(scene.meshes.is_empty());
    }
}
