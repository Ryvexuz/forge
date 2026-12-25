//! Models of several parts: boards of a crate, a table with legs, stickers and hollows.

mod common;

use common::{hollow_box, join, moved, v};
use destruction_kit::{
    Anchor, Breakable, Destruction, Fractured, Material, Mesh, Pattern, Settings, Shells,
};
use foundation::quat::Quat;
use game_physics::{Config, World};
use std::sync::Arc;

fn settings(pieces: usize) -> Settings {
    Settings {
        levels: vec![Pattern::Voronoi { pieces, seed: 5 }],
        density: 1000.0,
        ..Settings::default()
    }
}

fn table() -> Mesh {
    let mut mesh = moved(Mesh::cuboid(v(2.0, 0.1, 1.0)), v(0.0, 1.05, 0.0));
    for (x, z) in [(-0.9, -0.4), (0.9, -0.4), (-0.9, 0.4), (0.9, 0.4)] {
        // One leg ends just under the top, the others reach into it.
        let short = if x < 0.0 && z < 0.0 { 0.004 } else { -0.02 };
        let leg = Mesh::cuboid(v(0.1, 1.0, 0.1));
        mesh = join(mesh, &moved(leg, v(x, 0.5 - short, z)));
    }
    mesh
}

/// How many separate bodies it is before anything has hit it.
fn bodies(shape: Fractured) -> usize {
    let mut world = World::new(Config::default()).unwrap();
    let mut destruction = Destruction::new(1 << 48);
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    destruction
        .add(&mut world, 1, asset, v(0.0, 0.0, 0.0), Quat::IDENTITY)
        .unwrap();
    destruction.clusters(&world).count()
}

fn volume_of_leaves(shape: &Fractured) -> f64 {
    shape.leaves().map(|i| shape.pieces[i].mass.volume).sum()
}

#[test]
fn a_table_holds_together_until_it_is_hit() {
    let Shells {
        shape,
        several,
        left_out,
    } = Fractured::of_model(&table(), &settings(40)).unwrap();
    assert!(several && left_out.is_empty());
    let whole = 2.0 * 0.1 + 4.0 * 0.01;
    assert!((shape.pieces[0].mass.volume - whole).abs() < 1e-4);
    assert!((volume_of_leaves(&shape) - whole).abs() < 1e-3);
    // The top has most of the volume and so most of the pieces.
    let parts = &shape.pieces[0].children;
    assert_eq!(parts.len(), 5);
    let counts: Vec<usize> = parts
        .iter()
        .map(|&p| shape.pieces[p].children.len())
        .collect();
    assert!(
        counts[0] >= 30 && counts[1..].iter().all(|&n| n >= 1),
        "{counts:?}"
    );
    let joints: Vec<_> = shape.bonds.iter().filter(|b| b.level == 1).collect();
    assert!(joints.len() >= 4, "{joints:?}");
    for joint in &joints {
        assert!((joint.centre.y - 1.0).abs() < 0.05, "{joint:?}");
        assert!(joint.area > 1e-4 && joint.area < 0.02, "{joint:?}");
    }
    for (i, piece) in shape.pieces.iter().enumerate() {
        for &child in &piece.children {
            assert_eq!(shape.pieces[child].parent, Some(i));
            assert_eq!(shape.pieces[child].level, piece.level + 1);
        }
    }
    assert_eq!(bodies(shape), 1);
}

#[test]
fn the_same_model_is_always_cut_the_same_way() {
    let cut = || Fractured::of_model(&table(), &settings(40)).unwrap().shape;
    let (one, two) = (cut(), cut());
    assert_eq!(one.bonds, two.bonds);
    assert!(
        one.pieces
            .iter()
            .zip(&two.pieces)
            .all(|(a, b)| a.mesh == b.mesh)
    );
}

#[test]
fn stickers_are_left_out_and_hollows_stay_hollow() {
    let sticker = Mesh {
        positions: vec![v(0.0, 0.0, 1.01), v(1.0, 0.0, 1.01), v(0.0, 1.0, 1.01)],
        triangles: vec![[0, 1, 2]],
        ..Mesh::default()
    };
    let mut mesh = hollow_box();
    let solid = mesh.triangles.len();
    mesh.normals.clear();
    mesh.uvs.clear();
    let cut = Fractured::of_model(&join(mesh, &sticker), &settings(8)).unwrap();
    assert_eq!(cut.left_out, [solid]);
    assert!((volume_of_leaves(&cut.shape) - 7.0).abs() < 1e-3);
    assert_eq!(bodies(cut.shape), 1);
}

#[test]
fn a_part_that_cannot_be_cut_stays_whole() {
    // A bowl without thickness: its rim is no flat ring.
    let bowl = Mesh {
        positions: vec![
            v(0.0, 1.0, 0.0),
            v(0.5, 1.5, 0.5),
            v(0.5, 1.7, -0.5),
            v(-0.5, 1.5, -0.5),
            v(-0.5, 1.8, 0.5),
        ],
        triangles: vec![[0, 1, 2], [0, 2, 3], [0, 3, 4], [0, 4, 1]],
        ..Mesh::default()
    };
    assert!(Fractured::of_model(&bowl, &settings(8)).is_err());
    let foot = moved(Mesh::cuboid(v(1.0, 1.0, 1.0)), v(0.0, 0.5, 0.0));
    let mut foot = foot;
    foot.normals.clear();
    foot.uvs.clear();
    let cut = Fractured::of_model(&join(foot, &bowl), &settings(8)).unwrap();
    assert!(cut.left_out.is_empty());
    let whole: Vec<usize> = cut
        .shape
        .leaves()
        .filter(|&i| cut.shape.pieces[i].level == 1)
        .collect();
    assert_eq!(whole.len(), 1);
    assert_eq!(cut.shape.pieces[whole[0]].mesh.triangles.len(), 4);
    assert_eq!(bodies(cut.shape), 1);
}

#[test]
fn one_part_is_cut_as_before() {
    let mesh = Mesh::cuboid(v(2.0, 1.0, 0.5));
    let cut = Fractured::of_model(&mesh, &settings(12)).unwrap();
    let plain = Fractured::new(&mesh, &settings(12)).unwrap();
    assert!(!cut.several);
    assert_eq!(cut.shape.bonds, plain.bonds);
}
