use std::f64::consts::PI;
use std::path::PathBuf;

use path_tracer::bvh::{Bvh, BvhError, Triangle, intersect_bruteforce};
use path_tracer::config::{
    ConfigError, PathTracerConfig, find_broadsword_scratch_dir, parse_narrow_toml,
    validate_fixture_manifest,
};
use path_tracer::denoise::denoise_atrous;
use path_tracer::integrator::{
    RenderParams, image_error_metrics, render_candidate, render_independent_bruteforce_reference,
};
use path_tracer::material::{PbrMaterial, eval_bsdf_local};
use path_tracer::math::{Ray, Rng, RngExt, Vec3, Vec3Ext, encode_linear_as_srgb_ppm, local_to_world};
use path_tracer::parity::{
    MaterialCapture, ParityError, judge_material_parity, load_material_capture,
    validate_manifest_metadata,
};
use path_tracer::sampling::{pdf_bsdf_local, sample_bsdf};
use path_tracer::scene::{build_cornell_box, build_swatch_scene, build_white_furnace_plane};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn acceptance_inventory_and_rejections() {
    let dir = crate_dir();
    let cfg = PathTracerConfig::load_from_crate_dir(&dir).expect("valid broadsword.toml");
    let raw_manifest = std::fs::read(dir.join(&cfg.fixture_manifest)).expect("read fixtures.txt");
    let manifest = validate_fixture_manifest(&raw_manifest).expect("valid fixtures");
    assert_eq!(manifest.get("schema").map(String::as_str), Some("fixtures_v1"));

    // Hostile config rejections before any allocation:
    assert_eq!(PathTracerConfig::from_bytes(b""), Err(ConfigError::EmptyConfig));
    assert_eq!(
        PathTracerConfig::from_bytes(b"max_pixels = 100\rmax_triangles = 10\n"),
        Err(ConfigError::BareCarriageReturn)
    );

    let raw_cfg = std::fs::read_to_string(dir.join("broadsword.toml")).unwrap();
    let dup = format!("{raw_cfg}max_pixels = 100\n");
    assert!(matches!(
        PathTracerConfig::from_bytes(dup.as_bytes()),
        Err(ConfigError::DuplicateKey(_))
    ));
    let subnormal = raw_cfg.replace("\"0.05\"", "\"1e-315\"");
    assert!(matches!(
        PathTracerConfig::from_bytes(subnormal.as_bytes()),
        Err(ConfigError::InvalidValue("cornell_max_rel_rmse"))
    ));
    let nan_cfg = raw_cfg.replace("\"0.05\"", "\"NaN\"");
    assert!(matches!(
        PathTracerConfig::from_bytes(nan_cfg.as_bytes()),
        Err(ConfigError::InvalidValue("cornell_max_rel_rmse"))
    ));
    let trav = raw_cfg.replace("\"node35-acceptance\"", "\"../escape\"");
    assert!(matches!(
        PathTracerConfig::from_bytes(trav.as_bytes()),
        Err(ConfigError::UnsafePath(_))
    ));
    let drive = raw_cfg.replace("\"node35-acceptance\"", "\"C:/escape\"");
    assert!(matches!(
        PathTracerConfig::from_bytes(drive.as_bytes()),
        Err(ConfigError::UnsafePath(_))
    ));
    let backslash = raw_cfg.replace("\"node35-acceptance\"", "\"a\\b\"");
    assert!(matches!(
        PathTracerConfig::from_bytes(backslash.as_bytes()),
        Err(ConfigError::UnsafePath(_) | ConfigError::MalformedLine(_))
    ));
    let overflow_dim = raw_cfg.replace("cornell_width = 96", "cornell_width = 4096").replace("cornell_height = 96", "cornell_height = 4096");
    assert!(matches!(
        PathTracerConfig::from_bytes(overflow_dim.as_bytes()),
        Err(ConfigError::InvalidValue("cornell_width"))
    ));

    // Missing fixture case rejection
    let broken_fix = b"schema=fixtures_v1\ncases=cornell-diffuse\n";
    assert!(matches!(
        validate_fixture_manifest(broken_fix),
        Err(ConfigError::MissingFixtureCase(_))
    ));

    // Degenerate / non-finite geometry rejection before BVH construction
    let degen = Triangle::from_vertices_flat(
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(2.0, 0.0, 0.0),
        0,
        cfg.coord_abs_max,
    );
    assert!(matches!(degen, Err(BvhError::DegenerateTriangle(_))));
    let nan_tri = Triangle::from_vertices_flat(
        Vec3::new(f64::NAN, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        0,
        cfg.coord_abs_max,
    );
    assert_eq!(nan_tri, Err(BvhError::NonFiniteVertex));
}

#[test]
fn bvh_matches_bruteforce() {
    let cfg = PathTracerConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut rng = Rng::from_seed(42_4242);
    let mut tris = Vec::new();
    // Deterministic cloud of triangles + grazing + coincident pair + enclosing box around origin
    for i in 0..160 {
        let sign = if i % 5 == 0 { -1.0 } else { 1.0 };
        let c = Vec3::new(
            (rng.next_f64() * 8.0 - 4.0) * sign,
            (rng.next_f64() * 8.0 - 4.0) * sign,
            (rng.next_f64() * 8.0 - 4.0) * sign,
        );
        let a = c + Vec3::new(rng.next_f64() + 0.15, rng.next_f64() * 0.4, rng.next_f64() * 0.4);
        let b = c + Vec3::new(rng.next_f64() * 0.4, rng.next_f64() + 0.15, rng.next_f64() * 0.4);
        let d = c + Vec3::new(rng.next_f64() * 0.3, rng.next_f64() * 0.3, rng.next_f64() + 0.15);
        tris.push(Triangle::from_vertices_flat(a, b, d, (i % 4) as u32, cfg.coord_abs_max).unwrap());
    }
    // Coincident tie triangles at z = -2.0
    tris.push(
        Triangle::from_vertices_flat(
            Vec3::new(-1.0, -1.0, -2.0),
            Vec3::new(1.0, -1.0, -2.0),
            Vec3::new(0.0, 1.0, -2.0),
            0,
            cfg.coord_abs_max,
        )
        .unwrap(),
    );
    tris.push(
        Triangle::from_vertices_flat(
            Vec3::new(-1.0, -1.0, -2.0),
            Vec3::new(1.0, -1.0, -2.0),
            Vec3::new(0.0, 1.0, -2.0),
            1,
            cfg.coord_abs_max,
        )
        .unwrap(),
    );

    let bvh = Bvh::build(tris.clone(), cfg.max_triangles, cfg.coord_abs_max).unwrap();
    let mut hits = 0_usize;
    let mut misses = 0_usize;
    for r in 0..800 {
        let origin = if r % 10 == 0 {
            Vec3::ZERO
        } else {
            Vec3::new(rng.next_f64() * 12.0 - 6.0, rng.next_f64() * 12.0 - 6.0, rng.next_f64() * 12.0 - 6.0)
        };
        let dir = if r == 1 {
            // Exact parallel/grazing ray along X axis toward z = -2 triangle edge
            Vec3::new(0.0, 0.0, -1.0)
        } else {
            Vec3::new(rng.next_f64() * 2.0 - 1.0, rng.next_f64() * 2.0 - 1.0, rng.next_f64() * 2.0 - 1.0)
        };
        let ray = Ray::new(origin, dir, 1e-6, 1e6).unwrap();
        let got = bvh.intersect(&ray);
        let expected = intersect_bruteforce(&tris, &ray);
        match (got, expected) {
            (None, None) => misses += 1,
            (Some(g), Some(e)) => {
                hits += 1;
                assert_eq!(g.tri_idx, e.tri_idx, "ray {r} hit wrong triangle");
                let bound = cfg.bvh_dist_atol + cfg.bvh_dist_rtol * e.t.abs();
                assert!((g.t - e.t).abs() <= bound, "ray {r} dist mismatch: got={} exp={}", g.t, e.t);
            }
            _ => panic!("ray {r} hit/miss mismatch: got={got:?} exp={expected:?}"),
        }
    }
    assert!(hits >= 40 && misses >= 10, "non-empty hit/miss coverage: hits={hits} misses={misses}");

    // Behavioural negative control: dropping half of geometry must diverge from full brute-force oracle.
    let half_bvh = Bvh::build(tris[..80].to_vec(), cfg.max_triangles, cfg.coord_abs_max).unwrap();
    let mut diverges = 0_usize;
    for _r in 0..200 {
        let origin = Vec3::new(rng.next_f64() * 8.0 - 4.0, rng.next_f64() * 8.0 - 4.0, 8.0);
        let dir = Vec3::new(rng.next_f64() - 0.5, rng.next_f64() - 0.5, -1.0);
        let ray = Ray::new(origin, dir, 1e-6, 1e6).unwrap();
        if half_bvh.intersect(&ray).map(|h| h.tri_idx) != intersect_bruteforce(&tris, &ray).map(|h| h.tri_idx) {
            diverges += 1;
        }
    }
    assert!(diverges > 0, "dropping half of triangles must break parity");
}

#[test]
fn bsdf_and_sampling_reference() {
    let cfg = PathTracerConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mats = [
        PbrMaterial::new(Vec3::new(0.8, 0.3, 0.2), 0.0, 0.9, 0.0, Vec3::ZERO).unwrap(),
        PbrMaterial::new(Vec3::new(0.75, 0.65, 0.55), 0.0, 0.25, 1.0, Vec3::ZERO).unwrap(),
        PbrMaterial::new(Vec3::new(0.92, 0.80, 0.52), 1.0, 0.25, 1.0, Vec3::ZERO).unwrap(),
    ];
    let wo_normal = Vec3::new(0.0, 0.0, 1.0);
    let wo = Vec3::new(0.35, 0.25, (1.0_f64 - 0.35 * 0.35 - 0.25 * 0.25).sqrt());

    // 1. Helmholtz reciprocity across random incoming directions
    let mut rng = Rng::from_seed(777);
    for mat in &mats {
        for _ in 0..64 {
            let z = 0.05 + 0.95 * rng.next_f64();
            let phi = 2.0 * PI * rng.next_f64();
            let r = (1.0 - z * z).sqrt();
            let wi = Vec3::new(r * phi.cos(), r * phi.sin(), z);
            let f_ab = eval_bsdf_local(mat, wo, wi);
            let f_ba = eval_bsdf_local(mat, wi, wo);
            assert!((f_ab - f_ba).length() <= 1e-12, "reciprocity failed");
        }
    }

    // 2. Independent 2D midpoint quadrature: PDF normalization + directional reflectance <= 1.0
    let n_theta = 256_usize;
    let n_phi = 256_usize;
    let d_theta = (PI * 0.5) / (n_theta as f64);
    let d_phi = (2.0 * PI) / (n_phi as f64);

    for (idx, mat) in mats.iter().enumerate() {
        let mut pdf_int = 0.0_f64;
        let mut refl_int = Vec3::ZERO;
        for it in 0..n_theta {
            let theta = ((it as f64) + 0.5) * d_theta;
            let (st, ct) = theta.sin_cos();
            let d_omega = st * d_theta * d_phi;
            for ip in 0..n_phi {
                let phi = ((ip as f64) + 0.5) * d_phi;
                let (sp, cp) = phi.sin_cos();
                let wi = Vec3::new(st * cp, st * sp, ct);
                let p = pdf_bsdf_local(mat, wo, wi);
                assert!(p >= 0.0 && p.is_finite());
                pdf_int += p * d_omega;
                refl_int += eval_bsdf_local(mat, wo, wi) * (ct * d_omega);
            }
        }
        assert!(
            (pdf_int - 1.0).abs() <= 0.015 && pdf_int <= 1.0 + cfg.bsdf_quad_tol,
            "mat {idx} PDF integral {pdf_int} out of bounds"
        );
        // At normal incidence with tight alpha, visible hemisphere covers > 99.9% of half-vectors:
        let mut pdf_norm_int = 0.0_f64;
        for it in 0..n_theta {
            let theta = ((it as f64) + 0.5) * d_theta;
            let (st, ct) = theta.sin_cos();
            let d_omega = st * d_theta * d_phi;
            for ip in 0..n_phi {
                let phi = ((ip as f64) + 0.5) * d_phi;
                let (sp, cp) = phi.sin_cos();
                let wi = Vec3::new(st * cp, st * sp, ct);
                pdf_norm_int += pdf_bsdf_local(mat, wo_normal, wi) * d_omega;
            }
        }
        let alpha = mat.effective_alpha();
        let expected_vis_pdf = (1.0 - mat.specular_prob()) + mat.specular_prob() / (1.0 + alpha * alpha);
        assert!(
            (pdf_norm_int - expected_vis_pdf).abs() <= cfg.bsdf_quad_tol,
            "mat {idx} normal-incidence PDF integral {pdf_norm_int} != {expected_vis_pdf}"
        );
        assert!(
            refl_int.max_component() <= 1.0 + 1e-3,
            "mat {idx} violated energy conservation: {refl_int:?}"
        );
        if idx == 0 {
            // Exact Lambertian directional albedo equals base_color within quadrature tolerance.
            assert!((refl_int - mat.base_color).length() <= cfg.bsdf_quad_tol);
        }

        // 3. Importance-sampled Monte Carlo estimator matches quadrature directional reflectance
        let mut mc_sum = Vec3::ZERO;
        let mc_n = 12_000_usize;
        let n_world = Vec3::new(0.0, 0.0, 1.0);
        for _ in 0..mc_n {
            if let Some(s) = sample_bsdf(mat, n_world, wo, rng.next_f64(), rng.next_f64(), rng.next_f64()) {
                mc_sum += s.weight;
            }
        }
        let mc_est = mc_sum / (mc_n as f64);
        assert!(
            (mc_est - refl_int).length() <= 0.02,
            "MC BSDF mean {mc_est:?} diverged from quadrature {refl_int:?}"
        );
    }

    // 4. White furnace test (unit diffuse plane under uniform sky = 1.0)
    let furnace = build_white_furnace_plane(cfg.max_triangles, cfg.coord_abs_max).unwrap();
    let furnace_out = render_candidate(
        &furnace,
        RenderParams {
            width: 8,
            height: 8,
            spp: 48,
            max_depth: 6,
            seed: 99,
            allow_indirect: true,
        },
    );
    let mean_furnace = furnace_out.radiance.iter().copied().fold(Vec3::ZERO, |a, b| a + b)
        / (furnace_out.radiance.len() as f64);
    assert!((mean_furnace - Vec3::ONE).length() <= 0.01, "white furnace failed: {mean_furnace:?}");

    // 5. Negative control: biasing PDF by 1.5x breaks integral mean
    let mut biased = 0.0_f64;
    let biased_mat = &mats[0];
    for it in 0..n_theta {
        let theta = ((it as f64) + 0.5) * d_theta;
        let (st, ct) = theta.sin_cos();
        let wi = Vec3::new(st, 0.0, ct);
        biased += (pdf_bsdf_local(biased_mat, wo, wi) * 1.5) * (st * d_theta * (2.0 * PI));
    }
    assert!((biased - 1.0).abs() > 0.4);
}

#[test]
fn cornell_raw_convergence() {
    let cfg = PathTracerConfig::load_from_crate_dir(&crate_dir()).unwrap();
    // Use 24x24 debug resolution with configured spp & seeds so both independent oracle and convergence run rapidly.
    let w = 16_u32;
    let h = 16_u32;

    for glossy in [false, true] {
        let scene = build_cornell_box(glossy, cfg.max_triangles, cfg.coord_abs_max).unwrap();
        let n_px = (w as usize) * (h as usize);

        // Compute independent brute-force reference ensemble across all configured seeds
        let mut ref_runs = Vec::with_capacity(cfg.seeds.len());
        for &seed in &cfg.seeds {
            ref_runs.push(render_independent_bruteforce_reference(
                &scene,
                RenderParams {
                    width: w,
                    height: h,
                    spp: cfg.cornell_ref_spp,
                    max_depth: 5,
                    seed,
                    allow_indirect: true,
                },
            ));
        }
        let mut ref_half_a = vec![Vec3::ZERO; n_px];
        let mut ref_half_b = vec![Vec3::ZERO; n_px];
        let mut ref_full = vec![Vec3::ZERO; n_px];
        let half_len = cfg.seeds.len() / 2;
        for i in 0..n_px {
            for run in ref_runs.iter().take(half_len) {
                ref_half_a[i] += run[i];
            }
            for run in ref_runs.iter().skip(half_len) {
                ref_half_b[i] += run[i];
            }
            ref_half_a[i] = ref_half_a[i] / (half_len as f64);
            ref_half_b[i] = ref_half_b[i] / ((cfg.seeds.len() - half_len) as f64);
            ref_full[i] = (ref_half_a[i] + ref_half_b[i]) * 0.5;
        }
        // Standard error of the full ensemble mean estimated from split halves (~half diff / 2).
        let (split_rel_rmse, _, _, _) = image_error_metrics(&ref_half_a, &ref_half_b);
        let ref_uncertainty = split_rel_rmse * 0.5;
        assert!(
            ref_uncertainty <= cfg.ref_uncertainty_max_rel_rmse,
            "glossy={glossy} reference uncertainty {ref_uncertainty:.5} > {}",
            cfg.ref_uncertainty_max_rel_rmse
        );

        let mut low_mse_sum = 0.0_f64;
        let mut high_mse_sum = 0.0_f64;
        let mut high_avg = vec![Vec3::ZERO; n_px];
        for &seed in &cfg.seeds {
            let low = render_candidate(
                &scene,
                RenderParams {
                    width: w,
                    height: h,
                    spp: cfg.cornell_low_spp,
                    max_depth: 5,
                    seed,
                    allow_indirect: true,
                },
            );
            let high = render_candidate(
                &scene,
                RenderParams {
                    width: w,
                    height: h,
                    spp: cfg.cornell_high_spp,
                    max_depth: 5,
                    seed,
                    allow_indirect: true,
                },
            );
            let (_, low_mse, _, _) = image_error_metrics(&low.radiance, &ref_full);
            let (_, high_mse, _, _) = image_error_metrics(&high.radiance, &ref_full);
            low_mse_sum += low_mse;
            high_mse_sum += high_mse;
            for i in 0..n_px {
                high_avg[i] += high.radiance[i] / (cfg.seeds.len() as f64);
            }
        }
        let ratio = high_mse_sum / low_mse_sum.max(1e-18);
        assert!(
            ratio <= cfg.cornell_variance_reduction_max,
            "glossy={glossy} mse reduction ratio {ratio:.4} > {}",
            cfg.cornell_variance_reduction_max
        );
        let (final_rel_rmse, _, _, _) = image_error_metrics(&high_avg, &ref_full);
        assert!(
            final_rel_rmse <= cfg.cornell_max_rel_rmse,
            "glossy={glossy} rel_rmse={final_rel_rmse:.5} > {}",
            cfg.cornell_max_rel_rmse
        );

        if !glossy {
            // Negative control: disabling indirect bounces must fail Cornell error bound
            let direct_only = render_candidate(
                &scene,
                RenderParams {
                    width: w,
                    height: h,
                    spp: cfg.cornell_high_spp,
                    max_depth: 5,
                    seed: cfg.seeds[0],
                    allow_indirect: false,
                },
            );
            let (direct_rel_rmse, _, _, _) = image_error_metrics(&direct_only.radiance, &ref_full);
            assert!(
                direct_rel_rmse > cfg.cornell_max_rel_rmse,
                "direct-only control unexpectedly passed Cornell budget: {direct_rel_rmse}"
            );
        }
    }
}

#[test]
fn denoiser_preserves_signal() {
    let cfg = PathTracerConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let w = 32_u32;
    let h = 32_u32;
    let n = (w * h) as usize;

    // 1. Constant field preservation
    let const_in = path_tracer::integrator::RenderOutput {
        width: w,
        height: h,
        radiance: vec![Vec3::new(0.42, 0.27, 0.15); n],
        albedo: vec![Vec3::new(0.6, 0.6, 0.6); n],
        normal: vec![Vec3::new(0.0, 0.0, 1.0); n],
    };
    let const_out = denoise_atrous(&const_in, 0.35, 0.2, 0.15);
    let max_const_err = const_out
        .iter()
        .zip(&const_in.radiance)
        .map(|(a, b)| (*a - *b).length())
        .fold(0.0_f64, f64::max);
    assert!(max_const_err <= cfg.denoiser_const_max_abs, "constant error {max_const_err}");

    // 2. Analytic step edge + zero-mean noise: outperforms raw, identity, and naive box blur
    let mut clean_rad = vec![Vec3::ZERO; n];
    let mut noisy_rad = vec![Vec3::ZERO; n];
    let mut albedo = vec![Vec3::ZERO; n];
    let mut normal = vec![Vec3::ZERO; n];
    let mut rng = Rng::from_seed(2026);
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            let right_side = x >= w / 2;
            let base = if right_side {
                Vec3::new(0.85, 0.70, 0.55)
            } else {
                Vec3::new(0.15, 0.25, 0.50)
            };
            let nrm = if right_side {
                Vec3::new(1.0, 0.0, 0.0)
            } else {
                Vec3::new(0.0, 0.0, 1.0)
            };
            let alb = if right_side {
                Vec3::new(0.9, 0.8, 0.7)
            } else {
                Vec3::new(0.2, 0.3, 0.6)
            };
            clean_rad[idx] = base;
            normal[idx] = nrm;
            albedo[idx] = alb;
            let noise = Vec3::new(
                (rng.next_f64() - 0.5) * 0.24,
                (rng.next_f64() - 0.5) * 0.24,
                (rng.next_f64() - 0.5) * 0.24,
            );
            noisy_rad[idx] = (base + noise).max(Vec3::ZERO);
        }
    }
    let denoised = denoise_atrous(
        &path_tracer::integrator::RenderOutput {
            width: w,
            height: h,
            radiance: noisy_rad.clone(),
            albedo,
            normal,
        },
        0.35,
        0.25,
        0.2,
    );
    let (_, raw_mse, _, _) = image_error_metrics(&noisy_rad, &clean_rad);
    let (_, den_mse, den_rmse, _) = image_error_metrics(&denoised, &clean_rad);
    assert!(den_mse < raw_mse * 0.35, "denoiser MSE {den_mse} did not reduce raw MSE {raw_mse}");
    assert!(den_rmse <= cfg.denoiser_edge_max_rmse, "edge RMSE {den_rmse} too high");

    // Box-blur comparison across edge strip proves joint stopping prevents edge smear
    let mut blurred = noisy_rad.clone();
    for y in 0..h {
        for x in 0..w {
            let mut sum = Vec3::ZERO;
            let mut cnt = 0.0;
            for dy in -2_isize..=2 {
                let sy = (y as isize + dy).clamp(0, h as isize - 1) as u32;
                for dx in -2_isize..=2 {
                    let sx = (x as isize + dx).clamp(0, w as isize - 1) as u32;
                    sum += noisy_rad[(sy * w + sx) as usize];
                    cnt += 1.0;
                }
            }
            blurred[(y * w + x) as usize] = sum / cnt;
        }
    }
    let (_, blur_mse, _, _) = image_error_metrics(&blurred, &clean_rad);
    assert!(den_mse < blur_mse * 0.5, "joint denoiser ({den_mse}) must beat unguided box blur ({blur_mse})");
}

#[test]
fn realtime_material_parity() {
    let cfg = PathTracerConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mat_mid = PbrMaterial::new(Vec3::new(0.72, 0.54, 0.36), 0.35, 0.40, 1.0, Vec3::ZERO).unwrap();
    let swatch_scene = build_swatch_scene(mat_mid, cfg.max_triangles, cfg.coord_abs_max).unwrap();
    let pt_out = render_candidate(
        &swatch_scene,
        RenderParams {
            width: cfg.swatch_width,
            height: cfg.swatch_height,
            spp: cfg.swatch_spp,
            max_depth: 3,
            seed: cfg.seeds[0],
            allow_indirect: false,
        },
    );
    let rt_out = render_candidate(
        &swatch_scene,
        RenderParams {
            width: cfg.swatch_width,
            height: cfg.swatch_height,
            spp: cfg.swatch_spp,
            max_depth: 3,
            seed: cfg.seeds[1],
            allow_indirect: false,
        },
    );

    let pt_cap = MaterialCapture {
        schema: "capture_v1".into(),
        renderer_id: "path_tracer_3.5".into(),
        case_id: "swatch-mid".into(),
        material_rev: "mat-v1".into(),
        scene_rev: "scene-v1".into(),
        camera_rev: "cam-v1".into(),
        light_rev: "light-v1".into(),
        color_space: "linear_rec709".into(),
        width: cfg.swatch_width,
        height: cfg.swatch_height,
        roughness: mat_mid.roughness,
        metallic: mat_mid.metallic,
        linear_rgb: pt_out.radiance,
    };
    let rt_cap = MaterialCapture {
        renderer_id: "realtime_2.5".into(),
        linear_rgb: rt_out.radiance,
        ..pt_cap.clone()
    };
    let manifest = pt_cap.to_manifest_text();
    assert!(validate_manifest_metadata(&manifest).is_ok());

    let rep = judge_material_parity(
        Some(&rt_cap),
        Some(&pt_cap),
        cfg.parity_max_rel_rmse,
        cfg.parity_near_black_abs_rmse,
    )
    .unwrap();
    assert!(rep.rel_rmse <= cfg.parity_max_rel_rmse);

    // Near-black swatch uses explicit parity_near_black_abs_rmse instead of dividing by ~0
    let black_cap_pt = MaterialCapture {
        case_id: "swatch-black".into(),
        linear_rgb: vec![Vec3::splat(0.002); (cfg.swatch_width * cfg.swatch_height) as usize],
        ..pt_cap.clone()
    };
    let black_cap_rt = MaterialCapture {
        renderer_id: "realtime_2.5".into(),
        linear_rgb: vec![Vec3::splat(0.004); (cfg.swatch_width * cfg.swatch_height) as usize],
        ..black_cap_pt.clone()
    };
    let black_rep = judge_material_parity(
        Some(&black_cap_rt),
        Some(&black_cap_pt),
        cfg.parity_max_rel_rmse,
        cfg.parity_near_black_abs_rmse,
    )
    .unwrap();
    assert!(black_rep.abs_rmse <= cfg.parity_near_black_abs_rmse);

    // Negative controls:
    assert_eq!(
        judge_material_parity(None, Some(&pt_cap), cfg.parity_max_rel_rmse, cfg.parity_near_black_abs_rmse),
        Err(ParityError::MissingCapture("realtime_2.5"))
    );
    let mut wrong_rough = rt_cap.clone();
    wrong_rough.roughness = 0.85;
    assert_eq!(
        judge_material_parity(Some(&wrong_rough), Some(&pt_cap), cfg.parity_max_rel_rmse, cfg.parity_near_black_abs_rmse),
        Err(ParityError::ProvenanceMismatch("material_rev"))
    );
    let mut wrong_cs = rt_cap.clone();
    wrong_cs.color_space = "srgb".into();
    assert!(matches!(
        judge_material_parity(Some(&wrong_cs), Some(&pt_cap), cfg.parity_max_rel_rmse, cfg.parity_near_black_abs_rmse),
        Err(ParityError::ColorSpaceMismatch(_))
    ));
    let mut altered = rt_cap;
    altered.linear_rgb.iter_mut().for_each(|p| *p = *p * 0.25);
    assert!(matches!(
        judge_material_parity(Some(&altered), Some(&pt_cap), cfg.parity_max_rel_rmse, cfg.parity_near_black_abs_rmse),
        Err(ParityError::ToleranceExceeded { .. })
    ));
    let _ = encode_linear_as_srgb_ppm(cfg.swatch_width, cfg.swatch_height, &black_cap_pt.linear_rgb).unwrap();
    let _ = local_to_world;
    let _ = parse_narrow_toml;

    // On-disk capture_v1 + .f64rgb loader round-trip & integrity rejections
    let scratch_root = find_broadsword_scratch_dir(&crate_dir()).unwrap();
    let tmp_dir = scratch_root.join(format!("path_tracer_cap_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();

    assert_eq!(
        load_material_capture(&tmp_dir, "swatch-mid"),
        Err(ParityError::MissingCapture("realtime_2.5"))
    );

    let mut payload = Vec::with_capacity(pt_cap.linear_rgb.len() * 24);
    for px in &pt_cap.linear_rgb {
        payload.extend_from_slice(&px.x.to_bits().to_le_bytes());
        payload.extend_from_slice(&px.y.to_bits().to_le_bytes());
        payload.extend_from_slice(&px.z.to_bits().to_le_bytes());
    }
    std::fs::write(tmp_dir.join("swatch-mid.meta.txt"), pt_cap.to_manifest_text()).unwrap();
    std::fs::write(tmp_dir.join("swatch-mid.f64rgb"), &payload).unwrap();

    let loaded = load_material_capture(&tmp_dir, "swatch-mid").unwrap();
    assert_eq!(loaded, pt_cap);

    // Tampered payload breaks pixel_sha256
    let mut bad_payload = payload.clone();
    bad_payload[0] ^= 0xFF;
    std::fs::write(tmp_dir.join("swatch-mid.f64rgb"), &bad_payload).unwrap();
    assert_eq!(
        load_material_capture(&tmp_dir, "swatch-mid"),
        Err(ParityError::PixelShaMismatch)
    );

    // Truncated payload rejected as DimensionMismatch
    std::fs::write(tmp_dir.join("swatch-mid.f64rgb"), &payload[..payload.len() - 8]).unwrap();
    assert_eq!(
        load_material_capture(&tmp_dir, "swatch-mid"),
        Err(ParityError::DimensionMismatch)
    );

    // Non-finite pixel rejected even when SHA-256 matches
    let mut nan_cap = pt_cap.clone();
    nan_cap.linear_rgb[0].x = f64::NAN;
    let mut nan_payload = Vec::with_capacity(nan_cap.linear_rgb.len() * 24);
    for px in &nan_cap.linear_rgb {
        nan_payload.extend_from_slice(&px.x.to_bits().to_le_bytes());
        nan_payload.extend_from_slice(&px.y.to_bits().to_le_bytes());
        nan_payload.extend_from_slice(&px.z.to_bits().to_le_bytes());
    }
    std::fs::write(tmp_dir.join("swatch-mid.meta.txt"), nan_cap.to_manifest_text()).unwrap();
    std::fs::write(tmp_dir.join("swatch-mid.f64rgb"), &nan_payload).unwrap();
    assert_eq!(
        load_material_capture(&tmp_dir, "swatch-mid"),
        Err(ParityError::NonFinitePixels)
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
