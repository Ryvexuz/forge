//! Procedural Cornell box, glossy/metal variants, and unit-sphere scenes.

use crate::bvh::{Bvh, BvhError, Triangle};
use crate::material::PbrMaterial;
use crate::math::Vec3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub eye: Vec3,
    pub look_at: Vec3,
    pub up: Vec3,
    pub fov_y_deg: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AreaLight {
    pub tri_indices: [usize; 2],
    pub total_area: f64,
    pub emission: Vec3,
}

#[derive(Debug, Clone)]
pub struct Scene {
    pub camera: Camera,
    pub materials: Vec<PbrMaterial>,
    pub bvh: Bvh,
    pub lights: Vec<AreaLight>,
    pub env_radiance: Vec3,
}

fn push_quad(
    tris: &mut Vec<Triangle>,
    p0: Vec3,
    p1: Vec3,
    p2: Vec3,
    p3: Vec3,
    material_id: u32,
    coord_abs_max: f64,
) -> Result<(), BvhError> {
    tris.push(Triangle::from_vertices_flat(p0, p1, p2, material_id, coord_abs_max)?);
    tris.push(Triangle::from_vertices_flat(p0, p2, p3, material_id, coord_abs_max)?);
    Ok(())
}

fn push_box(
    tris: &mut Vec<Triangle>,
    center: Vec3,
    half_ext: Vec3,
    yaw_rad: f64,
    material_id: u32,
    coord_abs_max: f64,
) -> Result<(), BvhError> {
    let (s, c) = yaw_rad.sin_cos();
    let xf = |lx: f64, ly: f64, lz: f64| -> Vec3 {
        Vec3::new(
            center.x + lx * c - lz * s,
            center.y + ly,
            center.z + lx * s + lz * c,
        )
    };
    let (hx, hy, hz) = (half_ext.x, half_ext.y, half_ext.z);
    let corners = [
        xf(-hx, -hy, -hz), // 0
        xf(hx, -hy, -hz),  // 1
        xf(hx, hy, -hz),   // 2
        xf(-hx, hy, -hz),  // 3
        xf(-hx, -hy, hz),  // 4
        xf(hx, -hy, hz),   // 5
        xf(hx, hy, hz),    // 6
        xf(-hx, hy, hz),   // 7
    ];
    // +Z front, -Z back, -X left, +X right, +Y top, -Y bottom
    push_quad(tris, corners[4], corners[5], corners[6], corners[7], material_id, coord_abs_max)?;
    push_quad(tris, corners[1], corners[0], corners[3], corners[2], material_id, coord_abs_max)?;
    push_quad(tris, corners[0], corners[4], corners[7], corners[3], material_id, coord_abs_max)?;
    push_quad(tris, corners[5], corners[1], corners[2], corners[6], material_id, coord_abs_max)?;
    push_quad(tris, corners[7], corners[6], corners[2], corners[3], material_id, coord_abs_max)?;
    push_quad(tris, corners[0], corners[1], corners[5], corners[4], material_id, coord_abs_max)?;
    Ok(())
}

/// Builds canonical Cornell box (`[0,1]^3`), either pure-diffuse or with glossy/metallic blocks.
pub fn build_cornell_box(glossy: bool, max_triangles: usize, coord_abs_max: f64) -> Result<Scene, BvhError> {
    let white = PbrMaterial::new(Vec3::new(0.73, 0.73, 0.73), 0.0, 0.9, 0.0, Vec3::ZERO)
        .map_err(|_| BvhError::NonFiniteVertex)?;
    let red = PbrMaterial::new(Vec3::new(0.65, 0.05, 0.05), 0.0, 0.9, 0.0, Vec3::ZERO)
        .map_err(|_| BvhError::NonFiniteVertex)?;
    let green = PbrMaterial::new(Vec3::new(0.12, 0.45, 0.15), 0.0, 0.9, 0.0, Vec3::ZERO)
        .map_err(|_| BvhError::NonFiniteVertex)?;
    let light_mat = PbrMaterial::new(Vec3::ZERO, 0.0, 1.0, 0.0, Vec3::new(15.0, 14.0, 12.0))
        .map_err(|_| BvhError::NonFiniteVertex)?;
    let metal_mat = if glossy {
        PbrMaterial::new(Vec3::new(0.88, 0.85, 0.80), 1.0, 0.25, 1.0, Vec3::ZERO)
    } else {
        Ok(white)
    }
    .map_err(|_| BvhError::NonFiniteVertex)?;
    let glossy_mat = if glossy {
        PbrMaterial::new(Vec3::new(0.78, 0.72, 0.65), 0.0, 0.20, 1.0, Vec3::ZERO)
    } else {
        Ok(white)
    }
    .map_err(|_| BvhError::NonFiniteVertex)?;

    let materials = vec![white, red, green, light_mat, metal_mat, glossy_mat];
    let mut tris = Vec::new();

    // Floor y = 0
    push_quad(
        &mut tris,
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(1.0, 0.0, 1.0),
        Vec3::new(1.0, 0.0, 0.0),
        0,
        coord_abs_max,
    )?;
    // Ceiling y = 1
    push_quad(
        &mut tris,
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(1.0, 1.0, 0.0),
        Vec3::new(1.0, 1.0, 1.0),
        Vec3::new(0.0, 1.0, 1.0),
        0,
        coord_abs_max,
    )?;
    // Back wall z = 0
    push_quad(
        &mut tris,
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(1.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        0,
        coord_abs_max,
    )?;
    // Left wall x = 0 (Red)
    push_quad(
        &mut tris,
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 1.0, 1.0),
        1,
        coord_abs_max,
    )?;
    // Right wall x = 1 (Green)
    push_quad(
        &mut tris,
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 1.0),
        Vec3::new(1.0, 1.0, 1.0),
        Vec3::new(1.0, 1.0, 0.0),
        2,
        coord_abs_max,
    )?;

    // Area light quad on ceiling y = 0.998
    let l_idx = tris.len();
    push_quad(
        &mut tris,
        Vec3::new(0.32, 0.998, 0.32),
        Vec3::new(0.68, 0.998, 0.32),
        Vec3::new(0.68, 0.998, 0.68),
        Vec3::new(0.32, 0.998, 0.68),
        3,
        coord_abs_max,
    )?;
    let light_area = tris[l_idx].area() + tris[l_idx + 1].area();

    // Tall box (left-back) & short box (right-front)
    push_box(
        &mut tris,
        Vec3::new(0.33, 0.30, 0.36),
        Vec3::new(0.14, 0.30, 0.14),
        0.28,
        4,
        coord_abs_max,
    )?;
    push_box(
        &mut tris,
        Vec3::new(0.67, 0.16, 0.63),
        Vec3::new(0.14, 0.16, 0.14),
        -0.31,
        5,
        coord_abs_max,
    )?;

    let bvh = Bvh::build(tris, max_triangles, coord_abs_max)?;
    Ok(Scene {
        camera: Camera {
            eye: Vec3::new(0.5, 0.5, 2.05),
            look_at: Vec3::new(0.5, 0.5, 0.0),
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 39.5,
        },
        materials,
        bvh,
        lights: vec![AreaLight {
            tri_indices: [l_idx, l_idx + 1],
            total_area: light_area,
            emission: Vec3::new(15.0, 14.0, 12.0),
        }],
        env_radiance: Vec3::ZERO,
    })
}

/// Builds a closed-form diffuse white-furnace scene (uniform unit sky + sphere/quad albedo 1.0).
pub fn build_white_furnace_plane(max_triangles: usize, coord_abs_max: f64) -> Result<Scene, BvhError> {
    let white = PbrMaterial::new(Vec3::ONE, 0.0, 1.0, 0.0, Vec3::ZERO)
        .map_err(|_| BvhError::NonFiniteVertex)?;
    let mut tris = Vec::new();
    push_quad(
        &mut tris,
        Vec3::new(-10.0, 0.0, -10.0),
        Vec3::new(-10.0, 0.0, 10.0),
        Vec3::new(10.0, 0.0, 10.0),
        Vec3::new(10.0, 0.0, -10.0),
        0,
        coord_abs_max,
    )?;
    let bvh = Bvh::build(tris, max_triangles, coord_abs_max)?;
    Ok(Scene {
        camera: Camera {
            eye: Vec3::new(0.0, 2.0, 0.0),
            look_at: Vec3::new(0.0, 0.0, 0.0),
            up: Vec3::new(0.0, 0.0, -1.0),
            fov_y_deg: 45.0,
        },
        materials: vec![white],
        bvh,
        lights: Vec::new(),
        env_radiance: Vec3::ONE,
    })
}

/// Builds a single lit flat material swatch under matched directional/point illumination.
pub fn build_swatch_scene(material: PbrMaterial, max_triangles: usize, coord_abs_max: f64) -> Result<Scene, BvhError> {
    let light_mat = PbrMaterial::new(Vec3::ZERO, 0.0, 1.0, 0.0, Vec3::new(18.0, 18.0, 18.0))
        .map_err(|_| BvhError::NonFiniteVertex)?;
    let mut tris = Vec::new();
    // Swatch card in z = 0 plane, facing +Z
    push_quad(
        &mut tris,
        Vec3::new(-1.0, -1.0, 0.0),
        Vec3::new(1.0, -1.0, 0.0),
        Vec3::new(1.0, 1.0, 0.0),
        Vec3::new(-1.0, 1.0, 0.0),
        0,
        coord_abs_max,
    )?;
    let l_idx = tris.len();
    // Small overhead-front rectangular emitter matching direct lighting setup
    push_quad(
        &mut tris,
        Vec3::new(0.55, 1.35, 2.0),
        Vec3::new(1.05, 1.35, 2.0),
        Vec3::new(1.05, 1.85, 2.0),
        Vec3::new(0.55, 1.85, 2.0),
        1,
        coord_abs_max,
    )?;
    let light_area = tris[l_idx].area() + tris[l_idx + 1].area();
    let bvh = Bvh::build(tris, max_triangles, coord_abs_max)?;
    Ok(Scene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 2.6),
            look_at: Vec3::new(0.0, 0.0, 0.0),
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 36.0,
        },
        materials: vec![material, light_mat],
        bvh,
        lights: vec![AreaLight {
            tri_indices: [l_idx, l_idx + 1],
            total_area: light_area,
            emission: Vec3::new(18.0, 18.0, 18.0),
        }],
        env_radiance: Vec3::splat(0.18),
    })
}
