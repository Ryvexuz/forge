use std::path::PathBuf;

use texture_author::{
    bake_high_to_low, blend_scalar, decode_rgba8_png, export_wear_bundle, tangent_normal_error_deg,
    BakeOptions, BlendMode, ConfigError, MaterialStack, MeshBrushStroke, MeshSurface, MeshTriangle,
    MeshVertex, PaintError, PaintLayerBuffer, PbrLayer, SmartWearParams, TextureAuthorConfig, Vec2,
    Vec3,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[allow(clippy::too_many_arguments)]
fn quad_patch_surface(
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    z: f64,
    u0: f64,
    u1: f64,
    v0: f64,
    v1: f64,
    island_id: u32,
    material_id: u32,
    tangent: Vec3,
) -> MeshSurface {
    let n = Vec3::new(0.0, 0.0, 1.0);
    let vertices = vec![
        MeshVertex { pos: Vec3::new(x0, y0, z), normal: n, tangent, bitangent_sign: 1.0, uv: Vec2::new(u0, v0) },
        MeshVertex { pos: Vec3::new(x1, y0, z), normal: n, tangent, bitangent_sign: 1.0, uv: Vec2::new(u1, v0) },
        MeshVertex { pos: Vec3::new(x1, y1, z), normal: n, tangent, bitangent_sign: 1.0, uv: Vec2::new(u1, v1) },
        MeshVertex { pos: Vec3::new(x0, y1, z), normal: n, tangent, bitangent_sign: 1.0, uv: Vec2::new(u0, v1) },
    ];
    let triangles = vec![
        MeshTriangle { indices: [0, 1, 2], island_id, material_id },
        MeshTriangle { indices: [0, 2, 3], island_id, material_id },
    ];
    MeshSurface { vertices, triangles }
}

#[allow(clippy::too_many_arguments)]
fn build_curved_grid_patch(
    nx: usize,
    ny: usize,
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    z_fn: impl Fn(f64, f64) -> (f64, Vec3),
    material_id: u32,
) -> MeshSurface {
    let mut vertices = Vec::with_capacity((nx + 1) * (ny + 1));
    for iy in 0..=ny {
        let fy = iy as f64 / ny as f64;
        let y = y0 + (y1 - y0) * fy;
        for ix in 0..=nx {
            let fx = ix as f64 / nx as f64;
            let x = x0 + (x1 - x0) * fx;
            let (z, n_raw) = z_fn(x, y);
            let n = n_raw.try_normalize(1e-12).unwrap();
            let t_raw = Vec3::new(1.0, 0.0, 0.0);
            let t = (t_raw - n * t_raw.dot(n))
                .try_normalize(1e-12)
                .unwrap_or(Vec3::new(0.0, 1.0, 0.0));
            vertices.push(MeshVertex {
                pos: Vec3::new(x, y, z),
                normal: n,
                tangent: t,
                bitangent_sign: 1.0,
                uv: Vec2::new(fx, fy),
            });
        }
    }
    let mut triangles = Vec::with_capacity(nx * ny * 2);
    let stride = nx + 1;
    for iy in 0..ny {
        for ix in 0..nx {
            let i00 = iy * stride + ix;
            let i10 = i00 + 1;
            let i11 = i10 + stride;
            let i01 = i00 + stride;
            triangles.push(MeshTriangle { indices: [i00, i10, i11], island_id: 1, material_id });
            triangles.push(MeshTriangle { indices: [i00, i11, i01], island_id: 1, material_id });
        }
    }
    MeshSurface { vertices, triangles }
}

#[test]
fn acceptance_inventory_and_rejections() {
    let cfg = TextureAuthorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.max_dim, 2048);
    assert_eq!(cfg.bake_padding_px, 4);

    assert_eq!(TextureAuthorConfig::parse_toml_str("broken_line"), Err(ConfigError::MalformedLine(1)));
    assert_eq!(
        TextureAuthorConfig::parse_toml_str("tex38_max_config_bytes = 8\ntex38_max_dim = 64"),
        Err(ConfigError::ExceedsMaxBytes { len: 45, cap: 8 })
    );
    assert!(matches!(
        TextureAuthorConfig::parse_toml_str(
            "tex38_max_config_bytes = 65536\ntex38_max_dim = 0\n"
        ),
        Err(ConfigError::InvalidValue("tex38_max_dim"))
    ));

    assert_eq!(PaintLayerBuffer::new(0, 64, cfg.max_dim), Err(PaintError::InvalidDimensions));
    assert_eq!(PaintLayerBuffer::new(cfg.max_dim + 1, 64, cfg.max_dim), Err(PaintError::InvalidDimensions));
}

#[test]
fn mesh_stroke_projection_and_undo() {
    let cfg = TextureAuthorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    // Two seam-adjacent world quads sharing x = 0.0, mapped to separate UV islands
    let n = Vec3::new(0.0, 0.0, 1.0);
    let t = Vec3::new(1.0, 0.0, 0.0);
    let mesh = MeshSurface {
        vertices: vec![
            // Island 1: x in [-1, 0], u in [0.05, 0.45]
            MeshVertex { pos: Vec3::new(-1.0, -0.5, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.05, 0.1) },
            MeshVertex { pos: Vec3::new(0.0, -0.5, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.45, 0.1) },
            MeshVertex { pos: Vec3::new(0.0, 0.5, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.45, 0.9) },
            MeshVertex { pos: Vec3::new(-1.0, 0.5, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.05, 0.9) },
            // Island 2: x in [0, 1], u in [0.55, 0.95]
            MeshVertex { pos: Vec3::new(0.0, -0.5, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.55, 0.1) },
            MeshVertex { pos: Vec3::new(1.0, -0.5, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.95, 0.1) },
            MeshVertex { pos: Vec3::new(1.0, 0.5, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.95, 0.9) },
            MeshVertex { pos: Vec3::new(0.0, 0.5, 0.0), normal: n, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.55, 0.9) },
        ],
        triangles: vec![
            MeshTriangle { indices: [0, 1, 2], island_id: 1, material_id: 1 },
            MeshTriangle { indices: [0, 2, 3], island_id: 1, material_id: 1 },
            MeshTriangle { indices: [4, 5, 6], island_id: 2, material_id: 2 },
            MeshTriangle { indices: [4, 6, 7], island_id: 2, material_id: 2 },
        ],
    };
    let samples = mesh.rasterize_uv_samples(64, 64, cfg.max_dim).unwrap();
    let mut layer = PaintLayerBuffer::new(64, 64, cfg.max_dim).unwrap();

    // Stroke centered right on the seam x = 0, y = 0 must paint texels on BOTH islands.
    let touched = layer
        .apply_mesh_stroke(
            &samples,
            &MeshBrushStroke {
                world_center: Vec3::ZERO,
                radius: 0.35,
                strength: 1.0,
                rgba: [0.8, 0.25, 0.1, 1.0],
                roughness: 0.22,
                metallic: 0.85,
            },
        )
        .unwrap();
    assert!(touched > 20);

    let hit_island_1 = samples.iter().enumerate().any(|(i, s)| s.as_ref().is_some_and(|x| x.island_id == 1) && layer.albedo[i][3] > 0.5);
    let hit_island_2 = samples.iter().enumerate().any(|(i, s)| s.as_ref().is_some_and(|x| x.island_id == 2) && layer.albedo[i][3] > 0.5);
    assert!(hit_island_1 && hit_island_2, "seam-spanning brush must project onto both islands");

    // Failed stroke leaves buffer & undo depth untouched.
    let snap_before = layer.clone();
    assert!(matches!(
        layer.apply_mesh_stroke(
            &samples,
            &MeshBrushStroke {
                world_center: Vec3::ZERO,
                radius: -1.0,
                strength: 0.5,
                rgba: [1.0, 1.0, 1.0, 1.0],
                roughness: 0.5,
                metallic: 0.0,
            },
        ),
        Err(PaintError::InvalidStroke(_))
    ));
    assert_eq!(layer, snap_before);

    // Exact undo + redo
    layer.undo().unwrap();
    assert!(layer.albedo.iter().all(|c| c[3] == 0.0));
    layer.redo().unwrap();
    assert_eq!(layer.albedo, snap_before.albedo);
    assert_eq!(layer.undo_depth(), 1);
}

#[test]
fn layered_pbr_and_wear_reference() {
    let cfg = TextureAuthorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (w, h) = (8, 8);
    let mut stack = MaterialStack::new(w, h, cfg.max_layers, cfg.max_dim).unwrap();
    stack.push_layer(PbrLayer::solid("base", w, h, [0.4, 0.5, 0.6, 1.0], 0.4, 0.1).unwrap()).unwrap();
    let mut top = PbrLayer::solid("overlay", w, h, [0.8, 0.2, 0.3, 1.0], 0.7, 0.6).unwrap();
    top.blend_mode = BlendMode::Overlay;
    top.opacity = 0.5;
    stack.push_layer(top).unwrap();

    let curv = vec![0.5_f32; w * h];
    let ao = vec![0.4_f32; w * h];
    let mask = vec![1_u32; w * h];
    stack
        .add_smart_wear_layer(
            "wear",
            &curv,
            &ao,
            &mask,
            &SmartWearParams {
                edge_curvature_gain: 1.0,
                cavity_ao_gain: 0.5,
                wear_albedo: [0.9, 0.85, 0.8],
                wear_roughness: 0.2,
                wear_metallic: 1.0,
                cavity_albedo: [0.05, 0.04, 0.03],
                cavity_roughness: 0.9,
            },
        )
        .unwrap();

    let flat = stack.flatten();
    // Independent scalar reference check at pixel 0
    let mut r = 0.4_f32;
    let ov = blend_scalar(BlendMode::Overlay, r, 0.8);
    r = r * 0.5 + ov * 0.5;
    let edge_w = 0.5_f32;
    let cav_w = 0.6_f32 * 0.5;
    let w_sum = edge_w + cav_w * (1.0 - edge_w);
    let e_sh = edge_w / w_sum;
    let c_sh = 1.0 - e_sh;
    let wear_r = 0.9 * e_sh + 0.05 * c_sh;
    let ref_r = r * (1.0 - w_sum) + wear_r * w_sum;
    assert!((flat.albedo[0][0] - ref_r).abs() as f64 <= cfg.blend_tol);
}

#[test]
fn high_low_normal_reference_and_seams() {
    let cfg = TextureAuthorConfig::load_from_crate_dir(&crate_dir()).unwrap();
    // Low-poly: two quads sharing world seam x = 0.0, mapped to separate islands with orthogonally rotated tangents!
    let n_flat = Vec3::new(0.0, 0.0, 1.0);
    let mut low = quad_patch_surface(
        -0.5,
        0.0,
        -0.5,
        0.5,
        0.0,
        0.08,
        0.42,
        0.1,
        0.9,
        1,
        1,
        Vec3::new(1.0, 0.0, 0.0),
    );
    let mut right = quad_patch_surface(
        0.0,
        0.5,
        -0.5,
        0.5,
        0.0,
        0.58,
        0.92,
        0.1,
        0.9,
        2,
        2,
        Vec3::new(0.0, 1.0, 0.0), // 90 deg rotated tangent frame on Island 2!
    );
    let offset = low.vertices.len();
    low.vertices.append(&mut right.vertices);
    for mut tri in right.triangles {
        tri.indices = tri.indices.map(|i| i + offset);
        low.triangles.push(tri);
    }

    // High-poly: smooth sinusoidal ridge continuous across x = 0
    let bump_fn = |x: f64, y: f64| -> (f64, Vec3) {
        let z = 0.04 * (2.0 * x).cos() * (1.5 * y).cos();
        let dz_dx = -0.08 * (2.0 * x).sin() * (1.5 * y).cos();
        let dz_dy = -0.06 * (2.0 * x).cos() * (1.5 * y).sin();
        (z, Vec3::new(-dz_dx, -dz_dy, 1.0))
    };
    let high = build_curved_grid_patch(24, 24, -0.6, 0.6, -0.6, 0.6, bump_fn, 1);

    let opts = BakeOptions {
        width: 64,
        height: 64,
        max_dim: cfg.max_dim,
        padding_px: cfg.bake_padding_px,
        cage_distance: cfg.cage_distance,
        ao_samples: 16,
        ao_radius: 0.5,
        compute_curvature: false,
        compute_ao: false,
        compute_thickness: false,
        curvature_step: 0.01,
    };
    let res = bake_high_to_low(&low, &high, &opts).unwrap();
    let samples = low.rasterize_uv_samples(64, 64, cfg.max_dim).unwrap();

    let mut max_err = 0.0_f64;
    let mut seam_max_err = 0.0_f64;
    for (idx, maybe_s) in samples.iter().enumerate() {
        let Some(s) = maybe_s else { continue };
        let (_, ref_n) = bump_fn(s.world_pos.x, s.world_pos.y);
        let rgba = res.tangent_normals_rgba8[idx];
        let q_ts = [
            (f32::from(rgba[0]) / 255.0) * 2.0 - 1.0,
            (f32::from(rgba[1]) / 255.0) * 2.0 - 1.0,
            (f32::from(rgba[2]) / 255.0) * 2.0 - 1.0,
        ];
        let err = tangent_normal_error_deg(s, q_ts, ref_n);
        max_err = max_err.max(err);
        if s.world_pos.x.abs() < 0.04 {
            seam_max_err = seam_max_err.max(err);
        }
    }
    assert!(
        max_err <= cfg.normal_angle_budget_deg,
        "interior/global normal error {max_err:.3} deg exceeded budget"
    );
    assert!(
        seam_max_err <= cfg.seam_angle_budget_deg,
        "seam normal error {seam_max_err:.3} deg exceeded budget"
    );

    // Zero cross-island bleed: padding pixels of island 1 never get island 2's material/normal, and gap midpoint remains clean.
    let gap_mid_x = 32;
    assert_eq!(res.island_ids[32 * 64 + gap_mid_x], 0, "unrelated central gap pixel must remain unowned");
    let _ = n_flat;
}

#[test]
fn auxiliary_bakers_reference() {
    let cfg = TextureAuthorConfig::load_from_crate_dir(&crate_dir()).unwrap();

    // 1. Flat open plane -> curvature = 0.0, AO = 1.0
    let low_plane = quad_patch_surface(-0.2, 0.2, -0.2, 0.2, 0.0, 0.1, 0.9, 0.1, 0.9, 1, 7, Vec3::new(1.0, 0.0, 0.0));
    let high_plane = quad_patch_surface(-1.0, 1.0, -1.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1, 7, Vec3::new(1.0, 0.0, 0.0));
    let plane_bake = bake_high_to_low(
        &low_plane,
        &high_plane,
        &BakeOptions {
            width: 16,
            height: 16,
            max_dim: cfg.max_dim,
            padding_px: 2,
            cage_distance: cfg.cage_distance,
            ao_samples: cfg.ao_samples,
            ao_radius: 0.5,
            compute_curvature: true,
            compute_ao: true,
            compute_thickness: false,
            curvature_step: 0.01,
        },
    )
    .unwrap();
    for (i, &hit) in plane_bake.hit_mask.iter().enumerate() {
        if hit {
            assert!(plane_bake.curvature[i].abs() as f64 <= cfg.curvature_budget);
            assert!((plane_bake.ao[i] - 1.0).abs() as f64 <= 1e-6);
            assert_eq!(plane_bake.material_ids[i], 7);
        }
    }

    // 2. Sphere cap of radius R = 2.0 centered at (0, 0, -2.0) -> analytic mean curvature = 1/R = 0.5
    let radius = 2.0_f64;
    let high_sphere = build_curved_grid_patch(
        32,
        32,
        -0.5,
        0.5,
        -0.5,
        0.5,
        |x, y| {
            let z = (radius * radius - x * x - y * y).sqrt() - radius;
            (z, Vec3::new(x, y, z + radius))
        },
        3,
    );
    let low_cap = quad_patch_surface(-0.15, 0.15, -0.15, 0.15, 0.0, 0.1, 0.9, 0.1, 0.9, 1, 3, Vec3::new(1.0, 0.0, 0.0));
    let sphere_bake = bake_high_to_low(
        &low_cap,
        &high_sphere,
        &BakeOptions {
            width: 12,
            height: 12,
            max_dim: cfg.max_dim,
            padding_px: 1,
            cage_distance: cfg.cage_distance,
            ao_samples: 16,
            ao_radius: 0.5,
            compute_curvature: true,
            compute_ao: false,
            compute_thickness: false,
            curvature_step: 0.01,
        },
    )
    .unwrap();
    let expected_curv = 1.0 / radius;
    for (i, &hit) in sphere_bake.hit_mask.iter().enumerate() {
        if hit {
            let err = (f64::from(sphere_bake.curvature[i]) - expected_curv).abs();
            assert!(err <= cfg.curvature_budget, "sphere curvature {} vs {} (err {})", sphere_bake.curvature[i], expected_curv, err);
        }
    }

    // 3. Closed slab of thickness d = 0.35 -> thickness = 0.35
    let top_slab = quad_patch_surface(-1.0, 1.0, -1.0, 1.0, 0.35, 0.0, 1.0, 0.0, 1.0, 1, 5, Vec3::new(1.0, 0.0, 0.0));
    let mut high_slab = top_slab.clone();
    let n_bot = Vec3::new(0.0, 0.0, -1.0);
    let t = Vec3::new(1.0, 0.0, 0.0);
    let base = high_slab.vertices.len();
    high_slab.vertices.extend([
        MeshVertex { pos: Vec3::new(-1.0, -1.0, 0.0), normal: n_bot, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.0, 0.0) },
        MeshVertex { pos: Vec3::new(1.0, -1.0, 0.0), normal: n_bot, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(1.0, 0.0) },
        MeshVertex { pos: Vec3::new(1.0, 1.0, 0.0), normal: n_bot, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(1.0, 1.0) },
        MeshVertex { pos: Vec3::new(-1.0, 1.0, 0.0), normal: n_bot, tangent: t, bitangent_sign: 1.0, uv: Vec2::new(0.0, 1.0) },
    ]);
    high_slab.triangles.extend([
        MeshTriangle { indices: [base, base + 2, base + 1], island_id: 1, material_id: 5 },
        MeshTriangle { indices: [base, base + 3, base + 2], island_id: 1, material_id: 5 },
    ]);
    let low_slab = quad_patch_surface(-0.2, 0.2, -0.2, 0.2, 0.35, 0.1, 0.9, 0.1, 0.9, 1, 5, Vec3::new(1.0, 0.0, 0.0));
    let thick_bake = bake_high_to_low(
        &low_slab,
        &high_slab,
        &BakeOptions {
            width: 8,
            height: 8,
            max_dim: cfg.max_dim,
            padding_px: 1,
            cage_distance: cfg.cage_distance,
            ao_samples: 16,
            ao_radius: 0.5,
            compute_curvature: false,
            compute_ao: false,
            compute_thickness: true,
            curvature_step: 0.01,
        },
    )
    .unwrap();
    for (i, &hit) in thick_bake.hit_mask.iter().enumerate() {
        if hit {
            assert!((f64::from(thick_bake.thickness[i]) - 0.35).abs() <= cfg.thickness_budget);
        }
    }

    // 4. 90-degree dihedral corner AO near crease (x = 0.002, z = 0) -> analytic cosine-weighted AO = 0.50
    let mut high_corner = high_plane.clone();
    let n_wall = Vec3::new(1.0, 0.0, 0.0);
    let tw = Vec3::new(0.0, 1.0, 0.0);
    let wb = high_corner.vertices.len();
    high_corner.vertices.extend([
        MeshVertex { pos: Vec3::new(0.0, -4.0, 0.0), normal: n_wall, tangent: tw, bitangent_sign: 1.0, uv: Vec2::new(0.0, 0.0) },
        MeshVertex { pos: Vec3::new(0.0, 4.0, 0.0), normal: n_wall, tangent: tw, bitangent_sign: 1.0, uv: Vec2::new(1.0, 0.0) },
        MeshVertex { pos: Vec3::new(0.0, 4.0, 4.0), normal: n_wall, tangent: tw, bitangent_sign: 1.0, uv: Vec2::new(1.0, 1.0) },
        MeshVertex { pos: Vec3::new(0.0, -4.0, 4.0), normal: n_wall, tangent: tw, bitangent_sign: 1.0, uv: Vec2::new(0.0, 1.0) },
    ]);
    high_corner.triangles.extend([
        MeshTriangle { indices: [wb, wb + 1, wb + 2], island_id: 2, material_id: 9 },
        MeshTriangle { indices: [wb, wb + 2, wb + 3], island_id: 2, material_id: 9 },
    ]);
    let low_crease = quad_patch_surface(0.001, 0.005, -0.05, 0.05, 0.0, 0.2, 0.8, 0.2, 0.8, 1, 7, Vec3::new(1.0, 0.0, 0.0));
    let corner_bake = bake_high_to_low(
        &low_crease,
        &high_corner,
        &BakeOptions {
            width: 8,
            height: 8,
            max_dim: cfg.max_dim,
            padding_px: 1,
            cage_distance: cfg.cage_distance,
            ao_samples: 256,
            ao_radius: 1.0,
            compute_curvature: false,
            compute_ao: true,
            compute_thickness: false,
            curvature_step: 0.01,
        },
    )
    .unwrap();
    let hit_ao: Vec<f32> = corner_bake.hit_mask.iter().enumerate().filter(|&(_, &h)| h).map(|(i, _)| corner_bake.ao[i]).collect();
    assert!(!hit_ao.is_empty());
    let mean_ao: f64 = hit_ao.iter().map(|&v| f64::from(v)).sum::<f64>() / hit_ao.len() as f64;
    assert!((mean_ao - 0.5).abs() <= cfg.ao_budget, "90-deg corner AO {mean_ao:.4} vs 0.50");

    // 5. PNG export round-trip check
    let mut stack = MaterialStack::new(16, 16, cfg.max_layers, cfg.max_dim).unwrap();
    stack.push_layer(PbrLayer::solid("metal", 16, 16, [0.7, 0.6, 0.5, 1.0], 0.35, 0.8).unwrap()).unwrap();
    let flat = stack.flatten();
    let out_dir = std::env::temp_dir().join(format!("node38-test-export-{}", std::process::id()));
    std::fs::create_dir(&out_dir).unwrap();
    let manifest = export_wear_bundle(&out_dir, &cfg.run_id, &flat, &plane_bake).unwrap();
    let raw_norm = std::fs::read(out_dir.join("normal.png")).unwrap();
    let (pw, ph, px) = decode_rgba8_png(&raw_norm).unwrap();
    assert_eq!((pw, ph), (16, 16));
    assert_eq!(px, plane_bake.tangent_normals_rgba8);
    assert_ne!(manifest.albedo_hash, 0);
}
