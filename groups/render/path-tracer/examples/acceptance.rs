//! Node 3.5 Path Tracer release acceptance artifact generator.

use std::path::PathBuf;
use std::process;

use path_tracer::config::{PathTracerConfig, find_broadsword_scratch_dir, write_scratch_artifact};
use path_tracer::denoise::denoise_atrous;
use path_tracer::hash::sha256_hex;
use path_tracer::integrator::{RenderParams, render_candidate};
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Vec3, encode_linear_as_srgb_ppm};
use path_tracer::parity::{MaterialCapture, ParityError, judge_material_parity};
use path_tracer::scene::{build_cornell_box, build_swatch_scene};

fn main() {
    let require_live = std::env::args().any(|a| a == "--require-25-captures");
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = PathTracerConfig::load_from_crate_dir(&crate_dir).unwrap_or_else(|e| {
        eprintln!("acceptance: FAIL config error: {e}");
        process::exit(1);
    });
    let scratch = find_broadsword_scratch_dir(&crate_dir).unwrap_or_else(|e| {
        eprintln!("acceptance: FAIL scratch discovery error: {e}");
        process::exit(1);
    });

    let scene = build_cornell_box(true, cfg.max_triangles, cfg.coord_abs_max).unwrap_or_else(|e| {
        eprintln!("acceptance: FAIL scene build: {e}");
        process::exit(1);
    });
    let raw_out = render_candidate(
        &scene,
        RenderParams {
            width: cfg.cornell_width,
            height: cfg.cornell_height,
            spp: cfg.cornell_high_spp,
            max_depth: 5,
            seed: cfg.seeds[0],
            allow_indirect: true,
        },
    );
    let denoised = denoise_atrous(&raw_out, 0.35, 0.2, 0.15);

    let raw_ppm = encode_linear_as_srgb_ppm(cfg.cornell_width, cfg.cornell_height, &raw_out.radiance)
        .expect("encode raw ppm");
    let den_ppm = encode_linear_as_srgb_ppm(cfg.cornell_width, cfg.cornell_height, &denoised)
        .expect("encode denoised ppm");

    let mat = PbrMaterial::new(Vec3::new(0.72, 0.54, 0.36), 0.35, 0.40, 1.0, Vec3::ZERO).unwrap();
    let swatch_scene = build_swatch_scene(mat, cfg.max_triangles, cfg.coord_abs_max).unwrap();
    let pt_swatch = render_candidate(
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
        roughness: mat.roughness,
        metallic: mat.metallic,
        linear_rgb: pt_swatch.radiance.clone(),
    };
    let swatch_ppm = encode_linear_as_srgb_ppm(cfg.swatch_width, cfg.swatch_height, &pt_swatch.radiance)
        .expect("encode swatch ppm");

    write_scratch_artifact(&scratch, &cfg.artifact_subdir, "cornell_raw.ppm", &raw_ppm).unwrap();
    write_scratch_artifact(&scratch, &cfg.artifact_subdir, "cornell_denoised.ppm", &den_ppm).unwrap();
    write_scratch_artifact(&scratch, &cfg.artifact_subdir, "swatch_pt.ppm", &swatch_ppm).unwrap();

    if require_live
        && let Err(err @ ParityError::MissingCapture(_)) = judge_material_parity(
            None,
            Some(&pt_cap),
            cfg.parity_max_rel_rmse,
            cfg.parity_near_black_abs_rmse,
        )
    {
        eprintln!("acceptance: FAIL {err} (real Node 2.5 HDR captures not staged yet)");
        process::exit(1);
    }

    let manifest = format!(
        "suite=node35_acceptance\ncornell={}x{}@{}\nraw_ppm_sha256={}\ndenoised_ppm_sha256={}\n{}",
        cfg.cornell_width,
        cfg.cornell_height,
        cfg.cornell_high_spp,
        sha256_hex(&raw_ppm),
        sha256_hex(&den_ppm),
        pt_cap.to_manifest_text()
    );
    let mpath = write_scratch_artifact(&scratch, &cfg.artifact_subdir, "manifest.txt", manifest.as_bytes()).unwrap();
    println!(
        "path_tracer acceptance: PASS cornell={}x{} spp={} manifest={}",
        cfg.cornell_width,
        cfg.cornell_height,
        cfg.cornell_high_spp,
        mpath.display()
    );
}
