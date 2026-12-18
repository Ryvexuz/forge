use std::f64::consts::PI;

use path_tracer::material::PbrMaterial;
use path_tracer::math::{Vec3, Vec3Ext};
use path_tracer::scene::Camera;
use path_tracer::studio::{
    AreaLightQuad, RichMaterial, StudioBackdrop, StudioScene, TileOutput, TileRenderParams,
    beer_lambert_transmittance, dielectric_sigma_a_from_color, render_tile_mt,
};
use path_tracer::studio_bvh::{CompactTriangle, StudioBvh};

fn black_backdrop() -> StudioBackdrop {
    StudioBackdrop {
        top_color: Vec3::ZERO,
        mid_color: Vec3::ZERO,
        bot_color: Vec3::ZERO,
        mid_y_frac: 0.5,
        floor_bounce_color: Vec3::ZERO,
    }
}

fn uniform_backdrop(color: Vec3) -> StudioBackdrop {
    StudioBackdrop {
        top_color: color,
        mid_color: color,
        bot_color: color,
        mid_y_frac: 0.5,
        floor_bounce_color: color,
    }
}

fn flat_tri(a: [f32; 3], b: [f32; 3], c: [f32; 3], material_id: u32) -> CompactTriangle {
    CompactTriangle::from_vertices_flat(a, b, c, material_id, 0).expect("valid triangle")
}

/// Quad perpendicular to Z centered at `(0, 0, z)`.
/// When `face_pos_z` is true, outward normal points along `+Z`.
fn make_quad_z(
    z: f32,
    half_w: f32,
    half_h: f32,
    face_pos_z: bool,
    material_id: u32,
) -> Vec<CompactTriangle> {
    let p0 = [-half_w, -half_h, z];
    let p1 = [half_w, -half_h, z];
    let p2 = [half_w, half_h, z];
    let p3 = [-half_w, half_h, z];
    if face_pos_z {
        vec![
            flat_tri(p0, p1, p2, material_id),
            flat_tri(p0, p2, p3, material_id),
        ]
    } else {
        vec![
            flat_tri(p0, p2, p1, material_id),
            flat_tri(p0, p3, p2, material_id),
        ]
    }
}

/// Closed axis-aligned slab spanning `x in [-half_w, half_w]`, `y in [-half_h, half_h]`,
/// `z in [z_back, z_front]` with outward-pointing CCW winding on all 6 faces.
fn make_slab_z(
    z_back: f32,
    z_front: f32,
    half_w: f32,
    half_h: f32,
    material_id: u32,
) -> Vec<CompactTriangle> {
    assert!(z_front > z_back);
    let mut tris = Vec::with_capacity(12);
    // Front (+Z) and Back (-Z)
    tris.extend(make_quad_z(z_front, half_w, half_h, true, material_id));
    tris.extend(make_quad_z(z_back, half_w, half_h, false, material_id));

    let x0 = -half_w;
    let x1 = half_w;
    let y0 = -half_h;
    let y1 = half_h;
    let z0 = z_back;
    let z1 = z_front;

    // Right (+X)
    tris.push(flat_tri(
        [x1, y0, z1],
        [x1, y0, z0],
        [x1, y1, z0],
        material_id,
    ));
    tris.push(flat_tri(
        [x1, y0, z1],
        [x1, y1, z0],
        [x1, y1, z1],
        material_id,
    ));
    // Left (-X)
    tris.push(flat_tri(
        [x0, y0, z0],
        [x0, y0, z1],
        [x0, y1, z1],
        material_id,
    ));
    tris.push(flat_tri(
        [x0, y0, z0],
        [x0, y1, z1],
        [x0, y1, z0],
        material_id,
    ));
    // Top (+Y)
    tris.push(flat_tri(
        [x0, y1, z1],
        [x1, y1, z1],
        [x1, y1, z0],
        material_id,
    ));
    tris.push(flat_tri(
        [x0, y1, z1],
        [x1, y1, z0],
        [x0, y1, z0],
        material_id,
    ));
    // Bottom (-Y)
    tris.push(flat_tri(
        [x0, y0, z0],
        [x1, y0, z0],
        [x1, y0, z1],
        material_id,
    ));
    tris.push(flat_tri(
        [x0, y0, z0],
        [x1, y0, z1],
        [x0, y0, z1],
        material_id,
    ));
    tris
}

fn build_uv_sphere(
    center: Vec3,
    radius: f64,
    stacks: usize,
    slices: usize,
    material_id: u32,
) -> Vec<CompactTriangle> {
    let mut tris = Vec::with_capacity(stacks * slices * 2);
    let vert = |i: usize, j: usize| -> ([f32; 3], [f32; 3], [f32; 2], [f32; 4]) {
        let v = (i as f64) / (stacks as f64);
        let u = (j as f64) / (slices as f64);
        let phi = v * PI;
        let theta = u * 2.0 * PI;
        let nx = phi.sin() * theta.cos();
        let ny = phi.cos();
        let nz = phi.sin() * theta.sin();
        let px = center.x + radius * nx;
        let py = center.y + radius * ny;
        let pz = center.z + radius * nz;
        let tx = -theta.sin();
        let tz = theta.cos();
        (
            [px as f32, py as f32, pz as f32],
            [nx as f32, ny as f32, nz as f32],
            [u as f32, v as f32],
            [tx as f32, 0.0, tz as f32, 1.0],
        )
    };

    for i in 0..stacks {
        for j in 0..slices {
            let (p00, n00, uv00, t00) = vert(i, j);
            let (p10, n10, uv10, t10) = vert(i + 1, j);
            let (p11, n11, uv11, t11) = vert(i + 1, j + 1);
            let (p01, n01, uv01, t01) = vert(i, j + 1);

            if i > 0 {
                tris.push(CompactTriangle {
                    v: [p00, p01, p11],
                    n: [n00, n01, n11],
                    uv: [uv00, uv01, uv11],
                    tangent: [t00, t01, t11],
                    material_id,
                    sss_group_id: 0,
                });
            }
            if i + 1 < stacks {
                tris.push(CompactTriangle {
                    v: [p00, p11, p10],
                    n: [n00, n11, n10],
                    uv: [uv00, uv11, uv10],
                    tangent: [t00, t11, t10],
                    material_id,
                    sss_group_id: 0,
                });
            }
        }
    }
    tris
}

fn default_params(w: u32, h: u32, spp: u32, max_depth: u32, seed: u64) -> TileRenderParams {
    TileRenderParams {
        full_width: w,
        full_height: h,
        tile_x: 0,
        tile_y: 0,
        tile_w: w,
        tile_h: h,
        halo_px: 0,
        spp,
        min_spp: spp,
        variance_threshold: 0.0,
        max_depth,
        sss_max_steps: 16,
        seed,
        num_threads: 2,
        denoise: false,
        ..TileRenderParams::default()
    }
}

fn mean_radiance(out: &TileOutput) -> Vec3 {
    let mut sum = Vec3::ZERO;
    for px in &out.radiance {
        sum += Vec3::new(f64::from(px[0]), f64::from(px[1]), f64::from(px[2]));
    }
    sum / (out.radiance.len().max(1) as f64)
}

fn assert_finite_and_bounded(out: &TileOutput, max_allowed: Option<f32>, label: &str) {
    for (i, px) in out.radiance.iter().enumerate() {
        for c in 0..3 {
            let v = px[c];
            assert!(
                v.is_finite(),
                "{label}: non-finite radiance at pixel {i} channel {c}: {px:?}"
            );
            assert!(
                v >= 0.0,
                "{label}: negative radiance at pixel {i} channel {c}: {px:?}"
            );
            if let Some(limit) = max_allowed {
                assert!(
                    v <= limit,
                    "{label}: energy gain at pixel {i} channel {c}: {v} > {limit} ({px:?})"
                );
            }
        }
    }
    for (i, px) in out.albedo.iter().enumerate() {
        for c in 0..3 {
            assert!(
                px[c].is_finite() && px[c] >= 0.0,
                "{label}: invalid albedo at pixel {i}: {px:?}"
            );
        }
    }
    for (i, px) in out.normal.iter().enumerate() {
        for c in 0..3 {
            assert!(
                px[c].is_finite(),
                "{label}: non-finite normal at pixel {i}: {px:?}"
            );
        }
    }
}

fn max_abs_diff(a: Vec3, b: Vec3) -> f64 {
    (a.x - b.x)
        .abs()
        .max((a.y - b.y).abs())
        .max((a.z - b.z).abs())
}

fn normal_fresnel(ior: f64) -> f64 {
    let r = (ior - 1.0) / (ior + 1.0);
    r * r
}

fn render_shadow_scene(glass_tris: Vec<CompactTriangle>, glass_mat: RichMaterial) -> Vec3 {
    // Receiver at z = 0 facing +Z; camera between receiver and glass so primary rays
    // hit receiver directly and only shadow rays cross the glass toward the area light.
    let mut tris = make_quad_z(0.0, 2.0, 2.0, true, 0);
    tris.extend(glass_tris);
    let bvh = StudioBvh::build(tris, Vec::new(), 1e3).unwrap();

    let receiver =
        RichMaterial::from_pbr(PbrMaterial::new(Vec3::ONE, 0.0, 1.0, 0.0, Vec3::ZERO).unwrap());
    let scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 0.25),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 10.0,
        },
        bvh,
        materials: vec![receiver, glass_mat],
        textures: Vec::new(),
        lights: vec![AreaLightQuad::from_center_target(
            Vec3::new(0.0, 0.0, 2.0),
            Vec3::ZERO,
            Vec3::new(0.0, 1.0, 0.0),
            0.10,
            0.10,
            Vec3::splat(20.0),
        )],
        backdrop: black_backdrop(),
        character_aabb: None,
        lights_visible_to_camera: false,
    };

    // max_depth = 1 isolates direct NEE shadow transmittance: indirect bounce hits the
    // wide glass pane (or misses into black backdrop) and terminates without adding light.
    let out = render_tile_mt(&scene, default_params(4, 4, 16, 1, 123));
    assert_finite_and_bounded(&out, None, "shadow_scene");
    mean_radiance(&out)
}

fn render_shadow_unoccluded() -> Vec3 {
    let tris = make_quad_z(0.0, 2.0, 2.0, true, 0);
    let bvh = StudioBvh::build(tris, Vec::new(), 1e3).unwrap();
    let receiver =
        RichMaterial::from_pbr(PbrMaterial::new(Vec3::ONE, 0.0, 1.0, 0.0, Vec3::ZERO).unwrap());
    let scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 0.25),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 10.0,
        },
        bvh,
        materials: vec![receiver],
        textures: Vec::new(),
        lights: vec![AreaLightQuad::from_center_target(
            Vec3::new(0.0, 0.0, 2.0),
            Vec3::ZERO,
            Vec3::new(0.0, 1.0, 0.0),
            0.10,
            0.10,
            Vec3::splat(20.0),
        )],
        backdrop: black_backdrop(),
        character_aabb: None,
        lights_visible_to_camera: false,
    };
    let out = render_tile_mt(&scene, default_params(4, 4, 16, 1, 123));
    assert_finite_and_bounded(&out, None, "shadow_unoccluded");
    mean_radiance(&out)
}

fn render_through_slab(slab_tris: Vec<CompactTriangle>, glass_mat: RichMaterial, spp: u32) -> Vec3 {
    // Wide emissive wall behind the slab; camera views slab face-on through z = 0.
    let mut tris = make_quad_z(-3.0, 4.0, 4.0, true, 0);
    tris.extend(slab_tris);
    let bvh = StudioBvh::build(tris, Vec::new(), 1e3).unwrap();

    let wall =
        RichMaterial::from_pbr(PbrMaterial::new(Vec3::ZERO, 0.0, 1.0, 0.0, Vec3::ONE).unwrap());
    let scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 1.5),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 8.0,
        },
        bvh,
        materials: vec![wall, glass_mat],
        textures: Vec::new(),
        lights: Vec::new(),
        backdrop: black_backdrop(),
        character_aabb: None,
        lights_visible_to_camera: false,
    };
    let out = render_tile_mt(&scene, default_params(4, 4, spp, 8, 777));
    assert_finite_and_bounded(&out, Some(1.0 + 1e-4), "through_slab");
    mean_radiance(&out)
}

#[test]
fn shadow_transmittance_continuous_and_monotonic_across_half() {
    let unoccluded = render_shadow_unoccluded();
    assert!(unoccluded.min_component() > 0.01);

    let tint = Vec3::new(0.80, 0.90, 1.00);
    let ior = 1.5;
    let f_r = normal_fresnel(ior);

    // 1. Single entry pane (front_face == true for shadow rays traveling +Z)
    let pane_levels = [0.0, 0.25, 0.49, 0.50, 0.51, 0.75, 1.0];
    let mut pane_vals = Vec::new();
    for &t in &pane_levels {
        let mut mat =
            RichMaterial::from_pbr(PbrMaterial::new(tint, 0.0, 0.0, 1.0, Vec3::ZERO).unwrap());
        mat.ior = ior;
        mat.transmission = t;
        let rad = render_shadow_scene(make_quad_z(0.5, 2.0, 2.0, false, 1), mat);
        pane_vals.push((t, rad));
    }

    assert_eq!(pane_vals[0].1, Vec3::ZERO, "t=0.0 must be fully opaque");
    for w in pane_vals.windows(2) {
        let (t0, r0) = w[0];
        let (t1, r1) = w[1];
        assert!(
            r1.x > r0.x && r1.y > r0.y && r1.z > r0.z,
            "single-pane shadow transmittance not strictly monotonic between {t0} ({r0:?}) and {t1} ({r1:?})"
        );
    }

    let full_pane = pane_vals.last().unwrap().1;
    // Solid dielectrics apply only Fresnel on entry (no base_color surface multiply).
    let expected_pane = unoccluded * (1.0 - f_r);
    assert!(
        max_abs_diff(full_pane, expected_pane) / expected_pane.max_component() < 5e-3,
        "full pane transmittance {full_pane:?} != expected {expected_pane:?}"
    );
    // Exact linear proportionality across 0.0..=1.0 including around 0.5
    for &(t, rad) in &pane_vals {
        let expected = full_pane * t;
        assert!(
            max_abs_diff(rad, expected) / full_pane.max_component() < 1e-4,
            "pane t={t}: got {rad:?}, expected linear {expected:?}"
        );
    }
    let step_at_half =
        (pane_vals[4].1 - pane_vals[2].1).max_component() / full_pane.max_component();
    assert!(
        (step_at_half - 0.02).abs() < 1e-3,
        "step jump detected across transmission=0.5: (0.51 - 0.49)/full = {step_at_half}"
    );

    // 2. Closed slab (entry + exit faces) across [0.0, 0.25, 0.5, 0.75, 1.0] and [0.49, 0.51]
    let d = 0.20_f64;
    let sigma_a = dielectric_sigma_a_from_color(tint);
    let mut slab_vals = Vec::new();
    for &t in &pane_levels {
        let mut mat =
            RichMaterial::from_pbr(PbrMaterial::new(tint, 0.0, 0.0, 1.0, Vec3::ZERO).unwrap());
        mat.ior = ior;
        mat.transmission = t;
        let rad = render_shadow_scene(make_slab_z(0.5, 0.5 + d as f32, 2.0, 2.0, 1), mat);
        slab_vals.push((t, rad));
    }

    assert_eq!(
        slab_vals[0].1,
        Vec3::ZERO,
        "slab t=0.0 must be fully opaque"
    );
    for w in slab_vals.windows(2) {
        let (t0, r0) = w[0];
        let (t1, r1) = w[1];
        assert!(
            r1.x > r0.x && r1.y > r0.y && r1.z > r0.z,
            "slab shadow transmittance not strictly monotonic between {t0} ({r0:?}) and {t1} ({r1:?})"
        );
    }

    let full_slab = slab_vals.last().unwrap().1;
    // Matching cpu_rt.rs: BL(d) * (1 - F)^2 with no entry base_color surface multiply.
    let expected_slab =
        unoccluded.hadamard(beer_lambert_transmittance(sigma_a, d)) * ((1.0 - f_r) * (1.0 - f_r));
    assert!(
        max_abs_diff(full_slab, expected_slab) / expected_slab.max_component() < 5e-3,
        "full slab transmittance {full_slab:?} != expected {expected_slab:?}"
    );
    for &(t, rad) in &slab_vals {
        let expected = full_slab * (t * t);
        assert!(
            max_abs_diff(rad, expected) / full_slab.max_component() < 1e-4,
            "slab t={t}: got {rad:?}, expected continuous {expected:?}"
        );
    }
    let slab_jump = (slab_vals[4].1 - slab_vals[2].1).max_component() / full_slab.max_component();
    assert!(
        (slab_jump - (0.51 * 0.51 - 0.49 * 0.49)).abs() < 1e-3,
        "slab step jump detected across transmission=0.5: {slab_jump}"
    );
}

#[test]
fn dielectric_slab_entry_exit_applies_tint_once_not_squared() {
    let base_color = Vec3::new(0.60, 0.30, 0.80);
    let squared = base_color.hadamard(base_color);
    let sigma_a = dielectric_sigma_a_from_color(base_color);
    let d_thin = 0.005_f64;
    let bl_thin = beer_lambert_transmittance(sigma_a, d_thin);
    let d_unit = 1.0_f64;
    let bl_unit = beer_lambert_transmittance(sigma_a, d_unit);

    let unoccluded = render_shadow_unoccluded();

    // 1. Shadow transmittance: solid glass applies only Fresnel on entry and Beer-Lambert
    //    on exit (matching cpu_rt.rs). At unit thickness d = 1.0, BL(1.0) == base_color
    //    (not base_color^2); at thin d = 0.005, BL(d) is nearly clear (not base_color).
    let mut mat_ior1 =
        RichMaterial::from_pbr(PbrMaterial::new(base_color, 0.0, 0.0, 1.0, Vec3::ZERO).unwrap());
    mat_ior1.ior = 1.0;
    mat_ior1.transmission = 1.0;

    let shadow_thin =
        render_shadow_scene(make_slab_z(0.5, 0.5 + d_thin as f32, 2.0, 2.0, 1), mat_ior1);
    let expected_shadow_thin = unoccluded.hadamard(bl_thin);
    let surface_tinted_shadow = unoccluded.hadamard(base_color);
    assert!(
        max_abs_diff(shadow_thin, expected_shadow_thin) / unoccluded.max_component() < 2e-3,
        "thin slab shadow {shadow_thin:?} != Beer-Lambert-only {expected_shadow_thin:?} (entry-tinted would be {surface_tinted_shadow:?})"
    );
    assert!(
        shadow_thin.y > surface_tinted_shadow.y * 2.5,
        "thin slab shadow regressed toward entry base_color multiply: {shadow_thin:?} vs {surface_tinted_shadow:?}"
    );

    let shadow_unit =
        render_shadow_scene(make_slab_z(0.5, 0.5 + d_unit as f32, 2.0, 2.0, 1), mat_ior1);
    let expected_shadow_unit = unoccluded.hadamard(bl_unit);
    let double_tinted_shadow = unoccluded.hadamard(squared);
    assert!(
        max_abs_diff(shadow_unit, expected_shadow_unit) / unoccluded.max_component() < 2e-3,
        "unit slab shadow {shadow_unit:?} != single Beer-Lambert {expected_shadow_unit:?} (double-tint would be {double_tinted_shadow:?})"
    );
    assert!(
        shadow_unit.y > double_tinted_shadow.y * 2.5,
        "unit slab shadow regressed toward double tinting: {shadow_unit:?} vs {double_tinted_shadow:?}"
    );

    // 2. Primary camera path tracing through unit and thin slabs (ior = 1.0)
    let traced_thin_ior1 = render_through_slab(
        make_slab_z(-(d_thin as f32) * 0.5, (d_thin as f32) * 0.5, 2.0, 2.0, 1),
        mat_ior1,
        32,
    );
    assert!(
        max_abs_diff(traced_thin_ior1, bl_thin) < 5e-3,
        "thin slab traced (ior=1.0) {traced_thin_ior1:?} != Beer-Lambert-only {bl_thin:?}"
    );

    let traced_unit_ior1 = render_through_slab(
        make_slab_z(-(d_unit as f32) * 0.5, (d_unit as f32) * 0.5, 2.0, 2.0, 1),
        mat_ior1,
        32,
    );
    assert!(
        max_abs_diff(traced_unit_ior1, bl_unit) < 5e-3,
        "unit slab traced (ior=1.0) {traced_unit_ior1:?} != single Beer-Lambert {bl_unit:?} (squared={squared:?})"
    );
    assert!(
        traced_unit_ior1.y > squared.y * 2.5,
        "unit slab traced (ior=1.0) regressed toward double tinting: {traced_unit_ior1:?} vs {squared:?}"
    );

    // 3. Primary camera path tracing through realistic glass slab (ior = 1.5, unit thickness)
    let mut mat_glass = mat_ior1;
    mat_glass.ior = 1.5;
    let f_r = normal_fresnel(1.5);
    let traced_glass_unit = render_through_slab(
        make_slab_z(-(d_unit as f32) * 0.5, (d_unit as f32) * 0.5, 2.0, 2.0, 1),
        mat_glass,
        512,
    );
    // Single transmission pass (1-f_r)^2; first internal double-bounce adds tiny f_r^2 term.
    let expected_glass_unit = bl_unit * ((1.0 - f_r) * (1.0 - f_r));
    let squared_glass = squared * ((1.0 - f_r) * (1.0 - f_r));
    assert!(
        max_abs_diff(traced_glass_unit, expected_glass_unit) < 0.02,
        "unit slab traced (ior=1.5) {traced_glass_unit:?} != single Beer-Lambert {expected_glass_unit:?} (squared={squared_glass:?})"
    );
    assert!(
        traced_glass_unit.y > squared_glass.y * 2.5,
        "unit glass slab green channel regressed toward double tinting: {traced_glass_unit:?} vs {squared_glass:?}"
    );
}

#[test]
fn beer_lambert_exact_thickness_scaling() {
    // Direct helper invariants matching cpu_rt.rs default dielectric_sigma_a
    assert_eq!(dielectric_sigma_a_from_color(Vec3::ONE), Vec3::ZERO);
    let color = Vec3::new(0.85, 0.45, 0.20);
    let sigma_a = dielectric_sigma_a_from_color(color);
    assert!((sigma_a.x - (-0.85_f64.ln())).abs() < 1e-12);
    assert!((sigma_a.y - (-0.45_f64.ln())).abs() < 1e-12);
    assert!((sigma_a.z - (-0.20_f64.ln())).abs() < 1e-12);
    assert!((dielectric_sigma_a_from_color(Vec3::ZERO).x - (-1e-3_f64.ln())).abs() < 1e-12);
    assert_eq!(beer_lambert_transmittance(sigma_a, 0.0), Vec3::ONE);
    let bl_prod =
        beer_lambert_transmittance(sigma_a, 0.3).hadamard(beer_lambert_transmittance(sigma_a, 0.7));
    let bl_sum = beer_lambert_transmittance(sigma_a, 1.0);
    assert!(max_abs_diff(bl_prod, bl_sum) < 1e-12);

    let thicknesses = [0.05_f64, 0.25, 0.50, 1.00];
    let unoccluded = render_shadow_unoccluded();

    // 1. Shadow transmittance Beer-Lambert scaling (ior = 1.5)
    let mut glass_mat =
        RichMaterial::from_pbr(PbrMaterial::new(color, 0.0, 0.0, 1.0, Vec3::ZERO).unwrap());
    glass_mat.ior = 1.5;
    glass_mat.transmission = 1.0;
    let f_r = normal_fresnel(1.5);

    let mut shadow_samples = Vec::new();
    for &d in &thicknesses {
        let rad = render_shadow_scene(make_slab_z(0.5, 0.5 + d as f32, 2.0, 2.0, 1), glass_mat);
        let expected = unoccluded.hadamard(beer_lambert_transmittance(sigma_a, d))
            * ((1.0 - f_r) * (1.0 - f_r));
        assert!(
            max_abs_diff(rad, expected) / expected.max_component() < 5e-3,
            "shadow Beer-Lambert mismatch at d={d}: got {rad:?}, expected {expected:?}"
        );
        shadow_samples.push((d, rad));
    }
    let (d0, s0) = shadow_samples[0];
    for &(d, sd) in &shadow_samples[1..] {
        let got_ratio = Vec3::new(sd.x / s0.x, sd.y / s0.y, sd.z / s0.z);
        let exp_ratio = beer_lambert_transmittance(sigma_a, d - d0);
        assert!(
            max_abs_diff(got_ratio, exp_ratio) < 5e-3,
            "shadow thickness ratio d={d}/d0={d0}: got {got_ratio:?}, expected exp(-sigma_a*(d-d0))={exp_ratio:?}"
        );
    }

    // 2. Primary camera path-traced Beer-Lambert scaling (ior = 1.0 exact, then ior = 1.5)
    let mut ior1_mat = glass_mat;
    ior1_mat.ior = 1.0;
    let t_d = [0.10_f64, 0.40, 0.80];
    let mut traced_ior1 = Vec::new();
    for &d in &t_d {
        let rad = render_through_slab(
            make_slab_z(-(d as f32) * 0.5, (d as f32) * 0.5, 2.0, 2.0, 1),
            ior1_mat,
            16,
        );
        let expected = beer_lambert_transmittance(sigma_a, d);
        assert!(
            max_abs_diff(rad, expected) < 2e-3,
            "traced (ior=1.0) Beer-Lambert mismatch at d={d}: got {rad:?}, expected {expected:?}"
        );
        traced_ior1.push((d, rad));
    }
    for &(d, rd) in &traced_ior1[1..] {
        let r0 = traced_ior1[0].1;
        let got_ratio = Vec3::new(rd.x / r0.x, rd.y / r0.y, rd.z / r0.z);
        let exp_ratio = beer_lambert_transmittance(sigma_a, d - t_d[0]);
        assert!(
            max_abs_diff(got_ratio, exp_ratio) < 2e-3,
            "traced (ior=1.0) thickness ratio d={d}: got {got_ratio:?}, expected {exp_ratio:?}"
        );
    }

    let mut traced_glass = Vec::new();
    for &d in &t_d {
        let rad = render_through_slab(
            make_slab_z(-(d as f32) * 0.5, (d as f32) * 0.5, 2.0, 2.0, 1),
            glass_mat,
            512,
        );
        let expected = beer_lambert_transmittance(sigma_a, d) * ((1.0 - f_r) * (1.0 - f_r));
        assert!(
            max_abs_diff(rad, expected) < 0.02,
            "traced (ior=1.5) Beer-Lambert mismatch at d={d}: got {rad:?}, expected {expected:?}"
        );
        traced_glass.push((d, rad));
    }
    let g0 = traced_glass[0].1;
    for &(d, gd) in &traced_glass[1..] {
        let got_ratio = Vec3::new(gd.x / g0.x, gd.y / g0.y, gd.z / g0.z);
        let exp_ratio = beer_lambert_transmittance(sigma_a, d - t_d[0]);
        assert!(
            max_abs_diff(got_ratio, exp_ratio) < 0.03,
            "traced (ior=1.5) thickness ratio d={d}: got {got_ratio:?}, expected {exp_ratio:?}"
        );
    }
}

#[test]
fn dielectric_and_eye_cornea_no_nan_inf_no_energy_gain() {
    // 1. Helper edge-case clamping
    let bad_sigma =
        dielectric_sigma_a_from_color(Vec3::new(f64::NAN, f64::INFINITY, f64::NEG_INFINITY));
    assert!(bad_sigma.is_finite() && bad_sigma.min_component() >= 0.0);
    let clamped_sigma = dielectric_sigma_a_from_color(Vec3::new(-5.0, 0.0, 2.5));
    assert!(clamped_sigma.is_finite() && clamped_sigma.min_component() >= 0.0);
    assert_eq!(clamped_sigma.z, 0.0);

    let bl_edge =
        beer_lambert_transmittance(Vec3::new(f64::NAN, f64::NEG_INFINITY, f64::INFINITY), 1.0);
    assert_eq!(bl_edge, Vec3::new(1.0, 1.0, 0.0));
    let bl_neg_d = beer_lambert_transmittance(Vec3::splat(2.0), -3.0);
    assert_eq!(bl_neg_d, Vec3::ONE);
    let bl_nan_d = beer_lambert_transmittance(Vec3::splat(2.0), f64::NAN);
    assert!(
        bl_nan_d.is_finite() && bl_nan_d.min_component() >= 0.0 && bl_nan_d.max_component() <= 1.0
    );
    let bl_huge = beer_lambert_transmittance(Vec3::splat(100.0), f64::INFINITY);
    assert!(
        bl_huge.is_finite() && bl_huge.min_component() >= 0.0 && bl_huge.max_component() <= 1.0
    );

    // 2. White-furnace dielectric sphere (smooth + rough) and tinted slab: no energy gain (> 1.0)
    let sphere_tris = build_uv_sphere(Vec3::ZERO, 0.35, 16, 24, 0);
    let sphere_bvh = StudioBvh::build(sphere_tris, Vec::new(), 1e3).unwrap();
    let extreme_materials = [
        ("clear_glass_smooth", 1.5, 1.0, 0.0, 1.0, Vec3::ONE, true),
        ("clear_glass_rough", 1.5, 1.0, 0.35, 1.0, Vec3::ONE, true),
        (
            "tinted_glass",
            1.52,
            1.0,
            0.05,
            1.0,
            Vec3::new(0.7, 0.3, 0.9),
            true,
        ),
        ("ior_zero", 0.0, 1.0, 0.0, 1.0, Vec3::ONE, true),
        ("ior_negative", -1.5, 1.0, 0.0, 1.0, Vec3::ONE, true),
        ("ior_nan", f64::NAN, 1.0, 0.0, 1.0, Vec3::ONE, true),
        ("ior_inf", f64::INFINITY, 1.0, 0.0, 1.0, Vec3::ONE, true),
        ("ior_extreme", 50.0, 1.0, 0.0, 1.0, Vec3::ONE, true),
        // Negative / non-finite transmission clamp to 0.0 (opaque PBR branch):
        // specular_weight = 0.0 verifies strict per-pixel <= 1.0 without pre-existing
        // glTF single-scattering grazing-angle specular energy gain in material.rs.
        ("trans_negative", 1.5, -0.5, 0.0, 0.0, Vec3::ONE, true),
        ("trans_nan", 1.5, f64::NAN, 0.0, 0.0, Vec3::ONE, true),
        ("trans_inf", 1.5, f64::INFINITY, 0.0, 0.0, Vec3::ONE, true),
        // With specular_weight = 1.0, still verify zero NaN/Inf/negative values.
        ("trans_negative_spec", 1.5, -0.5, 0.0, 1.0, Vec3::ONE, false),
        ("trans_nan_spec", 1.5, f64::NAN, 0.0, 1.0, Vec3::ONE, false),
        (
            "trans_inf_spec",
            1.5,
            f64::INFINITY,
            0.0,
            1.0,
            Vec3::ONE,
            false,
        ),
        ("trans_over_one", 1.5, 1.75, 0.0, 1.0, Vec3::ONE, true),
        (
            "bad_base_color",
            1.5,
            1.0,
            0.0,
            1.0,
            Vec3::new(-1.0, 2.0, f64::NAN),
            true,
        ),
    ];

    for (
        label,
        ior,
        transmission,
        roughness,
        specular_weight,
        base_color,
        strict_per_pixel_bound,
    ) in extreme_materials
    {
        let mut mat = RichMaterial::from_pbr(PbrMaterial {
            base_color,
            metallic: 0.0,
            roughness,
            specular_weight,
            emission: Vec3::ZERO,
        });
        mat.ior = ior;
        mat.transmission = transmission;
        let scene = StudioScene {
            camera: Camera {
                eye: Vec3::new(0.0, 0.0, 1.2),
                look_at: Vec3::ZERO,
                up: Vec3::new(0.0, 1.0, 0.0),
                fov_y_deg: 40.0,
            },
            bvh: sphere_bvh.clone(),
            materials: vec![mat],
            textures: Vec::new(),
            lights: Vec::new(),
            backdrop: uniform_backdrop(Vec3::ONE),
            character_aabb: None,
            lights_visible_to_camera: false,
        };
        let out = render_tile_mt(&scene, default_params(16, 16, 16, 8, 2026));
        let max_allowed = strict_per_pixel_bound.then_some(1.0 + 1e-4);
        assert_finite_and_bounded(&out, max_allowed, label);
    }

    // 2b. Partial transmission mixture (stochastic dielectric + opaque PBR):
    // single low-spp pixels carry diffuse/specular mixture-PDF variance, so assert
    // finite/non-negative per pixel and furnace mean <= 1.0 (no unbiased energy gain).
    let mut partial_mat = RichMaterial::from_pbr(
        PbrMaterial::new(Vec3::new(0.7, 0.3, 0.9), 0.0, 0.05, 1.0, Vec3::ZERO).unwrap(),
    );
    partial_mat.ior = 1.52;
    partial_mat.transmission = 0.85;
    let partial_scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 1.2),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 40.0,
        },
        bvh: sphere_bvh.clone(),
        materials: vec![partial_mat],
        textures: Vec::new(),
        lights: Vec::new(),
        backdrop: uniform_backdrop(Vec3::ONE),
        character_aabb: None,
        lights_visible_to_camera: false,
    };
    let partial_out = render_tile_mt(&partial_scene, default_params(16, 16, 64, 8, 2026));
    assert_finite_and_bounded(&partial_out, None, "tinted_glass_partial");
    let partial_mean = mean_radiance(&partial_out);
    assert!(
        partial_mean.max_component() <= 1.0 + 1e-4,
        "tinted_glass_partial furnace mean exceeded 1.0: {partial_mean:?}"
    );

    // 3. EyeCornea convex dome over concave iris fixture (ior = 1.376)
    let mut eye_tris = make_quad_z(-0.01, 0.03, 0.03, true, 0);
    let cornea_tris: Vec<CompactTriangle> =
        build_uv_sphere(Vec3::new(0.0, 0.0, -0.008), 0.018, 16, 24, 1)
            .into_iter()
            .filter(|t| t.v[0][2] >= -0.008 && t.v[1][2] >= -0.008 && t.v[2][2] >= -0.008)
            .collect();
    eye_tris.extend(cornea_tris);
    let eye_bvh = StudioBvh::build(eye_tris, Vec::new(), 1e3).unwrap();

    let iris_mat = RichMaterial::from_pbr(
        PbrMaterial::new(Vec3::new(0.20, 0.45, 0.72), 0.0, 0.6, 0.3, Vec3::ZERO).unwrap(),
    );
    let mut cornea_mat =
        RichMaterial::from_pbr(PbrMaterial::new(Vec3::ONE, 0.0, 0.02, 1.0, Vec3::ZERO).unwrap());
    cornea_mat.ior = 1.376;
    cornea_mat.transmission = 1.0;

    // 3a. Unit-radiance furnace check: strictly no energy gain (> 1.0) and finite everywhere
    let furnace_eye = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 0.08),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 25.0,
        },
        bvh: eye_bvh.clone(),
        materials: vec![iris_mat, cornea_mat],
        textures: Vec::new(),
        lights: Vec::new(),
        backdrop: uniform_backdrop(Vec3::ONE),
        character_aabb: None,
        lights_visible_to_camera: false,
    };
    let furnace_out = render_tile_mt(&furnace_eye, default_params(24, 24, 16, 8, 99));
    assert_finite_and_bounded(&furnace_out, Some(1.0 + 1e-4), "eye_cornea_furnace");

    // 3b. Lit softbox check: finite, non-negative, and refracts blue iris through cornea
    let mut lit_eye = furnace_eye;
    lit_eye.backdrop = StudioBackdrop::studio_cyclorama_default();
    lit_eye.lights = vec![AreaLightQuad::from_center_target(
        Vec3::new(-0.08, 0.08, 0.15),
        Vec3::ZERO,
        Vec3::new(0.0, 1.0, 0.0),
        0.12,
        0.12,
        Vec3::splat(6.0),
    )];
    let lit_out = render_tile_mt(&lit_eye, default_params(24, 24, 16, 6, 42));
    assert_finite_and_bounded(&lit_out, None, "eye_cornea_lit");
    let center = lit_out.radiance[12 * 24 + 12];
    assert!(
        center[2] > center[0] * 1.3 && center[2] > 0.05,
        "EyeCornea failed to refract blue iris: {center:?}"
    );
}

#[test]
fn unentered_back_face_pane_does_not_absorb_over_distance() {
    let tint = Vec3::new(0.60, 0.20, 0.80);
    let ior = 1.5;
    let f_r = normal_fresnel(ior);
    let mut glass_mat =
        RichMaterial::from_pbr(PbrMaterial::new(tint, 0.0, 0.0, 1.0, Vec3::ZERO).unwrap());
    glass_mat.ior = ior;
    glass_mat.transmission = 1.0;

    // 1. Shadow rays travel +Z from receiver (z = 0) toward light (z = 2).
    //    make_quad_z(..., true, 1) faces +Z, so shadow rays strike an unmatched back face.
    let unoccluded = render_shadow_unoccluded();
    let expected_shadow = unoccluded * (1.0 - f_r);
    let shadow_near = render_shadow_scene(make_quad_z(0.5, 2.0, 2.0, true, 1), glass_mat);
    let shadow_far = render_shadow_scene(make_quad_z(1.5, 2.0, 2.0, true, 1), glass_mat);
    assert!(
        max_abs_diff(shadow_near, expected_shadow) / unoccluded.max_component() < 5e-3,
        "shadow near unentered back face {shadow_near:?} != Fresnel-only {expected_shadow:?}"
    );
    assert!(
        max_abs_diff(shadow_far, expected_shadow) / unoccluded.max_component() < 5e-3,
        "shadow far unentered back face {shadow_far:?} != Fresnel-only {expected_shadow:?}"
    );
    assert!(
        max_abs_diff(shadow_near, shadow_far) / unoccluded.max_component() < 2e-3,
        "unentered back-face shadow darkened with receiver distance: near={shadow_near:?}, far={shadow_far:?}"
    );

    // 2. Primary camera rays travel -Z from eye (+Z) toward emissive wall (z = -3).
    //    make_quad_z(0.0, ..., false, 1) faces -Z, so camera rays strike an unmatched back face.
    let render_pane_from_z = |eye_z: f64, mat: RichMaterial, spp: u32| -> Vec3 {
        let mut tris = make_quad_z(-3.0, 4.0, 4.0, true, 0);
        tris.extend(make_quad_z(0.0, 4.0, 4.0, false, 1));
        let bvh = StudioBvh::build(tris, Vec::new(), 1e3).unwrap();
        let wall =
            RichMaterial::from_pbr(PbrMaterial::new(Vec3::ZERO, 0.0, 1.0, 0.0, Vec3::ONE).unwrap());
        let scene = StudioScene {
            camera: Camera {
                eye: Vec3::new(0.0, 0.0, eye_z),
                look_at: Vec3::ZERO,
                up: Vec3::new(0.0, 1.0, 0.0),
                fov_y_deg: 8.0,
            },
            bvh,
            materials: vec![wall, mat],
            textures: Vec::new(),
            lights: Vec::new(),
            backdrop: black_backdrop(),
            character_aabb: None,
            lights_visible_to_camera: false,
        };
        let out = render_tile_mt(&scene, default_params(4, 4, spp, 6, 515));
        assert_finite_and_bounded(&out, Some(1.0 + 1e-4), "unentered_back_face_camera");
        mean_radiance(&out)
    };

    let mut ior1_mat = glass_mat;
    ior1_mat.ior = 1.0;
    let cam_near_ior1 = render_pane_from_z(0.5, ior1_mat, 16);
    let cam_far_ior1 = render_pane_from_z(2.5, ior1_mat, 16);
    assert!(
        max_abs_diff(cam_near_ior1, Vec3::ONE) < 1e-3
            && max_abs_diff(cam_far_ior1, Vec3::ONE) < 1e-3,
        "unentered back-face pane (ior=1.0) absorbed over camera distance: near={cam_near_ior1:?}, far={cam_far_ior1:?}"
    );

    let expected_cam = Vec3::splat(1.0 - f_r);
    let cam_near = render_pane_from_z(0.5, glass_mat, 512);
    let cam_far = render_pane_from_z(2.5, glass_mat, 512);
    assert!(
        max_abs_diff(cam_near, expected_cam) < 0.02,
        "camera near unentered back face {cam_near:?} != Fresnel-only {expected_cam:?}"
    );
    assert!(
        max_abs_diff(cam_far, expected_cam) < 0.02,
        "camera far unentered back face {cam_far:?} != Fresnel-only {expected_cam:?}"
    );
    assert!(
        max_abs_diff(cam_near, cam_far) < 0.02,
        "unentered back-face pane darkened with camera distance: near={cam_near:?}, far={cam_far:?}"
    );
}
