use desktop_studio::{
    DesktopStudioApp, modes_ui::ModeUiAction, sim_notebook::Action, studio_shell::StudioId,
    viewport::rgb, win32_host::HostEvent as E,
};
use std::{fs, path::PathBuf, time::SystemTime};

const BOOK: &str = "schema=matrix-notebook-v1\n%% input\nx = 42\n";

fn edited() -> (DesktopStudioApp, PathBuf) {
    let dir = foundation::native::resolve_scratch_dir(None).join(format!(
        "close-test-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("input.book");
    fs::write(&path, BOOK).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    app.open_notebook(&path).unwrap();
    assert!(app.handle_event(E::TextEnd).unwrap());
    assert!(app.handle_event(E::TextChar('0')).unwrap());
    assert!(app.notebook_output().is_none());
    (app, path)
}

fn down(x: i32) -> E {
    E::ViewportPointerDown {
        x,
        y: 430,
        right_button: false,
        shift: false,
    }
}

#[test]
fn keep_editing_survives_queued_clicks_and_a_hidden_notebook() {
    let (mut app, path) = edited();
    app.select_studio(StudioId::Cad);
    for ev in [
        E::Close,
        E::Click { x: 700, y: 430 },
        down(700),
        E::ViewportPointerUp,
        E::Close,
    ] {
        assert!(app.handle_event(ev).unwrap());
    }
    app.step_and_render().unwrap();
    let fb = app.framebuffer();
    assert_eq!(fb.pixels()[417 * fb.width() + 500], rgb(42, 52, 72));
    assert_eq!(fb.pixels()[417 * fb.width() + 700], rgb(32, 39, 54));
    for ev in [
        E::SelectStudio(StudioId::SimAnalysis),
        E::Undo,
        E::TextChar('9'),
        E::SaveLevel,
        E::Click { x: 450, y: 430 },
        down(450),
        E::ViewportPointerUp,
    ] {
        assert!(app.handle_event(ev).unwrap());
    }
    assert_eq!(app.active_studio, StudioId::Cad);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    assert!(
        app.handle_event(E::SelectStudio(StudioId::SimAnalysis))
            .unwrap()
    );
    app.execute_mode_ui_action(ModeUiAction::Notebook(Action::Run))
        .unwrap();
    assert_eq!(
        app.notebook_output().unwrap().value("x").unwrap().data,
        [420.]
    );
    assert!(app.handle_event(E::DevSaveFile).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), BOOK);
    let saved = fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|f| f.unwrap().path())
        .find(|p| p != &path)
        .unwrap();
    assert_eq!(
        fs::read_to_string(saved).unwrap(),
        BOOK.replace("42", "420")
    );
    assert!(!app.handle_event(E::Close).unwrap());
}

#[test]
fn only_an_explicit_discard_exits_with_a_draft() {
    let (mut app, path) = edited();
    assert!(app.handle_event(E::Close).unwrap());
    app.step_and_render().unwrap();
    for ev in [
        E::Close,
        E::ViewportPointerUp,
        down(710),
        E::PointerCancel,
        E::ViewportPointerUp,
        down(710),
        E::ViewportPointerDrag {
            x: 15,
            y: 5,
            dx: -695,
            dy: -425,
            right_button: false,
            shift: false,
        },
        E::ViewportPointerUp,
        E::Click { x: 710, y: 430 },
        down(710),
    ] {
        assert!(app.handle_event(ev).unwrap());
    }
    assert!(!app.handle_event(E::ViewportPointerUp).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), BOOK);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[cfg(windows)]
#[test]
fn deferred_native_close_and_escape_keep_the_same_window_alive() {
    use desktop_studio::win32_host::{Placement, PresenterMode, Win32Window};
    const TEST: &str = "deferred_native_close_and_escape_keep_the_same_window_alive";
    if std::env::var_os("STUDIO_CLOSE_CHILD").is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .env("STUDIO_CLOSE_CHILD", "1")
            .env("BROADSWORD_FORCE_GDI", "1")
            .args(["--exact", TEST, "--nocapture"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.contains("WM_CLOSE and Escape deferred"), "{stdout}");
        println!("{stdout}");
        return;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    let (mut app, path) = edited();
    app.select_studio(StudioId::Cad);
    let mut window = Win32Window::open("Close test", 1280, 720, Placement::OffScreen).unwrap();
    assert_eq!(window.presenter_mode(), PresenterMode::GdiFallback);
    let hwnd = window.hwnd();
    for (message, key) in [(0x0010, 0), (0x0100, 0x1b)] {
        assert!(window.is_open());
        // SAFETY: this thread owns the live offscreen window. WM_CLOSE and
        // WM_KEYDOWN(VK_ESCAPE) carry scalar parameters only.
        assert_ne!(unsafe { PostMessageW(hwnd, message, key, 0) }, 0);
        let events = window.pump();
        assert_eq!(events.iter().filter(|&&e| e == E::Close).count(), 1);
        assert!(!window.is_open());
        for event in events {
            let (keep, _) = app.handle_timed_event(event, window.clock()).unwrap();
            assert!(keep);
            if event == E::Close {
                window.cancel_close();
            }
        }
        assert!(window.is_open());
        // This click is queued after the close batch but before the prompt
        // reaches the screen. It cannot be a response to the question.
        let click = |x: isize| {
            // SAFETY: scalar mouse messages target only our own test window.
            unsafe {
                assert_ne!(PostMessageW(hwnd, 0x0201, 1, (430 << 16) | x), 0);
                assert_ne!(PostMessageW(hwnd, 0x0202, 0, (430 << 16) | x), 0);
            }
        };
        click(700);
        app.step_and_render().unwrap();
        window.present(app.framebuffer()).unwrap();
        assert_eq!(window.hwnd(), hwnd);
        for event in window.pump_dialog() {
            assert_ne!(event, E::Close);
            assert!(app.handle_event(event).unwrap(), "pre-display click");
        }
        // Middle down changes the host's last pointer position. The release
        // outside must still cancel the previous left-button press.
        // SAFETY: all parameters are scalar and the target is owned by this test.
        unsafe {
            assert_ne!(PostMessageW(hwnd, 0x0201, 1, (430 << 16) | 700), 0);
            assert_ne!(PostMessageW(hwnd, 0x0207, 17, (430 << 16) | 300), 0);
            assert_ne!(PostMessageW(hwnd, 0x0202, 16, (430 << 16) | 300), 0);
            assert_ne!(PostMessageW(hwnd, 0x0208, 0, (430 << 16) | 300), 0);
        }
        let mixed = window.pump_dialog();
        assert!(mixed.contains(&down(700)));
        for event in mixed {
            assert!(app.handle_event(event).unwrap(), "mixed-button release");
        }
        // The OS can coalesce motion. Release outside without an intervening
        // drag, or re-enter with the button already up after leaving the window.
        for (up, position) in [(0x0202, 20), (0x0200, 700)] {
            // SAFETY: scalar mouse messages target only our own test window.
            unsafe {
                assert_ne!(PostMessageW(hwnd, 0x0201, 1, (430 << 16) | 700), 0);
                assert_ne!(PostMessageW(hwnd, up, 0, (430 << 16) | position), 0);
            }
            let events = window.pump_dialog();
            assert!(events.contains(&down(700)));
            for event in events {
                assert!(
                    app.handle_event(event).unwrap(),
                    "outside release {event:?}"
                );
            }
        }
        click(450);
        let keep = window.pump_dialog();
        assert!(keep.contains(&down(450)));
        for event in keep {
            assert!(app.handle_event(event).unwrap());
        }
    }
    assert!(
        app.handle_event(E::SelectStudio(StudioId::SimAnalysis))
            .unwrap()
    );
    app.execute_mode_ui_action(ModeUiAction::Notebook(Action::Run))
        .unwrap();
    assert_eq!(
        app.notebook_output().unwrap().value("x").unwrap().data,
        [420.]
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), BOOK);
    println!("WM_CLOSE and Escape deferred");
}
