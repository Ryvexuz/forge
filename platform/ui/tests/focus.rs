//! Tab goes on from what was clicked, in every control, driven only through
//! input events.

use std::borrow::Cow;

use studio_ui::controls::button::{Button, checkbox};
use studio_ui::controls::choice::choice;
use studio_ui::controls::color::{ColorSpec, color_field};
use studio_ui::controls::curve::{Curve, CurveEditor, CurveKey, CurveState};
use studio_ui::controls::dialog::Dialog;
use studio_ui::controls::dock::{Dock, DockContent, Layout};
use studio_ui::controls::menu::{Menu, MenuEntry, menu_bar};
use studio_ui::controls::number::{NumberField, NumberSpec};
use studio_ui::controls::property::{AssetSpec, PropertyGrid};
use studio_ui::controls::ruler::{Ruler, TimeView};
use studio_ui::controls::search::{Entry, SearchList};
use studio_ui::controls::slider::slider;
use studio_ui::controls::table::{Column, Table, TableSource, TableState};
use studio_ui::controls::text::TextField;
use studio_ui::controls::toolbar::{ToolbarItem, toolbar};
use studio_ui::controls::tree::{Tree, TreeSource, TreeState};
use studio_ui::harness::Harness;
use studio_ui::{Command, CommandSet, Icon, Id, Key, Modifiers, Ui, vec2};

struct State {
    text: String,
    checked: [bool; 1],
    number: f64,
    vector: [[f64; 3]; 1],
    color: [[f32; 4]; 1],
    mode: usize,
    asset: [Option<String>; 1],
    commands: CommandSet,
    tree: TreeState<usize>,
    table: TableState,
    time: TimeView,
    playhead: i64,
    curves: CurveState,
    curve: Curve,
    dock: Dock,
    presses: u32,
    dialog: bool,
}

impl State {
    fn new() -> Self {
        Self {
            text: "Lamp".into(),
            checked: [true],
            number: 0.5,
            vector: [[1.0, 2.0, 3.0]],
            color: [[0.2, 0.4, 0.6, 1.0]],
            mode: 1,
            asset: [Some("wood.png".into())],
            commands: CommandSet::new([
                Command::new("open", "File", "Open").icon(Icon::Folder),
                Command::new("save", "File", "Save").icon(Icon::Save),
                Command::new("undo", "Edit", "Undo").icon(Icon::Undo),
            ]),
            tree: TreeState::default(),
            table: TableState::default(),
            time: TimeView {
                start: 0.0,
                zoom: 5.0,
            },
            playhead: 0,
            curves: CurveState::default(),
            curve: Curve::new([CurveKey::new(10.0, 0.0), CurveKey::new(40.0, 1.0)]),
            dock: Dock::new("dock", Layout::tabs(["one", "two"])),
            presses: 0,
            dialog: false,
        }
    }
}

const NAMES: [&str; 4] = ["Lamp", "Chair", "Table", "Door"];

struct Things;

impl TreeSource for Things {
    type Key = usize;
    fn revision(&self) -> u64 {
        0
    }
    fn children(&self, parent: Option<usize>, out: &mut Vec<usize>) {
        if parent.is_none() {
            out.extend(0..NAMES.len());
        }
    }
    fn has_children(&self, _: usize) -> bool {
        false
    }
    fn parent(&self, _: usize) -> Option<usize> {
        None
    }
    fn contains(&self, key: usize) -> bool {
        key < NAMES.len()
    }
    fn label(&self, key: usize) -> Cow<'_, str> {
        NAMES[key].into()
    }
}

impl TableSource for Things {
    fn revision(&self) -> u64 {
        0
    }
    fn row_count(&self) -> usize {
        NAMES.len()
    }
    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        format!("{} {column}", NAMES[row]).into()
    }
    fn compare(&self, a: usize, b: usize, _: usize) -> std::cmp::Ordering {
        NAMES[a].cmp(NAMES[b])
    }
}

struct Panels;

impl DockContent for Panels {
    fn title(&self, panel: &str) -> String {
        panel.into()
    }
    fn show(&mut self, ui: &mut Ui, panel: &str) {
        ui.add(Button::new(&format!("Inside {panel}")));
    }
}

type Page = fn(&mut Ui, &mut State);

const PAGES: &[(&str, Page)] = &[
    ("button", |ui, s| {
        if ui.add(Button::new("Press")).clicked() {
            s.presses += 1;
        }
    }),
    ("check box", |ui, s| {
        let _ = checkbox(ui, "Visible", &mut s.checked);
    }),
    ("choice", |ui, s| {
        let modes = ["Opaque", "Masked", "Clear"];
        let _ = choice(ui, "Mode", &modes, std::slice::from_mut(&mut s.mode), 150.0);
    }),
    ("text", |ui, s| {
        let _ = TextField::new("Name").width(150.0).show(ui, &mut s.text);
    }),
    ("number", |ui, s| {
        let _ = NumberField::new("Width", NumberSpec::default())
            .width(120.0)
            .show(ui, std::slice::from_mut(&mut s.number));
    }),
    ("slider", |ui, s| {
        let spec = NumberSpec::default().range(0.0, 1.0);
        let _ = slider(ui, "Opacity", &mut s.number, &spec, 220.0);
    }),
    ("colour", |ui, s| {
        let _ = color_field(ui, "Paint", &mut s.color, ColorSpec::default(), 180.0);
    }),
    ("properties", |ui, s| {
        PropertyGrid::new("Properties").show(ui, |rows| {
            rows.section("Object", |rows| {
                let _ = rows.vector("Position", &mut s.vector, NumberSpec::length(), None);
                let _ = rows.asset(
                    "Picture",
                    &mut s.asset,
                    AssetSpec {
                        kind: "texture",
                        icon: Icon::Image,
                        available: &["wood.png", "stone.png"],
                    },
                );
                let _ = rows.toggle("Shown", &mut s.checked, None);
            });
        });
    }),
    ("menu bar", |ui, s| {
        let menus = [
            Menu::new("File", [MenuEntry::Command("open")]),
            Menu::new("Edit", [MenuEntry::Command("undo")]),
        ];
        menu_bar(ui, &mut s.commands, &menus);
    }),
    ("toolbar", |ui, s| {
        let items = [ToolbarItem::Icon("open"), ToolbarItem::Text("save")];
        toolbar(ui, "Tools", &mut s.commands, &items);
    }),
    ("tree", |ui, s| {
        Tree::new("Outliner")
            .height(110.0)
            .show(ui, &mut s.tree, &Things);
    }),
    ("table", |ui, s| {
        let columns = [Column::new("Name", 120.0), Column::new("Kind", 80.0)];
        Table::new("Things", &columns)
            .height(120.0)
            .show(ui, &mut s.table, &Things);
    }),
    ("ruler", |ui, s| {
        let _ = Ruler::new("Time", 24, (0, 100)).show(ui, &mut s.time, &mut s.playhead);
    }),
    ("curve", |ui, s| {
        let _ = CurveEditor::new("Height").height(120.0).show(
            ui,
            &mut s.time,
            &mut s.curves,
            &mut s.curve,
        );
    }),
    ("search", |ui, s| {
        let entries: Vec<_> = NAMES
            .iter()
            .map(|name| Entry {
                text: name,
                detail: "",
                right: String::new(),
                icon: None,
                enabled: true,
            })
            .collect();
        SearchList {
            name: "Find",
            hint: "Find",
            rows: 3,
        }
        .show(ui, Id::unique("find"), &mut s.text, &entries, |_| 0);
    }),
    ("dock", |ui, s| {
        let size = vec2(ui.available_width(), 100.0);
        ui.allocate_ui(size, |ui| s.dock.show(ui, &mut Panels));
    }),
];

fn page(add: Page) -> Harness<State> {
    Harness::new([420.0, 330.0], State::new(), move |ui, state| {
        ui.add(Button::new("Before"));
        add(ui, state);
        ui.add(Button::new("After"));
    })
}

fn focused(h: &Harness<State>) -> Option<String> {
    h.focused().map(|node| node.name)
}

/// Where Tab stops between the two buttons, the buttons included.
fn stops(add: Page) -> Vec<String> {
    let mut h = page(add);
    let mut names = Vec::new();
    while names.last().is_none_or(|name| name != "After") {
        h.key(Key::Tab);
        names.push(focused(&h).expect("Tab always finds something"));
        assert!(names.len() < 30, "{names:?}");
    }
    names
}

#[test]
fn tab_goes_on_from_the_clicked_control() {
    let mut wrong = Vec::new();
    for &(what, add) in PAGES {
        let stops = stops(add);
        assert!(stops.len() >= 3, "{what} takes the keyboard: {stops:?}");
        assert_eq!(stops[0], "Before");
        for at in 1..stops.len() - 1 {
            for (key, expected) in [
                ((Modifiers::NONE, Key::Tab), &stops[at + 1]),
                ((Modifiers::SHIFT, Key::Tab), &stops[at - 1]),
            ] {
                let mut keyboard = page(add);
                for _ in 0..=at {
                    keyboard.key(Key::Tab);
                }
                let rect = keyboard.focused().unwrap().rect;
                // In a fresh page, where nothing had the keyboard yet.
                let mut h = page(add);
                h.click_at(rect.center());
                // A menu or list that opened goes away again.
                let popup = h.nodes().iter().any(|node| node.expanded == Some(true));
                if popup && (what, stops[at].as_str()) != ("properties", "Object")
                    || stops[at] == "Picture"
                {
                    h.key(Key::Escape);
                }
                h.key_with(key.0, key.1);
                let now = focused(&h);
                // Some are not the same any more after the click.
                let forward = key.0 == Modifiers::NONE;
                let expected = match (what, stops[at].as_str(), forward) {
                    // Its rows are folded away.
                    ("properties", "Object", true) => "Name column width",
                    // Both buttons are gone, because nothing is set.
                    ("properties", "Clear Picture" | "Reset Picture", true) => "Shown",
                    ("properties", "Clear Picture" | "Reset Picture", false) => "Position Z",
                    // The click shows that panel.
                    ("dock", "two", true) => "Inside two",
                    _ => expected,
                };
                if now.as_deref() != Some(expected) {
                    wrong.push(format!(
                        "{what}: from {} with {key:?} to {now:?} instead of {expected}",
                        stops[at]
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn a_click_shows_no_ring_and_space_stays_with_the_application() {
    let mut h = page(PAGES[0].1);
    h.click(studio_ui::accesskit::Role::Button, "Press");
    assert_eq!(h.state.presses, 1);
    assert_eq!(focused(&h), None);
    h.key(Key::Space);
    assert_eq!(h.state.presses, 1, "Space plays, it does not press again");
}

#[test]
fn a_click_beside_the_controls_keeps_the_place() {
    let mut h = page(PAGES[3].1);
    h.key(Key::Tab);
    h.key(Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("Name"));
    h.click_at(studio_ui::pos2(300.0, 300.0));
    assert_eq!(focused(&h), None);
    h.key(Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("After"));
}

#[test]
fn a_place_behind_a_dialog_does_not_count() {
    let mut h = Harness::new([420.0, 330.0], State::new(), |ui, state| {
        ui.add(Button::new("Before"));
        if ui.add(Button::new("Ask")).clicked() {
            state.dialog = true;
        }
        ui.add(Button::new("After"));
        if state.dialog
            && Dialog::new("Sure?", &["Cancel", "Yes"])
                .show(ui.ctx(), |ui| {
                    ui.label("Really?");
                })
                .is_some()
        {
            state.dialog = false;
        }
    });
    h.click(studio_ui::accesskit::Role::Button, "Ask");
    h.settle();
    for _ in 0..4 {
        h.key(Key::Tab);
        let now = focused(&h);
        assert!(
            matches!(now.as_deref(), Some("Cancel" | "Yes")),
            "the keyboard went behind the dialog: {now:?}"
        );
    }
    // And back to where it was.
    h.key(Key::Escape);
    h.settle();
    assert!(!h.state.dialog);
    h.key(Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("After"));
}

#[test]
fn a_control_that_is_gone_gives_its_place_to_the_one_before() {
    let mut h = Harness::new([420.0, 330.0], State::new(), |ui, state| {
        for name in ["One", "Two", "Three", "Four"] {
            if state.presses > 0 && name == "Three" {
                continue;
            }
            // With an identity of its own, not that of its place in the row.
            let button = ui.push_id(name, |ui| ui.add(Button::new(name)));
            if button.inner.clicked() && name == "Three" {
                state.presses = 1;
            }
        }
    });
    h.click(studio_ui::accesskit::Role::Button, "Two");
    h.click(studio_ui::accesskit::Role::Button, "Three");
    h.key(Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("Four"));
}

#[test]
fn a_moved_panel_keeps_the_place_too() {
    let mut h = page(PAGES[15].1);
    h.click(studio_ui::accesskit::Role::Button, "Inside one");
    let part = |panel| (1.0, Layout::tabs([panel]));
    let layout = Layout::row([part("two"), part("one")]);
    h.state.dock.set_layout(layout);
    h.settle();
    h.key_with(Modifiers::SHIFT, Key::Tab);
    assert_eq!(focused(&h).as_deref(), Some("one"));
}

/// Two things in a list, and a field for the name of the chosen one behind it.
struct Names {
    names: [String; 2],
    chosen: usize,
    committed: Vec<(usize, String)>,
}

fn names() -> Harness<Names> {
    let state = Names {
        names: ["lamp".into(), "door".into()],
        chosen: 0,
        committed: Vec::new(),
    };
    Harness::new([420.0, 330.0], state, |ui, state| {
        for (at, name) in ["First", "Second"].into_iter().enumerate() {
            if ui.add(Button::new(name)).clicked() {
                state.chosen = at;
            }
        }
        PropertyGrid::new("Properties").show(ui, |rows| {
            let name = &mut state.names[state.chosen];
            if rows
                .whole_text("Name", std::slice::from_mut(name))
                .committed
            {
                state.committed.push((state.chosen, name.clone()));
            }
        });
    })
}

#[test]
fn typing_ends_before_a_click_elsewhere_counts() {
    use studio_ui::accesskit::Role;
    for slow in [false, true] {
        let mut h = names();
        h.click(Role::TextInput, "Name");
        h.key_with(Modifiers::CTRL, Key::A);
        h.type_text("torch");
        let second = h.find(Role::Button, "Second").rect.center();
        if slow {
            h.move_to(second);
            h.press();
            h.frame();
            assert_eq!(h.state.committed, [(0, "torch".to_owned())]);
            h.frame();
            h.release();
            h.settle();
        } else {
            // All of it within one frame, as when a frame takes long.
            h.click_at(second);
        }
        assert_eq!(h.state.chosen, 1, "the click is not lost");
        assert_eq!(h.state.names, ["torch", "door"]);
        assert_eq!(h.state.committed, [(0, "torch".to_owned())]);
    }
}

#[test]
fn a_press_in_the_field_goes_on_typing() {
    use studio_ui::accesskit::Role;
    let mut h = names();
    h.click(Role::TextInput, "Name");
    h.type_text("s");
    let field = h.find(Role::TextInput, "Name").rect;
    h.click_at(field.left_center() + vec2(8.0, 0.0));
    assert!(h.state.committed.is_empty());
    h.key(Key::Home);
    h.type_text("2 ");
    h.key(Key::Enter);
    assert_eq!(h.state.committed, [(0, "2 lamps".to_owned())]);
}

#[test]
fn a_drag_right_after_typing_begins_where_the_button_went_down() {
    use studio_ui::accesskit::Role;
    let state = (String::new(), 0.0_f64);
    let mut h = Harness::new([420.0, 330.0], state, |ui, (text, number)| {
        let _ = TextField::new("Name").width(150.0).show(ui, text);
        let _ = NumberField::new("Width", NumberSpec::default())
            .width(120.0)
            .show(ui, std::slice::from_mut(number));
    });
    h.click(Role::TextInput, "Name");
    h.type_text("a");
    let from = h.find(Role::SpinButton, "Width").rect.center();
    h.drag(from, from + vec2(200.0, 100.0));
    assert!(h.state.1 > 0.0);
    assert_eq!(h.state.0, "a");
}
