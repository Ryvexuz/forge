//! What somebody does, written down as a script that does the same again.

use std::fs;
use std::path::PathBuf;

use foundation::aabb::DAabb3;
use foundation::vec::DVec3;
use game_editor::commands::changes::{ask, change_components, together};
use game_editor::commands::{Desk, Step, call};
use game_editor::level_edit::{
    Brush, Button, Drawing, EditError, Keys, LevelEditor, NewPath, PathMarkKind, Shapes, Tool,
    Viewport,
};
use game_editor::session::Session;
use live_link::level_document::{GroundLayer, LevelDocument, Terrain};
use reflect::command::Loose;
use viewport_tools::{Axis, Handle, Mode, Side};

const NONE: Keys = Keys {
    shift: false,
    ctrl: false,
    alt: false,
};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let to = std::env::temp_dir().join(format!("forge-record-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&to);
        fs::create_dir_all(to.join("levels")).unwrap();
        Self(to.canonicalize().unwrap())
    }

    fn session(&self, level: &LevelDocument) -> Session {
        Session::create(&self.0.join("levels/new.bslevel"), level.clone()).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Every object is a cube of one metre.
struct Cubes;

impl Shapes for Cubes {
    fn bounds(&self, _: &LevelEditor, _: u64) -> Option<DAabb3> {
        Some(DAabb3::new(DVec3::splat(-0.5), DVec3::splat(0.5)))
    }
}

#[track_caller]
fn run(session: &mut Session, name: &str, inputs: impl Into<Loose>) -> Loose {
    let done = call(
        Session::table(),
        session,
        name,
        &inputs.into(),
        Step::default(),
    );
    done.unwrap_or_else(|problem| panic!("{name}: {problem}"))
}

fn made(answer: &Loose) -> u64 {
    answer.get("id").and_then(Loose::number).unwrap() as u64
}

fn view(from: Side, at: [f64; 3], far: f64) -> Viewport {
    let mut viewport = Viewport::default();
    viewport.resize([1000.0, 800.0]);
    viewport
        .camera
        .frame(DVec3::from_array(at), far, [1000.0, 800.0]);
    viewport.camera.stand(from);
    viewport
}

fn pixel(viewport: &Viewport, at: [f64; 3]) -> [f64; 2] {
    let view = viewport.view().unwrap();
    view.project(DVec3::from_array(at)).unwrap()
}

/// What the view does with the mouse in a window.
fn drag(viewport: &mut Viewport, session: &mut Session, from: [f64; 2], to: [f64; 2], keys: Keys) {
    let editor = &mut session.editor;
    viewport.moved(editor, from, keys);
    viewport.press(editor, Button::Primary, from, keys).unwrap();
    session.note_deeds(viewport.take_deeds());
    for i in 1..=5 {
        let part = |a: usize| from[a] + (to[a] - from[a]) * f64::from(i) / 5.0;
        viewport.moved(&mut session.editor, [part(0), part(1)], keys);
        viewport.tick(&mut session.editor, 0.016_700_3);
    }
    (viewport.release(&mut session.editor, &Cubes, Button::Primary)).unwrap();
    session.note_deeds(viewport.take_deeds());
}

/// Runs what was recorded on the level as it was before, and gives the script.
#[track_caller]
fn again(folder: &Folder, start: &LevelDocument, session: &mut Session) -> String {
    let answer = run(session, "script.record", [("on", false.into())]);
    let text = answer.get("text").and_then(Loose::text).unwrap().to_owned();
    let path = answer.get("path").and_then(Loose::text).unwrap().to_owned();
    assert_eq!(fs::read_to_string(folder.0.join(&path)).unwrap(), text);
    let mut other = folder.session(start);
    let done = call(
        Session::table(),
        &mut other,
        "script.run",
        &[("path", path.as_str().into())].into(),
        Step::default(),
    );
    if let Err(problem) = done {
        panic!("{problem}\n{text:.4000}");
    }
    let texts = [&session.editor, &other.editor].map(|e| e.level().to_text().unwrap());
    let mut lines = texts[0].lines().zip(texts[1].lines());
    if let Some((was, is)) = lines.find(|(a, b)| a != b) {
        panic!("{is:.300}\ninstead of {was:.300}\n{text:.4000}");
    }
    assert_eq!(
        *other.editor.level(),
        *session.editor.level(),
        "{text:.4000}"
    );
    text
}

#[test]
fn dragging_and_choosing_in_the_view_are_commands() {
    let folder = Folder::new("handles");
    let mut session = folder.session(&LevelDocument::new("New"));
    let mut ids = Vec::new();
    for x in [-3.0, 0.0, 3.0] {
        let at = [x, 0.0, 0.0];
        ids.push(made(&run(
            &mut session,
            "object.create",
            [("at", at.into())],
        )));
    }
    // One of them turns with what it hangs on, so that each goes to a place of its own.
    let turn = [
        ("ids", Loose::List(vec![(ids[2] as f64).into()])),
        ("turn", [0.0, 30.0, 0.0].into()),
    ];
    run(&mut session, "object.place", turn);
    let start = session.editor.level().clone();
    run(&mut session, "script.record", Loose::None);
    let mut viewport = view(Side::Front, [0.0; 3], 5.0);
    // A click, and then the handles of what it chose.
    let at = pixel(&viewport, [-3.2, 0.2, 0.5]);
    drag(&mut viewport, &mut session, at, at, NONE);
    assert!(session.editor.selection().iter().eq([&ids[0]]));
    for (mode, axis) in [
        (Mode::Move, Axis::X),
        (Mode::Rotate, Axis::Z),
        (Mode::Scale, Axis::Y),
    ] {
        viewport.gizmo.mode = mode;
        let handles = viewport.handles(&session.editor);
        let wanted = |shape: &&viewport_tools::Shape| match shape.handle {
            Handle::Axis(a) => a == axis,
            _ => false,
        };
        let shape = handles.iter().find(wanted).unwrap();
        let from = *shape.points.last().unwrap();
        let to = [from[0] + 47.0, from[1] - 33.0];
        let before = session.editor.level().clone();
        drag(&mut viewport, &mut session, from, to, NONE);
        assert_ne!(*session.editor.level(), before, "{mode:?}");
    }
    // A frame around all of them, and all of them at once.
    drag(
        &mut viewport,
        &mut session,
        [5.0, 5.0],
        [995.0, 795.0],
        NONE,
    );
    assert_eq!(session.editor.selection().len(), 3);
    viewport.gizmo.mode = Mode::Rotate;
    let handles = viewport.handles(&session.editor);
    let wheel = handles
        .iter()
        .find(|shape| shape.handle == Handle::Axis(Axis::Z));
    let from = wheel.unwrap().points[0];
    drag(
        &mut viewport,
        &mut session,
        from,
        [from[0] + 20.0, from[1] + 90.0],
        NONE,
    );
    // What was undone is not in the script, and what was done again is.
    assert!(session.editor.undo() && session.editor.undo());
    assert!(session.editor.redo() && session.editor.redo());
    run(&mut session, "object.create", [("name", "Never".into())]);
    assert!(session.editor.undo());
    session.editor.select(ids.iter().copied());
    let text = again(&folder, &start, &mut session);
    let count = |what: &str| text.matches(what).count();
    assert_eq!(count("object.place("), 3, "{text}");
    assert_eq!(count("object.place_each("), 1, "{text}");
    assert_eq!(count("object.choose("), 1, "{text}");
    assert_eq!(count("Never"), 0, "{text}");
    assert_eq!(text.lines().count(), 5, "{text}");
}

fn green() -> LevelDocument {
    let mut level = LevelDocument::new("Green");
    let mut ground = Terrain::flat(60.0);
    ground.layers = vec![GroundLayer::new("Grass"), GroundLayer::new("Rock")];
    level.terrain = Some(ground);
    level
}

#[test]
fn a_stroke_of_the_brush_is_one_command() {
    let folder = Folder::new("strokes");
    let start = green();
    let mut session = folder.session(&start);
    run(&mut session, "script.record", [("on", true.into())]);
    let mut viewport = view(Side::Top, [0.0; 3], 20.0);
    let brush = Brush {
        radius: 5.0,
        hardness: 0.9,
        ..Brush::default()
    };
    let shift = Keys {
        shift: true,
        ..NONE
    };
    let tools = [
        (Tool::Raise { rate: 60.0 }, NONE),
        (Tool::Raise { rate: 3.0 }, shift),
        (
            Tool::Noise {
                rate: 3.0,
                size: 4.0,
            },
            NONE,
        ),
        (
            Tool::Noise {
                rate: 3.0,
                size: 4.0,
            },
            shift,
        ),
        (Tool::Rain { rate: 40.0 }, NONE),
        (
            Tool::Slide {
                rate: 4.0,
                angle: 0.1,
            },
            NONE,
        ),
        (
            Tool::Flatten {
                rate: 4.0,
                height: None,
            },
            NONE,
        ),
        (
            Tool::Paint {
                layer: 1,
                rate: 40.0,
                amount: 0.8,
            },
            NONE,
        ),
        (Tool::Blend { rate: 40.0 }, NONE),
        (Tool::Smooth { rate: 4.0 }, NONE),
    ];
    for (tool, keys) in tools {
        viewport.sculpt = Some((brush, tool));
        let before = session.editor.level().clone();
        let steps = session.editor.undo_label().map(str::to_owned);
        drag(
            &mut viewport,
            &mut session,
            [380.0, 390.0],
            [600.0, 450.0],
            keys,
        );
        assert_ne!(*session.editor.level(), before, "{tool:?} after {steps:?}");
    }
    let text = again(&folder, &start, &mut session);
    assert_eq!(text.lines().count(), tools.len(), "{text}");
    assert_eq!(text.matches("ground.shape(").count(), tools.len());
}

#[test]
fn drawing_a_path_and_pulling_at_it_are_commands() {
    let folder = Folder::new("paths");
    let start = green();
    let mut session = folder.session(&start);
    run(&mut session, "script.record", [("on", true.into())]);
    let mut viewport = view(Side::Top, [0.0; 3], 20.0);
    viewport.drawing = Some(Drawing::new(NewPath::Road));
    for at in [
        [300.0, 300.0],
        [650.0, 320.0],
        [600.0, 600.0],
        [300.0, 300.0],
    ] {
        drag(&mut viewport, &mut session, at, at, NONE);
    }
    assert!(viewport.drawing.is_none());
    let id = *session.editor.selection().first().unwrap();
    assert!(session.editor.path(id).unwrap().closed);
    let mark = |viewport: &Viewport, session: &Session, kind, nth: usize| {
        let all = viewport.path_marks(&session.editor);
        all.iter()
            .filter(|mark| mark.kind == kind)
            .nth(nth)
            .unwrap()
            .at
    };
    // A point, one that is not there yet, and the handle of a bend.
    let at = mark(&viewport, &session, PathMarkKind::Point, 1);
    drag(
        &mut viewport,
        &mut session,
        at,
        [at[0] + 40.0, at[1] - 25.0],
        NONE,
    );
    let at = mark(&viewport, &session, PathMarkKind::Between, 1);
    drag(
        &mut viewport,
        &mut session,
        at,
        [at[0] + 33.0, at[1] + 21.0],
        NONE,
    );
    assert_eq!(session.editor.path(id).unwrap().points.len(), 4);
    let how = [
        ("points", Loose::List(vec![2.0.into()])),
        ("how", "handles".into()),
    ];
    run(&mut session, "path.bend", how);
    viewport.hold_points(id, [1].into());
    let at = mark(&viewport, &session, PathMarkKind::Bend, 1);
    drag(
        &mut viewport,
        &mut session,
        at,
        [at[0] + 15.0, at[1] + 35.0],
        NONE,
    );
    viewport.hold_points(id, [3].into());
    assert_eq!(viewport.remove_held_points(&mut session.editor), Ok(true));
    session.note_deeds(viewport.take_deeds());
    let text = again(&folder, &start, &mut session);
    for name in [
        "path.create(",
        "path.lengthen(",
        "path.close(",
        "path.move_points(",
        "path.insert(",
        "path.set_handle(",
        "path.remove_points(",
    ] {
        assert!(text.contains(name), "{name}: {text}");
    }
    // The script knows the path by what the first line gave.
    assert!(text.starts_with("local object_1 = path.create({"), "{text}");
    assert!(!text.contains("id = 1"), "{text}");
}

#[test]
fn sliders_groups_and_steps_without_a_command_are_written_down() {
    let folder = Folder::new("panels");
    let mut start = green();
    start.world.wind = [1.0, 0.0, 0.0];
    let mut session = folder.session(&start);
    run(&mut session, "script.record", [("on", true.into())]);
    let lamp = made(&run(
        &mut session,
        "object.create",
        [("light", Loose::from([("kind", "point".into())]))],
    ));
    // A slider that is dragged is one line in the end.
    for i in 1..=20 {
        let to = f64::from(i) * 0.5;
        let step = Step::live("Light", 77);
        let done = change_components(&mut session, step, &[lamp], |_, parts| {
            if let Some(light) = &mut parts.light {
                light.intensity = to as f32;
            }
        });
        done.unwrap();
    }
    // Several commands as one step, of which nothing stays if one fails.
    let all = |session: &mut Session, fails: bool| -> Result<(), EditError> {
        together(session, Step::once("Two"), |session| {
            let inputs = [("name", "Second".into()), ("parent", (lamp as f64).into())];
            ask(session, "object.create", inputs, Step::default())?;
            let id = if fails { 999.0 } else { lamp as f64 };
            let inputs = [("id", id.into()), ("name", "Lamp".into())];
            ask(session, "object.rename", inputs, Step::default()).map(drop)
        })
    };
    assert!(all(&mut session, true).is_err());
    all(&mut session, false).unwrap();
    // The editor itself, as code without a command would use it.
    let done = session.editor.edit("Wind", |tx| {
        tx.world().wind = [0.0, 0.0, 4.0];
        tx.entity(lamp)?.transform.translation.y = 2.5;
        Ok(())
    });
    done.unwrap();
    let made_by_script = [(
        "text",
        "object.create{name = 'By a script'} object.create{name = 'By a script'}".into(),
    )];
    run(&mut session, "script.run", made_by_script);
    let text = again(&folder, &start, &mut session);
    assert_eq!(text.matches("intensity").count(), 1, "{text}");
    assert_eq!(text.matches("Second").count(), 1, "{text}");
    assert!(text.contains("wind = {0, 0, 4}"), "{text}");
    assert!(text.contains("at = {0, 2.5, 0}"), "{text}");
    assert_eq!(text.matches("By a script").count(), 2, "{text}");
}
