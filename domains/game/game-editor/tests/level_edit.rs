use std::collections::BTreeMap;

use foundation::mat::DMat4;
use foundation::quat::Quat;
use foundation::rng::SplitMix64;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{EditError, LevelEditor};
use live_link::level_document::{
    Components, Content, Entity, LevelDocument, Terrain, Value, prefab_child_id,
};
use viewport_tools::Change;

fn plain(name: &str) -> Entity {
    Entity::new(name, Components::default())
}

fn linked(name: &str, to: u64) -> Entity {
    let mut components = Components::default();
    components
        .properties
        .insert("target".into(), Value::Entity(to));
    Entity::new(name, components)
}

fn under(mut entity: Entity, parent: u64, transform: Transform) -> Entity {
    entity.parent = Some(parent);
    entity.transform = transform;
    entity
}

fn placed(x: f32, y: f32, z: f32) -> Transform {
    Transform {
        translation: Vec3::new(x, y, z),
        ..Transform::IDENTITY
    }
}

fn target(editor: &LevelEditor, id: u64) -> Option<u64> {
    let Content::Own(components) = &editor.level().entities[&id].content else {
        panic!("{id} is a prefab copy")
    };
    components
        .properties
        .get("target")
        .map(|value| match value {
            Value::Entity(id) => *id,
            other => panic!("{other:?}"),
        })
}

/// A cart (1) with a wheel (2) and a bolt (3) on the wheel, and a lamp (4)
/// that points at the wheel.
fn cart() -> LevelEditor {
    let mut level = LevelDocument::new("yard");
    let turned = Transform {
        translation: Vec3::new(4.0, 1.0, -2.0),
        rotation: Quat::from_axis_angle(Vec3::Y, 0.8),
        scale: Vec3::splat(2.0),
    };
    level.entities.insert(
        1,
        Entity {
            transform: turned,
            ..plain("Cart")
        },
    );
    level
        .entities
        .insert(2, under(linked("Wheel", 3), 1, placed(1.0, 0.0, 0.0)));
    level
        .entities
        .insert(3, under(linked("Bolt", 4), 2, placed(0.0, 0.5, 0.0)));
    level
        .entities
        .insert(4, linked("Lamp", 2).at([0.0, 3.0, 0.0]));
    LevelEditor::new(level).unwrap()
}

fn place(editor: &LevelEditor, id: u64) -> DVec3 {
    editor.world_matrix(id).cols[3].truncate()
}

fn close(a: DVec3, b: DVec3) -> bool {
    (a - b).length() < 1e-5
}

#[test]
fn undo_and_redo_restore_the_level_and_the_selection_exactly() {
    let mut editor = cart();
    let first = editor.level().clone();
    editor.select([4]);
    let id = editor.add(plain("Barrel")).unwrap();
    assert_eq!(id, 5);
    assert_eq!(editor.selection().iter().copied().collect::<Vec<_>>(), [5]);
    editor
        .edit("Rename", |tx| {
            *tx.name() = "harbour".into();
            tx.world().gravity = [0.0, -1.6, 0.0];
            tx.entity(5)?.name = "Crate".into();
            Ok(())
        })
        .unwrap();
    let last = editor.level().clone();
    assert_eq!(editor.undo_label(), Some("Rename"));
    assert!(editor.undo() && editor.undo() && !editor.undo());
    assert_eq!(*editor.level(), first);
    assert_eq!(editor.selection().iter().copied().collect::<Vec<_>>(), [4]);
    assert_eq!(editor.redo_label(), Some("Add"));
    assert!(editor.redo() && editor.redo() && !editor.redo());
    assert_eq!(*editor.level(), last);
}

#[test]
fn an_invalid_change_leaves_nothing_behind() {
    let mut editor = cart();
    let before = editor.level().clone();
    // A loop of parents.
    let result = editor.edit("Loop", |tx| {
        *tx.name() = "changed".into();
        tx.entity(1)?.parent = Some(3);
        Ok(())
    });
    assert!(matches!(result, Err(EditError::Level(_))));
    let result = editor.edit("Stop", |tx| {
        tx.put_entity(4, None);
        tx.entity(77).map(|_| ())
    });
    assert_eq!(result.unwrap_err().to_string(), "there is no entity 77");
    assert_eq!(*editor.level(), before);
    assert!(editor.undo_label().is_none() && !editor.is_dirty());
    // Changing something back is not a step.
    editor
        .edit("Nothing", |tx| {
            tx.entity(1)?.name = "Cart".into();
            Ok(())
        })
        .unwrap();
    assert!(editor.undo_label().is_none());
}

#[test]
fn typing_or_sliding_is_one_step_and_saving_ends_it() {
    let mut editor = cart();
    let first = editor.level().clone();
    let slide = |editor: &mut LevelEditor, token, gravity: f32| {
        editor
            .edit_live("Gravity", token, |tx| {
                tx.world().gravity[1] = gravity;
                Ok(())
            })
            .unwrap();
    };
    for g in 1..20 {
        slide(&mut editor, 7, g as f32);
    }
    editor.mark_saved();
    let saved = editor.level().clone();
    slide(&mut editor, 7, 30.0);
    assert!(editor.is_dirty());
    slide(&mut editor, 8, 40.0);
    assert!(editor.undo() && editor.undo());
    assert_eq!(*editor.level(), saved);
    assert!(!editor.is_dirty(), "back at the saved level");
    assert!(editor.undo() && !editor.undo());
    assert_eq!(*editor.level(), first);
    assert!(editor.is_dirty(), "older than the saved level");
}

#[test]
fn deleting_takes_the_children_and_the_links_to_them() {
    let mut editor = cart();
    let before = editor.level().clone();
    editor.select([2]);
    assert_eq!(
        editor.delete_selected().unwrap(),
        1,
        "the lamp pointed at the wheel"
    );
    assert_eq!(
        editor.level().entities.keys().copied().collect::<Vec<_>>(),
        [1, 4]
    );
    assert_eq!(target(&editor, 4), None);
    assert!(editor.undo());
    assert_eq!(*editor.level(), before);
}

#[test]
fn copies_link_to_each_other_and_to_the_same_things_outside() {
    let mut editor = cart();
    // The bolt goes along with the wheel, not twice.
    editor.select([2, 3]);
    let copies = editor.duplicate_selected().unwrap();
    assert_eq!(copies, [5]);
    let entities = &editor.level().entities;
    assert_eq!(
        (entities[&5].name.as_str(), entities[&5].parent),
        ("Wheel 2", Some(1))
    );
    assert_eq!(
        (entities[&6].name.as_str(), entities[&6].parent),
        ("Bolt", Some(5))
    );
    assert_eq!(target(&editor, 5), Some(6));
    assert_eq!(target(&editor, 6), Some(4));
    assert_eq!(target(&editor, 4), Some(2));
    editor.duplicate_selected().unwrap();
    assert_eq!(editor.level().entities[&7].name, "Wheel 3");
}

#[test]
fn a_drag_moves_each_object_once_and_is_one_step() {
    let mut editor = cart();
    let first = editor.level().clone();
    editor.select([1, 3, 4]);
    let (cart, bolt, lamp) = (place(&editor, 1), place(&editor, 3), place(&editor, 4));
    assert!(editor.begin_drag());
    let by = DVec3::new(1.5, -2.0, 0.25);
    for part in [0.3, 1.7, 1.0] {
        editor.drag_to(&Change::Move(by * part));
    }
    for (id, from) in [(1, cart), (3, bolt), (4, lamp)] {
        assert!(close(place(&editor, id), from + by), "{id}");
    }
    editor.finish_drag("Move").unwrap();
    assert!(close(place(&editor, 3), bolt + by));
    assert!(editor.undo() && !editor.undo());
    assert_eq!(*editor.level(), first);

    // Below a turned and scaled parent, the wheel still follows the cursor.
    editor.select([2]);
    let wheel = place(&editor, 2);
    editor.begin_drag();
    editor.drag_to(&Change::Move(by));
    assert!(close(place(&editor, 2), wheel + by));
    let pivot = wheel;
    editor.drag_to(&Change::Rotate {
        pivot,
        axis: DVec3::X,
        angle: 0.6,
    });
    assert!(close(place(&editor, 2), wheel));
    let expected = pivot + (bolt - pivot).rodrigues_rotate(DVec3::X, 0.6);
    assert!(
        close(place(&editor, 3), expected),
        "the bolt turns with it, in world directions"
    );
    assert!(editor.undo(), "undo while dragging lets go");
    assert!(!editor.dragging());
    assert_eq!(*editor.level(), first);
    editor.select([]);
    assert!(!editor.begin_drag());
}

#[test]
fn a_new_parent_keeps_objects_where_they_are() {
    let mut editor = cart();
    let bolt = editor.world_matrix(3);
    editor.select([3]);
    for parent in [None, Some(4), Some(1)] {
        editor.reparent_selected(parent).unwrap();
        assert_eq!(editor.parent(3), parent);
        assert!(editor.world_matrix(3).approx_eq(bolt, 1e-5), "{parent:?}");
    }
    editor.select([1]);
    assert!(
        editor.reparent_selected(Some(2)).is_err(),
        "a parent below itself"
    );
    // Below a squashed, turned parent as well. The game never skews objects.
    let squash = |editor: &mut LevelEditor, scale: Vec3| {
        editor.edit("Squash", |tx| {
            tx.entity(4)?.transform = Transform {
                rotation: Quat::from_axis_angle(Vec3::Z, 0.5),
                scale,
                ..Transform::IDENTITY
            };
            Ok(())
        })
    };
    squash(&mut editor, Vec3::new(1.0, 3.0, 1.0)).unwrap();
    editor.select([3]);
    editor.reparent_selected(Some(4)).unwrap();
    assert!(editor.world_matrix(3).approx_eq(bolt, 1e-5));
    // No object can be without size, so there is always a way back out.
    assert!(squash(&mut editor, Vec3::new(1.0, 0.0, 1.0)).is_err());
    editor.reparent_selected(None).unwrap();
    assert!(editor.world_matrix(3).approx_eq(bolt, 1e-5));
}

/// Every entity as the game would see it, by name.
fn seen(editor: &LevelEditor) -> BTreeMap<String, DVec3> {
    let parts = editor.level().resolve().unwrap();
    parts
        .into_iter()
        .map(|part| (part.name, place(editor, part.id)))
        .collect()
}

#[test]
fn a_prefab_looks_like_what_it_was_made_from() {
    let mut editor = cart();
    let (first, before) = (editor.level().clone(), seen(&editor));
    editor.make_prefab(1, "cart").unwrap();
    assert_eq!(
        editor.level().entities.keys().copied().collect::<Vec<_>>(),
        [1, 4]
    );
    let after = seen(&editor);
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    assert!(
        before.iter().all(|(name, at)| close(*at, after[name])),
        "{before:?} {after:?}"
    );
    // The lamp still points at the wheel, and the bolt still at the lamp.
    let wheel = prefab_child_id(1, 2);
    assert_eq!(target(&editor, 4), Some(wheel));
    let parts = editor.level().resolve().unwrap();
    let link = |name: &str| {
        let part = parts.iter().find(|part| part.name == name).unwrap();
        part.components.properties["target"].clone()
    };
    assert_eq!(link("Bolt"), Value::Entity(4));
    assert_eq!(link("Wheel"), Value::Entity(prefab_child_id(1, 3)));

    editor.unpack_prefab(1).unwrap();
    let unpacked = seen(&editor);
    assert!(before.iter().all(|(name, at)| close(*at, unpacked[name])));
    assert_eq!(target(&editor, 4), Some(5));
    assert_eq!(target(&editor, 5), Some(6));
    assert_eq!(target(&editor, 6), Some(4));
    assert!(editor.undo() && editor.undo() && !editor.undo());
    assert_eq!(*editor.level(), first);
    assert!(editor.make_prefab(9, "none").is_err());
}

#[test]
fn moving_a_part_changes_one_copy_only() {
    let mut editor = cart();
    editor.make_prefab(1, "cart").unwrap();
    let other = editor.place_prefab("cart", placed(20.0, 0.0, 0.0)).unwrap();
    let (mine, theirs) = (prefab_child_id(1, 2), prefab_child_id(other, 2));
    let (from, untouched) = (place(&editor, mine), place(&editor, theirs));
    editor.select([mine]);
    assert!(editor.begin_drag());
    editor.drag_to(&Change::Move(DVec3::new(0.0, 1.0, 0.0)));
    editor.finish_drag("Move").unwrap();
    assert!(close(place(&editor, mine), from + DVec3::Y));
    assert!(close(place(&editor, theirs), untouched));
    editor.reset_to_prefab(mine).unwrap();
    assert!(close(place(&editor, mine), from));
    // Dragging there and back leaves no trace.
    editor.begin_drag();
    editor.drag_to(&Change::Move(DVec3::X));
    editor.drag_to(&Change::Move(DVec3::ZERO));
    editor.finish_drag("Move").unwrap();
    assert_eq!(editor.undo_label(), Some("Reset to prefab"));
    assert!(editor.delete_selected().is_err(), "a part alone");
    assert!(editor.level().prefabs.len() == 1 && editor.exists(theirs));
}

#[test]
fn old_terrain_does_not_pile_up_without_limit() {
    let mut editor = cart();
    let heights = |value: f32| Terrain {
        size: 100.0,
        height_scale: 1.0,
        surface: "alpine".into(),
        heightfield: Some(live_link::level::TerrainHeightfield {
            ncols: 1025,
            nrows: 1025,
            heights: vec![value; 1025 * 1025],
        }),
        stamps: Vec::new(),
        layers: Vec::new(),
        mix: None,
        plants: Vec::new(),
        clearings: Vec::new(),
        file: None,
        land: None,
    };
    for i in 0..140 {
        editor
            .edit("Sculpt", |tx| {
                *tx.terrain() = Some(heights(i as f32));
                Ok(())
            })
            .unwrap();
    }
    let mut steps = 0;
    while editor.undo() {
        steps += 1;
    }
    // 512 MB of 4 MB steps.
    assert!((120..=128).contains(&steps), "{steps}");
    assert!(editor.is_dirty(), "the saved level is out of reach");
}

#[test]
fn any_series_of_edits_can_be_undone_step_by_step() {
    let mut rng = SplitMix64::new(42);
    let mut pick = |n: u64| rng.next_u64() % n;
    for _ in 0..30 {
        let mut editor = cart();
        let mut states = vec![editor.level().clone()];
        for turn in 0..25 {
            let ids: Vec<u64> = editor
                .level()
                .resolve()
                .unwrap()
                .iter()
                .map(|part| part.id)
                .collect();
            let some = |n| ids.get(n as usize % ids.len().max(1)).copied().unwrap_or(1);
            let (a, b) = (some(pick(99)), some(pick(99)));
            editor.select([a, b]);
            // Refusals are fine. Broken levels and lost steps are not.
            let _ = match pick(8) {
                0 => editor.add(linked("New", a)).map(|_| ()),
                1 => editor.delete_selected().map(|_| ()),
                2 => editor.duplicate_selected().map(|_| ()),
                3 => editor.reparent_selected((a != b).then_some(b)),
                4 => editor.make_prefab(a, &format!("p{turn}")),
                5 => editor.unpack_prefab(a),
                6 => editor.set_local(a, placed(pick(9) as f32, 1.0, 0.0)),
                _ => {
                    editor.begin_drag();
                    let pivot = DVec3::ZERO;
                    editor.drag_to(&Change::Rotate {
                        pivot,
                        axis: DVec3::Y,
                        angle: pick(6) as f64,
                    });
                    editor.finish_drag("Turn")
                }
            };
            editor.level().validate().unwrap();
            if editor.level() != states.last().unwrap() {
                states.push(editor.level().clone());
            }
        }
        for state in states.iter().rev().skip(1) {
            assert!(editor.undo());
            assert_eq!(editor.level(), state);
        }
        assert!(!editor.undo());
        for state in &states[1..] {
            assert!(editor.redo());
            assert_eq!(editor.level(), state);
        }
    }
}

/// Everything about a level that its file has.
fn text(editor: &LevelEditor) -> String {
    editor.level().to_text().expect("text")
}

#[test]
fn a_group_of_edits_is_one_step() {
    let mut editor = cart();
    editor.select([2]);
    let before = text(&editor);
    editor.begin_group();
    let first = editor.add(plain("first")).expect("add");
    editor.rename(first, "stone").expect("rename");
    // One group in another, as when a script calls a command.
    editor.begin_group();
    editor.add(plain("second")).expect("add");
    assert!(editor.finish_group("Inner", None));
    assert!(!editor.undo(), "nothing can be undone in the middle of it");
    assert_eq!(editor.undo_label(), None);
    assert!(editor.finish_group("Two Stones", None));

    let after = text(&editor);
    assert_eq!(editor.undo_label(), Some("Two Stones"));
    assert!(editor.undo());
    assert_eq!(text(&editor), before);
    assert_eq!(editor.selection().iter().copied().collect::<Vec<_>>(), [2]);
    assert!(!editor.undo(), "it was one step");
    assert!(editor.redo());
    assert_eq!(text(&editor), after);
}

#[test]
fn a_group_that_is_given_up_leaves_nothing_behind() {
    let mut editor = cart();
    editor.add(plain("before")).expect("add");
    assert!(editor.undo());
    editor.select([2]);
    let before = text(&editor);
    editor.begin_group();
    editor.add(plain("outer")).expect("add");
    let outer = text(&editor);
    editor.begin_group();
    editor.select([1]);
    editor.delete_selected().expect("delete");
    editor.abort_group();
    assert_eq!(text(&editor), outer, "only the inner one is gone");
    editor.abort_group();
    assert_eq!(text(&editor), before);
    assert_eq!(editor.selection().iter().copied().collect::<Vec<_>>(), [2]);
    assert!(!editor.is_dirty());
    assert!(editor.redo(), "steps from before are still there");
}

#[test]
fn a_group_without_a_change_is_no_step() {
    let mut editor = cart();
    editor.begin_group();
    let id = editor.add(plain("gone again")).expect("add");
    editor.select([id]);
    editor.delete_selected().expect("delete");
    assert!(!editor.finish_group("Nothing", None));
    assert_eq!(editor.undo_label(), None);
    assert!(!editor.is_dirty());
}

#[test]
fn groups_with_one_token_are_one_step() {
    let mut editor = cart();
    let before = text(&editor);
    for name in ["a", "ab", "abc"] {
        editor.begin_group();
        editor.rename(1, name).expect("rename");
        assert!(editor.finish_group("Rename", Some(7)));
    }
    assert!(editor.undo());
    assert_eq!(text(&editor), before);
}

#[test]
fn a_level_that_is_saved_in_the_middle_of_a_group_is_known_to_be_saved_then() {
    // Saved at the end of the group.
    let mut editor = cart();
    editor.begin_group();
    editor.add(plain("stone")).expect("add");
    assert!(editor.is_dirty());
    editor.mark_saved();
    assert!(!editor.is_dirty());
    editor.finish_group("Stone", None);
    assert!(!editor.is_dirty());
    assert!(editor.undo());
    assert!(editor.is_dirty(), "the disk has the stone");
    assert!(editor.redo());
    assert!(!editor.is_dirty());

    // Saved, and changed after that: no step is what the disk has.
    editor.begin_group();
    editor.add(plain("second")).expect("add");
    editor.mark_saved();
    editor.add(plain("third")).expect("add");
    editor.finish_group("Stones", None);
    assert!(editor.is_dirty());
    assert!(editor.undo());
    assert!(editor.is_dirty());

    // Saved and given up.
    let mut editor = cart();
    editor.begin_group();
    editor.add(plain("stone")).expect("add");
    editor.mark_saved();
    editor.abort_group();
    assert!(editor.is_dirty(), "the disk has the stone");
}

/// Every object with where it is.
fn listed(editor: &LevelEditor) -> Vec<(u64, Option<u64>, DMat4)> {
    let all = editor.roll();
    let all = all.all().iter();
    all.map(|one| (one.id, one.parent, one.world_matrix()))
        .collect()
}

#[test]
fn what_an_edit_moves_is_known_without_starting_over() {
    let mut editor = cart();
    // A copy of a prefab with a part, and many that nothing happens to.
    let rack = editor.add(plain("Rack")).unwrap();
    let shelf = under(plain("Shelf"), rack, placed(0.0, 1.0, 0.0));
    editor.add(shelf).unwrap();
    editor.make_prefab(rack, "rack").unwrap();
    for i in 0..60_u8 {
        let mut one = plain("Stone");
        one.transform = placed(f32::from(i), 0.0, 3.0);
        editor.add(one).unwrap();
    }
    let mut editor = LevelEditor::new(editor.level().clone()).unwrap();
    let mut random = SplitMix64::new(7);
    let mut quick = 0;
    for step in 0..400 {
        let before = (editor.state(), listed(&editor));
        let far = DVec3::new(random.next_f64_unit(), random.next_f64_unit(), -0.5);
        let one = [1, 2, 4, rack, 30][(random.next_u64() % 5) as usize];
        let places = match random.next_u64() % 8 {
            0 => {
                editor.select([one]);
                editor.begin_drag();
                editor.drag_to(&Change::Move(far));
                editor.drag_to(&Change::Move(far * 2.0));
                true
            }
            1 => {
                editor.finish_drag("Move").unwrap();
                true
            }
            2 => {
                editor.cancel_drag();
                true
            }
            3 => editor.undo(),
            4 => editor.redo(),
            5 => {
                let mut to = editor.local(one).unwrap();
                to.translation += Vec3::from(far);
                editor.set_local(one, to).unwrap();
                true
            }
            6 => {
                editor.select([4]);
                let above = [Some(1), Some(30), None][(random.next_u64() % 3) as usize];
                editor.reparent_selected(above).unwrap();
                false
            }
            _ => {
                editor
                    .edit("Name", |tx| {
                        let name = format!("Stone {step}");
                        let stone = tx.entity(20)?;
                        stone.name = name;
                        Ok(())
                    })
                    .unwrap();
                false
            }
        };
        let now = listed(&editor);
        let fresh = LevelEditor::new(editor.level().clone()).unwrap();
        assert_eq!(now, listed(&fresh), "step {step}");
        let Some(moved) = editor.moved_since(before.0) else {
            continue;
        };
        quick += usize::from(places && !moved.is_empty());
        assert_eq!(now.len(), before.1.len());
        for (was, is) in before.1.iter().zip(&now) {
            assert!(was == is || moved.contains(&is.0), "step {step}: {}", is.0);
        }
        assert!(moved.len() < 10, "{moved:?}");
    }
    assert!(quick > 100, "{quick}");
}
