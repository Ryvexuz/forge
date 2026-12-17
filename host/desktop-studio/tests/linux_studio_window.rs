//! Main-thread Linux live Studio window + Vulkan presenter test (`harness = false`).
//!
//! Runs SDL3 + `gpu::SurfacePresenter` on the process main thread (Risk R7).
//! Skips ONLY when neither `WAYLAND_DISPLAY` nor `DISPLAY` is available (e.g. headless CI),
//! with an explicit skip message. When a display is present, opens a real Studio window,
//! asserts Vulkan `wgpu-surface` presentation with zero skipped frames, verifies optional
//! swapchain readback (`FORGE_SURFACE_READBACK=1`), and closes cleanly.

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("SKIP linux_studio_window: Linux-only display test");
}

#[cfg(target_os = "linux")]
fn main() {
    if let Err(err) = run() {
        eprintln!("linux_studio_window FAIL: {err}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
fn run() -> Result<(), String> {
    use desktop_studio::DesktopStudioApp;
    use desktop_studio::viewport::{STUDIO_ORDER, VIEWPORT_HEIGHT, VIEWPORT_WIDTH};
    use desktop_studio::win32_host::{Placement, PresenterMode, Win32Window};
    use mediaio::png::{PngColorType, encode_png_raw};
    use std::env;
    use std::time::Instant;

    let wayland_display = env::var("WAYLAND_DISPLAY").ok().filter(|s| !s.is_empty());
    let x11_display = env::var("DISPLAY").ok().filter(|s| !s.is_empty());
    if wayland_display.is_none() && x11_display.is_none() {
        println!(
            "SKIP linux_studio_window: neither WAYLAND_DISPLAY nor DISPLAY is set (no live display available)"
        );
        return Ok(());
    }

    let requested_driver = env::var("SDL_VIDEO_DRIVER").ok().filter(|s| !s.is_empty());
    if requested_driver.as_deref() == Some("dummy") {
        return Err(
            "SDL_VIDEO_DRIVER=dummy is forbidden for linux_studio_window; use a real Wayland or X11 display"
                .to_string(),
        );
    }

    let started = Instant::now();
    let mut window = Win32Window::open(
        "Broadsword Studio Live Vulkan Test",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Normal,
    )?;

    let backend = window.backend_name();
    match requested_driver.as_deref() {
        Some(expected) => {
            if backend != expected {
                return Err(format!(
                    "expected backend '{expected}' from SDL_VIDEO_DRIVER, got '{backend}'"
                ));
            }
        }
        None => {
            if backend != "wayland" && backend != "x11" {
                return Err(format!(
                    "expected wayland or x11 backend with display set, got '{backend}'"
                ));
            }
        }
    }

    if window.presenter_mode() != PresenterMode::WgpuSurface {
        return Err(format!(
            "expected PresenterMode::WgpuSurface on live Linux display, got {:?}",
            window.presenter_mode()
        ));
    }
    let adapter = window
        .presenter_adapter_name()
        .ok_or_else(|| "WgpuSurface presenter reported no adapter name".to_string())?
        .to_string();
    if adapter.is_empty() {
        return Err("WgpuSurface presenter reported empty adapter name".to_string());
    }
    let present_mode = window.presenter_present_mode_name().unwrap_or("unknown");

    let mut app = DesktopStudioApp::new();
    let _ = app.run_active_preset()?;

    const FRAMES: usize = 12;
    let mut distinct_hashes = std::collections::BTreeSet::new();
    for frame in 0..FRAMES {
        let studio = STUDIO_ORDER[frame % STUDIO_ORDER.len()];
        app.select_studio(studio);
        let hash = app.step_and_render()?;
        distinct_hashes.insert(hash);
        window.present(app.framebuffer())?;
        let _ = window.pump();
    }

    if distinct_hashes.len() < 4 {
        return Err(format!(
            "expected distinct rendered Studio frames, got only {}",
            distinct_hashes.len()
        ));
    }

    let skipped = window.presenter_skipped_frames();
    if skipped != 0 {
        return Err(format!(
            "expected 0 skipped frames on visible window, got {skipped}"
        ));
    }

    // Verify swapchain pixel readback when requested (PLAN.md J-C2).
    let readback_requested = env::var("FORGE_SURFACE_READBACK").as_deref() == Ok("1");
    let mut readback_verified = false;
    if readback_requested {
        let actual = window.read_back_presented_rgba8()?;
        let pixels = app.framebuffer().pixels();
        if actual.len() != pixels.len() * 4 {
            return Err(format!(
                "readback byte length {} != expected {}",
                actual.len(),
                pixels.len() * 4
            ));
        }
        for (idx, (got, &px)) in actual
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pixels.iter())
            .enumerate()
        {
            let expected = [
                ((px >> 16) & 0xFF) as u8,
                ((px >> 8) & 0xFF) as u8,
                (px & 0xFF) as u8,
                255_u8,
            ];
            if *got != expected {
                return Err(format!(
                    "swapchain readback pixel mismatch at {idx}: got {got:?}, expected {expected:?}"
                ));
            }
        }
        readback_verified = true;

        if let Ok(png_path) = env::var("FORGE_WRITE_READBACK_PNG")
            && !png_path.trim().is_empty()
        {
            let png = encode_png_raw(
                VIEWPORT_WIDTH as u32,
                VIEWPORT_HEIGHT as u32,
                8,
                &PngColorType::Rgba,
                &actual,
            )
            .map_err(|e| format!("encode_png_raw failed: {e:?}"))?;
            std::fs::write(&png_path, png)
                .map_err(|e| format!("failed to write screenshot {png_path}: {e}"))?;
        }
    }

    drop(window);
    let elapsed_ms = started.elapsed().as_millis();
    println!(
        "linux_studio_window PASS: backend={backend} presenter_mode=wgpu-surface \
         adapter=\"{adapter}\" present_mode={present_mode} frames={FRAMES} \
         distinct_hashes={} skipped_frames={skipped} readback_verified={readback_verified} \
         elapsed_ms={elapsed_ms}",
        distinct_hashes.len()
    );
    Ok(())
}
