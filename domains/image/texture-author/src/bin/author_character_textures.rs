//! CLI tool to synthesize calibrated character & garment textures into a `.bschar` bundle.
//!
//! Usage:
//!   author_character_textures --in <rest.bschar> --out <textured.bschar> [--scale <1|2|4|8>] [--threads <N>]

use std::path::PathBuf;
use std::process;

use scene::character::CharacterBundle;
use texture_author::character_maps::{
    populate_character_textures_with_config, CharacterTextureConfig,
};

fn print_usage() {
    eprintln!(
        "Usage: author_character_textures --in <rest.bschar> --out <textured.bschar> [--scale <1|2|4|8>] [--threads <N>] [--seed <U64>]"
    );
}

fn parse_args() -> Result<(PathBuf, PathBuf, CharacterTextureConfig), String> {
    let mut in_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut cfg = CharacterTextureConfig::default();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                process::exit(0);
            }
            "--in" => {
                i += 1;
                let v = args.get(i).ok_or("--in requires a path")?;
                in_path = Some(PathBuf::from(v));
            }
            "--out" => {
                i += 1;
                let v = args.get(i).ok_or("--out requires a path")?;
                out_path = Some(PathBuf::from(v));
            }
            "--scale" => {
                i += 1;
                let v = args.get(i).ok_or("--scale requires an integer")?;
                cfg.scale = v
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --scale value: {v}"))?;
            }
            "--threads" => {
                i += 1;
                let v = args.get(i).ok_or("--threads requires an integer")?;
                cfg.num_threads = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --threads value: {v}"))?;
            }
            "--seed" => {
                i += 1;
                let v = args.get(i).ok_or("--seed requires an integer")?;
                cfg.seed = v
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --seed value: {v}"))?;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    cfg.validate().map_err(|e| e.to_string())?;
    let in_path = in_path.ok_or("missing required --in <rest.bschar>")?;
    let out_path = out_path.ok_or("missing required --out <textured.bschar>")?;
    Ok((in_path, out_path, cfg))
}

fn main() {
    let (in_path, out_path, cfg) = match parse_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            print_usage();
            process::exit(2);
        }
    };

    let mut bundle = match CharacterBundle::load(&in_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("failed to load {}: {e}", in_path.display());
            process::exit(1);
        }
    };

    populate_character_textures_with_config(&mut bundle, &cfg);

    if let Err(e) = bundle.validate() {
        eprintln!("bundle validation failed after texture population: {e}");
        process::exit(1);
    }

    if let Err(e) = bundle.save(&out_path) {
        eprintln!("failed to save {}: {e}", out_path.display());
        process::exit(1);
    }

    println!(
        "authored {} textures (scale={}) -> {}",
        bundle.textures.len(),
        cfg.scale,
        out_path.display()
    );
}
