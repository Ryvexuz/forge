//! The curve of straight pieces, and documents that are open in an editor.

use std::fs;
use std::path::PathBuf;

use studio_ui::accesskit::Role;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::points::{Axis, Points};
use studio_ui::document::{Document, Format};
use studio_ui::harness::Harness;
use studio_ui::{Edit, Key, Modifiers, Pos2, pos2, vec2};

struct State {
    points: Vec<[f64; 2]>,
    /// Finished changes.
    steps: usize,
    last: Edit,
}

fn axis(name: &str, low: f64, high: f64) -> Axis<'_> {
    Axis::new(name, NumberSpec::default().range(low, high).decimals(0, 3))
}

fn curve(points: &[[f64; 2]], up: Axis<'static>) -> Harness<State> {
    let state = State {
        points: points.to_vec(),
        steps: 0,
        last: Edit::NONE,
    };
    Harness::new([420.0, 260.0], state, move |ui, state| {
        let across = axis("Distance", 0.0, 40.0);
        let shown = Points::new("Loudness", across, up).height(160.0).most(4);
        let done = shown.show(ui, &mut state.points);
        state.last = done.edit;
        state.steps += usize::from(done.edit.committed);
    })
}

fn point(h: &Harness<State>, index: usize) -> Pos2 {
    let name = format!("Point {index}");
    h.find(Role::ListBoxOption, &name).rect.center()
}

const LINE: [[f64; 2]; 3] = [[0.0, 1.0], [20.0, 0.5], [40.0, 0.0]];

#[test]
fn points_are_dragged_between_their_neighbours() {
    let mut h = curve(&LINE, axis("Gain", 0.0, 1.0));
    let from = point(&h, 2);
    h.drag(from, from + vec2(40.0, -30.0));
    let [x, y] = h.state.points[1];
    assert!(x > 23.0 && x < 27.0 && y > 0.6 && y < 0.8, "{x} {y}");
    assert_eq!(h.state.steps, 1);
    // Not past the next one.
    h.drag(point(&h, 2), pos2(2000.0, 50.0));
    assert_eq!(h.state.points[1][0], 40.0);
    assert_eq!(h.state.points.len(), 3);
    // Escape gives the drag up.
    let before = h.state.points.clone();
    h.drag_hold(point(&h, 1), pos2(200.0, 90.0));
    assert_ne!(h.state.points, before);
    h.key(Key::Escape);
    assert_eq!(h.state.points, before);
    assert_eq!(h.state.steps, 2);
}

#[test]
fn points_come_and_go_and_take_exact_values() {
    let mut h = curve(&LINE, axis("Gain", 0.0, 1.0));
    let middle = point(&h, 1).lerp(point(&h, 2), 0.5);
    h.double_click_at(middle);
    assert_eq!(h.state.points.len(), 4);
    assert!((h.state.points[1][0] - 10.0).abs() < 0.5);
    // No more than was said.
    h.double_click_at(point(&h, 3).lerp(point(&h, 4), 0.5));
    assert_eq!(h.state.points.len(), 4);

    let at = h.find(Role::SpinButton, "Gain").rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("0.625");
    h.key(Key::Enter);
    assert_eq!(h.state.points[1][1], 0.625);

    let second = point(&h, 2);
    h.click_at(second);
    h.key(Key::Delete);
    assert_eq!(h.state.points, LINE);
    for _ in 0..5 {
        h.key(Key::Delete);
    }
    assert_eq!(h.state.points.len(), 1, "one stays");
}

#[test]
fn the_keyboard_does_it_all() {
    let mut h = curve(&LINE, axis("Gain", 0.0, 1.0));
    let start = point(&h, 1);
    h.click_at(start);
    h.key(Key::ArrowRight);
    let was = h.state.points[1];
    h.key_with(Modifiers::ALT, Key::ArrowUp);
    assert!(h.state.points[1][1] > was[1]);
    assert_eq!(h.state.points[1][0], was[0]);
    h.key(Key::Insert);
    assert_eq!(h.state.points.len(), 4);
    assert_eq!(h.state.points[2][0], 30.0);
    assert!(h.unnamed_controls().is_empty());
}

#[test]
fn a_doubling_scale_gives_low_values_room() {
    let up = axis("Cutoff", 20.0, 20_480.0).doubles();
    let h = curve(&[[0.0, 20.0], [20.0, 640.0], [40.0, 20_480.0]], up);
    // 640 is five doublings from either end.
    let [low, middle, high] = [1, 2, 3].map(|index| point(&h, index).y);
    assert!(((low + high) / 2.0 - middle).abs() < 1.0);
}

// --- Documents -------------------------------------------------------------

/// A list of numbers that must not go down.
struct Rising;

impl Format for Rising {
    type Content = Vec<i32>;
    type Error = String;

    fn read(text: &str) -> Result<Vec<i32>, String> {
        let numbers = text.split_whitespace().map(str::parse);
        numbers
            .collect::<Result<_, std::num::ParseIntError>>()
            .map_err(|e| e.to_string())
    }
    fn write(content: &Vec<i32>) -> Result<String, String> {
        let words: Vec<String> = content.iter().map(i32::to_string).collect();
        Ok(words.join(" "))
    }
    fn check(content: &Vec<i32>) -> Result<(), String> {
        match content.is_sorted() {
            true => Ok(()),
            false => Err("the numbers go down".to_owned()),
        }
    }
    fn words(error: &String) -> String {
        error.clone()
    }
    fn describe() -> String {
        "Numbers that never go down.".to_owned()
    }
}

struct File(PathBuf);

impl Drop for File {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn open(name: &str) -> (File, Document<Rising>) {
    let name = format!("forge-document-{name}-{}.txt", std::process::id());
    let file = File(std::env::temp_dir().join(&name));
    fs::write(&file.0, "1 2 3").unwrap();
    let document = Document::open(&std::env::temp_dir(), &name).unwrap();
    (file, document)
}

#[test]
fn changes_are_steps_and_wrong_ones_are_refused() {
    let (_file, mut document) = open("steps");
    let drag = document.token();
    for last in 4..8 {
        document.change("Drag", drag, |list| {
            list[2] = last;
            Ok(())
        });
    }
    assert_eq!(document.now(), &[1, 2, 7]);
    assert!(!document.edit("Break", |list| {
        list[0] = 9;
        Ok(())
    }));
    assert_eq!(document.problem.as_deref(), Some("the numbers go down"));
    assert_eq!(document.now(), &[1, 2, 7]);
    // The drag was one step.
    assert_eq!(document.undo_label(), Some("Drag"));
    document.undo();
    assert_eq!(document.now(), &[1, 2, 3]);
    assert!(!document.is_dirty() && document.undo_label().is_none());
    document.redo();
    assert_eq!(document.now(), &[1, 2, 7]);
    // Back to where it was is no step.
    let drag = document.token();
    for last in [9, 7] {
        document.change("Drag Again", drag, |list| {
            list[2] = last;
            Ok(())
        });
    }
    assert_eq!(document.undo_label(), Some("Drag"));
}

#[test]
fn another_program_may_change_the_file() {
    let (file, mut document) = open("outside");
    document.edit("Add", |list| {
        list.push(5);
        Ok(())
    });
    document.save().unwrap();
    assert_eq!(fs::read_to_string(&file.0).unwrap(), "1 2 3 5");
    assert!(!document.changed_outside() && !document.is_dirty());
    fs::write(&file.0, "4 8").unwrap();
    assert!(document.changed_outside());

    let mut h = Harness::new([500.0, 200.0], document, |ui, document| {
        document.watch(&ui.ctx().clone());
        document.banner(ui);
    });
    h.wait(1.5);
    h.click(Role::Button, "Read Again");
    assert_eq!(h.state.now(), &[4, 8]);
    assert!(!h.state.is_dirty() && !h.state.changed_outside());
    h.state.undo();
    assert_eq!(h.state.now(), &[1, 2, 3, 5]);
    h.wait(1.5);
    assert!(h.try_find(Role::Button, "Read Again").is_none());
}
