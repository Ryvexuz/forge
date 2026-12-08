//! Node 3.5 Path Tracer release acceptance artifact generator and Node 2.5 parity judge.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process;

use path_tracer::config::{PathTracerConfig, find_broadsword_scratch_dir, write_scratch_artifact};
use path_tracer::denoise::denoise_atrous;
use path_tracer::hash::sha256_hex;
use path_tracer::integrator::{RenderParams, render_candidate};
use path_tracer::material::PbrMaterial;
use path_tracer::math::{Vec3, encode_linear_as_srgb_ppm};
use path_tracer::parity::{
    MaterialCapture, judge_material_parity, load_material_capture, realtime_capture_dir,
};
use path_tracer::scene::{build_cornell_box, build_swatch_scene};

struct SwatchSpec {
    case_id: &'static str,
    base_color: Vec3,
    metallic: f64,
    roughness: f64,
}

const SWATCHES: [SwatchSpec; 3] = [
    SwatchSpec {
        case_id: "swatch-mid",
        base_color: Vec3::new(0.72, 0.54, 0.36),
        metallic: 0.40,
        roughness: 0.35,
    },
    SwatchSpec {
        case_id: "swatch-diffuse",
        base_color: Vec3::new(0.65, 0.25, 0.20),
        metallic: 0.0,
        roughness: 0.80,
    },
    SwatchSpec {
        case_id: "swatch-near-black",
        base_color: Vec3::new(0.04, 0.04, 0.04),
        metallic: 0.0,
        roughness: 0.90,
    },
];

fn main() {
    let mut _require_live = false;
    let mut inject_fault = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--require-25-captures" => _require_live = true,
            "--inject-parity-fault" => inject_fault = true,
            other => {
                eprintln!("acceptance: FAIL unknown argument `{other}`");
                process::exit(1);
            }
        }
    }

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

    write_scratch_artifact(&scratch, &cfg.artifact_subdir, "cornell_raw.ppm", &raw_ppm).unwrap();
    write_scratch_artifact(&scratch, &cfg.artifact_subdir, "cornell_denoised.ppm", &den_ppm).unwrap();

    let capture_dir = realtime_capture_dir(&scratch);
    let mut swatch_manifests = String::new();

    for spec in &SWATCHES {
        let rt_cap = load_material_capture(&capture_dir, spec.case_id).unwrap_or_else(|e| {
            eprintln!(
                "acceptance: FAIL loading Node 2.5 HDR capture `{}` from {}: {e}",
                spec.case_id,
                capture_dir.display()
            );
            process::exit(1);
        });

        let render_mat = if inject_fault && spec.case_id == "swatch-mid" {
            PbrMaterial::new(Vec3::new(0.15, 0.10, 0.08), spec.metallic, 0.85, 1.0, Vec3::ZERO)
        } else {
            PbrMaterial::new(spec.base_color, spec.metallic, spec.roughness, 1.0, Vec3::ZERO)
        }
        .unwrap_or_else(|e| {
            eprintln!("acceptance: FAIL invalid swatch material `{}`: {e}", spec.case_id);
            process::exit(1);
        });

        let swatch_scene = build_swatch_scene(render_mat, cfg.max_triangles, cfg.coord_abs_max)
            .unwrap_or_else(|e| {
                eprintln!("acceptance: FAIL swatch scene `{}`: {e}", spec.case_id);
                process::exit(1);
            });
        let pt_swatch = render_candidate(
            &swatch_scene,
            RenderParams {
                width: cfg.swatch_width,
                height: cfg.swatch_height,
                spp: cfg.swatch_spp,
                max_depth: 3,
                seed: cfg.seeds[0],
                allow_indirect: true,
            },
        );
        let pt_cap = MaterialCapture {
            schema: "capture_v1".into(),
            renderer_id: "path_tracer_3.5".into(),
            case_id: spec.case_id.into(),
            material_rev: "mat-v1".into(),
            scene_rev: "scene-v1".into(),
            camera_rev: "cam-v1".into(),
            light_rev: "light-v1".into(),
            color_space: "linear_rec709".into(),
            width: cfg.swatch_width,
            height: cfg.swatch_height,
            roughness: spec.roughness,
            metallic: spec.metallic,
            linear_rgb: pt_swatch.radiance.clone(),
        };

        let rep = judge_material_parity(
            Some(&rt_cap),
            Some(&pt_cap),
            cfg.parity_max_rel_rmse,
            cfg.parity_near_black_abs_rmse,
        )
        .unwrap_or_else(|e| {
            eprintln!("acceptance: FAIL parity `{}`: {e}", spec.case_id);
            process::exit(1);
        });

        println!(
            "swatch {}: PASS rel_rmse={:.6} abs_rmse={:.6} ref_rms={:.6}",
            spec.case_id, rep.rel_rmse, rep.abs_rmse, rep.ref_rms
        );

        let pt_ppm =
            encode_linear_as_srgb_ppm(cfg.swatch_width, cfg.swatch_height, &pt_cap.linear_rgb)
                .expect("encode pt swatch ppm");
        let rt_ppm =
            encode_linear_as_srgb_ppm(rt_cap.width, rt_cap.height, &rt_cap.linear_rgb)
                .expect("encode rt swatch ppm");
        let safe_name = spec.case_id.replace('-', "_");
        write_scratch_artifact(
            &scratch,
            &cfg.artifact_subdir,
            &format!("{safe_name}_pt.ppm"),
            &pt_ppm,
        )
        .unwrap();
        write_scratch_artifact(
            &scratch,
            &cfg.artifact_subdir,
            &format!("{safe_name}_rt.ppm"),
            &rt_ppm,
        )
        .unwrap();

        let _ = writeln!(
            &mut swatch_manifests,
            "# {}\nrel_rmse={:.6}\nabs_rmse={:.6}\nref_rms={:.6}\n{}",
            spec.case_id,
            rep.rel_rmse,
            rep.abs_rmse,
            rep.ref_rms,
            pt_cap.to_manifest_text()
        );
    }

    let manifest = format!(
        "suite=node35_acceptance\ncornell={}x{}@{}\nraw_ppm_sha256={}\ndenoised_ppm_sha256={}\n{}",
        cfg.cornell_width,
        cfg.cornell_height,
        cfg.cornell_high_spp,
        sha256_hex(&raw_ppm),
        sha256_hex(&den_ppm),
        swatch_manifests
    );
    let mpath =
        write_scratch_artifact(&scratch, &cfg.artifact_subdir, "manifest.txt", manifest.as_bytes())
            .unwrap();
    println!(
        "path_tracer acceptance: PASS cornell={}x{} spp={} swatches={} manifest={}",
        cfg.cornell_width,
        cfg.cornell_height,
        cfg.cornell_high_spp,
        SWATCHES.len(),
        mpath.display()
    );
}
