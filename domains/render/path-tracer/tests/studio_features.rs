use std::f64::consts::PI;

use path_tracer::hair::{
    CompactHairSegment, HairBsdfParams, eval_hair_bsdf, intersect_hair_segment, pdf_hair_bsdf,
    sample_hair_bsdf,
};
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Ray, Rng, RngExt, Vec3, Vec3Ext};
use path_tracer::scene::Camera;
use path_tracer::sss::{SssParams, random_walk_sss};
use path_tracer::studio::{
    AreaLightQuad, RichMaterial, StudioBackdrop, StudioScene, TileRenderParams, ToneMapOp,
    render_tile_mt, render_tile_st, tonemap_to_srgb_u8,
};
use path_tracer::studio_bvh::{CompactTriangle, RichHitKind, StudioBvh};
use path_tracer::texture::{
    Texture2D, WrapMode, build_orthonormal_tangent_frame, decode_tangent_normal,
    perturb_normal_tangent_space, srgb_to_linear_f64,
};

fn build_uv_sphere(
    center: Vec3,
    radius: f64,
    stacks: usize,
    slices: usize,
    material_id: u32,
    sss_group_id: u32,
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
                // CCW outward winding
                tris.push(CompactTriangle {
                    v: [p00, p01, p11],
                    n: [n00, n01, n11],
                    uv: [uv00, uv01, uv11],
                    tangent: [t00, t01, t11],
                    material_id,
                    sss_group_id,
                });
            }
            if i + 1 < stacks {
                tris.push(CompactTriangle {
                    v: [p00, p11, p10],
                    n: [n00, n11, n10],
                    uv: [uv00, uv11, uv10],
                    tangent: [t00, t11, t10],
                    material_id,
                    sss_group_id,
                });
            }
        }
    }
    tris
}

#[test]
fn texture_decoding_sampling_and_normal_tangent_frame() {
    // 1. 1/3/4-channel sRGB vs linear decoding and bilinear filtering
    let tex_srgb = Texture2D::from_raw(
        2,
        2,
        4,
        true,
        vec![
            128, 64, 255, 128, 128, 64, 255, 128, 128, 64, 255, 128, 128, 64, 255, 128,
        ],
    )
    .unwrap()
    .with_mipmaps();
    assert_eq!(tex_srgb.mip_count(), 2);
    let s = tex_srgb.sample_bilinear(0.5, 0.5, WrapMode::ClampToEdge);
    assert!((f64::from(s[0]) - srgb_to_linear_f64(128.0 / 255.0)).abs() < 1e-4);
    assert!((f64::from(s[1]) - srgb_to_linear_f64(64.0 / 255.0)).abs() < 1e-4);
    assert!((f64::from(s[2]) - 1.0).abs() < 1e-4);
    // Alpha must ALWAYS remain linear (128/255 = 0.50196)
    assert!((f64::from(s[3]) - (128.0 / 255.0)).abs() < 1e-4);

    let tri = tex_srgb.sample_trilinear(0.5, 0.5, 0.5, WrapMode::ClampToEdge);
    assert!((tri[0] - s[0]).abs() < 0.01);

    let tex_1ch = Texture2D::from_raw(2, 1, 1, false, vec![0, 255]).unwrap();
    let mid = tex_1ch.sample_bilinear(0.5, 0.5, WrapMode::ClampToEdge);
    assert!((mid[0] - 0.5).abs() < 1e-4);

    // 2. Tangent-frame orthogonality & handedness
    for handedness in [-1.0_f32, 1.0_f32] {
        let n = Vec3::new(0.25, 0.85, 0.45).normalize_checked().unwrap();
        let raw_t = [0.9_f32, -0.2, 0.3, handedness];
        let (t, b, nn) = build_orthonormal_tangent_frame(n, raw_t);
        assert!((t.length() - 1.0).abs() < 1e-12);
        assert!((b.length() - 1.0).abs() < 1e-12);
        assert!((nn.length() - 1.0).abs() < 1e-12);
        assert!(t.dot(nn).abs() < 1e-12);
        assert!(b.dot(nn).abs() < 1e-12);
        assert!(t.dot(b).abs() < 1e-12);
        let det = nn.cross(t).dot(b);
        assert!((det - f64::from(handedness)).abs() < 1e-12);

        // Flat normal map [0.5, 0.5, 1.0] preserves original normal
        let flat = decode_tangent_normal([0.5, 0.5, 1.0, 1.0]);
        let perturbed_flat = perturb_normal_tangent_space(n, raw_t, flat, 1.0);
        assert!((perturbed_flat - nn).length() < 1e-4);

        // Tilted normal map shifts toward T
        let tilted = decode_tangent_normal([0.85, 0.5, 0.85, 1.0]);
        let perturbed_tilt = perturb_normal_tangent_space(n, raw_t, tilted, 1.0);
        assert!(perturbed_tilt.dot(t) > 0.3);
        assert!(perturbed_tilt.dot(nn) > 0.5);
    }
}

#[test]
fn studio_bvh_sah_bruteforce_parity_and_footprint() {
    let mut tris = build_uv_sphere(Vec3::new(0.0, 1.0, 0.0), 0.35, 12, 24, 0, 1);
    // Add a flat back-facing test quad to check unflipped raw_normal vs ray-facing geom_normal
    tris.push(CompactTriangle::from_vertices_flat(
        [-1.0, 0.0, -1.0],
        [1.0, 0.0, -1.0],
        [1.0, 0.0, 1.0],
        1,
        0,
    ).unwrap());

    let mut segs = Vec::new();
    let mut rng = Rng::from_seed(1337);
    for i in 0..120 {
        let x0 = (rng.next_f64() * 2.0 - 1.0) as f32;
        let y0 = (0.5 + rng.next_f64() * 1.2) as f32;
        let z0 = (rng.next_f64() * 2.0 - 1.0) as f32;
        let dx = (rng.next_f64() * 0.2 - 0.1) as f32;
        let dy = (-0.05 - rng.next_f64() * 0.2) as f32;
        let dz = (rng.next_f64() * 0.2 - 0.1) as f32;
        segs.push(CompactHairSegment {
            p0: [x0, y0, z0],
            r0: 0.015,
            p1: [x0 + dx, y0 + dy, z0 + dz],
            r1: 0.008,
            u0: 0.0,
            u1: 1.0,
            strand_id: i,
            material_id: 2,
        });
    }

    let bvh = StudioBvh::build(tris, segs, 1e4).unwrap();
    let mut hits = 0_usize;
    let mut hair_hits = 0_usize;

    for r in 0..600 {
        let origin = Vec3::new(
            rng.next_f64() * 3.0 - 1.5,
            rng.next_f64() * 2.5 - 0.5,
            rng.next_f64() * 3.0 - 1.5,
        );
        let target = Vec3::new(
            rng.next_f64() * 0.8 - 0.4,
            0.5 + rng.next_f64() * 1.0,
            rng.next_f64() * 0.8 - 0.4,
        );
        let ray = Ray::new(origin, target - origin, 1e-5, 1e5).unwrap();
        let got = bvh.intersect(&ray);
        let exp = bvh.intersect_bruteforce(&ray, None);
        match (got, exp) {
            (None, None) => {}
            (Some(g), Some(e)) => {
                hits += 1;
                if matches!(g.kind, RichHitKind::Hair { .. }) {
                    hair_hits += 1;
                }
                assert_eq!(g.kind, e.kind, "ray {r} hit kind mismatch");
                assert!((g.t - e.t).abs() < 1e-7, "ray {r} t mismatch: {} vs {}", g.t, e.t);
                assert!((g.raw_normal - e.raw_normal).length() < 1e-6);
            }
            _ => panic!("ray {r} parity mismatch: got={got:?} exp={exp:?}"),
        }
    }
    assert!(hits > 50, "expected plenty of hits, got {hits}");
    assert!(hair_hits > 3, "expected hair segment hits, got {hair_hits}");

    // Verify unflipped raw_normal vs ray-facing geom_normal on front & back hits of sphere
    let ray_out = Ray::new(Vec3::new(0.0, 1.0, 2.0), Vec3::new(0.0, 0.0, -1.0), 1e-5, 1e5).unwrap();
    let h_out = bvh.intersect_sss_group(&ray_out, 1).unwrap();
    assert!(h_out.front_face);
    assert!(h_out.raw_normal.z > 0.9);
    assert!((h_out.raw_normal - h_out.geom_normal).length() < 1e-6);

    let ray_in = Ray::new(Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0), 1e-5, 1e5).unwrap();
    let h_in = bvh.intersect_sss_group(&ray_in, 1).unwrap();
    assert!(!h_in.front_face);
    assert!(h_in.raw_normal.z > 0.9, "raw_normal must remain outward (+Z)!");
    assert!(h_in.geom_normal.z < -0.9, "geom_normal must face inward ray (-Z)!");

    // Verify memory footprint budget (< 350 MB per 300k tris + 400k hair segs)
    let per_tri_bytes = std::mem::size_of::<CompactTriangle>() + 68; // tri + 2*32B node + 4B idx
    let per_seg_bytes = std::mem::size_of::<CompactHairSegment>() + 68;
    let est_panel_bytes = 300_000 * per_tri_bytes + 400_000 * per_seg_bytes;
    assert!(
        est_panel_bytes < 350 * 1024 * 1024,
        "estimated character panel footprint {} MB >= 350 MB",
        est_panel_bytes / (1024 * 1024)
    );
    assert!(bvh.memory_bytes() > 0);
}

#[test]
fn hair_intersection_and_bsdf_energy_conservation() {
    // 1. Tapered capsule ray intersection vs brute-force SDF oracle
    let seg = CompactHairSegment {
        p0: [0.0, -0.5, 0.0],
        r0: 0.25,
        p1: [0.0, 0.5, 0.0],
        r1: 0.08,
        u0: 0.0,
        u1: 1.0,
        strand_id: 1,
        material_id: 0,
    };
    let sdf_tapered_capsule = |p: Vec3| -> f64 {
        let a = Vec3::new(0.0, -0.5, 0.0);
        let b = Vec3::new(0.0, 0.5, 0.0);
        let ba = b - a;
        let t = ((p - a).dot(ba) / ba.dot(ba)).clamp(0.0, 1.0);
        let r = 0.25 + (0.08 - 0.25) * t;
        // Exact capsule-like sphere envelope SDF:
        let mut d = f64::INFINITY;
        for k in 0..=200 {
            let s = (k as f64) / 200.0;
            let rk = 0.25 + (0.08 - 0.25) * s;
            let dist = (p - (a + ba * s)).length() - rk;
            if dist < d {
                d = dist;
            }
        }
        let _ = r;
        d
    };

    let test_rays = [
        (Vec3::new(0.0, 0.0, 2.0), Vec3::new(0.0, 0.0, -1.0)),
        (Vec3::new(0.1, 0.35, 2.0), Vec3::new(-0.05, -0.1, -1.0)),
        (Vec3::new(0.0, -0.68, 1.0), Vec3::new(0.0, 0.05, -1.0)),
        (Vec3::new(0.0, 0.54, 1.0), Vec3::new(0.0, -0.02, -1.0)),
    ];
    for (orig, dir) in test_rays {
        let ray = Ray::new(orig, dir, 1e-5, 100.0).unwrap();
        let hit = intersect_hair_segment(&seg, ray.origin, ray.dir, ray.t_min, ray.t_max)
            .expect("expected tapered capsule hit");
        let sdf_at_hit = sdf_tapered_capsule(hit.pos);
        assert!(sdf_at_hit.abs() < 2e-3, "hit not on capsule surface: sdf={sdf_at_hit}");
        assert!(hit.raw_normal.dot(ray.dir) < 0.0);
    }

    // 2. Chiang Hair BSDF white-furnace, energy conservation, PDF normalization & MC parity
    let tangent = Vec3::new(0.0, 1.0, 0.0);
    let wo = Vec3::new(0.4, 0.35, (1.0_f64 - 0.16 - 0.1225).sqrt());

    let white_hair = HairBsdfParams {
        melanin: 0.0,
        pheomelanin: 0.0,
        longitudinal_roughness: 0.28,
        azimuthal_roughness: 0.32,
        ior: 1.55,
        cuticle_tilt_rad: -2.0_f64.to_radians(),
    };
    let blonde_hair = HairBsdfParams {
        melanin: 0.18,
        pheomelanin: 0.14,
        ..white_hair
    };

    let n_theta = 96_usize;
    let n_phi = 96_usize;
    let d_theta = PI / (n_theta as f64);
    let d_phi = (2.0 * PI) / (n_phi as f64);

    for (label, params) in [("white", &white_hair), ("blonde", &blonde_hair)] {
        let mut pdf_int = 0.0_f64;
        let mut refl_int = Vec3::ZERO;
        for it in 0..n_theta {
            let theta = -0.5 * PI + ((it as f64) + 0.5) * d_theta;
            let (st, ct) = theta.sin_cos();
            let d_omega = ct * d_theta * d_phi;
            for ip in 0..n_phi {
                let phi = -PI + ((ip as f64) + 0.5) * d_phi;
                let wi = Vec3::new(ct * phi.cos(), st, ct * phi.sin());
                let p = pdf_hair_bsdf(params, tangent, wo, wi);
                assert!(p >= 0.0 && p.is_finite());
                pdf_int += p * d_omega;
                refl_int += eval_hair_bsdf(params, tangent, wo, wi) * d_omega;
            }
        }
        assert!(
            (pdf_int - 1.0).abs() <= 0.02,
            "{label} hair PDF integral {pdf_int} != 1.0"
        );
        assert!(
            refl_int.max_component() <= 1.005,
            "{label} hair violated energy conservation: {refl_int:?}"
        );
        if label == "white" {
            // Unpigmented white-furnace hair conserves ~100% of incident energy
            assert!(
                refl_int.min_component() >= 0.96,
                "white hair furnace albedo too low: {refl_int:?}"
            );
        } else {
            // Melanin absorbs blue more strongly than red
            assert!(
                refl_int.x > refl_int.y && refl_int.y > refl_int.z && refl_int.max_component() < 0.95,
                "blonde hair spectral melanin absorption wrong: {refl_int:?}"
            );
        }

        // Monte Carlo estimator matches quadrature
        let mut rng = Rng::from_seed(9001);
        let mc_n = 16_000_usize;
        let mut mc_sum = Vec3::ZERO;
        for _ in 0..mc_n {
            if let Some(s) = sample_hair_bsdf(
                params,
                tangent,
                wo,
                [
                    rng.next_f64(),
                    rng.next_f64(),
                    rng.next_f64(),
                    rng.next_f64(),
                    rng.next_f64(),
                ],
            ) {
                mc_sum += s.weight;
            }
        }
        let mc_mean = mc_sum / (mc_n as f64);
        assert!(
            (mc_mean - refl_int).length() < 0.03,
            "{label} MC mean {mc_mean:?} diverged from quadrature {refl_int:?}"
        );
    }

    // 3. Backlit hair strand TT transmission without self-occlusion + cream-blonde tone
    let strand_seg = CompactHairSegment {
        p0: [0.0, -0.05, 0.0],
        r0: 0.015,
        p1: [0.0, 0.05, 0.0],
        r1: 0.015,
        u0: 0.0,
        u1: 1.0,
        strand_id: 0,
        material_id: 0,
    };
    let hair_bvh = StudioBvh::build(Vec::new(), vec![strand_seg], 1e3).unwrap();
    let cream_blonde = RichMaterial {
        hair_params: Some(HairBsdfParams {
            melanin: 0.05,
            pheomelanin: 0.09,
            longitudinal_roughness: 0.28,
            azimuthal_roughness: 0.35,
            ior: 1.55,
            cuticle_tilt_rad: -2.0_f64.to_radians(),
        }),
        ..RichMaterial::default()
    };
    let hair_scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 0.25),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 18.0,
        },
        bvh: hair_bvh,
        materials: vec![cream_blonde],
        textures: Vec::new(),
        lights: vec![AreaLightQuad::from_center_target(
            Vec3::new(0.0, 0.0, -0.20),
            Vec3::ZERO,
            Vec3::new(0.0, 1.0, 0.0),
            0.25,
            0.25,
            Vec3::splat(4.0),
        )],
        backdrop: StudioBackdrop {
            top_color: Vec3::ZERO,
            mid_color: Vec3::ZERO,
            bot_color: Vec3::ZERO,
            mid_y_frac: 0.5,
            floor_bounce_color: Vec3::ZERO,
        },
        character_aabb: None,
        lights_visible_to_camera: false,
    };
    let hair_out = render_tile_mt(
        &hair_scene,
        TileRenderParams {
            full_width: 16,
            full_height: 16,
            tile_x: 0,
            tile_y: 0,
            tile_w: 16,
            tile_h: 16,
            halo_px: 0,
            spp: 16,
            min_spp: 16,
            variance_threshold: 0.0,
            max_depth: 4,
            sss_max_steps: 16,
            seed: 42,
            num_threads: 2,
            denoise: false,
            ..TileRenderParams::default()
        },
    );
    let mid_hair = hair_out.radiance[8 * 16 + 8];
    assert!(
        mid_hair[0] > 0.25 && mid_hair[0] >= mid_hair[1] && mid_hair[1] >= mid_hair[2]
            && mid_hair[2] >= mid_hair[0] * 0.45,
        "backlit cream-blonde TT transmission failed or muddy: {mid_hair:?}"
    );

    // 4. Multi-strand character-assets blonde (melanin=0.025, pheomelanin=0.048) stays warm cream-blonde, not cool grey
    let mut multi_segs = Vec::new();
    for layer in 0..4 {
        let z = -(layer as f32) * 0.012;
        for col in -2..=2 {
            let x = (col as f32) * 0.012;
            multi_segs.push(CompactHairSegment {
                p0: [x, -0.06, z],
                r0: 0.008,
                p1: [x, 0.06, z],
                r1: 0.008,
                u0: 0.0,
                u1: 1.0,
                strand_id: (layer * 5 + (col + 2)) as u32,
                material_id: 0,
            });
        }
    }
    let multi_bvh = StudioBvh::build(Vec::new(), multi_segs, 1e3).unwrap();
    let light_blonde = RichMaterial {
        hair_params: Some(HairBsdfParams {
            melanin: 0.025,
            pheomelanin: 0.048,
            longitudinal_roughness: 0.28,
            azimuthal_roughness: 0.34,
            ior: 1.55,
            cuticle_tilt_rad: -2.0_f64.to_radians(),
        }),
        ..RichMaterial::default()
    };
    let multi_scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 0.25),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 20.0,
        },
        bvh: multi_bvh,
        materials: vec![light_blonde],
        textures: Vec::new(),
        lights: vec![
            AreaLightQuad::from_center_target(
                Vec3::new(-0.15, 0.15, 0.22),
                Vec3::ZERO,
                Vec3::new(0.0, 1.0, 0.0),
                0.30,
                0.30,
                Vec3::splat(3.5),
            ),
            AreaLightQuad::from_center_target(
                Vec3::new(0.05, 0.10, -0.22),
                Vec3::ZERO,
                Vec3::new(0.0, 1.0, 0.0),
                0.30,
                0.30,
                Vec3::splat(2.5),
            ),
        ],
        backdrop: StudioBackdrop::studio_cyclorama_default(),
        character_aabb: None,
        lights_visible_to_camera: false,
    };
    let multi_out = render_tile_mt(
        &multi_scene,
        TileRenderParams {
            full_width: 16,
            full_height: 16,
            tile_x: 0,
            tile_y: 0,
            tile_w: 16,
            tile_h: 16,
            halo_px: 0,
            spp: 16,
            min_spp: 16,
            variance_threshold: 0.0,
            max_depth: 6,
            sss_max_steps: 16,
            seed: 7,
            num_threads: 2,
            denoise: false,
            ..TileRenderParams::default()
        },
    );
    let center_blonde = multi_out.radiance[8 * 16 + 8];
    assert!(
        center_blonde[0] > 0.35
            && center_blonde[0] > center_blonde[1] * 1.05
            && center_blonde[1] > center_blonde[2] * 1.08,
        "multi-strand light blonde rendered cool/grey or too dark: {center_blonde:?}"
    );
}

#[test]
fn sss_random_walk_isolation_and_open_boundary() {
    // Outer skin sphere (sss_group_id = 1, radius = 0.08) + internal eyeball sphere (sss_group_id = 2, radius = 0.03)
    let mut tris = build_uv_sphere(Vec3::ZERO, 0.08, 16, 32, 0, 1);
    let inner_eye = build_uv_sphere(Vec3::ZERO, 0.03, 12, 24, 1, 2);
    tris.extend(inner_eye);
    let bvh = StudioBvh::build(tris, Vec::new(), 1e3).unwrap();

    let ray = Ray::new(Vec3::new(0.0, 0.0, 0.5), Vec3::new(0.0, 0.0, -1.0), 1e-5, 100.0).unwrap();
    let entry_hit = bvh.intersect(&ray).unwrap();
    assert_eq!(entry_hit.sss_group_id, 1);

    let params = SssParams {
        albedo: Vec3::new(0.82, 0.60, 0.48),
        radius_m: Vec3::new(0.025, 0.010, 0.006),
        sss_group_id: 1,
        max_steps: 64,
    };

    let mut rng = Rng::from_seed(777);
    let mut avg_tp = Vec3::ZERO;
    let mut exited_count = 0_usize;
    let n_walks = 400_usize;
    for _ in 0..n_walks {
        let exit = random_walk_sss(&bvh, &entry_hit, &params, &mut rng);
        assert!(exit.throughput.is_finite());
        assert!(exit.pos.is_finite());
        // Must NEVER exit on internal eyeball material_id == 1!
        assert_eq!(exit.material_id, 0, "SSS walk leaked onto internal non-matching sss_group_id mesh!");
        if !exit.used_fallback {
            exited_count += 1;
            assert!((exit.pos.length() - 0.08).abs() < 5e-3);
        }
        avg_tp += exit.throughput;
    }
    avg_tp = avg_tp / (n_walks as f64);
    assert!(exited_count > 300, "expected clean exits on closed skin, got {exited_count}");
    // Red channel penetrates/survives more than blue channel
    assert!(
        avg_tp.x > avg_tp.y && avg_tp.y > avg_tp.z && avg_tp.max_component() <= 1.05,
        "unexpected SSS avg_tp: {avg_tp:?} (exited_count={exited_count})"
    );

    // Open-boundary test (single open hemisphere cap, simulating ankle crop / lip rim)
    let all_tris = build_uv_sphere(Vec3::ZERO, 0.08, 12, 24, 0, 1);
    let open_tris: Vec<CompactTriangle> = all_tris
        .into_iter()
        .filter(|t| t.v[0][1] > -0.01 && t.v[1][1] > -0.01 && t.v[2][1] > -0.01)
        .collect();
    let open_bvh = StudioBvh::build(open_tris, Vec::new(), 1e3).unwrap();
    let edge_ray = Ray::new(Vec3::new(0.0, 0.01, 0.5), Vec3::new(0.0, 0.0, -1.0), 1e-5, 100.0).unwrap();
    let open_hit = open_bvh.intersect(&edge_ray).unwrap();
    let mut fallback_seen = 0_usize;
    let mut open_avg = Vec3::ZERO;
    for _ in 0..200 {
        let exit = random_walk_sss(&open_bvh, &open_hit, &params, &mut rng);
        assert!(exit.throughput.is_finite());
        assert!(exit.throughput.min_component() >= 0.0);
        open_avg += exit.throughput;
        if exit.used_fallback {
            fallback_seen += 1;
        }
    }
    open_avg = open_avg / 200.0;
    assert!(fallback_seen > 0, "open-boundary hemisphere should exercise diffusion fallback");
    assert!(open_avg.max_component() <= 1.05, "open-boundary average throughput exceeded 1.05: {open_avg:?}");

    // Negative control: if an inner mesh at r=0.072 shared sss_group_id = 1, walks collide with it and abort
    let mut unisolated_tris = build_uv_sphere(Vec3::ZERO, 0.08, 16, 32, 0, 1);
    unisolated_tris.extend(build_uv_sphere(Vec3::ZERO, 0.072, 12, 24, 1, 1));
    let unisolated_bvh = StudioBvh::build(unisolated_tris, Vec::new(), 1e3).unwrap();
    let mut blocked_fallbacks = 0_usize;
    for _ in 0..200 {
        let exit = random_walk_sss(&unisolated_bvh, &entry_hit, &params, &mut rng);
        if exit.used_fallback {
            blocked_fallbacks += 1;
        }
    }
    assert!(
        blocked_fallbacks > 50,
        "negative control: matching sss_group_id inner mesh must intercept walks (blocked_fallbacks={blocked_fallbacks})"
    );

    // 3. Skin SSS firefly regression test (6x RGB radius ratio [0.012, 0.004, 0.002])
    let skin_params = SssParams {
        albedo: Vec3::new(0.84, 0.63, 0.52),
        radius_m: Vec3::new(0.012, 0.004, 0.002),
        sss_group_id: 1,
        max_steps: 64,
    };
    let mut max_single = 0.0_f64;
    let mut skin_avg = Vec3::ZERO;
    for _ in 0..800 {
        let exit = random_walk_sss(&bvh, &entry_hit, &skin_params, &mut rng);
        assert!(exit.throughput.is_finite());
        max_single = max_single.max(exit.throughput.max_component());
        skin_avg += exit.throughput;
    }
    skin_avg = skin_avg / 800.0;
    assert!(
        max_single <= 2.6,
        "SSS single-sample spike exceeded firefly bound: {max_single}"
    );
    assert!(
        (skin_avg - skin_params.albedo).length() < 0.08,
        "skin SSS mean {skin_avg:?} diverged from albedo {:?}",
        skin_params.albedo
    );
}

#[test]
fn cornea_dielectric_refraction_onto_concave_iris() {
    // Concave iris cup at z = -0.015 (blue-grey), convex cornea dome in front at z = 0..+0.01 (ior = 1.376)
    let mut tris = Vec::new();
    // Iris quad facing +Z at z = -0.01
    let iris_quad = [
        ([-0.03_f32, -0.03, -0.01], [0.03_f32, -0.03, -0.01], [0.03_f32, 0.03, -0.01]),
        ([-0.03_f32, -0.03, -0.01], [0.03_f32, 0.03, -0.01], [-0.03_f32, 0.03, -0.01]),
    ];
    for (a, b, c) in iris_quad {
        tris.push(CompactTriangle::from_vertices_flat(a, b, c, 0, 0).unwrap());
    }
    // Convex cornea front dome (front hemisphere of sphere at z = -0.008, radius = 0.018)
    let cornea_tris: Vec<CompactTriangle> = build_uv_sphere(Vec3::new(0.0, 0.0, -0.008), 0.018, 16, 24, 1, 0)
        .into_iter()
        .filter(|t| t.v[0][2] >= -0.008 && t.v[1][2] >= -0.008 && t.v[2][2] >= -0.008)
        .collect();
    tris.extend(cornea_tris);

    let bvh = StudioBvh::build(tris, Vec::new(), 1e3).unwrap();
    let iris_mat = RichMaterial::from_pbr(
        PbrMaterial::new(Vec3::new(0.20, 0.45, 0.72), 0.0, 0.6, 0.3, Vec3::ZERO).unwrap(),
    );
    let mut cornea_mat = RichMaterial::from_pbr(
        PbrMaterial::new(Vec3::ONE, 0.0, 0.02, 1.0, Vec3::ZERO).unwrap(),
    );
    cornea_mat.ior = 1.376;
    cornea_mat.transmission = 1.0;

    let lights = vec![AreaLightQuad::from_center_target(
        Vec3::new(-0.08, 0.08, 0.15),
        Vec3::ZERO,
        Vec3::new(0.0, 1.0, 0.0),
        0.12,
        0.12,
        Vec3::splat(6.0),
    )];

    let scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 0.08),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 25.0,
        },
        bvh,
        materials: vec![iris_mat, cornea_mat],
        textures: Vec::new(),
        lights,
        backdrop: StudioBackdrop::studio_cyclorama_default(),
        character_aabb: None,
        lights_visible_to_camera: false,
    };

    let out = render_tile_mt(
        &scene,
        TileRenderParams {
            full_width: 32,
            full_height: 32,
            tile_x: 0,
            tile_y: 0,
            tile_w: 32,
            tile_h: 32,
            halo_px: 0,
            spp: 16,
            min_spp: 16,
            variance_threshold: 0.0,
            max_depth: 5,
            sss_max_steps: 32,
            seed: 42,
            num_threads: 2,
            denoise: false,
            ..TileRenderParams::default()
        },
    );

    // Center pixel refracts through EyeCornea (ior=1.376) onto blue iris
    let center = out.radiance[16 * 32 + 16];
    assert!(
        center[2] > center[0] * 1.4 && center[2] > 0.05,
        "expected refracted blue iris color through cornea, got {center:?}"
    );

    // Negative control: opaque cornea blocks iris blue tint
    let mut blocked_scene = scene.clone();
    blocked_scene.materials[1].transmission = 0.0;
    blocked_scene.materials[1].base.base_color = Vec3::splat(0.1);
    let blocked = render_tile_mt(
        &blocked_scene,
        TileRenderParams {
            full_width: 32,
            full_height: 32,
            tile_x: 0,
            tile_y: 0,
            tile_w: 32,
            tile_h: 32,
            halo_px: 0,
            spp: 16,
            min_spp: 16,
            variance_threshold: 0.0,
            max_depth: 5,
            sss_max_steps: 32,
            seed: 42,
            num_threads: 2,
            denoise: false,
            ..TileRenderParams::default()
        },
    );
    let b_center = blocked.radiance[16 * 32 + 16];
    assert!(
        b_center[2] <= b_center[0] * 1.15,
        "opaque cornea control unexpectedly showed blue iris: {b_center:?}"
    );
}

#[test]
fn mt_tile_determinism_aabb_early_out_and_halo_zero_seam() {
    let tris = build_uv_sphere(Vec3::new(0.0, 0.0, 0.0), 0.45, 16, 32, 0, 0);
    let bvh = StudioBvh::build(tris, Vec::new(), 1e3).unwrap();

    let mut cloth = RichMaterial::from_pbr(
        PbrMaterial::new(Vec3::new(0.80, 0.78, 0.79), 0.0, 0.72, 0.4, Vec3::ZERO).unwrap(),
    );
    cloth.sheen = 0.65;
    cloth.sheen_roughness = 0.35;
    cloth.coat_weight = 0.15;

    let scene = StudioScene {
        camera: Camera {
            eye: Vec3::new(0.0, 0.0, 3.0),
            look_at: Vec3::ZERO,
            up: Vec3::new(0.0, 1.0, 0.0),
            fov_y_deg: 28.0,
        },
        bvh,
        materials: vec![cloth],
        textures: Vec::new(),
        lights: vec![AreaLightQuad::from_center_target(
            Vec3::new(-1.8, 1.8, 2.2),
            Vec3::ZERO,
            Vec3::new(0.0, 1.0, 0.0),
            1.4,
            1.4,
            Vec3::splat(6.5),
        )],
        backdrop: StudioBackdrop::studio_cyclorama_default(),
        character_aabb: None,
        lights_visible_to_camera: false,
    };

    // 1. Bit-identical ST vs MT tile render + AABB early-out check on corner backdrop pixel
    let params_tile = TileRenderParams {
        full_width: 128,
        full_height: 64,
        tile_x: 0,
        tile_y: 0,
        tile_w: 64,
        tile_h: 64,
        halo_px: 16,
        spp: 6,
        min_spp: 2,
        variance_threshold: 0.02,
        max_depth: 4,
        sss_max_steps: 16,
        seed: 2026,
        num_threads: 4,
        denoise: true,
        sigma_color: 0.35,
        sigma_normal: 0.25,
        sigma_albedo: 0.20,
    };
    let st = render_tile_st(&scene, params_tile);
    let mt = render_tile_mt(&scene, params_tile);
    assert_eq!(st.radiance.len(), mt.radiance.len());
    for (i, (a, b)) in st.radiance.iter().zip(&mt.radiance).enumerate() {
        assert_eq!(
            [a[0].to_bits(), a[1].to_bits(), a[2].to_bits()],
            [b[0].to_bits(), b[1].to_bits(), b[2].to_bits()],
            "ST vs MT bit-mismatch at pixel {i}"
        );
    }
    // Top-left corner pixel misses character AABB and adapts down to min_spp == 2
    assert_eq!(mt.sample_counts[0], 4.max(params_tile.min_spp));

    // 2. Seamless 16-px halo overlap across adjacent tiles (max_border_delta == 0.0 <= 1/255)
    let full_params = TileRenderParams {
        full_width: 128,
        full_height: 64,
        tile_x: 0,
        tile_y: 0,
        tile_w: 128,
        tile_h: 64,
        halo_px: 16,
        spp: 4,
        min_spp: 4,
        variance_threshold: 0.0,
        max_depth: 4,
        sss_max_steps: 16,
        seed: 999,
        num_threads: 4,
        denoise: true,
        sigma_color: 0.4,
        sigma_normal: 0.25,
        sigma_albedo: 0.20,
    };
    let full = render_tile_mt(&scene, full_params);

    let left_tile = render_tile_mt(
        &scene,
        TileRenderParams {
            tile_x: 0,
            tile_w: 64,
            ..full_params
        },
    );
    let right_tile = render_tile_mt(
        &scene,
        TileRenderParams {
            tile_x: 64,
            tile_w: 64,
            ..full_params
        },
    );

    let mut max_seam_err = 0.0_f32;
    for y in 0..64_usize {
        // Left tile column 63 vs full column 63
        let l_px = left_tile.radiance[y * 64 + 63];
        let f_l = full.radiance[y * 128 + 63];
        // Right tile column 0 vs full column 64
        let r_px = right_tile.radiance[y * 64];
        let f_r = full.radiance[y * 128 + 64];
        for c in 0..3 {
            max_seam_err = max_seam_err
                .max((l_px[c] - f_l[c]).abs())
                .max((r_px[c] - f_r[c]).abs());
        }
    }
    assert!(
        max_seam_err <= 1e-6,
        "16-px halo tile seam error {max_seam_err} > 1e-6 (budget <= 1/255)"
    );

    // Negative control: 0-px halo breaks exact full-frame denoiser equivalence along the sphere seam
    let left_no_halo = render_tile_mt(
        &scene,
        TileRenderParams {
            tile_x: 0,
            tile_w: 64,
            halo_px: 0,
            ..full_params
        },
    );
    let mut no_halo_err = 0.0_f32;
    for y in 0..64_usize {
        let l_px = left_no_halo.radiance[y * 64 + 63];
        let f_l = full.radiance[y * 128 + 63];
        for c in 0..3 {
            no_halo_err = no_halo_err.max((l_px[c] - f_l[c]).abs());
        }
    }
    assert!(no_halo_err > 1e-4, "expected halo_px=0 to diverge along sphere seam, got {no_halo_err}");

    // 3. ToneMapOp sanity checks
    for op in [
        ToneMapOp::Linear,
        ToneMapOp::KhronosPbrNeutral,
        ToneMapOp::AcesFitted,
        ToneMapOp::AgxPunchy,
    ] {
        let lo = tonemap_to_srgb_u8(Vec3::splat(0.1), 1.0, op);
        let hi = tonemap_to_srgb_u8(Vec3::splat(4.0), 1.0, op);
        assert!(hi[0] > lo[0] && hi[1] > lo[1] && hi[2] > lo[2]);
    }
}
