//! Theme format v1 golden round-trip and layout independence (`d18`).

use editor_shell::layout_file;
use editor_shell::theme::{self, Theme};
use std::path::PathBuf;

#[test]
fn theme_round_trip_byte_identical() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("theme_dark_v1.txt");
    let raw = std::fs::read_to_string(path)
        .expect("read theme_dark_v1.txt")
        .replace("\r\n", "\n");
    let parsed = theme::load(&raw).expect("parse theme_dark_v1.txt");
    let saved = theme::save(&parsed);
    assert_eq!(saved, raw);
    assert_eq!(parsed, Theme::default());
}

#[test]
fn theme_switch_keeps_layout() {
    let layout_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("layout_v1.txt");
    let layout_raw = std::fs::read_to_string(layout_path)
        .unwrap()
        .replace("\r\n", "\n");
    let layout = layout_file::load(&layout_raw).unwrap();
    let mut ws = editor_shell::mode::Workspace::new(layout, Theme::default());
    let before = layout_file::save(&ws.layout);
    let light_theme = Theme {
        name: "light_v1".into(),
        bg: 0xf4f5f7ff,
        panel_bg: 0xffffffff,
        header_bg: 0xe5e8eeff,
        header_active_bg: 0xd0d6e2ff,
        border: 0xbac2d0ff,
        text: 0x1e222aff,
        text_muted: 0x5c6472ff,
        accent: 0x2d6be4ff,
        error_bg: 0xd94848ff,
        dormant_bg: 0xd8dce4ff,
        ..Theme::default()
    };
    ws.theme = light_theme;
    assert_eq!(ws.theme.name, "light_v1");

    let after = layout_file::save(&ws.layout);
    assert_eq!(before, after);
}
