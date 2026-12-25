//! Dragging things from lists onto other controls, driven only through input
//! events.

use std::borrow::Cow;

use studio_ui::accesskit::Role;
use studio_ui::controls::button::Button;
use studio_ui::controls::drag;
use studio_ui::controls::property::{AssetDrag, AssetSpec, PropertyGrid};
use studio_ui::controls::table::{Column, Table, TableSource, TableState};
use studio_ui::controls::tree::{Tree, TreeSource, TreeState};
use studio_ui::harness::Harness;
use studio_ui::{CursorIcon, Icon, Key, Modifiers, Pos2, Sense, vec2};

/// What the application drags around.
#[derive(Clone, Debug, PartialEq)]
struct Asset(usize);

struct Assets;

impl TableSource for Assets {
    fn revision(&self) -> u64 {
        0
    }
    fn row_count(&self) -> usize {
        6
    }
    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        match column {
            0 => format!("asset {row}").into(),
            _ => "ready".into(),
        }
    }
}

/// Folder 0 holds item 1. Item 2 holds nothing.
struct Folders;

impl TreeSource for Folders {
    type Key = u32;

    fn revision(&self) -> u64 {
        0
    }
    fn children(&self, parent: Option<u32>, out: &mut Vec<u32>) {
        match parent {
            None => out.extend([0, 2]),
            Some(0) => out.push(1),
            Some(_) => {}
        }
    }
    fn has_children(&self, key: u32) -> bool {
        key == 0
    }
    fn parent(&self, key: u32) -> Option<u32> {
        (key == 1).then_some(0)
    }
    fn contains(&self, key: u32) -> bool {
        key < 3
    }
    fn label(&self, key: u32) -> Cow<'_, str> {
        ["Folder", "Inside", "File"][key as usize].into()
    }
    fn can_move(&self, _: u32) -> bool {
        false
    }
}

#[derive(Default)]
struct Studio {
    table: TableState,
    tree: TreeState<u32>,
    /// What was put into the 3D view, and where.
    placed: Vec<(Vec<Asset>, Pos2)>,
    /// What went into the tree: parent and next item.
    filed: Vec<(Vec<Asset>, Option<u32>, Option<u32>)>,
    /// What came out of the tree.
    keys: Vec<u32>,
    texture: Option<String>,
    hovering: bool,
}

const VIEW: (Role, &str) = (Role::Image, "View");

fn studio() -> Harness<Studio> {
    Harness::new([700.0, 500.0], Studio::default(), |ui, state| {
        ui.add(Button::new("Before"));
        ui.columns(3, |columns| {
            let [left, middle, right] = columns else {
                unreachable!("three were asked for");
            };
            let list = [Column::new("Name", 120.0), Column::new("State", 80.0)];
            let out = Table::new("Assets", &list).height(200.0).drag_rows().show(
                left,
                &mut state.table,
                &Assets,
            );
            if let Some(rows) = out.drag_started {
                let label = format!("{} assets", rows.len());
                let assets = rows.into_iter().map(Asset).collect();
                drag::carry(left, &out.response, assets, label, Some(Icon::Mesh));
            }

            let accept = |carried: &drag::Carried, parent: Option<u32>| {
                carried.items::<Asset>().is_some() && parent.is_none_or(|key| key == 0)
            };
            let out = Tree::new("Folders").height(200.0).accept(&accept).show(
                middle,
                &mut state.tree,
                &Folders,
            );
            assert!(out.change.is_none(), "nothing in here can move");
            if let Some(keys) = out.drag_started {
                drag::carry(middle, &out.response, keys, "From the tree", None);
            }
            if let Some(dropped) = out.dropped {
                let assets = dropped.carried.items::<Asset>().expect("accepted");
                let place = (assets.to_vec(), dropped.parent, dropped.before);
                state.filed.push(place);
            }

            let (rect, view) =
                right.allocate_exact_size(vec2(200.0, 200.0), Sense::click_and_drag());
            view.widget_info(|| studio_ui::egui::WidgetInfo::labeled(VIEW.0, true, VIEW.1));
            right
                .painter()
                .rect_filled(rect, 0.0, studio_ui::Color32::BLACK);
            let over = drag::over(right, &view, |carried| {
                carried.items::<Asset>().is_some() || carried.items::<u32>().is_some()
            });
            state.hovering = over.as_ref().is_some_and(|over| !over.dropped);
            if let Some(over) = over.filter(|over| over.dropped) {
                if let Some(assets) = over.carried.items::<Asset>() {
                    state.placed.push((assets.to_vec(), over.pos));
                } else if let Some(keys) = over.carried.items::<u32>() {
                    state.keys.extend(keys);
                }
            }
        });
        let texture = ui.add(Button::new("tyre.png"));
        let texture = texture.interact(Sense::drag());
        if texture.drag_started() {
            let asset = |kind: &str, path: &str| AssetDrag {
                kind: kind.into(),
                path: path.into(),
            };
            let both = vec![
                asset("mesh", "cars/tyre.mesh"),
                asset("texture", "cars/tyre.png"),
            ];
            drag::carry(ui, &texture, both, "2 files", None);
        }
        PropertyGrid::new("Properties").show(ui, |rows| {
            let spec = AssetSpec {
                kind: "texture",
                icon: Icon::Image,
                available: &[],
            };
            let mut values = [state.texture.clone()];
            if rows.asset("Texture", &mut values, spec).value_changed() {
                let [value] = values;
                state.texture = value;
            }
        });
    })
}

#[test]
fn several_rows_go_into_a_view() {
    let mut h = studio();
    h.click(Role::Row, "asset 1");
    h.hold(Modifiers::COMMAND);
    h.click(Role::Row, "asset 4");
    h.hold(Modifiers::NONE);
    let from = h.find(Role::GridCell, "asset 4").rect.center();
    let view = h.find(VIEW.0, VIEW.1).rect.center();
    h.drag_hold(from, view);
    assert!(h.state.hovering);
    assert_eq!(h.platform.cursor_icon, CursorIcon::Copy);
    assert!(h.state.placed.is_empty(), "not before the button is let go");
    h.release();
    h.settle();
    assert_eq!(h.state.placed, [(vec![Asset(1), Asset(4)], view)]);
    assert!(!h.state.hovering, "it is over");
    let selected: Vec<_> = h.state.table.selection.iter().collect();
    assert_eq!(selected, [1, 4], "they stay selected");
}

#[test]
fn a_name_is_dragged_without_selecting_it_first() {
    let mut h = studio();
    let from = h.find(Role::GridCell, "asset 2").rect.left_center() + vec2(12.0, 0.0);
    let view = h.find(VIEW.0, VIEW.1).rect.center();
    h.drag(from, view);
    assert_eq!(h.state.placed, [(vec![Asset(2)], view)]);
}

#[test]
fn escape_and_places_that_do_not_take_it() {
    let mut h = studio();
    let from = h.find(Role::GridCell, "asset 2").rect.left_center() + vec2(12.0, 0.0);
    let view = h.find(VIEW.0, VIEW.1).rect.center();
    let button = h.find(Role::Button, "Before").rect.center();
    h.drag_hold(from, button);
    assert_eq!(h.platform.cursor_icon, CursorIcon::NoDrop);
    h.move_to(view);
    h.key(Key::Escape);
    assert!(!h.state.hovering);
    h.release();
    h.settle();
    assert!(h.state.placed.is_empty());
    // An asset slot wants a texture, not these.
    let slot = h.find(Role::ComboBox, "Texture").rect.center();
    h.drag(from, slot);
    assert_eq!(h.state.texture, None);
}

#[test]
fn a_slot_takes_what_fits_out_of_several() {
    let mut h = studio();
    let from = h.find(Role::Button, "tyre.png").rect.center();
    let slot = h.find(Role::ComboBox, "Texture").rect.center();
    h.drag(from, slot);
    assert_eq!(h.state.texture.as_deref(), Some("cars/tyre.png"));
}

#[test]
fn a_tree_takes_things_where_it_wants() {
    let mut h = studio();
    let from = h.find(Role::GridCell, "asset 2").rect.left_center() + vec2(12.0, 0.0);
    let folder = h.find(Role::TreeItem, "Folder").rect;
    h.drag_hold(from, folder.center());
    h.release();
    h.settle();
    assert_eq!(h.state.filed, [(vec![Asset(2)], Some(0), None)]);
    assert!(
        h.try_find(Role::TreeItem, "Inside").is_some(),
        "the folder opened"
    );
    // Not into the file, but in front of it.
    let file = h.find(Role::TreeItem, "File").rect;
    h.drag(from, file.left_top() + vec2(10.0, 8.0));
    assert_eq!(h.state.filed[1..], [(vec![Asset(2)], None, Some(2))]);
}

#[test]
fn a_tree_whose_items_stay_gives_them_to_others() {
    let mut h = studio();
    let file = h.find(Role::TreeItem, "File").rect.center();
    let folder = h.find(Role::TreeItem, "Folder").rect.center();
    let view = h.find(VIEW.0, VIEW.1).rect.center();
    h.drag(file, folder);
    h.drag(file, view);
    assert_eq!(h.state.keys, [2]);
}

#[test]
fn the_keyboard_alone_carries_things() {
    let mut h = studio();
    h.click(Role::Row, "asset 3");
    let carry = Modifiers::COMMAND | Modifiers::SHIFT;
    h.key_with(carry, Key::D);
    for _ in 0..12 {
        if h.focused().is_some_and(|node| node.name == VIEW.1) {
            break;
        }
        h.key(Key::Tab);
    }
    let view = h.find(VIEW.0, VIEW.1);
    assert!(view.focused, "{}", h.tree_text());
    assert_eq!(
        view.description.as_deref(),
        Some("Press Enter to drop 1 assets here")
    );
    h.key(Key::Enter);
    assert_eq!(h.state.placed, [(vec![Asset(3)], view.rect.center())]);

    // Into the tree: the folder is the current item.
    h.click(Role::Row, "asset 3");
    h.key_with(carry, Key::D);
    h.key(Key::Escape);
    assert!(h.find(Role::Grid, "Assets").focused, "back where it was");
    h.key(Key::Enter);
    assert_eq!(h.state.placed.len(), 1);
    h.key_with(carry, Key::D);
    for _ in 0..12 {
        if h.focused().is_some_and(|node| node.role == Role::Tree) {
            break;
        }
        h.key(Key::Tab);
    }
    h.key(Key::ArrowDown);
    h.key(Key::Enter);
    assert_eq!(h.state.filed, [(vec![Asset(3)], Some(0), None)]);
}
