//! Tiles that are kept: the next build takes them, and only for the very same inputs.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use common::*;
use navigation::{AgentShape, BuildReport, BuildSettings, Geometry, NavMesh, TileStore, Volume};

/// Kept in memory.
#[derive(Debug, Default)]
struct Memory(Mutex<BTreeMap<[u8; 32], Vec<u8>>>);

impl TileStore for Memory {
    fn find(&self, name: &[u8; 32]) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(name).cloned()
    }

    fn keep(&self, name: &[u8; 32], file: Vec<u8>) {
        self.0.lock().unwrap().insert(*name, file);
    }
}

impl Memory {
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// What a surface is made from.
#[derive(Clone)]
struct Inputs {
    shape: AgentShape,
    settings: BuildSettings,
    /// Where the wall stands, along x.
    wall: f32,
    ramp: f32,
    volumes: Vec<Volume>,
}

impl Default for Inputs {
    fn default() -> Self {
        Self {
            shape: AgentShape::default(),
            settings: BuildSettings {
                cell_size: 0.25,
                ..BuildSettings::default()
            },
            wall: 20.0,
            ramp: 2.0,
            volumes: Vec::new(),
        }
    }
}

/// A wall of 1 m by 20 m.
fn wall(at: f32) -> Arc<Geometry> {
    let mut geometry = Geometry {
        solid: true,
        ..Geometry::default()
    };
    solid(&mut geometry, v(at, 0.0, 5.0), v(at + 1.0, 3.0, 25.0));
    Arc::new(geometry)
}

impl Inputs {
    /// A floor of 40 m by 30 m with a ramp and a wall, built with what `store` has.
    fn mesh(&self, store: Option<&Arc<Memory>>) -> (NavMesh, BuildReport) {
        let mut ground = floor_only(40.0, 30.0);
        face(
            &mut ground,
            [
                v(30.0, 0.0, 10.0),
                v(30.0, 0.0, 16.0),
                v(36.0, self.ramp, 16.0),
                v(36.0, self.ramp, 10.0),
            ],
        );
        let mut mesh = NavMesh::new(self.shape, self.settings.clone()).unwrap();
        if let Some(store) = store {
            mesh.keep_in(store.clone());
        }
        mesh.set_source(1, Arc::new(ground)).unwrap();
        mesh.set_source(2, wall(self.wall)).unwrap();
        for (id, volume) in (1..).zip(&self.volumes) {
            mesh.set_volume(id, volume.clone()).unwrap();
        }
        let report = mesh.rebuild();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        (mesh, report)
    }

    fn built(&self) -> Vec<u8> {
        self.mesh(None).0.to_bytes()
    }
}

#[test]
fn kept_tiles_are_the_ones_that_building_gives() {
    let inputs = Inputs::default();
    let plain = inputs.built();
    let store = Arc::default();
    let (first, report) = inputs.mesh(Some(&store));
    assert!(report.built > 4 && report.found == 0, "{report:?}");
    assert_eq!(store.len(), report.built);
    let (second, again) = inputs.mesh(Some(&store));
    assert_eq!((again.built, again.found), (report.built, report.built));
    assert_eq!(store.len(), report.built);
    assert!(first.to_bytes() == plain && second.to_bytes() == plain);
    // The ways between the tiles are there, too.
    let way = path(&second, v(2.0, 0.0, 15.0), v(38.0, 0.0, 15.0));
    assert!(way.complete);
    assert_eq!(way, path(&first, v(2.0, 0.0, 15.0), v(38.0, 0.0, 15.0)));
}

#[test]
fn what_is_made_from_something_else_is_built_anew() {
    let start = Inputs::default();
    let store = Arc::default();
    let tiles = start.mesh(Some(&store)).1.built;

    // A wall moved by a centimetre changes the tiles it lies over, and no others.
    let moved = Inputs {
        wall: 20.01,
        ..start.clone()
    };
    let (mesh, report) = moved.mesh(Some(&store));
    assert!(
        report.found > 0 && report.found < report.built,
        "{report:?}"
    );
    assert!(mesh.to_bytes() == moved.built());

    // So does ground that rises a little more.
    let steeper = Inputs {
        ramp: 2.1,
        ..start.clone()
    };
    let (mesh, report) = steeper.mesh(Some(&store));
    assert!(
        report.found > 0 && report.found < report.built,
        "{report:?}"
    );
    assert!(mesh.to_bytes() == steeper.built());

    // Ground that is taken away or made another kind.
    for area in [None, Some(3)] {
        let marked = Inputs {
            volumes: vec![Volume::boxed(v(4.0, -1.0, 4.0), v(8.0, 1.0, 8.0), area)],
            ..start.clone()
        };
        let (mesh, report) = marked.mesh(Some(&store));
        assert!(
            report.found > 0 && report.found < report.built,
            "{report:?}"
        );
        assert!(mesh.to_bytes() == marked.built());
    }

    // The size of the walker and every setting change all of them.
    let others: [fn(&mut Inputs); 11] = [
        |it| it.shape.radius += 0.01,
        |it| it.shape.height += 0.3,
        |it| it.shape.max_climb += 0.3,
        |it| it.shape.max_slope += 0.01,
        |it| it.settings.cell_size = 0.2,
        |it| it.settings.cell_height = 0.15,
        |it| it.settings.min_region_cells += 1,
        |it| it.settings.merge_region_cells += 1,
        |it| it.settings.max_edge_length += 1.0,
        |it| it.settings.max_simplification_error += 0.1,
        |it| it.settings.detail_max_error += 0.1,
    ];
    for (which, change) in others.into_iter().enumerate() {
        let mut other = start.clone();
        change(&mut other);
        let (mesh, report) = other.mesh(Some(&store));
        assert_eq!(report.found, 0, "change {which}: {report:?}");
        assert!(mesh.to_bytes() == other.built(), "change {which}");
    }
    // And none of that took the first ones away.
    assert_eq!(start.mesh(Some(&store)).1.found, tiles);
}

/// Changes a file, with another one at hand.
type Damage = fn(&mut Vec<u8>, &[u8]);

#[test]
fn a_damaged_or_foreign_file_is_built_anew() {
    let inputs = Inputs::default();
    let plain = inputs.built();
    let damages: [Damage; 8] = [
        |file, _| file.clear(),
        |file, _| file.truncate(20),
        |file, _| file.truncate(file.len() - 1),
        |file, _| file.push(0),
        // In the mark, in the name and in the tile.
        |file, _| file[0] ^= 1,
        |file, _| file[10] ^= 1,
        |file, _| {
            let middle = file.len() / 2;
            file[middle] ^= 4;
        },
        // A whole file, of another place.
        |file, other| *file = other.to_vec(),
    ];
    for (which, damage) in damages.into_iter().enumerate() {
        let store = Arc::default();
        let tiles = inputs.mesh(Some(&store)).1.built;
        {
            let mut files = store.0.lock().unwrap();
            let whole: Vec<Vec<u8>> = files.values().cloned().collect();
            for (index, file) in files.values_mut().enumerate() {
                damage(file, &whole[(index + 1) % whole.len()]);
            }
        }
        let (mesh, report) = inputs.mesh(Some(&store));
        assert_eq!((report.found, report.built), (0, tiles), "damage {which}");
        assert!(mesh.to_bytes() == plain, "damage {which}");
        // What was damaged has been written again.
        assert_eq!(inputs.mesh(Some(&store)).1.found, tiles, "damage {which}");
    }
}

#[test]
fn what_comes_of_play_is_looked_up_and_not_kept() {
    let inputs = Inputs::default();
    let store = Arc::default();
    let (mut mesh, report) = inputs.mesh(Some(&store));
    let kept = store.len();

    mesh.keep_changes(false);
    mesh.set_source(2, wall(12.0)).unwrap();
    let pushed = mesh.rebuild();
    assert!(pushed.built > 0 && pushed.found == 0, "{pushed:?}");
    assert_eq!(store.len(), kept);
    // Back where the level has it, the tiles are there again.
    mesh.set_source(2, wall(inputs.wall)).unwrap();
    let back = mesh.rebuild();
    assert_eq!(back.found, back.built, "{back:?}");
    assert!(back.built > 0 && back.built <= report.built);

    mesh.keep_changes(true);
    mesh.set_source(2, wall(12.0)).unwrap();
    mesh.rebuild();
    assert!(store.len() > kept);
}
