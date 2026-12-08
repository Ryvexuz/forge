#![forbid(unsafe_code)]

use std::env;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use rigid_body::PhysicsError;
use rigid_body::replay::{
    FrameEncoder, load_inputs_from_text, load_scene_from_text,
};
use rigid_body::settings::{
    Rigid31Settings, discover_broadsword_root, open_safe_under_root,
};

fn run() -> Result<(), PhysicsError> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut scene_rel: Option<String> = None;
    let mut inputs_rel: Option<String> = None;
    let mut crate_dir: Option<PathBuf> = None;
    let mut steps_opt: Option<u64> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--scene" => {
                i += 1;
                scene_rel = args.get(i).cloned();
            }
            "--inputs" => {
                i += 1;
                inputs_rel = args.get(i).cloned();
            }
            "--crate-dir" => {
                i += 1;
                crate_dir = args.get(i).map(PathBuf::from);
            }
            "--steps" => {
                i += 1;
                let s = args.get(i).ok_or_else(|| PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: "missing value for --steps".to_string(),
                })?;
                steps_opt = Some(s.parse::<u64>().map_err(|_| PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: format!("invalid --steps '{s}'"),
                })?);
            }
            other => {
                return Err(PhysicsError::MalformedSyntax {
                    line: 0,
                    detail: format!("unknown CLI flag '{other}'"),
                });
            }
        }
        i += 1;
    }

    let scene_path = scene_rel.ok_or_else(|| PhysicsError::MissingSetting {
        key: "--scene".to_string(),
    })?;
    let steps = steps_opt.ok_or_else(|| PhysicsError::MissingSetting {
        key: "--steps".to_string(),
    })?;

    let crate_root = match crate_dir {
        Some(p) => p,
        None => env::current_dir().map_err(|e| PhysicsError::Io {
            path: ".".to_string(),
            source: e,
        })?,
    };

    let settings = Rigid31Settings::load_from_crate_dir(&crate_root)?;
    let _discovered = discover_broadsword_root(
        &crate_root,
        settings.rigid31_max_root_search_levels,
        &settings.rigid31_artifact_subdir,
    )?;

    if steps == 0 || steps > settings.rigid31_max_steps {
        return Err(PhysicsError::ResourceLimit {
            context: format!(
                "--steps {steps} outside [1, {}]",
                settings.rigid31_max_steps
            ),
        });
    }

    let scene_bytes =
        open_safe_under_root(&crate_root, &scene_path, settings.rigid31_max_input_bytes)?;
    let scene_text = std::str::from_utf8(&scene_bytes).map_err(|_| PhysicsError::MalformedSyntax {
        line: 0,
        detail: "scene file is not UTF-8".to_string(),
    })?;
    let mut loaded = load_scene_from_text(scene_text, &settings)?;

    let impulses = if let Some(in_rel) = inputs_rel {
        let in_bytes =
            open_safe_under_root(&crate_root, &in_rel, settings.rigid31_max_input_bytes)?;
        let in_text =
            std::str::from_utf8(&in_bytes).map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: "inputs file is not UTF-8".to_string(),
            })?;
        load_inputs_from_text(in_text, &settings)?
    } else {
        Vec::new()
    };

    let stdout = io::stdout();
    let mut writer = BufWriter::with_capacity(256 * 1024, stdout.lock());
    let mut encoder = FrameEncoder::new();
    let mut bytes_written = 0u64;
    encoder.write_header(&loaded.world, &mut writer, &mut bytes_written)?;

    let mut imp_cursor = 0usize;
    let dt = loaded.default_dt;
    for step in 0..steps {
        while imp_cursor < impulses.len() && impulses[imp_cursor].tick == step {
            let imp = &impulses[imp_cursor];
            let bid = *loaded
                .scene_id_to_body
                .get(&imp.body_index_id)
                .ok_or(PhysicsError::StaleHandle {
                    id: imp.body_index_id,
                })?;
            loaded.world.apply_impulse(bid, imp.impulse, imp.offset)?;
            imp_cursor += 1;
        }
        loaded.world.step(dt)?;
        encoder.write_frame(&loaded.world, step, &mut writer, &mut bytes_written)?;
    }

    writer.flush().map_err(|e| PhysicsError::Io {
        path: "<stdout>".to_string(),
        source: e,
    })?;

    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("replay_probe error: {e}");
            ExitCode::FAILURE
        }
    }
}
