//! Shared GPU Compute Path-Tracer & OCIO 3D-LUT Display Pipeline (`wgpu` WGSL),
//! paired with a deterministic CPU reference path-tracer for Vulkan & DX12 WARP parity.

use std::num::NonZeroU64;
use std::time::Instant;

use bytemuck::{Pod, Zeroable, cast_slice};
use wgpu::util::DeviceExt;

use crate::{BackendKind, GpuError, WGPU_INIT_LOCK, backend_from_wgpu};

/// Embedded WGSL compute path-tracing shader source.
pub const COMPUTE_RT_WGSL: &str = include_str!("../shaders/compute_rt.wgsl");

const INVALID_ID: u32 = 0xFFFF_FFFF;
const EPS_HIT: f32 = 1e-4;
const T_MAX_INF: f32 = 1e20;
const INV_PI: f32 = std::f32::consts::FRAC_1_PI;
const PI: f32 = std::f32::consts::PI;

pub const MAT_DIFFUSE: u32 = 0;
pub const MAT_METALLIC_ROUGHNESS: u32 = 1;
pub const MAT_DIELECTRIC: u32 = 2;
pub const MAT_EMISSIVE: u32 = 3;

/// Flat depth-first preorder BVH2 node (32 bytes, 16-byte aligned).
///
/// When `tri_count > 0`, this is a leaf node (`first_tri = right_or_first`, `tri_count`).
/// When `tri_count == 0`, this is an internal node (`left = node_idx + 1`, `right = right_or_first`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuBvhNode {
    pub aabb_min: [f32; 3],
    pub right_or_first: u32,
    pub aabb_max: [f32; 3],
    pub tri_count: u32,
}

/// Compact GPU path-tracing triangle (96 bytes, precomputed edges + vertex normals).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuRtTriangle {
    pub p0: [f32; 3],
    pub material_id: u32,
    pub e1: [f32; 3],
    pub light_id: u32,
    pub e2: [f32; 3],
    pub _pad0: u32,
    pub n0: [f32; 3],
    pub _pad1: u32,
    pub n1: [f32; 3],
    pub _pad2: u32,
    pub n2: [f32; 3],
    pub _pad3: u32,
}

/// Physically-based material descriptor (48 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuRtMaterial {
    pub base_color: [f32; 3],
    pub material_type: u32,
    pub emission: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub ior: f32,
    pub _pad0: f32,
    pub _pad1: f32,
}

impl GpuRtMaterial {
    #[must_use]
    pub const fn diffuse(base_color: [f32; 3]) -> Self {
        Self {
            base_color,
            material_type: MAT_DIFFUSE,
            emission: [0.0; 3],
            roughness: 1.0,
            metallic: 0.0,
            ior: 1.5,
            _pad0: 0.0,
            _pad1: 0.0,
        }
    }

    #[must_use]
    pub const fn metallic_roughness(base_color: [f32; 3], metallic: f32, roughness: f32) -> Self {
        Self {
            base_color,
            material_type: MAT_METALLIC_ROUGHNESS,
            emission: [0.0; 3],
            roughness,
            metallic,
            ior: 1.5,
            _pad0: 0.0,
            _pad1: 0.0,
        }
    }

    #[must_use]
    pub const fn dielectric(tint: [f32; 3], ior: f32) -> Self {
        Self {
            base_color: tint,
            material_type: MAT_DIELECTRIC,
            emission: [0.0; 3],
            roughness: 0.02,
            metallic: 0.0,
            ior,
            _pad0: 0.0,
            _pad1: 0.0,
        }
    }

    #[must_use]
    pub const fn emissive(emission: [f32; 3]) -> Self {
        Self {
            base_color: [0.0; 3],
            material_type: MAT_EMISSIVE,
            emission,
            roughness: 1.0,
            metallic: 0.0,
            ior: 1.5,
            _pad0: 0.0,
            _pad1: 0.0,
        }
    }
}

/// Triangular area light descriptor for Next Event Estimation + MIS (64 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct GpuRtAreaLight {
    pub p0: [f32; 3],
    pub area: f32,
    pub e1: [f32; 3],
    pub tri_index: u32,
    pub e2: [f32; 3],
    pub _pad0: u32,
    pub emission: [f32; 3],
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct RtUniforms {
    cam_origin: [f32; 4],
    cam_forward: [f32; 4],
    cam_right: [f32; 4],
    cam_up: [f32; 4],
    env_zenith: [f32; 4],
    env_horizon: [f32; 4],
    env_sun_dir: [f32; 4],
    env_sun_radiance: [f32; 4],
    img_params: [u32; 4],
    rng_params: [u32; 4],
    scene_counts: [u32; 4],
    lut_params: [u32; 4],
    lut_shaper: [f32; 4],
    lut_domain_min: [f32; 4],
    lut_domain_max: [f32; 4],
}

/// Domain mapping for [`GpuLut3D`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RtLutDomain {
    Linear { min: [f32; 3], max: [f32; 3] },
    Log2Shaper { epsilon: f32, max_linear: f32 },
}

/// Optional 3D LUT buffer (`RGBA32F`, `size^3`) uploaded for GPU display transform output.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuLut3D {
    pub size: u32,
    pub domain: RtLutDomain,
    pub is_display_srgb: bool,
    pub entries: Vec<[f32; 4]>,
}

impl GpuLut3D {
    pub fn new(
        size: u32,
        domain: RtLutDomain,
        is_display_srgb: bool,
        entries: Vec<[f32; 4]>,
    ) -> Result<Self, GpuError> {
        if !(2..=129).contains(&size) {
            return Err(GpuError::InvalidInput(format!(
                "GpuLut3D size {size} outside 2..=129"
            )));
        }
        let expected = (size as usize) * (size as usize) * (size as usize);
        if entries.len() != expected {
            return Err(GpuError::InvalidInput(format!(
                "GpuLut3D expected {expected} entries for size {size}, got {}",
                entries.len()
            )));
        }
        match domain {
            RtLutDomain::Linear { min, max } => {
                for c in 0..3 {
                    if !min[c].is_finite() || !max[c].is_finite() || max[c] <= min[c] {
                        return Err(GpuError::InvalidInput(
                            "GpuLut3D Linear domain min/max invalid".to_owned(),
                        ));
                    }
                }
            }
            RtLutDomain::Log2Shaper {
                epsilon,
                max_linear,
            } => {
                if !epsilon.is_finite()
                    || !max_linear.is_finite()
                    || epsilon <= 0.0
                    || max_linear <= 0.0
                {
                    return Err(GpuError::InvalidInput(
                        "GpuLut3D Log2Shaper domain invalid".to_owned(),
                    ));
                }
            }
        }
        Ok(Self {
            size,
            domain,
            is_display_srgb,
            entries,
        })
    }

    #[must_use]
    pub fn sample_trilinear(&self, rgb: [f32; 3]) -> [f32; 3] {
        let u = match self.domain {
            RtLutDomain::Linear { min, max } => [
                ((rgb[0] - min[0]) / (max[0] - min[0]).max(1e-6)).clamp(0.0, 1.0),
                ((rgb[1] - min[1]) / (max[1] - min[1]).max(1e-6)).clamp(0.0, 1.0),
                ((rgb[2] - min[2]) / (max[2] - min[2]).max(1e-6)).clamp(0.0, 1.0),
            ],
            RtLutDomain::Log2Shaper {
                epsilon,
                max_linear,
            } => {
                let eps = epsilon.max(1e-6);
                let max_lin = max_linear.max(1e-3);
                let log_eps = eps.log2();
                let inv_span = 1.0 / ((max_lin + eps).log2() - log_eps).max(1e-6);
                [
                    (((rgb[0].max(0.0) + eps).log2() - log_eps) * inv_span).clamp(0.0, 1.0),
                    (((rgb[1].max(0.0) + eps).log2() - log_eps) * inv_span).clamp(0.0, 1.0),
                    (((rgb[2].max(0.0) + eps).log2() - log_eps) * inv_span).clamp(0.0, 1.0),
                ]
            }
        };
        let n = self.size as usize;
        let scale = (n - 1) as f32;
        let cx = u[0] * scale;
        let cy = u[1] * scale;
        let cz = u[2] * scale;
        let x0 = (cx.floor() as usize).min(n - 2);
        let y0 = (cy.floor() as usize).min(n - 2);
        let z0 = (cz.floor() as usize).min(n - 2);
        let fx = cx - (x0 as f32);
        let fy = cy - (y0 as f32);
        let fz = cz - (z0 as f32);
        let at = |x: usize, y: usize, z: usize| self.entries[(z * n + y) * n + x];
        let mut out = [0.0_f32; 3];
        for (ch, out_ch) in out.iter_mut().enumerate() {
            let c00 = at(x0, y0, z0)[ch] + (at(x0 + 1, y0, z0)[ch] - at(x0, y0, z0)[ch]) * fx;
            let c10 =
                at(x0, y0 + 1, z0)[ch] + (at(x0 + 1, y0 + 1, z0)[ch] - at(x0, y0 + 1, z0)[ch]) * fx;
            let c01 =
                at(x0, y0, z0 + 1)[ch] + (at(x0 + 1, y0, z0 + 1)[ch] - at(x0, y0, z0 + 1)[ch]) * fx;
            let c11 = at(x0, y0 + 1, z0 + 1)[ch]
                + (at(x0 + 1, y0 + 1, z0 + 1)[ch] - at(x0, y0 + 1, z0 + 1)[ch]) * fx;
            let c0 = c00 + (c10 - c00) * fy;
            let c1 = c01 + (c11 - c01) * fy;
            *out_ch = c0 + (c1 - c0) * fz;
        }
        out
    }
}

/// Display tone-mapping / color transform mode for path-tracer `RGBA8` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RtToneMapMode {
    RawSrgb = 0,
    #[default]
    AcesFilmic = 1,
    Lut3D = 2,
}

/// Thin-lens perspective camera descriptor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtCamera {
    pub origin: [f32; 3],
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub fov_y_rad: f32,
    pub aperture_radius: f32,
    pub focus_distance: f32,
}

impl RtCamera {
    #[must_use]
    pub fn look_at(
        origin: [f32; 3],
        target: [f32; 3],
        world_up: [f32; 3],
        fov_y_rad: f32,
        aperture_radius: f32,
        focus_distance: f32,
    ) -> Self {
        let forward = normalize3(sub3(target, origin));
        let right = normalize3(cross3(forward, world_up));
        let up = normalize3(cross3(right, forward));
        Self {
            origin,
            forward,
            right,
            up,
            fov_y_rad,
            aperture_radius: aperture_radius.max(0.0),
            focus_distance: focus_distance.max(0.01),
        }
    }
}

/// Analytic gradient sky dome & optional directional sun cone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtEnvironment {
    pub enabled: bool,
    pub zenith: [f32; 3],
    pub horizon: [f32; 3],
    pub sun_enabled: bool,
    pub sun_dir: [f32; 3],
    pub sun_half_angle_rad: f32,
    pub sun_radiance: [f32; 3],
}

impl Default for RtEnvironment {
    fn default() -> Self {
        Self {
            enabled: false,
            zenith: [0.25, 0.45, 0.85],
            horizon: [0.65, 0.72, 0.82],
            sun_enabled: false,
            sun_dir: normalize3([0.4, 0.85, 0.35]),
            sun_half_angle_rad: 2.5_f32.to_radians(),
            sun_radiance: [12.0, 11.2, 9.8],
        }
    }
}

/// Parameters controlling a path-tracing dispatch (single-shot or progressive).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtRenderParams {
    pub width: u32,
    pub height: u32,
    pub samples_per_dispatch: u32,
    pub sample_offset: u32,
    pub max_bounces: u32,
    pub base_seed: u32,
    pub reset_accum: bool,
    pub exposure_scale: f32,
    pub tone_map: RtToneMapMode,
    pub readback_hdr: bool,
}

impl Default for RtRenderParams {
    fn default() -> Self {
        Self {
            width: 256,
            height: 256,
            samples_per_dispatch: 8,
            sample_offset: 0,
            max_bounces: 5,
            base_seed: 1337,
            reset_accum: true,
            exposure_scale: 1.0,
            tone_map: RtToneMapMode::AcesFilmic,
            readback_hdr: true,
        }
    }
}

/// Output framebuffer(s) and exact ray-throughput metrics from a path-trace pass.
#[derive(Debug, Clone, PartialEq)]
pub struct RtRenderOutput {
    pub width: u32,
    pub height: u32,
    pub total_samples: u32,
    pub total_rays: u64,
    pub wall_ms: f64,
    pub mrays_per_sec: f64,
    pub display_rgba8: Vec<u8>,
    pub hdr_rgba32f: Option<Vec<[f32; 4]>>,
}

/// Triangle-mesh + material + BVH2 path-tracing scene builder.
#[derive(Debug, Clone)]
pub struct RtScene {
    pub materials: Vec<GpuRtMaterial>,
    pub triangles: Vec<GpuRtTriangle>,
    pub bvh_nodes: Vec<GpuBvhNode>,
    pub lights: Vec<GpuRtAreaLight>,
    bvh_dirty: bool,
}

impl Default for RtScene {
    fn default() -> Self {
        Self::new()
    }
}

impl RtScene {
    #[must_use]
    pub fn new() -> Self {
        Self {
            materials: Vec::new(),
            triangles: Vec::new(),
            bvh_nodes: Vec::new(),
            lights: Vec::new(),
            bvh_dirty: true,
        }
    }

    pub fn add_material(&mut self, mat: GpuRtMaterial) -> u32 {
        let id = self.materials.len() as u32;
        self.materials.push(mat);
        self.bvh_dirty = true;
        id
    }

    pub fn add_triangle(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        material_id: u32,
    ) -> u32 {
        let e1 = sub3(p1, p0);
        let e2 = sub3(p2, p0);
        let n = normalize3(cross3(e1, e2));
        self.add_triangle_with_normals(p0, p1, p2, n, n, n, material_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_triangle_with_normals(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        n0: [f32; 3],
        n1: [f32; 3],
        n2: [f32; 3],
        material_id: u32,
    ) -> u32 {
        let idx = self.triangles.len() as u32;
        self.triangles.push(GpuRtTriangle {
            p0,
            material_id,
            e1: sub3(p1, p0),
            light_id: INVALID_ID,
            e2: sub3(p2, p0),
            _pad0: 0,
            n0: normalize3(n0),
            _pad1: 0,
            n1: normalize3(n1),
            _pad2: 0,
            n2: normalize3(n2),
            _pad3: 0,
        });
        self.bvh_dirty = true;
        idx
    }

    /// Adds a quad `(p0, p1, p2, p3)` in counter-clockwise winding as 2 triangles.
    pub fn add_quad(
        &mut self,
        p0: [f32; 3],
        p1: [f32; 3],
        p2: [f32; 3],
        p3: [f32; 3],
        material_id: u32,
    ) {
        self.add_triangle(p0, p1, p2, material_id);
        self.add_triangle(p0, p2, p3, material_id);
    }

    /// Adds an axis-aligned box `[min, max]` (12 outward-facing triangles).
    pub fn add_box(&mut self, min: [f32; 3], max: [f32; 3], material_id: u32) {
        let [x0, y0, z0] = min;
        let [x1, y1, z1] = max;
        // +Z front
        self.add_quad([x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1], material_id);
        // -Z back
        self.add_quad([x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0], material_id);
        // +X right
        self.add_quad([x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1], material_id);
        // -X left
        self.add_quad([x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0], material_id);
        // +Y top
        self.add_quad([x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0], material_id);
        // -Y bottom
        self.add_quad([x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1], material_id);
    }

    /// Adds a smooth UV sphere with analytic vertex normals.
    pub fn add_uv_sphere(
        &mut self,
        center: [f32; 3],
        radius: f32,
        stacks: u32,
        slices: u32,
        material_id: u32,
    ) {
        let stacks = stacks.max(4);
        let slices = slices.max(6);
        let vert = |i: u32, j: u32| -> ([f32; 3], [f32; 3]) {
            let v = (i as f32) / (stacks as f32);
            let u = (j as f32) / (slices as f32);
            let phi = v * PI;
            let theta = u * 2.0 * PI;
            let n = [
                phi.sin() * theta.cos(),
                phi.cos(),
                phi.sin() * theta.sin(),
            ];
            let p = [
                center[0] + n[0] * radius,
                center[1] + n[1] * radius,
                center[2] + n[2] * radius,
            ];
            (p, n)
        };

        for i in 0..stacks {
            for j in 0..slices {
                let (p00, n00) = vert(i, j);
                let (p10, n10) = vert(i + 1, j);
                let (p11, n11) = vert(i + 1, j + 1);
                let (p01, n01) = vert(i, j + 1);
                if i > 0 {
                    self.add_triangle_with_normals(p00, p10, p01, n00, n10, n01, material_id);
                }
                if i + 1 < stacks {
                    self.add_triangle_with_normals(p10, p11, p01, n10, n11, n01, material_id);
                }
            }
        }
    }

    /// Builds a flat depth-first binned-SAH BVH2 and extracts area lights for emissive triangles.
    pub fn build_bvh(&mut self) -> Result<(), GpuError> {
        if self.materials.is_empty() || self.triangles.is_empty() {
            return Err(GpuError::InvalidInput(
                "RtScene requires at least 1 material and 1 triangle".to_owned(),
            ));
        }
        for (idx, tri) in self.triangles.iter().enumerate() {
            if (tri.material_id as usize) >= self.materials.len() {
                return Err(GpuError::InvalidInput(format!(
                    "triangle {idx} references out-of-bounds material_id {}",
                    tri.material_id
                )));
            }
        }

        let n_tris = self.triangles.len();
        let mut tri_info: Vec<BvhBuildTri> = self
            .triangles
            .iter()
            .copied()
            .map(|tri| {
                let p1 = add3(tri.p0, tri.e1);
                let p2 = add3(tri.p0, tri.e2);
                let bmin = min3(tri.p0, min3(p1, p2));
                let bmax = max3(tri.p0, max3(p1, p2));
                let centroid = mul3_s(add3(bmin, bmax), 0.5);
                BvhBuildTri {
                    tri,
                    bmin,
                    bmax,
                    centroid,
                }
            })
            .collect();

        let mut nodes = Vec::with_capacity(n_tris * 2);
        build_bvh_recursive(&mut tri_info, 0, n_tris, &mut nodes);

        self.triangles.clear();
        self.lights.clear();
        for (i, item) in tri_info.into_iter().enumerate() {
            let mut tri = item.tri;
            let mat = self.materials[tri.material_id as usize];
            if mat.material_type == MAT_EMISSIVE {
                let area = 0.5 * len3(cross3(tri.e1, tri.e2));
                if area > 1e-8 {
                    let lid = self.lights.len() as u32;
                    tri.light_id = lid;
                    self.lights.push(GpuRtAreaLight {
                        p0: tri.p0,
                        area,
                        e1: tri.e1,
                        tri_index: i as u32,
                        e2: tri.e2,
                        _pad0: 0,
                        emission: mat.emission,
                        _pad1: 0,
                    });
                } else {
                    tri.light_id = INVALID_ID;
                }
            } else {
                tri.light_id = INVALID_ID;
            }
            self.triangles.push(tri);
        }

        self.bvh_nodes = nodes;
        self.bvh_dirty = false;
        Ok(())
    }

    pub fn ensure_bvh_built(&mut self) -> Result<(), GpuError> {
        if self.bvh_dirty || self.bvh_nodes.is_empty() {
            self.build_bvh()?;
        }
        Ok(())
    }
}

struct BvhBuildTri {
    tri: GpuRtTriangle,
    bmin: [f32; 3],
    bmax: [f32; 3],
    centroid: [f32; 3],
}

fn build_bvh_recursive(
    items: &mut [BvhBuildTri],
    global_offset: usize,
    count: usize,
    nodes: &mut Vec<GpuBvhNode>,
) {
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    let mut cmin = [f32::INFINITY; 3];
    let mut cmax = [f32::NEG_INFINITY; 3];
    for item in &items[..count] {
        bmin = min3(bmin, item.bmin);
        bmax = max3(bmax, item.bmax);
        cmin = min3(cmin, item.centroid);
        cmax = max3(cmax, item.centroid);
    }

    // Pad slightly to avoid zero-thickness AABBs on axis-aligned quads.
    let pad = [1e-4_f32; 3];
    bmin = sub3(bmin, pad);
    bmax = add3(bmax, pad);

    let node_idx = nodes.len();
    if count <= 4 {
        nodes.push(GpuBvhNode {
            aabb_min: bmin,
            right_or_first: global_offset as u32,
            aabb_max: bmax,
            tri_count: count as u32,
        });
        return;
    }

    let extent = sub3(cmax, cmin);
    let mut axis = 0_usize;
    if extent[1] > extent[axis] {
        axis = 1;
    }
    if extent[2] > extent[axis] {
        axis = 2;
    }

    let mut split_idx = count / 2;
    if extent[axis] > 1e-6 {
        const BINS: usize = 8;
        let mut bin_counts = [0_usize; BINS];
        let mut bin_min = [[f32::INFINITY; 3]; BINS];
        let mut bin_max = [[f32::NEG_INFINITY; 3]; BINS];
        let scale = (BINS as f32) / extent[axis];
        for item in &items[..count] {
            let b = (((item.centroid[axis] - cmin[axis]) * scale) as usize).min(BINS - 1);
            bin_counts[b] += 1;
            bin_min[b] = min3(bin_min[b], item.bmin);
            bin_max[b] = max3(bin_max[b], item.bmax);
        }

        let mut left_area = [0.0_f32; BINS - 1];
        let mut left_cnt = [0_usize; BINS - 1];
        let mut lmin = [f32::INFINITY; 3];
        let mut lmax = [f32::NEG_INFINITY; 3];
        let mut lsum = 0_usize;
        for i in 0..(BINS - 1) {
            lsum += bin_counts[i];
            lmin = min3(lmin, bin_min[i]);
            lmax = max3(lmax, bin_max[i]);
            left_cnt[i] = lsum;
            left_area[i] = if lsum > 0 { aabb_area(lmin, lmax) } else { 0.0 };
        }

        let mut rmin = [f32::INFINITY; 3];
        let mut rmax = [f32::NEG_INFINITY; 3];
        let mut rsum = 0_usize;
        let mut best_cost = f32::INFINITY;
        let mut best_bin = None;
        for i in (0..(BINS - 1)).rev() {
            rsum += bin_counts[i + 1];
            rmin = min3(rmin, bin_min[i + 1]);
            rmax = max3(rmax, bin_max[i + 1]);
            let rarea = if rsum > 0 { aabb_area(rmin, rmax) } else { 0.0 };
            if left_cnt[i] > 0 && rsum > 0 {
                let cost = (left_cnt[i] as f32) * left_area[i] + (rsum as f32) * rarea;
                if cost < best_cost {
                    best_cost = cost;
                    best_bin = Some(i);
                }
            }
        }

        if let Some(split_bin) = best_bin {
            let mut i = 0_usize;
            let mut j = count;
            while i < j {
                let b = (((items[i].centroid[axis] - cmin[axis]) * scale) as usize).min(BINS - 1);
                if b <= split_bin {
                    i += 1;
                } else {
                    j -= 1;
                    items.swap(i, j);
                }
            }
            if i > 0 && i < count {
                split_idx = i;
            }
        } else {
            items[..count].select_nth_unstable_by(split_idx, |a, b| {
                a.centroid[axis].total_cmp(&b.centroid[axis])
            });
        }
    }

    nodes.push(GpuBvhNode {
        aabb_min: bmin,
        right_or_first: 0,
        aabb_max: bmax,
        tri_count: 0,
    });
    build_bvh_recursive(&mut items[..split_idx], global_offset, split_idx, nodes);
    let right_idx = nodes.len();
    build_bvh_recursive(
        &mut items[split_idx..count],
        global_offset + split_idx,
        count - split_idx,
        nodes,
    );
    nodes[node_idx].right_or_first = right_idx as u32;
}

fn aabb_area(bmin: [f32; 3], bmax: [f32; 3]) -> f32 {
    let d = sub3(bmax, bmin);
    2.0 * (d[0] * d[1] + d[1] * d[2] + d[2] * d[0]).max(0.0)
}

/// Builds a canonical Cornell-box + PBR test scene with diffuse walls, emissive ceiling light,
/// brushed metal sphere, and glass dielectric sphere.
#[must_use]
pub fn cornell_pbr_test_scene() -> (RtScene, RtCamera, RtEnvironment) {
    let mut scene = RtScene::new();
    let white = scene.add_material(GpuRtMaterial::diffuse([0.73, 0.73, 0.73]));
    let red = scene.add_material(GpuRtMaterial::diffuse([0.65, 0.08, 0.08]));
    let green = scene.add_material(GpuRtMaterial::diffuse([0.12, 0.55, 0.14]));
    let gold_metal = scene.add_material(GpuRtMaterial::metallic_roughness([0.95, 0.76, 0.34], 1.0, 0.16));
    let glass = scene.add_material(GpuRtMaterial::dielectric([0.97, 0.99, 1.0], 1.5));
    let light = scene.add_material(GpuRtMaterial::emissive([16.0, 14.5, 12.0]));

    // Box bounds x in [-1, 1], y in [0, 2], z in [-1, 1]
    // Floor (y = 0)
    scene.add_quad([-1.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 0.0, -1.0], [-1.0, 0.0, -1.0], white);
    // Ceiling (y = 2)
    scene.add_quad([-1.0, 2.0, -1.0], [1.0, 2.0, -1.0], [1.0, 2.0, 1.0], [-1.0, 2.0, 1.0], white);
    // Back wall (z = -1)
    scene.add_quad([-1.0, 0.0, -1.0], [1.0, 0.0, -1.0], [1.0, 2.0, -1.0], [-1.0, 2.0, -1.0], white);
    // Left wall (x = -1, red)
    scene.add_quad([-1.0, 0.0, 1.0], [-1.0, 0.0, -1.0], [-1.0, 2.0, -1.0], [-1.0, 2.0, 1.0], red);
    // Right wall (x = 1, green)
    scene.add_quad([1.0, 0.0, -1.0], [1.0, 0.0, 1.0], [1.0, 2.0, 1.0], [1.0, 2.0, -1.0], green);
    // Area light on ceiling (y = 1.99)
    scene.add_quad([-0.35, 1.99, -0.35], [0.35, 1.99, -0.35], [0.35, 1.99, 0.35], [-0.35, 1.99, 0.35], light);

    // Tall diffuse pedestal + gold metallic sphere + glass dielectric sphere
    scene.add_box([-0.68, 0.0, -0.58], [-0.12, 0.55, -0.02], white);
    scene.add_uv_sphere([-0.40, 0.90, -0.30], 0.35, 16, 24, gold_metal);
    scene.add_uv_sphere([0.42, 0.36, 0.12], 0.36, 16, 24, glass);

    let cam = RtCamera::look_at(
        [0.0, 1.0, 2.85],
        [0.0, 0.95, 0.0],
        [0.0, 1.0, 0.0],
        42.0_f32.to_radians(),
        0.0,
        2.85,
    );
    let env = RtEnvironment::default();
    (scene, cam, env)
}

struct UploadedRtScene {
    bvh_buf: wgpu::Buffer,
    tris_buf: wgpu::Buffer,
    mats_buf: wgpu::Buffer,
    lights_buf: wgpu::Buffer,
    node_count: u32,
    tri_count: u32,
    mat_count: u32,
    light_count: u32,
}

struct UploadedLut3D {
    buf: wgpu::Buffer,
    size: u32,
    mode: u32,
    is_display_srgb: u32,
    epsilon: f32,
    max_linear: f32,
    domain_min: [f32; 4],
    domain_max: [f32; 4],
}

struct FrameTargets {
    width: u32,
    height: u32,
    accum_buf: wgpu::Buffer,
    rgba8_buf: wgpu::Buffer,
    rgba8_readback: wgpu::Buffer,
    hdr_readback: wgpu::Buffer,
}

struct RtState {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
    uniforms_buf: wgpu::Buffer,
    stats_buf: wgpu::Buffer,
    stats_readback: wgpu::Buffer,
    uploaded_scene: Option<UploadedRtScene>,
    lut: UploadedLut3D,
    targets: Option<FrameTargets>,
}

/// Persistent GPU compute path-tracer backed by `wgpu` (`Vulkan` or `DX12`).
pub struct GpuPathTracer {
    adapter_name: String,
    backend: BackendKind,
    state: Option<RtState>,
}

impl Drop for GpuPathTracer {
    fn drop(&mut self) {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.state.take());
    }
}

fn bgl_storage(binding: u32, read_only: bool, min_size: u64) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(min_size),
        },
        count: None,
    }
}

fn pick_rt_adapter(
    instance: &wgpu::Instance,
    env_backends: Option<wgpu::Backends>,
    backends: wgpu::Backends,
) -> Option<wgpu::Adapter> {
    let env_adapter_name = std::env::var("WGPU_ADAPTER_NAME")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    if let Some(ref needle) = env_adapter_name {
        if let Some(matched) = instance
            .enumerate_adapters(backends)
            .into_iter()
            .find(|a| a.get_info().name.to_ascii_lowercase().contains(needle))
        {
            return Some(matched);
        }
        if let Some(a) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: true,
        })) {
            if a.get_info().name.to_ascii_lowercase().contains(needle) {
                return Some(a);
            }
        }
    }

    if env_backends.is_some() {
        let best = instance
            .enumerate_adapters(backends)
            .into_iter()
            .max_by_key(|a| match a.get_info().device_type {
                wgpu::DeviceType::DiscreteGpu => 4_u8,
                wgpu::DeviceType::IntegratedGpu => 3_u8,
                wgpu::DeviceType::VirtualGpu => 2_u8,
                wgpu::DeviceType::Other => 1_u8,
                wgpu::DeviceType::Cpu => 0_u8,
            });
        if best.is_some() {
            return best;
        }
    } else if let Some(vk_hw) = instance
        .enumerate_adapters(wgpu::Backends::VULKAN)
        .into_iter()
        .filter(|a| {
            matches!(
                a.get_info().device_type,
                wgpu::DeviceType::DiscreteGpu
                    | wgpu::DeviceType::IntegratedGpu
                    | wgpu::DeviceType::VirtualGpu
            )
        })
        .max_by_key(|a| match a.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => 3_u8,
            wgpu::DeviceType::IntegratedGpu => 2_u8,
            _ => 1_u8,
        })
    {
        return Some(vk_hw);
    }

    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .or_else(|| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: true,
        }))
    })
}

impl GpuPathTracer {
    /// Initializes a `GpuPathTracer` honoring `WGPU_BACKEND` / `WGPU_ADAPTER_NAME`.
    pub fn new() -> Result<Self, GpuError> {
        let env_backends = wgpu::Backends::from_env();
        let backends =
            env_backends.unwrap_or(wgpu::Backends::VULKAN | wgpu::Backends::DX12 | wgpu::Backends::GL);
        Self::init_with_backends(env_backends, backends)
    }

    /// Initializes a `GpuPathTracer` pinned to a specific [`BackendKind`].
    pub fn with_backend(backend: BackendKind) -> Result<Self, GpuError> {
        Self::init_with_backends(Some(backend.to_wgpu()), backend.to_wgpu())
    }

    fn init_with_backends(
        env_backends: Option<wgpu::Backends>,
        backends: wgpu::Backends,
    ) -> Result<Self, GpuError> {
        let _guard = WGPU_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        });
        let fallback_err = if env_backends == Some(wgpu::Backends::DX12) {
            BackendKind::Dx12
        } else {
            BackendKind::Vulkan
        };
        let adapter =
            pick_rt_adapter(&instance, env_backends, backends).ok_or(GpuError::NoAdapter(fallback_err))?;
        let info = adapter.get_info();
        let backend = backend_from_wgpu(info.backend).unwrap_or(fallback_err);

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("broadsword-gpu-compute-rt"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| GpuError::RequestDevice(e.to_string()))?;

        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compute_rt.wgsl"),
            source: wgpu::ShaderSource::Wgsl(COMPUTE_RT_WGSL.into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rt-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(std::mem::size_of::<RtUniforms>() as u64),
                    },
                    count: None,
                },
                bgl_storage(1, true, std::mem::size_of::<GpuBvhNode>() as u64),
                bgl_storage(2, true, std::mem::size_of::<GpuRtTriangle>() as u64),
                bgl_storage(3, true, std::mem::size_of::<GpuRtMaterial>() as u64),
                bgl_storage(4, true, std::mem::size_of::<GpuRtAreaLight>() as u64),
                bgl_storage(5, true, 16),
                bgl_storage(6, false, 16),
                bgl_storage(7, false, 4),
                bgl_storage(8, false, 4),
            ],
        });

        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rt-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("rt-pipeline"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        if let Some(err) = pollster::block_on(device.pop_error_scope()) {
            return Err(GpuError::InvalidInput(format!(
                "compute_rt pipeline validation failed: {err}"
            )));
        }

        let uniforms_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rt-uniforms"),
            size: std::mem::size_of::<RtUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let stats_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rt-ray-stats"),
            contents: &[0_u8; 4],
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        });
        let stats_readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rt-ray-stats-readback"),
            size: 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let dummy_lut = create_disabled_lut(&device);

        Ok(Self {
            adapter_name: info.name,
            backend,
            state: Some(RtState {
                device,
                queue,
                bgl,
                pipeline,
                uniforms_buf,
                stats_buf,
                stats_readback,
                uploaded_scene: None,
                lut: dummy_lut,
                targets: None,
            }),
        })
    }

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    #[must_use]
    pub const fn backend(&self) -> BackendKind {
        self.backend
    }

    /// Builds BVH2 if needed and uploads BVH nodes, triangles, materials, and area lights to GPU.
    pub fn upload_scene(&mut self, scene: &mut RtScene) -> Result<(), GpuError> {
        scene.ensure_bvh_built()?;
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("GpuPathTracer dropped".to_owned()))?;

        let bvh_buf = state
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rt-bvh-nodes"),
                contents: cast_slice(&scene.bvh_nodes),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let tris_buf = state
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rt-triangles"),
                contents: cast_slice(&scene.triangles),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let mats_buf = state
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rt-materials"),
                contents: cast_slice(&scene.materials),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let dummy_light = [GpuRtAreaLight::zeroed()];
        let light_slice: &[GpuRtAreaLight] = if scene.lights.is_empty() {
            &dummy_light
        } else {
            &scene.lights
        };
        let lights_buf = state
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("rt-lights"),
                contents: cast_slice(light_slice),
                usage: wgpu::BufferUsages::STORAGE,
            });

        state.uploaded_scene = Some(UploadedRtScene {
            bvh_buf,
            tris_buf,
            mats_buf,
            lights_buf,
            node_count: scene.bvh_nodes.len() as u32,
            tri_count: scene.triangles.len() as u32,
            mat_count: scene.materials.len() as u32,
            light_count: scene.lights.len() as u32,
        });
        Ok(())
    }

    /// Uploads (or disables with `None`) an optional 3D LUT buffer for ACES/sRGB display output.
    pub fn set_lut3d(&mut self, lut: Option<&GpuLut3D>) -> Result<(), GpuError> {
        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("GpuPathTracer dropped".to_owned()))?;

        match lut {
            None => {
                state.lut = create_disabled_lut(&state.device);
            }
            Some(l) => {
                let buf = state
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("rt-lut3d"),
                        contents: cast_slice(&l.entries),
                        usage: wgpu::BufferUsages::STORAGE,
                    });
                let (mode, epsilon, max_linear, dmin, dmax) = match l.domain {
                    RtLutDomain::Linear { min, max } => (
                        1_u32,
                        1e-3_f32,
                        1.0_f32,
                        [min[0], min[1], min[2], 0.0],
                        [max[0], max[1], max[2], 1.0],
                    ),
                    RtLutDomain::Log2Shaper {
                        epsilon,
                        max_linear,
                    } => (2_u32, epsilon, max_linear, [0.0; 4], [1.0; 4]),
                };
                state.lut = UploadedLut3D {
                    buf,
                    size: l.size,
                    mode,
                    is_display_srgb: u32::from(l.is_display_srgb),
                    epsilon,
                    max_linear,
                    domain_min: dmin,
                    domain_max: dmax,
                };
            }
        }
        Ok(())
    }

    /// Dispatches one path-tracing pass (single-shot or progressive accumulation) on the GPU.
    pub fn render(
        &mut self,
        camera: &RtCamera,
        env: &RtEnvironment,
        params: &RtRenderParams,
    ) -> Result<RtRenderOutput, GpuError> {
        if params.width == 0
            || params.height == 0
            || params.samples_per_dispatch == 0
            || params.max_bounces == 0
        {
            return Err(GpuError::InvalidInput(
                "width, height, samples_per_dispatch, and max_bounces must be > 0".to_owned(),
            ));
        }

        let state = self
            .state
            .as_mut()
            .ok_or_else(|| GpuError::InvalidInput("GpuPathTracer dropped".to_owned()))?;
        let scene = state
            .uploaded_scene
            .as_ref()
            .ok_or_else(|| GpuError::InvalidInput("no scene uploaded to GpuPathTracer".to_owned()))?;

        let px_count = (params.width as usize)
            .checked_mul(params.height as usize)
            .ok_or_else(|| GpuError::InvalidInput("framebuffer size overflow".to_owned()))?;
        let hdr_bytes = (px_count * 16) as u64;
        let rgba8_bytes = (px_count * 4) as u64;

        let need_alloc = state
            .targets
            .as_ref()
            .is_none_or(|t| t.width != params.width || t.height != params.height);
        if need_alloc {
            let accum_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-accum-hdr"),
                size: hdr_bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let rgba8_buf = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-out-rgba8"),
                size: rgba8_bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let rgba8_readback = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-rgba8-readback"),
                size: rgba8_bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let hdr_readback = state.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-hdr-readback"),
                size: hdr_bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            state.targets = Some(FrameTargets {
                width: params.width,
                height: params.height,
                accum_buf,
                rgba8_buf,
                rgba8_readback,
                hdr_readback,
            });
        }
        let targets = state.targets.as_ref().expect("targets initialized");

        let uniforms = build_uniforms(camera, env, params, scene, &state.lut);
        state
            .queue
            .write_buffer(&state.uniforms_buf, 0, bytemuck::bytes_of(&uniforms));
        state.queue.write_buffer(&state.stats_buf, 0, &[0_u8; 4]);

        let bg = state.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rt-bg"),
            layout: &state.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: state.uniforms_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: scene.bvh_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: scene.tris_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: scene.mats_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: scene.lights_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: state.lut.buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: targets.accum_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: targets.rgba8_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: state.stats_buf.as_entire_binding(),
                },
            ],
        });

        let wg_x = params.width.div_ceil(8);
        let wg_y = params.height.div_ceil(8);

        let t0 = Instant::now();
        let mut encoder = state
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rt-enc"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("rt-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&state.pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }
        encoder.copy_buffer_to_buffer(&targets.rgba8_buf, 0, &targets.rgba8_readback, 0, rgba8_bytes);
        encoder.copy_buffer_to_buffer(&state.stats_buf, 0, &state.stats_readback, 0, 4);
        if params.readback_hdr {
            encoder.copy_buffer_to_buffer(&targets.accum_buf, 0, &targets.hdr_readback, 0, hdr_bytes);
        }
        state.queue.submit(Some(encoder.finish()));

        let display_rgba8 = map_read(&state.device, &targets.rgba8_readback, rgba8_bytes as usize)?;
        let stats_raw = map_read(&state.device, &state.stats_readback, 4)?;
        let total_rays = u64::from(u32::from_le_bytes(stats_raw[0..4].try_into().unwrap()));
        let elapsed_s = t0.elapsed().as_secs_f64();
        let wall_ms = elapsed_s * 1e3;
        let mrays_per_sec = (total_rays as f64 / 1e6) / elapsed_s.max(1e-9);

        let (total_samples, hdr_rgba32f) = if params.readback_hdr {
            let hdr_raw = map_read(&state.device, &targets.hdr_readback, hdr_bytes as usize)?;
            let accum_slice: &[[f32; 4]] = cast_slice(&hdr_raw);
            let total_s = accum_slice
                .first()
                .map_or(params.samples_per_dispatch, |v| v[3].round() as u32);
            let hdr: Vec<[f32; 4]> = accum_slice
                .iter()
                .map(|v| {
                    let inv = 1.0 / v[3].max(1.0);
                    [
                        v[0] * inv * params.exposure_scale,
                        v[1] * inv * params.exposure_scale,
                        v[2] * inv * params.exposure_scale,
                        1.0,
                    ]
                })
                .collect();
            (total_s, Some(hdr))
        } else {
            (
                if params.reset_accum {
                    params.samples_per_dispatch
                } else {
                    params.sample_offset + params.samples_per_dispatch
                },
                None,
            )
        };

        Ok(RtRenderOutput {
            width: params.width,
            height: params.height,
            total_samples,
            total_rays,
            wall_ms,
            mrays_per_sec,
            display_rgba8,
            hdr_rgba32f,
        })
    }
}

fn create_disabled_lut(device: &wgpu::Device) -> UploadedLut3D {
    let dummy: [[f32; 4]; 1] = [[0.0, 0.0, 0.0, 1.0]];
    let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("rt-lut3d-disabled"),
        contents: cast_slice(&dummy),
        usage: wgpu::BufferUsages::STORAGE,
    });
    UploadedLut3D {
        buf,
        size: 1,
        mode: 0,
        is_display_srgb: 0,
        epsilon: 1e-3,
        max_linear: 1.0,
        domain_min: [0.0; 4],
        domain_max: [1.0; 4],
    }
}

fn build_uniforms(
    cam: &RtCamera,
    env: &RtEnvironment,
    params: &RtRenderParams,
    scene: &UploadedRtScene,
    lut: &UploadedLut3D,
) -> RtUniforms {
    let aspect = (params.width as f32) / (params.height as f32);
    let sun_dir = normalize3(env.sun_dir);
    let sun_cos = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
    RtUniforms {
        cam_origin: [cam.origin[0], cam.origin[1], cam.origin[2], cam.fov_y_rad],
        cam_forward: [
            cam.forward[0],
            cam.forward[1],
            cam.forward[2],
            cam.aperture_radius,
        ],
        cam_right: [cam.right[0], cam.right[1], cam.right[2], cam.focus_distance],
        cam_up: [cam.up[0], cam.up[1], cam.up[2], aspect],
        env_zenith: [
            env.zenith[0],
            env.zenith[1],
            env.zenith[2],
            if env.enabled { 1.0 } else { 0.0 },
        ],
        env_horizon: [env.horizon[0], env.horizon[1], env.horizon[2], sun_cos],
        env_sun_dir: [
            sun_dir[0],
            sun_dir[1],
            sun_dir[2],
            if env.sun_enabled { 1.0 } else { 0.0 },
        ],
        env_sun_radiance: [
            env.sun_radiance[0],
            env.sun_radiance[1],
            env.sun_radiance[2],
            params.exposure_scale,
        ],
        img_params: [
            params.width,
            params.height,
            params.samples_per_dispatch,
            params.max_bounces,
        ],
        rng_params: [
            params.base_seed,
            params.sample_offset,
            u32::from(params.reset_accum),
            params.tone_map as u32,
        ],
        scene_counts: [
            scene.node_count,
            scene.tri_count,
            scene.mat_count,
            scene.light_count,
        ],
        lut_params: [lut.size, lut.mode, lut.is_display_srgb, 0],
        lut_shaper: [lut.epsilon, lut.max_linear, 0.0, 0.0],
        lut_domain_min: lut.domain_min,
        lut_domain_max: lut.domain_max,
    }
}

fn map_read(device: &wgpu::Device, buf: &wgpu::Buffer, len: usize) -> Result<Vec<u8>, GpuError> {
    let slice = buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device.poll(wgpu::Maintain::Wait);
    let map_res = rx
        .recv()
        .map_err(|e| GpuError::BufferMap(format!("channel recv failed: {e}")))?;
    map_res.map_err(|e| GpuError::BufferMap(e.to_string()))?;
    let data = slice.get_mapped_range();
    let out = data[..len].to_vec();
    drop(data);
    buf.unmap();
    Ok(out)
}

// ============================================================================
// Deterministic CPU Reference Path-Tracer (exact mirror of shaders/compute_rt.wgsl)
// ============================================================================

#[inline]
fn pcg_next_cpu(state: &mut u32) -> u32 {
    let old = *state;
    *state = old.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((old >> ((old >> 28) + 4)) ^ old).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[inline]
fn pcg_hash_cpu(v: u32) -> u32 {
    let mut s = v;
    pcg_next_cpu(&mut s)
}

#[inline]
fn rand_f32_cpu(state: &mut u32) -> f32 {
    (pcg_next_cpu(state) as f32) * (1.0 / 4_294_967_296.0)
}

#[inline]
fn init_rng_cpu(px: u32, py: u32, sample_idx: u32, base_seed: u32) -> u32 {
    let s = pcg_hash_cpu(px ^ pcg_hash_cpu(py) ^ pcg_hash_cpu(sample_idx) ^ pcg_hash_cpu(base_seed));
    if s == 0 { 1 } else { s }
}

#[derive(Clone, Copy)]
struct CpuHit {
    hit: bool,
    t: f32,
    u: f32,
    v: f32,
    tri_idx: usize,
}

fn safe_inv_dir_cpu(d: [f32; 3]) -> [f32; 3] {
    [
        1.0 / if d[0].abs() < 1e-9 { 1e-9 } else { d[0] },
        1.0 / if d[1].abs() < 1e-9 { 1e-9 } else { d[1] },
        1.0 / if d[2].abs() < 1e-9 { 1e-9 } else { d[2] },
    ]
}

fn intersect_aabb_cpu(orig: [f32; 3], inv_dir: [f32; 3], bmin: [f32; 3], bmax: [f32; 3], t_max: f32) -> f32 {
    let mut t_enter = 0.0_f32;
    let mut t_exit = t_max;
    for c in 0..3 {
        let t0 = (bmin[c] - orig[c]) * inv_dir[c];
        let t1 = (bmax[c] - orig[c]) * inv_dir[c];
        t_enter = t_enter.max(t0.min(t1));
        t_exit = t_exit.min(t0.max(t1));
    }
    if t_enter <= t_exit { t_enter } else { -1.0 }
}

fn intersect_tri_cpu(
    tris: &[GpuRtTriangle],
    orig: [f32; 3],
    dir: [f32; 3],
    t_max: f32,
    tri_idx: usize,
    best: &mut CpuHit,
) {
    let tri = &tris[tri_idx];
    let pvec = cross3(dir, tri.e2);
    let det = dot3(tri.e1, pvec);
    if det.abs() < 1e-8 {
        return;
    }
    let inv_det = 1.0 / det;
    let tvec = sub3(orig, tri.p0);
    let u = dot3(tvec, pvec) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return;
    }
    let qvec = cross3(tvec, tri.e1);
    let v = dot3(dir, qvec) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return;
    }
    let t = dot3(tri.e2, qvec) * inv_det;
    if t > 1e-5 && t < t_max {
        best.hit = true;
        best.t = t;
        best.u = u;
        best.v = v;
        best.tri_idx = tri_idx;
    }
}

fn trace_closest_cpu(scene: &RtScene, orig: [f32; 3], dir: [f32; 3], rays: &mut u64) -> CpuHit {
    *rays += 1;
    let mut best = CpuHit {
        hit: false,
        t: T_MAX_INF,
        u: 0.0,
        v: 0.0,
        tri_idx: 0,
    };
    if scene.bvh_nodes.is_empty() {
        return best;
    }
    let inv_dir = safe_inv_dir_cpu(dir);
    if intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[0].aabb_min, scene.bvh_nodes[0].aabb_max, best.t) < 0.0 {
        return best;
    }
    let mut stack = [0_usize; 64];
    let mut sp = 1_usize;
    while sp > 0 {
        sp -= 1;
        let idx = stack[sp];
        let node = &scene.bvh_nodes[idx];
        if node.tri_count > 0 {
            let first = node.right_or_first as usize;
            for i in 0..(node.tri_count as usize) {
                intersect_tri_cpu(&scene.triangles, orig, dir, best.t, first + i, &mut best);
            }
        } else {
            let l = idx + 1;
            let r = node.right_or_first as usize;
            let tl = intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[l].aabb_min, scene.bvh_nodes[l].aabb_max, best.t);
            let tr = intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[r].aabb_min, scene.bvh_nodes[r].aabb_max, best.t);
            if tl >= 0.0 && tr >= 0.0 {
                if tl <= tr {
                    if sp < 64 { stack[sp] = r; sp += 1; }
                    if sp < 64 { stack[sp] = l; sp += 1; }
                } else {
                    if sp < 64 { stack[sp] = l; sp += 1; }
                    if sp < 64 { stack[sp] = r; sp += 1; }
                }
            } else if tl >= 0.0 {
                if sp < 64 { stack[sp] = l; sp += 1; }
            } else if tr >= 0.0 && sp < 64 {
                stack[sp] = r;
                sp += 1;
            }
        }
    }
    best
}

fn trace_occluded_cpu(scene: &RtScene, orig: [f32; 3], dir: [f32; 3], t_max: f32, rays: &mut u64) -> bool {
    *rays += 1;
    if scene.bvh_nodes.is_empty() {
        return false;
    }
    let inv_dir = safe_inv_dir_cpu(dir);
    if intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[0].aabb_min, scene.bvh_nodes[0].aabb_max, t_max) < 0.0 {
        return false;
    }
    let mut stack = [0_usize; 64];
    let mut sp = 1_usize;
    let mut tmp = CpuHit { hit: false, t: t_max, u: 0.0, v: 0.0, tri_idx: 0 };
    while sp > 0 {
        sp -= 1;
        let idx = stack[sp];
        let node = &scene.bvh_nodes[idx];
        if node.tri_count > 0 {
            let first = node.right_or_first as usize;
            for i in 0..(node.tri_count as usize) {
                intersect_tri_cpu(&scene.triangles, orig, dir, t_max, first + i, &mut tmp);
                if tmp.hit {
                    return true;
                }
            }
        } else {
            let l = idx + 1;
            let r = node.right_or_first as usize;
            if intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[l].aabb_min, scene.bvh_nodes[l].aabb_max, t_max) >= 0.0 && sp < 64 {
                stack[sp] = l;
                sp += 1;
            }
            if intersect_aabb_cpu(orig, inv_dir, scene.bvh_nodes[r].aabb_min, scene.bvh_nodes[r].aabb_max, t_max) >= 0.0 && sp < 64 {
                stack[sp] = r;
                sp += 1;
            }
        }
    }
    false
}

fn build_onb_cpu(n: [f32; 3]) -> [[f32; 3]; 3] {
    let up = if n[2].abs() < 0.999 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    let t = normalize3(cross3(up, n));
    let b = cross3(n, t);
    [t, b, n]
}

fn mul_onb_cpu(onb: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    normalize3([
        onb[0][0] * v[0] + onb[1][0] * v[1] + onb[2][0] * v[2],
        onb[0][1] * v[0] + onb[1][1] * v[1] + onb[2][1] * v[2],
        onb[0][2] * v[0] + onb[1][2] * v[1] + onb[2][2] * v[2],
    ])
}

fn sample_concentric_disk_cpu(u1: f32, u2: f32) -> [f32; 2] {
    let sx = 2.0 * u1 - 1.0;
    let sy = 2.0 * u2 - 1.0;
    if sx == 0.0 && sy == 0.0 {
        return [0.0, 0.0];
    }
    let (r, theta) = if sx.abs() > sy.abs() {
        (sx, (PI * 0.25) * (sy / sx))
    } else {
        (sy, (PI * 0.5) - (PI * 0.25) * (sx / sy))
    };
    [r * theta.cos(), r * theta.sin()]
}

fn sample_cosine_hemisphere_cpu(n: [f32; 3], u1: f32, u2: f32) -> [f32; 3] {
    let d = sample_concentric_disk_cpu(u1, u2);
    let z = (1.0 - d[0] * d[0] - d[1] * d[1]).max(0.0).sqrt();
    mul_onb_cpu(build_onb_cpu(n), [d[0], d[1], z])
}

fn power_heuristic_cpu(a: f32, b: f32) -> f32 {
    let a2 = a * a;
    let d = a2 + b * b;
    if d > 1e-12 { a2 / d } else { 0.0 }
}

fn fresnel_schlick_cpu(cos_t: f32, f0: [f32; 3]) -> [f32; 3] {
    let m = (1.0 - cos_t).clamp(0.0, 1.0);
    let m5 = m * m * m * m * m;
    [
        f0[0] + (1.0 - f0[0]) * m5,
        f0[1] + (1.0 - f0[1]) * m5,
        f0[2] + (1.0 - f0[2]) * m5,
    ]
}

fn ggx_d_cpu(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    a2 / (PI * d * d).max(1e-8)
}

fn ggx_g1_cpu(n_dot_x: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let denom = n_dot_x + (a2 + (1.0 - a2) * n_dot_x * n_dot_x).max(1e-8).sqrt();
    (2.0 * n_dot_x) / denom.max(1e-8)
}

fn eval_brdf_pdf_cpu(mat: &GpuRtMaterial, n: [f32; 3], wo: [f32; 3], wi: [f32; 3]) -> ([f32; 3], f32) {
    let n_dot_l = dot3(n, wi);
    let n_dot_v = dot3(n, wo);
    if n_dot_l <= 0.0 || n_dot_v <= 0.0 {
        return ([0.0; 3], 0.0);
    }
    if mat.material_type == MAT_DIFFUSE {
        return (mul3_s(mat.base_color, INV_PI), n_dot_l * INV_PI);
    }
    if mat.material_type == MAT_METALLIC_ROUGHNESS {
        let rough = mat.roughness.clamp(0.02, 1.0);
        let alpha = rough * rough;
        let metallic = mat.metallic.clamp(0.0, 1.0);
        let h = normalize3(add3(wo, wi));
        let n_dot_h = dot3(n, h).max(0.0);
        let v_dot_h = dot3(wo, h).max(0.0);
        let f0 = lerp3([0.04; 3], mat.base_color, metallic);
        let f_term = fresnel_schlick_cpu(v_dot_h, f0);
        let d_term = ggx_d_cpu(n_dot_h, alpha);
        let g_term = ggx_g1_cpu(n_dot_v, alpha) * ggx_g1_cpu(n_dot_l, alpha);
        let denom = (4.0 * n_dot_v * n_dot_l).max(1e-6);
        let spec = mul3_s(f_term, d_term * g_term / denom);
        let kd = mul3_s(sub3([1.0; 3], f_term), 1.0 - metallic);
        let diff = mul3_s(mul3_c(kd, mat.base_color), INV_PI);
        let p_spec = (0.25 + 0.75 * metallic).clamp(0.25, 1.0);
        let pdf_spec = (d_term * n_dot_h) / (4.0 * v_dot_h).max(1e-6);
        let pdf_diff = n_dot_l * INV_PI;
        return (add3(diff, spec), p_spec * pdf_spec + (1.0 - p_spec) * pdf_diff);
    }
    ([0.0; 3], 0.0)
}

fn eval_env_cpu(env: &RtEnvironment, dir: [f32; 3], include_sun: bool) -> [f32; 3] {
    let mut rad = if env.enabled {
        if dir[1] >= 0.0 {
            lerp3(env.horizon, env.zenith, dir[1].clamp(0.0, 1.0).powf(0.6))
        } else {
            mul3_s(env.horizon, 0.25)
        }
    } else {
        [0.0; 3]
    };
    if include_sun && env.sun_enabled {
        let sun_cos = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
        if dot3(dir, normalize3(env.sun_dir)) >= sun_cos {
            rad = add3(rad, env.sun_radiance);
        }
    }
    rad
}

#[allow(clippy::too_many_arguments)]
fn sample_direct_cpu(
    scene: &RtScene,
    env: &RtEnvironment,
    hit_pos: [f32; 3],
    n: [f32; 3],
    wo: [f32; 3],
    mat: &GpuRtMaterial,
    rng: &mut u32,
    rays: &mut u64,
) -> [f32; 3] {
    let mut direct = [0.0_f32; 3];
    let num_lights = scene.lights.len();
    if num_lights > 0 {
        let pick = ((rand_f32_cpu(rng) * (num_lights as f32)) as usize).min(num_lights - 1);
        let light = &scene.lights[pick];
        let r1 = rand_f32_cpu(rng);
        let r2 = rand_f32_cpu(rng);
        let sr1 = r1.sqrt();
        let b1 = sr1 * (1.0 - r2);
        let b2 = sr1 * r2;
        let light_pt = add3(light.p0, add3(mul3_s(light.e1, b1), mul3_s(light.e2, b2)));
        let to_light = sub3(light_pt, hit_pos);
        let dist2 = dot3(to_light, to_light);
        let dist = dist2.max(1e-12).sqrt();
        let wi = mul3_s(to_light, 1.0 / dist);
        let cos_surf = dot3(n, wi);
        if cos_surf > 0.0 && dist > 1e-4 {
            let light_n = normalize3(cross3(light.e1, light.e2));
            let cos_light = dot3(light_n, mul3_s(wi, -1.0)).abs();
            if cos_light > 1e-6 && light.area > 1e-8 {
                let pdf_light = dist2 / (cos_light * light.area * (num_lights as f32));
                let (brdf, pdf_bsdf) = eval_brdf_pdf_cpu(mat, n, wo, wi);
                if pdf_light > 1e-8 && pdf_bsdf > 1e-8 {
                    let shadow_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                    if !trace_occluded_cpu(scene, shadow_orig, wi, dist - 2.0 * EPS_HIT, rays) {
                        let w_mis = power_heuristic_cpu(pdf_light, pdf_bsdf);
                        let contrib = mul3_s(mul3_c(brdf, light.emission), cos_surf * w_mis / pdf_light);
                        direct = add3(direct, contrib);
                    }
                }
            }
        }
    }

    if env.sun_enabled {
        let sun_dir = normalize3(env.sun_dir);
        let cos_max = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();
        let cos_t = cos_max + (1.0 - cos_max) * rand_f32_cpu(rng);
        let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
        let phi = 2.0 * PI * rand_f32_cpu(rng);
        let wi = mul_onb_cpu(build_onb_cpu(sun_dir), [phi.cos() * sin_t, phi.sin() * sin_t, cos_t]);
        let cos_surf = dot3(n, wi);
        if cos_surf > 0.0 {
            let omega = (2.0 * PI * (1.0 - cos_max)).max(1e-7);
            let pdf_sun = 1.0 / omega;
            let (brdf, pdf_bsdf) = eval_brdf_pdf_cpu(mat, n, wo, wi);
            if pdf_bsdf > 1e-8 {
                let shadow_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                if !trace_occluded_cpu(scene, shadow_orig, wi, T_MAX_INF, rays) {
                    let w_mis = power_heuristic_cpu(pdf_sun, pdf_bsdf);
                    let contrib = mul3_s(mul3_c(brdf, env.sun_radiance), cos_surf * w_mis / pdf_sun);
                    direct = add3(direct, contrib);
                }
            }
        }
    }
    direct
}

/// Deterministic CPU reference path-tracer mirroring `shaders/compute_rt.wgsl` 1:1.
pub fn cpu_trace_scene(
    scene: &mut RtScene,
    cam: &RtCamera,
    env: &RtEnvironment,
    lut: Option<&GpuLut3D>,
    params: &RtRenderParams,
) -> Result<RtRenderOutput, GpuError> {
    if params.width == 0
        || params.height == 0
        || params.samples_per_dispatch == 0
        || params.max_bounces == 0
    {
        return Err(GpuError::InvalidInput(
            "width, height, samples_per_dispatch, and max_bounces must be > 0".to_owned(),
        ));
    }
    scene.ensure_bvh_built()?;

    let t0 = Instant::now();
    let w = params.width;
    let h = params.height;
    let n_px = (w as usize) * (h as usize);
    let aspect = (w as f32) / (h as f32);
    let half_h = (cam.fov_y_rad * 0.5).tan();
    let half_w = half_h * aspect;
    let sun_dir_norm = normalize3(env.sun_dir);
    let sun_cos_max = env.sun_half_angle_rad.clamp(1e-4, 0.5).cos();

    let mut hdr = vec![[0.0_f32; 4]; n_px];
    let mut display_rgba8 = Vec::with_capacity(n_px * 4);
    let mut total_rays = 0_u64;

    for py in 0..h {
        for px in 0..w {
            let mut sum = [0.0_f32; 3];
            for s in 0..params.samples_per_dispatch {
                let mut rng = init_rng_cpu(px, py, params.sample_offset + s, params.base_seed);
                let jx = rand_f32_cpu(&mut rng);
                let jy = rand_f32_cpu(&mut rng);
                let ndc_x = (((px as f32) + jx) / (w as f32)) * 2.0 - 1.0;
                let ndc_y = 1.0 - (((py as f32) + jy) / (h as f32)) * 2.0;

                let pinhole_dir = normalize3(add3(
                    cam.forward,
                    add3(
                        mul3_s(cam.right, ndc_x * half_w),
                        mul3_s(cam.up, ndc_y * half_h),
                    ),
                ));
                let (mut ray_orig, mut ray_dir) = if cam.aperture_radius > 0.0 {
                    let d = sample_concentric_disk_cpu(rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                    let focus_pt = add3(cam.origin, mul3_s(pinhole_dir, cam.focus_distance));
                    let ro = add3(
                        cam.origin,
                        add3(
                            mul3_s(cam.right, d[0] * cam.aperture_radius),
                            mul3_s(cam.up, d[1] * cam.aperture_radius),
                        ),
                    );
                    (ro, normalize3(sub3(focus_pt, ro)))
                } else {
                    (cam.origin, pinhole_dir)
                };

                let mut rad = [0.0_f32; 3];
                let mut throughput = [1.0_f32; 3];
                let mut prev_was_delta = true;
                let mut prev_bsdf_pdf = 1.0_f32;

                for bounce in 0..params.max_bounces {
                    let hit = trace_closest_cpu(scene, ray_orig, ray_dir, &mut total_rays);
                    if !hit.hit {
                        if prev_was_delta || !env.sun_enabled {
                            rad = add3(rad, mul3_c(throughput, eval_env_cpu(env, ray_dir, true)));
                        } else {
                            let sky = eval_env_cpu(env, ray_dir, false);
                            let sun = if dot3(ray_dir, sun_dir_norm) >= sun_cos_max {
                                let omega = (2.0 * PI * (1.0 - sun_cos_max)).max(1e-7);
                                let pdf_sun = 1.0 / omega;
                                mul3_s(env.sun_radiance, power_heuristic_cpu(prev_bsdf_pdf, pdf_sun))
                            } else {
                                [0.0; 3]
                            };
                            rad = add3(rad, mul3_c(throughput, add3(sky, sun)));
                        }
                        break;
                    }

                    let tri = &scene.triangles[hit.tri_idx];
                    let mat = &scene.materials[tri.material_id as usize];
                    let hit_pos = add3(ray_orig, mul3_s(ray_dir, hit.t));
                    let bw = 1.0 - hit.u - hit.v;
                    let interp_n = normalize3(add3(
                        mul3_s(tri.n0, bw),
                        add3(mul3_s(tri.n1, hit.u), mul3_s(tri.n2, hit.v)),
                    ));
                    let geom_n = normalize3(cross3(tri.e1, tri.e2));
                    let front_face = dot3(ray_dir, geom_n) < 0.0;
                    let n = if dot3(interp_n, ray_dir) < 0.0 {
                        interp_n
                    } else {
                        mul3_s(interp_n, -1.0)
                    };

                    if mat.material_type == MAT_EMISSIVE {
                        if prev_was_delta || tri.light_id == INVALID_ID || scene.lights.is_empty() {
                            rad = add3(rad, mul3_c(throughput, mat.emission));
                        } else {
                            let light = &scene.lights[tri.light_id as usize];
                            let cos_light = dot3(geom_n, mul3_s(ray_dir, -1.0)).abs();
                            if cos_light > 1e-6 && light.area > 1e-8 {
                                let pdf_light =
                                    (hit.t * hit.t) / (cos_light * light.area * (scene.lights.len() as f32));
                                let w_bsdf = power_heuristic_cpu(prev_bsdf_pdf, pdf_light);
                                rad = add3(rad, mul3_s(mul3_c(throughput, mat.emission), w_bsdf));
                            }
                        }
                        break;
                    }

                    let wo = mul3_s(ray_dir, -1.0);
                    if mat.material_type == MAT_DIFFUSE {
                        let d = sample_direct_cpu(
                            scene,
                            env,
                            hit_pos,
                            n,
                            wo,
                            mat,
                            &mut rng,
                            &mut total_rays,
                        );
                        rad = add3(rad, mul3_c(throughput, d));
                        let wi = sample_cosine_hemisphere_cpu(n, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng));
                        let pdf = dot3(n, wi).max(0.0) * INV_PI;
                        if pdf <= 1e-7 {
                            break;
                        }
                        throughput = mul3_c(throughput, mat.base_color);
                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                        ray_dir = wi;
                        prev_was_delta = false;
                        prev_bsdf_pdf = pdf;
                    } else if mat.material_type == MAT_METALLIC_ROUGHNESS {
                        let d = sample_direct_cpu(
                            scene,
                            env,
                            hit_pos,
                            n,
                            wo,
                            mat,
                            &mut rng,
                            &mut total_rays,
                        );
                        rad = add3(rad, mul3_c(throughput, d));
                        let rough = mat.roughness.clamp(0.02, 1.0);
                        let alpha = rough * rough;
                        let metallic = mat.metallic.clamp(0.0, 1.0);
                        let p_spec = (0.25 + 0.75 * metallic).clamp(0.25, 1.0);
                        let wi = if rand_f32_cpu(&mut rng) < p_spec {
                            let u1 = rand_f32_cpu(&mut rng);
                            let u2 = rand_f32_cpu(&mut rng);
                            let phi = 2.0 * PI * u1;
                            let a2 = alpha * alpha;
                            let cos_t = ((1.0 - u2) / (1.0 + (a2 - 1.0) * u2).max(1e-8))
                                .max(0.0)
                                .sqrt();
                            let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
                            let h = mul_onb_cpu(build_onb_cpu(n), [phi.cos() * sin_t, phi.sin() * sin_t, cos_t]);
                            reflect3(mul3_s(wo, -1.0), h)
                        } else {
                            sample_cosine_hemisphere_cpu(n, rand_f32_cpu(&mut rng), rand_f32_cpu(&mut rng))
                        };
                        let n_dot_l = dot3(n, wi);
                        if n_dot_l <= 0.0 {
                            break;
                        }
                        let (brdf, pdf) = eval_brdf_pdf_cpu(mat, n, wo, wi);
                        if pdf <= 1e-7 {
                            break;
                        }
                        throughput = mul3_c(throughput, mul3_s(brdf, n_dot_l / pdf));
                        ray_orig = add3(hit_pos, mul3_s(n, EPS_HIT));
                        ray_dir = wi;
                        prev_was_delta = false;
                        prev_bsdf_pdf = pdf;
                    } else if mat.material_type == MAT_DIELECTRIC {
                        let n_eff = if front_face { interp_n } else { mul3_s(interp_n, -1.0) };
                        let ior = mat.ior.max(1.01);
                        let eta = if front_face { 1.0 / ior } else { ior };
                        let cos_t = dot3(wo, n_eff).min(1.0);
                        let sin2_t = eta * eta * (1.0 - cos_t * cos_t).max(0.0);
                        let r0_s = (1.0 - eta) / (1.0 + eta);
                        let r0 = r0_s * r0_s;
                        let fresnel = r0 + (1.0 - r0) * (1.0 - cos_t).powi(5);
                        if sin2_t > 1.0 || rand_f32_cpu(&mut rng) < fresnel {
                            ray_dir = normalize3(reflect3(ray_dir, n_eff));
                            ray_orig = add3(hit_pos, mul3_s(n_eff, EPS_HIT));
                        } else {
                            ray_dir = normalize3(refract3(ray_dir, n_eff, eta));
                            ray_orig = add3(hit_pos, mul3_s(n_eff, -EPS_HIT));
                        }
                        throughput = mul3_c(throughput, mat.base_color);
                        prev_was_delta = true;
                        prev_bsdf_pdf = 1.0;
                    }

                    if bounce >= 2 {
                        let p_surv = throughput[0]
                            .max(throughput[1])
                            .max(throughput[2])
                            .clamp(0.05, 0.95);
                        if rand_f32_cpu(&mut rng) > p_surv {
                            break;
                        }
                        throughput = mul3_s(throughput, 1.0 / p_surv);
                    }
                }
                sum = add3(sum, [rad[0].max(0.0), rad[1].max(0.0), rad[2].max(0.0)]);
            }

            let inv_s = params.exposure_scale / (params.samples_per_dispatch as f32);
            let mean = mul3_s(sum, inv_s);
            let px_idx = (py * w + px) as usize;
            hdr[px_idx] = [mean[0], mean[1], mean[2], 1.0];

            let disp = match (params.tone_map, lut) {
                (RtToneMapMode::Lut3D, Some(l)) => {
                    let c = l.sample_trilinear(mean);
                    if l.is_display_srgb { c } else { linear_to_srgb_cpu(c) }
                }
                (RtToneMapMode::AcesFilmic, _) => linear_to_srgb_cpu(aces_filmic_cpu(mean)),
                _ => linear_to_srgb_cpu(mean),
            };
            display_rgba8.push((disp[0].clamp(0.0, 1.0) * 255.0).round() as u8);
            display_rgba8.push((disp[1].clamp(0.0, 1.0) * 255.0).round() as u8);
            display_rgba8.push((disp[2].clamp(0.0, 1.0) * 255.0).round() as u8);
            display_rgba8.push(255);
        }
    }

    let elapsed_s = t0.elapsed().as_secs_f64();
    let wall_ms = elapsed_s * 1e3;
    let mrays_per_sec = (total_rays as f64 / 1e6) / elapsed_s.max(1e-9);

    Ok(RtRenderOutput {
        width: w,
        height: h,
        total_samples: params.samples_per_dispatch,
        total_rays,
        wall_ms,
        mrays_per_sec,
        display_rgba8,
        hdr_rgba32f: if params.readback_hdr { Some(hdr) } else { None },
    })
}

/// Computes RGB RMSE and max absolute difference across two `RGBA32F` buffers.
#[must_use]
pub fn compute_rmse_hdr(a: &[[f32; 4]], b: &[[f32; 4]]) -> (f64, f64) {
    let mut sq = 0.0_f64;
    let mut max_abs = 0.0_f64;
    let mut n = 0_usize;
    for (pa, pb) in a.iter().zip(b.iter()) {
        for ch in 0..3 {
            let e = (f64::from(pa[ch]) - f64::from(pb[ch])).abs();
            max_abs = max_abs.max(e);
            sq += e * e;
            n += 1;
        }
    }
    let rmse = if n > 0 { (sq / (n as f64)).sqrt() } else { 0.0 };
    (rmse, max_abs)
}

/// Computes normalized `[0, 1]` RMSE and worst channel byte diff across two `RGBA8` buffers.
#[must_use]
pub fn compute_rmse_rgba8(a: &[u8], b: &[u8]) -> (f64, u8) {
    let mut sq = 0.0_f64;
    let mut worst = 0_u8;
    let mut n = 0_usize;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        for ch in 0..3 {
            let d_u8 = pa[ch].abs_diff(pb[ch]);
            worst = worst.max(d_u8);
            let e = f64::from(d_u8) / 255.0;
            sq += e * e;
            n += 1;
        }
    }
    let rmse = if n > 0 { (sq / (n as f64)).sqrt() } else { 0.0 };
    (rmse, worst)
}

fn linear_to_srgb_ch_cpu(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn linear_to_srgb_cpu(rgb: [f32; 3]) -> [f32; 3] {
    [
        linear_to_srgb_ch_cpu(rgb[0]),
        linear_to_srgb_ch_cpu(rgb[1]),
        linear_to_srgb_ch_cpu(rgb[2]),
    ]
}

fn aces_filmic_cpu(rgb: [f32; 3]) -> [f32; 3] {
    let map = |x: f32| -> f32 {
        ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
    };
    [map(rgb[0]), map(rgb[1]), map(rgb[2])]
}

#[inline]
fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn mul3_s(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn mul3_c(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn min3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])]
}

#[inline]
fn max3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn len3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}

#[inline]
fn normalize3(a: [f32; 3]) -> [f32; 3] {
    let l = len3(a);
    if l > 1e-12 { mul3_s(a, 1.0 / l) } else { [0.0, 1.0, 0.0] }
}

#[inline]
fn reflect3(v: [f32; 3], n: [f32; 3]) -> [f32; 3] {
    sub3(v, mul3_s(n, 2.0 * dot3(v, n)))
}

#[inline]
fn refract3(uv: [f32; 3], n: [f32; 3], eta: f32) -> [f32; 3] {
    let cos_t = (-dot3(uv, n)).clamp(-1.0, 1.0);
    let r_perp = mul3_s(add3(uv, mul3_s(n, cos_t)), eta);
    let k = (1.0 - dot3(r_perp, r_perp)).max(0.0);
    add3(r_perp, mul3_s(n, -k.sqrt()))
}
