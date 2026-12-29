//! Changing objects of a level and parts of prefab copies through one call.

use std::collections::{BTreeMap, BTreeSet};

use foundation::rng::Rng;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_editor::level_edit::LevelEditor;
use live_link::level_document::{
    Asset, AssetKind, Body, Collider, Components, Content, Entity, LevelDocument, Light, LightKind,
    Script, Shape, Value, prefab_child_id,
};

fn pick(rng: &mut Rng, most: u64) -> u64 {
    rng.next_u64() % most
}

fn values(rng: &mut Rng, ids: &[u64]) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    for key in ["speed", "goal", "label"] {
        match pick(rng, 4) {
            0 => map.insert(key.into(), Value::Number(pick(rng, 3) as f64)),
            1 => map.insert(
                key.into(),
                Value::Entity(ids[pick(rng, ids.len() as u64) as usize]),
            ),
            2 => map.insert(key.into(), Value::Bool(pick(rng, 2) == 0)),
            _ => None,
        };
    }
    map
}

fn some(rng: &mut Rng, ids: &[u64]) -> Components {
    let mut parts = Components::default();
    if pick(rng, 2) == 0 {
        parts.light = Some(Light {
            kind: LightKind::Point {
                range: 1.0 + pick(rng, 3) as f32,
            },
            color: [1.0; 3],
            intensity: 2.0,
            size: Light::SIZE,
            shadows: false,
        });
    }
    if pick(rng, 2) == 0 {
        let radius = 1.0 + pick(rng, 2) as f32;
        parts.collider = Some(Collider::new(Shape::Sphere { radius }, Body::Static));
    }
    if pick(rng, 2) == 0 {
        parts.spawn = Some(["player", "enemy"][pick(rng, 2) as usize].into());
    }
    if pick(rng, 3) > 0 {
        parts.script = Some(Script {
            asset: ["walk", "talk"][pick(rng, 2) as usize].into(),
            params: values(rng, ids),
        });
    }
    let tags = ["red", "blue", "green"].into_iter();
    parts.tags = tags
        .filter(|_| pick(rng, 2) == 0)
        .map(String::from)
        .collect();
    parts.properties = values(rng, ids);
    parts
}

/// 1 is a cart with a lamp (2), 3 stands beside it. 1 becomes a prefab, 4 is
/// another copy of it.
fn carts(rng: &mut Rng) -> LevelEditor {
    let mut level = LevelDocument::new("carts");
    for name in ["walk", "talk"] {
        let script = Asset {
            kind: AssetKind::Script,
            path: format!("scripts/{name}.luau"),
            sha256: "0".repeat(64),
            bytes: 1,
        };
        level.assets.insert(name.into(), script);
    }
    for (id, name, parent) in [(1, "Cart", None), (2, "Lamp", Some(1)), (3, "Post", None)] {
        let mut entity = Entity::new(name, some(rng, &[1, 2, 3]));
        entity.parent = parent;
        level.entities.insert(id, entity);
    }
    let mut editor = LevelEditor::new(level).unwrap();
    editor.make_prefab(1, "cart").unwrap();
    editor.place_prefab("cart", Transform::IDENTITY).unwrap();
    editor
}

#[test]
fn any_change_to_any_object_gives_exactly_what_was_asked() {
    let mut rng = Rng::from_seed(3);
    for _ in 0..200 {
        let mut editor = carts(&mut rng);
        let ids: Vec<u64> = editor.objects().collect();
        assert_eq!(ids.len(), 5);
        for _ in 0..6 {
            let id = ids[pick(&mut rng, 5) as usize];
            let wanted = some(&mut rng, &ids);
            let before = editor.level().clone();
            let others = |editor: &LevelEditor| -> Vec<Components> {
                let others = ids.iter().filter(|&&other| other != id);
                others
                    .map(|&id| editor.components(id).unwrap().into_owned())
                    .collect()
            };
            let rest = others(&editor);
            let revision = editor.revision();
            editor
                .change_components("Change", None, &[id], |_, parts| *parts = wanted.clone())
                .unwrap();
            assert_eq!(*editor.components(id).unwrap(), wanted);
            assert_eq!(others(&editor), rest, "nothing else changes");
            // The game sees the same.
            let all = editor.level().resolve().unwrap();
            let seen = all.iter().find(|entity| entity.id == id).unwrap();
            assert_eq!(*seen.components, wanted);
            if *editor.level() != before {
                assert_ne!(editor.revision(), revision);
                let after = editor.level().clone();
                assert!(editor.undo());
                assert_eq!(*editor.level(), before);
                assert!(editor.redo());
                assert_eq!(*editor.level(), after);
            }
        }
    }
}

#[test]
fn going_back_to_the_prefab_leaves_no_change_behind() {
    let mut editor = carts(&mut Rng::from_seed(9));
    let copy = 4;
    let lamp = prefab_child_id(copy, 2);
    let clean = editor.level().clone();
    let original = editor.components(lamp).unwrap().into_owned();
    let tag = |editor: &mut LevelEditor, on: bool| {
        let change = |_: u64, parts: &mut Components| {
            if on {
                parts.tags.insert("mine".into());
            } else {
                parts.tags.remove("mine");
            }
        };
        editor
            .change_components("Tag", Some(5), &[lamp], change)
            .unwrap();
    };
    tag(&mut editor, true);
    let Content::Instance(instance) = &editor.level().entities[&copy].content else {
        panic!("a copy");
    };
    assert_eq!(
        instance.overrides[&2].set.tags,
        BTreeSet::from(["mine".into()])
    );
    tag(&mut editor, false);
    assert_eq!(*editor.components(lamp).unwrap(), original);
    assert_eq!(*editor.level(), clean);
    // Both had one token, so they are one step.
    editor.undo();
    assert_eq!(*editor.level(), clean);
}

#[test]
fn several_objects_change_in_one_step_or_not_at_all() {
    let mut editor = carts(&mut Rng::from_seed(1));
    let lamp = prefab_child_id(4, 2);
    let first = editor.level().clone();
    let all = [3, 4, lamp];
    editor
        .change_places("Move", None, &all, |id, at| {
            at.translation.y += if id == 3 { 1.0 } else { 2.0 };
        })
        .unwrap();
    let height = |editor: &LevelEditor, id| editor.local(id).unwrap().translation.y;
    assert_eq!([3, 4, lamp].map(|id| height(&editor, id)), [1.0, 2.0, 2.0]);
    let other = prefab_child_id(1, 2);
    assert_eq!(height(&editor, other), 0.0, "the other copy stays");
    assert!(editor.undo());
    assert_eq!(*editor.level(), first);

    let bad = editor.change_places("Move", None, &[3, 77], |_, at| at.translation = Vec3::X);
    assert!(bad.unwrap_err().to_string().contains("77"));
    let zero = editor.change_places("Scale", None, &all, |id, at| {
        if id == lamp {
            at.scale = Vec3::ZERO;
        }
    });
    assert!(zero.is_err());
    let missing = editor.change_components("Light", None, &all, |id, parts| {
        if id == 4 {
            parts.script = Some(Script {
                asset: "nowhere".into(),
                params: BTreeMap::new(),
            });
        }
    });
    assert!(missing.is_err());
    assert_eq!(*editor.level(), first);
}

#[test]
fn names_belong_to_the_level_or_the_prefab() {
    let mut editor = carts(&mut Rng::from_seed(2));
    let lamp = prefab_child_id(4, 2);
    assert_eq!(editor.name(lamp), Some("Lamp"));
    assert_eq!(editor.prefab_of(4), Some("cart"));
    assert_eq!(editor.prefab_of(3), None);
    editor.rename(3, "Signpost").unwrap();
    assert_eq!(editor.name(3), Some("Signpost"));
    assert_eq!(editor.undo_label(), Some("Rename"));
    assert!(editor.rename(lamp, "Light").is_err());
    assert!(editor.rename(3, "").is_err(), "a level refuses empty names");
    assert_eq!(editor.name(3), Some("Signpost"));
}
