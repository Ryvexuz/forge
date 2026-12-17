//! Opens the viewer window, presents 3 frames and closes it.
//!
//! Windows: the Win32 window opens off every monitor and without activation (it cannot take
//! focus or be seen). Linux: the SDL3 window opens on SDL's `dummy` video driver unless
//! `SDL_VIDEO_DRIVER`/`SDL_VIDEODRIVER` picks another, so it never appears on screen.
#![cfg(any(windows, target_os = "linux"))]

#[cfg(windows)]
use render::window::{Placement, Window};
#[cfg(windows)]
use render::Framebuffer;

#[cfg(windows)]
#[test]
fn window_smoke_opens_presents_three_frames_and_closes() {
    let mut fb = Framebuffer::new(64, 48).unwrap();
    let mut win = Window::open("render smoke test", 64, 48, Placement::OffScreen).expect("window opens");
    for i in 0..3u32 {
        fb.clear(0x0010_1018 + i * 0x0010_0000);
        fb.line(0, 0, 63, 47, 0x00FF_FFFF);
        assert!(win.pump(), "window should stay open (frame {i})");
        win.present(&fb).expect("present");
    }
    // A mismatched framebuffer is refused, not blitted.
    let wrong = Framebuffer::new(10, 10).unwrap();
    assert!(win.present(&wrong).is_err());
    drop(win); // destroys the window
}

/// A window the user has minimised has nothing to draw into; presenting to it is skipped, not an error.
/// `Minimised` opens it that way without activation, so it cannot take focus.
#[cfg(windows)]
#[test]
fn presenting_to_a_minimised_window_is_not_an_error() {
    let fb = Framebuffer::new(64, 48).unwrap();
    let mut win = Window::open("render minimised smoke test", 64, 48, Placement::Minimised).expect("window opens");
    for i in 0..3 {
        assert!(win.pump(), "window should stay open (frame {i})");
        win.present(&fb).expect("present to a minimised window is skipped, not an error");
    }
    // A mismatched framebuffer is still refused: the size check comes before the minimised skip.
    let wrong = Framebuffer::new(10, 10).unwrap();
    assert!(win.present(&wrong).is_err());
}

/// SDL3 video belongs to one thread per process, so every Linux test runs on one owner thread.
#[cfg(target_os = "linux")]
mod linux {
    use render::Framebuffer;
    use render::window::{Placement, VK_ESCAPE, Window};
    use std::sync::{Mutex, OnceLock, mpsc};

    type Job = Box<dyn FnOnce() + Send>;
    static SDL_THREAD: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();

    fn on_sdl_thread<F: FnOnce() + Send + 'static>(f: F) {
        let tx = SDL_THREAD.get_or_init(|| {
            let user_choice = ["SDL_VIDEO_DRIVER", "SDL_VIDEODRIVER"]
                .iter()
                .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
            if !user_choice {
                // SAFETY: runs once, before SDL starts and before any test thread of this binary
                // reads the environment (all tests block here on the OnceLock first).
                unsafe { std::env::set_var("SDL_VIDEODRIVER", "dummy") };
            }
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("render-window-sdl-owner".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        job();
                    }
                })
                .expect("spawn SDL owner thread");
            Mutex::new(tx)
        });
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let job: Job = Box::new(move || {
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = done_tx.send(out);
        });
        tx.lock()
            .unwrap()
            .send(job)
            .expect("SDL owner thread exited");
        if let Err(panic) = done_rx.recv().expect("SDL owner thread exited") {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn window_smoke_opens_presents_three_frames_and_closes() {
        on_sdl_thread(|| {
            let mut fb = Framebuffer::new(64, 48).unwrap();
            let mut win =
                Window::open("render smoke test", 64, 48, Placement::Normal).expect("window opens");
            for i in 0..3u32 {
                fb.clear(0x0010_1018 + i * 0x0010_0000);
                fb.line(0, 0, 63, 47, 0x00FF_FFFF);
                assert!(win.pump(), "window should stay open (frame {i})");
                win.present(&fb).expect("present");
            }
            // No key is held on a fresh window, so the fly controls are idle.
            assert!(!win.key_down(VK_ESCAPE));
            let fly = win.fly_input();
            assert!(!(fly.forward || fly.back || fly.left || fly.right || fly.up || fly.down));
            // A mismatched framebuffer is refused, not blitted.
            let wrong = Framebuffer::new(10, 10).unwrap();
            assert!(win.present(&wrong).is_err());
            drop(win); // destroys the window
        });
    }

    /// `Minimised` opens hidden on Linux; presenting to it is skipped, not an error.
    #[test]
    fn presenting_to_a_minimised_window_is_not_an_error() {
        on_sdl_thread(|| {
            let fb = Framebuffer::new(64, 48).unwrap();
            let mut win = Window::open("render minimised smoke test", 64, 48, Placement::Minimised)
                .expect("window opens");
            for i in 0..3 {
                assert!(win.pump(), "window should stay open (frame {i})");
                win.present(&fb)
                    .expect("present to a minimised window is skipped, not an error");
            }
            let wrong = Framebuffer::new(10, 10).unwrap();
            assert!(win.present(&wrong).is_err());
        });
    }

    /// Linux cannot place a window off every monitor (decision D3(a)); it is refused cleanly.
    #[test]
    fn offscreen_placement_is_refused_on_linux() {
        on_sdl_thread(|| {
            let err = Window::open("render offscreen test", 64, 48, Placement::OffScreen)
                .err()
                .expect("OffScreen must be refused on Linux");
            assert!(err.contains("OffScreen"), "{err}");
        });
    }
}
