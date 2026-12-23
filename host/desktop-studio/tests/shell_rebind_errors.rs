use desktop_studio::studio_shell::shell::KeymapError;
use desktop_studio::studio_shell::{ScriptError, StudioMode, StudioWorkspace, exec_script};

fn workspace() -> StudioWorkspace {
    StudioWorkspace::new(StudioMode::Model)
}

fn script_failure(ws: &mut StudioWorkspace, script: &str) -> (usize, String) {
    match exec_script(ws, script) {
        Err(ScriptError::LineError { line, message }) => (line, message),
        Ok(out) => panic!("script {script:?} succeeded: {out:?}"),
    }
}

#[test]
fn conflicting_rebind_is_reported_and_keeps_the_old_binding() {
    let mut ws = workspace();
    let before = ws.keymap.bindings.clone();

    assert_eq!(
        ws.rebind_key("control+z", "toggle_pause"),
        Some(KeymapError::Conflict {
            chord: "Ctrl+Z".into(),
            existing_action: "undo".into(),
            requested_action: "toggle_pause".into(),
        })
    );
    assert_eq!(ws.keymap.bindings, before);

    let (line, message) = script_failure(&mut ws, "query mode\nrebind_key ctrl+z toggle_pause");
    assert_eq!(line, 2);
    assert_eq!(
        message,
        "shortcut conflict: 'Ctrl+Z' is already bound to 'undo' (cannot bind 'toggle_pause')"
    );
    assert_eq!(ws.keymap.bindings, before);
}

#[test]
fn invalid_rebind_is_reported_and_keeps_every_binding() {
    let mut ws = workspace();
    let before = ws.keymap.bindings.clone();

    for chord in ["Hyper+K", "Ctrl+", "", "A+B", "Ctrl+Control+Z"] {
        assert!(
            matches!(
                ws.rebind_key(chord, "toggle_pause"),
                Some(KeymapError::InvalidChord { .. })
            ),
            "{chord:?}"
        );
    }
    // A blank action on a bound chord must not clear or replace that binding.
    assert!(matches!(
        ws.rebind_key("Ctrl+Z", "   "),
        Some(KeymapError::InvalidAction { .. })
    ));
    assert_eq!(ws.keymap.bindings, before);

    let (line, message) = script_failure(&mut ws, "rebind_key Hyper+K toggle_pause");
    assert_eq!(line, 1);
    assert!(
        message.starts_with("invalid shortcut chord 'Hyper+K':"),
        "{message}"
    );
    assert_eq!(ws.keymap.bindings, before);
}

#[test]
fn free_chords_and_same_action_respellings_are_applied() {
    let mut ws = workspace();
    let count = ws.keymap.bindings.len();

    assert_eq!(ws.rebind_key("shift+control+p", "command_palette"), None);
    assert_eq!(ws.rebind_key("Ctrl+Shift+P", "command_palette"), None);
    assert_eq!(ws.keymap.bindings.len(), count + 1);
    assert_eq!(ws.keymap.bindings["Ctrl+Shift+P"], "command_palette");
}

#[test]
fn query_key_accepts_any_modifier_order_casing_and_alias() {
    let mut ws = workspace();
    let spellings = [
        "Ctrl+Shift+P",
        "shift+ctrl+p",
        "Control+Shift+P",
        "SHIFT+CONTROL+p",
    ];
    let mut script = String::from("rebind_key shift+control+p command_palette\n");
    for spelling in spellings {
        script.push_str(&format!("query key {spelling}\n"));
    }

    let out = exec_script(&mut ws, &script).unwrap();
    let expected: Vec<(String, String)> = spellings
        .iter()
        .map(|s| (format!("key {s}"), "command_palette".to_string()))
        .collect();
    assert_eq!(out.queries, expected);
}

#[test]
fn query_key_distinguishes_unbound_from_invalid() {
    let mut ws = workspace();
    assert_eq!(
        script_failure(&mut ws, "query key alt+z").1,
        "unbound key 'alt+z'"
    );
    assert!(
        script_failure(&mut ws, "query key Hyper+Z")
            .1
            .starts_with("invalid shortcut chord 'Hyper+Z':")
    );
}
