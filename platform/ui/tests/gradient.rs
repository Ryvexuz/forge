//! Colours along a line, and rows for the least and the most of something.

use studio_ui::accesskit::Role;
use studio_ui::controls::color::ColorSpec;
use studio_ui::controls::gradient::{Gradient, Stop, color_at};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::points::{Axis, Points};
use studio_ui::controls::property::PropertyGrid;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Pos2, vec2};

struct State {
    stops: Vec<Stop>,
    /// Finished changes.
    steps: usize,
}

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 0.0];

fn bar() -> Harness<State> {
    let state = State {
        stops: vec![(0.0, RED), (1.0, BLUE)],
        steps: 0,
    };
    let spec = ColorSpec {
        alpha: true,
        hdr: true,
    };
    Harness::new([412.0, 200.0], state, move |ui, state| {
        let shown = Gradient::new("Colours", spec).most(4);
        let done = shown.show(ui, &mut state.stops);
        state.steps += usize::from(done.edit.committed);
    })
}

fn stop(h: &Harness<State>, index: usize) -> Pos2 {
    let name = format!("Colour {index}");
    h.find(Role::ListBoxOption, &name).rect.center()
}

fn type_in(h: &mut Harness<State>, name: &str, value: &str) {
    let at = h.find(Role::SpinButton, name).rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
}

#[test]
fn colours_mix_between_two_and_stay_at_the_ends() {
    let stops = [(0.25, RED), (0.75, BLUE)];
    assert_eq!(color_at(&stops, 0.0), RED);
    assert_eq!(color_at(&stops, 0.5), [0.5, 0.0, 0.5, 0.5]);
    assert_eq!(color_at(&stops, 1.0), BLUE);
    assert_eq!(color_at(&[], 0.5), [0.0; 4]);
}

#[test]
fn colours_come_move_and_go() {
    let mut h = bar();
    let middle = stop(&h, 1).lerp(stop(&h, 2), 0.5);
    h.double_click_at(middle);
    let (at, color) = h.state.stops[1];
    assert!((at - 0.5).abs() < 0.01, "{at}");
    // What was there before, so that nothing looks different yet.
    assert!((color[0] - 0.5).abs() < 0.01 && (color[3] - 0.5).abs() < 0.01);

    let from = stop(&h, 2);
    h.drag(from, from + vec2(80.0, 0.0));
    assert!(
        (h.state.stops[1].0 - 0.7).abs() < 0.02,
        "{:?}",
        h.state.stops
    );
    assert_eq!(h.state.steps, 2);
    // Not past the next one.
    let from = stop(&h, 2);
    h.drag(from, from + vec2(900.0, 0.0));
    let at = h.state.stops[1].0;
    assert!(at < 1.0 && at > 0.99);
    // Escape gives the drag up.
    let before = h.state.stops.clone();
    let from = stop(&h, 2);
    h.drag_hold(from, from - vec2(100.0, 0.0));
    assert_ne!(h.state.stops, before);
    h.key(Key::Escape);
    h.release();
    assert_eq!(h.state.stops, before);

    type_in(&mut h, "Colours place", "40");
    assert_eq!(h.state.stops[1].0, 0.4);
    h.click(Role::ColorWell, "Colours colour");
    assert!(h.tree_text().contains("Hex"), "{}", h.tree_text());
    h.key(Key::Escape);

    h.click_at(stop(&h, 2));
    h.key(Key::Delete);
    assert_eq!(h.state.stops, [(0.0, RED), (1.0, BLUE)]);
    for _ in 0..4 {
        h.key(Key::Delete);
    }
    assert_eq!(h.state.stops.len(), 1, "one stays");
}

#[test]
fn the_keyboard_changes_colours_too() {
    let mut h = bar();
    h.click_at(stop(&h, 1));
    h.key(Key::Insert);
    assert_eq!(h.state.stops[1].0, 0.5);
    h.key_with(Modifiers::ALT, Key::ArrowRight);
    assert!((h.state.stops[1].0 - 0.51).abs() < 1e-4);
    h.key(Key::Insert);
    h.key(Key::Insert);
    assert_eq!(h.state.stops.len(), 4, "no more than was said");
    assert!(h.unnamed_controls().is_empty());
}

#[test]
fn the_least_and_the_most_take_each_other_along() {
    let spec = NumberSpec::default().range(0.0, 100.0).decimals(0, 2);
    let mut h = Harness::new([400.0, 120.0], [1.0, 2.0], move |ui, value| {
        PropertyGrid::new("Properties").show(ui, |rows| {
            let mut values = [*value];
            let _ = rows.between("Life", &mut values, spec, Some([1.0, 2.0]));
            *value = values[0];
        });
    });
    let mut set = |name: &str, to: &str| {
        let at = h.find(Role::SpinButton, name).rect.center();
        h.double_click_at(at);
        h.key_with(Modifiers::CTRL, Key::A);
        h.type_text(to);
        h.key(Key::Enter);
        h.state
    };
    assert_eq!(set("Life least", "5"), [5.0, 5.0]);
    assert_eq!(set("Life most", "9"), [5.0, 9.0]);
    assert_eq!(set("Life most", "3"), [3.0, 3.0]);
    h.click(Role::Button, "Reset Life");
    assert_eq!(h.state, [1.0, 2.0]);
    assert!(h.unnamed_controls().is_empty());
}

#[test]
fn a_curve_shows_as_much_as_its_points_need() {
    let points = vec![[0.0, 1.0], [1.0, 0.0]];
    let mut h = Harness::new([420.0, 260.0], points, move |ui, points| {
        let spec = NumberSpec::default().decimals(0, 3);
        let across = Axis::new("Life", spec.range(0.0, 1.0));
        let up = Axis::new("Size", spec.range(0.0, 1000.0)).fits(1.0);
        let _ = Points::new("Sizes", across, up).show(ui, points);
    });
    let list = h.find(Role::ListBox, "Sizes").rect;
    let first = |h: &Harness<Vec<[f64; 2]>>| {
        let point = h.find(Role::ListBoxOption, "Point 1").rect.center();
        // Points at the edges stay whole.
        let area = list.shrink(7.5);
        (area.bottom() - point.y) / area.height()
    };
    // From 0 to 2.
    assert!((first(&h) - 0.5).abs() < 0.01, "{}", first(&h));
    let at = h.find(Role::ListBoxOption, "Point 1").rect.center();
    h.drag(at, at - vec2(0.0, 500.0));
    assert_eq!(h.state[0][1], 2.0, "a drag ends where the picture does");
    // Then there is room for more.
    assert!((first(&h) - 0.4).abs() < 0.01, "{}", first(&h));
    let at = h.find(Role::SpinButton, "Size").rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("450");
    h.key(Key::Enter);
    assert_eq!(h.state[0][1], 450.0);
    assert!((first(&h) - 0.9).abs() < 0.01, "{}", first(&h));
}
