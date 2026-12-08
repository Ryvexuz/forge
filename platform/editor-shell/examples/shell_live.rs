//! `shell_live` (`d13`, `d14`): interactive desktop Win32 windowed shell (never run in `cargo test`).

#[path = "common/demo_panels.rs"]
mod demo_panels;

use demo_panels::{register_demo_workspace, resolve_asset_path, resolve_scratch_output, DemoCore};
use editor_shell::atlas;
use editor_shell::dock::{DropPlacement, PanelId, Rect};
use editor_shell::frame::{run_frame, Clock, FrameRecorder, RealClock};
use editor_shell::layout_file;
use editor_shell::paint::Framebuffer;
use editor_shell::protocol::PanelInputMsg;
use editor_shell::win32::ShellWindow;
use std::time::Duration;

fn drop_zone_for(rect: Rect, x: i32, y: i32) -> DropPlacement {
    let margin_x = (rect.w / 4).max(1);
    let margin_y = (rect.h / 4).max(1);
    if x < rect.x + margin_x {
        DropPlacement::SplitLeft
    } else if x >= rect.x + rect.w - margin_x {
        DropPlacement::SplitRight
    } else if y < rect.y + margin_y {
        DropPlacement::SplitTop
    } else if y >= rect.y + rect.h - margin_y {
        DropPlacement::SplitBottom
    } else {
        DropPlacement::Tab
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut panels: Option<usize> = None;
    let mut seconds: Option<u64> = None;
    let mut atlas_arg: Option<String> = None;
    let mut p99_max_us: Option<u64> = None;
    let mut max_frame_us: Option<u64> = None;
    let mut layout_file_arg: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--panels" => {
                i += 1;
                panels = args.get(i).and_then(|s| s.parse().ok());
            }
            "--seconds" => {
                i += 1;
                seconds = args.get(i).and_then(|s| s.parse().ok());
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
            "--layout-file" => {
                i += 1;
                layout_file_arg = args.get(i).cloned();
            }
            other => {
                eprintln!("unknown flag: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let (Some(panels), Some(seconds), Some(atlas_arg), Some(p99_max_us), Some(max_frame_us)) =
        (panels, seconds, atlas_arg, p99_max_us, max_frame_us)
    else {
        eprintln!("usage: shell_live --panels <N> --seconds <S> --atlas <PATH> --p99-max-us <US> --max-frame-us <US> [--layout-file <PATH>]");
        std::process::exit(2);
    };

    let atlas_path = resolve_asset_path(&atlas_arg);
    let atlas_bytes = std::fs::read(&atlas_path).unwrap_or_else(|e| {
        eprintln!("failed to read atlas '{}': {e}", atlas_path.display());
        std::process::exit(2);
    });
    let atlas = atlas::load(&atlas_bytes).unwrap_or_else(|e| {
        eprintln!("failed to parse atlas: {e}");
        std::process::exit(2);
    });

    let mut core = DemoCore::new(1);
    let mut ws = register_demo_workspace(panels, 1);

    let layout_path = layout_file_arg.as_deref().map(resolve_scratch_output);
    if let Some(lp) = &layout_path {
        if lp.exists() {
            let text = std::fs::read_to_string(lp).unwrap_or_else(|e| {
                eprintln!("failed to read layout '{}': {e}", lp.display());
                std::process::exit(1);
            });
            layout_file::load_into(&mut ws.layout, &text).unwrap_or_else(|e| {
                eprintln!("failed to parse layout '{}': {e}", lp.display());
                std::process::exit(1);
            });
        }
    }

    let mut win = ShellWindow::open("Broadsword Editor Shell", 1280, 720).unwrap_or_else(|e| {
        eprintln!("shell_live: FAIL {e}");
        std::process::exit(1);
    });
    let (w0, h0) = win.size();
    let mut fb = Framebuffer::new(w0.max(64) as u32, h0.max(64) as u32);
    let clock = RealClock::new();
    let mut recorder = FrameRecorder::new();

    let total_budget_us = seconds * 1_000_000;
    let start_us = clock.now_us();
    let mut next_frame_us = start_us;
    let frame_period_us = 16_667u64;
    let mut dragging: Option<PanelId> = None;
    let modes = ["model", "render", "engine"];
    let mut mode_idx = 0usize;

    while !win.close_requested() && clock.now_us().saturating_sub(start_us) < total_budget_us {
        let frame_t0 = clock.now_us();
        let events = win.pump_events();
        let (ww, wh) = win.size();
        fb.resize(ww.max(64) as u32, wh.max(64) as u32);

        let mut routed = Vec::with_capacity(events.len());
        for ev in events {
            match &ev {
                PanelInputMsg::Key {
                    code: 0x09, // VK_TAB cycles mode
                    down: true,
                    ..
                } => {
                    mode_idx = (mode_idx + 1) % modes.len();
                    let _ = ws.switch_mode(modes[mode_idx]);
                }
                PanelInputMsg::MouseButton {
                    button: 0,
                    down: true,
                    x,
                    y,
                } => {
                    if let Some(tree) = ws.layout.active_tree() {
                        if let Ok(rects) = tree.rects(fb.width as i32, fb.height as i32) {
                            for (pid, r) in rects {
                                if r.contains(*x, *y) && *y < r.y + ws.theme.header_height {
                                    dragging = Some(pid);
                                    break;
                                }
                            }
                        }
                    }
                }
                PanelInputMsg::MouseButton {
                    button: 0,
                    down: false,
                    x,
                    y,
                } => {
                    if let Some(src_pid) = dragging.take() {
                        if let Some(tree) = ws.layout.active_tree_mut() {
                            if let Ok(rects) = tree.rects(fb.width as i32, fb.height as i32) {
                                for (target_pid, r) in rects {
                                    if target_pid != src_pid && r.contains(*x, *y) {
                                        let zone = drop_zone_for(r, *x, *y);
                                        let _ = tree.move_panel(src_pid, target_pid, zone);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            routed.push((None, ev));
        }

        if let Err(e) = run_frame(&mut ws, &mut core, &atlas, &mut fb, &clock, &routed) {
            eprintln!("shell_live: FAIL {e}");
            std::process::exit(1);
        }
        if let Err(e) = win.present(&fb) {
            eprintln!("shell_live: FAIL present: {e}");
            std::process::exit(1);
        }
        let work_us = clock.now_us().saturating_sub(frame_t0);
        recorder.push(work_us);

        next_frame_us += frame_period_us;
        let now = clock.now_us();
        if next_frame_us > now {
            let sleep_us = next_frame_us - now;
            if sleep_us > 1500 {
                std::thread::sleep(Duration::from_micros(sleep_us - 1000));
            }
            while clock.now_us() < next_frame_us {
                std::hint::spin_loop();
            }
        }
    }

    if let Some(lp) = &layout_path {
        if let Some(parent) = lp.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let text = layout_file::save(&ws.layout);
        if let Err(e) = std::fs::write(lp, text) {
            eprintln!("shell_live: FAIL saving layout '{}': {e}", lp.display());
            std::process::exit(1);
        }
    }

    let stats = recorder.stats().unwrap_or(editor_shell::frame::FrameStats {
        count: 0,
        p50_us: 0,
        p99_us: 0,
        max_us: 0,
    });
    let min_frames = (seconds as usize * 60) * 99 / 100;
    if stats.p99_us > p99_max_us || stats.max_us > max_frame_us || stats.count < min_frames {
        println!(
            "shell_live: FAIL panels={panels} frames={} p50_us={} p99_us={} max_us={}",
            stats.count, stats.p50_us, stats.p99_us, stats.max_us
        );
        std::process::exit(1);
    }

    println!(
        "shell_live: ok panels={panels} frames={} p50_us={} p99_us={} max_us={}",
        stats.count, stats.p50_us, stats.p99_us, stats.max_us
    );
}
