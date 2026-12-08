//! The skin produces nodes, beams and mass the solver steps, and the solved
//! positions are written back onto the skin.

use crash_sim::format::{self, Body, BodyBeam, Material, Node, Plane as BodyPlane};
use crash_sim::mesh::{car_body, Editor, FaceMaterial, Mesh, Paint};
use crash_sim::skin::{compile, MassFrom, Spec};
use crash_sim::vec3::Vec3;
use crash_sim::{Config, Sim};
use std::fs;

fn cfg() -> Config {
    Config {
        duration: 0.05,
        dt: 0.001,
        substeps: 1,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    }
}

fn steel(stiffness: f64, damping: f64) -> Material {
    Material {
        name: "steel".into(),
        stiffness,
        damping,
        yield_strain: None,
        break_strain: None,
        unload_return: None,
        fail_force: None,
    }
}

/// Unit cube with its floor at y = 1, so the ground plane is not in contact.
fn raised_corners() -> Vec<Vec3> {
    let mut pts = Vec::new();
    for z in [0.0, 1.0] {
        for y in [1.0, 2.0] {
            for x in [0.0, 1.0] {
                pts.push(Vec3::new(x, y, z));
            }
        }
    }
    pts
}

fn front_faces(mesh: &Mesh) -> Vec<usize> {
    let max_x = mesh
        .pos
        .iter()
        .map(|p| p.x)
        .fold(f64::NEG_INFINITY, f64::max);
    mesh.faces
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            let c = mesh.face_centroid(*i).unwrap();
            let n = mesh.face_normal(*i).unwrap();
            (c.x - max_x).abs() < 1e-9 && n.x > 0.9
        })
        .map(|(i, _)| i)
        .collect()
}

fn box_body(pts: &[Vec3]) -> Body {
    let nodes = pts
        .iter()
        .enumerate()
        .map(|(i, p)| Node {
            id: i as u32,
            pos: *p,
            mass: 1.0,
        })
        .collect();
    let edges = [
        (0, 1),
        (2, 3),
        (4, 5),
        (6, 7),
        (0, 2),
        (1, 3),
        (4, 6),
        (5, 7),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    let beams = edges
        .iter()
        .map(|&(a, b)| BodyBeam {
            a,
            b,
            material: "steel".into(),
            rest: (pts[a as usize] - pts[b as usize]).length(),
        })
        .collect();
    Body {
        materials: vec![steel(400.0, 20.0)],
        solids: Vec::new(),
        nodes,
        beams,
        tets: Vec::new(),
        groups: Vec::new(),
        velocities: Vec::new(),
        wheels: Vec::new(),
        suspensions: Vec::new(),
        tyres: Vec::new(),
        controls: None,
        planes: Vec::new(),
        welds: Vec::new(),
        cuts: Vec::new(),
        seams: Vec::new(),
        voronoi: None,
    }
}

fn panel() -> Mesh {
    Mesh {
        pos: vec![
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 1.0),
        ],
        faces: vec![vec![0, 1, 2]],
        materials: vec![FaceMaterial::plain()],
    }
}

fn compile_panel(mesh: &Mesh, density: f64) -> crash_sim::skin::Coupled {
    let material = steel(80.0, 5.0);
    let editor = Editor::new(mesh.clone());
    compile(
        &editor,
        &Spec {
            chassis: None,
            mass: MassFrom::Panel {
                thickness_m: 0.01,
                density_kg_m3: density,
            },
            beam_material: "steel",
            materials: &[material],
        },
    )
    .unwrap()
}

#[test]
fn an_unedited_box_compiles_to_the_same_body() {
    let text = fs::read_to_string("scenarios/box.bsn").unwrap();
    let body = format::parse(&text).unwrap();
    let editor = Editor::new(car_body(&body).unwrap());
    let coupled = compile(
        &editor,
        &Spec {
            chassis: Some(&body),
            mass: MassFrom::Inherit,
            beam_material: "box_beam",
            materials: &[],
        },
    )
    .unwrap();
    assert_eq!(coupled.body, body);
    assert_eq!(
        coupled.vertex_node,
        (0..body.nodes.len()).collect::<Vec<_>>()
    );
}

#[test]
fn extruded_nose_contacts_the_wall_and_pushes_the_chassis() {
    let pts = raised_corners();
    let mut body = box_body(&pts);
    body.planes.push(BodyPlane {
        point: Vec3::new(1.2, 1.5, 0.5),
        normal: Vec3::new(-1.0, 0.0, 0.0),
    });
    let mut bare = Sim::from_body(cfg(), &body).unwrap();
    assert_eq!(bare.first_contact_s, None);

    let mut editor = Editor::new(crash_sim::mesh::skin_from_lattice(&pts).unwrap());
    let front = front_faces(editor.mesh());
    assert_eq!(front.len(), 1);
    editor.select(&front).unwrap();
    editor.extrude_selected(0.25).unwrap();
    let coupled = compile(
        &editor,
        &Spec {
            chassis: Some(&body),
            mass: MassFrom::Inherit,
            beam_material: "steel",
            materials: &[],
        },
    )
    .unwrap();
    assert_eq!(coupled.body.nodes.len(), pts.len() + 4);
    assert!(coupled.body.beams.len() > body.beams.len());
    let mut sim = Sim::from_body(cfg(), &coupled.body).unwrap();
    assert_eq!(
        sim.first_contact_s,
        Some(0.0),
        "the nose node starts through the wall, so the solver's contact is already on"
    );

    for _ in 0..30 {
        sim.advance();
        sim.check().expect("coupled step");
        bare.advance();
        bare.check().expect("bare step");
    }

    for i in 0..pts.len() {
        if pts[i].x == 1.0 {
            assert!(
                (bare.pos[i].x - 1.0).abs() < 1e-12,
                "bare front node {i} moved to {}",
                bare.pos[i].x
            );
            assert!(
                sim.pos[i].x < 1.0 - 1e-4,
                "front node {i} was not pushed back by the nose beam: {}",
                sim.pos[i].x
            );
        }
    }
    for &node in coupled.vertex_node.iter().skip(pts.len()) {
        assert!(
            sim.pos[node].x < 1.21,
            "nose node {node} is still at the edited rest {}",
            sim.pos[node].x
        );
    }

    let posed = coupled.pose(editor.mesh(), &sim.pos).unwrap();
    for (v, &node) in coupled.vertex_node.iter().enumerate() {
        let gap = (posed.pos[v] - sim.pos[node]).length();
        assert!(gap < 1e-12, "vertex {v} is {gap} m off its solver node");
    }
    let mut chassis_now = pts.clone();
    for i in 0..pts.len() {
        chassis_now[i] = sim.pos[i];
    }
    let follow = editor.pose(&chassis_now).unwrap();
    let nose = pts.len();
    let gap = (posed.pos[nose] - follow.pos[nose]).length();
    assert!(
        gap > 1e-3,
        "the nose still sits on the chassis node plus the rest offset, gap {gap}"
    );
    assert_eq!(posed.materials, editor.mesh().materials);
}

#[test]
fn a_moved_face_is_the_node_the_beam_pulls_back() {
    let pts = raised_corners();
    let body = box_body(&pts);
    let mut editor = Editor::new(crash_sim::mesh::skin_from_lattice(&pts).unwrap());
    editor.select(&front_faces(editor.mesh())).unwrap();
    editor.move_selected(Vec3::new(0.05, 0.0, 0.0)).unwrap();
    let coupled = compile(
        &editor,
        &Spec {
            chassis: Some(&body),
            mass: MassFrom::Inherit,
            beam_material: "steel",
            materials: &[],
        },
    )
    .unwrap();
    for i in 0..pts.len() {
        if pts[i].x == 1.0 {
            assert!((coupled.body.nodes[i].pos.x - 1.05).abs() < 1e-12);
            assert!((body.nodes[i].pos.x - 1.0).abs() < 1e-12);
        }
    }
    let mut sim = Sim::from_body(cfg(), &coupled.body).unwrap();
    for _ in 0..20 {
        sim.advance();
        sim.check().unwrap();
    }
    let posed = coupled.pose(editor.mesh(), &sim.pos).unwrap();
    for i in 0..pts.len() {
        if pts[i].x == 1.0 {
            assert!(
                sim.pos[i].x < 1.05 - 1e-4,
                "node {i} stayed at the edited position {}",
                sim.pos[i].x
            );
            let edited = editor.mesh().pos[i];
            assert!((posed.pos[i] - sim.pos[i]).length() < 1e-12);
            assert!((posed.pos[i] - edited).length() > 1e-4);
        }
    }
}

#[test]
fn panel_mass_is_what_the_solver_integrates() {
    let light = compile_panel(&panel(), 600.0);
    let heavy = compile_panel(&panel(), 1200.0);
    let mass = |body: &Body| body.nodes.iter().map(|n| n.mass).sum::<f64>();
    assert!(
        (mass(&light.body) - 3.0).abs() < 1e-9,
        "{}",
        mass(&light.body)
    );
    assert!(
        (mass(&heavy.body) - 6.0).abs() < 1e-9,
        "{}",
        mass(&heavy.body)
    );
    assert_eq!(light.body.beams.len(), 3);

    let mut slow = Sim::from_body(cfg(), &light.body).unwrap();
    let mut fast = Sim::from_body(cfg(), &heavy.body).unwrap();
    slow.vel[0] = Vec3::new(1.0, 0.0, 0.0);
    fast.vel[0] = Vec3::new(1.0, 0.0, 0.0);
    for _ in 0..40 {
        slow.advance();
        fast.advance();
        slow.check().unwrap();
        fast.check().unwrap();
    }
    let light_speed = slow.vel[0].length();
    let heavy_speed = fast.vel[0].length();
    assert!(
        light_speed < heavy_speed,
        "light {light_speed} m/s should have slowed more than heavy {heavy_speed} m/s"
    );
    assert!(light_speed > 0.0 && heavy_speed < 1.0);
    let posed = light.pose(&panel(), &slow.pos).unwrap();
    assert_eq!(posed.pos, slow.pos);
}

#[test]
fn paint_does_not_change_the_mass_or_the_beams() {
    let bare = compile_panel(&panel(), 600.0);
    let mut editor = Editor::new(panel());
    editor.select(&[0]).unwrap();
    editor
        .paint_selected(FaceMaterial::new("primer", Paint::new(0.2, 0.3, 0.4).unwrap()).unwrap())
        .unwrap();
    let material = steel(80.0, 5.0);
    let painted = compile(
        &editor,
        &Spec {
            chassis: None,
            mass: MassFrom::Panel {
                thickness_m: 0.01,
                density_kg_m3: 600.0,
            },
            beam_material: "steel",
            materials: &[material],
        },
    )
    .unwrap();
    assert_eq!(painted.body.nodes, bare.body.nodes);
    assert_eq!(painted.body.beams, bare.body.beams);
    assert_eq!(
        painted
            .pose(
                editor.mesh(),
                &painted.body.nodes.iter().map(|n| n.pos).collect::<Vec<_>>()
            )
            .unwrap()
            .materials[0]
            .name,
        "primer"
    );
}

#[test]
fn new_nose_nodes_join_the_group_of_the_node_they_follow() {
    let text = fs::read_to_string("scenarios/box.bsn").unwrap();
    let body = format::parse(&text).unwrap();
    let mut editor = Editor::new(car_body(&body).unwrap());
    editor.select(&front_faces(editor.mesh())).unwrap();
    editor.extrude_selected(0.2).unwrap();
    let coupled = compile(
        &editor,
        &Spec {
            chassis: Some(&body),
            mass: MassFrom::Inherit,
            beam_material: "box_beam",
            materials: &[],
        },
    )
    .unwrap();
    let front = coupled
        .body
        .groups
        .iter()
        .find(|g| g.name == "front")
        .unwrap();
    let new_ids: Vec<u32> = coupled.body.nodes[body.nodes.len()..]
        .iter()
        .map(|n| n.id)
        .collect();
    assert!(!new_ids.is_empty());
    for id in &new_ids {
        assert!(front.nodes.contains(id), "node {id} was not added to front");
    }
}

#[test]
fn panel_mass_is_added_on_top_of_the_chassis_mass() {
    let pts = raised_corners();
    let body = box_body(&pts);
    let editor = Editor::new(crash_sim::mesh::skin_from_lattice(&pts).unwrap());
    let coupled = compile(
        &editor,
        &Spec {
            chassis: Some(&body),
            mass: MassFrom::Panel {
                thickness_m: 0.01,
                density_kg_m3: 100.0,
            },
            beam_material: "steel",
            materials: &[],
        },
    )
    .unwrap();
    let sum = coupled.body.nodes.iter().map(|n| n.mass).sum::<f64>();
    assert!(
        (sum - 14.0).abs() < 1e-9,
        "8 kg of chassis plus 6 m² * 0.01 m * 100 kg/m³ should be 14 kg, got {sum}"
    );
    let sim = Sim::from_body(cfg(), &coupled.body).unwrap();
    let solved = sim.mass.iter().sum::<f64>();
    assert!((solved - 14.0).abs() < 1e-9, "solver mass {solved}");
}

#[test]
fn a_free_mesh_cannot_inherit_a_chassis_mass() {
    let editor = Editor::new(panel());
    let material = steel(80.0, 5.0);
    let err = compile(
        &editor,
        &Spec {
            chassis: None,
            mass: MassFrom::Inherit,
            beam_material: "steel",
            materials: &[material],
        },
    )
    .unwrap_err();
    assert!(err.contains("panel"), "{err}");
}
