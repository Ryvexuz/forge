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
}

impl GridSource for Assets {
    fn count(&self) -> usize {
        self.count
    }
    fn label(&self, item: usize) -> Cow<'_, str> {
        format!("asset {item:06}").into()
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
    wanted: Vec<usize>,
    visible: std::ops::Range<usize>,
}

fn browser(count: usize) -> Harness<Browser> {
    let state = Browser {
        assets: Assets { count, ready: None },
        grid: GridState::default(),
        activated: Vec::new(),
        dropped: Vec::new(),
        wanted: Vec::new(),
        visible: 0..0,
    };
    Harness::new([600.0, 500.0], state, |ui, state| {
        ui.horizontal(|ui| {
            let _ = state.grid.size_slider(ui, "Picture size", 150.0);
            ui.add(Button::new("After"));
        });
        let out =
            Grid::new("Assets")
                .height(400.0)
                .drag_items()
                .show(ui, &mut state.grid, &state.assets);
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
