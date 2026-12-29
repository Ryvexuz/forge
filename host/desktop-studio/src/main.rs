//! CLI entrypoint for `broadsword-studio` interactive desktop application.

use std::path::PathBuf;

use desktop_studio::studio_settings::{
    default_user_settings_path, enable_user_settings_on_this_thread,
};
use desktop_studio::{
    StudioCliInputs, analyze_latency_csv_path, export_deliverables_bundle_with_session,
    export_portable_game_package_with_cli, run_interactive_with_assets,
    run_smoke_session_with_options, run_studio_script_file_with_inputs,
};

const EXPORT_PORTABLE_PROJECT_FLAG: &str = "--export-portable-project";
const EXPORT_PORTABLE_PROJECT_USAGE: &str =
    "Usage: broadsword-studio --export-portable-project <source.bsproject> <new-folder>";
const EXPORT_PORTABLE_PROJECT_HELP: &str = "broadsword-studio --export-portable-project <source.bsproject> <new-folder>\nExport a .bsproject and its referenced assets into a new self-contained folder.";

#[derive(Debug, PartialEq, Eq)]
enum PortableProjectCli {
    NotRequested,
    Help,
    Run {
        source: PathBuf,
        destination: PathBuf,
    },
}

fn is_cli_flag(arg: &str) -> bool {
    arg.starts_with("--") || arg == "-h"
}

fn parse_export_portable_project_args(args: &[String]) -> Result<PortableProjectCli, String> {
    if !args.iter().any(|arg| arg == EXPORT_PORTABLE_PROJECT_FLAG) {
        return Ok(PortableProjectCli::NotRequested);
    }
    if args.first().map(String::as_str) != Some(EXPORT_PORTABLE_PROJECT_FLAG) {
        return Err(format!(
            "broadsword_studio: {EXPORT_PORTABLE_PROJECT_FLAG} cannot be combined with other options.\n{EXPORT_PORTABLE_PROJECT_USAGE}"
        ));
    }
    if args.len() == 2 && matches!(args[1].as_str(), "--help" | "-h") {
        return Ok(PortableProjectCli::Help);
    }
    if args[1..].iter().any(|arg| is_cli_flag(arg)) {
        return Err(format!(
            "broadsword_studio: {EXPORT_PORTABLE_PROJECT_FLAG} cannot be combined with other options.\n{EXPORT_PORTABLE_PROJECT_USAGE}"
        ));
    }
    if args.len() != 3 || args[1].trim().is_empty() || args[2].trim().is_empty() {
        return Err(EXPORT_PORTABLE_PROJECT_USAGE.into());
    }
    Ok(PortableProjectCli::Run {
        source: PathBuf::from(&args[1]),
        destination: PathBuf::from(&args[2]),
    })
}

/// Exit with a usage error when `mode` is combined with flags it cannot honour.
fn refuse_with(mode: &str, conflicts: &[(&str, bool)]) {
    let used: Vec<&str> = conflicts
        .iter()
        .filter_map(|(flag, set)| set.then_some(*flag))
        .collect();
    if !used.is_empty() {
        eprintln!(
            "broadsword_studio: {mode} cannot be combined with {}",
            used.join(", ")
        );
        std::process::exit(1);
    }
}

/// Only windowed runs keep the user's theme and shortcuts. Agent, script and
/// headless runs never call this, so they never read or write that file.
fn use_user_settings() {
    if let Some(path) = default_user_settings_path(|key| std::env::var_os(key)) {
        enable_user_settings_on_this_thread(path);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    game_runtime::world::keep_pipelines("desktop-studio");
    match parse_export_portable_project_args(&args) {
        Ok(PortableProjectCli::NotRequested) => {}
        Ok(PortableProjectCli::Help) => {
            println!("{EXPORT_PORTABLE_PROJECT_HELP}");
            return;
        }
        Ok(PortableProjectCli::Run {
            source,
            destination,
        }) => match desktop_studio::session::export_portable_project(
            source.as_path(),
            destination.as_path(),
        ) {
            Ok(exported) => {
                println!(
                    "broadsword_studio: exported portable project to {}",
                    exported.display()
                );
                return;
            }
            Err(err) => {
                eprintln!("broadsword_studio: export-portable-project failed: {err}");
                std::process::exit(1);
            }
        },
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
    if args.first().is_some_and(|arg| arg == "--agent") {
        if args
            .get(1)
            .is_some_and(|arg| arg == "--help" || arg == "-h")
        {
            println!("{}", desktop_studio::agent_stdio::USAGE);
            return;
        }
        if let Err(err) = desktop_studio::agent_stdio::run_agent_stdio(&args[1..]) {
            eprintln!("broadsword_studio: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "--trails") {
        if args.len() != 2 || args[1].starts_with("--") {
            eprintln!("Usage: broadsword-studio --trails <trusted-local-directory>");
            std::process::exit(1);
        }
        use_user_settings();
        if let Err(err) = desktop_studio::run_trails(args[1].as_ref()) {
            eprintln!("broadsword_studio: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "--notebook") {
        if args.len() != 2 || args[1].starts_with("--") {
            eprintln!("Usage: broadsword-studio --notebook <trusted-local.book>");
            std::process::exit(1);
        }
        use_user_settings();
        if let Err(err) = desktop_studio::run_notebook(args[1].as_ref()) {
            eprintln!("broadsword_studio: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|arg| arg == "--engineering") {
        let path = match args.as_slice() {
            [flag, path, headless] | [headless, flag, path]
                if flag == "--engineering"
                    && headless == "--headless"
                    && !path.starts_with("--") =>
            {
                path
            }
            _ => {
                eprintln!(
                    "Usage: broadsword-studio --engineering <project.bseng|project.bs> --headless\n\
                     Interactive live link: CAD Study `study_link <path>` then `study_link_reload`."
                );
                std::process::exit(1);
            }
        };
        match desktop_studio::engineering_project::run_engineering_headless(path.as_ref()) {
            Ok(report) => println!("{report}"),
            Err(err) => {
                eprintln!("broadsword_studio: {err}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "--cut") {
        if args.len() != 2 || args[1].starts_with("--") {
            eprintln!("Usage: broadsword-studio --cut <trusted-local-directory>");
            std::process::exit(1);
        }
        use_user_settings();
        if let Err(err) = desktop_studio::run_offline_cut(args[1].as_ref()) {
            eprintln!("broadsword_studio: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "--mix") {
        if args.len() != 2 || args[1].starts_with("--") {
            eprintln!("Usage: broadsword-studio --mix <local-project.daw>");
            std::process::exit(1);
        }
        use_user_settings();
        if let Err(err) = desktop_studio::run_offline_mix(args[1].as_ref()) {
            eprintln!("broadsword_studio: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args.first().is_some_and(|arg| arg == "--debug-rust") {
        if args.len() != 3 || args[1..].iter().any(|arg| arg.starts_with("--")) {
            eprintln!("Usage: broadsword-studio --debug-rust <trusted-program> <source.rs>");
            std::process::exit(1);
        }
        use_user_settings();
        if let Err(err) = desktop_studio::run_rust_debug(args[1].as_ref(), args[2].as_ref()) {
            eprintln!("broadsword_studio: {err}");
            std::process::exit(1);
        }
        return;
    }
    if args.is_empty() {
        use_user_settings();
        if let Err(err) = run_interactive_with_assets(None, None, None, None, None, false, None) {
            eprintln!("broadsword_studio: error: {err}");
            std::process::exit(1);
        }
        return;
    }

    let mut smoke_frames: Option<usize> = None;
    let mut level_path: Option<PathBuf> = None;
    let mut obj_path: Option<PathBuf> = None;
    let mut glb_path: Option<PathBuf> = None;
    let mut session_path: Option<PathBuf> = None;
    let mut latency_csv_path: Option<PathBuf> = None;
    let mut script_path: Option<PathBuf> = None;
    let mut deliverables_dir: Option<PathBuf> = None;
    let mut package_game_dir: Option<PathBuf> = None;
    let mut analyze_latency_path: Option<PathBuf> = None;
    let mut assets_dir: Option<PathBuf> = None;
    let mut start_playtest = false;
    let mut corrupt = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--level" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --level requires a .bslevel path");
                    std::process::exit(1);
                };
                level_path = Some(PathBuf::from(raw));
            }
            "--obj" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --obj requires a .obj path");
                    std::process::exit(1);
                };
                obj_path = Some(PathBuf::from(raw));
            }
            "--glb" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --glb requires a .glb path");
                    std::process::exit(1);
                };
                glb_path = Some(PathBuf::from(raw));
            }
            "--session" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!(
                        "broadsword_studio: --session requires a .bssession path. Open a numbered .recovery-NNN.bssession file the same way."
                    );
                    std::process::exit(1);
                };
                session_path = Some(PathBuf::from(raw));
            }
            "--log-latency" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --log-latency requires a .csv path");
                    std::process::exit(1);
                };
                latency_csv_path = Some(PathBuf::from(raw));
            }
            "--script" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --script requires a script file path");
                    std::process::exit(1);
                };
                script_path = Some(PathBuf::from(raw));
            }
            "--export-deliverables" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!(
                        "broadsword_studio: --export-deliverables requires an output directory"
                    );
                    std::process::exit(1);
                };
                deliverables_dir = Some(PathBuf::from(raw));
            }
            "--package-game" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --package-game requires an output directory");
                    std::process::exit(1);
                };
                package_game_dir = Some(PathBuf::from(raw));
            }
            "--analyze-latency" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --analyze-latency requires a .csv file path");
                    std::process::exit(1);
                };
                analyze_latency_path = Some(PathBuf::from(raw));
            }
            "--smoke-frames" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --smoke-frames requires a positive integer");
                    std::process::exit(1);
                };
                match raw.parse::<usize>() {
                    Ok(n) if n > 0 => smoke_frames = Some(n),
                    _ => {
                        eprintln!("broadsword_studio: invalid frame count '{raw}'");
                        std::process::exit(1);
                    }
                }
            }
            "--assets" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    eprintln!("broadsword_studio: --assets requires a directory to watch");
                    std::process::exit(1);
                };
                assets_dir = Some(PathBuf::from(raw));
            }
            "--play" => {
                start_playtest = true;
            }
            "--corrupt-studio" => {
                corrupt = true;
            }
            "--help" | "-h" => {
                println!(
                    "broadsword-studio --trails <trusted-local-directory>\nCreate a Habit level or use Open Last in an existing project folder."
                );
                println!(
                    "broadsword-studio --notebook <trusted-local.book>\nRun and edit a Matrix Lang notebook in Sim. Save Copy writes a new sibling."
                );
                println!(
                    "broadsword-studio --cut <trusted-local-directory>\nEdit a Glass Orchard cut and export a new MOV."
                );
                println!(
                    "broadsword-studio --mix <local-project.daw>\nOpen a four-strip recording for offline editing and export."
                );
                println!(
                    "broadsword-studio --debug-rust <trusted-program> <source.rs>\nOpens a read-only preview. Select a line and click Break + Run to execute."
                );
                println!(
                    "broadsword-studio --agent [--mcp] [--grant <scope>,...] [--out <dir>] [--max-commands <n>] [--deny <tool>]\nServe local JSON-RPC (MCP with --mcp) on stdin/stdout. Read-only unless granted. See --agent --help."
                );
                println!("{EXPORT_PORTABLE_PROJECT_HELP}");
                println!(
                    "Usage: broadsword-studio [--level <path.bslevel>] [--obj <path.obj>] [--glb <path.glb>] [--session <path.bssession>] [--log-latency <path.csv>] [--analyze-latency <path.csv>] [--script <path.bs>] [--play] [--export-deliverables <dir>] [--package-game <dir>] [--smoke-frames <n>] [--corrupt-studio] [--assets <dir>]\nInteractive --session keeps a numbered recovery copy beside the project during edits. After interruption open that copy with --session.\n--script loads --session/--level/--obj/--glb/--assets first; project_save writes back to --session.\n--export-deliverables writes a 12-file sample bundle. Optional --session <path> supplies saved controls.\nPNG uses the paint canvas with any active image layers composited. GLB shows a generated hero with that paint. STEP, STL and NC use the CAD preset.\nWAV uses the four-beat pattern. EDL uses the clip list. MP4 records a 30-frame viewport preview with pattern audio.\nGerber and drill use the grid board. SVG and BSLEVEL use the Geo preset. Imported meshes, DAW takes and authored PCB documents remain separate.\nIn the window: Ctrl+S Save, Ctrl+Shift+S Save As, Ctrl+O Open, Ctrl+N New, F6/F7 quick save/reload, Ctrl+L / Ctrl+Shift+L level save/load.\nThe window remembers theme and shortcuts per user; BROADSWORD_STUDIO_SETTINGS names another file, or turns this off when empty."
                );
                return;
            }
            other => {
                eprintln!("broadsword_studio: unknown argument '{other}'");
                std::process::exit(1);
            }
        }
        i += 1;
    }

    let inputs = StudioCliInputs {
        session: session_path.as_deref(),
        level: level_path.as_deref(),
        obj: obj_path.as_deref(),
        glb: glb_path.as_deref(),
        assets: assets_dir.as_deref(),
    };
    let headless_only = [
        ("--package-game", package_game_dir.is_some()),
        ("--analyze-latency", analyze_latency_path.is_some()),
        ("--smoke-frames", smoke_frames.is_some()),
        ("--corrupt-studio", corrupt),
        ("--play", start_playtest),
        ("--log-latency", latency_csv_path.is_some()),
    ];
    if let Some(script) = script_path {
        let mut conflicts = headless_only.to_vec();
        conflicts.push(("--export-deliverables", deliverables_dir.is_some()));
        refuse_with("--script", &conflicts);
        match run_studio_script_file_with_inputs(&script, inputs) {
            Ok(summary) => {
                println!("broadsword_studio: {summary}");
                return;
            }
            Err(err) => {
                eprintln!("broadsword_studio: script failed: {err}");
                std::process::exit(1);
            }
        }
    }

    if let Some(dir) = deliverables_dir {
        let mut conflicts = headless_only.to_vec();
        conflicts.extend([
            ("--level", level_path.is_some()),
            ("--obj", obj_path.is_some()),
            ("--glb", glb_path.is_some()),
            ("--assets", assets_dir.is_some()),
        ]);
        refuse_with("--export-deliverables", &conflicts);
        match export_deliverables_bundle_with_session(&dir, session_path.as_deref()) {
            Ok(summary) => {
                println!("broadsword_studio: {summary}");
                return;
            }
            Err(err) => {
                eprintln!("broadsword_studio: export-deliverables failed: {err}");
                std::process::exit(1);
            }
        }
    }

    if let Some(dir) = package_game_dir {
        match export_portable_game_package_with_cli(
            &dir,
            None,
            level_path.as_deref(),
            obj_path.as_deref(),
            glb_path.as_deref(),
            session_path.as_deref(),
        ) {
            Ok(summary) => {
                println!("broadsword_studio: {summary}");
                return;
            }
            Err(err) => {
                eprintln!("broadsword_studio: package-game failed: {err}");
                std::process::exit(1);
            }
        }
    }

    if let Some(csv_path) = analyze_latency_path {
        match analyze_latency_csv_path(&csv_path) {
            Ok(report) => {
                println!("broadsword_studio: {}", report.summary_line());
                if !report.within_budget_16ms {
                    eprintln!(
                        "broadsword_studio: latency p99 {:.3} ms exceeded 16.670 ms budget",
                        report.p99_ms
                    );
                    std::process::exit(1);
                }
                return;
            }
            Err(err) => {
                eprintln!("broadsword_studio: analyze-latency failed: {err}");
                std::process::exit(1);
            }
        }
    }

    if smoke_frames.is_none() && !corrupt {
        use_user_settings();
        if let Err(err) = run_interactive_with_assets(
            level_path.as_deref(),
            obj_path.as_deref(),
            glb_path.as_deref(),
            session_path.as_deref(),
            latency_csv_path.as_deref(),
            start_playtest,
            assets_dir.as_deref(),
        ) {
            eprintln!("broadsword_studio: error: {err}");
            std::process::exit(1);
        }
        return;
    }

    let frames = smoke_frames.unwrap_or(9);
    match run_smoke_session_with_options(
        level_path.as_deref(),
        glb_path.as_deref(),
        session_path.as_deref(),
        start_playtest,
        frames,
        corrupt,
    ) {
        Ok(report) => {
            println!(
                "broadsword_studio: ok frames={} studios={} distinct_hashes={} core_copies={} adaptive_tris={} far_voxels={} sculpt_refits={} gpu={} window={} presenter_mode={} adapter=\"{}\" ui_composite_ms={:.3} frame_p50_ms={:.3} frame_p95_ms={:.3} frame_p99_ms={:.3}",
                report.frames,
                report.studios_visited,
                report.distinct_hashes,
                report.core_copies,
                report.adaptive_source_tris,
                report.max_far_voxels,
                report.sculpt_refits,
                report.gpu_active,
                report.window_backend,
                report.presenter_mode,
                report.presenter_adapter,
                report.ui_composite_us as f64 / 1000.0,
                report.frame_p50_us as f64 / 1000.0,
                report.frame_p95_us as f64 / 1000.0,
                report.frame_p99_us as f64 / 1000.0
            );
        }
        Err(err) => {
            eprintln!("broadsword_studio: failed: {err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EXPORT_PORTABLE_PROJECT_HELP, EXPORT_PORTABLE_PROJECT_USAGE, PortableProjectCli,
        parse_export_portable_project_args,
    };
    use std::path::PathBuf;

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    #[test]
    fn export_portable_project_cli_ignores_unrelated_args() {
        for args in [
            &[] as &[&str],
            &["--help"],
            &["-h"],
            &["--session", "demo.bssession"],
            &["--play"],
        ] {
            assert_eq!(
                parse_export_portable_project_args(&owned(args)),
                Ok(PortableProjectCli::NotRequested),
                "{args:?}"
            );
        }
    }

    #[test]
    fn export_portable_project_cli_parses_source_and_destination() {
        assert_eq!(
            parse_export_portable_project_args(&owned(&[
                "--export-portable-project",
                "demo.bsproject",
                "portable_out",
            ])),
            Ok(PortableProjectCli::Run {
                source: PathBuf::from("demo.bsproject"),
                destination: PathBuf::from("portable_out"),
            })
        );
        assert_eq!(
            parse_export_portable_project_args(&owned(&[
                "--export-portable-project",
                "my projects/hero scene.bsproject",
                "out dir/portable copy",
            ])),
            Ok(PortableProjectCli::Run {
                source: PathBuf::from("my projects/hero scene.bsproject"),
                destination: PathBuf::from("out dir/portable copy"),
            })
        );
    }

    #[test]
    fn export_portable_project_cli_supports_help() {
        assert!(
            EXPORT_PORTABLE_PROJECT_HELP
                .contains("--export-portable-project <source.bsproject> <new-folder>")
        );
        for flag in ["--help", "-h"] {
            assert_eq!(
                parse_export_portable_project_args(&owned(&["--export-portable-project", flag])),
                Ok(PortableProjectCli::Help),
                "{flag}"
            );
        }
    }

    #[test]
    fn export_portable_project_cli_rejects_missing_extra_or_blank_args() {
        for args in [
            &["--export-portable-project"][..],
            &["--export-portable-project", "demo.bsproject"],
            &["--export-portable-project", "demo.bsproject", "out", "extra"],
            &["--export-portable-project", "", "out"],
            &["--export-portable-project", "   ", "out"],
            &["--export-portable-project", "demo.bsproject", ""],
            &["--export-portable-project", "demo.bsproject", "   "],
        ] {
            let err = parse_export_portable_project_args(&owned(args)).unwrap_err();
            assert!(
                err.contains(EXPORT_PORTABLE_PROJECT_USAGE),
                "{args:?} -> {err}"
            );
        }
    }

    #[test]
    fn export_portable_project_cli_is_mutually_exclusive_with_other_options() {
        for args in [
            &["--export-portable-project", "demo.bsproject", "out", "--play"][..],
            &[
                "--export-portable-project",
                "demo.bsproject",
                "out",
                "--session",
                "demo.bssession",
            ],
            &[
                "--export-portable-project",
                "demo.bsproject",
                "out",
                "--package-game",
                "pkg",
            ],
            &[
                "--export-portable-project",
                "demo.bsproject",
                "out",
                "--export-deliverables",
                "bundle",
            ],
            &[
                "--export-portable-project",
                "demo.bsproject",
                "out",
                "--script",
                "edit.bs",
            ],
            &[
                "--export-portable-project",
                "demo.bsproject",
                "out",
                "--smoke-frames",
                "4",
            ],
            &["--export-portable-project", "demo.bsproject", "out", "-h"],
            &["--export-portable-project", "--help", "--play"],
            &["--play", "--export-portable-project", "demo.bsproject", "out"],
            &[
                "--session",
                "demo.bssession",
                "--export-portable-project",
                "demo.bsproject",
                "out",
            ],
            &[
                "--agent",
                "--export-portable-project",
                "demo.bsproject",
                "out",
            ],
            &["--help", "--export-portable-project"],
            &["--export-portable-project", "--session", "out"],
            &["--export-portable-project", "demo.bsproject", "--play"],
            &[
                "--export-portable-project",
                "demo.bsproject",
                "--export-portable-project",
            ],
        ] {
            let err = parse_export_portable_project_args(&owned(args)).unwrap_err();
            assert!(
                err.contains("cannot be combined") && err.contains(EXPORT_PORTABLE_PROJECT_USAGE),
                "{args:?} -> {err}"
            );
        }
    }
}
