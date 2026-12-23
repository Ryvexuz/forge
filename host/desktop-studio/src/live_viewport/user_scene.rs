//! Convert the project mesh, hero or model shown in Preview into a path tracer scene.
//!
//! Every Preview mesh is a [`ClusterDag`], so its leaf clusters are the source here:
//! they hold each source triangle once, with positions rounded to 1/65535 of the
//! cluster size. Vertex colors become one palette texel per face, which keeps one
//! editable material per object however many colors the mesh has.

use std::collections::HashMap;

use adaptive_geom::{ClusterDag, DagScene};
use editor_shell::viewport_state::{InteractiveObjectTransform, OrbitCameraState};
use gpu::rt_types::{
    GpuAddressMode, GpuRtMaterial, GpuRtTriangle, GpuTextureDesc, GpuTextureFilter,
    GpuTextureFormat, RtScene,
};

use super::{LiveSceneObject, SceneState, build_live_object, xform_point};

/// Most triangles a project scene may have, counting every instance. Background
/// renders of the Preview mesh stop at the same count.
pub const MAX_USER_TRIANGLES: usize = 500_000;

/// Object ids of project geometry start here, clear of the showcase ids.
pub const USER_OBJECT_ID_BASE: u64 = 100;

const PALETTE_WIDTH: usize = 1024;

/// Project geometry ready for the live path tracer.
#[derive(Debug, Clone)]
pub struct UserScene {
    pub label: String,
    pub objects: Vec<LiveSceneObject>,
    pub triangle_count: usize,
    /// World-space bounds of every object.
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    materials: Vec<GpuRtMaterial>,
    palette: Vec<[f32; 4]>,
}

/// One face with its average vertex color and its palette index.
struct Face {
    p: [[f32; 3]; 3],
    n: [[f32; 3]; 3],
    texel: usize,
}

#[derive(Default)]
struct Palette {
    texels: Vec<[f32; 4]>,
    index: HashMap<[u32; 3], usize>,
}

impl Palette {
    fn texel(&mut self, color: [f32; 3]) -> usize {
        *self
            .index
            .entry(color.map(f32::to_bits))
            .or_insert_with(|| {
                self.texels.push([color[0], color[1], color[2], 1.0]);
                self.texels.len() - 1
            })
    }
}

impl UserScene {
    /// Converts one mesh. Fails before allocating when it has more than `max_triangles`.
    pub fn from_dag(label: &str, dag: &ClusterDag, max_triangles: usize) -> Result<Self, String> {
        check_size(leaf_triangles(dag), max_triangles)?;
        let mut palette = Palette::default();
        let mut faces = leaf_faces(dag, &mut palette)?;
        // The gizmo sits at the object's origin and rotates about it, so put that at the
        // mesh center instead of wherever the file's origin is.
        let mut transform = object_transform(0, label);
        transform.translation = recenter(&mut faces);
        Self::assemble(label, vec![(transform, [1.0; 3], 0)], &[faces], palette)
    }

    /// Converts an instanced scene, one selectable object per instance.
    pub fn from_instances(
        label: &str,
        scene: &DagScene,
        max_triangles: usize,
    ) -> Result<Self, String> {
        let mut total = 0usize;
        for inst in &scene.instances {
            let slot = scene
                .meshes
                .get(inst.mesh_id)
                .ok_or_else(|| format!("Cannot path trace: no mesh {}", inst.mesh_id))?;
            total = total.saturating_add(leaf_triangles(&slot.dag));
        }
        check_size(total, max_triangles)?;

        let mut palette = Palette::default();
        let meshes = scene
            .meshes
            .iter()
            .enumerate()
            .map(|(id, slot)| {
                // A mesh without instances is not visible and was not counted above.
                if scene.instances.iter().any(|inst| inst.mesh_id == id) {
                    leaf_faces(&slot.dag, &mut palette)
                } else {
                    Ok(Vec::new())
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let placed = scene
            .instances
            .iter()
            .enumerate()
            .filter(|(_, inst)| !meshes[inst.mesh_id].is_empty())
            .map(|(i, inst)| {
                let m = &inst.model_matrix;
                let mut transform = object_transform(i, &scene.meshes[inst.mesh_id].name);
                transform.translation = [m[3][0], m[3][1], m[3][2]];
                transform.rotation_euler[1] = m[2][0].atan2(m[0][0]);
                transform.scale = [inst.uniform_scale; 3];
                (transform, inst.color_tint, inst.mesh_id)
            })
            .collect();
        Self::assemble(label, placed, &meshes, palette)
    }

    fn assemble(
        label: &str,
        placed: Vec<(InteractiveObjectTransform, [f32; 3], usize)>,
        meshes: &[Vec<Face>],
        palette: Palette,
    ) -> Result<Self, String> {
        let (width, height) = palette_size(palette.texels.len());
        let mut scene = Self {
            label: label.to_string(),
            objects: Vec::with_capacity(placed.len()),
            triangle_count: 0,
            bounds_min: [f32::INFINITY; 3],
            bounds_max: [f32::NEG_INFINITY; 3],
            materials: Vec::with_capacity(placed.len()),
            palette: palette.texels,
        };
        for (index, (mut transform, tint, mesh)) in placed.into_iter().enumerate() {
            let material_id = index as u32;
            transform.material_id = material_id;
            let mut local = RtScene::new();
            for face in &meshes[mesh] {
                let uv = [
                    ((face.texel % width) as f32 + 0.5) / width as f32,
                    ((face.texel / width) as f32 + 0.5) / height as f32,
                ];
                let ([a, b, c], [na, nb, nc]) = (face.p, face.n);
                local.add_triangle_with_uvs(a, b, c, na, nb, nc, uv, uv, uv, material_id);
            }
            let matrix = transform.to_row_major_3x4();
            for tri in &local.triangles {
                for p in triangle_corners(tri) {
                    let p = xform_point(matrix, p);
                    if !p.iter().all(|v| v.is_finite()) {
                        return Err("Cannot path trace: the mesh has invalid positions".into());
                    }
                    for (k, &v) in p.iter().enumerate() {
                        scene.bounds_min[k] = scene.bounds_min[k].min(v);
                        scene.bounds_max[k] = scene.bounds_max[k].max(v);
                    }
                }
            }
            scene.triangle_count += local.triangles.len();
            let mut object = build_live_object(
                transform.object_id,
                &transform.name,
                index as u32,
                material_id,
                transform.translation,
                local.triangles,
            );
            object.transform = transform;
            scene.objects.push(object);
            // Metallic/roughness rather than diffuse, so inspector edits are visible.
            scene
                .materials
                .push(GpuRtMaterial::metallic_roughness(tint, 0.0, 0.7));
        }
        Ok(scene)
    }

    /// Center and radius of the world bounds.
    #[must_use]
    pub fn focus(&self) -> ([f32; 3], f32) {
        let (min, max) = (self.bounds_min, self.bounds_max);
        let center = std::array::from_fn(|k| min[k] * 0.5 + max[k] * 0.5);
        let half: [f32; 3] = std::array::from_fn(|k| max[k] * 0.5 - min[k] * 0.5);
        let radius = half.iter().fold(0.0_f32, |r, h| r.hypot(*h));
        (center, radius.max(0.05))
    }

    /// Builds the engine's scene. World triangles are added when it is uploaded.
    pub(super) fn into_state(self) -> Result<SceneState, String> {
        let mut rt_scene = RtScene::new();
        let (width, height) = palette_size(self.palette.len());
        let mut texels = self.palette;
        texels.resize(width * height, [0.0, 0.0, 0.0, 1.0]);
        let palette_id = rt_scene
            .add_texture_rgba32f(
                GpuTextureDesc {
                    width: width as u32,
                    height: height as u32,
                    format: GpuTextureFormat::Rgba32Float,
                    filter: GpuTextureFilter::Nearest,
                    address_u: GpuAddressMode::Clamp,
                    address_v: GpuAddressMode::Clamp,
                    generate_mipmaps: false,
                },
                &texels,
            )
            .map_err(|e| format!("project color palette failed: {e}"))?;
        for material in self.materials {
            rt_scene.add_material(material.with_albedo_tex(palette_id));
        }
        Ok(SceneState {
            base_emissions: rt_scene.materials.iter().map(|m| m.emission).collect(),
            material_names: self
                .objects
                .iter()
                .map(|o| format!("{} surface", o.transform.name))
                .collect(),
            rt_scene,
            scene_objects: self.objects,
            albedo_tex_id: palette_id,
        })
    }
}

/// Points `camera` at the scene from the current angle, with the whole scene in view.
pub(crate) fn frame_camera(camera: &mut OrbitCameraState, (center, radius): ([f32; 3], f32)) {
    camera.target = center;
    camera.target_goal = center;
    camera.distance = radius * 2.8;
    camera.distance_goal = camera.distance;
    camera.focus_distance = camera.distance;
}

/// Reset View restores the showcase position. Frames the project scene again if that
/// happened, whatever the angle, and returns whether the camera moved.
pub(crate) fn reframe_after_reset(camera: &mut OrbitCameraState, focus: ([f32; 3], f32)) -> bool {
    let reset = OrbitCameraState::default();
    if camera.target != reset.target || camera.distance != reset.distance {
        return false;
    }
    frame_camera(camera, focus);
    camera.target != reset.target || camera.distance != reset.distance
}

pub(super) fn triangle_corners(tri: &GpuRtTriangle) -> [[f32; 3]; 3] {
    [
        tri.p0,
        super::add3(tri.p0, tri.e1),
        super::add3(tri.p0, tri.e2),
    ]
}

fn object_transform(index: usize, name: &str) -> InteractiveObjectTransform {
    InteractiveObjectTransform::new(USER_OBJECT_ID_BASE + index as u64, name, 0)
}

fn palette_size(texels: usize) -> (usize, usize) {
    let width = texels.clamp(1, PALETTE_WIDTH);
    (width, texels.div_ceil(width).max(1))
}

fn check_size(triangles: usize, max_triangles: usize) -> Result<(), String> {
    if triangles == 0 {
        return Err("Nothing to path trace: the mesh is empty".into());
    }
    if triangles > max_triangles {
        // The status line shows about 44 characters, so the counts come first.
        return Err(format!(
            "Too large to path trace: {triangles} triangles, limit {max_triangles}. \
             Simplify the mesh or use Preview."
        ));
    }
    Ok(())
}

/// Moves `faces` so their bounds are centered on the origin and returns the old center.
fn recenter(faces: &mut [Face]) -> [f32; 3] {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in faces.iter().flat_map(|f| &f.p) {
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
    let center: [f32; 3] = std::array::from_fn(|k| min[k] * 0.5 + max[k] * 0.5);
    for p in faces.iter_mut().flat_map(|f| &mut f.p) {
        for k in 0..3 {
            p[k] -= center[k];
        }
    }
    center
}

fn leaf_triangles(dag: &ClusterDag) -> usize {
    leaves(dag).map(|c| c.tris.len()).sum()
}

fn leaves(dag: &ClusterDag) -> impl Iterator<Item = &adaptive_geom::Cluster> {
    dag.levels
        .first()
        .into_iter()
        .flat_map(|level| &level.cluster_ids)
        .filter_map(|&id| dag.clusters.get(id))
}

fn leaf_faces(dag: &ClusterDag, palette: &mut Palette) -> Result<Vec<Face>, String> {
    let mut faces = Vec::with_capacity(leaf_triangles(dag));
    for cluster in leaves(dag) {
        for tri in &cluster.tris {
            let v = tri.map(usize::from);
            let color: [f32; 3] = std::array::from_fn(|k| {
                let sum: f32 = v.iter().map(|&i| cluster.colors[i][k]).sum();
                (sum / 3.0).clamp(0.0, 1.0)
            });
            if color.iter().any(|c| c.is_nan()) {
                return Err("Cannot path trace: the mesh has invalid colors".into());
            }
            faces.push(Face {
                p: v.map(|i| cluster.decode_vertex_pos(i)),
                n: v.map(|i| cluster.decode_vertex_normal(i)),
                texel: palette.texel(color),
            });
        }
    }
    Ok(faces)
}
