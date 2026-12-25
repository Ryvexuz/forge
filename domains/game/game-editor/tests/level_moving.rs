//! Joints and vehicles in the editor: making them, copying them, and prefabs of them.

use foundation::aabb::DAabb3;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{LevelEditor, MarkOptions, Role, Shapes};
use live_link::level_document::{
    Body, Collider, Components, Entity, Guide, Joint, JointKind, LevelDocument, Shape,
    prefab_child_id,
};

/// What is called a wheel is 80 cm high, and nothing else has a model.
struct Wheels;

impl Shapes for Wheels {
    fn bounds(&self, editor: &LevelEditor, id: u64) -> Option<DAabb3> {
        let wheel = editor.name(id)?.to_lowercase().contains("wheel");
        let half = DVec3::new(0.1, 0.4, 0.4);
        wheel.then_some(DAabb3::new(-half, half))
    }
}

fn thing(name: &str, at: [f32; 3], body: Option<Body>) -> Entity {
    let parts = Components {
        collider: body.map(|body| Collider::new(Shape::Box([1.0; 3]), body)),
        ..Components::default()
    };
    let mut entity = Entity::new(name, parts);
    entity.transform.translation = Vec3::from_array(at);
    entity
}

fn editor(things: impl IntoIterator<Item = Entity>) -> LevelEditor {
    let mut level = LevelDocument::new("Moving");
    level.entities.extend((1..).zip(things));
    LevelEditor::new(level).unwrap()
}

const FALLS: Option<Body> = Some(Body::Dynamic { mass: 5.0 });

#[test]
fn two_selected_things_are_joined_in_one_step() {
    let mut editor = editor([
        thing("Lamp", [0.0, 3.0, 0.0], FALLS),
        thing("Beam", [0.0, 5.0, 0.0], Some(Body::Static)),
        thing("Bare", [2.0, 0.0, 0.0], None),
        thing("Marker", [4.0, 0.0, 0.0], None),
    ]);
    let before = editor.level().clone();
    editor.select([1, 2]);
    editor.join_selected(&Wheels).unwrap();
    // What falls hangs on what does not, whichever came first.
    assert_eq!(editor.joint(1).unwrap().to, Some(2));
    assert!(editor.joint(2).is_none());
    assert_eq!(editor.collider(2), before.entities[&2].own_collider());
    editor.undo();
    assert_eq!(*editor.level(), before);

    editor.select([3, 4]);
    editor.join_selected(&Wheels).unwrap();
    assert_eq!(editor.joint(4).unwrap().to, Some(3));
    let body = |id| editor.collider(id).map(|collider| collider.body);
    assert_eq!(body(3), Some(Body::Static));
    assert!(matches!(body(4), Some(Body::Dynamic { .. })));
    editor.undo();
    assert_eq!(*editor.level(), before);

    editor.select([1]);
    editor.join_selected(&Wheels).unwrap();
    assert_eq!(*editor.joint(1).unwrap(), Joint::new(JointKind::Fixed));
}

trait Own {
    fn own_collider(&self) -> Option<&Collider>;
}

impl Own for Entity {
    fn own_collider(&self) -> Option<&Collider> {
        match &self.content {
            live_link::level_document::Content::Own(parts) => parts.collider.as_ref(),
            live_link::level_document::Content::Instance(_) => None,
        }
    }
}

/// A chain of three: the last hangs on the second, the second on the first.
fn chain() -> LevelEditor {
    let mut editor = editor([
        thing("Hook", [0.0, 5.0, 0.0], Some(Body::Static)),
        thing("Upper", [0.0, 4.0, 0.0], FALLS),
        thing("Lower", [0.0, 3.0, 0.0], FALLS),
    ]);
    editor
        .change_components("Join", None, &[2, 3], |id, parts| {
            parts.joint = Some(Joint {
                to: Some(id - 1),
                ..Joint::new(JointKind::Ball(None))
            });
        })
        .unwrap();
    editor
}

#[test]
fn copies_hang_on_copies_and_nothing_hangs_on_what_is_gone() {
    let mut editor = chain();
    editor.select([2, 3]);
    let copies = editor.duplicate_selected().unwrap();
    let to = |editor: &LevelEditor, id| editor.joint(id).and_then(|joint| joint.to);
    // The hook was not copied, so both upper ones hang on it.
    assert_eq!(to(&editor, copies[0]), Some(1));
    assert_eq!(to(&editor, copies[1]), Some(copies[0]));
    assert_eq!(to(&editor, 3), Some(2));
    editor.select([2]);
    let before = editor.level().clone();
    assert_eq!(editor.delete_selected().unwrap(), 1);
    assert!(editor.joint(3).is_none());
    assert_eq!(to(&editor, copies[1]), Some(copies[0]));
    editor.undo();
    assert_eq!(*editor.level(), before);
}

#[test]
fn prefabs_keep_their_joints_and_copies_those_that_leave_them() {
    let mut editor = chain();
    editor.select([2, 3]);
    let group = editor.group_selected("Chain").unwrap();
    editor.make_prefab(group, "chain").unwrap();
    let ids = [2, 3].map(|node| prefab_child_id(group, node));
    let to = |editor: &LevelEditor, id| editor.joint(id).and_then(|joint| joint.to);
    let shown = |editor: &LevelEditor, id| editor.components(id).unwrap().joint.clone();
    assert_eq!(to(&editor, ids[0]), Some(1));
    assert_eq!(shown(&editor, ids[1]).unwrap().to, Some(ids[0]));
    let prefab = &editor.level().prefabs["chain"];
    let inside: Vec<_> = prefab.nodes.values().map(|n| &n.components.joint).collect();
    assert!(inside[1].is_none(), "a prefab knows nothing of the hook");
    assert_eq!(inside[2].as_ref().unwrap().to, Some(2));
    let text = editor.level().to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&text).unwrap(), *editor.level());

    // Another copy hangs on the same hook, and in itself.
    editor.select([group]);
    let copy = editor.duplicate_selected().unwrap()[0];
    let copied = [2, 3].map(|node| prefab_child_id(copy, node));
    assert_eq!(to(&editor, copied[0]), Some(1));
    assert_eq!(shown(&editor, copied[1]).unwrap().to, Some(copied[0]));

    editor.unpack_prefab(copy).unwrap();
    let plain: Vec<u64> = (editor.objects())
        .filter(|&id| editor.parent(id) == Some(copy))
        .collect();
    assert_eq!(to(&editor, plain[0]), Some(1));
    assert_eq!(to(&editor, plain[1]), Some(plain[0]));
    editor.select([1]);
    editor.delete_selected().unwrap();
    assert!(editor.joint(ids[0]).is_none() && editor.joint(plain[0]).is_none());
    assert_eq!(to(&editor, plain[1]), Some(plain[0]));
}

#[test]
fn a_box_becomes_a_car_and_what_is_called_a_wheel_one() {
    let mut editor = editor([thing("Box", [0.0, 1.0, 0.0], None)]);
    let before = editor.level().clone();
    editor.select([1]);
    editor.make_vehicles(&Wheels).unwrap();
    assert!(editor.vehicle(1).is_some());
    let wheels: Vec<u64> = editor.objects().filter(|&id| id != 1).collect();
    assert_eq!(wheels.len(), 4);
    for &id in &wheels {
        let wheel = editor.wheel(id).unwrap();
        let front = editor.local(id).unwrap().translation.z < 0.0;
        assert_eq!((wheel.steered, wheel.driven), (front, !front));
        assert!((wheel.radius - 0.35).abs() < 1e-6);
    }
    editor.undo();
    assert_eq!(*editor.level(), before);

    // With wheels of its own, which had a shape for physics.
    let place = |name: &str, x, z| {
        let mut wheel = thing(name, [x, -0.3, z], Some(Body::Static));
        wheel.parent = Some(1);
        wheel
    };
    let mut editor = self::editor([
        thing("Kart", [0.0, 1.0, 0.0], FALLS),
        place("wheel.001", -0.6, 0.9),
        place("Wheel.002", 0.6, 0.9),
        place("Front wheel", 0.0, 0.1),
        place("Seat", 0.0, 0.0),
    ]);
    editor.select([1]);
    editor.make_vehicles(&Wheels).unwrap();
    let steered = |id| editor.wheel(id).map(|wheel| (wheel.steered, wheel.radius));
    assert_eq!(steered(2), Some((false, 0.4)));
    assert_eq!(steered(3), Some((false, 0.4)));
    assert_eq!(steered(4), Some((true, 0.4)));
    assert_eq!(steered(5), None);
    assert!(editor.collider(2).is_none() && editor.collider(5).is_some());
    assert_eq!(editor.collider(1).unwrap().body, FALLS.unwrap());
    editor.remove_vehicles().unwrap();
    assert!(editor.vehicle(1).is_none() && editor.wheel(2).is_none());
}

#[test]
fn a_joint_is_drawn_where_it_moves() {
    let mut editor = editor([thing("Door", [2.0, 1.0, 0.0], FALLS)]);
    editor.select([1]);
    let mut lines = |kind: JointKind| {
        editor
            .change_components("Join", None, &[1], |_, parts| {
                parts.joint = Some(Joint {
                    at: [-0.5, 0.0, 0.0],
                    ..Joint::new(kind)
                });
            })
            .unwrap();
        let marks = editor.marks(&Wheels, MarkOptions::default());
        let mark = marks.lines.into_iter().find(|m| m.role == Role::Moving);
        mark.unwrap().lines
    };
    let guide = |axis, low, high| Guide {
        limits: Some([low, high]),
        ..Guide::new(axis)
    };
    let hinge = lines(JointKind::Hinge(guide([0.0, 1.0, 0.0], -90.0, 0.0)));
    // It opens to the right as seen from above, from where it is to the viewer.
    let ends = [DVec3::new(2.0, 1.0, 0.0), DVec3::new(1.5, 1.0, 0.5)];
    let near = |lines: &[[DVec3; 2]], at: DVec3| {
        (lines.iter().flatten()).any(|point| (*point - at).length() < 1e-6)
    };
    assert!(ends.iter().all(|&end| near(&hinge, end)), "{hinge:?}");
    assert!(!near(&hinge, DVec3::new(1.5, 1.0, -0.5)));
    let slider = lines(JointKind::Slider(guide([0.0, 1.0, 0.0], 0.0, 4.0)));
    assert!(near(&slider, DVec3::new(2.0, 5.0, 0.0)));
    for kind in [
        JointKind::Fixed,
        JointKind::Ball(None),
        JointKind::Rope {
            end: [0.0, 3.0, 0.0],
            length: None,
        },
        JointKind::Spring {
            end: [-0.5, 0.0, 0.0],
            length: Some(1.0),
            hertz: 1.0,
            damping: 0.2,
        },
        JointKind::Hinge(Guide::new([1.0, 0.0, 0.0])),
        JointKind::Slider(Guide::new([1.0, 0.0, 0.0])),
    ] {
        assert!(lines(kind).iter().flatten().all(|p| p.is_finite()));
    }
}
