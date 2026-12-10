use std::env;
use std::path::PathBuf;
use std::process;

#[allow(deprecated)]
use character_assets::{
    fit_bundle_to_reference, generate_character_bundle, measure_landmarks, CharacterGenConfig,
    FitTargetConfig, ReferenceSilhouetteProfile,
};
use scene::character::CharacterBundle;

fn usage() -> ! {
    eprintln!(
        "Usage:\n  \
         character-assets --out <path.bschar> [--subdiv <N>] [--hair-strands <N>] [--fit-config <toml>] [--fit-profile <txt>]\n  \
         character-assets fit-reference [--in <in.bschar>] --out <out.bschar> [--subdiv <N>] [--hair-strands <N>] [--fit-config <toml>] [--fit-profile <txt>]"
    );
    process::exit(2);
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }

    let is_fit_subcmd = args.first().map(String::as_str) == Some("fit-reference");
    let start_idx = usize::from(is_fit_subcmd);

    let mut in_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut fit_config_path: Option<PathBuf> = None;
    let mut fit_profile_path: Option<PathBuf> = None;
    let mut cfg = CharacterGenConfig::default();

    let mut i = start_idx;
    while i < args.len() {
        match args[i].as_str() {
            "--in" => {
                i += 1;
                in_path = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "--out" => {
                i += 1;
                out_path = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "--subdiv" => {
                i += 1;
                cfg.subdiv_levels = args
                    .get(i)
                    .unwrap_or_else(|| usage())
                    .parse()
                    .unwrap_or_else(|_| usage());
            }
            "--hair-strands" => {
                i += 1;
                cfg.hair_strands = args
                    .get(i)
                    .unwrap_or_else(|| usage())
                    .parse()
                    .unwrap_or_else(|_| usage());
            }
            "--fit-config" => {
                i += 1;
                fit_config_path = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "--fit-profile" => {
                i += 1;
                fit_profile_path = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "--help" | "-h" => usage(),
            other => {
                eprintln!("Unknown argument: {other}");
                usage();
            }
        }
        i += 1;
    }

    let out = out_path.unwrap_or_else(|| usage());

    let mut bundle = if let Some(ip) = in_path {
        CharacterBundle::load(&ip).unwrap_or_else(|e| {
            eprintln!("Failed to load {}: {e}", ip.display());
            process::exit(1);
        })
    } else {
        generate_character_bundle(&cfg).unwrap_or_else(|e| {
            eprintln!("Failed to generate character bundle: {e}");
            process::exit(1);
        })
    };

    if is_fit_subcmd || fit_config_path.is_some() || fit_profile_path.is_some() {
        let fit_cfg = if let Some(fp) = fit_profile_path {
            let prof = ReferenceSilhouetteProfile::load_file(&fp).unwrap_or_else(|e| {
                eprintln!("Failed to load fit profile {}: {e}", fp.display());
                process::exit(1);
            });
            let cur = measure_landmarks(&bundle);
            prof.to_fit_target_config(&cur)
        } else if let Some(fc) = fit_config_path {
            FitTargetConfig::load_file(&fc).unwrap_or_else(|e| {
                eprintln!("Failed to load fit config {}: {e}", fc.display());
                process::exit(1);
            })
        } else {
            FitTargetConfig::default()
        };
        #[allow(deprecated)]
        let report = fit_bundle_to_reference(&mut bundle, &fit_cfg).unwrap_or_else(|e| {
            eprintln!("fit-reference failed: {e}");
            process::exit(1);
        });
        println!(
            "fit-reference: displaced={} waist_hw={:.4}->{:.4} hip_hw={:.4}->{:.4} bust_z={:.4}->{:.4}",
            report.displaced_vertices,
            report.before.waist_half_width_m,
            report.after.waist_half_width_m,
            report.before.hip_half_width_m,
            report.after.hip_half_width_m,
            report.before.bust_max_z_m,
            report.after.bust_max_z_m,
        );
    }

    bundle.save(&out).unwrap_or_else(|e| {
        eprintln!("Failed to write {}: {e}", out.display());
        process::exit(1);
    });

    let total_tris: usize = bundle.submeshes.iter().map(|s| s.indices.len()).sum();
    println!(
        "wrote {} (bones={}, submeshes={}, tris={}, hair_strands={}, panels={})",
        out.display(),
        bundle.skeleton.bones.len(),
        bundle.submeshes.len(),
        total_tris,
        bundle.hair.strands.len(),
        bundle.turnaround.panels.len(),
    );
}
