//! Water in the editor: a river dug into the ground, and what a picture shows of it.

use std::sync::Arc;

use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{LevelEditor, NewPath, Viewport};
use live_link::level_document::{
    Components, Entity, LevelDocument, Terrain, Water, WaterKind, Waves,
};

fn with(water: Water, name: &str) -> Entity {
    Entity::new(
        name,
        Components {
            water: Some(water),
            ..Components::default()
        },
    )
}

#[test]
fn a_new_river_digs_its_bed_and_can_be_undone() {
    let mut level = LevelDocument::new("Valley");
    level.terrain = Some(Terrain::flat(80.0));
    let mut editor = LevelEditor::new(level).unwrap();
    let before = editor.shown_ground().unwrap();
    let through = [[-20.0, 0.0, 4.0], [0.0, 0.0, -3.0], [20.0, 0.0, 4.0]];
    let id = editor
        .add_path(NewPath::River, &through.map(DVec3::from_array))
        .unwrap();
    assert!(editor.water(id).is_some_and(|water| water.digs()));
    let dug = editor.shown_ground().unwrap();
    let lowest = |terrain: &Terrain| {
        let field = terrain.heightfield.as_ref();
        field.map_or(0.0, |field| {
            field.heights.iter().copied().fold(0.0, f32::min)
        })
    };
    assert_eq!(lowest(&before), 0.0);
    assert!(lowest(&dug) < -1.5, "{}", lowest(&dug));
    let [(owner, basin)] = &editor.basins()[..] else {
        panic!("one river");
    };
    assert_eq!(*owner, id);
    let surface = basin.surface(0.0, -3.0, 0.0).expect("water in the middle");
    assert!(surface.height.abs() < 0.2, "{surface:?}");
    assert!(surface.flow.x > 0.9, "{surface:?}");
    // The level itself keeps its ground.
    assert_eq!(editor.level().terrain, Some(Terrain::flat(80.0)));
    editor.undo();
    assert!(editor.basins().is_empty());
    assert_eq!(lowest(&editor.shown_ground().unwrap()), 0.0);
}

#[test]
fn pictures_keep_water_that_nobody_touches() {
    let mut level = LevelDocument::new("Coast");
    let sea = Water {
        waves: Some(Waves {
            height: 0.5,
            length: 20.0,
            to: 0.0,
        }),
        ..Water::new(WaterKind::Sea)
    };
    let mut lake = with(Water::new(WaterKind::Lake([10.0, 6.0])), "Lake");
    lake.transform.translation = Vec3::new(3.0, 2.0, 0.0);
    lake.transform.scale = Vec3::new(2.0, 1.0, 1.0);
    level.entities.insert(1, with(sea, "Sea"));
    level.entities.insert(2, lake);
    let mut editor = LevelEditor::new(level).unwrap();
    let mut viewport = Viewport::default();
    viewport.resize([640.0, 360.0]);
    let view = viewport.view().unwrap();
    let shown = |editor: &LevelEditor| editor.picture(&view).expect("a picture").waters;
    let first = shown(&editor);
    assert_eq!(first.len(), 2);
    let (middle, _, half) = first[1].basin.lake().expect("the lake");
    assert_eq!((middle.y, half), (2.0, [10.0, 3.0]));

    let at = Transform {
        translation: Vec3::new(5.0, 2.0, 0.0),
        ..Transform::IDENTITY
    };
    editor.set_local(2, at).unwrap();
    let second = shown(&editor);
    assert!(Arc::ptr_eq(&first[0].basin, &second[0].basin));
    let (middle, _, half) = second[1].basin.lake().expect("the lake");
    assert_eq!((middle.x, half), (5.0, [5.0, 3.0]));
    editor.undo();
    assert_eq!(shown(&editor)[1].basin.lake(), first[1].basin.lake());
}
