//! Tabs and docking, driven only through input events.

use studio_ui::accesskit::{Action, Role};
use studio_ui::controls::dock::{Dock, DockContent, Layout, Part, Side};
use studio_ui::controls::text::TextField;
use studio_ui::harness::Harness;
use studio_ui::{Icon, Key, Modifiers, PointerButton, Pos2, Ui, pos2, vec2};

#[derive(Default)]
struct Panels {
    notes: String,
}

impl DockContent for Panels {
    fn title(&self, panel: &str) -> String {
        let mut title = panel.replace('_', " ");
        title[..1].make_ascii_uppercase();
        title
    }
    fn icon(&self, _: &str) -> Option<Icon> {
        Some(Icon::Dock)
    }
    fn show(&mut self, ui: &mut Ui, panel: &str) {
        if panel == "notes" {
            let _ = TextField::new("Notes text").show(ui, &mut self.notes);
        } else {
            ui.label(panel);
        }
    }
    fn can_close(&self, panel: &str) -> bool {
        panel != "viewport"
    }
}

struct App {
    dock: Dock,
    panels: Panels,
    commits: usize,
    live: usize,
    began: usize,
    closed: Vec<String>,
}

fn start() -> Layout {
    Layout::row([
        (1.0, Layout::tabs(["outliner", "assets"])),
        (
            3.0,
            Layout::column([
                (3.0, Layout::tabs(["viewport"])),
                (1.0, Layout::tabs(["timeline", "curves", "notes"])),
            ]),
        ),
        (1.0, Layout::tabs(["properties"])),
    ])
}

fn app() -> Harness<App> {
    let state = App {
        dock: Dock::new("main", start()),
        panels: Panels::default(),
        commits: 0,
        live: 0,
        began: 0,
        closed: Vec::new(),
    };
    Harness::new([1000.0, 600.0], state, |ui, app| {
        let out = app.dock.show(ui, &mut app.panels);
        app.commits += usize::from(out.edit.committed);
        app.live += usize::from(out.edit.live);
        app.began += usize::from(out.edit.began);
        app.closed.extend(out.closed);
    })
}

/// `[a* b] | [c*]` with `|` between columns and `/` between rows; `*` shows.
fn sketch(layout: &Layout) -> String {
    match layout {
        Layout::Tabs { panels, active } => {
            let names: Vec<String> = panels
                .iter()
                .enumerate()
                .map(|(i, name)| format!("{name}{}", if i == *active { "*" } else { "" }))
                .collect();
            format!("[{}]", names.join(" "))
        }
        Layout::Row(parts) => {
            let parts: Vec<_> = parts.iter().map(|part| sketch(&part.layout)).collect();
            format!("({})", parts.join(" | "))
        }
        Layout::Column(parts) => {
            let parts: Vec<_> = parts.iter().map(|part| sketch(&part.layout)).collect();
            format!("({})", parts.join(" / "))
        }
    }
}

fn now(h: &Harness<App>) -> String {
    h.state
        .dock
        .layout()
        .as_ref()
        .map(sketch)
        .unwrap_or_default()
}

const START: &str =
    "([outliner* assets] | ([viewport*] / [timeline* curves notes]) | [properties*])";

#[test]
fn the_arrangement_shows_as_described() {
    let h = app();
    assert_eq!(now(&h), START);
    assert_eq!(h.state.commits, 0, "showing it is no change");
    let left = h.find(Role::TabPanel, "Outliner").rect;
    let right = h.find(Role::TabPanel, "Properties").rect;
    let view = h.find(Role::TabPanel, "Viewport").rect;
    assert!((view.width() - 3.0 * left.width()).abs() < 1.0);
    assert!((left.width() - right.width()).abs() < 1.0);
    assert!(h.try_find(Role::TabPanel, "Assets").is_none());
    assert_eq!(h.find(Role::Tab, "Outliner").selected, Some(true));
    assert_eq!(h.find(Role::Tab, "Assets").selected, Some(false));
    assert!(h.unnamed_controls().is_empty());
    assert_eq!(h.find_all(Role::Splitter, "Resize panels").len(), 3);
}

#[test]
fn a_saved_arrangement_comes_back_exactly() {
    let mut h = app();
    h.click(Role::Tab, "Curves");
    let line = h.find(Role::TabPanel, "Outliner").rect.right_center() + vec2(2.0, 0.0);
    h.drag(line, line + vec2(73.0, 0.0));
    let saved = h.state.dock.save();
    let layout = h.state.dock.layout();
    let rects: Vec<_> = h
        .nodes()
        .iter()
        .filter(|node| node.role == Role::TabPanel)
        .map(|node| (node.name.clone(), node.rect))
        .collect();

    let mut other = app();
    assert_ne!(other.state.dock.layout(), layout);
    other.state.dock.restore(&saved, |_| true).unwrap();
    assert_eq!(
        other.state.dock.layout(),
        layout,
        "every share to the last bit"
    );
    other.settle();
    let restored: Vec<_> = other
        .nodes()
        .iter()
        .filter(|node| node.role == Role::TabPanel)
        .map(|node| (node.name.clone(), node.rect))
        .collect();
    assert_eq!(restored, rects);
    assert_eq!(other.state.dock.save(), saved);
}

#[test]
fn every_share_survives_saving() {
    let mut seed = 7u32;
    for _ in 0..20_000 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let share = f32::from_bits((seed >> 9) | 0x3f80_0000) - 0.999;
        let layout = Layout::row([(share, Layout::tabs(["a"])), (1.0, Layout::tabs(["b"]))]);
        let text = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<Layout>(&text).unwrap(), layout);
    }
}

#[test]
fn damaged_and_foreign_layouts_are_handled() {
    let mut dock = Dock::new("main", start());
    let before = dock.layout();
    let saved = dock.save();
    for text in [
        "",
        "{}",
        &saved[..saved.len() / 2],
        &saved.replace("\"version\": 1", "\"version\": 9"),
        &saved.replace("studio dock layout", "something else"),
    ] {
        assert!(dock.restore(text, |_| true).is_err(), "{text}");
        assert_eq!(dock.layout(), before);
    }
    // A panel this version does not have leaves its group.
    dock.restore(&saved, |panel| panel != "viewport" && panel != "timeline")
        .unwrap();
    assert_eq!(
        sketch(&dock.layout().unwrap()),
        "([outliner* assets] | [curves* notes] | [properties*])"
    );
    // Shares that make no sense and panels that are there twice.
    let odd = saved
        .replace("\"share\": 3.0", "\"share\": -2.0")
        .replace("assets", "outliner");
    dock.restore(&odd, |_| true).unwrap();
    assert_eq!(dock.layout().unwrap().panels().len(), 6);
}

#[test]
fn tabs_open_and_close_with_the_pointer() {
    let mut h = app();
    h.click(Role::Tab, "Assets");
    assert!(h.try_find(Role::TabPanel, "Assets").is_some());
    assert_eq!(h.state.commits, 1);
    h.click(Role::Button, "Close Assets");
    assert_eq!(h.state.closed, ["assets"]);
    assert!(h.try_find(Role::TabPanel, "Outliner").is_some());
    // The middle button closes too, but not what has to stay.
    for (name, open) in [("Notes", false), ("Viewport", true)] {
        let at = h.find(Role::Tab, name).rect.center();
        h.move_to(at);
        h.button(PointerButton::Middle, true);
        h.button(PointerButton::Middle, false);
        h.settle();
        assert_eq!(h.try_find(Role::Tab, name).is_some(), open, "{name}");
    }
    assert!(h.try_find(Role::Button, "Close Viewport").is_none());
}

#[test]
fn dragging_a_line_is_one_change() {
    let mut h = app();
    let before = h.find(Role::TabPanel, "Outliner").rect;
    let line = before.right_center() + vec2(2.0, 0.0);
    h.drag(line, line + vec2(60.0, 0.0));
    let after = h.find(Role::TabPanel, "Outliner").rect;
    assert!(
        (after.width() - before.width() - 60.0).abs() < 1.5,
        "{after}"
    );
    assert_eq!((h.state.began, h.state.commits), (1, 1));
    assert!(h.state.live > 5);
    // Not to nothing.
    let line = after.right_center() + vec2(2.0, 0.0);
    h.drag(line, line - vec2(900.0, 0.0));
    assert!(h.find(Role::TabPanel, "Outliner").rect.width() > 60.0);
}

#[test]
fn a_dragged_tab_joins_another_group_or_splits_it() {
    let mut h = app();
    let tab = h.find(Role::Tab, "Assets").rect.center();
    let target = h.find(Role::Tab, "Properties").rect;
    h.drag(tab, target.right_center() + vec2(20.0, 0.0));
    assert_eq!(
        now(&h),
        "([outliner*] | ([viewport*] / [timeline* curves notes]) | [properties assets*])"
    );
    // To the right edge of the viewport.
    let tab = h.find(Role::Tab, "Curves").rect.center();
    let view = h.find(Role::TabPanel, "Viewport").rect;
    h.drag(tab, view.right_center() - vec2(view.width() / 4.0, 0.0));
    assert!(now(&h).contains("([viewport*] | [curves*])"), "{}", now(&h));
    // Escape gives up.
    let before = h.state.dock.layout();
    let tab = h.find(Role::Tab, "Curves").rect.center();
    h.drag_hold(tab, tab + vec2(-600.0, 200.0));
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(h.state.dock.layout(), before);
}

#[test]
fn the_empty_part_of_a_bar_moves_the_whole_group() {
    let mut h = app();
    let last = h.find(Role::Tab, "Notes").rect;
    let view = h.find(Role::TabPanel, "Viewport").rect;
    let empty = last.right_center() + vec2(40.0, 0.0);
    h.drag(empty, view.left_center() + vec2(view.width() / 8.0, 0.0));
    assert_eq!(
        now(&h),
        "([outliner* assets] | [timeline* curves notes] | [viewport*] | [properties*])"
    );
}

#[test]
fn the_keyboard_alone_arranges_panels() {
    let mut h = app();
    h.click(Role::Tab, "Timeline");
    h.key_with(Modifiers::COMMAND, Key::Tab);
    assert_eq!(h.find(Role::Tab, "Curves").selected, Some(true));
    assert!(h.find(Role::Tab, "Curves").focused);
    h.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab);
    h.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab);
    assert!(h.find(Role::Tab, "Notes").focused, "around the end");
    // Arrows on the tabs.
    h.key(Key::ArrowLeft);
    assert!(h.find(Role::Tab, "Curves").focused);
    assert_eq!(h.find(Role::Tab, "Curves").selected, Some(true));

    let ctrl_alt = Modifiers::COMMAND | Modifiers::ALT;
    h.key_with(ctrl_alt, Key::ArrowRight);
    assert_eq!(
        now(&h),
        "([outliner* assets] | ([viewport*] / ([timeline notes*] | [curves*])) | [properties*])"
    );
    assert!(
        h.find(Role::Tab, "Curves").focused,
        "the keyboard goes along"
    );
    h.key_with(ctrl_alt, Key::ArrowRight);
    assert_eq!(
        now(&h),
        "([outliner* assets] | ([viewport*] / [timeline notes*]) | [properties curves*])"
    );
    h.key_with(ctrl_alt, Key::ArrowRight);
    assert!(
        now(&h).ends_with("| [properties*] | [curves*])"),
        "{}",
        now(&h)
    );

    h.key(Key::F6);
    assert!(h.find(Role::Tab, "Outliner").focused);
    h.key_with(Modifiers::SHIFT, Key::F6);
    h.key(Key::Delete);
    assert_eq!(h.state.closed, ["curves"]);
    assert!(now(&h).ends_with("| [properties*])"));
}

#[test]
fn the_keyboard_moves_the_line_between_panels() {
    let mut h = app();
    let before = h.find(Role::TabPanel, "Outliner").rect.width();
    for _ in 0..40 {
        h.key(Key::Tab);
        let line = h.focused().filter(|node| node.role == Role::Splitter);
        // The line beside the outliner is the tall one on the left.
        if line.is_some_and(|line| line.rect.center().x < 300.0) {
            break;
        }
    }
    assert_eq!(h.focused().map(|node| node.role), Some(Role::Splitter));
    h.key(Key::ArrowRight);
    h.key(Key::ArrowRight);
    h.key(Key::ArrowRight);
    h.key(Key::ArrowLeft);
    let after = h.find(Role::TabPanel, "Outliner").rect.width();
    assert!((after - before - 16.0).abs() < 0.5, "{before} to {after}");
    assert_eq!(h.state.commits, 4);
}

#[test]
fn a_panel_keeps_its_state_when_it_moves() {
    let mut h = app();
    h.click(Role::Tab, "Notes");
    h.click(Role::TextInput, "Notes text");
    h.type_text("frame 12");
    assert_eq!(h.state.dock.active_panel(), Some("notes"));
    let field = h.find(Role::TextInput, "Notes text").id;
    h.state.dock.move_panel("notes", Side::Left);
    h.settle();
    assert_eq!(h.find(Role::TextInput, "Notes text").id, field);
}

#[test]
fn closed_panels_can_be_opened_again() {
    let mut h = app();
    h.click(Role::Button, "Close Timeline");
    h.state.dock.open("timeline");
    h.settle();
    assert!(h.find(Role::Tab, "Timeline").focused);
    assert_eq!(h.find(Role::Tab, "Timeline").selected, Some(true));
    for panel in [
        "outliner",
        "assets",
        "timeline",
        "curves",
        "notes",
        "properties",
        "viewport",
    ] {
        h.state.dock.close(panel);
    }
    h.settle();
    assert_eq!(h.state.dock.layout(), None);
    let empty = h.state.dock.save();
    h.state.dock.open("viewport");
    h.settle();
    assert_eq!(now(&h), "[viewport*]");
    h.state.dock.restore(&empty, |_| true).unwrap();
    assert_eq!(h.state.dock.layout(), None);
}

#[test]
fn a_screen_reader_can_change_tabs() {
    let mut h = app();
    let tab = h.find(Role::Tab, "Assets");
    h.accessibility_action(&tab, Action::Click, None);
    assert!(h.try_find(Role::TabPanel, "Assets").is_some());
}

/// The panels of the other windows, in the same form.
fn others(h: &Harness<App>) -> Vec<String> {
    let windows = h.state.dock.windows();
    windows.iter().map(|w| sketch(&w.layout)).collect()
}

/// Lets a tab go left of the main window.
fn drag_out(h: &mut Harness<App>, tab: &str) {
    let from = h.find(Role::Tab, tab).rect.center();
    h.drag(from, pos2(-60.0, 300.0));
    h.settle();
    let out = h.state.dock.is_floating(&tab.to_lowercase());
    assert!(out, "{tab}, held at {from}, stayed in {}", now(h));
}

#[test]
fn a_group_goes_on_showing_what_it_showed_when_a_tab_leaves_it() {
    let mut h = app();
    // Not the one that shows: that one stays.
    h.click(Role::Tab, "Curves");
    let to = h.find(Role::Tab, "Properties").rect.right_center() + vec2(20.0, 0.0);
    let from = h.find(Role::Tab, "Notes").rect.center();
    h.drag(from, to);
    assert!(now(&h).contains("[timeline curves*]"), "{}", now(&h));
    assert!(now(&h).ends_with("[properties notes*])"));
    // The one that shows: the tab after it, or before it at the end.
    let from = h.find(Role::Tab, "Curves").rect.center();
    let to = h.find(Role::Tab, "Notes").rect.right_center() + vec2(20.0, 0.0);
    h.drag(from, to);
    assert!(now(&h).contains("[timeline*]"), "{}", now(&h));
    assert_eq!(h.state.commits, 3, "a click and two drags");
}

#[test]
fn resting_on_a_tab_during_a_drag_leaves_no_trace() {
    let mut h = app();
    let from = h.find(Role::Tab, "Notes").rect.center();
    let assets = h.find(Role::Tab, "Assets").rect.center();
    h.drag_hold(from, assets);
    h.wait(1.0);
    // Dropped elsewhere.
    let to = h.find(Role::Tab, "Properties").rect.right_center() + vec2(20.0, 0.0);
    h.move_to(to);
    h.settle();
    h.release();
    h.settle();
    assert_eq!(
        now(&h),
        "([outliner* assets] | ([viewport*] / [timeline* curves]) | [properties notes*])"
    );
    // And given up.
    let before = now(&h);
    let from = h.find(Role::Tab, "Curves").rect.center();
    h.drag_hold(from, assets);
    h.wait(1.0);
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(now(&h), before);
}

#[test]
fn a_tab_dragged_out_of_the_window_gets_its_own() {
    let mut h = app();
    let size = h.find(Role::TabPanel, "Outliner").rect.size();
    drag_out(&mut h, "Assets");
    assert_eq!(
        now(&h),
        "([outliner*] | ([viewport*] / [timeline* curves notes]) | [properties*])"
    );
    assert_eq!(others(&h), ["[assets*]"]);
    assert!(h.state.dock.is_floating("assets"));
    assert_eq!(
        (h.state.began, h.state.commits),
        (1, 1),
        "one drag is one step"
    );
    let window = &h.state.dock.windows()[0];
    assert!((window.size[0] - size.x.max(240.0)).abs() < 1.0);
    // It is a panel like any other, for the eye and for a screen reader.
    assert!(h.find(Role::TabPanel, "Assets").rect.width() > 100.0);
    assert!(h.find(Role::Tab, "Assets").focused);
    assert!(h.unnamed_controls().is_empty());
}

#[test]
fn a_tab_comes_back_by_dragging_it_over_the_main_window() {
    let mut h = app();
    drag_out(&mut h, "Assets");
    let drop = |h: &mut Harness<App>, tab: &str, to: Pos2| {
        let from = h.find(Role::Tab, tab).rect.center();
        h.drag(from, to);
        h.settle();
    };
    // Onto the right half of the outliner, which the window does not cover.
    let outliner = h.find(Role::TabPanel, "Properties").rect;
    drop(&mut h, "Assets", outliner.center_bottom() - vec2(0.0, 20.0));
    assert_eq!(others(&h), Vec::<String>::new());
    assert!(
        now(&h).ends_with("([properties*] / [assets*]))"),
        "{}",
        now(&h)
    );
    // Onto a tab bar.
    drag_out(&mut h, "Assets");
    let bar = h.find(Role::Tab, "Properties").rect.right_center() + vec2(30.0, 0.0);
    drop(&mut h, "Assets", bar);
    assert!(now(&h).ends_with("[properties assets*])"), "{}", now(&h));
    // From the main window into another one.
    drag_out(&mut h, "Assets");
    let window = h.find(Role::TabPanel, "Assets").rect;
    drop(&mut h, "Notes", window.center());
    assert_eq!(others(&h), ["[assets notes*]"]);
    // Escape puts it back there.
    let from = h.find(Role::Tab, "Notes").rect.center();
    h.drag_hold(from, outliner.center());
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(others(&h), ["[assets notes*]"]);
    assert_eq!(h.state.began, h.state.commits);
}

/// Every share, not only the order.
fn assert_same_place(h: &Harness<App>, wanted: &Layout) {
    fn compare(a: &Layout, b: &Layout) {
        match (a, b) {
            (Layout::Row(a), Layout::Row(b)) | (Layout::Column(a), Layout::Column(b)) => {
                assert_eq!(a.len(), b.len());
                let sum = |parts: &[Part]| parts.iter().map(|p| p.share).sum::<f32>();
                let (all_a, all_b) = (sum(a), sum(b));
                for (a, b) in a.iter().zip(b) {
                    let (one, other) = (a.share / all_a, b.share / all_b);
                    assert!((one - other).abs() < 1e-3, "{one} and {other}");
                    compare(&a.layout, &b.layout);
                }
            }
            (Layout::Tabs { panels: a, .. }, Layout::Tabs { panels: b, .. }) => assert_eq!(a, b),
            _ => panic!("{a:?} and {b:?}"),
        }
    }
    compare(&h.state.dock.layout().unwrap(), wanted);
}

#[test]
fn every_panel_goes_back_to_where_it_was() {
    for panel in start().panels() {
        let mut h = app();
        h.state.dock.float(panel);
        h.settle();
        assert_eq!(others(&h), [format!("[{panel}*]")]);
        assert!(!h.state.dock.layout().unwrap().panels().contains(&panel));
        h.click(Role::Button, "Put back into the main window");
        assert_eq!(others(&h), Vec::<String>::new());
        assert_same_place(&h, &start());
        assert_eq!(h.state.dock.active_panel(), Some(panel));
    }
    // Several at once, in another order, with one that is gone meanwhile.
    let mut h = app();
    for panel in ["curves", "timeline", "viewport", "notes"] {
        h.state.dock.float(panel);
    }
    h.settle();
    assert_eq!(now(&h), "([outliner* assets] | [properties*])");
    h.state.dock.close("outliner");
    for panel in ["notes", "viewport", "curves", "timeline"] {
        h.state.dock.put_back(panel);
    }
    h.settle();
    assert_eq!(
        now(&h),
        "([assets*] | ([viewport*] / [timeline* curves notes]) | [properties*])"
    );
}

#[test]
fn the_keyboard_alone_moves_panels_between_windows() {
    let ctrl_alt = Modifiers::COMMAND | Modifiers::ALT;
    let mut h = app();
    h.click(Role::Tab, "Curves");
    h.key_with(ctrl_alt, Key::Enter);
    assert_eq!(others(&h), ["[curves*]"]);
    assert!(h.find(Role::Tab, "Curves").focused);
    // F6 reaches the groups of all windows.
    h.key(Key::F6);
    assert!(h.find(Role::Tab, "Outliner").focused);
    h.key_with(Modifiers::SHIFT, Key::F6);
    assert!(h.find(Role::Tab, "Curves").focused);
    h.key_with(ctrl_alt, Key::Enter);
    assert_eq!(others(&h), Vec::<String>::new());
    assert!(now(&h).contains("[timeline curves* notes]"), "{}", now(&h));
    assert!(h.find(Role::Tab, "Curves").focused);
    // The menu of a tab does the same.
    h.key_with(Modifiers::SHIFT, Key::F10);
    h.settle();
    assert!(h.find(Role::MenuItem, "Move to a New Window").focused);
    h.key(Key::Enter);
    assert_eq!(others(&h), ["[curves*]"]);
    let tab = h.find(Role::Tab, "Curves").rect.center();
    h.secondary_click_at(tab);
    h.click(Role::MenuItem, "Put Back into the Main Window");
    assert_eq!(others(&h), Vec::<String>::new());
    let tab = h.find(Role::Tab, "Viewport").rect.center();
    h.secondary_click_at(tab);
    assert!(!h.find(Role::MenuItem, "Close Panel").enabled);
}

#[test]
fn windows_are_part_of_a_saved_arrangement() {
    let mut h = app();
    let plain = h.state.dock.save();
    assert!(!plain.contains("windows"), "old files stay as they were");
    h.click(Role::Tab, "Assets");
    h.state.dock.float("assets");
    h.state.dock.float("properties");
    h.settle();
    let saved = h.state.dock.save();
    let mut other = app();
    other.state.dock.restore(&saved, |_| true).unwrap();
    other.settle();
    assert_eq!(other.state.dock.save(), saved);
    assert_eq!(others(&other), ["[assets*]", "[properties*]"]);
    // It still knows where they belong.
    other.state.dock.put_back("properties");
    other.state.dock.put_back("assets");
    assert_same_place(&other, &start());

    // A window whose panel is unknown stays closed, and damage does no harm.
    let mut other = app();
    let odd = saved.replace("\"size\": [", "\"size\": [\n -1e30, 1.0], \"old\": [");
    other
        .state
        .dock
        .restore(&odd, |panel| panel != "assets")
        .unwrap();
    other.settle();
    assert_eq!(others(&other), ["[properties*]"]);
    assert!(other.state.dock.windows()[0].size[0] >= 200.0);
    // Undo goes back to one window.
    other.state.dock.restore(&plain, |_| true).unwrap();
    other.settle();
    assert_eq!(now(&other), START);
    assert_eq!(others(&other), Vec::<String>::new());
}

#[test]
fn a_panel_in_its_own_window_keeps_its_state() {
    let mut h = app();
    h.click(Role::Tab, "Notes");
    h.click(Role::TextInput, "Notes text");
    h.type_text("frame 12");
    let field = h.find(Role::TextInput, "Notes text").id;
    drag_out(&mut h, "Notes");
    let again = h.find(Role::TextInput, "Notes text");
    assert_eq!(again.id, field);
    assert_eq!(again.value.as_deref(), Some("frame 12"));
    h.click(Role::Button, "Close Notes");
    assert_eq!(h.state.closed, ["notes"]);
    assert_eq!(others(&h), Vec::<String>::new());
    // Opened again it goes next to what the person works in.
    h.click(Role::Tab, "Properties");
    h.state.dock.open("notes");
    h.settle();
    assert!(now(&h).ends_with("[properties notes*])"));
}
