//! The time ruler and the curve editor, driven only through input events.

use studio_ui::accesskit::{Action, Role};
use studio_ui::controls::curve::{Curve, CurveEditor, CurveKey, CurveShape, CurveState};
use studio_ui::controls::ruler::{Ruler, TimeView};
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Pos2, Step, UndoRecorder, vec2};

struct Shot {
    view: TimeView,
    playhead: i64,
    curves: CurveState,
    curve: Curve,
    recorder: UndoRecorder<(i64, Curve)>,
    steps: Vec<Step<(i64, Curve)>>,
    live: usize,
}

const RULER: (Role, &str) = (Role::Slider, "Time");
const EDITOR: (Role, &str) = (Role::ListBox, "Height");

fn shot() -> Harness<Shot> {
    let state = Shot {
        view: TimeView {
            start: 0.0,
            zoom: 5.0,
        },
        playhead: 0,
        curves: CurveState::default(),
        curve: Curve::new([
            CurveKey::new(10.0, 0.0),
            CurveKey::new(40.0, 1.0),
            CurveKey::new(80.0, 0.5),
        ]),
        recorder: UndoRecorder::default(),
        steps: Vec::new(),
        live: 0,
    };
    Harness::new([600.0, 300.0], state, |ui, shot| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let before = (shot.playhead, shot.curve.clone());
        let mut edit = Ruler::new("Time", 24, (0, 240))
            .show(ui, &mut shot.view, &mut shot.playhead)
            .edit;
        edit |= CurveEditor::new("Height")
            .playhead(shot.playhead)
            .limits(-1.0, 2.0)
            .show(ui, &mut shot.view, &mut shot.curves, &mut shot.curve)
            .edit;
        shot.live += usize::from(edit.live);
        let after = (shot.playhead, shot.curve.clone());
        assert!(edit.value_changed() || before == after, "a silent change");
        shot.steps
            .extend(shot.recorder.record(edit, &before, &after));
    })
}

fn key(h: &Harness<Shot>, frame: i64) -> Pos2 {
    h.find(Role::ListBoxOption, &format!("Key at frame {frame}"))
        .rect
        .center()
}

fn times(h: &Harness<Shot>) -> Vec<f64> {
    h.state.curve.keys().iter().map(|key| key.time).collect()
}

#[test]
fn dragging_on_the_ruler_moves_the_playhead_in_one_step() {
    let mut h = shot();
    let ruler = h.find(RULER.0, RULER.1).rect;
    let at = |frame: f32| ruler.left_center() + vec2(frame * 5.0, 0.0);
    h.drag(at(10.0), at(50.2));
    assert_eq!(h.state.playhead, 50);
    assert!(h.state.live > 5, "it follows the pointer");
    assert_eq!(h.state.steps.len(), 1);
    let node = h.find(RULER.0, RULER.1);
    assert_eq!(node.value.as_deref(), Some("00:00:02:02"));
    assert_eq!(node.number, Some(50.0));
}

#[test]
fn the_keyboard_steps_through_time() {
    let mut h = shot();
    h.key(Key::Tab);
    assert!(h.find(RULER.0, RULER.1).focused);
    for _ in 0..3 {
        h.key(Key::ArrowRight);
    }
    assert_eq!(h.state.playhead, 3);
    h.key(Key::PageDown);
    assert_eq!(h.state.playhead, 27);
    h.key(Key::End);
    assert_eq!(h.state.playhead, 240);
    let view = h.state.view;
    let ruler = h.find(RULER.0, RULER.1).rect;
    assert!(ruler.x_range().contains(view.x_of(ruler, 240.0)), "in view");
    h.key(Key::ArrowRight);
    assert_eq!(h.state.playhead, 240, "not past the end");
    h.key(Key::Home);
    h.key(Key::Plus);
    assert!(h.state.view.zoom > view.zoom);
    let node = h.find(RULER.0, RULER.1);
    h.accessibility_action(&node, Action::Increment, None);
    assert_eq!(h.state.playhead, 1);
}

#[test]
fn control_and_the_wheel_zoom_around_the_pointer() {
    let mut h = shot();
    let ruler = h.find(RULER.0, RULER.1).rect;
    let pointer = ruler.left_center() + vec2(300.0, 0.0);
    h.move_to(pointer);
    let before = h.state.view;
    h.hold(Modifiers::COMMAND);
    h.wheel(vec2(0.0, 2.0));
    h.hold(Modifiers::NONE);
    let after = h.state.view;
    assert_ne!(after.zoom, before.zoom);
    let (a, b) = (
        before.time_at(ruler, pointer.x),
        after.time_at(ruler, pointer.x),
    );
    assert!((a - b).abs() < 1e-6, "{a} {b}");
    h.wheel(vec2(0.0, 1.0));
    assert_ne!(h.state.view.start, after.start, "without Ctrl it scrolls");
}

#[test]
fn dragging_a_key_moves_it_in_one_step() {
    let mut h = shot();
    let from = key(&h, 40);
    h.drag(from, from + vec2(50.0, 30.0));
    assert_eq!(times(&h), [10.0, 50.0, 80.0]);
    assert!(h.state.curve.keys()[1].value < 0.95);
    assert_eq!(h.state.steps.len(), 1);
    // It does not pass its neighbour or leave the limits.
    let from = key(&h, 50);
    h.drag(from, from + vec2(400.0, -800.0));
    assert_eq!(times(&h), [10.0, 79.0, 80.0]);
    assert_eq!(h.state.curve.keys()[1].value, 2.0);
    // Shift keeps to one direction.
    let mut h = shot();
    let from = key(&h, 40);
    h.hold(Modifiers::NONE);
    h.drag_hold(from, from + vec2(20.0, 2.0));
    h.hold(Modifiers::SHIFT);
    h.move_to(from + vec2(40.0, 8.0));
    h.release();
    h.settle();
    let moved = h.state.curve.keys()[1];
    assert_eq!((moved.time, moved.value), (48.0, 1.0));
}

#[test]
fn escape_brings_the_keys_back() {
    let mut h = shot();
    let before = h.state.curve.clone();
    let from = key(&h, 40);
    h.drag_hold(from, from + vec2(50.0, 30.0));
    assert_ne!(h.state.curve, before);
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(h.state.curve, before);
    assert!(h.state.steps.is_empty());
}

#[test]
fn a_rectangle_selects_and_the_selection_moves_together() {
    let mut h = shot();
    let (a, b) = (key(&h, 10), key(&h, 40));
    h.drag(
        Pos2::new(a.x - 20.0, a.y + 20.0),
        Pos2::new(b.x + 15.0, b.y - 15.0),
    );
    assert_eq!(
        h.state.curves.selected.iter().copied().collect::<Vec<_>>(),
        [0, 1]
    );
    assert!(h.state.steps.is_empty(), "selecting is no change");
    let from = key(&h, 40);
    h.drag(from, from + vec2(25.0, 0.0));
    assert_eq!(times(&h), [15.0, 45.0, 80.0]);
    // A click leaves one.
    h.frame_after(1.0);
    let at = key(&h, 15);
    h.click_at(at);
    assert_eq!(
        h.state.curves.selected.iter().copied().collect::<Vec<_>>(),
        [0]
    );
}

#[test]
fn a_double_click_adds_a_key_on_the_curve() {
    let mut h = shot();
    let editor = h.find(EDITOR.0, EDITOR.1).rect;
    let value = h.state.curve.value_at(60.0);
    let (a, b) = (key(&h, 40), key(&h, 80));
    let per_unit = (b.y - a.y) / 0.5;
    let on_curve = Pos2::new(editor.left() + 300.0, a.y + (1.0 - value) as f32 * per_unit);
    h.double_click_at(on_curve);
    assert_eq!(times(&h), [10.0, 40.0, 60.0, 80.0]);
    assert!((h.state.curve.keys()[2].value - value).abs() < 1e-9);
    assert_eq!(h.state.steps.len(), 1);
}

#[test]
fn a_dragged_handle_bends_the_curve_on_both_sides() {
    let mut h = shot();
    h.click(Role::ListBoxOption, "Key at frame 40");
    let center = key(&h, 40);
    let [_, after] = h.state.curve.handles(1);
    let end = center + vec2(after[0] as f32 * 5.0, 0.0);
    h.drag(end, end + vec2(0.0, -40.0));
    let bent = h.state.curve.keys()[1];
    assert_eq!(bent.shape, CurveShape::Free);
    let slopes = [
        bent.before[1] / bent.before[0],
        bent.after[1] / bent.after[0],
    ];
    assert!(
        slopes[1] > 0.0 && (slopes[0] - slopes[1]).abs() < 1e-9,
        "{slopes:?}"
    );
    assert_eq!(h.state.steps.len(), 1);
}

#[test]
fn the_keyboard_alone_edits_a_curve() {
    let mut h = shot();
    h.key(Key::Tab);
    for _ in 0..20 {
        h.key(Key::ArrowRight);
    }
    h.key(Key::Tab);
    let editor = h.find(EDITOR.0, EDITOR.1);
    assert!(editor.focused);
    h.key(Key::Insert);
    assert_eq!(times(&h), [10.0, 20.0, 40.0, 80.0]);
    h.key(Key::ArrowRight);
    let current = h.find(Role::ListBoxOption, "Key at frame 40");
    assert_eq!(current.selected, Some(true));
    let editor = h.find(EDITOR.0, EDITOR.1);
    assert_eq!(editor.raw.active_descendant(), Some(current.id));
    h.key_with(Modifiers::ALT, Key::ArrowRight);
    let before = h.state.curve.keys()[2].value;
    h.key_with(Modifiers::ALT, Key::ArrowDown);
    assert_eq!(times(&h), [10.0, 20.0, 41.0, 80.0]);
    assert!(h.state.curve.keys()[2].value < before);
    h.key(Key::T);
    assert_eq!(h.state.curve.keys()[2].shape, CurveShape::Linear);
    h.key_with(Modifiers::SHIFT, Key::ArrowRight);
    h.key(Key::Delete);
    assert_eq!(times(&h), [10.0, 20.0]);
    h.key(Key::F);
    let steps = h.state.steps.len();
    assert_eq!(steps, 20 + 5, "twenty frames, then five edits");
}
