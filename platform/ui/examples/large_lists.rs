//! Measures a tree of 100,000 rows, a table of 1,000,000 rows and a grid of
//! 100,000 pictures.
//!
//! ```text
//! cargo build --release -p studio-ui --example large_lists
//! ```
//!
//! Each number is the whole frame on one thread: input, layout, the
//! accessibility tree and turning shapes into triangles. Drawing the triangles
//! is not part of it. The times are for a window of 1920 by 1080 points.

use std::borrow::Cow;
use std::cell::Cell;
use std::cmp::Ordering;
use std::time::{Duration, Instant};

use studio_ui::controls::grid::{Grid, GridSource, GridState, Picture};
use studio_ui::controls::table::{Column, Table, TableSource, TableState};
use studio_ui::controls::tree::{Tree, TreeSource, TreeState};
use studio_ui::egui::{Event, MouseWheelSource, MouseWheelUnit, RawInput, TouchPhase};
use studio_ui::{
    Context, Icon, Key, Modifiers, PointerButton, Rect, TextureId, Theme, Ui, pos2, vec2,
};

const TREE_ROWS: usize = 100_000;
const TABLE_ROWS: usize = 1_000_000;
const FOLDER: usize = 50;

/// 2,000 groups of 49 objects.
struct Scene {
    names: Vec<String>,
}

impl TreeSource for Scene {
    type Key = u32;

    fn revision(&self) -> u64 {
        1
    }
    fn children(&self, parent: Option<u32>, out: &mut Vec<u32>) {
        match parent {
            None => out.extend((0..self.names.len() as u32).step_by(FOLDER)),
            Some(group) => out.extend(group + 1..group + FOLDER as u32),
        }
    }
    fn has_children(&self, key: u32) -> bool {
        (key as usize).is_multiple_of(FOLDER)
    }
    fn parent(&self, key: u32) -> Option<u32> {
        let group = key - key % FOLDER as u32;
        (group != key).then_some(group)
    }
    fn contains(&self, key: u32) -> bool {
        (key as usize) < self.names.len()
    }
    fn label(&self, key: u32) -> Cow<'_, str> {
        self.names[key as usize].as_str().into()
    }
    fn icon(&self, key: u32) -> Option<Icon> {
        Some(if self.has_children(key) {
            Icon::Folder
        } else {
            Icon::Mesh
        })
    }
}

struct Files {
    names: Vec<String>,
    sizes: Vec<u64>,
}

impl TableSource for Files {
    fn revision(&self) -> u64 {
        1
    }
    fn row_count(&self) -> usize {
        self.names.len()
    }
    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        match column {
            0 => self.names[row].as_str().into(),
            1 => format!("{:.1} MB", self.sizes[row] as f64 / 1e6).into(),
            2 => ["Image", "Mesh", "Sound", "Clip"][row % 4].into(),
            _ => format!("{:02}.{:02}.2026", row % 28 + 1, row % 12 + 1).into(),
        }
    }
    fn compare(&self, a: usize, b: usize, column: usize) -> Ordering {
        match column {
            0 => self.names[a].cmp(&self.names[b]),
            1 => self.sizes[a].cmp(&self.sizes[b]),
            _ => self.cell(a, column).cmp(&self.cell(b, column)),
        }
    }
    fn icon(&self, _: usize) -> Option<Icon> {
        Some(Icon::File)
    }
}

struct Runner {
    ctx: Context,
    time: f64,
}

impl Runner {
    fn new() -> Self {
        let ctx = Context::default();
        studio_ui::install(&ctx, Theme::Dark);
        Self { ctx, time: 0.0 }
    }

    fn frame(&mut self, events: Vec<Event>, app: &mut dyn FnMut(&mut Ui)) -> Duration {
        self.time += 1.0 / 60.0;
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))),
            time: Some(self.time),
            focused: true,
            events,
            ..RawInput::default()
        };
        let start = Instant::now();
        let output = self.ctx.run_ui(raw, |ui| app(ui));
        let triangles = self
            .ctx
            .tessellate(output.shapes.clone(), output.pixels_per_point);
        std::hint::black_box(&triangles);
        let took = start.elapsed();
        output.drop_without_applying_deltas();
        took
    }

    /// Runs the frames and prints the middle one and the slowest.
    fn measure(
        &mut self,
        what: &str,
        frames: usize,
        mut events: impl FnMut(usize) -> Vec<Event>,
        app: &mut dyn FnMut(&mut Ui),
    ) {
        report(
            what,
            (0..frames).map(|i| self.frame(events(i), app)).collect(),
        );
    }
}

fn report(what: &str, mut times: Vec<Duration>) {
    times.sort();
    println!(
        "  {what:<34} median {:>8.3} ms   slowest {:>8.3} ms",
        ms(times[times.len() / 2]),
        ms(times[times.len() - 1]),
    );
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

fn key(key: Key, modifiers: Modifiers) -> Vec<Event> {
    let press = |pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    };
    vec![
        Event::ModifiersChanged(modifiers),
        press(true),
        press(false),
        Event::ModifiersChanged(Modifiers::NONE),
    ]
}

fn wheel(lines: f32) -> Vec<Event> {
    vec![Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, -lines),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    }]
}

fn click(x: f32, y: f32) -> Vec<Event> {
    let pos = pos2(x, y);
    let button = |pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    vec![Event::PointerMoved(pos), button(true), button(false)]
}

fn main() {
    let scene = Scene {
        names: (0..TREE_ROWS)
            .map(|row| {
                if row % FOLDER == 0 {
                    format!("Group {:04}", row / FOLDER)
                } else {
                    format!("Object {row:06}")
                }
            })
            .collect(),
    };
    let mut tree = TreeState::default();
    let mut runner = Runner::new();
    println!("Tree, {TREE_ROWS} rows, all groups open");
    for group in (0..TREE_ROWS as u32).step_by(FOLDER) {
        tree.set_expanded(group, true);
    }
    let mut app = |ui: &mut Ui| {
        let _ = Tree::new("Scene").show(ui, &mut tree, &scene);
    };
    runner.measure("first frame", 1, |_| Vec::new(), &mut app);
    runner.frame(click(200.0, 200.0), &mut app);
    runner.measure("at rest", 200, |_| Vec::new(), &mut app);
    runner.measure("wheel", 200, |_| wheel(3.0), &mut app);
    runner.measure(
        "Page Down",
        200,
        |_| key(Key::PageDown, Modifiers::NONE),
        &mut app,
    );
    runner.measure(
        "to the end and back",
        20,
        |i| {
            let to = if i.is_multiple_of(2) {
                Key::End
            } else {
                Key::Home
            };
            key(to, Modifiers::NONE)
        },
        &mut app,
    );
    runner.measure(
        "close and open a group",
        20,
        |i| {
            let to = if i % 2 == 0 {
                Key::ArrowLeft
            } else {
                Key::ArrowRight
            };
            key(to, Modifiers::NONE)
        },
        &mut app,
    );
    runner.measure(
        "select all",
        5,
        |_| key(Key::A, Modifiers::COMMAND),
        &mut app,
    );
    runner.measure("at rest, all selected", 100, |_| Vec::new(), &mut app);
    runner.measure(
        "type a name from the start",
        10,
        |_| {
            let mut events = key(Key::Home, Modifiers::NONE);
            events.push(Event::Text("Object 099999".into()));
            events
        },
        &mut app,
    );
    assert_eq!(tree.row_count(), TREE_ROWS);

    let files = Files {
        names: (0..TABLE_ROWS)
            .map(|row| format!("asset_{:07}", row * 7919 % TABLE_ROWS))
            .collect(),
        sizes: (0..TABLE_ROWS)
            .map(|row| (row as u64 * 1_000_003) % 400_000_000)
            .collect(),
    };
    let columns = [
        Column::new("Name", 500.0),
        Column::number("Size", 200.0),
        Column::new("Type", 200.0),
        Column::new("Changed", 200.0),
    ];
    let mut table = TableState::default();
    let mut runner = Runner::new();
    println!("Table, {TABLE_ROWS} rows, 4 columns");
    let mut app = |ui: &mut Ui| {
        let _ = Table::new("Files", &columns).show(ui, &mut table, &files);
    };
    runner.measure("first frame", 1, |_| Vec::new(), &mut app);
    runner.frame(click(200.0, 200.0), &mut app);
    runner.measure("at rest", 200, |_| Vec::new(), &mut app);
    runner.measure("wheel", 200, |_| wheel(3.0), &mut app);
    runner.measure(
        "Page Down",
        200,
        |_| key(Key::PageDown, Modifiers::NONE),
        &mut app,
    );
    runner.measure(
        "to the end and back",
        20,
        |i| {
            let to = if i.is_multiple_of(2) {
                Key::End
            } else {
                Key::Home
            };
            key(to, Modifiers::NONE)
        },
        &mut app,
    );
    runner.measure(
        "select all",
        5,
        |_| key(Key::A, Modifiers::COMMAND),
        &mut app,
    );
    // Sorting takes several frames, and none of them may take long.
    for (name, x) in [("name", 100.0), ("size", 600.0), ("type", 800.0)] {
        let sorting = Cell::new(true);
        let mut times = Vec::new();
        while sorting.get() {
            let events = if times.is_empty() {
                click(x, 14.0)
            } else {
                Vec::new()
            };
            times.push(runner.frame(events, &mut |ui| {
                let _ = Table::new("Files", &columns).show(ui, &mut table, &files);
                sorting.set(table.is_sorting());
            }));
        }
        report(&format!("sort by {name}, {} frames", times.len()), times);
    }
    let mut app = |ui: &mut Ui| {
        let _ = Table::new("Files", &columns).show(ui, &mut table, &files);
    };
    runner.measure("wheel, sorted", 200, |_| wheel(3.0), &mut app);
    runner.measure(
        "type a name that is not there",
        40,
        |i| match i {
            0 => vec![Event::Text("x".into())],
            _ => Vec::new(),
        },
        &mut app,
    );
    runner.measure(
        "pull a rectangle, scrolling",
        300,
        |i| match i {
            0 => press(true, 900.0, 300.0),
            299 => press(false, 900.0, 1079.0),
            _ => vec![Event::PointerMoved(pos2(900.0, 1079.0 - (i % 2) as f32))],
        },
        &mut app,
    );
    assert!(table.selection.len() > 100, "{}", table.selection.len());
    assert_eq!(table.sort.map(|sort| sort.column), Some(2), "the click hit");

    let pictures = Pictures {
        names: (0..PICTURES)
            .map(|item| format!("asset {item:06}"))
            .collect(),
    };
    let mut runner = Runner::new();
    for size in [96.0, 48.0] {
        println!("Grid, {PICTURES} pictures of {size} points");
        let mut grid = GridState::with_size(size);
        let mut app = |ui: &mut Ui| {
            let _ = Grid::new("Assets").show(ui, &mut grid, &pictures);
        };
        runner.measure("first frame", 1, |_| Vec::new(), &mut app);
        runner.frame(click(200.0, 50.0), &mut app);
        runner.measure("at rest", 200, |_| Vec::new(), &mut app);
        runner.measure("wheel", 200, |_| wheel(3.0), &mut app);
        let ends = |i: usize| {
            let to = if i.is_multiple_of(2) {
                Key::End
            } else {
                Key::Home
            };
            key(to, Modifiers::NONE)
        };
        runner.measure("to the end and back", 20, ends, &mut app);
        let all = |_| key(Key::A, Modifiers::COMMAND);
        runner.measure("select all", 5, all, &mut app);
        let ends = |i: usize| {
            let to = if i.is_multiple_of(2) {
                Key::End
            } else {
                Key::Home
            };
            key(to, Modifiers::SHIFT)
        };
        runner.measure("Shift+End and Shift+Home", 20, ends, &mut app);
        runner.measure(
            "type a name from the start",
            20,
            |i| {
                let mut events = Vec::new();
                // Once: more letters within a second would go on with the word.
                if i == 0 {
                    events = key(Key::Home, Modifiers::NONE);
                    events.push(Event::Text("asset 099999".into()));
                }
                events
            },
            &mut app,
        );
        assert_eq!(grid.cursor(), Some(PICTURES - 1), "it was found");
    }
}

const PICTURES: usize = 100_000;

struct Pictures {
    names: Vec<String>,
}

impl GridSource for Pictures {
    fn count(&self) -> usize {
        self.names.len()
    }
    fn label(&self, item: usize) -> Cow<'_, str> {
        self.names[item].as_str().into()
    }
    fn picture(&self, item: usize) -> Picture {
        // The texture does not matter here: only triangles are made.
        match item % 4 {
            0 => Picture::Loading,
            1 => Picture::None,
            _ => Picture::Ready(TextureId::User(1), vec2(128.0, 72.0)),
        }
    }
}

fn press(pressed: bool, x: f32, y: f32) -> Vec<Event> {
    let pos = pos2(x, y);
    vec![
        Event::PointerMoved(pos),
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        },
    ]
}
