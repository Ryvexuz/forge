//! `shell_bench` (`d10`, `d11`, `d12`): headless 20-panel 60 fps benchmark with optional mode cycling.

#[path = "common/demo_panels.rs"]
mod demo_panels;

use demo_panels::{lcg, register_demo_workspace, resolve_asset_path, DemoCore};
use editor_shell::atlas;
use editor_shell::frame::{run_frame, FrameRecorder, RealClock};
use editor_shell::paint::Framebuffer;
use editor_shell::protocol::PanelInputMsg;
use editor_shell::services::CoreAccess;

fn parse_size(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once('x')?;
    let w: u32 = w.parse().ok()?;
    let h: u32 = h.parse().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut panels: Option<usize> = None;
    let mut frames: Option<usize> = None;
    let mut size: Option<(u32, u32)> = None;
    let mut seed: Option<u64> = None;
    let mut atlas_arg: Option<String> = None;
    let mut p99_max_us: Option<u64> = None;
    let mut max_frame_us: Option<u64> = None;
    let mut mode_cycle: Option<usize> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--panels" => {
                i += 1;
                panels = args.get(i).and_then(|s| s.parse().ok());
            }
            "--frames" => {
                i += 1;
                frames = args.get(i).and_then(|s| s.parse().ok());
            }
            "--size" => {
                i += 1;
                size = args.get(i).and_then(|s| parse_size(s));
            }
            "--seed" => {
                i += 1;
                seed = args.get(i).and_then(|s| s.parse().ok());
            }
            "--atlas" => {
                i += 1;
                atlas_arg = args.get(i).cloned();
            }
            "--p99-max-us" => {
                i += 1;
                p99_max_us = args.get(i).and_then(|s| s.parse().ok());
            }
            "--max-frame-us" => {
                i += 1;
                max_frame_us = args.get(i).and_then(|s| s.parse().ok());
            }
            "--mode-cycle" => {
                i += 1;
                mode_cycle = args.get(i).and_then(|s| s.parse().ok());
            }
            other => {
                eprintln!("unknown flag: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let (
        Some(panels),
        Some(frames),
        Some((width, height)),
        Some(seed),
        Some(atlas_arg),
        Some(p99_max_us),
        Some(max_frame_us),
    ) = (
        panels,
        frames,
        size,
        seed,
        atlas_arg,
        p99_max_us,
        max_frame_us,
    )
    else {
        eprintln!("usage: shell_bench --panels <N> --frames <F> --size <WxH> --seed <S> --atlas <PATH> --p99-max-us <US> --max-frame-us <US> [--mode-cycle <K>]");
        std::process::exit(2);
    };
    if panels == 0 || frames == 0 || mode_cycle == Some(0) {
        eprintln!("panels, frames, and mode-cycle must be > 0");
        std::process::exit(2);
    }

    let atlas_path = resolve_asset_path(&atlas_arg);
    let atlas_bytes = match std::fs::read(&atlas_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("failed to read atlas '{}': {e}", atlas_path.display());
            std::process::exit(2);
        }
    };
    let atlas = match atlas::load(&atlas_bytes) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("failed to parse atlas '{}': {e}", atlas_path.display());
            std::process::exit(2);
        }
    };

    let mut core = DemoCore::new(seed);
    let mut ws = register_demo_workspace(panels, seed);
    let mut fb = Framebuffer::new(width, height);
    let clock = RealClock::new();

    let modes = ["model", "render", "engine"];
    let mut rng = seed ^ 0xa5a5_5a5a_f00d_cafe;

    // 60 warm-up frames (uncounted).
    for f in 0..60 {
        rng = lcg(rng);
        let inputs = vec![
            (
                None,
                PanelInputMsg::MouseMove {
                    x: (rng % width as u64) as i32,
                    y: ((rng >> 16) % height as u64) as i32,
                },
            ),
            (
                None,
                PanelInputMsg::Wheel {
                    delta_x: 0,
                    delta_y: if f % 2 == 0 { -120 } else { 120 },
                    x: 100,
                    y: 100,
                },
            ),
        ];
        if let Err(e) = run_frame(&mut ws, &mut core, &atlas, &mut fb, &clock, &inputs) {
            eprintln!("shell_bench: FAIL warmup error: {e}");
            std::process::exit(1);
        }
    }

    let mut recorder = FrameRecorder::new();
    let mut panels_painted_total = 0usize;
    let mut mode_switches = 0usize;
    let mut mode_idx = 0usize;

    for f in 0..frames {
        if let Some(every) = mode_cycle {
            if f % every == 0 {
                mode_idx = (mode_idx + 1) % modes.len();
                if let Err(e) = ws.switch_mode(modes[mode_idx]) {
                    eprintln!("shell_bench: FAIL mode switch error: {e}");
                    std::process::exit(1);
                }
                mode_switches += 1;
            }
        }
        rng = lcg(rng);
        let inputs = vec![
            (
                None,
                PanelInputMsg::MouseMove {
                    x: (rng % width as u64) as i32,
                    y: ((rng >> 16) % height as u64) as i32,
                },
            ),
            (
                None,
                PanelInputMsg::Wheel {
                    delta_x: 0,
                    delta_y: -120,
                    x: 100,
                    y: 100,
                },
            ),
        ];
        match run_frame(&mut ws, &mut core, &atlas, &mut fb, &clock, &inputs) {
            Ok(rep) => {
                recorder.push(rep.frame_us);
                panels_painted_total += rep.panels_painted;
            }
            Err(e) => {
                eprintln!("shell_bench: FAIL frame {f}: {e}");
                std::process::exit(1);
            }
        }
    }

    let stats = recorder.stats().expect("non-empty frame samples");
    let fb_hash = fb.hash_fnv1a64();
    let expected_painted = panels * frames;
    let core_copies = core.copy_call_count();

    let passed = stats.p99_us <= p99_max_us
        && stats.max_us <= max_frame_us
        && panels_painted_total == expected_painted
        && core_copies == 0;

    if !passed {
        println!(
            "shell_bench: FAIL p99_us={} (budget {p99_max_us}) max_us={} (budget {max_frame_us}) panels_painted={panels_painted_total}/{expected_painted} core_copies={core_copies}",
            stats.p99_us, stats.max_us
        );
        std::process::exit(1);
    }

    if mode_cycle.is_some() {
        println!(
            "shell_bench: ok panels={panels} frames={frames} panels_painted={panels_painted_total} mode_switches={mode_switches} core_copies={core_copies} p50_us={} p99_us={} max_us={} fb_hash={fb_hash:016x}",
            stats.p50_us, stats.p99_us, stats.max_us
        );
    } else {
        println!(
            "shell_bench: ok panels={panels} frames={frames} panels_painted={panels_painted_total} p50_us={} p99_us={} max_us={} fb_hash={fb_hash:016x}",
            stats.p50_us, stats.p99_us, stats.max_us
        );
    }
}
