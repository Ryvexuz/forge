//! OpenUSD bridge powered by pure-Rust `openusd` + `openusd-schemas`.
//!
//! Supports `.usd`, `.usda`, `.usdc` (binary crate), and `.usdz` packages via
//! `openusd::usd::Stage`, extracting an immutable, `Send + Sync` [`UsdSceneSnapshot`]
//! while confining `!Send`/`!Sync` `openusd::usd::Stage` handles inside loader scope.
//!
//! Matrix convention note: OpenUSD (`gf::Mat4d`, matching Pixar C++ `GfMatrix4d`)
//! uses row-major row-vector matrices (`v_out = v_in * M`, translation in row 3),
//! whereas `scene::math::Mat4` uses row-major column-vector matrices
//! (`v_out = M * v_in`, translation in column 3). This bridge transposes every
//! 4x4 matrix across the boundary so transforms compose identically in Broadsword.

use crate::hierarchy::Node;
use crate::math::{Mat4, Quat, Vec3};
use crate::scene::{Mesh, Scene};
use crate::transform::Transform;
use openusd::usd::{self, InitialLoadSet, PrimPredicate, SchemaBase, Stage, TimeCode};
use openusd::{gf, sdf, usd_utils, vt};
use openusd_schemas::geom::{
    self, GprimSchema, ImageableExt, ImageableSchema, MeshSchema, PointBasedSchema, PrimvarsAPI,
    XformQuery, XformableExt,
};
use openusd_schemas::lux::{
    self, BoundableLightBaseSchema, DistantLightSchema, DomeLightSchema, DomeLight_1Schema,
    NonboundableLightBaseSchema, RectLightSchema, SphereLightSchema,
};
use openusd_schemas::shade::{self, Connectable, ConnectableContext, MaterialBindingAPI, NodeDefAPI};
use openusd_schemas::skel;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::path::Path;

/// Errors returned by the OpenUSD bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenUsdError {
    Open(String),
    Schema(String),
    InvalidPath(String),
    InvalidTopology(String),
    Export(String),
    Io(String),
}

impl fmt::Display for OpenUsdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(msg) => write!(f, "openusd open failed: {msg}"),
            Self::Schema(msg) => write!(f, "openusd schema error: {msg}"),
            Self::InvalidPath(msg) => write!(f, "invalid USD path: {msg}"),
            Self::InvalidTopology(msg) => write!(f, "invalid mesh topology: {msg}"),
            Self::Export(msg) => write!(f, "openusd export failed: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for OpenUsdError {}

impl From<openusd::Error> for OpenUsdError {
    fn from(err: openusd::Error) -> Self {
        Self::Open(err.to_string())
    }
}

impl From<openusd_schemas::SchemaError> for OpenUsdError {
    fn from(err: openusd_schemas::SchemaError) -> Self {
        Self::Schema(err.to_string())
    }
}

impl From<std::io::Error> for OpenUsdError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

impl From<sdf::PathParseError> for OpenUsdError {
    fn from(err: sdf::PathParseError) -> Self {
        Self::InvalidPath(err.to_string())
    }
}

impl From<usd::StageAuthoringError> for OpenUsdError {
    fn from(err: usd::StageAuthoringError) -> Self {
        Self::Export(err.to_string())
    }
}

/// Configuration for loading a USD stage into a [`UsdSceneSnapshot`].
#[derive(Clone, Debug, PartialEq)]
pub struct UsdLoadOptions {
    /// Frame time code at which to sample attributes and transforms (`None` = default time).
    pub time_code: Option<f64>,
    /// Whether to load payload arcs on stage population (`true` = `LoadAll`, `false` = `LoadNone`).
    pub load_payloads: bool,
    /// Whether traversal descends into native instance proxies (`PrimPredicate::DEFAULT_PROXIES`).
    pub traverse_instance_proxies: bool,
    /// Optional stage population mask prim paths (empty = unmasked).
    pub population_mask: Vec<String>,
}

impl Default for UsdLoadOptions {
    fn default() -> Self {
        Self {
            time_code: None,
            load_payloads: true,
            traverse_instance_proxies: true,
            population_mask: Vec::new(),
        }
    }
}

/// Composed prim summary in Broadsword's column-vector matrix convention.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdPrimInfo {
    pub path: String,
    pub name: String,
    pub parent_path: Option<String>,
    pub type_name: String,
    pub is_instance: bool,
    pub is_instance_proxy: bool,
    pub visible: bool,
    pub local_transform_f64: [[f64; 4]; 4],
    pub world_transform_f64: [[f64; 4]; 4],
    pub world_transform: Mat4,
}

/// Primvar interpolation mode matching `UsdGeom` tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsdInterpolation {
    Constant,
    Uniform,
    Varying,
    Vertex,
    FaceVarying,
}

impl UsdInterpolation {
    fn from_schema(interp: geom::Interpolation) -> Self {
        match interp {
            geom::Interpolation::Constant => Self::Constant,
            geom::Interpolation::Uniform => Self::Uniform,
            geom::Interpolation::Varying => Self::Varying,
            geom::Interpolation::Vertex => Self::Vertex,
            geom::Interpolation::FaceVarying => Self::FaceVarying,
        }
    }
}

/// Triangulated mesh extracted from a `UsdGeomMesh` prim.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdMesh {
    pub path: String,
    pub world_transform: Mat4,
    pub world_transform_f64: [[f64; 4]; 4],
    pub visible: bool,
    pub double_sided: bool,
    pub orientation: String,
    pub points: Vec<[f32; 3]>,
    pub face_vertex_counts: Vec<i32>,
    pub face_vertex_indices: Vec<i32>,
    /// Triangulated vertex indices into `points` (length is a multiple of 3).
    pub triangle_indices: Vec<u32>,
    /// Triangulated corner indices into `face_vertex_indices` (length matches `triangle_indices`).
    pub triangle_corner_indices: Vec<u32>,
    pub normals_interpolation: Option<UsdInterpolation>,
    pub normals: Vec<[f32; 3]>,
    /// Normals expanded per triangle corner (`triangle_indices.len()` when `normals` is present).
    pub triangle_corner_normals: Vec<[f32; 3]>,
    pub st_interpolation: Option<UsdInterpolation>,
    pub st_uvs: Vec<[f32; 2]>,
    /// UVs expanded per triangle corner (`triangle_indices.len()` when `st` is present).
    pub triangle_corner_uvs: Vec<[f32; 2]>,
    pub material_path: Option<String>,
}

/// Asset reference for a texture connected to a `UsdPreviewSurface` input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsdTextureRef {
    pub asset_path: String,
    pub resolved_path: Option<String>,
}

/// Scalar, color, or texture-driven `UsdPreviewSurface` channel.
#[derive(Clone, Debug, PartialEq)]
pub enum UsdChannel<T> {
    Unset,
    Value(T),
    Texture(UsdTextureRef),
}

impl<T> UsdChannel<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Value(v) => Some(v),
            _ => None,
        }
    }

    pub fn texture(&self) -> Option<&UsdTextureRef> {
        match self {
            Self::Texture(tex) => Some(tex),
            _ => None,
        }
    }
}

/// Decoded `UsdPreviewSurface` shading parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdPreviewSurfaceData {
    pub shader_path: String,
    pub diffuse_color: UsdChannel<[f32; 3]>,
    pub emissive_color: UsdChannel<[f32; 3]>,
    pub specular_color: UsdChannel<[f32; 3]>,
    pub metallic: UsdChannel<f32>,
    pub roughness: UsdChannel<f32>,
    pub clearcoat: UsdChannel<f32>,
    pub clearcoat_roughness: UsdChannel<f32>,
    pub opacity: UsdChannel<f32>,
    pub opacity_threshold: UsdChannel<f32>,
    pub ior: UsdChannel<f32>,
    pub normal: UsdChannel<[f32; 3]>,
    pub occlusion: UsdChannel<f32>,
}

/// Composed `UsdShadeMaterial` prim and its optional `UsdPreviewSurface`.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdMaterial {
    pub path: String,
    pub preview_surface: Option<UsdPreviewSurfaceData>,
}

/// Composed `UsdSkelSkeleton` hierarchy and poses at the sampled frame time.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdSkeletonData {
    pub path: String,
    pub joints: Vec<String>,
    pub parent_indices: Vec<i32>,
    pub bind_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub rest_local_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub world_joint_transforms_f64: Vec<[[f64; 4]; 4]>,
}

/// Per-prim `UsdSkelBindingAPI` skinning weights and joint influences.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdSkinnedMeshBinding {
    pub mesh_path: String,
    pub skeleton_path: Option<String>,
    pub is_rigidly_deformed: bool,
    pub influences_per_component: usize,
    pub joint_indices: Vec<i32>,
    pub joint_weights: Vec<f32>,
    pub geom_bind_transform_f64: [[f64; 4]; 4],
    pub skinning_method: String,
    pub joint_order: Option<Vec<String>>,
    pub blend_shapes: Vec<String>,
}

/// Immutable, thread-safe snapshot of a composed USD stage.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdSceneSnapshot {
    pub root_layer_id: String,
    pub default_prim: Option<String>,
    pub up_axis: Option<String>,
    pub meters_per_unit: Option<f64>,
    pub start_time_code: Option<f64>,
    pub end_time_code: Option<f64>,
    pub time_codes_per_second: Option<f64>,
    pub composition_errors: Vec<String>,
    pub prims: Vec<UsdPrimInfo>,
    pub meshes: Vec<UsdMesh>,
    pub materials: Vec<UsdMaterial>,
    pub skeletons: Vec<UsdSkeletonData>,
    pub skinned_bindings: Vec<UsdSkinnedMeshBinding>,
}

impl UsdSceneSnapshot {
    /// Look up a prim record by exact USD path.
    pub fn prim(&self, path: &str) -> Option<&UsdPrimInfo> {
        self.prims.iter().find(|p| p.path == path)
    }

    /// Look up a mesh record by exact USD path.
    pub fn mesh(&self, path: &str) -> Option<&UsdMesh> {
        self.meshes.iter().find(|m| m.path == path)
    }

    /// Total authored `points` vertex count summed across all extracted meshes.
    pub fn total_vertex_count(&self) -> usize {
        self.meshes.iter().map(|m| m.points.len()).sum()
    }

    /// Total polygon face count summed across all extracted meshes.
    pub fn total_face_count(&self) -> usize {
        self.meshes.iter().map(|m| m.face_vertex_counts.len()).sum()
    }

    /// Total triangulated triangle count summed across all extracted meshes.
    pub fn total_triangle_count(&self) -> usize {
        self.meshes.iter().map(|m| m.triangle_indices.len() / 3).sum()
    }

    /// Convert extracted meshes and hierarchy into Broadsword's [`Scene`].
    pub fn to_scene(&self) -> Result<Scene, OpenUsdError> {
        let mut scene = Scene::default();
        let mut path_to_node = BTreeMap::new();
        for prim in &self.prims {
            let parent = prim
                .parent_path
                .as_deref()
                .and_then(|p| path_to_node.get(p).copied());
            let transform = decompose_local_transform(&prim.local_transform_f64);
            let node_idx = scene.hierarchy.nodes.len();
            scene.hierarchy.nodes.push(Node {
                parent,
                mesh: None,
                transform,
            });
            path_to_node.insert(prim.path.as_str(), node_idx);
        }
        for usd_mesh in &self.meshes {
            let Some(&node_idx) = path_to_node.get(usd_mesh.path.as_str()) else {
                continue;
            };
            let mesh_idx = scene.meshes.len();
            scene.meshes.push(Mesh {
                positions: usd_mesh.points.clone(),
                indices: usd_mesh.triangle_indices.clone(),
            });
            scene.hierarchy.nodes[node_idx].mesh = Some(u32::try_from(mesh_idx).map_err(|_| {
                OpenUsdError::InvalidTopology("mesh count exceeded u32::MAX".into())
            })?);
        }
        Ok(scene)
    }
}

/// Projection mode for an extracted `UsdGeomCamera`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsdCameraProjectionData {
    Perspective,
    Orthographic,
}

/// Composed `UsdGeomCamera` parameters extracted at the sampled frame time.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdCameraData {
    pub path: String,
    pub world_transform_f64: [[f64; 4]; 4],
    pub world_transform: Mat4,
    pub visible: bool,
    pub projection: UsdCameraProjectionData,
    pub focal_length: f32,
    pub horizontal_aperture: f32,
    pub vertical_aperture: f32,
    pub horizontal_aperture_offset: f32,
    pub vertical_aperture_offset: f32,
    pub f_stop: f32,
    pub focus_distance: f32,
    pub near_clip: f32,
    pub far_clip: f32,
}

/// Light shape specialization for `UsdLux` prims.
#[derive(Clone, Debug, PartialEq)]
pub enum UsdLightKindData {
    Rect {
        width: f32,
        height: f32,
        texture_file: Option<UsdTextureRef>,
    },
    Distant {
        angle_deg: f32,
    },
    Dome {
        texture_file: Option<UsdTextureRef>,
        texture_format: Option<String>,
    },
    Sphere {
        radius: f32,
        treat_as_point: bool,
    },
}

/// Composed `UsdLux` light parameters extracted at the sampled frame time.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdLightData {
    pub path: String,
    pub world_transform_f64: [[f64; 4]; 4],
    pub world_transform: Mat4,
    pub visible: bool,
    pub kind: UsdLightKindData,
    pub color: [f32; 3],
    pub intensity: f32,
    pub exposure: f32,
    pub enable_color_temperature: bool,
    pub color_temperature: f32,
    pub normalize: bool,
}

/// Extracted MaterialX surface metadata when a material binds a `mtlx` context or `ND_*` shader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsdMaterialXData {
    pub render_context: String,
    pub shader_path: String,
    pub shader_id: Option<String>,
    pub node_def: Option<String>,
    pub inputs: Vec<(String, String)>,
    pub textures: Vec<UsdTextureRef>,
}

/// One time-sampled `UsdSkel` pose evaluated at `time_code`.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdSkelTimeSampleData {
    pub time_code: f64,
    pub local_joint_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub skel_joint_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub world_joint_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub skinning_transforms_f64: Vec<[[f64; 4]; 4]>,
    pub blend_shape_weights: Vec<f32>,
}

/// Authored time-sample animation track for a composed `UsdSkelSkeleton`.
#[derive(Clone, Debug, PartialEq)]
pub struct UsdSkelAnimationTrackData {
    pub skeleton_path: String,
    pub joint_order: Vec<String>,
    pub blend_shape_order: Vec<String>,
    pub time_samples: Vec<UsdSkelTimeSampleData>,
}

/// Extended render-oriented extraction bundle returned by [`load_render_bundle`].
#[derive(Clone, Debug, PartialEq)]
pub struct UsdBridgeRenderBundle {
    pub snapshot: UsdSceneSnapshot,
    pub cameras: Vec<UsdCameraData>,
    pub lights: Vec<UsdLightData>,
    pub materialx_by_path: BTreeMap<String, UsdMaterialXData>,
    pub skel_tracks: Vec<UsdSkelAnimationTrackData>,
}

/// Open a `.usd`, `.usda`, `.usdc`, or `.usdz` stage from disk and extract a [`UsdSceneSnapshot`].
pub fn load_stage(path: &Path, options: &UsdLoadOptions) -> Result<UsdSceneSnapshot, OpenUsdError> {
    let path_str = path
        .to_str()
        .ok_or_else(|| OpenUsdError::InvalidPath(path.display().to_string()))?;
    let stage = open_stage_with_options(path_str, options)?;
    Ok(extract_bundle(&stage, options, false, false)?.snapshot)
}

/// Open a `.usd`, `.usda`, `.usdc`, or `.usdz` stage and extract meshes, cameras, lights,
/// materials (including MaterialX metadata), and `UsdSkel` time-samples.
pub fn load_render_bundle(
    path: &Path,
    options: &UsdLoadOptions,
    extract_skel_time_samples: bool,
) -> Result<UsdBridgeRenderBundle, OpenUsdError> {
    let path_str = path
        .to_str()
        .ok_or_else(|| OpenUsdError::InvalidPath(path.display().to_string()))?;
    let stage = open_stage_with_options(path_str, options)?;
    extract_bundle(&stage, options, true, extract_skel_time_samples)
}

/// Evaluate world transforms (in `scene::math::Mat4` column-vector convention) for
/// `prim_paths` across multiple `times` in a single composed stage pass.
pub fn sample_world_transforms_at(
    path: &Path,
    prim_paths: &[&str],
    times: &[f64],
    options: &UsdLoadOptions,
) -> Result<Vec<Vec<Mat4>>, OpenUsdError> {
    let path_str = path
        .to_str()
        .ok_or_else(|| OpenUsdError::InvalidPath(path.display().to_string()))?;
    let stage = open_stage_with_options(path_str, options)?;
    let prims = prim_paths
        .iter()
        .map(|p| stage.prim(*p).map_err(OpenUsdError::from))
        .collect::<Result<Vec<_>, _>>()?;

    let mut xform_cache = geom::XformCache::default();
    let mut frames = Vec::with_capacity(times.len());
    for &t in times {
        xform_cache.set_time(Some(TimeCode::new(t)));
        let mut frame_mats = Vec::with_capacity(prims.len());
        for prim in &prims {
            let mat = xform_cache.local_to_world_transform(prim)?;
            frame_mats.push(mat4d_to_scene_mat4(mat));
        }
        frames.push(frame_mats);
    }
    Ok(frames)
}

/// Export a Broadsword [`Scene`] to `.usda`, `.usdc`, or `.usdz` using `openusd`.
pub fn export_scene(scene: &Scene, out_path: &Path) -> Result<(), OpenUsdError> {
    let stage = build_stage_from_scene(scene)?;
    write_stage_to_path(&stage, out_path)
}

/// Package an existing on-disk USD root layer and all of its dependencies
/// (sublayers, references, payloads, textures) into a 64-byte-aligned `.usdz` archive.
/// Returns any unresolved layer dependency identifiers skipped during packaging.
pub fn package_usdz(root_layer_path: &Path, out_usdz_path: &Path) -> Result<Vec<String>, OpenUsdError> {
    let root_str = root_layer_path
        .to_str()
        .ok_or_else(|| OpenUsdError::InvalidPath(root_layer_path.display().to_string()))?;
    let stage = open_stage_with_options(root_str, &UsdLoadOptions::default())?;
    let root_id = stage.root_layer().identifier().to_owned();
    let skipped = usd_utils::create_usdz_package(&stage, root_id.as_str(), out_usdz_path, None)?;
    Ok(skipped)
}

/// Build an in-memory `openusd::usd::Stage` from a Broadsword [`Scene`].
fn build_stage_from_scene(scene: &Scene) -> Result<Stage, OpenUsdError> {
    let stage = Stage::builder()
        .schema_registry(openusd_schemas::schema_registry())
        .in_memory("export.usda")?;
    geom::set_stage_up_axis(&stage, geom::UpAxis::Y)
        .map_err(|e| OpenUsdError::Export(e.to_string()))?;
    stage
        .set_stage_metadata(geom::tokens::METERS_PER_UNIT, 1.0_f64)
        .map_err(|e| OpenUsdError::Export(e.to_string()))?;

    let nodes = &scene.hierarchy.nodes;
    let mut children = vec![Vec::new(); nodes.len()];
    let mut roots = Vec::new();
    for (idx, node) in nodes.iter().enumerate() {
        if let Some(parent) = node.parent {
            let parent_bucket = children
                .get_mut(parent)
                .ok_or_else(|| OpenUsdError::InvalidTopology(format!("invalid parent index {parent}")))?;
            parent_bucket.push(idx);
        } else {
            roots.push(idx);
        }
    }

    let mut stack: Vec<(usize, String)> = roots
        .into_iter()
        .rev()
        .map(|i| (i, format!("/n{i}")))
        .collect();
    let mut first_root = None;
    while let Some((idx, prim_path)) = stack.pop() {
        if first_root.is_none() {
            first_root = Some(format!("n{idx}"));
        }
        let node = &nodes[idx];
        let xformable = if let Some(mesh_idx) = node.mesh {
            let mesh = scene
                .meshes
                .get(mesh_idx as usize)
                .ok_or_else(|| OpenUsdError::InvalidTopology(format!("invalid mesh index {mesh_idx}")))?;
            let usd_mesh = geom::Mesh::define(&stage, prim_path.as_str())?;
            let points: Vec<gf::Vec3f> = mesh
                .positions
                .iter()
                .map(|&[x, y, z]| gf::vec3f(x, y, z))
                .collect();
            let tri_count = mesh.indices.len() / 3;
            let face_vertex_counts = vec![3_i32; tri_count];
            let face_vertex_indices: Vec<i32> = mesh
                .indices
                .iter()
                .map(|&v| i32::try_from(v))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| OpenUsdError::InvalidTopology("vertex index exceeds i32::MAX".into()))?;
            usd_mesh
                .create_points_attr()?
                .set(vt::Value::Vec3fVec(points))?;
            usd_mesh
                .create_face_vertex_counts_attr()?
                .set(vt::Value::IntVec(face_vertex_counts))?;
            usd_mesh
                .create_face_vertex_indices_attr()?
                .set(vt::Value::IntVec(face_vertex_indices))?;
            geom::Xformable::from_prim_unchecked(usd_mesh.prim().clone())
        } else {
            let xform = geom::Xform::define(&stage, prim_path.as_str())?;
            geom::Xformable::from_prim_unchecked(xform.prim().clone())
        };

        let t = node.transform.translation;
        let [qx, qy, qz, qw] = node.transform.rotation.components();
        let s = node.transform.scale;
        xformable
            .set_translate(gf::vec3d(f64::from(t.x), f64::from(t.y), f64::from(t.z)))?
            .set_orient(gf::quatf(qw, qx, qy, qz))?
            .set_scale(gf::vec3f(s.x, s.y, s.z))?;

        for &child in children[idx].iter().rev() {
            stack.push((child, format!("{prim_path}/n{child}")));
        }
    }

    if let Some(default_prim) = first_root {
        stage
            .set_default_prim(default_prim.as_str())
            .map_err(|e| OpenUsdError::Export(e.to_string()))?;
    }
    Ok(stage)
}

fn write_stage_to_path(stage: &Stage, out_path: &Path) -> Result<(), OpenUsdError> {
    let out_str = out_path
        .to_str()
        .ok_or_else(|| OpenUsdError::InvalidPath(out_path.display().to_string()))?;
    if out_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("usdz"))
    {
        let flattened = stage.flatten()?;
        usd_utils::create_usdz_package(stage, &flattened, out_path, Some("root.usdc"))?;
    } else {
        stage
            .root_layer()
            .export(out_str)
            .map_err(|e| OpenUsdError::Export(e.to_string()))?;
    }
    Ok(())
}

fn open_stage_with_options(path_str: &str, options: &UsdLoadOptions) -> Result<Stage, OpenUsdError> {
    let load_set = if options.load_payloads {
        InitialLoadSet::LoadAll
    } else {
        InitialLoadSet::LoadNone
    };
    let mut builder = Stage::builder()
        .schema_registry(openusd_schemas::schema_registry())
        .load(load_set);
    if !options.population_mask.is_empty() {
        let mask = usd::StagePopulationMask::new(options.population_mask.iter().map(String::as_str))
            .map_err(|e| OpenUsdError::InvalidPath(e.to_string()))?;
        builder = builder.mask(mask);
    }
    Ok(builder.open(path_str)?)
}

fn extract_bundle(
    stage: &Stage,
    options: &UsdLoadOptions,
    extract_render_extras: bool,
    extract_skel_time_samples: bool,
) -> Result<UsdBridgeRenderBundle, OpenUsdError> {
    let time = options.time_code.map(TimeCode::new);
    let predicate = if options.traverse_instance_proxies {
        PrimPredicate::DEFAULT_PROXIES
    } else {
        PrimPredicate::DEFAULT
    };

    let mut binding_cache = shade::BindingCache::default();

    let mut prim_paths = Vec::new();
    stage.traverse(predicate, |p| prim_paths.push(p.clone()))?;

    let mut prims = Vec::with_capacity(prim_paths.len());
    let mut meshes = Vec::new();
    let mut cameras = Vec::new();
    let mut lights = Vec::new();
    let mut materials = Vec::new();
    let mut materialx_by_path = BTreeMap::new();
    let mut seen_materials = HashSet::new();
    let mut skel_roots = Vec::new();
    let mut standalone_skels = Vec::new();
    let mut tri_scratch = TriangulateScratch::default();
    // DFS pre-order ancestor stack: (prim_path, world_transform, subtree_has_invisible_imageable).
    let mut ancestors: Vec<(String, gf::Mat4d, bool)> = Vec::with_capacity(16);
    let mut fallback_xform_cache: Option<geom::XformCache> = None;

    for path in prim_paths {
        let prim = stage.prim(path.clone())?;
        let xq = XformQuery::for_prim(&prim)?;
        let local_raw = xq.local_transform(time)?;
        let resets = xq.resets_xform_stack();
        let path_str = path.as_str();
        let parent_cow = parent_prim_str(&path, path_str);
        let parent_str = parent_cow.as_deref();
        while ancestors
            .last()
            .is_some_and(|(anc_path, _, _)| Some(anc_path.as_str()) != parent_str)
        {
            ancestors.pop();
        }
        let (world_raw, parent_invisible) = match parent_str {
            None => (local_raw, false),
            Some(_) => {
                if let Some((_, parent_world, parent_inv)) = ancestors.last() {
                    let w = if resets {
                        local_raw
                    } else {
                        local_raw * *parent_world
                    };
                    (w, *parent_inv)
                } else {
                    // Fallback when a population mask skips ancestor prims.
                    let xc = fallback_xform_cache.get_or_insert_with(|| geom::XformCache::new(time));
                    let w = xc.local_to_world_transform(&prim)?;
                    let anc_inv = prim
                        .parent()
                        .and_then(|p| geom::Imageable::from_prim(p).ok().flatten())
                        .is_some_and(|img| {
                            img.compute_visibility(time)
                                .is_ok_and(|v| v == geom::Visibility::Invisible)
                        });
                    (w, anc_inv)
                }
            }
        };

        let type_tok = prim.type_name()?;
        let type_str = type_tok.as_ref().map(|t| t.as_str()).unwrap_or("");
        let (visible, subtree_invisible) = compute_prim_visibility(
            &prim,
            type_str,
            time,
            parent_invisible,
        )?;

        let path_owned = path_str.to_owned();
        let parent_path = parent_str.map(str::to_owned);

        prims.push(UsdPrimInfo {
            path: path_owned.clone(),
            name: path.name().unwrap_or_default().to_owned(),
            parent_path,
            type_name: type_str.to_owned(),
            is_instance: prim.is_instance()?,
            is_instance_proxy: prim.is_instance_proxy()?,
            visible,
            local_transform_f64: mat4d_to_scene_rows_f64(local_raw),
            world_transform_f64: mat4d_to_scene_rows_f64(world_raw),
            world_transform: mat4d_to_scene_mat4(world_raw),
        });
        ancestors.push((path_owned.clone(), world_raw, subtree_invisible));

        match type_str {
            "" | "Xform" | "Scope" | "Shader" | "NodeGraph" | "SkelAnimation" | "BlendShape"
            | "GeomSubset" => {}
            "Mesh" => {
                let usd_mesh = geom::Mesh::from_prim_unchecked(prim.clone());
                let mat_path = MaterialBindingAPI::from_prim_unchecked(prim)
                    .resolve_binding(shade::tokens::ALL_PURPOSE, true, &mut binding_cache)?
                    .map(|resolved| resolved.material_path().as_str().to_owned());
                if let Some(mp) = &mat_path {
                    if seen_materials.insert(mp.clone()) {
                        if let Ok(mat_sdf) = sdf::path(mp.as_str()) {
                            if let Some(mat) = extract_material(stage, &mat_sdf)? {
                                if extract_render_extras {
                                    if let Some(mtlx) = extract_materialx_metadata(stage, &mat_sdf, time)? {
                                        materialx_by_path.insert(mp.clone(), mtlx);
                                    }
                                }
                                materials.push(mat);
                            }
                        }
                    }
                }
                meshes.push(extract_mesh(
                    &usd_mesh,
                    time,
                    world_raw,
                    visible,
                    mat_path,
                    &mut tri_scratch,
                )?);
            }
            "Material" => {
                if seen_materials.insert(path_owned.clone()) {
                    if let Some(mat_data) = extract_material(stage, &path)? {
                        if extract_render_extras {
                            if let Some(mtlx) = extract_materialx_metadata(stage, &path, time)? {
                                materialx_by_path.insert(path_owned, mtlx);
                            }
                        }
                        materials.push(mat_data);
                    }
                }
            }
            "Camera" => {
                if extract_render_extras {
                    let cam = geom::Camera::from_prim_unchecked(prim);
                    cameras.push(extract_camera(&cam, time, world_raw, visible)?);
                }
            }
            "RectLight" | "DistantLight" | "DomeLight" | "DomeLight_1" | "SphereLight" => {
                if extract_render_extras {
                    if let Some(light) = extract_light(stage, &path, time, world_raw, visible)? {
                        lights.push(light);
                    }
                }
            }
            "SkelRoot" => {
                skel_roots.push(skel::Root::from_prim_unchecked(prim));
            }
            "Skeleton" => {
                standalone_skels.push(skel::Skeleton::from_prim_unchecked(prim));
            }
            _ => {
                if let Some(usd_mesh) = geom::Mesh::from_prim(prim.clone())? {
                    let mat_path = MaterialBindingAPI::from_prim_unchecked(prim.clone())
                        .resolve_binding(shade::tokens::ALL_PURPOSE, true, &mut binding_cache)?
                        .map(|resolved| resolved.material_path().as_str().to_owned());
                    if let Some(mp) = &mat_path {
                        if seen_materials.insert(mp.clone()) {
                            if let Ok(mat_sdf) = sdf::path(mp.as_str()) {
                                if let Some(mat) = extract_material(stage, &mat_sdf)? {
                                    if extract_render_extras {
                                        if let Some(mtlx) =
                                            extract_materialx_metadata(stage, &mat_sdf, time)?
                                        {
                                            materialx_by_path.insert(mp.clone(), mtlx);
                                        }
                                    }
                                    materials.push(mat);
                                }
                            }
                        }
                    }
                    meshes.push(extract_mesh(
                        &usd_mesh,
                        time,
                        world_raw,
                        visible,
                        mat_path,
                        &mut tri_scratch,
                    )?);
                }
                if let Some(mat) = shade::Material::from_prim(prim.clone())? {
                    if seen_materials.insert(path_owned.clone()) {
                        if let Some(mat_data) = extract_material(stage, mat.path())? {
                            if extract_render_extras {
                                if let Some(mtlx) =
                                    extract_materialx_metadata(stage, mat.path(), time)?
                                {
                                    materialx_by_path.insert(path_owned, mtlx);
                                }
                            }
                            materials.push(mat_data);
                        }
                    }
                }
                if extract_render_extras {
                    if let Some(cam) = geom::Camera::from_prim(prim.clone())? {
                        cameras.push(extract_camera(&cam, time, world_raw, visible)?);
                    }
                    if let Some(light) = extract_light(stage, &path, time, world_raw, visible)? {
                        lights.push(light);
                    }
                }
                if let Some(root) = skel::Root::from_prim(prim.clone())? {
                    skel_roots.push(root);
                }
                if let Some(skeleton) = skel::Skeleton::from_prim(prim)? {
                    standalone_skels.push(skeleton);
                }
            }
        }
    }

    let skel_extracted = if skel_roots.is_empty() && standalone_skels.is_empty() {
        ExtractedSkelData {
            skeletons: Vec::new(),
            skinned_bindings: Vec::new(),
            skel_tracks: Vec::new(),
        }
    } else {
        let mut xform_cache = fallback_xform_cache.unwrap_or_else(|| geom::XformCache::new(time));
        extract_skel_data(
            stage,
            predicate,
            &skel_roots,
            &standalone_skels,
            &mut xform_cache,
            extract_skel_time_samples,
        )?
    };

    let up_axis = geom::stage_up_axis(stage)
        .ok()
        .map(|a| a.as_token().to_owned());
    let meters_per_unit = geom::stage_meters_per_unit(stage).ok();
    let (start_time_code, end_time_code, time_codes_per_second) =
        if stage.has_authored_time_code_range() {
            (
                Some(stage.start_time_code()),
                Some(stage.end_time_code()),
                Some(stage.time_codes_per_second()),
            )
        } else {
            (None, None, None)
        };
    let composition_errors = stage
        .composition_errors()
        .into_iter()
        .map(|diag| diag.to_string())
        .collect();

    Ok(UsdBridgeRenderBundle {
        snapshot: UsdSceneSnapshot {
            root_layer_id: stage.root_layer().identifier().to_owned(),
            default_prim: stage.default_prim().map(|t| t.as_str().to_owned()),
            up_axis,
            meters_per_unit,
            start_time_code,
            end_time_code,
            time_codes_per_second,
            composition_errors,
            prims,
            meshes,
            materials,
            skeletons: skel_extracted.skeletons,
            skinned_bindings: skel_extracted.skinned_bindings,
        },
        cameras,
        lights,
        materialx_by_path,
        skel_tracks: skel_extracted.skel_tracks,
    })
}

#[inline]
fn parent_prim_str<'a>(path: &sdf::Path, path_str: &'a str) -> Option<Cow<'a, str>> {
    if !path_str.contains(['{', '[']) {
        let slash = path_str.rfind('/')?;
        return (slash > 0).then(|| Cow::Borrowed(&path_str[..slash]));
    }
    path.parent().and_then(|p| {
        let s = p.as_str();
        (s != "/").then(|| Cow::Owned(s.to_owned()))
    })
}

#[inline]
fn is_known_imageable_type(type_str: &str) -> bool {
    matches!(
        type_str,
        "Xform"
            | "Mesh"
            | "Scope"
            | "Camera"
            | "RectLight"
            | "DistantLight"
            | "DomeLight"
            | "DomeLight_1"
            | "SphereLight"
            | "SkelRoot"
            | "Skeleton"
            | "BasisCurves"
            | "NurbsCurves"
            | "NurbsPatch"
            | "Points"
            | "Cube"
            | "Sphere"
            | "Cone"
            | "Cylinder"
            | "Capsule"
            | "Plane"
            | "PointInstancer"
    )
}

#[inline]
fn is_known_non_imageable_type(type_str: &str) -> bool {
    matches!(
        type_str,
        "" | "Material" | "Shader" | "NodeGraph" | "SkelAnimation" | "BlendShape" | "GeomSubset"
    )
}

/// Compute `(prim_visible, subtree_has_invisible_imageable)` without ancestor walks.
fn compute_prim_visibility(
    prim: &openusd::usd::Prim,
    type_str: &str,
    time: Option<TimeCode>,
    parent_invisible: bool,
) -> Result<(bool, bool), OpenUsdError> {
    if is_known_non_imageable_type(type_str) {
        return Ok((true, parent_invisible));
    }
    if is_known_imageable_type(type_str) {
        if parent_invisible {
            return Ok((false, true));
        }
        let own_inv = geom::Imageable::from_prim_unchecked(prim.clone())
            .visibility_attr()
            .get_at::<openusd::tf::Token>(time)?
            .as_deref()
            == Some(geom::tokens::INVISIBLE);
        return Ok((!own_inv, own_inv));
    }
    if let Some(img) = geom::Imageable::from_prim(prim.clone())? {
        if parent_invisible {
            return Ok((false, true));
        }
        let own_inv = img
            .visibility_attr()
            .get_at::<openusd::tf::Token>(time)?
            .as_deref()
            == Some(geom::tokens::INVISIBLE);
        Ok((!own_inv, own_inv))
    } else {
        Ok((true, parent_invisible))
    }
}

fn extract_camera(
    cam: &geom::Camera,
    time: Option<TimeCode>,
    world_raw: gf::Mat4d,
    visible: bool,
) -> Result<UsdCameraData, OpenUsdError> {
    let gf_cam = cam.camera_at(time)?;
    let projection = match gf_cam.projection {
        gf::Projection::Perspective => UsdCameraProjectionData::Perspective,
        gf::Projection::Orthographic => UsdCameraProjectionData::Orthographic,
    };
    Ok(UsdCameraData {
        path: cam.path().as_str().to_owned(),
        world_transform_f64: mat4d_to_scene_rows_f64(world_raw),
        world_transform: mat4d_to_scene_mat4(world_raw),
        visible,
        projection,
        focal_length: gf_cam.focal_length,
        horizontal_aperture: gf_cam.horizontal_aperture,
        vertical_aperture: gf_cam.vertical_aperture,
        horizontal_aperture_offset: gf_cam.horizontal_aperture_offset,
        vertical_aperture_offset: gf_cam.vertical_aperture_offset,
        f_stop: gf_cam.f_stop,
        focus_distance: gf_cam.focus_distance,
        near_clip: gf_cam.clipping_range.min(),
        far_clip: gf_cam.clipping_range.max(),
    })
}

fn decode_color_attr(attr: &usd::Attribute, time: Option<TimeCode>) -> Result<[f32; 3], OpenUsdError> {
    match attr.get_at::<vt::Value>(time)? {
        Some(vt::Value::Vec3f(v)) => Ok([v.x, v.y, v.z]),
        Some(vt::Value::Vec3d(v)) => Ok([v.x as f32, v.y as f32, v.z as f32]),
        Some(vt::Value::Vec3h(v)) => Ok([v.x.to_f32(), v.y.to_f32(), v.z.to_f32()]),
        _ => Ok([1.0, 1.0, 1.0]),
    }
}

fn read_asset_ref(attr: &usd::Attribute, time: Option<TimeCode>) -> Result<Option<UsdTextureRef>, OpenUsdError> {
    Ok(attr
        .get_at::<sdf::AssetPath>(time)?
        .filter(|a| !a.is_empty())
        .map(|a| UsdTextureRef {
            asset_path: a.asset_path().to_owned(),
            resolved_path: a.resolved_path().map(str::to_owned),
        }))
}

fn extract_light(
    stage: &Stage,
    path: &sdf::Path,
    time: Option<TimeCode>,
    world_raw: gf::Mat4d,
    visible: bool,
) -> Result<Option<UsdLightData>, OpenUsdError> {
    if let Some(rect) = lux::RectLight::get(stage, path.clone())? {
        let color = decode_color_attr(&rect.color_attr(), time)?;
        let intensity = rect.intensity_attr().get_at::<f32>(time)?.unwrap_or(1.0);
        let exposure = rect.exposure_attr().get_at::<f32>(time)?.unwrap_or(0.0);
        let enable_color_temperature = rect
            .enable_color_temperature_attr()
            .get_at::<bool>(time)?
            .unwrap_or(false);
        let color_temperature = rect.color_temperature_attr().get_at::<f32>(time)?.unwrap_or(6500.0);
        let normalize = rect.normalize_attr().get_at::<bool>(time)?.unwrap_or(false);
        let width = rect.width_attr().get_at::<f32>(time)?.unwrap_or(1.0);
        let height = rect.height_attr().get_at::<f32>(time)?.unwrap_or(1.0);
        let texture_file = read_asset_ref(&rect.texture_file_attr(), time)?;
        return Ok(Some(UsdLightData {
            path: path.as_str().to_owned(),
            world_transform_f64: mat4d_to_scene_rows_f64(world_raw),
            world_transform: mat4d_to_scene_mat4(world_raw),
            visible,
            kind: UsdLightKindData::Rect {
                width,
                height,
                texture_file,
            },
            color,
            intensity,
            exposure,
            enable_color_temperature,
            color_temperature,
            normalize,
        }));
    }
    if let Some(distant) = lux::DistantLight::get(stage, path.clone())? {
        let color = decode_color_attr(&distant.color_attr(), time)?;
        let intensity = distant.intensity_attr().get_at::<f32>(time)?.unwrap_or(50000.0);
        let exposure = distant.exposure_attr().get_at::<f32>(time)?.unwrap_or(0.0);
        let enable_color_temperature = distant
            .enable_color_temperature_attr()
            .get_at::<bool>(time)?
            .unwrap_or(false);
        let color_temperature = distant
            .color_temperature_attr()
            .get_at::<f32>(time)?
            .unwrap_or(6500.0);
        let normalize = distant.normalize_attr().get_at::<bool>(time)?.unwrap_or(false);
        let angle_deg = distant.angle_attr().get_at::<f32>(time)?.unwrap_or(0.53);
        return Ok(Some(UsdLightData {
            path: path.as_str().to_owned(),
            world_transform_f64: mat4d_to_scene_rows_f64(world_raw),
            world_transform: mat4d_to_scene_mat4(world_raw),
            visible,
            kind: UsdLightKindData::Distant { angle_deg },
            color,
            intensity,
            exposure,
            enable_color_temperature,
            color_temperature,
            normalize,
        }));
    }
    if let Some(dome) = lux::DomeLight::get(stage, path.clone())? {
        let color = decode_color_attr(&dome.color_attr(), time)?;
        let intensity = dome.intensity_attr().get_at::<f32>(time)?.unwrap_or(1.0);
        let exposure = dome.exposure_attr().get_at::<f32>(time)?.unwrap_or(0.0);
        let enable_color_temperature = dome
            .enable_color_temperature_attr()
            .get_at::<bool>(time)?
            .unwrap_or(false);
        let color_temperature = dome.color_temperature_attr().get_at::<f32>(time)?.unwrap_or(6500.0);
        let normalize = dome.normalize_attr().get_at::<bool>(time)?.unwrap_or(false);
        let texture_file = read_asset_ref(&dome.texture_file_attr(), time)?;
        let texture_format = dome
            .texture_format_attr()
            .get_at::<openusd::tf::Token>(time)?
            .map(|t| t.as_str().to_owned());
        return Ok(Some(UsdLightData {
            path: path.as_str().to_owned(),
            world_transform_f64: mat4d_to_scene_rows_f64(world_raw),
            world_transform: mat4d_to_scene_mat4(world_raw),
            visible,
            kind: UsdLightKindData::Dome {
                texture_file,
                texture_format,
            },
            color,
            intensity,
            exposure,
            enable_color_temperature,
            color_temperature,
            normalize,
        }));
    }
    if let Some(dome1) = lux::DomeLight_1::get(stage, path.clone())? {
        let color = decode_color_attr(&dome1.color_attr(), time)?;
        let intensity = dome1.intensity_attr().get_at::<f32>(time)?.unwrap_or(1.0);
        let exposure = dome1.exposure_attr().get_at::<f32>(time)?.unwrap_or(0.0);
        let enable_color_temperature = dome1
            .enable_color_temperature_attr()
            .get_at::<bool>(time)?
            .unwrap_or(false);
        let color_temperature = dome1.color_temperature_attr().get_at::<f32>(time)?.unwrap_or(6500.0);
        let normalize = dome1.normalize_attr().get_at::<bool>(time)?.unwrap_or(false);
        let texture_file = read_asset_ref(&dome1.texture_file_attr(), time)?;
        let texture_format = dome1
            .texture_format_attr()
            .get_at::<openusd::tf::Token>(time)?
            .map(|t| t.as_str().to_owned());
        return Ok(Some(UsdLightData {
            path: path.as_str().to_owned(),
            world_transform_f64: mat4d_to_scene_rows_f64(world_raw),
            world_transform: mat4d_to_scene_mat4(world_raw),
            visible,
            kind: UsdLightKindData::Dome {
                texture_file,
                texture_format,
            },
            color,
            intensity,
            exposure,
            enable_color_temperature,
            color_temperature,
            normalize,
        }));
    }
    if let Some(sphere) = lux::SphereLight::get(stage, path.clone())? {
        let color = decode_color_attr(&sphere.color_attr(), time)?;
        let intensity = sphere.intensity_attr().get_at::<f32>(time)?.unwrap_or(1.0);
        let exposure = sphere.exposure_attr().get_at::<f32>(time)?.unwrap_or(0.0);
        let enable_color_temperature = sphere
            .enable_color_temperature_attr()
            .get_at::<bool>(time)?
            .unwrap_or(false);
        let color_temperature = sphere
            .color_temperature_attr()
            .get_at::<f32>(time)?
            .unwrap_or(6500.0);
        let normalize = sphere.normalize_attr().get_at::<bool>(time)?.unwrap_or(false);
        let radius = sphere.radius_attr().get_at::<f32>(time)?.unwrap_or(0.5);
        let treat_as_point = sphere.treat_as_point_attr().get_at::<bool>(time)?.unwrap_or(false);
        return Ok(Some(UsdLightData {
            path: path.as_str().to_owned(),
            world_transform_f64: mat4d_to_scene_rows_f64(world_raw),
            world_transform: mat4d_to_scene_mat4(world_raw),
            visible,
            kind: UsdLightKindData::Sphere {
                radius,
                treat_as_point,
            },
            color,
            intensity,
            exposure,
            enable_color_temperature,
            color_temperature,
            normalize,
        }));
    }
    Ok(None)
}

fn extract_mesh(
    usd_mesh: &geom::Mesh,
    time: Option<TimeCode>,
    world_raw: gf::Mat4d,
    visible: bool,
    material_path: Option<String>,
    scratch: &mut TriangulateScratch,
) -> Result<UsdMesh, OpenUsdError> {
    let points = decode_vec3_array(usd_mesh.points_attr().get_at::<vt::Value>(time)?)?;
    let face_vertex_counts = usd_mesh
        .face_vertex_counts_attr()
        .get_at::<Vec<i32>>(time)?
        .unwrap_or_default();
    let face_vertex_indices = usd_mesh
        .face_vertex_indices_attr()
        .get_at::<Vec<i32>>(time)?
        .unwrap_or_default();

    let (triangle_indices, triangle_corner_indices) =
        triangulate_mesh_with_scratch(&points, &face_vertex_counts, &face_vertex_indices, scratch)?;

    let (normals_interpolation, normals) = read_normals(usd_mesh, time)?;
    let triangle_corner_normals = expand_primvar_per_corner(
        &normals,
        normals_interpolation,
        &face_vertex_counts,
        &triangle_indices,
        &triangle_corner_indices,
    );

    let (st_interpolation, st_uvs) = read_st_primvar(usd_mesh.prim(), time)?;
    let triangle_corner_uvs = expand_primvar_per_corner(
        &st_uvs,
        st_interpolation,
        &face_vertex_counts,
        &triangle_indices,
        &triangle_corner_indices,
    );

    let double_sided = usd_mesh.double_sided_attr().get_at::<bool>(time)?.unwrap_or(false);
    let orientation = usd_mesh
        .orientation_attr()
        .get_at::<openusd::tf::Token>(time)?
        .map(|t| t.as_str().to_owned())
        .unwrap_or_else(|| "rightHanded".to_owned());

    Ok(UsdMesh {
        path: usd_mesh.path().as_str().to_owned(),
        world_transform: mat4d_to_scene_mat4(world_raw),
        world_transform_f64: mat4d_to_scene_rows_f64(world_raw),
        visible,
        double_sided,
        orientation,
        points,
        face_vertex_counts,
        face_vertex_indices,
        triangle_indices,
        triangle_corner_indices,
        normals_interpolation,
        normals,
        triangle_corner_normals,
        st_interpolation,
        st_uvs,
        triangle_corner_uvs,
        material_path,
    })
}

fn read_normals(
    usd_mesh: &geom::Mesh,
    time: Option<TimeCode>,
) -> Result<(Option<UsdInterpolation>, Vec<[f32; 3]>), OpenUsdError> {
    let normals_attr = usd_mesh.normals_attr();
    if normals_attr.has_authored_value()? {
        let interp = normals_attr
            .metadata::<geom::Interpolation>(geom::tokens::INTERPOLATION)?
            .map(UsdInterpolation::from_schema)
            .or(Some(UsdInterpolation::FaceVarying));
        let vals = decode_vec3_array(normals_attr.get_at::<vt::Value>(time)?)?;
        return Ok((interp, vals));
    }
    let primvars = PrimvarsAPI::from_prim_unchecked(usd_mesh.prim().clone());
    if let Some(pv) = primvars.primvar_with_inheritance("normals")? {
        let interp = Some(UsdInterpolation::from_schema(pv.interpolation()?));
        let vals = decode_vec3_array(pv.flattened::<vt::Value>(time)?)?;
        return Ok((interp, vals));
    }
    Ok((None, Vec::new()))
}

fn read_st_primvar(
    prim: &openusd::usd::Prim,
    time: Option<TimeCode>,
) -> Result<(Option<UsdInterpolation>, Vec<[f32; 2]>), OpenUsdError> {
    let primvars = PrimvarsAPI::from_prim_unchecked(prim.clone());
    for name in ["st", "uv"] {
        if let Some(pv) = primvars.primvar_with_inheritance(name)? {
            let interp = Some(UsdInterpolation::from_schema(pv.interpolation()?));
            let vals = decode_vec2_array(pv.flattened::<vt::Value>(time)?)?;
            return Ok((interp, vals));
        }
    }
    Ok((None, Vec::new()))
}

fn expand_primvar_per_corner<T: Copy>(
    values: &[T],
    interpolation: Option<UsdInterpolation>,
    face_vertex_counts: &[i32],
    triangle_indices: &[u32],
    triangle_corner_indices: &[u32],
) -> Vec<T> {
    if values.is_empty() {
        return Vec::new();
    }
    let Some(interp) = interpolation else {
        return Vec::new();
    };
    match interp {
        UsdInterpolation::Constant => vec![values[0]; triangle_indices.len()],
        UsdInterpolation::Vertex | UsdInterpolation::Varying => {
            let mut out = Vec::with_capacity(triangle_indices.len());
            for &vi in triangle_indices {
                if let Some(&val) = values.get(vi as usize) {
                    out.push(val);
                }
            }
            out
        }
        UsdInterpolation::FaceVarying => {
            let mut out = Vec::with_capacity(triangle_corner_indices.len());
            for &ci in triangle_corner_indices {
                if let Some(&val) = values.get(ci as usize) {
                    out.push(val);
                }
            }
            out
        }
        UsdInterpolation::Uniform => {
            let mut out = Vec::with_capacity(triangle_indices.len());
            for (face_idx, &count) in face_vertex_counts.iter().enumerate() {
                if count < 3 {
                    continue;
                }
                let Some(&val) = values.get(face_idx) else {
                    break;
                };
                let tris_in_face = (count - 2) as usize;
                out.resize(out.len() + tris_in_face * 3, val);
            }
            out
        }
    }
}

fn extract_material(stage: &openusd::usd::Stage, path: &sdf::Path) -> Result<Option<UsdMaterial>, OpenUsdError> {
    if shade::Material::get(stage, path.clone())?.is_none() {
        return Ok(None);
    }
    let preview = shade::read_preview_surface(stage, path)?.map(|ps| UsdPreviewSurfaceData {
        shader_path: ps.shader.as_str().to_owned(),
        diffuse_color: convert_vec3_channel(ps.diffuse_color),
        emissive_color: convert_vec3_channel(ps.emissive_color),
        specular_color: convert_vec3_channel(ps.specular_color),
        metallic: convert_f32_channel(ps.metallic),
        roughness: convert_f32_channel(ps.roughness),
        clearcoat: convert_f32_channel(ps.clearcoat),
        clearcoat_roughness: convert_f32_channel(ps.clearcoat_roughness),
        opacity: convert_f32_channel(ps.opacity),
        opacity_threshold: convert_f32_channel(ps.opacity_threshold),
        ior: convert_f32_channel(ps.ior),
        normal: convert_vec3_channel(ps.normal),
        occlusion: convert_f32_channel(ps.occlusion),
    });
    Ok(Some(UsdMaterial {
        path: path.as_str().to_owned(),
        preview_surface: preview,
    }))
}

fn extract_materialx_metadata(
    stage: &openusd::usd::Stage,
    path: &sdf::Path,
    time: Option<TimeCode>,
) -> Result<Option<UsdMaterialXData>, OpenUsdError> {
    let Some(material) = shade::Material::get(stage, path.clone())? else {
        return Ok(None);
    };
    let ctx = ConnectableContext::default();
    let (render_context, terminal) =
        if let Some(t) = ctx.terminal_source(&material, shade::TerminalKind::Surface, &["mtlx"])? {
            ("mtlx".to_owned(), Some(t))
        } else if let Some(t) = ctx.terminal_source(&material, shade::TerminalKind::Surface, &[])? {
            (String::new(), Some(t))
        } else {
            (String::new(), None)
        };
    let Some(terminal) = terminal else {
        return Ok(None);
    };
    let Some(source) = terminal.sources().first() else {
        return Ok(None);
    };
    let Some(shader) = source.shader() else {
        return Ok(None);
    };
    let shader_id = NodeDefAPI::from_prim_unchecked(shader.prim().clone())
        .shader_id()?
        .map(|t| t.as_str().to_owned());
    let is_mtlx = render_context == "mtlx"
        || shader_id
            .as_deref()
            .is_some_and(|id| id.starts_with("ND_"));
    if !is_mtlx {
        return Ok(None);
    }

    let mut inputs = Vec::new();
    let mut textures = Vec::new();
    for input in shader.inputs()? {
        let name = input.base_name().to_owned();
        let val = input.get_at::<vt::Value>(time)?;
        if let Some(vt::Value::AssetPath(ap)) = &val {
            if !ap.is_empty() {
                textures.push(UsdTextureRef {
                    asset_path: ap.asset_path().to_owned(),
                    resolved_path: ap.resolved_path().map(str::to_owned),
                });
            }
        }
        let produced = ctx.value_producing_attributes(input.clone(), shade::ProducerFilter::ShaderOutputsOnly)?;
        if let Some(src_attr) = produced.first() {
            if let Some(src_shader) = shade::Shader::get(stage, src_attr.path().prim_path())? {
                for src_in in src_shader.inputs()? {
                    if let Some(vt::Value::AssetPath(ap)) = src_in.get_at::<vt::Value>(time)? {
                        if !ap.is_empty() {
                            textures.push(UsdTextureRef {
                                asset_path: ap.asset_path().to_owned(),
                                resolved_path: ap.resolved_path().map(str::to_owned),
                            });
                        }
                    }
                }
            }
            inputs.push((name, format!("connect:{}", src_attr.path())));
        } else if let Some(v) = val {
            inputs.push((name, format!("{v:?}")));
        }
    }

    Ok(Some(UsdMaterialXData {
        render_context,
        shader_path: shader.path().as_str().to_owned(),
        node_def: shader_id.clone(),
        shader_id,
        inputs,
        textures,
    }))
}

fn convert_vec3_channel(ch: shade::Channel<gf::Vec3f>) -> UsdChannel<[f32; 3]> {
    match ch {
        shade::Channel::Unset => UsdChannel::Unset,
        shade::Channel::Value(v) => UsdChannel::Value([v.x, v.y, v.z]),
        shade::Channel::Texture(asset) => UsdChannel::Texture(UsdTextureRef {
            asset_path: asset.asset_path().to_owned(),
            resolved_path: asset.resolved_path().map(str::to_owned),
        }),
    }
}

fn convert_f32_channel(ch: shade::Channel<f32>) -> UsdChannel<f32> {
    match ch {
        shade::Channel::Unset => UsdChannel::Unset,
        shade::Channel::Value(v) => UsdChannel::Value(v),
        shade::Channel::Texture(asset) => UsdChannel::Texture(UsdTextureRef {
            asset_path: asset.asset_path().to_owned(),
            resolved_path: asset.resolved_path().map(str::to_owned),
        }),
    }
}

struct ExtractedSkelData {
    skeletons: Vec<UsdSkeletonData>,
    skinned_bindings: Vec<UsdSkinnedMeshBinding>,
    skel_tracks: Vec<UsdSkelAnimationTrackData>,
}

fn extract_skel_data(
    _stage: &openusd::usd::Stage,
    predicate: PrimPredicate,
    skel_roots: &[skel::Root],
    standalone_skels: &[skel::Skeleton],
    xform_cache: &mut geom::XformCache,
    extract_time_samples: bool,
) -> Result<ExtractedSkelData, OpenUsdError> {
    let mut cache = skel::Cache::new();
    let mut skeletons = Vec::new();
    let mut skel_tracks = Vec::new();
    let mut seen_skels = HashSet::new();
    let mut skinned_bindings = Vec::new();

    for root in skel_roots {
        cache.populate(root, predicate)?;
        for binding in cache.skel_bindings(root, predicate)? {
            let skel_prim = binding.skeleton();
            let skel_path = skel_prim.path().as_str().to_owned();
            if seen_skels.insert(skel_path.clone()) {
                if let Some((data, track)) =
                    inspect_skeleton(&mut cache, skel_prim, xform_cache, extract_time_samples)?
                {
                    skeletons.push(data);
                    if let Some(t) = track {
                        skel_tracks.push(t);
                    }
                }
            }
            for query in binding.skinning_targets() {
                skinned_bindings.push(extract_skinning_binding(
                    query,
                    Some(skel_path.clone()),
                    xform_cache.time(),
                )?);
            }
        }
    }

    for skel_prim in standalone_skels {
        let skel_path = skel_prim.path().as_str().to_owned();
        if seen_skels.insert(skel_path) {
            if let Some((data, track)) =
                inspect_skeleton(&mut cache, skel_prim, xform_cache, extract_time_samples)?
            {
                skeletons.push(data);
                if let Some(t) = track {
                    skel_tracks.push(t);
                }
            }
        }
    }

    Ok(ExtractedSkelData {
        skeletons,
        skinned_bindings,
        skel_tracks,
    })
}

fn inspect_skeleton(
    cache: &mut skel::Cache,
    skeleton: &skel::Skeleton,
    xform_cache: &mut geom::XformCache,
    extract_time_samples: bool,
) -> Result<Option<(UsdSkeletonData, Option<UsdSkelAnimationTrackData>)>, OpenUsdError> {
    let Some(query) = cache.skel_query(skeleton)? else {
        return Ok(None);
    };
    let bind_transforms_f64 = query
        .bind_transforms()
        .map(|mats| mats.iter().copied().map(mat4d_to_scene_rows_f64).collect())
        .unwrap_or_default();
    let rest_local_transforms_f64 = query
        .rest_local_transforms()
        .map(|mats| mats.iter().copied().map(mat4d_to_scene_rows_f64).collect())
        .unwrap_or_default();
    let world_joint_transforms_f64 = query
        .joint_world_transforms(xform_cache)?
        .map(|mats| mats.into_iter().map(mat4d_to_scene_rows_f64).collect())
        .unwrap_or_default();

    let track = if extract_time_samples {
        if let Some(anim) = query.anim_query() {
            let mut times = BTreeSet::new();
            for t in anim.joint_transform_time_samples()? {
                times.insert(t.to_bits());
            }
            for t in anim.blend_shape_weight_time_samples()? {
                times.insert(t.to_bits());
            }
            let mut samples = Vec::with_capacity(times.len());
            let mut anim_xform_cache = geom::XformCache::default();
            for bits in times {
                let t = f64::from_bits(bits);
                let tc = Some(TimeCode::new(t));
                anim_xform_cache.set_time(tc);
                let local_joint_transforms_f64 = query
                    .joint_local_transforms(tc)?
                    .map(|mats| mats.into_iter().map(mat4d_to_scene_rows_f64).collect())
                    .unwrap_or_default();
                let skel_joint_transforms_f64 = query
                    .joint_skel_transforms(tc)?
                    .map(|mats| mats.into_iter().map(mat4d_to_scene_rows_f64).collect())
                    .unwrap_or_default();
                let world_joint_transforms_f64 = query
                    .joint_world_transforms(&mut anim_xform_cache)?
                    .map(|mats| mats.into_iter().map(mat4d_to_scene_rows_f64).collect())
                    .unwrap_or_default();
                let skinning_transforms_f64 = query
                    .skinning_transforms(tc)?
                    .map(|mats| mats.into_iter().map(mat4d_to_scene_rows_f64).collect())
                    .unwrap_or_default();
                let blend_shape_weights = anim.blend_shape_weights(tc)?.unwrap_or_default();
                samples.push(UsdSkelTimeSampleData {
                    time_code: t,
                    local_joint_transforms_f64,
                    skel_joint_transforms_f64,
                    world_joint_transforms_f64,
                    skinning_transforms_f64,
                    blend_shape_weights,
                });
            }
            Some(UsdSkelAnimationTrackData {
                skeleton_path: skeleton.path().as_str().to_owned(),
                joint_order: query.joint_order().to_vec(),
                blend_shape_order: anim.blend_shape_order().to_vec(),
                time_samples: samples,
            })
        } else {
            None
        }
    } else {
        None
    };

    Ok(Some((
        UsdSkeletonData {
            path: skeleton.path().as_str().to_owned(),
            joints: query.joint_order().to_vec(),
            parent_indices: query.topology().parents().to_vec(),
            bind_transforms_f64,
            rest_local_transforms_f64,
            world_joint_transforms_f64,
        },
        track,
    )))
}

fn extract_skinning_binding(
    query: &skel::SkinningQuery,
    skeleton_path: Option<String>,
    time: Option<TimeCode>,
) -> Result<UsdSkinnedMeshBinding, OpenUsdError> {
    let (joint_indices, joint_weights) = query.joint_influences(time)?.unwrap_or_default();
    let geom_bind = query.geom_bind_transform(time)?;
    let skinning_method = query
        .skinning_method()?
        .map(|m| m.as_token().to_owned())
        .unwrap_or_else(|| "classicLinear".to_owned());
    let blend_shapes = query
        .blend_shape_order()
        .map(|s| s.to_vec())
        .unwrap_or_default();

    Ok(UsdSkinnedMeshBinding {
        mesh_path: query.prim().path().as_str().to_owned(),
        skeleton_path,
        is_rigidly_deformed: query.is_rigidly_deformed(),
        influences_per_component: query.influences_per_component(),
        joint_indices,
        joint_weights,
        geom_bind_transform_f64: mat4d_to_scene_rows_f64(geom_bind),
        skinning_method,
        joint_order: query.joint_order().map(|s| s.to_vec()),
        blend_shapes,
    })
}

#[derive(Default)]
struct TriangulateScratch {
    face_verts: Vec<(u32, u32)>,
    poly: Vec<(u32, u32, [f64; 2])>,
    rem: Vec<(u32, u32)>,
}

/// Triangulate polygon faces using fast quad/triangle paths and 2D projected ear-clipping.
fn triangulate_mesh_with_scratch(
    points: &[[f32; 3]],
    face_vertex_counts: &[i32],
    face_vertex_indices: &[i32],
    scratch: &mut TriangulateScratch,
) -> Result<(Vec<u32>, Vec<u32>), OpenUsdError> {
    let mut expected_sum = 0_i64;
    let mut approx_tris = 0_usize;
    for &c in face_vertex_counts {
        expected_sum += i64::from(c);
        if c >= 3 {
            approx_tris += (c - 2) as usize;
        }
    }
    if expected_sum != face_vertex_indices.len() as i64 {
        return Err(OpenUsdError::InvalidTopology(format!(
            "sum of faceVertexCounts ({expected_sum}) != faceVertexIndices len ({})",
            face_vertex_indices.len()
        )));
    }
    let num_points = points.len();
    for &idx in face_vertex_indices {
        if idx < 0 || (idx as usize) >= num_points {
            return Err(OpenUsdError::InvalidTopology(format!(
                "faceVertexIndex {idx} out of bounds for {num_points} points"
            )));
        }
    }

    let mut tri_indices = Vec::with_capacity(approx_tris * 3);
    let mut tri_corners = Vec::with_capacity(approx_tris * 3);

    let mut cursor = 0usize;
    for &count in face_vertex_counts {
        if count <= 0 {
            continue;
        }
        let n = count as usize;
        if n < 3 {
            cursor += n;
            continue;
        }
        if n == 3 {
            let c0 = cursor;
            tri_indices.extend_from_slice(&[
                face_vertex_indices[c0] as u32,
                face_vertex_indices[c0 + 1] as u32,
                face_vertex_indices[c0 + 2] as u32,
            ]);
            tri_corners.extend_from_slice(&[c0 as u32, (c0 + 1) as u32, (c0 + 2) as u32]);
            cursor += 3;
            continue;
        }
        if n == 4 {
            triangulate_quad(
                points,
                face_vertex_indices,
                cursor,
                &mut tri_indices,
                &mut tri_corners,
            );
            cursor += 4;
            continue;
        }

        scratch.face_verts.clear();
        scratch.face_verts.reserve(n);
        for k in 0..n {
            let corner = cursor + k;
            scratch
                .face_verts
                .push((face_vertex_indices[corner] as u32, corner as u32));
        }
        ear_clip_face(
            points,
            &scratch.face_verts,
            &mut tri_indices,
            &mut tri_corners,
            &mut scratch.poly,
            &mut scratch.rem,
        );
        cursor += n;
    }

    Ok((tri_indices, tri_corners))
}

#[inline]
fn project_2d(p: [f32; 3], nx: f64, ny: f64, nz: f64, ax: f64, ay: f64, az: f64) -> [f64; 2] {
    let (x, y, z) = (f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
    if ax >= ay && ax >= az {
        if nx >= 0.0 { [y, z] } else { [z, y] }
    } else if ay >= az {
        if ny >= 0.0 { [z, x] } else { [x, z] }
    } else if nz >= 0.0 {
        [x, y]
    } else {
        [y, x]
    }
}

/// Zero-allocation quad triangulation matching `ear_clip_face` parity and winding.
#[inline]
fn triangulate_quad(
    points: &[[f32; 3]],
    face_vertex_indices: &[i32],
    cursor: usize,
    tri_indices: &mut Vec<u32>,
    tri_corners: &mut Vec<u32>,
) {
    let v = [
        face_vertex_indices[cursor] as u32,
        face_vertex_indices[cursor + 1] as u32,
        face_vertex_indices[cursor + 2] as u32,
        face_vertex_indices[cursor + 3] as u32,
    ];
    let c = [
        cursor as u32,
        (cursor + 1) as u32,
        (cursor + 2) as u32,
        (cursor + 3) as u32,
    ];
    let pts = [
        points[v[0] as usize],
        points[v[1] as usize],
        points[v[2] as usize],
        points[v[3] as usize],
    ];
    let mut nx = 0.0_f64;
    let mut ny = 0.0_f64;
    let mut nz = 0.0_f64;
    for i in 0..4 {
        let a = pts[i];
        let b = pts[(i + 1) & 3];
        nx += f64::from(a[1] - b[1]) * f64::from(a[2] + b[2]);
        ny += f64::from(a[2] - b[2]) * f64::from(a[0] + b[0]);
        nz += f64::from(a[0] - b[0]) * f64::from(a[1] + b[1]);
    }
    let ax = nx.abs();
    let ay = ny.abs();
    let az = nz.abs();
    if ax < 1e-12 && ay < 1e-12 && az < 1e-12 {
        tri_indices.extend_from_slice(&[v[0], v[1], v[2], v[0], v[2], v[3]]);
        tri_corners.extend_from_slice(&[c[0], c[1], c[2], c[0], c[2], c[3]]);
        return;
    }

    let mut p = [
        project_2d(pts[0], nx, ny, nz, ax, ay, az),
        project_2d(pts[1], nx, ny, nz, ax, ay, az),
        project_2d(pts[2], nx, ny, nz, ax, ay, az),
        project_2d(pts[3], nx, ny, nz, ax, ay, az),
    ];
    let area2 = (p[0][0] * p[1][1] - p[1][0] * p[0][1])
        + (p[1][0] * p[2][1] - p[2][0] * p[1][1])
        + (p[2][0] * p[3][1] - p[3][0] * p[2][1])
        + (p[3][0] * p[0][1] - p[0][0] * p[3][1]);
    if area2 < 0.0 {
        p[0][0] = -p[0][0];
        p[1][0] = -p[1][0];
        p[2][0] = -p[2][0];
        p[3][0] = -p[3][0];
    }

    for i in 0..4 {
        let prev = (i + 3) & 3;
        let next = (i + 1) & 3;
        let opp = (i + 2) & 3;
        if orient2d(p[prev], p[i], p[next]) <= 1e-12 {
            continue;
        }
        if point_in_triangle_2d(p[opp], p[prev], p[i], p[next]) {
            continue;
        }
        let rem = match i {
            1 => [prev, next, opp],
            2 => [opp, prev, next],
            _ => [next, opp, prev],
        };
        tri_indices.extend_from_slice(&[
            v[prev], v[i], v[next], v[rem[0]], v[rem[1]], v[rem[2]],
        ]);
        tri_corners.extend_from_slice(&[
            c[prev], c[i], c[next], c[rem[0]], c[rem[1]], c[rem[2]],
        ]);
        return;
    }

    tri_indices.extend_from_slice(&[v[0], v[1], v[2], v[0], v[2], v[3]]);
    tri_corners.extend_from_slice(&[c[0], c[1], c[2], c[0], c[2], c[3]]);
}

fn ear_clip_face(
    points: &[[f32; 3]],
    face_verts: &[(u32, u32)],
    tri_indices: &mut Vec<u32>,
    tri_corners: &mut Vec<u32>,
    poly: &mut Vec<(u32, u32, [f64; 2])>,
    rem: &mut Vec<(u32, u32)>,
) {
    // Compute Newell polygon normal to pick the best 2D projection plane.
    let mut nx = 0.0_f64;
    let mut ny = 0.0_f64;
    let mut nz = 0.0_f64;
    let count = face_verts.len();
    for i in 0..count {
        let a = points[face_verts[i].0 as usize];
        let b = points[face_verts[(i + 1) % count].0 as usize];
        nx += f64::from(a[1] - b[1]) * f64::from(a[2] + b[2]);
        ny += f64::from(a[2] - b[2]) * f64::from(a[0] + b[0]);
        nz += f64::from(a[0] - b[0]) * f64::from(a[1] + b[1]);
    }
    let ax = nx.abs();
    let ay = ny.abs();
    let az = nz.abs();
    if ax < 1e-12 && ay < 1e-12 && az < 1e-12 {
        emit_fan(face_verts, tri_indices, tri_corners);
        return;
    }

    poly.clear();
    poly.reserve(count);
    for &(vi, ci) in face_verts {
        poly.push((vi, ci, project_2d(points[vi as usize], nx, ny, nz, ax, ay, az)));
    }

    // Ensure positive (CCW) signed area in 2D projection.
    let area2: f64 = (0..poly.len())
        .map(|i| {
            let p0 = poly[i].2;
            let p1 = poly[(i + 1) % poly.len()].2;
            p0[0] * p1[1] - p1[0] * p0[1]
        })
        .sum();
    if area2 < 0.0 {
        // Orientation flips only the 2D ear predicate, not the emitted winding.
        for item in poly.iter_mut() {
            item.2[0] = -item.2[0];
        }
    }

    while poly.len() > 3 {
        let m = poly.len();
        let mut clipped = false;
        for i in 0..m {
            let prev = (i + m - 1) % m;
            let next = (i + 1) % m;
            let a = poly[prev].2;
            let b = poly[i].2;
            let c = poly[next].2;
            if orient2d(a, b, c) <= 1e-12 {
                continue;
            }
            let contains_other = (0..m).any(|j| {
                j != prev && j != i && j != next && point_in_triangle_2d(poly[j].2, a, b, c)
            });
            if contains_other {
                continue;
            }
            tri_indices.extend_from_slice(&[poly[prev].0, poly[i].0, poly[next].0]);
            tri_corners.extend_from_slice(&[poly[prev].1, poly[i].1, poly[next].1]);
            poly.remove(i);
            clipped = true;
            break;
        }
        if !clipped {
            // Degenerate or self-intersecting polygon: finish remaining vertices with a fan.
            rem.clear();
            rem.extend(poly.iter().map(|&(v, c, _)| (v, c)));
            emit_fan(rem, tri_indices, tri_corners);
            return;
        }
    }
    if poly.len() == 3 {
        tri_indices.extend_from_slice(&[poly[0].0, poly[1].0, poly[2].0]);
        tri_corners.extend_from_slice(&[poly[0].1, poly[1].1, poly[2].1]);
    }
}

fn emit_fan(face_verts: &[(u32, u32)], tri_indices: &mut Vec<u32>, tri_corners: &mut Vec<u32>) {
    for i in 1..(face_verts.len() - 1) {
        tri_indices.extend_from_slice(&[face_verts[0].0, face_verts[i].0, face_verts[i + 1].0]);
        tri_corners.extend_from_slice(&[face_verts[0].1, face_verts[i].1, face_verts[i + 1].1]);
    }
}

#[inline]
fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
fn point_in_triangle_2d(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    orient2d(a, b, p) >= -1e-12 && orient2d(b, c, p) >= -1e-12 && orient2d(c, a, p) >= -1e-12
}

fn decode_vec3_array(val: Option<vt::Value>) -> Result<Vec<[f32; 3]>, OpenUsdError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    match val {
        vt::Value::Vec3fVec(v) => Ok(v.into_iter().map(|p| [p.x, p.y, p.z]).collect()),
        vt::Value::Vec3dVec(v) => Ok(v
            .into_iter()
            .map(|p| [p.x as f32, p.y as f32, p.z as f32])
            .collect()),
        vt::Value::Vec3hVec(v) => Ok(v
            .into_iter()
            .map(|p| [p.x.to_f32(), p.y.to_f32(), p.z.to_f32()])
            .collect()),
        other => Err(OpenUsdError::Schema(format!(
            "expected Vec3 array, found {:?}",
            vt::ValueKind::from(&other)
        ))),
    }
}

fn decode_vec2_array(val: Option<vt::Value>) -> Result<Vec<[f32; 2]>, OpenUsdError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    match val {
        vt::Value::Vec2fVec(v) => Ok(v.into_iter().map(|p| [p.x, p.y]).collect()),
        vt::Value::Vec2dVec(v) => Ok(v
            .into_iter()
            .map(|p| [p.x as f32, p.y as f32])
            .collect()),
        vt::Value::Vec2hVec(v) => Ok(v
            .into_iter()
            .map(|p| [p.x.to_f32(), p.y.to_f32()])
            .collect()),
        other => Err(OpenUsdError::Schema(format!(
            "expected Vec2 array, found {:?}",
            vt::ValueKind::from(&other)
        ))),
    }
}

/// Transpose OpenUSD's row-vector `gf::Mat4d` (`v_out = v_in * M`) into
/// Broadsword's column-vector `[row][col]` layout (`v_out = M * v_in`).
#[inline]
fn mat4d_to_scene_rows_f64(m: gf::Mat4d) -> [[f64; 4]; 4] {
    [
        [m[(0, 0)], m[(1, 0)], m[(2, 0)], m[(3, 0)]],
        [m[(0, 1)], m[(1, 1)], m[(2, 1)], m[(3, 1)]],
        [m[(0, 2)], m[(1, 2)], m[(2, 2)], m[(3, 2)]],
        [m[(0, 3)], m[(1, 3)], m[(2, 3)], m[(3, 3)]],
    ]
}

#[inline]
fn mat4d_to_scene_mat4(m: gf::Mat4d) -> Mat4 {
    let r = mat4d_to_scene_rows_f64(m);
    Mat4 {
        m: [
            [r[0][0] as f32, r[0][1] as f32, r[0][2] as f32, r[0][3] as f32],
            [r[1][0] as f32, r[1][1] as f32, r[1][2] as f32, r[1][3] as f32],
            [r[2][0] as f32, r[2][1] as f32, r[2][2] as f32, r[2][3] as f32],
            [r[3][0] as f32, r[3][1] as f32, r[3][2] as f32, r[3][3] as f32],
        ],
    }
}

/// Decompose a column-vector affine matrix `[row][col]` into TRS for `scene::Transform`.
fn decompose_local_transform(m: &[[f64; 4]; 4]) -> Transform {
    let translation = Vec3::new(m[0][3] as f32, m[1][3] as f32, m[2][3] as f32);
    let sx = (m[0][0] * m[0][0] + m[1][0] * m[1][0] + m[2][0] * m[2][0]).sqrt();
    let sy = (m[0][1] * m[0][1] + m[1][1] * m[1][1] + m[2][1] * m[2][1]).sqrt();
    let sz = (m[0][2] * m[0][2] + m[1][2] * m[1][2] + m[2][2] * m[2][2]).sqrt();
    let det = m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let sz = if det < 0.0 { -sz } else { sz };
    let safe_inv = |s: f64| if s.abs() > 1e-12 { 1.0 / s } else { 0.0 };
    let (ix, iy, iz) = (safe_inv(sx), safe_inv(sy), safe_inv(sz));
    let r = [
        [m[0][0] * ix, m[0][1] * iy, m[0][2] * iz],
        [m[1][0] * ix, m[1][1] * iy, m[1][2] * iz],
        [m[2][0] * ix, m[2][1] * iy, m[2][2] * iz],
    ];
    let rotation = rotation_matrix_to_quat(r);
    Transform {
        translation,
        rotation,
        scale: Vec3::new(sx as f32, sy as f32, sz as f32),
    }
}

fn rotation_matrix_to_quat(r: [[f64; 3]; 3]) -> Quat {
    let trace = r[0][0] + r[1][1] + r[2][2];
    let (x, y, z, w) = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        (
            (r[2][1] - r[1][2]) / s,
            (r[0][2] - r[2][0]) / s,
            (r[1][0] - r[0][1]) / s,
            0.25 * s,
        )
    } else if r[0][0] > r[1][1] && r[0][0] > r[2][2] {
        let s = (1.0 + r[0][0] - r[1][1] - r[2][2]).sqrt() * 2.0;
        (
            0.25 * s,
            (r[0][1] + r[1][0]) / s,
            (r[0][2] + r[2][0]) / s,
            (r[2][1] - r[1][2]) / s,
        )
    } else if r[1][1] > r[2][2] {
        let s = (1.0 + r[1][1] - r[0][0] - r[2][2]).sqrt() * 2.0;
        (
            (r[0][1] + r[1][0]) / s,
            0.25 * s,
            (r[1][2] + r[2][1]) / s,
            (r[0][2] - r[2][0]) / s,
        )
    } else {
        let s = (1.0 + r[2][2] - r[0][0] - r[1][1]).sqrt() * 2.0;
        (
            (r[0][2] + r[2][0]) / s,
            (r[1][2] + r[2][1]) / s,
            0.25 * s,
            (r[1][0] - r[0][1]) / s,
        )
    };
    Quat::new(x as f32, y as f32, z as f32, w as f32).unwrap_or(Quat::IDENTITY)
}
