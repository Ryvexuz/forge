//! The grid of pictures, driven only through input events.

use std::borrow::Cow;

use studio_ui::accesskit::Role;
use studio_ui::controls::button::Button;
use studio_ui::controls::drag;
use studio_ui::controls::grid::{Grid, GridSource, GridState, Picture};
use studio_ui::egui::{ColorImage, TextureOptions};
use studio_ui::harness::{Harness, Node};
use studio_ui::{Color32, Icon, Key, Modifiers, Rect, Sense, TextureHandle, vec2};

struct Assets {
    count: usize,
    /// The picture of every item, once it is there.
    ready: Option<TextureHandle>,
    names: std::collections::BTreeMap<usize, String>,
}

impl GridSource for Assets {
    fn count(&self) -> usize {
        self.count
    }
    fn label(&self, item: usize) -> Cow<'_, str> {
        match self.names.get(&item) {
            Some(name) => name.into(),
            None => format!("asset {item:06}").into(),
        }
    }
    fn can_rename(&self, item: usize) -> bool {
        item != 4
    }
    fn rename_part(&self, item: usize) -> usize {
        self.label(item).find('.').unwrap_or(usize::MAX).min(12)
    }
    fn check_name(&self, _: usize, name: &str) -> Result<(), String> {
        let taken = name == "taken";
        (!taken).then_some(()).ok_or("There is one already".into())
    }
    fn picture(&self, item: usize) -> Picture {
        match &self.ready {
            // Every third one has none.
            _ if item % 3 == 2 => Picture::None,
            Some(texture) => Picture::Ready(texture.id(), texture.resolution_vec2()),
            None => Picture::Loading,
        }
    }
    fn icon(&self, _: usize) -> Icon {
        Icon::Mesh
    }
}

struct Browser {
    assets: Assets,
    grid: GridState,
    activated: Vec<usize>,
    dropped: Vec<usize>,
    /// What was put onto an item, and which one.
    taken: Vec<(Vec<usize>, usize)>,
    renamed: Vec<(usize, String)>,
    wanted: Vec<usize>,
    visible: std::ops::Range<usize>,
}

fn browser(count: usize) -> Harness<Browser> {
    let state = Browser {
        assets: Assets {
            count,
            ready: None,
            names: Default::default(),
        },
        grid: GridState::default(),
        activated: Vec::new(),
        dropped: Vec::new(),
        taken: Vec::new(),
        renamed: Vec::new(),
        wanted: Vec::new(),
        visible: 0..0,
    };
    Harness::new([600.0, 500.0], state, |ui, state| {
        ui.horizontal(|ui| {
            let _ = state.grid.size_slider(ui, "Picture size", 150.0);
            ui.add(Button::new("After"));
        });
        // Only the first one takes others.
        let accept = |carried: &drag::Carried, item: usize| {
            item == 0 && !carried.items::<usize>().unwrap_or_default().contains(&0)
        };
        let out = Grid::new("Assets")
            .height(400.0)
            .drag_items()
            .accept(&accept)
            .show(ui, &mut state.grid, &state.assets);
        if let Some((carried, item)) = out.dropped {
            let items = carried.items::<usize>().unwrap_or_default().to_vec();
            state.taken.push((items, item));
        }
        if let Some((item, name)) = out.renamed {
            state.assets.names.insert(item, name.clone());
            state.renamed.push((item, name));
        }
        if let Some(items) = out.drag_started {
            let label = format!("{} assets", items.len());
            drag::carry(ui, &out.response, items, label, Some(Icon::Mesh));
        }
        state.activated.extend(out.activated);
        state.wanted = out.wanted;
        state.visible = out.visible;
        let (_, view) = ui.allocate_exact_size(vec2(200.0, 40.0), Sense::click_and_drag());
        view.widget_info(|| studio_ui::egui::WidgetInfo::labeled(Role::Image, true, "View"));
        if let Some(over) = drag::over(ui, &view, |it| it.items::<usize>().is_some())
            && over.dropped
        {
            state
                .dropped
                .extend(over.carried.items::<usize>().unwrap_or_default());
        }
    })
}

fn items(h: &Harness<Browser>) -> Vec<Node> {
    h.nodes()
        .iter()
        .filter(|node| node.role == Role::ListBoxOption)
        .cloned()
        .collect()
}

fn item(h: &Harness<Browser>, number: usize) -> Rect {
    h.find(Role::ListBoxOption, &format!("asset {number:06}"))
        .rect
}

fn selected(h: &Harness<Browser>) -> Vec<usize> {
    h.state.grid.selection.iter().collect()
}

/// How many items stand next to each other.
fn columns(h: &Harness<Browser>) -> usize {
    let all = items(h);
    all.iter()
        .take_while(|node| node.rect.top() == all[0].rect.top())
        .count()
}

#[test]
fn only_what_shows_is_made_and_every_item_can_be_reached() {
    let mut h = browser(100_000);
    let wide = columns(&h);
    assert_eq!(wide, 5, "108 points each in 590");
    assert!(items(&h).len() <= wide * 5, "{}", items(&h).len());
    let first = items(&h)[0].clone();
    assert_eq!(first.position, Some((0, 100_000)));

    h.click(Role::ListBoxOption, "asset 000001");
    assert!(h.find(Role::ListBox, "Assets").focused);
    h.key(Key::ArrowDown);
    assert_eq!(selected(&h), [1 + wide]);
    h.key(Key::ArrowRight);
    h.key(Key::ArrowUp);
    h.key(Key::ArrowUp);
    assert_eq!(selected(&h), [2], "up stops in the first row");
    h.key_with(Modifiers::SHIFT, Key::ArrowDown);
    assert_eq!(selected(&h), (2..=2 + wide).collect::<Vec<_>>());
    h.key(Key::End);
    assert_eq!(selected(&h), [99_999]);
    let grid = h.find(Role::ListBox, "Assets");
    let last = h.find(Role::ListBoxOption, "asset 099999");
    assert!(grid.rect.contains_rect(last.rect), "it came into view");
    assert_eq!(grid.raw.active_descendant(), Some(last.id));
    h.key(Key::Enter);
    assert_eq!(h.state.activated, [99_999]);
    h.type_text("asset 01");
    assert_eq!(selected(&h), [10_000]);
    h.key_with(Modifiers::COMMAND, Key::A);
    assert_eq!(h.state.grid.selection.len(), 100_000);
    h.key(Key::Home);
    h.key(Key::PageDown);
    let at = h.state.grid.cursor().expect("a cursor");
    assert!(at.is_multiple_of(wide) && at >= 2 * wide, "{at}");
    let at = item(&h, at).center();
    h.double_click_at(at);
    assert_eq!(h.state.activated.len(), 2);
}

#[test]
fn down_from_a_long_row_goes_to_the_last_item() {
    let mut h = browser(12);
    h.click(Role::ListBoxOption, "asset 000009");
    h.key(Key::ArrowDown);
    assert_eq!(selected(&h), [11]);
    h.key(Key::ArrowDown);
    assert_eq!(selected(&h), [11]);
}

#[test]
fn pictures_are_wanted_in_order_and_show_once_they_are_ready() {
    let mut h = browser(1000);
    let visible = h.state.visible.clone();
    let shown: Vec<usize> = visible.clone().filter(|item| item % 3 != 2).collect();
    assert_eq!(
        h.state.wanted[..shown.len()],
        shown,
        "what shows comes first"
    );
    assert!(h.state.wanted.len() > shown.len(), "then the next page");
    assert!(h.state.wanted.len() < 80, "but no more than that");
    assert!(h.state.wanted.iter().all(|item| item % 3 != 2));

    let red = Color32::from_rgb(200, 30, 20);
    let wide = ColorImage::filled([64, 32], red);
    let texture = h.ctx.load_texture("picture", wide, TextureOptions::LINEAR);
    h.state.assets.ready = Some(texture);
    h.settle();
    assert!(h.state.wanted.is_empty());
    let cell = item(&h, 0);
    let middle = cell.center_top() + vec2(0.0, 6.0 + 48.0);
    let pixel =
        |h: &Harness<Browser>, at: studio_ui::Pos2| h.image().pixel(at.x as usize, at.y as usize);
    let shows = |color: Color32| color.r().abs_diff(200) < 3 && color.g().abs_diff(30) < 3;
    assert!(shows(pixel(&h, middle)));
    // It keeps its shape: twice as wide as high.
    assert!(shows(pixel(&h, middle + vec2(44.0, 20.0))));
    assert!(!shows(pixel(&h, middle + vec2(0.0, 28.0))));
}

#[test]
fn the_size_changes_and_the_place_stays() {
    let mut h = browser(100_000);
    h.click(Role::ListBoxOption, "asset 000003");
    h.type_text("asset 05");
    // So far away it takes several frames.
    for _ in 0..200 {
        h.frame();
    }
    assert_eq!(selected(&h), [50_000]);
    let before = item(&h, 50_000);
    let wide = columns(&h);

    // Ctrl and the wheel, over the grid.
    h.move_to(before.center());
    h.hold(Modifiers::COMMAND);
    for _ in 0..4 {
        h.wheel(vec2(0.0, 1.0));
    }
    h.hold(Modifiers::NONE);
    assert!(h.state.grid.size > 110.0, "{}", h.state.grid.size);
    assert!(columns(&h) < wide);
    let after = item(&h, 50_000);
    assert!((after.top() - before.top()).abs() < 1.5, "{after} {before}");

    // The slider next to it, with the keyboard.
    h.click(Role::Button, "After");
    h.key_with(Modifiers::SHIFT, Key::Tab);
    assert!(h.find(Role::Slider, "Picture size").focused);
    h.key(Key::Home);
    assert_eq!(h.state.grid.size, 32.0);
    assert!(columns(&h) > 10);
    item(&h, 50_000); // still in sight
    h.resize([400.0, 500.0]);
    item(&h, 50_000);
}

#[test]
fn a_rectangle_selects_what_it_touches() {
    let mut h = browser(1000);
    let (first, second) = (item(&h, 0), item(&h, 6));
    // From the gap in the corner, over the first two columns and rows.
    let from = first.left_top() + vec2(1.0, 1.0);
    h.drag_hold(from, second.center());
    let two_by_two = [0, 1, 5, 6];
    assert_eq!(selected(&h), two_by_two);
    h.move_to(first.center());
    assert_eq!(selected(&h), [0]);
    h.move_to(second.center());
    h.release();
    h.settle();
    assert_eq!(selected(&h), two_by_two);
    assert!(h.state.dropped.is_empty());

    h.hold(Modifiers::COMMAND);
    h.click(Role::ListBoxOption, "asset 000003");
    h.hold(Modifiers::NONE);
    assert_eq!(selected(&h), [0, 1, 3, 5, 6]);
    h.drag_hold(from, first.center());
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(selected(&h), [0, 1, 3, 5, 6], "Escape gives it back");
    h.slow_click_at(from);
    assert_eq!(selected(&h), Vec::<usize>::new());
}

#[test]
fn items_are_dragged_out() {
    let mut h = browser(1000);
    let view = h.find(Role::Image, "View").rect.center();
    h.click(Role::ListBoxOption, "asset 000001");
    h.hold(Modifiers::COMMAND);
    h.click(Role::ListBoxOption, "asset 000003");
    h.hold(Modifiers::NONE);
    let from = item(&h, 1).center_top() + vec2(0.0, 40.0);
    h.drag(from, view);
    assert_eq!(h.state.dropped, [1, 3]);
    assert_eq!(selected(&h), [1, 3]);
    let from = item(&h, 2).center_top() + vec2(0.0, 40.0);
    h.drag(from, view);
    assert_eq!(h.state.dropped, [1, 3, 2]);
}

#[test]
fn a_name_is_changed_in_its_place() {
    let mut h = browser(1000);
    h.click(Role::ListBoxOption, "asset 000001");
    h.key(Key::F2);
    let field = h.find(Role::TextInput, "Name");
    assert!(field.focused);
    assert!(item(&h, 1).contains_rect(field.rect.shrink(1.0)));
    h.type_text("oak");
    h.key(Key::Enter);
    assert_eq!(h.state.renamed, [(1, "oak".to_owned())]);
    assert!(
        h.find(Role::ListBox, "Assets").focused,
        "the keyboard is back"
    );
    h.key(Key::ArrowRight);
    assert_eq!(selected(&h), [2]);

    // Only the part in front of the ending is replaced.
    h.state.assets.names.insert(2, "pine.png".into());
    h.key(Key::F2);
    h.type_text("fir");
    h.key(Key::Enter);
    assert_eq!(h.state.renamed[1], (2, "fir.png".to_owned()));

    // Escape, the same name and an empty one change nothing.
    h.key(Key::F2);
    h.type_text("other");
    h.key(Key::Escape);
    h.key(Key::F2);
    h.key(Key::Enter);
    h.key(Key::F2);
    h.key_with(Modifiers::COMMAND, Key::A);
    h.key(Key::Delete);
    h.key(Key::Enter);
    assert_eq!(h.state.renamed.len(), 2);
    assert!(h.try_find(Role::TextInput, "Name").is_none());

    // A name that is no good stays open with the reason.
    h.key(Key::F2);
    h.key_with(Modifiers::COMMAND, Key::A);
    h.type_text("taken");
    h.key(Key::Enter);
    let field = h.find(Role::TextInput, "Name");
    assert!(field.focused);
    assert_eq!(field.description.as_deref(), Some("There is one already"));
    // A click into the field keeps it, one elsewhere gives the bad name up.
    h.click_at(field.rect.center());
    assert!(h.find(Role::TextInput, "Name").focused);
    h.click(Role::ListBoxOption, "asset 000003");
    assert!(h.try_find(Role::TextInput, "Name").is_none());
    assert_eq!((h.state.renamed.len(), selected(&h)), (2, vec![3]));

    // A good one counts when it is left with a click or scrolled away.
    h.key(Key::F2);
    h.key_with(Modifiers::COMMAND, Key::A);
    h.type_text("birch");
    h.click(Role::ListBoxOption, "asset 000005");
    assert_eq!(h.state.renamed[2], (3, "birch".to_owned()));
    h.key(Key::F2);
    h.key_with(Modifiers::COMMAND, Key::A);
    h.type_text("beech");
    h.move_to(item(&h, 6).center());
    for _ in 0..20 {
        h.wheel(vec2(0.0, -5.0));
    }
    assert_eq!(h.state.renamed[3], (5, "beech".to_owned()));
}

#[test]
fn one_that_may_not_be_renamed_keeps_its_name() {
    let mut h = browser(10);
    h.click(Role::ListBoxOption, "asset 000004");
    h.key(Key::F2);
    assert!(h.try_find(Role::TextInput, "Name").is_none());
}

#[test]
fn items_are_dropped_onto_one_that_takes_them() {
    let mut h = browser(1000);
    let first = item(&h, 0).center_top() + vec2(0.0, 40.0);
    let third = item(&h, 2).center_top() + vec2(0.0, 40.0);
    h.drag(third, first);
    assert_eq!(h.state.taken, [(vec![2], 0)]);
    // One that does not take them, and the one that is dragged itself.
    h.drag(third, item(&h, 3).center_top() + vec2(0.0, 40.0));
    h.drag(first, first + vec2(20.0, 20.0));
    assert_eq!(h.state.taken.len(), 1);
    // With the keyboard: pick up, go there, put down.
    h.click(Role::ListBoxOption, "asset 000002");
    h.key_with(Modifiers::COMMAND | Modifiers::SHIFT, Key::D);
    h.key(Key::Home);
    h.key(Key::Enter);
    assert_eq!(h.state.taken.last(), Some(&(vec![2], 0)));
    assert_eq!(h.state.taken.len(), 2);
    assert!(h.state.activated.is_empty(), "Enter was for the drop");
}
