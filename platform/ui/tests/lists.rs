//! The tree and the table, driven only through input events.

use std::borrow::Cow;
use std::cmp::Ordering;

use studio_ui::accesskit::{Action, ActionData, Role, SortDirection};
use studio_ui::controls::button::Button;
use studio_ui::controls::table::{CellChange, Column, Table, TableSource, TableState};
use studio_ui::controls::tree::{Tree, TreeChange, TreeSource, TreeState};
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Pos2, pos2, vec2};

// --- tree --------------------------------------------------------------------

/// A small scene. Item 0 is the unseen root.
#[derive(Clone, PartialEq, Debug)]
struct Scene {
    names: Vec<String>,
    parents: Vec<usize>,
    children: Vec<Vec<usize>>,
    revision: u64,
}

impl Scene {
    fn new(items: &[(&str, usize)]) -> Self {
        let mut scene = Self {
            names: vec!["root".into()],
            parents: vec![usize::MAX],
            children: vec![Vec::new()],
            revision: 0,
        };
        for &(name, parent) in items {
            let key = scene.names.len();
            scene.names.push(name.into());
            scene.parents.push(parent);
            scene.children.push(Vec::new());
            scene.children[parent].push(key);
        }
        scene
    }

    fn detach(&mut self, key: usize) {
        let parent = self.parents[key];
        self.children[parent].retain(|&k| k != key);
        self.parents[key] = usize::MAX;
    }

    fn apply(&mut self, change: TreeChange<usize>) {
        match change {
            TreeChange::Rename { key, name } => self.names[key] = name,
            TreeChange::Delete { keys } => keys.into_iter().for_each(|key| self.detach(key)),
            TreeChange::Move {
                keys,
                parent,
                before,
            } => {
                let parent = parent.unwrap_or(0);
                for &key in &keys {
                    self.detach(key);
                    self.parents[key] = parent;
                }
                let list = &mut self.children[parent];
                let at = before.map_or(list.len(), |before| {
                    list.iter().position(|&k| k == before).expect("a sibling")
                });
                list.splice(at..at, keys);
            }
        }
        self.revision += 1;
    }

    /// `a(b c(d)) e`
    fn outline(&self) -> String {
        fn write(scene: &Scene, parent: usize) -> String {
            let list: Vec<String> = scene.children[parent]
                .iter()
                .map(|&key| {
                    let inside = write(scene, key);
                    if inside.is_empty() {
                        scene.names[key].clone()
                    } else {
                        format!("{}({inside})", scene.names[key])
                    }
                })
                .collect();
            list.join(" ")
        }
        write(self, 0)
    }
}

impl TreeSource for Scene {
    type Key = usize;

    fn revision(&self) -> u64 {
        self.revision
    }
    fn children(&self, parent: Option<usize>, out: &mut Vec<usize>) {
        out.extend(&self.children[parent.unwrap_or(0)]);
    }
    fn has_children(&self, key: usize) -> bool {
        !self.children[key].is_empty()
    }
    fn parent(&self, key: usize) -> Option<usize> {
        Some(self.parents[key]).filter(|&parent| parent != 0 && parent != usize::MAX)
    }
    fn contains(&self, key: usize) -> bool {
        self.parents.get(key).is_some_and(|&p| p != usize::MAX)
    }
    fn label(&self, key: usize) -> Cow<'_, str> {
        self.names[key].as_str().into()
    }
    fn accepts(&self, parent: Option<usize>, _: &[usize]) -> bool {
        // Lamps hold nothing.
        parent.is_none_or(|parent| !self.names[parent].starts_with("Lamp"))
    }
}

struct Outliner {
    scene: Scene,
    tree: TreeState<usize>,
    changes: usize,
    activated: Vec<usize>,
}

const TREE: (Role, &str) = (Role::Tree, "Outliner");

/// Car(Body(Door Hood) Wheels) Lamp1 Lamp2 Camera
fn outliner() -> Harness<Outliner> {
    let scene = Scene::new(&[
        ("Car", 0),
        ("Body", 1),
        ("Door", 2),
        ("Hood", 2),
        ("Wheels", 1),
        ("Lamp1", 0),
        ("Lamp2", 0),
        ("Camera", 0),
    ]);
    let state = Outliner {
        scene,
        tree: TreeState::default(),
        changes: 0,
        activated: Vec::new(),
    };
    Harness::new([300.0, 300.0], state, |ui, state| {
        ui.add(Button::new("Before"));
        let out = Tree::new("Outliner")
            .height(220.0)
            .show(ui, &mut state.tree, &state.scene);
        assert_eq!(out.edit.committed, out.change.is_some());
        if let Some(change) = out.change {
            state.scene.apply(change);
            state.changes += 1;
        }
        state.activated.extend(out.activated);
        ui.add(Button::new("After"));
    })
}

impl Outliner {
    fn selected(&self) -> Vec<&str> {
        self.tree
            .selected()
            .map(|key| self.scene.names[key].as_str())
            .collect()
    }
}

/// The names of the rows a screen reader sees.
fn rows<S>(h: &Harness<S>) -> Vec<String> {
    h.nodes()
        .iter()
        .filter(|node| node.role == Role::TreeItem)
        .map(|node| node.name.clone())
        .collect()
}

fn row(h: &Harness<Outliner>, name: &str) -> Pos2 {
    h.find(Role::TreeItem, name).rect.center()
}

/// Opens everything and puts the keyboard on the tree.
fn open_outliner() -> Harness<Outliner> {
    let mut h = outliner();
    h.click(Role::TreeItem, "Car");
    h.key(Key::ArrowRight);
    h.key(Key::ArrowRight);
    h.key(Key::ArrowRight);
    h.key(Key::Home);
    assert_eq!(
        rows(&h),
        [
            "Car", "Body", "Door", "Hood", "Wheels", "Lamp1", "Lamp2", "Camera"
        ]
    );
    h
}

#[test]
fn the_keyboard_alone_reaches_and_opens_every_row() {
    let mut h = outliner();
    h.key(Key::Tab);
    h.key(Key::Tab);
    assert!(h.find(TREE.0, TREE.1).focused);
    assert_eq!(rows(&h), ["Car", "Lamp1", "Lamp2", "Camera"]);
    h.key(Key::ArrowDown);
    assert_eq!(h.state.selected(), ["Car"]);
    h.key(Key::ArrowRight);
    assert_eq!(rows(&h).len(), 6);
    h.key(Key::ArrowRight);
    assert_eq!(h.state.selected(), ["Body"], "Right goes inside");
    h.key(Key::End);
    assert_eq!(h.state.selected(), ["Camera"]);
    h.key(Key::Enter);
    assert_eq!(h.state.activated, [8]);
    h.key(Key::Home);
    h.key(Key::ArrowDown);
    h.key(Key::ArrowLeft);
    assert_eq!(h.state.selected(), ["Car"], "Left goes to the parent");
    h.key(Key::ArrowLeft);
    assert_eq!(rows(&h).len(), 4);
    h.key(Key::Tab);
    assert!(h.find(Role::Button, "After").focused, "Tab leaves the tree");
}

#[test]
fn screen_readers_get_levels_places_and_state() {
    let h = open_outliner();
    let car = h.find(Role::TreeItem, "Car");
    assert_eq!((car.level, car.position), (Some(0), Some((0, 4))));
    assert_eq!((car.expanded, car.selected), (Some(true), Some(true)));
    let hood = h.find(Role::TreeItem, "Hood");
    assert_eq!((hood.level, hood.position), (Some(2), Some((1, 2))));
    assert_eq!((hood.expanded, hood.selected), (None, Some(false)));
    let tree = h.find(TREE.0, TREE.1);
    assert_eq!(tree.raw.active_descendant(), Some(car.id));
    assert!(tree.raw.children().iter().any(|_| true));
    assert!(tree.raw.is_multiselectable());
    assert!(hood.rect.height() == 22.0 && tree.rect.contains_rect(hood.rect));
}

#[test]
fn a_screen_reader_can_select_open_and_close() {
    let mut h = outliner();
    let car = h.find(Role::TreeItem, "Car");
    h.accessibility_action(&car, Action::Expand, None);
    assert_eq!(rows(&h).len(), 6);
    let body = h.find(Role::TreeItem, "Body");
    h.accessibility_action(&body, Action::Click, None);
    assert_eq!(h.state.selected(), ["Body"]);
    h.accessibility_action(&car, Action::Collapse, None);
    assert_eq!(rows(&h).len(), 4);
    assert_eq!(h.state.selected(), ["Car"], "nothing unseen is selected");
}

#[test]
fn several_rows_are_selected_with_shift_and_control() {
    let mut h = open_outliner();
    h.click(Role::TreeItem, "Door");
    h.hold(Modifiers::SHIFT);
    h.click(Role::TreeItem, "Lamp1");
    assert_eq!(h.state.selected(), ["Door", "Hood", "Wheels", "Lamp1"]);
    h.hold(Modifiers::COMMAND);
    h.click(Role::TreeItem, "Hood");
    h.click(Role::TreeItem, "Camera");
    assert_eq!(h.state.selected(), ["Door", "Wheels", "Lamp1", "Camera"]);
    h.hold(Modifiers::NONE);
    // The same with the keyboard.
    h.key(Key::Home);
    h.key_with(Modifiers::SHIFT, Key::ArrowDown);
    h.key_with(Modifiers::SHIFT, Key::ArrowDown);
    assert_eq!(h.state.selected(), ["Car", "Body", "Door"]);
    h.key_with(Modifiers::SHIFT, Key::ArrowUp);
    assert_eq!(h.state.selected(), ["Car", "Body"]);
    h.key_with(Modifiers::COMMAND, Key::End);
    assert_eq!(h.state.selected(), ["Car", "Body"]);
    h.key_with(Modifiers::COMMAND, Key::Space);
    assert_eq!(h.state.selected(), ["Car", "Body", "Camera"]);
    h.key_with(Modifiers::COMMAND, Key::A);
    assert_eq!(h.state.selected().len(), 8);
    // A click on one of them, without a drag, leaves only that one.
    h.frame_after(1.0);
    h.click(Role::TreeItem, "Hood");
    assert_eq!(h.state.selected(), ["Hood"]);
}

#[test]
fn renaming_happens_in_place() {
    let mut h = open_outliner();
    h.click(Role::TreeItem, "Hood");
    h.key(Key::F2);
    assert!(h.find(Role::TextInput, "Name").focused);
    h.type_text("Bonnet");
    h.key(Key::Enter);
    assert_eq!(
        h.state.scene.outline(),
        "Car(Body(Door Bonnet) Wheels) Lamp1 Lamp2 Camera"
    );
    assert_eq!(h.state.changes, 1);
    assert!(h.find(TREE.0, TREE.1).focused, "the keyboard is back");
    // The arrows work on.
    h.key(Key::ArrowDown);
    assert_eq!(h.state.selected(), ["Wheels"]);

    h.key(Key::F2);
    h.type_text("x");
    h.key(Key::Escape);
    assert_eq!(h.state.changes, 1, "Escape changes nothing");
    h.key(Key::F2);
    h.key_with(Modifiers::COMMAND, Key::A);
    h.key(Key::Backspace);
    h.key(Key::Enter);
    assert_eq!(h.state.changes, 1, "nothing can be nameless");

    let camera = row(&h, "Camera");
    h.double_click_at(camera);
    h.type_text("Main");
    h.click(Role::Button, "After");
    assert_eq!(h.state.changes, 2, "leaving the field keeps the name");
    assert!(h.state.scene.outline().ends_with("Main"));
}

#[test]
fn dragging_reorders() {
    let mut h = open_outliner();
    let camera = row(&h, "Camera");
    let lamp = h.find(Role::TreeItem, "Lamp1").rect;
    // Near the top edge of Lamp1.
    h.drag(camera, lamp.left_top() + vec2(8.0, 3.0));
    assert_eq!(
        h.state.scene.outline(),
        "Car(Body(Door Hood) Wheels) Camera Lamp1 Lamp2"
    );
    assert_eq!(h.state.changes, 1);
    assert_eq!(h.state.selected(), ["Camera"]);
    // Below the last row.
    let camera = row(&h, "Camera");
    h.drag(camera, camera + vec2(0.0, 90.0));
    assert_eq!(
        h.state.scene.outline(),
        "Car(Body(Door Hood) Wheels) Lamp1 Lamp2 Camera"
    );
}

#[test]
fn dragging_into_an_item_nests() {
    let mut h = open_outliner();
    h.click(Role::TreeItem, "Lamp1");
    h.hold(Modifiers::SHIFT);
    h.click(Role::TreeItem, "Lamp2");
    h.hold(Modifiers::NONE);
    let (from, to) = (row(&h, "Lamp2"), row(&h, "Wheels"));
    h.drag(from, to);
    assert_eq!(
        h.state.scene.outline(),
        "Car(Body(Door Hood) Wheels(Lamp1 Lamp2)) Camera"
    );
    assert_eq!(h.state.changes, 1, "both lamps in one step");
    assert_eq!(rows(&h).len(), 8, "the new parent is open");
}

#[test]
fn an_item_never_goes_into_itself_or_where_it_may_not() {
    let mut h = open_outliner();
    let before = h.state.scene.outline();
    let (from, to) = (row(&h, "Car"), row(&h, "Hood"));
    h.drag(from, to);
    assert_eq!(h.state.scene.outline(), before);
    // The middle of a lamp is no place either; the nearer edge counts.
    let from = row(&h, "Camera");
    let lamp = h.find(Role::TreeItem, "Lamp1").rect;
    h.drag(from, lamp.center() + vec2(-100.0, 2.0));
    assert_eq!(
        h.state.scene.outline(),
        "Car(Body(Door Hood) Wheels) Lamp1 Camera Lamp2"
    );
}

#[test]
fn the_level_under_the_pointer_decides_where_a_branch_ends() {
    // Below the last wheel, far left is behind Car, further right inside it.
    for (x, outline) in [
        (6.0, "Car(Body(Door Hood) Wheels) Camera Lamp1 Lamp2"),
        (40.0, "Car(Body(Door Hood) Wheels Camera) Lamp1 Lamp2"),
    ] {
        let mut h = open_outliner();
        let camera = row(&h, "Camera");
        let wheels = h.find(Role::TreeItem, "Wheels").rect;
        h.drag(camera, wheels.left_bottom() + vec2(x, -2.0));
        assert_eq!(h.state.scene.outline(), outline);
    }
}

#[test]
fn escape_gives_up_a_drag_and_resting_opens_a_closed_item() {
    let mut h = outliner();
    let (camera, car) = (row(&h, "Camera"), row(&h, "Car"));
    h.drag_hold(camera, car);
    assert_eq!(rows(&h).len(), 4);
    for _ in 0..50 {
        h.frame();
    }
    assert_eq!(rows(&h).len(), 6, "Car opened");
    let before = h.state.scene.outline();
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(h.state.scene.outline(), before);
    assert_eq!(h.state.changes, 0);
}

#[test]
fn alt_and_the_arrows_move_items() {
    let mut h = open_outliner();
    h.click(Role::TreeItem, "Lamp2");
    h.key_with(Modifiers::ALT, Key::ArrowUp);
    assert_eq!(
        h.state.scene.outline(),
        "Car(Body(Door Hood) Wheels) Lamp2 Lamp1 Camera"
    );
    h.key_with(Modifiers::ALT, Key::ArrowRight);
    assert_eq!(
        h.state.scene.outline(),
        "Car(Body(Door Hood) Wheels Lamp2) Lamp1 Camera"
    );
    h.key_with(Modifiers::ALT, Key::ArrowUp);
    h.key_with(Modifiers::ALT, Key::ArrowUp);
    assert_eq!(
        h.state.scene.outline(),
        "Car(Lamp2 Body(Door Hood) Wheels) Lamp1 Camera"
    );
    h.key_with(Modifiers::ALT, Key::ArrowUp);
    assert_eq!(h.state.changes, 4, "it is the first already");
    h.key_with(Modifiers::ALT, Key::ArrowLeft);
    h.key_with(Modifiers::ALT, Key::ArrowDown);
    assert_eq!(
        h.state.scene.outline(),
        "Car(Body(Door Hood) Wheels) Lamp1 Lamp2 Camera"
    );
    assert_eq!(h.state.selected(), ["Lamp2"]);
}

#[test]
fn delete_removes_the_topmost_and_goes_on_from_there() {
    let mut h = open_outliner();
    h.click(Role::TreeItem, "Body");
    h.hold(Modifiers::SHIFT);
    h.click(Role::TreeItem, "Door");
    h.hold(Modifiers::NONE);
    h.key(Key::Delete);
    assert_eq!(h.state.scene.outline(), "Car(Wheels) Lamp1 Lamp2 Camera");
    assert_eq!(h.state.changes, 1);
    assert_eq!(h.state.selected(), ["Wheels"]);
    h.key(Key::ArrowDown);
    assert_eq!(h.state.selected(), ["Lamp1"]);
}

#[test]
fn typing_letters_goes_to_a_row() {
    let mut h = open_outliner();
    h.type_text("lamp2");
    assert_eq!(h.state.selected(), ["Lamp2"]);
    h.frame_after(2.0);
    h.type_text("c");
    assert_eq!(h.state.selected(), ["Camera"]);
    h.type_text("c");
    assert_eq!(h.state.selected(), ["Car"], "the same letter goes on");
}

// --- table -------------------------------------------------------------------

struct Clips {
    names: Vec<String>,
    frames: Vec<u32>,
    revision: u64,
}

impl TableSource for Clips {
    fn revision(&self) -> u64 {
        self.revision
    }
    fn row_count(&self) -> usize {
        self.names.len()
    }
    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        match column {
            0 => self.names[row].as_str().into(),
            1 => self.frames[row].to_string().into(),
            _ => "ready".into(),
        }
    }
    fn compare(&self, a: usize, b: usize, column: usize) -> Ordering {
        match column {
            1 => self.frames[a].cmp(&self.frames[b]),
            0 => self.names[a].cmp(&self.names[b]),
            _ => Ordering::Equal,
        }
    }
}

struct Browser {
    clips: Clips,
    table: TableState,
    activated: Vec<usize>,
}

fn browser(rows: usize) -> Harness<Browser> {
    let state = Browser {
        clips: Clips {
            names: (0..rows).map(|row| format!("clip_{row:07}")).collect(),
            frames: (0..rows).map(|row| (row * 7919 % 1000) as u32).collect(),
            revision: 0,
        },
        table: TableState::default(),
        activated: Vec::new(),
    };
    Harness::new([420.0, 300.0], state, |ui, state| {
        ui.add(Button::new("Before"));
        let columns = [
            Column::new("Name", 160.0),
            Column::number("Frames", 80.0),
            Column::new("State", 90.0),
        ];
        let out =
            Table::new("Clips", &columns)
                .height(240.0)
                .show(ui, &mut state.table, &state.clips);
        state.activated.extend(out.activated);
        ui.add(Button::new("After"));
    })
}

/// The first column of the rows that show.
fn shown(h: &Harness<Browser>) -> Vec<String> {
    h.nodes()
        .iter()
        .filter(|node| node.role == Role::Row && node.name.starts_with("clip"))
        .map(|node| node.name.clone())
        .collect()
}

fn selected(h: &Harness<Browser>) -> Vec<usize> {
    h.state.table.selection.iter().collect()
}

#[test]
fn a_click_on_a_header_sorts_up_down_and_not_at_all() {
    let mut h = browser(30);
    assert_eq!(shown(&h)[0], "clip_0000000");
    h.click(Role::ColumnHeader, "Frames");
    let frames = |h: &Harness<Browser>| -> Vec<u32> {
        shown(h)
            .iter()
            .map(|name| h.state.clips.frames[name[5..].parse::<usize>().unwrap()])
            .collect()
    };
    assert!(frames(&h).is_sorted() && frames(&h).len() > 5);
    let header = h.find(Role::ColumnHeader, "Frames");
    assert_eq!(header.raw.sort_direction(), Some(SortDirection::Ascending));
    h.click(Role::ColumnHeader, "Frames");
    assert!(frames(&h).iter().rev().is_sorted());
    h.click(Role::ColumnHeader, "Frames");
    assert_eq!(shown(&h)[0], "clip_0000000");
}

#[test]
fn sorting_keeps_the_same_things_selected() {
    let mut h = browser(1000);
    h.click(Role::Row, "clip_0000003");
    h.click(Role::ColumnHeader, "Frames");
    assert_eq!(selected(&h), [3]);
    h.state.clips.frames[3] = 5000;
    h.state.clips.revision += 1;
    h.click(Role::Button, "Before");
    // From the button to the table.
    h.key(Key::Tab);
    h.key(Key::ArrowUp);
    // Clip 3 is last now, so this is the one before it.
    assert_eq!(h.state.table.position(3), Some(999));
    assert_eq!(h.state.table.position(selected(&h)[0]), Some(998));
}

#[test]
fn rows_are_selected_and_opened_with_the_keyboard() {
    let mut h = browser(1000);
    h.key(Key::Tab);
    h.key(Key::Tab);
    assert!(h.find(Role::Grid, "Clips").focused);
    h.key(Key::ArrowDown);
    h.key(Key::ArrowDown);
    assert_eq!(selected(&h), [1]);
    h.key_with(Modifiers::SHIFT, Key::ArrowDown);
    assert_eq!(selected(&h), [1, 2]);
    h.key(Key::End);
    assert_eq!(selected(&h), [999]);
    let last = h.find(Role::Row, "clip_0000999");
    let table = h.find(Role::Grid, "Clips");
    assert!(table.rect.contains_rect(last.rect), "it came into view");
    assert_eq!(table.raw.active_descendant(), Some(last.id));
    assert_eq!(table.raw.row_count(), Some(1001));
    assert_eq!(last.raw.row_index(), Some(1000));
    h.key(Key::Enter);
    assert_eq!(h.state.activated, [999]);
    h.key_with(Modifiers::COMMAND, Key::A);
    assert_eq!(h.state.table.selection.len(), 1000);
    h.type_text("clip_00005");
    assert_eq!(selected(&h), [500]);
    let first = h.find(Role::Row, "clip_0000500").rect.center();
    h.double_click_at(first);
    assert_eq!(h.state.activated, [999, 500]);
}

#[test]
fn columns_change_their_width() {
    let mut h = browser(20);
    let header = h.find(Role::ColumnHeader, "Name").rect;
    let edge = header.right_center();
    h.drag(edge, edge + vec2(50.0, 0.0));
    assert_eq!(h.find(Role::ColumnHeader, "Name").rect.width(), 210.0);
    assert_eq!(h.find(Role::ColumnHeader, "Frames").rect.width(), 80.0);
    assert_eq!(h.state.table.sort, None, "resizing does not sort");
    // Never so narrow that it is lost.
    let edge = h.find(Role::ColumnHeader, "Name").rect.right_center();
    h.drag(edge, edge - vec2(400.0, 0.0));
    assert_eq!(h.find(Role::ColumnHeader, "Name").rect.width(), 24.0);
    // A double click makes the longest text fit.
    let edge = h.find(Role::ColumnHeader, "Name").rect.right_center();
    h.double_click_at(edge);
    let fitted = h.find(Role::ColumnHeader, "Name").rect.width();
    assert!((70.0..120.0).contains(&fitted), "{fitted}");
    // And with the keyboard.
    h.click(Role::Button, "Before");
    // From the button to the table, then its two columns.
    for _ in 0..3 {
        h.key(Key::Tab);
    }
    let focused = h.focused().expect("a header");
    assert_eq!(
        (focused.role, focused.name.as_str()),
        (Role::ColumnHeader, "Frames")
    );
    h.key_with(Modifiers::ALT, Key::ArrowRight);
    assert_eq!(h.find(Role::ColumnHeader, "Frames").rect.width(), 88.0);
}

#[test]
fn wide_tables_scroll_sideways() {
    let mut h = browser(20);
    h.state.table.widths = vec![500.0, 200.0, 200.0];
    h.settle();
    assert!(h.try_find(Role::ScrollBar, "").is_some());
    let before = h.find(Role::ColumnHeader, "State").rect.left();
    h.click(Role::Row, "clip_0000001");
    for _ in 0..8 {
        h.key(Key::ArrowRight);
    }
    let after = h.find(Role::ColumnHeader, "State").rect.left();
    assert_eq!(before - after, 320.0);
    let cell = h
        .nodes()
        .iter()
        .find(|node| node.role == Role::GridCell && node.name == "ready")
        .cloned()
        .expect("the last column shows");
    assert_eq!(cell.rect.left(), after, "cells stay below their header");
}

#[test]
fn a_million_rows_scroll_to_the_end_and_line_up() {
    let mut h = browser(1_000_000);
    let row = h.find(Role::Row, "clip_0000002").rect.center();
    h.move_to(row);
    h.click_at(row);
    h.key(Key::End);
    let shown = shown(&h);
    assert_eq!(shown.last().map(String::as_str), Some("clip_0999999"));
    assert!(shown.len() < 15, "only what shows is made: {}", shown.len());
    let tops: Vec<f32> = h
        .nodes()
        .iter()
        .filter(|node| node.role == Role::Row && node.name.starts_with("clip"))
        .map(|node| node.rect.top())
        .collect();
    for pair in tops.windows(2) {
        assert_eq!(pair[1] - pair[0], 22.0, "even that far down");
    }
    h.wheel(vec2(0.0, 1.0));
    assert_ne!(
        self::shown(&h).last().map(String::as_str),
        Some("clip_0999999")
    );
}

// --- changing cells, moving columns, selecting with a rectangle --------------

/// Times that can be typed in, names that can not be empty, and a state that
/// is only shown.
struct Editable {
    clips: Clips,
    table: TableState,
    changes: Vec<CellChange>,
    dragged: Vec<Vec<usize>>,
    layouts: usize,
}

struct EditableClips<'a>(&'a Clips);

impl TableSource for EditableClips<'_> {
    fn revision(&self) -> u64 {
        self.0.revision
    }
    fn row_count(&self) -> usize {
        self.0.row_count()
    }
    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        match column {
            1 => format!("{} f", self.0.frames[row]).into(),
            _ => self.0.cell(row, column),
        }
    }
    fn compare(&self, a: usize, b: usize, column: usize) -> Ordering {
        self.0.compare(a, b, column)
    }
    fn can_edit(&self, _: usize, column: usize) -> bool {
        column < 2
    }
    fn edit_text(&self, row: usize, column: usize) -> String {
        self.0.cell(row, column).into_owned()
    }
    fn check(&self, _: usize, column: usize, text: &str) -> Result<(), String> {
        match column {
            1 if text.parse::<u32>().is_err() => Err("Type a whole number".into()),
            _ => Ok(()),
        }
    }
}

fn editable(rows: usize) -> Harness<Editable> {
    let state = Editable {
        clips: Clips {
            names: (0..rows).map(|row| format!("clip_{row:03}")).collect(),
            frames: (0..rows).map(|row| row as u32 * 10).collect(),
            revision: 0,
        },
        table: TableState::default(),
        changes: Vec::new(),
        dragged: Vec::new(),
        layouts: 0,
    };
    Harness::new([420.0, 300.0], state, |ui, state| {
        ui.add(Button::new("Before"));
        let columns = [
            Column::new("Name", 160.0),
            Column::number("Frames", 80.0),
            Column::new("State", 90.0),
        ];
        let out = Table::new("Clips", &columns)
            .height(240.0)
            .editable()
            .drag_rows()
            .show(ui, &mut state.table, &EditableClips(&state.clips));
        assert_eq!(out.edit.committed, out.change.is_some());
        assert_eq!(out.edit.began, out.change.is_some(), "one step");
        if let Some(change) = out.change {
            match change.column {
                0 => state.clips.names[change.row].clone_from(&change.text),
                1 => state.clips.frames[change.row] = change.text.parse().expect("checked"),
                column => panic!("column {column} can not be changed"),
            }
            state.clips.revision += 1;
            state.changes.push(change);
        }
        state.dragged.extend(out.drag_started);
        state.layouts += usize::from(out.layout_changed);
        ui.add(Button::new("After"));
    })
}

fn cell(h: &Harness<Editable>, name: &str) -> studio_ui::harness::Node {
    h.find(Role::GridCell, name)
}

fn change(row: usize, column: usize, text: &str) -> CellChange {
    CellChange {
        row,
        column,
        text: text.into(),
    }
}

#[test]
fn a_screen_reader_changes_cells() {
    let mut h = editable(30);
    let give = |h: &mut Harness<Editable>, name: &str, text: &str| {
        let node = cell(h, name);
        let text = ActionData::Value(text.into());
        h.accessibility_action(&node, Action::SetValue, Some(text));
    };
    give(&mut h, "20 f", "77");
    give(&mut h, "clip_003", "door");
    assert_eq!(h.state.changes, [change(2, 1, "77"), change(3, 0, "door")]);
    // The same text is no change, and a cell that is only shown stays.
    give(&mut h, "door", "door");
    let state = h.state.clips.cell(4, 2).into_owned();
    let shown = h.find_all(Role::GridCell, &state)[0].clone();
    let text = ActionData::Value("other".into());
    h.accessibility_action(&shown, Action::SetValue, Some(text));
    assert_eq!(h.state.changes.len(), 2);
    // A text that cannot be is there to be put right, with the reason.
    give(&mut h, "40 f", "many");
    let field = h.find(Role::TextInput, "Frames");
    assert_eq!(field.value.as_deref(), Some("many"));
    assert_eq!(field.description.as_deref(), Some("Type a whole number"));
    assert!(field.focused);
    h.type_text("12");
    h.key(Key::Enter);
    assert_eq!(h.state.changes.last(), Some(&change(4, 1, "12")));
}

#[test]
fn a_cell_is_changed_by_double_click_in_one_step() {
    let mut h = editable(30);
    let at = cell(&h, "20 f").rect.center();
    h.double_click_at(at);
    let field = h.find(Role::TextInput, "Frames");
    assert!(field.focused, "{}", h.tree_text());
    assert_eq!(field.value.as_deref(), Some("20"), "without the unit");
    h.type_text("77");
    assert_eq!(h.state.changes, [], "nothing while typing");
    h.key(Key::Enter);
    assert_eq!(h.state.changes, [change(2, 1, "77")]);
    assert!(h.try_find(Role::GridCell, "77 f").is_some());
    assert!(h.find(Role::Grid, "Clips").focused, "the arrows work again");

    // Escape keeps the old text, and so does leaving it as it was.
    for key in [Key::Escape, Key::Enter] {
        let at = cell(&h, "77 f").rect.center();
        h.double_click_at(at);
        if key == Key::Escape {
            h.type_text("5");
        }
        h.key(key);
        assert_eq!(h.state.changes.len(), 1, "{key:?}");
    }
    // A cell that only shows something opens the row instead.
    let ready = h.find_all(Role::GridCell, "ready")[1].rect.center();
    h.double_click_at(ready);
    assert!(h.try_find(Role::TextInput, "State").is_none());
}

#[test]
fn cells_are_changed_with_the_keyboard_alone() {
    let mut h = editable(30);
    h.key(Key::Tab);
    h.key(Key::Tab);
    h.key(Key::ArrowDown);
    h.key(Key::ArrowRight);
    let table = h.find(Role::Grid, "Clips");
    assert_eq!(
        table.raw.active_descendant(),
        Some(cell(&h, "0 f").id),
        "a screen reader hears the cell"
    );
    h.key(Key::F2);
    h.type_text("5");
    // On to the next cell that can change: over the state, to the next row.
    h.key(Key::Tab);
    assert_eq!(h.state.changes, [change(0, 1, "5")]);
    assert!(h.find(Role::TextInput, "Name").focused);
    h.type_text("walk");
    h.key(Key::Tab);
    h.key_with(Modifiers::SHIFT, Key::Tab);
    assert!(h.find(Role::TextInput, "Name").focused, "and back again");
    h.key(Key::Escape);
    assert!(h.find(Role::Grid, "Clips").focused);
    assert_eq!(h.state.changes[1..], [change(1, 0, "walk")]);
    h.key(Key::ArrowDown);
    assert_eq!(h.state.table.cursor(), Some(2));
}

#[test]
fn a_wrong_text_is_not_taken() {
    let mut h = editable(30);
    let at = cell(&h, "20 f").rect.center();
    h.double_click_at(at);
    h.type_text("many");
    h.key(Key::Enter);
    let field = h.find(Role::TextInput, "Frames");
    assert!(field.focused, "it stays open");
    assert_eq!(field.description.as_deref(), Some("Type a whole number"));
    assert_eq!(h.state.changes, []);
    h.type_text("");
    for _ in 0..4 {
        h.key(Key::Backspace);
    }
    h.type_text("8");
    h.key(Key::Enter);
    assert_eq!(h.state.changes, [change(2, 1, "8")]);
}

#[test]
fn a_changed_cell_of_the_sorted_column_keeps_the_row_in_sight() {
    let mut h = editable(30);
    h.click(Role::ColumnHeader, "Frames");
    let at = cell(&h, "20 f").rect.center();
    h.double_click_at(at);
    h.type_text("999");
    h.key(Key::Enter);
    assert_eq!(h.state.table.position(2), Some(29), "sorted again");
    assert_eq!(h.state.table.cursor(), Some(2));
}

fn headers(h: &Harness<Editable>) -> Vec<String> {
    let mut all: Vec<_> = h
        .nodes()
        .iter()
        .filter(|node| node.role == Role::ColumnHeader)
        .collect();
    all.sort_by(|a, b| a.rect.left().total_cmp(&b.rect.left()));
    let places: Vec<_> = all.iter().map(|node| node.raw.column_index()).collect();
    assert_eq!(places, [Some(0), Some(1), Some(2)]);
    all.iter().map(|node| node.name.clone()).collect()
}

#[test]
fn a_header_is_dragged_to_a_new_place() {
    let mut h = editable(30);
    let name = h.find(Role::ColumnHeader, "Name").rect;
    let state = h.find(Role::ColumnHeader, "State").rect;
    h.drag_hold(name.center(), state.center() + vec2(20.0, 0.0));
    assert_eq!(
        headers(&h),
        ["Name", "Frames", "State"],
        "not before the end"
    );
    assert_eq!(h.state.layouts, 0);
    h.release();
    h.settle();
    assert_eq!(headers(&h), ["Frames", "State", "Name"]);
    assert_eq!(h.state.layouts, 1);
    assert_eq!(h.state.table.columns, [1, 2, 0], "this is what gets saved");
    assert_eq!(h.state.table.sort, None, "a drag does not sort");
    // The cells and their widths went along.
    let header = h.find(Role::ColumnHeader, "Name").rect;
    let first = cell(&h, "clip_000").rect;
    assert_eq!(header.x_range(), first.x_range());
    assert_eq!(header.width(), 160.0);

    // Escape gives up.
    let from = h.find(Role::ColumnHeader, "Name").rect.center();
    h.drag_hold(from, name.left_center());
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(headers(&h), ["Frames", "State", "Name"]);

    // The keyboard does it too, and stays on the column.
    h.click(Role::ColumnHeader, "Name");
    h.key_with(Modifiers::SHIFT, Key::Tab);
    h.key(Key::Tab);
    assert!(h.find(Role::ColumnHeader, "Name").focused);
    let shift = Modifiers::ALT | Modifiers::SHIFT;
    h.key_with(shift, Key::ArrowLeft);
    assert_eq!(headers(&h), ["Frames", "Name", "State"]);
    h.key_with(shift, Key::ArrowLeft);
    h.key_with(shift, Key::ArrowLeft);
    assert_eq!(headers(&h), ["Name", "Frames", "State"]);
    h.key_with(shift, Key::ArrowRight);
    assert_eq!(headers(&h), ["Frames", "Name", "State"]);
    assert!(h.find(Role::ColumnHeader, "Name").focused);
}

fn chosen(h: &Harness<Editable>) -> Vec<usize> {
    h.state.table.selection.iter().collect()
}

#[test]
fn a_rectangle_selects_rows_and_scrolls_on() {
    let mut h = editable(100);
    // From the last column, where nothing is taken hold of.
    let ready: Vec<_> = h.find_all(Role::GridCell, "ready");
    let (from, to) = (ready[1].rect.center(), ready[4].rect.center());
    h.drag_hold(from, to);
    assert_eq!(chosen(&h), [1, 2, 3, 4], "it shows at once");
    h.move_to(ready[3].rect.center());
    assert_eq!(chosen(&h), [1, 2, 3], "and shrinks again");
    h.release();
    h.settle();
    assert_eq!(chosen(&h), [1, 2, 3]);
    assert!(h.state.dragged.is_empty());

    // With Ctrl it adds.
    h.hold(Modifiers::COMMAND);
    h.drag(ready[6].rect.center(), ready[5].rect.center());
    h.hold(Modifiers::NONE);
    assert_eq!(chosen(&h), [1, 2, 3, 5, 6]);

    // Escape brings the selection from before back.
    h.drag_hold(ready[4].rect.center(), ready[7].rect.center());
    assert_eq!(chosen(&h), [4, 5, 6, 7]);
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(chosen(&h), [1, 2, 3, 5, 6]);

    // Below the edge the list scrolls and the rectangle grows.
    let table = h.find(Role::Grid, "Clips").rect;
    let below = pos2(from.x, table.bottom() + 20.0);
    h.drag_hold(ready[4].rect.center() + vec2(0.0, 0.0), below);
    for _ in 0..120 {
        h.frame();
    }
    let grown = chosen(&h);
    assert!(grown.len() > 30, "{} rows", grown.len());
    assert_eq!(grown, (4..4 + grown.len()).collect::<Vec<_>>());
    h.release();
    h.settle();
    assert_eq!(chosen(&h), grown);
    h.key(Key::Home);
    assert_eq!(chosen(&h), [0], "and the keyboard still works");
}

#[test]
fn a_rectangle_in_the_tree_starts_below_the_rows() {
    let mut h = open_outliner();
    let camera = h.find(Role::TreeItem, "Camera").rect;
    let empty = camera.center_bottom() + vec2(0.0, 12.0);
    let wheels = row(&h, "Wheels");
    h.drag(empty, wheels);
    assert_eq!(h.state.selected(), ["Wheels", "Lamp1", "Lamp2", "Camera"]);
    assert_eq!(h.state.changes, 0, "nothing moved");
    h.hold(Modifiers::COMMAND);
    h.click(Role::TreeItem, "Camera");
    h.click(Role::TreeItem, "Car");
    let lamp = row(&h, "Lamp2");
    h.drag(empty, lamp);
    h.hold(Modifiers::NONE);
    assert_eq!(
        h.state.selected(),
        ["Car", "Wheels", "Lamp1", "Lamp2", "Camera"]
    );
}

#[test]
fn a_long_table_shows_the_old_order_until_the_new_one_is_ready() {
    let mut h = browser(300_000);
    h.click(Role::Row, "clip_0000003");
    let header = h.find(Role::ColumnHeader, "Name").rect.center();
    h.move_to(header);
    h.press();
    h.release();
    h.move_to(header);
    h.press();
    h.release();
    let mut frames = 0;
    while h.state.table.is_sorting() {
        let first = &shown(&h)[0];
        assert!(["clip_0000000", "clip_0299999"].contains(&first.as_str()));
        h.frame();
        frames += 1;
        assert!(frames < 5_000, "it ends");
    }
    h.settle();
    assert_eq!(shown(&h)[0], "clip_0299999", "from the end now");
    assert_eq!(selected(&h), [3]);
    assert_eq!(h.state.table.position(3), Some(299_996));
    // A name far away is found, even if it takes several frames.
    h.click(Role::Row, "clip_0299999");
    h.type_text("clip_0000007");
    // Each frame looks for a few milliseconds, so how many it takes depends on the computer.
    let mut frames = 0;
    while selected(&h) != [7] {
        h.frame();
        frames += 1;
        assert!(frames < 5_000, "{:?} is still selected", selected(&h));
    }
}
