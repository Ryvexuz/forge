//! Sculpt strokes on a mesh. A broken brush, falloff, mirror or undo fails these tests.
//! Nothing here runs a crash pulse.

use crash_sim::format::Material;
use crash_sim::mesh::{write_mesh, Editor, FaceMaterial, Mesh};
use crash_sim::sculpt::{apply, falloff, Brush, Stroke};
use crash_sim::skin::{compile, MassFrom, Spec};
use crash_sim::vec3::Vec3;

fn box_corners() -> Vec<Vec3> {
    let mut pts = Vec::new();
    for z in [0.0, 1.0] {
        for y in [0.0, 1.0] {
            for x in [0.0, 1.0] {
                pts.push(Vec3::new(x, y, z));
            }
        }
    }
    pts
}

fn unit_box() -> Mesh {
    crash_sim::mesh::skin_from_lattice(&box_corners()).expect("unit box")
}

fn tri() -> Mesh {
    Mesh {
        pos: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
        ],
        faces: vec![vec![0, 1, 2], vec![0, 1, 3]],
        materials: vec![FaceMaterial::plain(), FaceMaterial::plain()],
    }
}

fn smooth_tri() -> Mesh {
    Mesh {
        pos: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.5, 0.0, 0.0),
            Vec3::new(0.0, 0.5, 0.0),
        ],
        faces: vec![vec![0, 1, 2]],
        materials: vec![FaceMaterial::plain()],
    }
}

/// Positive-z triangle and its exact mirror across z = 0, sharing the origin.
fn mirrored() -> Mesh {
    Mesh {
        pos: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(0.0, 1.0, 1.0),
            Vec3::new(1.0, 0.0, -1.0),
            Vec3::new(0.0, 1.0, -1.0),
        ],
        faces: vec![vec![0, 1, 2], vec![0, 4, 3]],
        materials: vec![FaceMaterial::plain(), FaceMaterial::plain()],
    }
}

fn stroke(center: Vec3, radius: f64, brush: Brush, mirror_z: bool) -> Stroke {
    Stroke {
        center,
        radius,
        brush,
        mirror_z,
    }
}

#[test]
fn falloff_is_one_at_the_centre_and_zero_on_the_boundary() {
    assert_eq!(falloff(0.0, 2.0), 1.0);
    assert_eq!(falloff(-1.0, 2.0), 1.0);
    assert_eq!(falloff(1.0, 2.0), 0.5);
    assert_eq!(falloff(2.0, 2.0), 0.0);
    assert_eq!(falloff(3.0, 2.0), 0.0);
    assert_eq!(falloff(0.0, 0.0), 0.0);
    assert_eq!(falloff(0.0, f64::NAN), 0.0);
}

#[test]
fn a_stroke_uses_the_falloff_and_leaves_the_boundary_put() {
    let mut ed = Editor::new(tri());
    let faces = ed.mesh().faces.clone();
    let mats = ed.mesh().materials.clone();
    apply(
        &mut ed,
        &stroke(
            Vec3::ZERO,
            2.0,
            Brush::Stroke {
                tangent: Vec3::new(0.0, 0.0, 0.25),
            },
            false,
        ),
    )
    .unwrap();
    let p = &ed.mesh().pos;
    assert_eq!(p[0], Vec3::new(0.0, 0.0, 0.25));
    assert_eq!(p[1], Vec3::new(1.0, 0.0, 0.125));
    assert_eq!(p[2], Vec3::new(0.0, 1.0, 0.125));
    assert_eq!(p[3], Vec3::new(2.0, 0.0, 0.0));
    assert_eq!(ed.mesh().faces, faces);
    assert_eq!(ed.mesh().materials, mats);
    assert_eq!(ed.undo_depth(), 1);
}

#[test]
fn inflate_follows_the_outward_corner_normal_and_undo_restores_the_bytes() {
    let mut ed = Editor::new(unit_box());
    ed.select(&[0]).unwrap();
    let before = write_mesh(ed.mesh());
    let faces = ed.mesh().faces.clone();
    let rest: Vec<Vec3> = ed.mesh().pos.clone();
    let corner = rest[7];
    assert_eq!(corner, Vec3::new(1.0, 1.0, 1.0));
    apply(
        &mut ed,
        &stroke(corner, 0.5, Brush::Inflate { distance: 0.1 }, false),
    )
    .unwrap();
    let normal = Vec3::new(1.0, 1.0, 1.0).try_normalize_scaled().unwrap();
    let expected = corner + normal * 0.1;
    assert_eq!(ed.mesh().pos[7], expected);
    for (i, &r) in rest.iter().enumerate().take(7) {
        assert_eq!(ed.mesh().pos[i], r);
    }
    assert_eq!(ed.mesh().faces, faces);
    assert_eq!(ed.selected(), &std::collections::BTreeSet::from([0]));
    assert_eq!(ed.follow(7).unwrap().1, normal * 0.1);
    let posed = ed.pose(&rest).unwrap();
    assert_eq!(posed.pos, ed.mesh().pos);
    assert!(ed.undo());
    assert_eq!(write_mesh(ed.mesh()), before);
    assert_eq!(ed.follow(7).unwrap().1, Vec3::ZERO);
    assert!(ed.redo());
    assert_eq!(ed.mesh().pos[7], expected);
    assert!(!ed.redo());
}

#[test]
fn smooth_moves_every_vertex_from_the_positions_before_the_stroke() {
    let mut ed = Editor::new(smooth_tri());
    let faces = ed.mesh().faces.clone();
    apply(
        &mut ed,
        &stroke(Vec3::ZERO, 1.0, Brush::Smooth { amount: 1.0 }, false),
    )
    .unwrap();
    assert_eq!(ed.mesh().pos[0], Vec3::new(0.25, 0.25, 0.0));
    assert_eq!(ed.mesh().pos[1], Vec3::new(0.25, 0.125, 0.0));
    assert_eq!(ed.mesh().pos[2], Vec3::new(0.125, 0.25, 0.0));
    assert_eq!(ed.mesh().faces, faces);
    assert_eq!(ed.undo_depth(), 1);
}

#[test]
fn a_collapsed_edge_is_refused_and_does_not_eat_the_redo() {
    let mut ed = Editor::new(tri());
    let before = write_mesh(ed.mesh());
    ed.select(&[0]).unwrap();
    ed.move_selected(Vec3::new(0.0, 0.0, 0.25)).unwrap();
    let moved = write_mesh(ed.mesh());
    assert!(ed.undo());
    let err = apply(
        &mut ed,
        &stroke(
            Vec3::ZERO,
            0.4,
            Brush::Stroke {
                tangent: Vec3::new(1.0, 0.0, 0.0),
            },
            false,
        ),
    )
    .unwrap_err();
    assert!(err.contains("collapses the edge"), "{err}");
    assert_eq!(write_mesh(ed.mesh()), before);
    assert_eq!(ed.undo_depth(), 0);
    assert!(ed.redo());
    assert_eq!(write_mesh(ed.mesh()), moved);
}

#[test]
fn mirror_copies_the_positive_side_and_clears_z_on_the_plane() {
    let mut ed = Editor::new(mirrored());
    apply(
        &mut ed,
        &stroke(
            Vec3::new(1.0, 0.0, 1.0),
            0.5,
            Brush::Stroke {
                tangent: Vec3::new(0.0, 0.25, 0.125),
            },
            true,
        ),
    )
    .unwrap();
    assert_eq!(ed.mesh().pos[1], Vec3::new(1.0, 0.25, 1.125));
    assert_eq!(ed.mesh().pos[3], Vec3::new(1.0, 0.25, -1.125));
    assert_eq!(ed.mesh().pos[0], Vec3::new(0.0, 0.0, 0.0));
    assert_eq!(ed.mesh().pos[2], Vec3::new(0.0, 1.0, 1.0));
    assert_eq!(ed.mesh().pos[4], Vec3::new(0.0, 1.0, -1.0));

    let mut plane = Editor::new(mirrored());
    apply(
        &mut plane,
        &stroke(
            Vec3::ZERO,
            0.4,
            Brush::Stroke {
                tangent: Vec3::new(0.25, 0.0, 0.5),
            },
            true,
        ),
    )
    .unwrap();
    assert_eq!(plane.mesh().pos[0], Vec3::new(0.25, 0.0, 0.0));
    assert_eq!(plane.mesh().pos[1], Vec3::new(1.0, 0.0, 1.0));
}

#[test]
fn mirror_refuses_a_brush_that_only_hits_the_negative_side_or_has_no_partner() {
    let mut ed = Editor::new(mirrored());
    let before = write_mesh(ed.mesh());
    let err = apply(
        &mut ed,
        &stroke(
            Vec3::new(1.0, 0.0, -1.0),
            0.4,
            Brush::Stroke {
                tangent: Vec3::new(0.0, 0.25, 0.0),
            },
            true,
        ),
    )
    .unwrap_err();
    assert!(err.contains("hits no vertex"), "{err}");
    assert_eq!(write_mesh(ed.mesh()), before);

    let off = Mesh {
        pos: vec![
            Vec3::new(0.0, 0.0, 0.5),
            Vec3::new(1.0, 0.0, 0.5),
            Vec3::new(0.0, 1.0, 0.5),
        ],
        faces: vec![vec![0, 1, 2]],
        materials: vec![FaceMaterial::plain()],
    };
    let mut ed = Editor::new(off);
    let before = write_mesh(ed.mesh());
    let err = apply(
        &mut ed,
        &stroke(
            Vec3::new(0.0, 0.0, 0.5),
            0.4,
            Brush::Stroke {
                tangent: Vec3::new(0.0, 0.0, 0.1),
            },
            true,
        ),
    )
    .unwrap_err();
    assert!(err.contains("no mirror"), "{err}");
    assert_eq!(write_mesh(ed.mesh()), before);

    let dup = Mesh {
        pos: vec![
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(1.0, 0.0, 1.0),
            Vec3::new(0.0, 1.0, 1.0),
            Vec3::new(0.0, 0.0, 1.0),
        ],
        faces: vec![vec![0, 1, 2], vec![3, 1, 2]],
        materials: vec![FaceMaterial::plain(), FaceMaterial::plain()],
    };
    let mut ed = Editor::new(dup);
    let err = apply(
        &mut ed,
        &stroke(
            Vec3::new(0.0, 0.0, 1.0),
            0.4,
            Brush::Stroke {
                tangent: Vec3::new(0.0, 0.0, 0.1),
            },
            true,
        ),
    )
    .unwrap_err();
    assert!(err.contains("same position"), "{err}");
}

#[test]
fn a_pure_z_stroke_on_the_mirror_plane_hits_nothing() {
    let mut ed = Editor::new(mirrored());
    let before = write_mesh(ed.mesh());
    let err = apply(
        &mut ed,
        &stroke(
            Vec3::ZERO,
            0.4,
            Brush::Stroke {
                tangent: Vec3::new(0.0, 0.0, 0.25),
            },
            true,
        ),
    )
    .unwrap_err();
    assert!(err.contains("hits no vertex"), "{err}");
    assert_eq!(write_mesh(ed.mesh()), before);
    assert_eq!(ed.undo_depth(), 0);
}

#[test]
fn bad_stroke_arguments_are_refused_before_any_edit() {
    let mut ed = Editor::new(unit_box());
    let before = write_mesh(ed.mesh());
    let corner = ed.mesh().pos[7];
    let cases = [
        stroke(corner, 0.0, Brush::Inflate { distance: 0.1 }, false),
        stroke(corner, -1.0, Brush::Inflate { distance: 0.1 }, false),
        stroke(corner, f64::NAN, Brush::Inflate { distance: 0.1 }, false),
        stroke(
            Vec3::new(f64::NAN, 0.0, 0.0),
            1.0,
            Brush::Inflate { distance: 0.1 },
            false,
        ),
        stroke(corner, 0.5, Brush::Inflate { distance: 0.0 }, false),
        stroke(
            corner,
            0.5,
            Brush::Stroke {
                tangent: Vec3::ZERO,
            },
            false,
        ),
        stroke(corner, 0.5, Brush::Smooth { amount: 0.0 }, false),
        stroke(corner, 0.5, Brush::Smooth { amount: 1.5 }, false),
        stroke(
            Vec3::new(100.0, 100.0, 100.0),
            0.1,
            Brush::Inflate { distance: 0.1 },
            false,
        ),
    ];
    for s in cases {
        let err = apply(&mut ed, &s).unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(write_mesh(ed.mesh()), before);
        assert_eq!(ed.undo_depth(), 0);
    }
}

#[test]
fn the_same_stroke_twice_from_the_same_mesh_matches() {
    let run = || {
        let mut ed = Editor::new(unit_box());
        apply(
            &mut ed,
            &stroke(
                Vec3::new(1.0, 1.0, 1.0),
                0.5,
                Brush::Inflate { distance: 0.1 },
                false,
            ),
        )
        .unwrap();
        write_mesh(ed.mesh())
    };
    assert_eq!(run(), run());
}

#[test]
fn a_sculpted_skin_still_compiles_to_beams_of_positive_length() {
    let mut ed = Editor::new(unit_box());
    apply(
        &mut ed,
        &stroke(
            Vec3::new(1.0, 1.0, 1.0),
            0.5,
            Brush::Inflate { distance: 0.02 },
            false,
        ),
    )
    .unwrap();
    let materials = [Material {
        name: "steel".into(),
        stiffness: 1000.0,
        damping: 10.0,
        yield_strain: None,
        break_strain: None,
        unload_return: None,
        fail_force: None,
    }];
    let coupled = compile(
        &ed,
        &Spec {
            chassis: None,
            mass: MassFrom::Panel {
                thickness_m: 0.01,
                density_kg_m3: 100.0,
            },
            beam_material: "steel",
            materials: &materials,
        },
    )
    .unwrap();
    assert_eq!(coupled.body.nodes.len(), ed.mesh().pos.len());
    assert!(!coupled.body.beams.is_empty());
    assert!(coupled.body.beams.iter().all(|b| b.rest > 0.0));
    assert!(coupled.body.nodes.iter().all(|n| n.mass > 0.0));
}
