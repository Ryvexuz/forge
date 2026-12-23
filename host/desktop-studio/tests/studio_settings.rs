//! Integration tests for W16-G: per-user theme and shortcut settings.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use desktop_studio::DesktopStudioApp;
use desktop_studio::studio_settings::{
    SETTINGS_PATH_ENV, default_user_settings_path, enable_user_settings_on_this_thread,
};
use desktop_studio::studio_shell::{Keymap, StudioTheme};

/// A fresh directory that is removed when the test ends.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("w16g-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.paused = true;
    app
}

fn theme_document(app: &DesktopStudioApp, name: &str, bg: &str) -> String {
    app.save_theme_text()
        .lines()
        .map(|line| match line.split_once('=') {
            Some(("name", _)) => format!("name={name}\n"),
            Some(("bg", _)) => format!("bg={bg}\n"),
            _ => format!("{line}\n"),
        })
        .collect()
}

#[test]
fn theme_and_shortcuts_round_trip() {
    let dir = TempDir::new("round-trip");
    let file = dir.join("nested/studio.settings");

    let mut first = app();
    assert_eq!(first.enable_user_settings(&file), None);
    assert!(!file.exists(), "loading alone writes nothing");
    first.set_theme(StudioTheme::DaylightCad);
    first.rebind_shortcut("undo", "Ctrl+U").unwrap();
    first.bind_shortcut("Ctrl+M", "switch_media").unwrap();
    first.unbind_shortcut("F4").unwrap();

    let mut second = app();
    assert_eq!(second.enable_user_settings(&file), None);
    assert_eq!(
        second.active_theme().preset(),
        Some(StudioTheme::DaylightCad)
    );
    assert_eq!(second.workspace.theme, StudioTheme::DaylightCad);
    assert_eq!(
        second.framebuffer().palette(),
        first.framebuffer().palette()
    );
    assert_eq!(
        second.workspace.keymap.bindings,
        first.workspace.keymap.bindings
    );
    assert_eq!(
        second.shell_appearance.bindings(),
        &second.workspace.keymap.bindings
    );
    let resolve = |chord| second.resolve_shortcut(chord).unwrap();
    assert_eq!(resolve("Ctrl+U").as_deref(), Some("undo"));
    assert_eq!(resolve("Ctrl+M").as_deref(), Some("switch_media"));
    assert_eq!(resolve("Ctrl+Z"), None);
    assert_eq!(resolve("F4"), None);

    second.reset_shortcuts();
    second.set_theme(StudioTheme::DarkForge);
    let mut third = app();
    assert_eq!(third.enable_user_settings(&file), None);
    assert_eq!(third.workspace.keymap, Keymap::default());
    assert_eq!(third.workspace.theme, StudioTheme::DarkForge);
}

#[test]
fn custom_theme_path_round_trips_and_a_missing_file_is_reported() {
    let dir = TempDir::new("custom-theme");
    let file = dir.join("studio.settings");
    let theme_file = dir.join("mine.theme");

    let mut first = app();
    std::fs::write(&theme_file, theme_document(&first, "mine", "#102030ff")).unwrap();
    first.enable_user_settings(&file);
    first.load_theme_file(&theme_file).unwrap();

    let mut second = app();
    assert_eq!(second.enable_user_settings(&file), None);
    assert_eq!(second.framebuffer().theme().name, "mine");
    assert_eq!(second.framebuffer().theme().bg, 0x1020_30ff);
    assert_eq!(
        second.shell_appearance.custom_theme_path(),
        Some(theme_file.as_path())
    );

    std::fs::remove_file(&theme_file).unwrap();
    let mut third = app();
    let notice = third.enable_user_settings(&file).expect("a notice");
    assert!(notice.contains("mine.theme"), "{notice}");
    assert_eq!(third.mode_status, notice);
    assert_eq!(third.active_theme().preset(), Some(StudioTheme::DarkForge));
    // Saving another change keeps the chosen theme file.
    third.bind_shortcut("Ctrl+M", "switch_media").unwrap();
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("mine.theme"), "{saved}");
    // Choosing a built-in theme forgets it.
    third.set_theme(StudioTheme::HighContrast);
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(!saved.contains("custom_theme"), "{saved}");
}

#[test]
fn damaged_file_falls_back_to_defaults_and_is_left_alone() {
    let dir = TempDir::new("damaged");
    let file = dir.join("studio.settings");
    let damaged: [&[u8]; 6] = [
        b"",
        b"\xff\xfe\x00garbage",
        b"schema=2\ntheme=daylight_cad\n",
        b"schema=1\ntheme=daylight_cad\nbind=Ctrl+M",
        b"schema=1\ntheme=plaid\n",
        b"schema=1\nbind=Ctrl+M\tundo\nbind=ctrl+m\tredo\n",
    ];
    for bytes in damaged {
        std::fs::write(&file, bytes).unwrap();
        let mut app = app();
        let notice = app.enable_user_settings(&file).expect("a notice");
        assert!(notice.contains("damaged"), "{notice}");
        assert_eq!(app.mode_status, notice);
        assert_eq!(app.user_settings_notice(), Some(notice.as_str()));
        assert_eq!(app.workspace.theme, StudioTheme::DarkForge);
        assert_eq!(app.workspace.keymap, Keymap::default());

        app.set_theme(StudioTheme::DaylightCad);
        assert!(app.mode_status.contains("not saved"), "{}", app.mode_status);
        app.bind_shortcut("Ctrl+M", "switch_media").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
    }
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn opted_in_thread_loads_on_startup_frames() {
    let dir = TempDir::new("startup");
    let file = dir.join("studio.settings");
    std::fs::write(
        &file,
        "schema=1\ntheme=high_contrast\nbind=Ctrl+M\tswitch_media\n",
    )
    .unwrap();
    enable_user_settings_on_this_thread(&file);

    let mut app = app();
    assert_eq!(app.user_settings_path(), None);
    // The first frame queues the load and the second runs it.
    app.step_and_render().unwrap();
    app.step_and_render().unwrap();
    assert_eq!(app.user_settings_path(), Some(file.as_path()));
    assert_eq!(app.workspace.theme, StudioTheme::HighContrast);
    assert_eq!(app.active_theme().preset(), Some(StudioTheme::HighContrast));
    assert_eq!(
        app.resolve_shortcut("Ctrl+M").unwrap().as_deref(),
        Some("switch_media")
    );
}

#[test]
fn apps_without_opt_in_have_no_settings_file() {
    let mut app = app();
    app.set_theme(StudioTheme::DaylightCad);
    app.step_and_render().unwrap();
    app.step_and_render().unwrap();
    assert_eq!(app.user_settings_path(), None);
    assert_eq!(app.workspace.theme, StudioTheme::DaylightCad);
}

#[test]
fn headless_and_agent_runs_never_touch_the_user_config() {
    let dir = TempDir::new("headless");
    let config = dir.join(".config");
    std::fs::create_dir_all(config.join("broadsword")).unwrap();
    let file = config.join("broadsword/studio.settings");
    // A damaged file makes any read visible: it would print a notice.
    std::fs::write(&file, "not a settings file").unwrap();
    let script = dir.join("theme.bs");
    std::fs::write(&script, "set_theme daylight\nrebind_key Ctrl+M undo\n").unwrap();

    let runs: [&[&std::ffi::OsStr]; 3] = [
        &["--script".as_ref(), script.as_os_str()],
        &["--smoke-frames".as_ref(), "3".as_ref()],
        &["--agent".as_ref()],
    ];
    for args in runs {
        let out = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
            .args(args)
            .current_dir(&dir.0)
            .env_remove(SETTINGS_PATH_ENV)
            .env("HOME", &dir.0)
            .env("XDG_CONFIG_HOME", &config)
            .env("APPDATA", &config)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {stderr}");
        assert!(!stderr.contains("damaged"), "{args:?}: {stderr}");
        assert_eq!(std::fs::read(&file).unwrap(), b"not a settings file");
        assert_eq!(
            std::fs::read_dir(config.join("broadsword"))
                .unwrap()
                .count(),
            1
        );
    }
}

#[test]
fn settings_path_comes_from_the_override_or_the_user_config_dir() {
    let base = std::env::temp_dir();
    let lookup = |pairs: &[(&str, &Path)]| {
        let pairs: Vec<(String, OsString)> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.as_os_str().to_owned()))
            .collect();
        default_user_settings_path(move |wanted| {
            pairs
                .iter()
                .find(|(key, _)| key == wanted)
                .map(|(_, value)| value.clone())
        })
    };
    let config_var = if cfg!(windows) {
        "APPDATA"
    } else {
        "XDG_CONFIG_HOME"
    };
    assert_eq!(
        lookup(&[(config_var, &base)]),
        Some(base.join("broadsword/studio.settings"))
    );
    assert_eq!(
        lookup(&[(SETTINGS_PATH_ENV, Path::new("x")), (config_var, &base)]),
        Some(PathBuf::from("x"))
    );
    assert_eq!(
        lookup(&[(SETTINGS_PATH_ENV, Path::new("")), (config_var, &base)]),
        None
    );
    assert_eq!(lookup(&[]), None);
}
