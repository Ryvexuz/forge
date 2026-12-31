//! What tracing on the processor asks of a scene that is sorted for rays, and what a hit is.
//! [`TreeAccel`](crate::tree_accel::TreeAccel) is what we use; tests and measurements bring others.

use std::fmt;

use gpu::compute_rt::{GpuRtTriangle, INVALID_ID, RtInstance, RtScene};

/// Why a scene cannot be traced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccelError {
    InvalidInput(String),
    NonFiniteData(String),
}

impl fmt::Display for AccelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(what) => write!(f, "invalid scene for tracing: {what}"),
            Self::NonFiniteData(what) => write!(f, "a scene for tracing has no numbers: {what}"),
        }
    }
}

impl std::error::Error for AccelError {}

/// The nearest thing that a ray hits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuRtHit {
    pub t: f32,
    pub u: f32,
    pub v: f32,
    pub tri_idx: u32,
    /// Instance index in `RtScene::instances`, or `u32::MAX` for uninstanced world triangles.
    pub inst_idx: u32,
}

/// A scene sorted for rays.
pub trait CpuRtAccel: Send + Sync {
    fn backend_label(&self) -> &'static str;
    fn build_ms(&self) -> f64;
    fn blas_build_ms(&self) -> f64;
    fn tlas_build_ms(&self) -> f64;
    fn blas_count(&self) -> u32;
    fn instance_count(&self) -> u32;
    fn triangle_count(&self) -> usize;
    fn intersect_closest(
        &self,
        origin: [f32; 3],
        dir: [f32; 3],
        t_min: f32,
        t_max: f32,
    ) -> Option<CpuRtHit>;
    fn occluded(&self, origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> bool;
}

/// Rays that are no rays hit nothing.
#[inline]
#[must_use]
pub fn valid_ray(origin: [f32; 3], dir: [f32; 3], t_min: f32, t_max: f32) -> bool {
    origin[0].is_finite()
        && origin[1].is_finite()
        && origin[2].is_finite()
        && dir[0].is_finite()
        && dir[1].is_finite()
        && dir[2].is_finite()
        && t_min.is_finite()
        && t_max.is_finite()
        && t_min >= 0.0
        && t_max >= t_min
        && (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]) > 0.0
}

#[inline]
fn xform_point_3x4(m: &[f32; 12], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3],
        m[4] * p[0] + m[5] * p[1] + m[6] * p[2] + m[7],
        m[8] * p[0] + m[9] * p[1] + m[10] * p[2] + m[11],
    ]
}

#[inline]
fn xform_vec_3x4(m: &[f32; 12], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[4] * v[0] + m[5] * v[1] + m[6] * v[2],
        m[8] * v[0] + m[9] * v[1] + m[10] * v[2],
    ]
}

#[inline]
fn xform_normal_inv_t(gpu_inst: &gpu::compute_rt::GpuRtInstance, n: [f32; 3]) -> [f32; 3] {
    let raw = [
        gpu_inst.inv_t_row0[0] * n[0]
            + gpu_inst.inv_t_row0[1] * n[1]
            + gpu_inst.inv_t_row0[2] * n[2],
        gpu_inst.inv_t_row1[0] * n[0]
            + gpu_inst.inv_t_row1[1] * n[1]
            + gpu_inst.inv_t_row1[2] * n[2],
        gpu_inst.inv_t_row2[0] * n[0]
            + gpu_inst.inv_t_row2[1] * n[1]
            + gpu_inst.inv_t_row2[2] * n[2],
    ];
    let len = (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2]).sqrt();
    if len > 1e-12 && len.is_finite() {
        [raw[0] / len, raw[1] / len, raw[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Resolves the hit triangle (with world-space edges/normals/tangents) and material ID from a [`CpuRtHit`].
#[inline]
pub fn resolve_hit_triangle(scene: &RtScene, hit: CpuRtHit) -> (GpuRtTriangle, f32) {
    if hit.inst_idx == INVALID_ID {
        let tri = scene.direct_triangles()[hit.tri_idx as usize];
        return (tri, 1.0);
    }
    let inst: &RtInstance = &scene.instances[hit.inst_idx as usize];
    let proto = &scene.prototypes[inst.prototype_id as usize];
    let mut tri = scene.proto_triangles[proto.tri_offset as usize + hit.tri_idx as usize];
    tri.light_id = scene.instance_light_id(hit.inst_idx, hit.tri_idx);
    let gpu_inst = inst.to_gpu(proto.tri_offset);
    let det_sign = gpu_inst.inv_t_row0[3];
    tri.p0 = xform_point_3x4(&inst.transform, tri.p0);
    tri.e1 = xform_vec_3x4(&inst.transform, tri.e1);
    tri.e2 = xform_vec_3x4(&inst.transform, tri.e2);
    tri.n0 = xform_normal_inv_t(&gpu_inst, tri.n0);
    tri.n1 = xform_normal_inv_t(&gpu_inst, tri.n1);
    tri.n2 = xform_normal_inv_t(&gpu_inst, tri.n2);
    tri.t0 = xform_vec_3x4(&inst.transform, tri.t0);
    tri.t1 = xform_vec_3x4(&inst.transform, tri.t1);
    tri.t2 = xform_vec_3x4(&inst.transform, tri.t2);
    if inst.material_id != INVALID_ID {
        tri.material_id = inst.material_id;
    }
    (tri, det_sign)
}
