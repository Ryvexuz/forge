//! J-A3: Main-thread live Linux window test binary (`harness = false`).
//!
//! Requires a live display (`WAYLAND_DISPLAY` or `DISPLAY`). When neither is set, exits non-zero
//! with an explicit error so it can never pass without testing a real window.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("linux_live_window requires Linux and a live display");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn main() {
    if let Err(err) = run() {
        eprintln!("linux_live_window FAIL: {err}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
fn run() -> Result<(), String> {
    use std::env;
    use std::process::Command;
    use std::time::{Duration, Instant};
    use window_input::desktop::{
        DesktopEvent, DesktopPlacement, DesktopWindow, DesktopWindowOptions, NativeWindowHandle,
    };
    use window_input::events::MouseButton;

    let wayland_display = env::var("WAYLAND_DISPLAY").ok().filter(|s| !s.is_empty());
    let x11_display = env::var("DISPLAY").ok().filter(|s| !s.is_empty());
    if wayland_display.is_none() && x11_display.is_none() {
        return Err(
            "neither WAYLAND_DISPLAY nor DISPLAY is set; refusing to pass without a live display"
                .to_string(),
        );
    }

    let requested_driver = env::var("SDL_VIDEO_DRIVER").ok().filter(|s| !s.is_empty());
    if requested_driver.as_deref() == Some("dummy") {
        return Err(
            "SDL_VIDEO_DRIVER=dummy is forbidden for linux_live_window; use a real Wayland or X11 display"
                .to_string(),
        );
    }

    const WIDTH: usize = 640;
    const HEIGHT: usize = 360;
    let started = Instant::now();

    let mut win = DesktopWindow::open(
        "Forge Linux Live Window Test",
        WIDTH,
        HEIGHT,
        DesktopPlacement::Normal,
        DesktopWindowOptions::default(),
    )?;

    let path = win.sdl_library_path();
    let (_, sha256) = foundation::sha256::sha256_reader(
        &mut std::fs::File::open(path).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    println!("SDL3 path={} sha256={sha256}", path.display());

    let backend = win.backend_name();
    match requested_driver.as_deref() {
        Some(expected) => {
            if backend != expected {
                return Err(format!(
                    "expected backend '{expected}' from SDL_VIDEO_DRIVER, got '{backend}'"
                ));
            }
        }
        None => match (wayland_display.is_some(), x11_display.is_some()) {
            (true, _) if backend == "wayland" => {}
            (false, true) if backend == "x11" => {}
            (true, true) if backend == "wayland" || backend == "x11" => {}
            _ => {
                return Err(format!(
                    "unexpected backend '{backend}' for WAYLAND_DISPLAY={wayland_display:?} DISPLAY={x11_display:?}"
                ));
            }
        },
    }

    let check_handle = |handle| -> Result<Option<u64>, String> {
        match (backend, handle) {
            ("wayland", NativeWindowHandle::Wayland { display, surface }) => {
                if display.is_null() || surface.is_null() {
                    return Err(format!(
                        "Wayland native_handle returned null pointer: display={display:p} surface={surface:p}"
                    ));
                }
                Ok(None)
            }
            (
                "x11",
                NativeWindowHandle::Xlib {
                    display,
                    window,
                    screen,
                },
            ) => {
                if display.is_null() || window == 0 || screen < 0 {
                    return Err(format!(
                        "Xlib native_handle invalid: display={display:p} window={window} screen={screen}"
                    ));
                }
                Ok(Some(window))
            }
            (_, other) => Err(format!(
                "native_handle variant {other:?} did not match backend '{backend}'"
            )),
        }
    };
    let initial_id = check_handle(win.native_handle())?;

    // Build a deterministic non-uniform BGRA8 test pattern and present 3 frames.
    let mut bgra = vec![0u8; WIDTH * HEIGHT * 4];
    for frame in 0..3_usize {
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let idx = (y * WIDTH + x) * 4;
                let checker = (((x / 32) ^ (y / 32)) & 1) as u8;
                bgra[idx] = ((x * 255) / WIDTH) as u8;
                bgra[idx + 1] = ((y * 255) / HEIGHT) as u8;
                bgra[idx + 2] = if checker == 1 {
                    (180 + frame * 20) as u8
                } else {
                    40
                };
                bgra[idx + 3] = 0xFF;
            }
        }
        win.present_bgra(&bgra, WIDTH, HEIGHT)?;
        let _ = win.pump_events();
    }

    // SDL_GetWindowSurface can recreate the native window when SDL
    // chooses a texture-backed framebuffer. Validate the new handles too.
    let x11_window_id = check_handle(win.native_handle())?;
    if initial_id != x11_window_id {
        println!(
            "SDL replaced the X11 window during presentation: {initial_id:?} -> {x11_window_id:?}"
        );
    }

    // On X11 (Xvfb or XWayland), inject synthetic key + click via external `xdotool`
    // and assert exact translated `DesktopEvent` values.
    let mut x11_injected_ok = false;
    if let Some(xid) = x11_window_id {
        let xid_str = xid.to_string();
        let status = Command::new("xdotool")
            .args([
                "windowfocus",
                "--sync",
                &xid_str,
                "key",
                "--window",
                &xid_str,
                "a",
                "mousemove",
                "--window",
                &xid_str,
                "100",
                "100",
                "click",
                "1",
            ])
            .status()
            .map_err(|e| format!("failed to run xdotool for X11 input verification: {e}"))?;
        if !status.success() {
            return Err(format!("xdotool exited with status {status}"));
        }

        let mut saw_key_a = false;
        let mut saw_left_click = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !(saw_key_a && saw_left_click) {
            for ev in win.pump_events() {
                match ev {
                    DesktopEvent::KeyDown { vk: 0x41, .. } => saw_key_a = true,
                    DesktopEvent::MouseButton {
                        button: MouseButton::Left,
                        down: true,
                        x: 100,
                        y: 100,
                        ..
                    } => {
                        saw_left_click = true;
                    }
                    _ => {}
                }
            }
            if !(saw_key_a && saw_left_click) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if !saw_key_a || !saw_left_click {
            return Err(format!(
                "X11 xdotool input assertions failed: saw_key_a={saw_key_a} saw_left_click={saw_left_click}"
            ));
        }
        x11_injected_ok = true;
    }

    let elapsed_ms = started.elapsed().as_millis();
    println!(
        "linux_live_window PASS: backend={backend} size={WIDTH}x{HEIGHT} frames=3 \
         x11_xdotool={x11_injected_ok} elapsed_ms={elapsed_ms} \
         XDG_SESSION_TYPE={:?} WAYLAND_DISPLAY={wayland_display:?} DISPLAY={x11_display:?}",
        env::var("XDG_SESSION_TYPE").ok()
    );
    Ok(())
}
