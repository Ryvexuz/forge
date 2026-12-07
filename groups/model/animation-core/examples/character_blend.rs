use animation_core::clip::blend_poses;
use animation_core::gltf_import::import_rigged_gltf;
use animation_core::ik::{
    apply_foot_ik, BipedFootConfig, Heightfield, LegChain, SlopeTerrain, StanceLock,
};
use std::path::PathBuf;
use std::process;

struct Config {
    character: Option<PathBuf>,
    seconds: f64,
    slope_deg: f64,
    corrupt_blend: bool,
}

fn parse_args() -> Result<Config, String> {
    let mut cfg = Config {
        character: None,
        seconds: 10.0,
        slope_deg: 20.0,
        corrupt_blend: false,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--character" => {
                i += 1;
                let v = args.get(i).ok_or("--character requires a path")?;
                cfg.character = Some(PathBuf::from(v));
            }
            "--seconds" => {
                i += 1;
                let v = args.get(i).ok_or("--seconds requires a value")?;
                cfg.seconds = v.parse().map_err(|_| format!("invalid --seconds: {v}"))?;
            }
            "--slope-deg" => {
                i += 1;
                let v = args.get(i).ok_or("--slope-deg requires a value")?;
                cfg.slope_deg = v.parse().map_err(|_| format!("invalid --slope-deg: {v}"))?;
            }
            "--corrupt-blend" => cfg.corrupt_blend = true,
            other => return Err(format!("unknown flag: {other}")),
        }
        i += 1;
    }
    Ok(cfg)
}

fn main() {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            println!("character_blend: FAIL args {e}");
            process::exit(1);
        }
    };

    let char_path = cfg.character.unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rigged_biped.gltf")
    });
    let gltf_text = match std::fs::read_to_string(&char_path) {
        Ok(s) => s,
        Err(e) => {
            println!("character_blend: FAIL read {}: {e}", char_path.display());
            process::exit(1);
        }
    };
    let imported = match import_rigged_gltf(&gltf_text, &[]) {
        Ok(c) => c,
        Err(e) => {
            println!("character_blend: FAIL import {e}");
            process::exit(1);
        }
    };

    let walk = imported.clips.iter().find(|c| c.name == "walk");
    let run = imported.clips.iter().find(|c| c.name == "run");
    let (Some(walk), Some(run)) = (walk, run) else {
        println!("character_blend: FAIL missing walk or run clip");
        process::exit(1);
    };

    let left_leg = LegChain {
        hip: 1,
        knee: 2,
        ankle: 3,
    };
    let right_leg = LegChain {
        hip: 4,
        knee: 5,
        ankle: 6,
    };
    let terrain = SlopeTerrain {
        slope_deg: cfg.slope_deg,
    };

    let fps = 60.0;
    let total_frames = (cfg.seconds * fps).round() as usize;
    let dt = 1.0 / fps;
    let mut z_pos = 0.0;
    let mut stance_lock = StanceLock::default();
    let mut max_foot_err = 0.0f64;
    let mut max_slip = 0.0f64;
    let mut max_angle_step_deg = 0.0f64;
    let mut prev_pose = None::<animation_core::skeleton::Pose>;

    for frame in 0..total_frames {
        let time = frame as f64 * dt;
        let alpha = if total_frames > 1 {
            frame as f64 / (total_frames - 1) as f64
        } else {
            0.0
        };
        let weight = if cfg.corrupt_blend {
            if alpha < 0.5 {
                0.0
            } else {
                1.0
            }
        } else {
            alpha
        };

        let speed = 0.45 + 0.30 * weight;
        z_pos += speed * dt;

        let walk_pose = walk.sample(&imported.skeleton, time, true);
        let run_pose = run.sample(&imported.skeleton, time, true);
        let mut pose = match blend_poses(&walk_pose, &run_pose, weight) {
            Ok(p) => p,
            Err(e) => {
                println!("character_blend: FAIL blend {e}");
                process::exit(1);
            }
        };

        if let Some(prev) = &prev_pose {
            for (a, b) in prev.locals.iter().zip(pose.locals.iter()) {
                let deg = a.rotation.angle_between(b.rotation).to_degrees();
                if deg > max_angle_step_deg {
                    max_angle_step_deg = deg;
                }
            }
        }
        prev_pose = Some(pose.clone());

        if max_angle_step_deg > 10.0 {
            println!(
                "character_blend: FAIL continuity frame={frame} step_deg={max_angle_step_deg:.3}"
            );
            process::exit(1);
        }

        let phase = (time / walk.duration).fract();
        let left_stance = phase < 0.5;
        let right_stance = phase >= 0.5;

        pose.locals[0].translation.z = z_pos;
        pose.locals[0].translation.y += terrain.height_at(0.0, z_pos);

        let biped_cfg = BipedFootConfig {
            pelvis_joint: 0,
            left: left_leg,
            right: right_leg,
            sole_offset: 0.0,
        };
        let report = match apply_foot_ik(
            &imported.skeleton,
            &mut pose,
            &terrain,
            biped_cfg,
            left_stance,
            right_stance,
            &mut stance_lock,
        ) {
            Ok(r) => r,
            Err(e) => {
                println!("character_blend: FAIL foot_ik {e}");
                process::exit(1);
            }
        };

        max_foot_err = max_foot_err.max(report.max_ground_error);
        max_slip = max_slip.max(report.max_stance_slip);
        if max_foot_err > 0.005 || max_slip > 0.005 {
            println!(
                "character_blend: FAIL foot_budget frame={frame} foot_err={max_foot_err:.6} slip={max_slip:.6}"
            );
            process::exit(1);
        }
    }

    println!(
        "character_blend: ok joints={} frames={} slope_deg={:.1} max_angle_step_deg={max_angle_step_deg:.3} max_foot_err_m={max_foot_err:.6} max_slip_m={max_slip:.6}",
        imported.skeleton.joints.len(),
        total_frames,
        cfg.slope_deg,
    );
}
