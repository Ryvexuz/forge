//! Integration tests for chord parsing, canonical formatting, and mode-scoped keymaps.

use editor_shell::hotkey::{Chord, HotkeyError, Keymap, Modifiers};
use editor_shell::mode::{ModeDescriptor, ModeRegistry};

#[test]
fn parse_and_display_canonical_order() {
    let chord = Chord::parse("Shift+Meta+Alt+Ctrl+k").expect("valid chord");
    assert_eq!(
        chord.mods,
        Modifiers {
            ctrl: true,
            shift: true,
            alt: true,
            meta: true,
        }
    );
    assert_eq!(chord.key, "K");
    assert_eq!(chord.to_string(), "Ctrl+Alt+Shift+Meta+K");
}

#[test]
fn parse_round_trips_through_canonical_form() {
    let inputs = [
        "a",
        "Ctrl+S",
        "shift+alt+f5",
        "meta+ctrl+enter",
        "Option+Cmd+Control+Shift+space",
        "Win+E",
        "Super+Left",
        "numpad4",
        "Escape",
    ];
    for raw in inputs {
        let first = Chord::parse(raw).unwrap_or_else(|e| panic!("failed to parse '{raw}': {e}"));
        let canonical = first.to_string();
        let second = Chord::parse(&canonical)
            .unwrap_or_else(|e| panic!("failed to re-parse '{canonical}': {e}"));
        assert_eq!(first, second, "round-trip mismatch for '{raw}'");
        assert_eq!(canonical, second.to_string());
    }
}

#[test]
fn parse_is_case_insensitive() {
    let a = Chord::parse("ctrl+shift+k").unwrap();
    let b = Chord::parse("CTRL+SHIFT+K").unwrap();
    let c = Chord::parse("cTrL+sHiFt+k").unwrap();
    assert_eq!(a, b);
    assert_eq!(b, c);
    assert_eq!(a.to_string(), "Ctrl+Shift+K");
}

#[test]
fn parse_accepts_meta_and_alt_aliases() {
    let cmd = Chord::parse("Cmd+S").unwrap();
    let sup = Chord::parse("Super+S").unwrap();
    let win = Chord::parse("Win+S").unwrap();
    let meta = Chord::parse("Meta+S").unwrap();
    assert_eq!(cmd, meta);
    assert_eq!(sup, meta);
    assert_eq!(win, meta);
    assert_eq!(cmd.to_string(), "Meta+S");

    let opt = Chord::parse("Option+K").unwrap();
    let alt = Chord::parse("Alt+K").unwrap();
    assert_eq!(opt, alt);
    assert_eq!(opt.to_string(), "Alt+K");

    let control = Chord::parse("Control+Z").unwrap();
    let ctrl = Chord::parse("Ctrl+Z").unwrap();
    assert_eq!(control, ctrl);
    assert_eq!(control.to_string(), "Ctrl+Z");
}

#[test]
fn parse_tolerates_surrounding_and_separator_whitespace() {
    let chord = Chord::parse("  \t ctrl +  shift +   k \n ").unwrap();
    assert_eq!(chord.to_string(), "Ctrl+Shift+K");
    assert_eq!(chord, "Ctrl+Shift+K".parse().unwrap());
}

#[test]
fn parse_single_key_has_no_modifiers() {
    let chord = Chord::parse("g").unwrap();
    assert!(chord.mods.is_empty());
    assert_eq!(chord.mods, Modifiers::none());
    assert_eq!(chord.key, "G");
    assert_eq!(chord.to_string(), "G");
}

#[test]
fn parse_key_before_modifier_normalizes_order() {
    let chord = Chord::parse("k+ctrl").unwrap();
    assert_eq!(chord.to_string(), "Ctrl+K");
}

#[test]
fn parse_empty_and_whitespace_return_empty_error() {
    assert_eq!(Chord::parse(""), Err(HotkeyError::Empty));
    assert_eq!(Chord::parse("   "), Err(HotkeyError::Empty));
    assert_eq!(Chord::parse("\t\n"), Err(HotkeyError::Empty));
}

#[test]
fn parse_unknown_modifier_returns_error() {
    assert_eq!(
        Chord::parse("Hyper+K"),
        Err(HotkeyError::UnknownModifier("Hyper".to_string()))
    );
    assert_eq!(
        Chord::parse("Ctrl+Foo+K"),
        Err(HotkeyError::UnknownModifier("Foo".to_string()))
    );
}

#[test]
fn parse_duplicate_modifier_including_aliases_returns_error() {
    assert_eq!(
        Chord::parse("Ctrl+Ctrl+K"),
        Err(HotkeyError::DuplicateModifier("Ctrl".to_string()))
    );
    assert_eq!(
        Chord::parse("Ctrl+Control+K"),
        Err(HotkeyError::DuplicateModifier("Ctrl".to_string()))
    );
    assert_eq!(
        Chord::parse("Alt+Option+K"),
        Err(HotkeyError::DuplicateModifier("Alt".to_string()))
    );
    assert_eq!(
        Chord::parse("Shift+SHIFT+K"),
        Err(HotkeyError::DuplicateModifier("Shift".to_string()))
    );
    assert_eq!(
        Chord::parse("Cmd+Meta+K"),
        Err(HotkeyError::DuplicateModifier("Meta".to_string()))
    );
    assert_eq!(
        Chord::parse("Super+Win+K"),
        Err(HotkeyError::DuplicateModifier("Meta".to_string()))
    );
}

#[test]
fn parse_missing_key_returns_error() {
    assert_eq!(Chord::parse("Ctrl"), Err(HotkeyError::MissingKey));
    assert_eq!(Chord::parse("Ctrl+Shift"), Err(HotkeyError::MissingKey));
    assert_eq!(Chord::parse("Cmd+Option"), Err(HotkeyError::MissingKey));
    assert_eq!(Chord::parse("Ctrl+"), Err(HotkeyError::MissingKey));
    assert_eq!(Chord::parse("+"), Err(HotkeyError::MissingKey));
    assert_eq!(Chord::parse("Ctrl++K"), Err(HotkeyError::MissingKey));
}

#[test]
fn parse_multiple_keys_returns_error() {
    assert_eq!(Chord::parse("A+B"), Err(HotkeyError::MultipleKeys));
    assert_eq!(Chord::parse("Ctrl+A+B"), Err(HotkeyError::MultipleKeys));
    assert_eq!(Chord::parse("F1+F2"), Err(HotkeyError::MultipleKeys));
    assert_eq!(
        Chord::parse("Ctrl+Enter+Space"),
        Err(HotkeyError::MultipleKeys)
    );
}

#[test]
fn modifiers_ord_matches_canonical_precedence_order() {
    let ctrl_alt = Chord::parse("Ctrl+Alt+A").unwrap();
    let ctrl_shift = Chord::parse("Ctrl+Shift+A").unwrap();
    let ctrl_meta = Chord::parse("Ctrl+Meta+A").unwrap();
    let plain = Chord::parse("A").unwrap();
    assert!(ctrl_alt < ctrl_shift);
    assert!(ctrl_shift < ctrl_meta);
    assert!(ctrl_meta < plain);
    assert_eq!(ctrl_alt.to_string(), "Ctrl+Alt+A");
    assert_eq!(ctrl_shift.to_string(), "Ctrl+Shift+A");
    assert_eq!(ctrl_meta.to_string(), "Ctrl+Meta+A");
}

#[test]
fn error_display_messages_are_descriptive() {
    let errors = [
        HotkeyError::Empty,
        HotkeyError::UnknownModifier("Hyper".to_string()),
        HotkeyError::DuplicateModifier("Ctrl".to_string()),
        HotkeyError::MissingKey,
        HotkeyError::MultipleKeys,
        HotkeyError::Duplicate {
            scope: "global".to_string(),
            chord: "Ctrl+S".to_string(),
        },
        HotkeyError::BadCommand,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
    }
}

#[test]
fn keymap_bind_rejects_bad_commands() {
    let mut km = Keymap::new();
    assert_eq!(km.bind(None, "Ctrl+S", ""), Err(HotkeyError::BadCommand));
    assert_eq!(
        km.bind(None, "Ctrl+S", "   \t "),
        Err(HotkeyError::BadCommand)
    );
    assert_eq!(
        km.bind(None, "Ctrl+S", "file\nsave"),
        Err(HotkeyError::BadCommand)
    );
    assert!(km.is_empty());
}

#[test]
fn keymap_bind_rejects_duplicate_in_same_scope_via_aliases() {
    let mut km = Keymap::new();
    km.bind(None, "Cmd+S", "file.save").unwrap();
    assert_eq!(
        km.bind(None, "meta + s", "file.save_as"),
        Err(HotkeyError::Duplicate {
            scope: "global".to_string(),
            chord: "Meta+S".to_string(),
        })
    );

    km.bind(Some("sculpt"), "Option+B", "sculpt.brush").unwrap();
    assert_eq!(
        km.bind(Some("sculpt"), "alt+b", "sculpt.blur"),
        Err(HotkeyError::Duplicate {
            scope: "sculpt".to_string(),
            chord: "Alt+B".to_string(),
        })
    );
}

#[test]
fn keymap_scope_overrides_global_binding() {
    let mut km = Keymap::new();
    km.bind(None, "G", "scene.grab").unwrap();
    km.bind(Some("sculpt"), "G", "sculpt.grab").unwrap();

    let g = Chord::parse("g").unwrap();
    assert_eq!(km.resolve(None, &g), Some("scene.grab"));
    assert_eq!(km.resolve(Some("sculpt"), &g), Some("sculpt.grab"));
}

#[test]
fn keymap_falls_back_to_global_when_mode_has_no_binding() {
    let mut km = Keymap::new();
    km.bind(None, "Ctrl+S", "file.save").unwrap();
    km.bind(Some("sculpt"), "G", "sculpt.grab").unwrap();

    let save = Chord::parse("Ctrl+S").unwrap();
    let grab = Chord::parse("G").unwrap();
    assert_eq!(km.resolve(Some("sculpt"), &save), Some("file.save"));
    assert_eq!(km.resolve(Some("cad"), &save), Some("file.save"));
    assert_eq!(km.resolve(Some("cad"), &grab), None);
    assert_eq!(km.resolve(None, &grab), None);
}

#[test]
fn keymap_unbind_restores_global_fallback_and_handles_missing() {
    let mut km = Keymap::new();
    km.bind(None, "G", "scene.grab").unwrap();
    km.bind(Some("sculpt"), "G", "sculpt.grab").unwrap();
    assert_eq!(km.len(), 2);

    assert_eq!(km.unbind(Some("unknown"), "G"), Ok(None));
    assert_eq!(
        km.unbind(Some("sculpt"), "g"),
        Ok(Some("sculpt.grab".to_string()))
    );
    assert_eq!(km.len(), 1);
    assert_eq!(
        km.resolve(Some("sculpt"), &Chord::parse("G").unwrap()),
        Some("scene.grab")
    );
    assert!(km.conflicts().is_empty());

    assert_eq!(km.unbind(None, "G"), Ok(Some("scene.grab".to_string())));
    assert_eq!(km.unbind(None, "G"), Ok(None));
    assert!(km.is_empty());
    assert_eq!(km.unbind(None, "Ctrl+"), Err(HotkeyError::MissingKey));
}

#[test]
fn keymap_conflicts_are_sorted_and_deterministic() {
    let mut km = Keymap::new();
    km.bind(None, "Z", "global.z").unwrap();
    km.bind(None, "Ctrl+A", "global.a").unwrap();
    km.bind(Some("sculpt"), "Z", "sculpt.z").unwrap();
    km.bind(Some("cad"), "Z", "cad.z").unwrap();
    km.bind(Some("mesh"), "Ctrl+A", "mesh.a").unwrap();
    km.bind(None, "F1", "app.help").unwrap();

    let conflicts = km.conflicts();
    let expected = vec![
        (
            "Ctrl+A".to_string(),
            "global".to_string(),
            "global.a".to_string(),
        ),
        (
            "Ctrl+A".to_string(),
            "mesh".to_string(),
            "mesh.a".to_string(),
        ),
        ("Z".to_string(), "cad".to_string(), "cad.z".to_string()),
        (
            "Z".to_string(),
            "global".to_string(),
            "global.z".to_string(),
        ),
        (
            "Z".to_string(),
            "sculpt".to_string(),
            "sculpt.z".to_string(),
        ),
    ];
    assert_eq!(conflicts, expected);
    let mut sorted = conflicts.clone();
    sorted.sort();
    assert_eq!(conflicts, sorted);
}

#[test]
fn keymap_disjoint_mode_bindings_do_not_conflict() {
    let mut km = Keymap::new();
    km.bind(Some("sculpt"), "G", "sculpt.grab").unwrap();
    km.bind(Some("mesh"), "G", "mesh.move").unwrap();
    assert!(km.conflicts().is_empty());
}

#[test]
fn keymap_literal_global_mode_does_not_collide_with_none_scope() {
    let mut km = Keymap::new();
    km.bind(None, "K", "root.cmd").unwrap();
    km.bind(Some("global"), "K", "mode_named_global.cmd")
        .unwrap();

    let k = Chord::parse("K").unwrap();
    assert_eq!(km.resolve(None, &k), Some("root.cmd"));
    assert_eq!(
        km.resolve(Some("global"), &k),
        Some("mode_named_global.cmd")
    );
    assert_eq!(km.len(), 2);
}

#[test]
fn keymap_integrates_with_mode_registry_active_mode() {
    let mut reg = ModeRegistry::new();
    reg.register(
        "sculpt",
        ModeDescriptor {
            id: "sculpt".to_string(),
            name: "Sculpt".to_string(),
            group: "sculpt".to_string(),
            panel_kinds: vec![],
            tool_ids: vec![],
        },
        None,
    )
    .unwrap();
    reg.register(
        "cad",
        ModeDescriptor {
            id: "cad".to_string(),
            name: "CAD".to_string(),
            group: "cad".to_string(),
            panel_kinds: vec![],
            tool_ids: vec![],
        },
        None,
    )
    .unwrap();

    let mut km = Keymap::new();
    km.bind(None, "Ctrl+S", "file.save").unwrap();
    km.bind(Some("sculpt"), "B", "sculpt.brush").unwrap();
    km.bind(Some("cad"), "B", "cad.bevel").unwrap();

    let b = Chord::parse("B").unwrap();
    let save = Chord::parse("Ctrl+S").unwrap();

    assert_eq!(km.resolve(reg.active_mode(), &b), None);
    assert_eq!(km.resolve(reg.active_mode(), &save), Some("file.save"));

    reg.select("sculpt").unwrap();
    assert_eq!(km.resolve(reg.active_mode(), &b), Some("sculpt.brush"));
    assert_eq!(km.resolve(reg.active_mode(), &save), Some("file.save"));

    reg.select("cad").unwrap();
    assert_eq!(km.resolve(reg.active_mode(), &b), Some("cad.bevel"));
    assert_eq!(km.resolve(reg.active_mode(), &save), Some("file.save"));
}
