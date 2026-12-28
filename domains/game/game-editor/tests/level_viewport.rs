use std::collections::BTreeMap;

use foundation::aabb::DAabb3;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{Brush, Button, Keys, LevelEditor, Shapes, Tool, Viewport};
use live_link::level_document::{Components, Entity, LevelDocument, Terrain, prefab_child_id};
use viewport_tools::{Axis, Catch, Handle, Mode, Side};

const NONE: Keys = Keys {
    shift: false,
    ctrl: false,
    alt: false,
};
const SHIFT: Keys = Keys {
    shift: true,
    ..NONE
};

/// Every object is a cube of one metre, except those without a model.
struct Cubes(Vec<u64>);

impl Shapes for Cubes {
    fn bounds(&self, _: &LevelEditor, id: u64) -> Option<DAabb3> {
        (!self.0.contains(&id)).then(|| DAabb3::new(DVec3::splat(-0.5), DVec3::splat(0.5)))
    }
}

fn entity(name: &str, parent: Option<u64>, at: [f32; 3]) -> Entity {
    let mut entity = Entity::new(name, Components::default());
    entity.parent = parent;
    entity.transform = Transform {
        translation: Vec3::from_array(at),
        ..Transform::IDENTITY
    };
    entity
}

/// From the front: 1 left, 2 middle, 3 right, 4 behind 2, 5 on top of 3.
fn row() -> (LevelEditor, Viewport) {
    let mut level = LevelDocument::new("row");
    level.entities = BTreeMap::from([
        (1, entity("left", None, [-3.0, 0.0, 0.0])),
        (2, entity("middle", None, [0.0, 0.0, 0.0])),
        (3, entity("right", None, [3.0, 0.0, 0.0])),
        (4, entity("behind", None, [0.0, 0.0, -4.0])),
        (5, entity("top", Some(3), [0.0, 2.0, 0.0])),
    ]);
    let mut viewport = Viewport::default();
    viewport.resize([1000.0, 800.0]);
    viewport.camera.stand(Side::Front);
    (LevelEditor::new(level).unwrap(), viewport)
}

fn pixel(viewport: &Viewport, at: [f64; 3]) -> [f64; 2] {
    let view = viewport.view().unwrap();
    view.project(DVec3::from_array(at)).unwrap()
}

fn drag(
    viewport: &mut Viewport,
    editor: &mut LevelEditor,
    from: [f64; 2],
    to: [f64; 2],
    keys: Keys,
) {
    viewport.press(editor, Button::Primary, from, keys).unwrap();
    for i in 1..=8 {
        let part = |a: usize| from[a] + (to[a] - from[a]) * f64::from(i) / 8.0;
        viewport.moved(editor, [part(0), part(1)], keys);
    }
    viewport
        .release(editor, &Cubes(Vec::new()), Button::Primary)
        .unwrap();
}

fn click(viewport: &mut Viewport, editor: &mut LevelEditor, at: [f64; 2], keys: Keys) -> Vec<u64> {
    drag(viewport, editor, at, at, keys);
    editor.selection().iter().copied().collect()
}

#[test]
fn clicks_select_what_is_under_them() {
    let (mut editor, mut viewport) = row();
    let left = pixel(&viewport, [-3.2, 0.2, 0.5]);
    let right = pixel(&viewport, [3.2, 0.2, 0.5]);
    assert_eq!(click(&mut viewport, &mut editor, left, NONE), [1]);
    assert_eq!(click(&mut viewport, &mut editor, right, SHIFT), [1, 3]);
    assert_eq!(click(&mut viewport, &mut editor, left, SHIFT), [3]);
    // An empty place keeps the selection with Shift and clears it without.
    let empty = [20.0, 20.0];
    assert_eq!(click(&mut viewport, &mut editor, empty, SHIFT), [3]);
    assert!(click(&mut viewport, &mut editor, empty, NONE).is_empty());
    assert_eq!(editor.undo_label(), None);
}

#[test]
fn clicking_again_reaches_what_lies_behind() {
    let (mut editor, mut viewport) = row();
    viewport.gizmo.size = 20.0;
    // Beside the handles, so they do not take the click.
    let at = pixel(&viewport, [0.3, -0.3, 0.5]);
    assert_eq!(click(&mut viewport, &mut editor, at, NONE), [2]);
    assert_eq!(click(&mut viewport, &mut editor, at, NONE), [4]);
    assert_eq!(click(&mut viewport, &mut editor, at, NONE), [2]);
    // Elsewhere it starts at the front again.
    let near = [at[0] + 8.0, at[1]];
    assert_eq!(click(&mut viewport, &mut editor, near, NONE), [2]);
}

#[test]
fn a_prefab_copy_is_taken_whole_and_then_by_its_parts() {
    let (mut editor, mut viewport) = row();
    editor.make_prefab(3, "stack").unwrap();
    viewport.gizmo.size = 20.0;
    let top = prefab_child_id(
        3,
        *editor.level().prefabs["stack"].nodes.keys().last().unwrap(),
    );
    let at = pixel(&viewport, [3.3, 1.8, 0.5]);
    assert_eq!(viewport.under(&editor, &Cubes(Vec::new()), at), [top]);
    assert_eq!(click(&mut viewport, &mut editor, at, NONE), [3]);
    assert_eq!(click(&mut viewport, &mut editor, at, NONE), [top]);
}

#[test]
fn a_rectangle_selects_across_the_view() {
    let (mut editor, mut viewport) = row();
    let from = pixel(&viewport, [-4.5, 1.2, 0.5]);
    let to = pixel(&viewport, [0.1, -1.2, 0.5]);
    viewport
        .press(&mut editor, Button::Primary, from, NONE)
        .unwrap();
    viewport.moved(&mut editor, to, NONE);
    let shown = viewport.rectangle().unwrap();
    assert_eq!((shown.min(), shown.max()), (from, to));
    viewport
        .release(&mut editor, &Cubes(Vec::new()), Button::Primary)
        .unwrap();
    assert!(viewport.rectangle().is_none());
    assert!(editor.selection().iter().eq(&[1, 2, 4]));

    viewport.catch = Catch::Inside;
    drag(&mut viewport, &mut editor, from, to, NONE);
    assert!(editor.selection().iter().eq(&[1]));
    // Adding with Shift, and a copy counts only if all of it is inside.
    editor.make_prefab(3, "stack").unwrap();
    editor.select([1]);
    let from = pixel(&viewport, [2.0, 1.2, 0.5]);
    let low = pixel(&viewport, [4.5, -1.2, 0.5]);
    drag(&mut viewport, &mut editor, from, low, SHIFT);
    assert!(editor.selection().iter().eq(&[1]));
    let from = pixel(&viewport, [2.0, 3.2, 0.5]);
    drag(&mut viewport, &mut editor, from, low, SHIFT);
    assert!(editor.selection().iter().eq(&[1, 3]));
}

#[test]
fn icons_are_picked_before_models() {
    let (mut editor, mut viewport) = row();
    let shapes = Cubes(vec![4]);
    let at = pixel(&viewport, [0.0, 0.0, -4.0]);
    assert_eq!(
        viewport.under(&editor, &shapes, [at[0] + 10.0, at[1] - 10.0]),
        [4, 2]
    );
    assert_eq!(viewport.under(&editor, &shapes, [at[0] + 14.0, at[1]]), [2]);
    viewport
        .press(&mut editor, Button::Primary, at, NONE)
        .unwrap();
    viewport
        .release(&mut editor, &shapes, Button::Primary)
        .unwrap();
    assert!(editor.selection().iter().eq(&[4]));
}

#[test]
fn dragging_a_handle_moves_the_selection_in_one_step() {
    let (mut editor, mut viewport) = row();
    let first = editor.level().clone();
    editor.select([1, 3]);
    // The handles stand in the middle, at the origin.
    let target = viewport.target(&editor).unwrap();
    assert_eq!(target.translation, DVec3::ZERO);
    let from = pixel(&viewport, [0.8, 0.0, 0.0]);
    let to = pixel(&viewport, [2.13, 0.6, 0.0]);
    viewport.moved(&mut editor, from, NONE);
    assert_eq!(viewport.active_handle(), Some(Handle::Axis(Axis::X)));
    drag(&mut viewport, &mut editor, from, to, NONE);
    let x = |editor: &LevelEditor, id: u64| editor.world_matrix(id).cols[3].x;
    assert!((x(&editor, 1) + 1.67).abs() < 1e-5, "{}", x(&editor, 1));
    assert!((x(&editor, 3) - 4.33).abs() < 1e-5);
    assert!((x(&editor, 5) - 4.33).abs() < 1e-5);
    assert_eq!(editor.undo_label(), Some("Move"));
    assert!(editor.undo());
    assert_eq!(editor.level(), &first);
    assert_eq!(editor.undo_label(), None);

    // Ctrl snaps to the grid, here for one object off it.
    editor.select([1]);
    viewport.steps.distance = 0.5;
    let from = pixel(&viewport, [-2.2, 0.0, 0.0]);
    let to = pixel(&viewport, [-0.6, 0.0, 0.0]);
    let ctrl = Keys { ctrl: true, ..NONE };
    drag(&mut viewport, &mut editor, from, to, ctrl);
    assert!((x(&editor, 1) + 1.5).abs() < 1e-6, "{}", x(&editor, 1));
}

#[test]
fn giving_up_a_drag_puts_everything_back() {
    let (mut editor, mut viewport) = row();
    let first = editor.level().clone();
    editor.select([2]);
    viewport.gizmo.mode = Mode::Scale;
    let from = pixel(&viewport, [0.0, 0.8, 0.0]);
    viewport
        .press(&mut editor, Button::Primary, from, NONE)
        .unwrap();
    viewport.moved(&mut editor, [from[0], from[1] - 90.0], NONE);
    assert_ne!(editor.level(), &first);
    // The camera and the other buttons wait.
    let camera = viewport.camera;
    viewport.scroll(2.0, from);
    viewport
        .press(&mut editor, Button::Middle, from, NONE)
        .unwrap();
    assert_eq!(viewport.camera, camera);
    viewport.cancel(&mut editor);
    assert_eq!(editor.level(), &first);
    assert_eq!(editor.undo_label(), None);
    viewport
        .release(&mut editor, &Cubes(Vec::new()), Button::Primary)
        .unwrap();
    assert!(editor.selection().iter().eq(&[2]));
}

#[test]
fn the_other_buttons_move_the_camera() {
    let (mut editor, mut viewport) = row();
    let start = viewport.camera;
    let alt = Keys { alt: true, ..NONE };
    for (button, keys, pivot_stays, eye_stays) in [
        (Button::Primary, alt, true, false),
        (Button::Middle, NONE, false, false),
        (Button::Secondary, NONE, false, true),
    ] {
        viewport.camera = start;
        viewport
            .press(&mut editor, button, [500.0, 400.0], keys)
            .unwrap();
        assert_eq!(viewport.flying(), button == Button::Secondary);
        viewport.moved(&mut editor, [560.0, 430.0], keys);
        viewport
            .release(&mut editor, &Cubes(Vec::new()), button)
            .unwrap();
        let moved = |a: DVec3, b: DVec3| (a - b).length() > 1e-6;
        assert_eq!(moved(viewport.camera.pivot, start.pivot), !pivot_stays);
        assert_eq!(moved(viewport.camera.eye(), start.eye()), !eye_stays);
        assert!(!viewport.flying());
    }
    assert!(editor.selection().is_empty());
}

fn ground(size: f32) -> Terrain {
    Terrain {
        size,
        height_scale: 1.0,
        surface: "grass".into(),
        heightfield: None,
        stamps: Vec::new(),
        layers: Vec::new(),
        plants: Vec::new(),
        clearings: Vec::new(),
        mix: None,
        file: None,
        land: None,
    }
}

#[test]
fn framing_shows_the_selection_with_its_children() {
    let (mut editor, mut viewport) = row();
    let cubes = Cubes(Vec::new());
    editor.select([3]);
    assert!(viewport.frame(&editor, &cubes));
    assert!((viewport.camera.pivot - DVec3::new(3.0, 1.0, 0.0)).length() < 1e-9);
    editor.select([]);
    assert!(viewport.frame(&editor, &cubes));
    let whole = viewport.camera.distance();
    for corner in [[-3.5, -0.5, 0.5], [3.5, 2.5, 0.5], [0.0, 0.0, -4.5]] {
        let at = pixel(&viewport, corner);
        assert!((0.0..1000.0).contains(&at[0]) && (0.0..800.0).contains(&at[1]));
    }
    editor.select([1]);
    viewport.frame(&editor, &cubes);
    assert!(viewport.camera.distance() < whole / 2.0);
    let empty = LevelDocument::new("empty");
    let ground = LevelEditor::new(LevelDocument {
        terrain: Some(ground(300.0)),
        ..empty.clone()
    });
    let ground = ground.unwrap();
    let empty = LevelEditor::new(empty).unwrap();
    assert!(!viewport.frame(&empty, &cubes));
    // The ground and lakes take room as well.
    assert!(viewport.frame(&ground, &cubes));
    for corner in [[-150.0, 0.0, -150.0], [150.0, 0.0, 150.0]] {
        let at = pixel(&viewport, corner);
        assert!((0.0..1000.0).contains(&at[0]) && (0.0..800.0).contains(&at[1]));
    }
}

#[test]
fn a_brush_shapes_the_ground_under_the_mouse() {
    let (mut editor, mut viewport) = row();
    viewport.camera.orbit([0.0, 120.0]);
    viewport.sculpt = Some((
        Brush {
            radius: 2.0,
            ..Brush::default()
        },
        Tool::Raise { rate: 1.0 },
    ));
    let centre = [500.0, 400.0];
    let primary = Button::Primary;
    // Without terrain there is nothing to shape, and the user hears why.
    assert!(viewport.press(&mut editor, primary, centre, NONE).is_err());
    assert_eq!(viewport.tick(&mut editor, 0.1), None);
    editor
        .edit("Terrain", |tx| {
            *tx.terrain() = Some(ground(40.0));
            Ok(())
        })
        .unwrap();
    let flat = editor.level().clone();
    viewport.moved(&mut editor, centre, NONE);
    assert!(viewport.handles(&editor).is_empty());
    let (at, ring) = viewport.brush_ring(&editor).unwrap();
    assert!((at - viewport.camera.pivot).length() < 1e-6);
    assert!(ring.iter().all(|p| ((*p - at).length() - 2.0).abs() < 1e-6));

    let mut hold = |keys: Keys| {
        viewport.press(&mut editor, primary, centre, keys).unwrap();
        for _ in 0..10 {
            assert!(viewport.tick(&mut editor, 0.05).is_some());
        }
        let shown = editor.ground_at([[at.x, at.z]])[0].y;
        viewport
            .release(&mut editor, &Cubes(Vec::new()), primary)
            .unwrap();
        assert_eq!(editor.ground_at([[at.x, at.z]])[0].y, shown);
        (shown, editor.undo_label().unwrap().to_owned())
    };
    // The brush creeps towards the camera as the ground rises to meet it.
    let (up, label) = hold(NONE);
    assert!((0.3..=0.5).contains(&up) && label == "Raise Ground", "{up}");
    let ctrl = Keys { ctrl: true, ..NONE };
    let (smooth, label) = hold(ctrl);
    assert!(smooth < up && smooth > 0.0 && label == "Smooth Ground");
    let (down, label) = hold(SHIFT);
    assert!(down < smooth - 0.2 && label == "Lower Ground");
    assert!(editor.undo() && editor.undo());

    viewport.press(&mut editor, primary, centre, NONE).unwrap();
    viewport.tick(&mut editor, 0.5);
    viewport.cancel(&mut editor);
    assert!(!editor.stroking());
    assert_eq!(editor.ground_at([[at.x, at.z]])[0].y, up);
    assert!(editor.undo());
    assert_eq!(editor.level(), &flat);
}
