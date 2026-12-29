//! Paths in the editor: drawing them, changing their points with the mouse, the ground with roads
//! in it, and what stands along them.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use foundation::intersect::DRay;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{
    Button, Drawing, Icon, Keys, LevelEditor, NewPath, PathMark, PathMarkKind, Role, Shapes,
    Viewport,
};
use game_editor::session::Session;
use live_link::level::TerrainHeightfield;
use live_link::level_document::{
    Bend, Components, Entity, InRow, LevelDocument, Lies, PathRow, Prefab, PrefabNode, Rides,
    Terrain,
};
use viewport_tools::Side;

const NONE: Keys = Keys {
    shift: false,
    ctrl: false,
    alt: false,
};
const SHIFT: Keys = Keys {
    shift: true,
    ..NONE
};

/// Nothing has a model.
struct NoModels;

impl Shapes for NoModels {
    fn bounds(&self, _: &LevelEditor, _: u64) -> Option<foundation::aabb::DAabb3> {
        None
    }
}

/// Ground of 80 metres that goes up towards +X, a tenth of a metre with every metre.
fn sloped() -> LevelDocument {
    let mut level = LevelDocument::new("Ground");
    let mut terrain = Terrain::flat(80.0);
    let side = 41;
    terrain.heightfield = Some(TerrainHeightfield {
        ncols: side,
        nrows: side,
        heights: (0..side * side)
            .map(|i| ((i % side) as f32 * 2.0 - 40.0) * 0.1)
            .collect(),
    });
    level.terrain = Some(terrain);
    level
}

fn above(level: LevelDocument) -> (LevelEditor, Viewport) {
    let mut viewport = Viewport::default();
    viewport.resize([1000.0, 800.0]);
    viewport.camera.stand(Side::Top);
    viewport.camera.frame(DVec3::ZERO, 20.0, [1000.0, 800.0]);
    (LevelEditor::new(level).unwrap(), viewport)
}

fn pixel(viewport: &Viewport, at: DVec3) -> [f64; 2] {
    viewport.view().unwrap().project(at).unwrap()
}

fn click(viewport: &mut Viewport, editor: &mut LevelEditor, at: [f64; 2], keys: Keys) {
    viewport.moved(editor, at, keys);
    viewport.press(editor, Button::Primary, at, keys).unwrap();
    (viewport.release(editor, &NoModels, Button::Primary)).unwrap();
}

fn drag(viewport: &mut Viewport, editor: &mut LevelEditor, from: [f64; 2], to: [f64; 2]) {
    viewport.press(editor, Button::Primary, from, NONE).unwrap();
    for part in [0.3, 0.7, 1.0] {
        let here = [0, 1].map(|a| from[a] + (to[a] - from[a]) * part);
        viewport.moved(editor, here, NONE);
    }
    (viewport.release(editor, &NoModels, Button::Primary)).unwrap();
}

fn marks(viewport: &Viewport, editor: &LevelEditor, kind: PathMarkKind) -> Vec<PathMark> {
    let all = viewport.path_marks(editor).into_iter();
    all.filter(|mark| mark.kind == kind).collect()
}

fn near(a: DVec3, b: DVec3, off: f64) {
    assert!((a - b).length() < off, "{a:?} is not {b:?}");
}

/// Draws a path over places of the ground, and ends that.
fn drawn(
    editor: &mut LevelEditor,
    viewport: &mut Viewport,
    kind: NewPath,
    places: &[[f64; 2]],
) -> u64 {
    viewport.drawing = Some(Drawing::new(kind));
    for &place in places {
        let at = editor.stored_ground_at([place])[0];
        let at = pixel(viewport, at);
        click(viewport, editor, at, NONE);
    }
    viewport.escape(editor);
    assert_eq!(viewport.drawing, None);
    let &id = editor.selection().first().expect("the path is selected");
    id
}

#[test]
fn a_path_is_drawn_on_the_ground_click_by_click() {
    let (mut editor, mut viewport) = above(sloped());
    let before = editor.level().clone();
    let places = [[-10.0, 0.0], [0.0, 6.0], [10.0, 0.0]];
    let id = drawn(&mut editor, &mut viewport, NewPath::Plain, &places);
    let points = editor.path_points(id);
    assert_eq!(points.len(), 3);
    for (point, [x, z]) in points.iter().zip(places) {
        near(*point, DVec3::new(x, x * 0.1, z), 0.05);
    }
    assert_eq!(editor.icon(id), Icon::Path);

    // Every click is a step. The first two make the path.
    assert_eq!(editor.undo_label(), Some("Add Point"));
    editor.undo();
    assert_eq!(editor.path_points(id).len(), 2);
    editor.undo();
    assert_eq!(*editor.level(), before);
    editor.redo();
    editor.redo();

    // Drawing goes on at the end, and a click on the first point closes it.
    viewport.drawing = Some(Drawing::onwards(id));
    let next = pixel(&viewport, DVec3::new(0.0, 0.0, -8.0));
    viewport.moved(&mut editor, next, NONE);
    let [from, to] = viewport.draft(&editor, &NoModels).unwrap();
    near(from, points[2], 1e-9);
    near(to, DVec3::new(0.0, 0.0, -8.0), 0.05);
    click(&mut viewport, &mut editor, next, NONE);
    let first = pixel(&viewport, points[0]);
    click(&mut viewport, &mut editor, first, NONE);
    assert_eq!(viewport.drawing, None);
    let path = editor.path(id).unwrap();
    assert!(path.closed && path.points.len() == 4);
}

#[test]
fn points_are_moved_inserted_and_removed_with_the_mouse() {
    let (mut editor, mut viewport) = above(sloped());
    let places = [[-12.0, 0.0], [0.0, 0.0], [12.0, 0.0]];
    let id = drawn(&mut editor, &mut viewport, NewPath::Plain, &places);
    let points = marks(&viewport, &editor, PathMarkKind::Point);
    assert_eq!(points.len(), 3);
    assert!(points.iter().all(|mark| !mark.held));

    // A point pulled along stays on the ground, and the whole way is one step.
    let to = pixel(&viewport, DVec3::new(6.0, 0.6, 9.0));
    drag(&mut viewport, &mut editor, points[1].at, to);
    near(editor.path_points(id)[1], DVec3::new(6.0, 0.6, 9.0), 0.1);
    assert_eq!(editor.undo_label(), Some("Move Point"));
    editor.undo();
    near(editor.path_points(id)[1], DVec3::ZERO, 0.05);
    assert_eq!(editor.undo_label(), Some("Add Point"));

    // Held, it has the handles. An arrow moves it one way only.
    let (held, chosen) = viewport.held_points(&editor).unwrap();
    assert_eq!((held, chosen), (id, &BTreeSet::from([1])));
    near(
        viewport.target(&editor).unwrap().translation,
        DVec3::ZERO,
        0.05,
    );
    let grip = [points[1].at[0] + 50.0, points[1].at[1]];
    drag(
        &mut viewport,
        &mut editor,
        grip,
        [grip[0] + 60.0, grip[1] + 35.0],
    );
    let moved = editor.path_points(id)[1];
    assert!(moved.x > 1.0, "{moved:?}");
    assert!(moved.z.abs() < 1e-4, "{moved:?}");
    editor.undo();

    // The mark between two points makes another one there.
    let between = marks(&viewport, &editor, PathMarkKind::Between);
    assert_eq!(between.len(), 2);
    click(&mut viewport, &mut editor, between[1].at, NONE);
    assert_eq!(editor.path_points(id).len(), 4);
    near(editor.path_points(id)[2], DVec3::new(6.0, 0.6, 0.0), 0.1);
    assert_eq!(viewport.held_points(&editor).unwrap().1, &[2].into());

    // Several points move together.
    let points = marks(&viewport, &editor, PathMarkKind::Point);
    click(&mut viewport, &mut editor, points[0].at, SHIFT);
    assert_eq!(viewport.held_points(&editor).unwrap().1, &[0, 2].into());
    let before = editor.path_points(id);
    let from = points[0].at;
    drag(&mut viewport, &mut editor, from, [from[0], from[1] + 80.0]);
    let after = editor.path_points(id);
    let by = after[0] - before[0];
    assert!(by.length() > 1.0);
    near(after[2] - before[2], by, 1e-3);
    assert_eq!([after[1], after[3]], [before[1], before[3]]);

    // And go together, but never so many that no path is left.
    assert_eq!(viewport.remove_held_points(&mut editor), Ok(true));
    assert_eq!(editor.path_points(id), [before[1], before[3]]);
    assert_eq!(viewport.remove_held_points(&mut editor), Ok(false));
    viewport.hold_points(id, [0].into());
    assert!(viewport.remove_held_points(&mut editor).is_err());
    assert_eq!(editor.path_points(id).len(), 2);

    // Escape takes a drag back, and then puts the point down.
    let (at, before) = (
        marks(&viewport, &editor, PathMarkKind::Point)[0].at,
        editor.path_points(id),
    );
    let label = editor.undo_label().map(str::to_owned);
    viewport
        .press(&mut editor, Button::Primary, at, NONE)
        .unwrap();
    viewport.moved(&mut editor, [at[0] + 90.0, at[1] + 40.0], NONE);
    assert_ne!(editor.path_points(id), before);
    viewport.escape(&mut editor);
    assert_eq!(editor.path_points(id), before);
    assert_eq!(editor.undo_label().map(str::to_owned), label);
    assert!(viewport.held_points(&editor).is_some());
    viewport.escape(&mut editor);
    assert!(viewport.held_points(&editor).is_none());
}

#[test]
fn handles_begin_where_the_path_is_and_turn_together() {
    let (mut editor, mut viewport) = above(sloped());
    let places = [[-12.0, 0.0], [0.0, 8.0], [12.0, 0.0], [24.0, 8.0]];
    let id = drawn(&mut editor, &mut viewport, NewPath::Plain, &places);
    let along = |editor: &LevelEditor| {
        let way = editor.way(id).unwrap();
        [0.2, 0.5, 0.8].map(|part| way.spot(way.length() * part).at)
    };
    let before = along(&editor);
    let own = Bend::Handles {
        before: [0.0; 3],
        after: [0.0; 3],
    };
    let points: BTreeSet<usize> = [1].into();
    editor.bend_path(id, &points, own, None).unwrap();
    for (a, b) in along(&editor).into_iter().zip(before) {
        near(a, b, 1e-3);
    }

    // They only show while their point is held.
    assert_eq!(marks(&viewport, &editor, PathMarkKind::Bend).len(), 0);
    viewport.hold_points(id, points);
    let bends = marks(&viewport, &editor, PathMarkKind::Bend);
    assert_eq!(bends.len(), 2);
    let middle = editor.path_points(id)[1];
    let [old, _] = editor.path_handles(id, 1).unwrap();
    let to = pixel(&viewport, middle + DVec3::new(0.0, 0.0, 5.0));
    drag(&mut viewport, &mut editor, bends[1].at, to);
    let [one, other] = editor.path_handles(id, 1).unwrap();
    near(other - middle, DVec3::new(0.0, 0.0, 5.0), 0.3);
    let back = (one - middle).normalize();
    near(back, (middle - other).normalize(), 1e-3);
    assert!(((one - middle).length() - (old - middle).length()).abs() < 1e-3);
    assert_eq!(editor.undo_label(), Some("Bend Path"));

    // A corner has none.
    editor
        .bend_path(id, &[1].into(), Bend::Corner, None)
        .unwrap();
    assert_eq!(editor.path_handles(id, 1), None);
}

#[test]
fn a_path_below_a_turned_and_stretched_object_is_changed_where_it_shows() {
    let mut level = sloped();
    let mut stand = Entity::new("Stand", Components::default());
    stand.transform = Transform::new(
        Vec3::new(3.0, 1.0, -2.0),
        Quat::from_axis_angle(Vec3::Y, 0.8),
        Vec3::new(2.0, 1.0, 0.5),
    );
    level.entities.insert(1, stand);
    let mut editor = LevelEditor::new(level).unwrap();
    let through = [[0.0, 1.0, 0.0], [5.0, 1.0, 0.0], [9.0, 2.0, 4.0]].map(DVec3::from_array);
    let id = editor.add_path(NewPath::Plain, &through).unwrap();
    editor.reparent_selected(Some(1)).unwrap();
    for (point, wanted) in editor.path_points(id).iter().zip(through) {
        near(*point, wanted, 1e-4);
    }
    let start = editor.path(id).unwrap().clone();
    let by = DVec3::new(1.0, 2.0, -3.0);
    editor
        .move_path_points(id, &[1].into(), &start, by, 5)
        .unwrap();
    near(editor.path_points(id)[1], through[1] + by, 1e-4);
    editor
        .lengthen_path(id, DVec3::new(0.0, 3.0, 12.0))
        .unwrap();
    near(editor.path_points(id)[3], DVec3::new(0.0, 3.0, 12.0), 1e-4);

    let middle = editor.way(id).unwrap().spot(4.0).at;
    let point = editor.insert_path_point(id, 4.0).unwrap();
    near(editor.path_points(id)[point], middle, 1e-4);

    editor.drop_path_points(id, &[0].into()).unwrap();
    near(editor.path_points(id)[0], DVec3::ZERO, 1e-3);

    let (points, length) = (editor.path_points(id), editor.way(id).unwrap().length());
    editor.turn_path_around(id).unwrap();
    let mut turned = editor.path_points(id);
    turned.reverse();
    assert_eq!(turned, points);
    assert!((editor.way(id).unwrap().length() - length).abs() < 1e-3);
}

#[test]
fn the_ground_shows_with_its_roads_and_stays_as_it_was_made() {
    let (mut editor, mut viewport) = above(sloped());
    let stored = editor.level().terrain.clone();
    let bare = editor.shown_ground().unwrap();
    assert_eq!(Some(&*bare), stored.as_ref());

    // Level across a slope of ten in a hundred.
    let id = drawn(
        &mut editor,
        &mut viewport,
        NewPath::Road,
        &[[8.0, -20.0], [8.0, 20.0]],
    );
    let road = editor.path(id).unwrap().road.clone().unwrap();
    assert_eq!(road.lies, Lies::Shape(4.0));
    assert_eq!(editor.level().terrain, stored);
    let heights = |editor: &LevelEditor| {
        let places = [[7.0, 0.0], [9.0, 0.0], [-10.0, 0.0]];
        editor
            .ground_at(places)
            .into_iter()
            .map(|at| at.y)
            .collect::<Vec<_>>()
    };
    let [left, right, far] = heights(&editor)[..] else {
        unreachable!()
    };
    assert!((left - right).abs() < 0.02, "{left} and {right}");
    assert!((0.7..0.81).contains(&left), "{left}");
    assert!((far + 1.0).abs() < 1e-3);
    // Rays meet it there, too.
    let down = DRay::new(DVec3::new(9.0, 50.0, 0.0), DVec3::new(0.0, -1.0, 0.0));
    let hit = editor.ground_under(down).unwrap();
    assert!((hit.y - right).abs() < 1e-3);
    assert!((editor.stored_ground_under(down).unwrap().y - 0.9).abs() < 1e-3);

    // The same one for as long as nothing changes about it.
    let shown = editor.shown_ground().unwrap();
    let other = Entity::new("Other", Components::default());
    editor.add(other).unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &shown,
        &editor.shown_ground().unwrap()
    ));

    // It follows the road while that is dragged, and closes behind it.
    editor.select([id]);
    assert!(editor.begin_drag());
    editor.drag_to(&viewport_tools::Change::Move(DVec3::new(-18.0, 0.0, 0.0)));
    let [left, right, far] = heights(&editor)[..] else {
        unreachable!()
    };
    assert!((left - 0.7).abs() < 1e-3 && (right - 0.9).abs() < 1e-3);
    assert!((0.7..0.81).contains(&far), "{far}");
    editor.cancel_drag();
    assert_eq!(editor.shown_ground().unwrap(), shown);
}

#[test]
fn what_goes_along_a_path_follows_it_through_copies_and_deletion() {
    let mut editor = LevelEditor::new(sloped()).unwrap();
    let through = [DVec3::ZERO, DVec3::new(10.0, 0.0, 0.0)];
    let path = editor.add_path(NewPath::Plain, &through).unwrap();
    let cart = Components {
        rides: Some(Rides::new(path, 2.0)),
        ..Components::default()
    };
    let cart = editor.add(Entity::new("Cart", cart)).unwrap();
    editor.select([path, cart]);
    let copies = editor.duplicate_selected().unwrap();
    let rides = |editor: &LevelEditor, id| editor.rides(id).map(|rides| rides.path);
    assert_eq!(rides(&editor, copies[1]), Some(copies[0]));
    assert_eq!(rides(&editor, cart), Some(path));

    // Its path shows with it.
    editor.select([cart]);
    let marks = editor.marks(&NoModels, Default::default());
    let lines = marks.lines.iter().find(|mark| mark.role == Role::Path);
    assert!(lines.is_some_and(|mark| mark.id == cart && !mark.lines.is_empty()));

    // Together in a prefab, a copy of that has both.
    editor.select([path, cart]);
    let group = editor.group_selected("Line").unwrap();
    editor.make_prefab(group, "line").unwrap();
    let other = editor.place_prefab("line", Transform::IDENTITY).unwrap();
    let parts: Vec<u64> = editor
        .objects()
        .filter(|&id| editor.instance_of(id) == Some(other))
        .collect();
    let line = parts.iter().find(|&&id| editor.path(id).is_some()).unwrap();
    let cart = parts
        .iter()
        .find(|&&id| editor.rides(id).is_some())
        .unwrap();
    let all = editor.level().resolve().unwrap();
    let resolved = all.iter().find(|entity| entity.id == *cart).unwrap();
    assert_eq!(resolved.components.rides.as_ref().unwrap().path, *line);

    // Without the path nothing goes along it.
    editor.select([copies[0]]);
    assert_eq!(editor.delete_selected(), Ok(1));
    assert_eq!(editor.rides(copies[1]), None);
}

/// Lets frames pass until what is along the paths is as new as the level.
fn made(session: &mut Session) {
    let end = Instant::now() + Duration::from_secs(60);
    session.update();
    while session.laying() || session.loading() > 0 {
        assert!(Instant::now() < end, "the paths take too long");
        std::thread::sleep(Duration::from_millis(2));
        session.update();
    }
}

#[test]
fn roads_and_rows_show_and_a_click_on_them_takes_the_path() {
    let folder = std::env::temp_dir().join(format!("forge-paths-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let mut level = sloped();
    let lamp = Components {
        light: Some(live_link::level_document::Light {
            kind: live_link::level_document::LightKind::Point { range: 5.0 },
            color: [1.0; 3],
            intensity: 2.0,
            size: live_link::level_document::Light::SIZE,
            shadows: false,
        }),
        ..Components::default()
    };
    let node = PrefabNode {
        name: "Lamp".to_owned(),
        parent: None,
        transform: Transform::IDENTITY,
        components: lamp.into(),
    };
    let lamp = Prefab {
        nodes: [(1, node)].into(),
    };
    level.prefabs.insert("lamp".to_owned(), lamp);
    let mut session = Session::create(&folder.join("roads.bslevel"), level).unwrap();
    made(&mut session);
    assert!(session.editor.laid().things.is_empty());

    let through = [[-20.0, 1.0, 4.0], [20.0, 1.0, 4.0]].map(DVec3::from_array);
    let id = session.editor.add_path(NewPath::Road, &through).unwrap();
    let change = |session: &mut Session, change: &dyn Fn(&mut live_link::level_document::Path)| {
        let editor = &mut session.editor;
        let done = editor.change_components("Path", None, &[id], |_, parts| {
            change(parts.path.as_mut().unwrap());
        });
        done.unwrap();
    };
    change(&mut session, &|path| {
        let mut row = PathRow::new(InRow::Prefab("lamp".to_owned()), 10.0);
        (row.side, row.up) = (3.0, 4.0);
        path.rows.push(row);
    });
    made(&mut session);
    assert_eq!(session.path_problems(), Vec::<String>::new());
    let laid = session.editor.laid().clone();
    let lamps: Vec<_> = laid.things.iter().filter(|t| t.light.is_some()).collect();
    assert_eq!(lamps.len(), 5);
    let pieces: Vec<_> = laid.things.iter().filter(|t| t.model.is_some()).collect();
    assert_eq!(pieces.len(), 2);
    for piece in &pieces {
        let name = piece.model.as_ref().unwrap();
        assert!(session.models().any(|(known, _)| known == name), "{name}");
    }

    // They are in the picture.
    let mut viewport = Viewport::default();
    viewport.resize([1000.0, 800.0]);
    viewport
        .camera
        .frame(DVec3::new(0.0, 1.0, 4.0), 15.0, [1000.0, 800.0]);
    let view = viewport.view().unwrap();
    let picture = session.editor.picture(&view).unwrap();
    assert_eq!((picture.models.len(), picture.lights.len()), (2, 5));

    // A click on the road takes the path, although nothing of it is where the click is.
    session.editor.select([]);
    let at = view.project(DVec3::new(9.0, 1.0, 4.0)).unwrap();
    assert_eq!(viewport.under(&session.editor, session.shapes(), at), [id]);
    let on = session.surface(&viewport, at).unwrap();
    near(on, DVec3::new(9.0, 1.0, 4.0), 0.05);

    // Another change makes only what it is about: the road is the same one.
    let road = laid.models.clone();
    let other = [[-20.0, 5.0, -9.0], [0.0, 5.0, -9.0]].map(DVec3::from_array);
    let other = session.editor.add_path(NewPath::Road, &other).unwrap();
    let free = |_, parts: &mut Components| {
        let path = parts.path.as_mut().unwrap();
        path.road.as_mut().unwrap().lies = Lies::Free;
    };
    session
        .editor
        .change_components("Free", None, &[other], free)
        .unwrap();
    made(&mut session);
    let now = session.editor.laid();
    assert_eq!(now.models.len(), 3);
    for (name, model) in &road {
        assert!(std::sync::Arc::ptr_eq(&now.models[name], model), "{name}");
    }

    session.editor.select([id, other]);
    session.editor.delete_selected().unwrap();
    made(&mut session);
    assert!(session.editor.laid().things.is_empty());
    let _ = std::fs::remove_dir_all(&folder);
}
