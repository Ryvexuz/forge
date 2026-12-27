//! Cutting models into pieces, and what happens to faulty ones.

mod common;

use common::*;
use destruction_kit::{Axis, FractureError, Fractured, Mesh, MeshError, Pattern, Settings};
use threads::Pool;

fn settings(levels: Vec<Pattern>) -> Settings {
    Settings {
        levels,
        inner_material: 7,
        ..Settings::default()
    }
}

fn patterns() -> Vec<Pattern> {
    vec![
        Pattern::Voronoi {
            pieces: 20,
            seed: 3,
        },
        Pattern::Clustered {
            pieces: 30,
            centre: v(0.5, 0.5, 0.5),
            radius: 1.0,
            seed: 4,
        },
        // Even cuts run along faces and edges of the boxy models.
        Pattern::Slices {
            axis: Axis::X,
            pieces: 4,
            jitter: 0.0,
            seed: 1,
        },
        Pattern::Slices {
            axis: Axis::Y,
            pieces: 7,
            jitter: 0.8,
            seed: 2,
        },
        Pattern::Planks {
            along: Axis::X,
            across: Axis::Y,
            width: 0.5,
            length: 0.9,
            seed: 5,
        },
        Pattern::Bricks {
            along: Axis::X,
            up: Axis::Y,
            size: v(0.8, 0.5, 0.5),
        },
    ]
}

fn models() -> Vec<(&'static str, Mesh, f64)> {
    let ball = sphere(1.0, 12, 18);
    let shell = join(sphere(1.0, 12, 18), &inside_out(sphere(0.7, 10, 14)));
    let ball_volume = volume(&ball);
    let shell_volume = volume(&shell);
    vec![
        ("box", Mesh::cuboid(v(2.0, 1.0, 1.0)), 2.0),
        ("ell", ell(), 5.0),
        ("hollow box", hollow_box(), 7.0),
        ("ball", ball, ball_volume),
        ("shell", shell, shell_volume),
    ]
}

#[test]
fn pieces_are_closed_and_add_up_for_every_pattern_and_model() {
    for (name, model, expected) in models() {
        for pattern in patterns() {
            let shape = Fractured::new(&model, &settings(vec![pattern.clone()]))
                .unwrap_or_else(|e| panic!("{name} {pattern:?}: {e}"));
            let case = format!("{name} {pattern:?}");
            let whole = volume(&shape.pieces[0].mesh);
            assert!(
                (whole - expected).abs() < 1e-5 * expected,
                "{case}: {whole}"
            );
            assert!(shape.leaves().count() >= 2, "{case}");
            check_levels(&shape);
            // The outer surface is all kept, and only cut faces are new.
            let outer: f64 = shape
                .leaves()
                .map(|i| areas(&shape.pieces[i].mesh).get(&0).copied().unwrap_or(0.0))
                .sum();
            let before = areas(&shape.pieces[0].mesh)[&0];
            assert!(
                (outer - before).abs() < 1e-4 * before,
                "{case}: {outer} of {before}"
            );
            for i in shape.leaves() {
                let slots = areas(&shape.pieces[i].mesh);
                assert!(slots.keys().all(|&s| s == 0 || s == 7), "{case}: {slots:?}");
            }
            // Every cut face is shared by two pieces, and both report it.
            let inner: f64 = shape
                .leaves()
                .map(|i| areas(&shape.pieces[i].mesh).get(&7).copied().unwrap_or(0.0))
                .sum();
            let shared: f64 = shape.bonds.iter().map(|b| b.area).sum();
            assert!(
                (inner - 2.0 * shared).abs() < 1e-3 * inner,
                "{case}: {inner} cut, {shared} shared"
            );
        }
    }
}

#[test]
fn a_thousand_pieces_still_add_up() {
    let shape = Fractured::new(
        &hollow_box(),
        &settings(vec![Pattern::Voronoi {
            pieces: 1000,
            seed: 9,
        }]),
    )
    .unwrap();
    assert!(shape.leaves().count() >= 900);
    check_levels(&shape);
}

#[test]
fn outer_faces_keep_their_texture_and_cut_faces_get_their_own() {
    let shape = Fractured::new(
        &Mesh::cuboid(v(2.0, 1.0, 1.0)),
        &Settings {
            uv_scale: 3.0,
            ..settings(vec![Pattern::Voronoi {
                pieces: 12,
                seed: 8,
            }])
        },
    )
    .unwrap();
    for i in shape.leaves() {
        let mesh = &shape.pieces[i].mesh;
        for (t, triangle) in mesh.triangles.iter().enumerate() {
            for &corner in triangle {
                let p = mesh.positions[corner as usize].to_array();
                let n = mesh.normals[corner as usize].to_array();
                let uv = mesh.uvs[corner as usize];
                assert!((n.iter().map(|c| c * c).sum::<f32>() - 1.0).abs() < 1e-5);
                if mesh.materials[t] == 0 {
                    // Mesh::cuboid maps each face by the two other axes.
                    let axis = (0..3).find(|&k| n[k].abs() > 0.99).unwrap();
                    let (u, w) = ((axis + 1) % 3, (axis + 2) % 3);
                    assert!((uv[0] - p[u]).abs() < 1e-5 && (uv[1] - p[w]).abs() < 1e-5);
                } else {
                    // Projected along the normal's main axis, at three per
                    // metre.
                    let axis = (0..3)
                        .max_by(|&a, &b| n[a].abs().total_cmp(&n[b].abs()))
                        .unwrap();
                    let (u, w) = match axis {
                        0 => (p[2], p[1]),
                        1 => (p[0], p[2]),
                        _ => (p[0], p[1]),
                    };
                    assert!((uv[0] - 3.0 * u).abs() < 1e-4, "{uv:?} at {p:?}");
                    assert!((uv[1] - 3.0 * w).abs() < 1e-4, "{uv:?} at {p:?}");
                }
            }
        }
    }
}

#[test]
fn large_chunks_break_further_level_by_level() {
    let shape = Fractured::new(
        &ell(),
        &settings(vec![
            Pattern::Voronoi { pieces: 5, seed: 1 },
            Pattern::Voronoi { pieces: 4, seed: 2 },
            Pattern::Slices {
                axis: Axis::Z,
                pieces: 2,
                jitter: 0.5,
                seed: 3,
            },
        ]),
    )
    .unwrap();
    assert!(shape.pieces.iter().any(|p| p.level == 3));
    check_levels(&shape);
    // Bonds say which cut separates their pieces.
    for bond in &shape.bonds {
        let line = |mut i: usize| {
            let mut line = vec![i];
            while let Some(parent) = shape.pieces[i].parent {
                line.push(parent);
                i = parent;
            }
            line.reverse();
            line
        };
        let (a, b) = (line(bond.a), line(bond.b));
        assert_eq!(a[..bond.level], b[..bond.level]);
        assert_ne!(a[bond.level], b[bond.level]);
    }
    assert!(shape.bonds.iter().any(|b| b.level == 1));
    assert!(shape.bonds.iter().any(|b| b.level == 3));
}

#[test]
fn mass_is_volume_times_density_and_the_centre_stays() {
    let shape = Fractured::new(
        &ell(),
        &settings(vec![Pattern::Voronoi {
            pieces: 25,
            seed: 6,
        }]),
    )
    .unwrap();
    let mass: f64 = shape.leaves().map(|i| shape.pieces[i].mass.mass).sum();
    assert!((mass - 5.0 * 2400.0).abs() < 1e-3, "{mass}");
    // The L's centre of mass: a 3 × 1 bar at (1.5, 0.5) and a 1 × 2 post at
    // (0.5, 2).
    let expected = [
        (3.0 * 1.5 + 2.0 * 0.5) / 5.0,
        (3.0 * 0.5 + 2.0 * 2.0) / 5.0,
        0.5,
    ];
    for k in 0..3 {
        let centre: f64 = shape
            .leaves()
            .map(|i| shape.pieces[i].mass.centroid[k] * shape.pieces[i].mass.mass)
            .sum::<f64>()
            / mass;
        assert!((centre - expected[k]).abs() < 1e-5, "{k}: {centre}");
    }
}

#[test]
fn cutting_gives_the_same_pieces_on_any_number_of_threads() {
    let cut = |threads| {
        let shape = Fractured::new(
            &join(sphere(1.0, 16, 24), &inside_out(sphere(0.6, 8, 12))),
            &Settings {
                pool: Pool::new(threads),
                ..settings(vec![Pattern::Voronoi {
                    pieces: 80,
                    seed: 11,
                }])
            },
        )
        .unwrap();
        (
            shape
                .pieces
                .iter()
                .map(|p| p.mesh.clone())
                .collect::<Vec<_>>(),
            shape.bonds,
        )
    };
    let one = cut(1);
    assert_eq!(cut(1), one);
    assert_eq!(cut(4), one);
}

fn refused(mesh: &Mesh) -> MeshError {
    match Fractured::new(mesh, &Settings::default()) {
        Err(FractureError::Mesh(e)) => e,
        other => panic!("expected a refusal, got {:?}", other.map(|s| s.repair)),
    }
}

#[test]
fn faults_that_are_safe_to_mend_are_mended() {
    let cube = Mesh::cuboid(v(1.0, 1.0, 1.0));
    // Inside out.
    let shape = Fractured::new(&inside_out(cube.clone()), &Settings::default()).unwrap();
    assert_eq!(shape.repair.triangles_flipped, 12);
    check_levels(&shape);
    assert!((volume(&shape.pieces[0].mesh) - 1.0).abs() < 1e-6);
    // One face wound the wrong way.
    let mut one = cube.clone();
    one.triangles[4].swap(1, 2);
    let shape = Fractured::new(&one, &Settings::default()).unwrap();
    assert_eq!(shape.repair.triangles_flipped, 1);
    check_levels(&shape);
    // A missing side, which is flat.
    let mut open = cube.clone();
    open.triangles.drain(2..4);
    let shape = Fractured::new(&open, &Settings::default()).unwrap();
    assert_eq!(shape.repair.holes_filled, 1);
    assert!((volume(&shape.pieces[0].mesh) - 1.0).abs() < 1e-6);
    check_levels(&shape);
    // A face given twice and a triangle that has collapsed.
    let mut twice = cube.clone();
    twice.triangles.push(twice.triangles[0]);
    twice.triangles.push([0, 0, 1]);
    let shape = Fractured::new(&twice, &Settings::default()).unwrap();
    assert_eq!(shape.repair.triangles_dropped, 2);
    check_levels(&shape);
}

#[test]
fn faults_with_no_safe_remedy_are_refused_with_the_reason() {
    let cube = Mesh::cuboid(v(1.0, 1.0, 1.0));
    // Two sides meeting at an edge are missing: the hole is not flat.
    let mut bent = cube.clone();
    bent.triangles.drain(0..2);
    bent.triangles.drain(2..4);
    assert_eq!(refused(&bent), MeshError::OpenHole);
    // Two boxes run through each other.
    let through = join(cube.clone(), &moved(cube.clone(), v(0.5, 0.3, 0.2)));
    assert_eq!(refused(&through), MeshError::CrossingFaces);
    // A fin on an edge.
    let mut fin = cube.clone();
    fin.positions.push(v(2.0, 2.0, 2.0));
    fin.normals.clear();
    fin.uvs.clear();
    let [a, b, _] = fin.triangles[0];
    fin.triangles.push([a, b, fin.positions.len() as u32 - 1]);
    assert_eq!(refused(&fin), MeshError::NonManifold);
    // A sheet with two sides and nothing between.
    let sheet = Mesh {
        positions: vec![v(0.0, 0.0, 0.0), v(1.0, 0.0, 0.0), v(0.0, 1.0, 0.0)],
        triangles: vec![[0, 1, 2], [0, 2, 1]],
        ..Mesh::default()
    };
    assert_eq!(refused(&sheet), MeshError::NoVolume);
    let mut broken = cube.clone();
    broken.positions[3].x = f32::NAN;
    assert!(matches!(refused(&broken), MeshError::Malformed(_)));
    assert!(matches!(refused(&Mesh::default()), MeshError::Malformed(_)));
    assert_eq!(
        Fractured::new(
            &cube,
            &settings(vec![Pattern::Voronoi { pieces: 0, seed: 1 }])
        )
        .unwrap_err(),
        FractureError::Pattern
    );
}
