//! Navigation in the editor: walkers, links and volumes, the handle at the far end of a link and
//! the surfaces that show, as a person uses them.

use std::time::{Duration, Instant};

use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{Button, Keys, LevelEditor, NavKind, Shapes, Viewport, WALKER_SIZE};
use game_editor::session::{NavShown, Session, SurfaceView};
use live_link::level_document::{
    Body, Collider, Components, Content, Entity, LevelDocument, Shape, Terrain,
};
use viewport_tools::Side;

const NONE: Keys = Keys {
    shift: false,
    ctrl: false,
    alt: false,
};

/// Nothing has a model.
struct NoModels;

impl Shapes for NoModels {
    fn bounds(&self, _: &LevelEditor, _: u64) -> Option<foundation::aabb::DAabb3> {
        None
    }
}

fn plain(name: &str) -> LevelDocument {
    let mut level = LevelDocument::new("Ground");
    level.terrain = Some(Terrain::flat(20.0));
    level
        .entities
        .insert(1, Entity::new(name, Components::default()));
    level
}

#[test]
fn a_walker_is_made_of_a_plain_object_in_one_step() {
    let mut editor = LevelEditor::new(plain("guard")).unwrap();
    let before = editor.level().clone();
    editor.select([1]);
    editor.add_navigation_part(NavKind::Walker).unwrap();
    assert_eq!(editor.level().world.navigation, [WALKER_SIZE]);
    assert!(editor.walker(1).is_some());
    let collider = editor.collider(1).expect("a body to move");
    assert!(matches!(collider.body, Body::Character { .. }));
    assert_eq!(
        collider.shape,
        Shape::Capsule {
            radius: WALKER_SIZE.radius,
            height: WALKER_SIZE.height
        }
    );
    assert!(editor.undo());
    assert_eq!(*editor.level(), before);
    assert_eq!(editor.undo_label(), None);

    // With a body that cannot walk, nothing changes, the level's navigation neither.
    let mut level = plain("crate");
    let Content::Own(parts) = &mut level.entities.get_mut(&1).unwrap().content else {
        unreachable!()
    };
    std::sync::Arc::make_mut(parts).collider =
        Some(Collider::new(Shape::Box([1.0; 3]), Body::Static));
    let mut editor = LevelEditor::new(level.clone()).unwrap();
    editor.select([1]);
    let refused = editor.add_navigation_part(NavKind::Walker);
    assert!(refused.unwrap_err().to_string().contains("walker"));
    assert_eq!(*editor.level(), level);
    assert_eq!(editor.undo_label(), None);
}

#[test]
fn a_link_leads_where_it_is_told_to_whatever_it_hangs_on() {
    let mut level = plain("stand");
    let parent = level.entities.get_mut(&1).unwrap();
    parent.transform = Transform::new(
        Vec3::new(2.0, 1.0, 0.0),
        foundation::quat::Quat::from_axis_angle(Vec3::Y, 1.0),
        Vec3::splat(2.0),
    );
    let mut editor = LevelEditor::new(level).unwrap();
    let id = editor.add_link(Vec3::new(1.0, 0.0, 1.0)).unwrap();
    editor.reparent_selected(Some(1)).unwrap();
    let start = editor.world_matrix(id).cols[3].truncate();

    let to = DVec3::new(-3.0, 0.5, 4.0);
    let before = editor.link_end(id).unwrap();
    editor.set_link_end(id, to, 7).unwrap();
    assert!((editor.link_end(id).unwrap() - to).length() < 1e-4);
    editor.set_link_end(id, to + DVec3::X, 7).unwrap();
    assert!((editor.link_end(id).unwrap() - to - DVec3::X).length() < 1e-4);
    assert_eq!(editor.world_matrix(id).cols[3].truncate(), start);
    // Both steps of the one token go at once.
    assert!(editor.undo());
    assert!((editor.link_end(id).unwrap() - before).length() < 1e-6);
}

#[test]
fn the_far_end_of_a_link_is_taken_hold_of_and_moved() {
    let mut editor = LevelEditor::new(plain("thing")).unwrap();
    let id = editor.add_link(Vec3::new(0.0, 0.0, 0.0)).unwrap();
    let mut viewport = Viewport::default();
    viewport.resize([1000.0, 800.0]);
    viewport.camera.stand(Side::Top);
    let pixel = |viewport: &Viewport, at: DVec3| viewport.view().unwrap().project(at).unwrap();
    let start = editor.world_matrix(id).cols[3].truncate();
    let end = editor.link_end(id).unwrap();

    let (at, held) = viewport.link_end_mark(&editor).unwrap();
    assert!(!held);
    assert_eq!(at, pixel(&viewport, end));
    let press = |viewport: &mut Viewport, editor: &mut LevelEditor, at| {
        viewport.press(editor, Button::Primary, at, NONE).unwrap();
    };
    let release = |viewport: &mut Viewport, editor: &mut LevelEditor| {
        viewport
            .release(editor, &NoModels, Button::Primary)
            .unwrap();
    };
    press(&mut viewport, &mut editor, at);
    release(&mut viewport, &mut editor);
    assert!(viewport.link_end_mark(&editor).unwrap().1);
    // The handles are at the end now, and take it along.
    assert!((viewport.target(&editor).unwrap().translation - end).length() < 1e-9);
    let step = editor.undo_label().map(str::to_owned);
    let grip = [at[0], at[1]];
    let to = [at[0] + 70.0, at[1] + 40.0];
    press(&mut viewport, &mut editor, grip);
    for part in [0.5, 1.0] {
        let here = [0, 1].map(|a| grip[a] + (to[a] - grip[a]) * part);
        viewport.moved(&mut editor, here, NONE);
    }
    release(&mut viewport, &mut editor);
    let moved = editor.link_end(id).unwrap();
    assert!((moved - end).length() > 0.2, "{moved:?}");
    assert_eq!(editor.world_matrix(id).cols[3].truncate(), start);
    assert_eq!(editor.undo_label(), Some("Move Link End"));
    assert!(editor.undo());
    assert!((editor.link_end(id).unwrap() - end).length() < 1e-6);
    assert_eq!(editor.undo_label().map(str::to_owned), step);

    // Escape gives a drag up.
    let (at, _) = viewport.link_end_mark(&editor).unwrap();
    press(&mut viewport, &mut editor, at);
    viewport.moved(&mut editor, [at[0] + 80.0, at[1]], NONE);
    assert!((editor.link_end(id).unwrap() - end).length() > 0.2);
    viewport.cancel(&mut editor);
    assert!((editor.link_end(id).unwrap() - end).length() < 1e-6);
    assert_eq!(editor.undo_label().map(str::to_owned), step);
}

/// Lets frames pass until the surfaces are as new as the level.
fn built<'a>(view: &'a mut SurfaceView, session: &Session) -> &'a NavShown {
    let end = Instant::now() + Duration::from_secs(60);
    view.update(session, 0, Vec3::ZERO);
    while view.pending() {
        assert!(Instant::now() < end, "the surfaces take too long");
        std::thread::sleep(Duration::from_millis(2));
        view.update(session, 0, Vec3::ZERO);
    }
    view.shown().expect("surfaces")
}

/// Whether there is floor to walk on over a place.
fn floor(shown: &NavShown, x: f32, z: f32) -> bool {
    shown.drawing.triangles.iter().any(|&([a, b, c], _)| {
        let side = |p: Vec3, q: Vec3| (q.x - p.x) * (z - p.z) - (q.z - p.z) * (x - p.x);
        let sides = [side(a, b), side(b, c), side(c, a)];
        let inside = sides.iter().all(|&s| s >= 0.0) || sides.iter().all(|&s| s <= 0.0);
        inside && a.y < 0.5
    })
}

#[test]
fn the_surfaces_follow_a_wall_that_is_moved_and_undone() {
    let folder = std::env::temp_dir().join(format!("forge-navigation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let mut level = plain("wall");
    level.world.navigation = vec![WALKER_SIZE];
    let wall = level.entities.get_mut(&1).unwrap();
    wall.transform.translation = Vec3::new(0.0, 1.5, 0.0);
    let Content::Own(parts) = &mut wall.content else {
        unreachable!()
    };
    std::sync::Arc::make_mut(parts).collider =
        Some(Collider::new(Shape::Box([2.0, 3.0, 2.0]), Body::Static));
    let mut session = Session::create(&folder.join("walls.bslevel"), level).unwrap();
    let mut view = SurfaceView::default();

    let shown = built(&mut view, &session);
    assert_eq!(shown.problem, None);
    assert!(shown.walkable);
    assert!(!floor(shown, 0.0, 0.0) && floor(shown, 5.0, 0.0));
    assert!(!shown.edges.is_empty());

    session.editor.select([1]);
    let mut at = session.editor.local(1).unwrap();
    at.translation.x = 5.0;
    session.editor.set_local(1, at).unwrap();
    let shown = built(&mut view, &session);
    assert!(floor(shown, 0.0, 0.0) && !floor(shown, 5.0, 0.0));

    session.editor.undo();
    let shown = built(&mut view, &session);
    assert!(!floor(shown, 0.0, 0.0) && floor(shown, 5.0, 0.0));

    // A volume that nobody can walk through, and then one of an area of its own.
    let id = session
        .editor
        .add_volume(Vec3::new(-5.0, 0.0, 0.0))
        .unwrap();
    let shown = built(&mut view, &session);
    assert!(!floor(shown, -5.0, 0.0));
    session
        .editor
        .edit("Area", |tx| {
            tx.world().nav_areas.insert("mud".to_owned(), 4.0);
            Ok(())
        })
        .unwrap();
    session
        .editor
        .change_components("Area", None, &[id], |_, parts| {
            if let Some(volume) = &mut parts.nav_volume {
                volume.area = Some("mud".to_owned());
            }
        })
        .unwrap();
    let shown = built(&mut view, &session);
    assert!(floor(shown, -5.0, 0.0));
    let mud = shown
        .areas
        .iter()
        .find(|(_, name)| name == "mud")
        .unwrap()
        .0;
    assert!(shown.drawing.triangles.iter().any(|&(_, area)| area == mud));
    let shapes = session.editor.navigation_shapes();
    assert_eq!(shapes.len(), 1);
    assert_eq!(shapes[0].area.as_deref(), Some("mud"));
    assert_eq!(shapes[0].lines.len(), 12);
    std::fs::remove_dir_all(&folder).unwrap();
}
