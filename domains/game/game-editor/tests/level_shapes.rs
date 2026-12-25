//! Clicking models by their real shape.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foundation::intersect::DRay;
use foundation::rng::Rng;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{LevelEditor, ModelShape, ModelShapes, Shapes, Viewport};
use live_link::level_document::{
    Asset, AssetKind, ComponentKind, Components, Content, Entity, LevelDocument, Model, Override,
    Prefab, PrefabInstance, PrefabNode, Terrain, prefab_child_id,
};
use viewport_tools::Side;

fn model(asset: &str) -> Components {
    Components {
        model: Some(Model {
            asset: asset.to_owned(),
            animation: None,
        }),
        ..Components::default()
    }
}

fn level(name: &str) -> LevelDocument {
    let mut level = LevelDocument::new(name);
    for asset in ["frame", "soon", "leaf", "glass"] {
        level.assets.insert(
            asset.to_owned(),
            Asset {
                kind: AssetKind::Model,
                path: format!("{asset}.glb"),
                bytes: 1,
                sha256: format!("{:064x}", asset.len()),
            },
        );
    }
    level
}

fn entity(components: Components, at: [f32; 3], scale: f32) -> Entity {
    let mut entity = Entity::new("it", components);
    entity.transform = Transform {
        translation: Vec3::from_array(at),
        scale: Vec3::splat(scale),
        ..Transform::IDENTITY
    };
    entity
}

/// A flat picture frame, 2 metres wide with a hole of 1 metre.
fn frame() -> ModelShape {
    let ring = |r: f32| [[-r, -r], [r, -r], [r, r], [-r, r]];
    let points: Vec<Vec3> = (ring(1.0).into_iter().chain(ring(0.5)))
        .map(|[x, y]| Vec3::new(x, y, 0.0))
        .collect();
    let sides = (0..4).flat_map(|i: u32| {
        let next = (i + 1) % 4;
        [[i, next, next + 4], [i, next + 4, i + 4]]
    });
    ModelShape::new(&points, &sides.collect::<Vec<_>>()).unwrap()
}

fn setup(entities: BTreeMap<u64, Entity>) -> (LevelEditor, Viewport, ModelShapes) {
    let mut level = level("shapes");
    level.entities = entities;
    let mut viewport = Viewport::default();
    viewport.resize([1000.0, 800.0]);
    viewport.camera.stand(Side::Front);
    let shapes = ModelShapes(BTreeMap::from([("frame".to_owned(), Arc::new(frame()))]));
    (LevelEditor::new(level).unwrap(), viewport, shapes)
}

fn under(
    viewport: &Viewport,
    editor: &LevelEditor,
    shapes: &ModelShapes,
    at: [f64; 3],
) -> Vec<u64> {
    let view = viewport.view().unwrap();
    viewport.under(editor, shapes, view.project(DVec3::from_array(at)).unwrap())
}

#[test]
fn a_click_through_a_hole_takes_what_is_behind() {
    let (editor, viewport, shapes) = setup(BTreeMap::from([
        (1, entity(model("frame"), [0.0, 0.0, 0.0], 1.0)),
        // Not loaded yet, so it counts as a box of one metre, here enlarged.
        (2, entity(model("soon"), [0.0, 0.0, -3.0], 4.0)),
    ]));
    assert_eq!(under(&viewport, &editor, &shapes, [0.0, 0.0, 0.0]), [2]);
    assert_eq!(
        under(&viewport, &editor, &shapes, [0.75, 0.0, 0.0]),
        [1, 2],
        "the frame itself, then what is behind"
    );
}

#[test]
fn size_and_place_of_the_object_count() {
    let (editor, viewport, shapes) = setup(BTreeMap::from([(
        1,
        entity(model("frame"), [2.0, 1.0, 0.0], 0.001),
    )]));
    let mut close = viewport;
    let all = close.frame(&editor, &shapes);
    assert!(all);
    let at = |x: f64| under(&close, &editor, &shapes, [2.0 + x, 1.0, 0.0]);
    assert_eq!(at(0.00075), [1]);
    assert_eq!(at(0.0), [] as [u64; 0]);
    assert_eq!(at(0.0011), [] as [u64; 0]);
}

#[test]
fn the_ground_hides_what_is_under_it() {
    let (mut editor, mut viewport, shapes) = setup(BTreeMap::from([
        (1, entity(model("frame"), [0.0, 2.0, 0.0], 1.0)),
        (2, entity(model("soon"), [0.0, -2.0, 0.0], 1.0)),
        // Resting exactly on the ground.
        (3, entity(model("soon"), [4.0, -0.5, 0.0], 1.0)),
    ]));
    viewport.camera.stand(Side::Top);
    let seen = |viewport: &Viewport, editor: &LevelEditor, x: f64| {
        under(viewport, editor, &shapes, [x, 0.0, 0.0])
    };
    assert_eq!(seen(&viewport, &editor, 0.0), [2]);
    editor
        .edit("ground", |tx| {
            *tx.terrain() = Some(Terrain::flat(64.0));
            Ok(())
        })
        .unwrap();
    assert_eq!(seen(&viewport, &editor, 0.0), [] as [u64; 0]);
    assert_eq!(seen(&viewport, &editor, 4.0), [3]);
}

#[test]
fn prefab_copies_show_their_own_models() {
    let mut level = level("copies");
    let node = |parent, asset: &str| PrefabNode {
        name: "part".to_owned(),
        parent,
        transform: Transform::IDENTITY,
        components: model(asset),
    };
    level.prefabs.insert(
        "door".to_owned(),
        Prefab {
            nodes: BTreeMap::from([(1, node(None, "frame")), (2, node(Some(1), "leaf"))]),
        },
    );
    let copy = |overrides| {
        let mut entity = entity(Components::default(), [0.0; 3], 1.0);
        entity.content = Content::Instance(PrefabInstance {
            prefab: "door".to_owned(),
            overrides,
        });
        entity
    };
    let changed = BTreeMap::from([
        (
            1,
            Override {
                remove: BTreeSet::from([ComponentKind::Model]),
                ..Override::default()
            },
        ),
        (
            2,
            Override {
                set: model("glass"),
                ..Override::default()
            },
        ),
    ]);
    level.entities = BTreeMap::from([
        (1, copy(BTreeMap::new())),
        (2, copy(changed)),
        (3, entity(Components::default(), [0.0; 3], 1.0)),
    ]);
    let editor = LevelEditor::new(level).unwrap();
    let shown = |id| editor.model(id).map(|model| model.asset.as_str());
    assert_eq!(shown(1), Some("frame"));
    assert_eq!(shown(prefab_child_id(1, 2)), Some("leaf"));
    assert_eq!(shown(2), None);
    assert_eq!(shown(prefab_child_id(2, 2)), Some("glass"));
    assert_eq!(shown(3), None);
    assert_eq!(shown(99), None);
    assert!(ModelShapes::default().bounds(&editor, 2).is_none());
}

#[test]
fn unusable_triangles_are_left_out() {
    let points = [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::splat(f32::NAN)];
    assert!(ModelShape::new(&points, &[[0, 1, 3], [0, 1, 9]]).is_none());
    let shape = ModelShape::new(&points, &[[0, 1, 3], [0, 1, 2]]).unwrap();
    assert_eq!(shape.bounds().max, DVec3::new(1.0, 1.0, 0.0));
}

#[test]
fn clicks_along_an_edge_do_not_slip_through() {
    // A flat plate from many triangles, with edges on whole and half numbers.
    let side = 41_u32;
    let points: Vec<Vec3> = (0..side * side)
        .map(|i| {
            Vec3::new(
                (i % side) as f32 * 0.5 - 10.0,
                (i / side) as f32 * 0.5 - 10.0,
                1.0,
            )
        })
        .collect();
    let cells = (0..side - 1).flat_map(|y| (0..side - 1).map(move |x| y * side + x));
    let triangles = cells.flat_map(|a| [[a, a + 1, a + side], [a + 1, a + side + 1, a + side]]);
    let plate = ModelShape::new(&points, &triangles.collect::<Vec<_>>()).unwrap();
    let mut rng = Rng::from_seed(7);
    for i in 0..20_000 {
        // Toward a point on an edge, a corner or a diagonal, often straight on.
        let whole = rng.range_f64(0.0, 38.0).floor() * 0.5 - 9.5;
        let free = rng.range_f64(-9.5, 9.5);
        let at = match i % 4 {
            0 => DVec3::new(whole, free, 1.0),
            1 => DVec3::new(free, whole, 1.0),
            2 => DVec3::new(whole, whole, 1.0),
            _ => DVec3::new(free, -free, 1.0),
        };
        let from = match i % 3 {
            0 => at + DVec3::Z * 20.0,
            1 => DVec3::new(at.x, 0.0, 30.0),
            _ => DVec3::new(rng.range_f64(-20.0, 20.0), 3.0, rng.range_f64(2.0, 90.0)),
        };
        let ray = DRay::new(from, (at - from).normalize());
        let t = plate
            .hit(ray)
            .unwrap_or_else(|| panic!("missed {at:?} from {from:?}"));
        assert!((ray.at(t) - at).length() < 1e-5, "{at:?} from {from:?}");
    }
}
