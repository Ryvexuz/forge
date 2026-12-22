//! Keyboard-only flows of the command palette.

use std::collections::BTreeMap;

use desktop_studio::command_palette::{
    CommandPaletteState, PAGE_ROWS, PaletteOutcome, RECENT_CAPACITY, TOGGLE_CHORD,
};
use editor_shell::hotkey::Chord;

fn press(palette: &mut CommandPaletteState, chord: &str) -> PaletteOutcome {
    palette.handle_chord(&Chord::parse(chord).expect("test chord"))
}

fn opened() -> CommandPaletteState {
    let mut palette = CommandPaletteState::default();
    assert_eq!(press(&mut palette, TOGGLE_CHORD), PaletteOutcome::Handled);
    palette
}

fn names(palette: &CommandPaletteState) -> Vec<&'static str> {
    palette.results().iter().map(|item| item.name).collect()
}

/// Opens, searches for `query` and presses Enter.
fn run(palette: &mut CommandPaletteState, query: &str) -> PaletteOutcome {
    if !palette.is_open() {
        press(palette, TOGGLE_CHORD);
    }
    palette.type_text(query);
    press(palette, "Enter")
}

#[test]
fn closed_palette_ignores_everything_but_the_toggle() {
    let mut palette = CommandPaletteState::default();
    for chord in ["Enter", "Escape", "Down", "Ctrl+S"] {
        assert_eq!(press(&mut palette, chord), PaletteOutcome::Ignored);
    }
    assert_eq!(palette.type_text("save"), PaletteOutcome::Ignored);
    assert_eq!(palette.usage_hint(), None);

    press(&mut palette, TOGGLE_CHORD);
    assert!(palette.is_open());
    assert_eq!(press(&mut palette, "Ctrl+S"), PaletteOutcome::Handled);
    press(&mut palette, TOGGLE_CHORD);
    assert!(!palette.is_open());
}

#[test]
fn query_editing_and_escape() {
    let mut palette = opened();
    palette.type_text("study_x");
    press(&mut palette, "Backspace");
    assert_eq!(palette.query(), "study_");
    press(&mut palette, "Ctrl+U");
    assert_eq!(palette.query(), "");
    palette.type_text("eda");
    press(&mut palette, "Ctrl+Backspace");
    assert_eq!(palette.query(), "");

    palette.type_text("eda");
    press(&mut palette, "Escape");
    assert!(!palette.is_open());
    press(&mut palette, TOGGLE_CHORD);
    assert_eq!(palette.query(), "");
    assert_eq!(palette.selected(), 0);
}

#[test]
fn selection_wraps_on_arrows_and_clamps_on_pages() {
    let mut palette = opened();
    let last = palette.results().len() - 1;
    assert!(last > PAGE_ROWS);

    press(&mut palette, "Up");
    assert_eq!(palette.selected(), last);
    press(&mut palette, "Down");
    assert_eq!(palette.selected(), 0);

    press(&mut palette, "PageUp");
    assert_eq!(palette.selected(), 0);
    press(&mut palette, "PageDown");
    assert_eq!(palette.selected(), PAGE_ROWS);
    press(&mut palette, "Up");
    assert_eq!(palette.selected(), PAGE_ROWS - 1);
    for _ in 0..=last / PAGE_ROWS {
        press(&mut palette, "PageDown");
    }
    assert_eq!(palette.selected(), last);

    palette.type_text("study");
    assert_eq!(palette.selected(), 0, "a new search selects the best row");
}

#[test]
fn no_match_leaves_nothing_to_run() {
    let mut palette = opened();
    palette.type_text("zzzzqqqq");
    assert!(palette.results().is_empty());
    for chord in ["Up", "Down", "PageDown", "Tab", "Enter"] {
        assert_eq!(press(&mut palette, chord), PaletteOutcome::Handled);
    }
    assert!(palette.is_open());
    assert_eq!(palette.selected(), 0);
    assert_eq!(palette.usage_hint(), None);
    assert_eq!(palette.recent().count(), 0);
}

#[test]
fn enter_runs_the_selected_verb_and_records_it() {
    let mut palette = opened();
    palette.type_text("project save");
    assert_eq!(names(&palette)[0], "project_save");
    assert_eq!(
        press(&mut palette, "Enter"),
        PaletteOutcome::Run("project_save".into())
    );
    assert!(!palette.is_open());
    assert_eq!(palette.recent().collect::<Vec<_>>(), ["project_save"]);
}

#[test]
fn empty_query_lists_recent_verbs_newest_first_then_by_name() {
    let mut palette = opened();
    let untouched = names(&palette);
    let mut sorted = untouched.clone();
    sorted.sort_unstable();
    assert_eq!(untouched, sorted);

    run(&mut palette, "study_show");
    run(&mut palette, "project_new");
    run(&mut palette, "study_show");
    press(&mut palette, TOGGLE_CHORD);

    let rows = palette.results();
    assert_eq!(rows.len(), untouched.len());
    assert_eq!(rows[0].name, "study_show");
    assert_eq!(rows[1].name, "project_new");
    assert!(rows[0].recent && rows[1].recent && !rows[2].recent);
    let rest: Vec<&str> = rows[2..].iter().map(|item| item.name).collect();
    assert!(rest.is_sorted());

    // Enter on an empty search repeats the last verb.
    assert_eq!(
        press(&mut palette, "Enter"),
        PaletteOutcome::Run("study_show".into())
    );
}

#[test]
fn recent_list_is_bounded() {
    let mut palette = opened();
    let runnable: Vec<&str> = palette
        .results()
        .iter()
        .filter(|item| item.required_args == 0)
        .map(|item| item.name)
        .collect();
    assert!(runnable.len() > RECENT_CAPACITY);
    for name in &runnable[..=RECENT_CAPACITY] {
        if !palette.is_open() {
            press(&mut palette, TOGGLE_CHORD);
        }
        let target = names(&palette)
            .iter()
            .position(|row| row == name)
            .expect("listed");
        for _ in 0..target {
            press(&mut palette, "Down");
        }
        assert_eq!(
            press(&mut palette, "Enter"),
            PaletteOutcome::Run(name.to_string())
        );
    }
    assert_eq!(palette.recent().count(), RECENT_CAPACITY);
    assert!(palette.recent().all(|name| name != runnable[0]));
}

#[test]
fn ranking_is_stable_and_recency_breaks_ties() {
    let mut palette = opened();
    palette.type_text("study_");
    let before = names(&palette);
    assert_eq!(before, names(&palette));
    assert_eq!(before, names(&palette.clone()));

    // study_new, study_cam and the like score the same for this search, so
    // names decide until one of them has been run.
    let position = |rows: &[&str], name: &str| rows.iter().position(|row| *row == name);
    assert!(position(&before, "study_new") < position(&before, "study_open"));

    press(&mut palette, "Escape");
    run(&mut palette, "study_open");
    // study_open takes only an optional path, so Enter runs it.
    assert_eq!(palette.recent().next(), Some("study_open"));
    press(&mut palette, TOGGLE_CHORD);
    palette.type_text("study_");
    assert_eq!(names(&palette)[0], "study_open");
}

#[test]
fn recency_does_not_surface_non_matching_verbs() {
    let mut palette = opened();
    run(&mut palette, "project_new");
    press(&mut palette, TOGGLE_CHORD);
    palette.type_text("eda_drc");
    assert_eq!(names(&palette)[0], "eda_drc");
    assert!(!names(&palette).contains(&"project_new"));
}

#[test]
fn aliases_match_and_run_the_canonical_verb() {
    let mut palette = opened();
    palette.type_text("sim_fluid");
    let top = &palette.results()[0];
    assert_eq!(top.name, "fluid_sim_bridge");
    assert!(top.matched.is_empty(), "the alias matched, not the name");
    press(&mut palette, "Enter");
    palette.type_text("tank");
    assert_eq!(
        press(&mut palette, "Enter"),
        PaletteOutcome::Run("fluid_sim_bridge tank".into())
    );
}

#[test]
fn verbs_with_required_arguments_prompt_with_usage() {
    let mut palette = opened();
    palette.type_text("publish_cad");
    assert_eq!(palette.results()[0].required_args, 5);
    let usage = "publish_cad <part_id> <lx> <ly> <lz> <steel|aluminum>";
    assert!(palette.usage_hint().expect("row hint").contains(usage));

    assert_eq!(press(&mut palette, "Enter"), PaletteOutcome::Handled);
    assert_eq!(palette.argument_entry(), Some(("publish_cad", "")));
    assert!(palette.usage_hint().expect("prompt hint").contains(usage));

    // Neither an empty nor a short entry runs.
    assert_eq!(press(&mut palette, "Enter"), PaletteOutcome::Handled);
    palette.type_text("rail 1 2");
    assert_eq!(press(&mut palette, "Enter"), PaletteOutcome::Handled);
    let hint = palette.usage_hint().expect("error hint");
    assert!(hint.starts_with("Missing arguments"), "{hint}");
    assert_eq!(palette.recent().count(), 0);

    palette.type_text(" 3 steell");
    press(&mut palette, "Backspace");
    assert!(!palette.usage_hint().expect("hint").starts_with("Missing"));
    assert_eq!(
        press(&mut palette, "Enter"),
        PaletteOutcome::Run("publish_cad rail 1 2 3 steel".into())
    );
    assert_eq!(palette.recent().next(), Some("publish_cad"));
}

#[test]
fn escape_leaves_argument_entry_before_closing() {
    let mut palette = opened();
    palette.type_text("project_open");
    press(&mut palette, "Enter");
    palette.type_text("a.bsproj");
    press(&mut palette, "Ctrl+U");
    assert_eq!(palette.argument_entry(), Some(("project_open", "")));

    press(&mut palette, "Escape");
    assert!(palette.is_open());
    assert_eq!(palette.argument_entry(), None);
    assert_eq!(palette.query(), "project_open");
    press(&mut palette, "Escape");
    assert!(!palette.is_open());
}

#[test]
fn tab_enters_optional_arguments() {
    let mut palette = opened();
    palette.type_text("study_save");
    assert_eq!(palette.results()[0].required_args, 0);
    press(&mut palette, "Tab");
    palette.type_text("  rail.study  ");
    assert_eq!(
        press(&mut palette, "Enter"),
        PaletteOutcome::Run("study_save rail.study".into())
    );

    press(&mut palette, TOGGLE_CHORD);
    palette.type_text("project_new");
    press(&mut palette, "Tab");
    assert_eq!(palette.argument_entry(), None, "takes no arguments");
}

#[test]
fn pasted_newlines_cannot_add_script_lines() {
    let mut palette = opened();
    palette.type_text("project_open");
    press(&mut palette, "Enter");
    palette.type_text("a.bsproj\nproject_new\r\t");
    assert_eq!(
        press(&mut palette, "Enter"),
        PaletteOutcome::Run("project_open a.bsprojproject_new".into())
    );
}

#[test]
fn optional_placeholders_are_not_required() {
    let palette = opened();
    let rows = palette.results();
    let required = |name: &str| {
        rows.iter()
            .find(|item| item.name == name)
            .map(|item| item.required_args)
    };
    assert_eq!(required("graph_connect"), Some(3));
    assert_eq!(required("workflow_diff"), Some(2));
    assert_eq!(required("media_deliver"), Some(1));
    assert_eq!(required("study_cam"), Some(0));
}

#[test]
fn hotkeys_are_shown_in_canonical_form() {
    let mut palette = opened();
    let bindings: BTreeMap<String, String> = [
        ("shift+control+s", "project_save_as"),
        ("Ctrl+S", "save_workspace"),
        ("Ctrl+Z", "undo"),
        ("Hyper+N", "project_new"),
    ]
    .map(|(chord, action)| (chord.to_string(), action.to_string()))
    .into();
    palette.set_hotkeys(&bindings);

    let rows = palette.results();
    let hotkey = |name: &str| {
        rows.iter()
            .find(|item| item.name == name)
            .and_then(|item| item.hotkey.clone())
    };
    assert_eq!(hotkey("project_save_as").as_deref(), Some("Ctrl+Shift+S"));
    assert_eq!(hotkey("save_workspace").as_deref(), Some("Ctrl+S"));
    assert_eq!(hotkey("project_new"), None);
    assert!(palette.key_hint().contains(TOGGLE_CHORD));
}

#[test]
fn matched_positions_index_the_name() {
    let mut palette = opened();
    palette.type_text("edadrc");
    let top = &palette.results()[0];
    assert_eq!(top.name, "eda_drc");
    assert_eq!(top.matched, [0, 1, 2, 4, 5, 6]);
}
