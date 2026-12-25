//! Procedural track ribbon. A broken generator, a moved centreline or a flipped
//! barrier normal fails these tests. Lap timing is compared, not retuned.

use crash_sim::format::Material;
use crash_sim::mesh::{parse_mesh, write_mesh, Editor};
use crash_sim::skin::{compile, MassFrom, Spec};
use crash_race::track::{LapTimer, Track};
use desktop_studio::crash_race_host::track_mesh::{
    generate, Ribbon, MAT_ASPHALT, MAT_BARRIER, MAT_CURB, MAT_GRASS, MAX_STATIONS,
};
use crash_sim::vec3::Vec3;
use std::fs;

fn ribbon(n: usize, bank: f64, curb: f64, grass: f64, wall: f64) -> Ribbon {
    Ribbon {
        banking: vec![bank; n],
        curb_m: curb,
        grass_m: grass,
        wall_m: wall,
    }
}

fn rectangle() -> Track {
    Track::parse(
        "track 1\nwidth 8\nstart 0\ngrid 1\ncheckpoint 2\npoint 0 0\npoint 40 0\npoint 40 20\npoint 0 20\n",
    )
    .unwrap()
}

fn circle(n: usize, radius: f64, width: f64) -> Track {
    let mut points = Vec::with_capacity(n);
    for i in 0..n {
        let a = (i as f64) * std::f64::consts::TAU / (n as f64);
        points.push([radius * a.cos(), radius * a.sin()]);
    }
    Track {
        points,
        widths: vec![width; n],
        start: 0,
        checkpoints: vec![n / 2],
        grid: 1.0,
    }
}

fn steel() -> Material {
    Material {
        name: "steel".into(),
        stiffness: 1000.0,
        damping: 10.0,
        yield_strain: None,
        break_strain: None,
        unload_return: None,
        fail_force: None,
    }
}

#[test]
fn a_flat_rectangle_is_a_painted_ribbon_and_the_track_is_copied() {
    let track = rectangle();
    let built = generate(&track, &ribbon(4, 0.0, 1.0, 1.0, 1.0)).unwrap();
    assert_eq!(built.track, track);
    assert_eq!(built.mesh.pos.len(), 4 * 8);
    assert_eq!(built.mesh.faces.len(), 4 * 7);
    assert_eq!(built.barrier_faces.len(), 8);
    assert_eq!(built.barrier_planes.len(), 8);

    let text = write_mesh(&built.mesh);
    assert_eq!(write_mesh(&parse_mesh(&text).unwrap()), text);
    assert!(text.starts_with(
        "bsm 2\nmaterial asphalt 0.15 0.15 0.16\nmaterial curb 0.9 0.2 0.15\nmaterial grass 0.25 0.5 0.2\nmaterial barrier 0.8 0.8 0.82\n"
    ));
    assert_eq!(
        write_mesh(
            &generate(&track, &ribbon(4, 0.0, 1.0, 1.0, 1.0))
                .unwrap()
                .mesh
        ),
        text
    );

    for (i, face) in built.mesh.faces.iter().enumerate() {
        let name = built.mesh.materials[i].name.as_str();
        let kind = i % 7;
        let expect = match kind {
            0 => MAT_ASPHALT,
            1 | 2 => MAT_CURB,
            3 | 4 => MAT_GRASS,
            _ => MAT_BARRIER,
        };
        assert_eq!(name, expect);
        let normal = built.mesh.face_normal(i).unwrap();
        if kind == 0 {
            assert!(normal.y > 0.9, "asphalt normal {normal:?}");
        }
        assert_eq!(face.len(), 4);
    }

    // Bank 0 keeps the asphalt on y = 0, and the two asphalt edges are one width apart.
    let left = built.mesh.pos[3];
    let right = built.mesh.pos[4];
    assert_eq!(left.y, 0.0);
    assert_eq!(right.y, 0.0);
    let mid = (left + right) * 0.5;
    assert!(mid.x.abs() < 1e-12 && mid.z.abs() < 1e-12, "{mid:?}");
    let span = (right - left).length();
    assert!((span - 8.0).abs() < 1e-9, "span {span}");

    for (k, plane) in built.barrier_planes.iter().enumerate() {
        let segment = k / 2;
        let c = Vec3::new(track.points[segment][0], 0.0, track.points[segment][1]);
        let d = plane.distance(c);
        assert!(d > 1.0, "segment {segment} centreline distance {d}");
        assert!(plane.distance(plane.point - plane.normal) < -0.5);
    }
}

#[test]
fn a_point_width_override_changes_only_that_station() {
    let track = Track::parse(
        "track 1\nwidth 8\nstart 0\ngrid 1\ncheckpoint 2\npoint 0 0\npoint 10 0 width 4\npoint 10 10\npoint 0 10\n",
    )
    .unwrap();
    let built = generate(&track, &ribbon(4, 0.0, 1.0, 1.0, 1.0)).unwrap();
    let span = |station: usize| {
        let left = built.mesh.pos[station * 8 + 3];
        let right = built.mesh.pos[station * 8 + 4];
        (right - left).length()
    };
    assert!((span(0) - 8.0).abs() < 1e-9, "{}", span(0));
    assert!((span(1) - 4.0).abs() < 1e-9, "{}", span(1));
    assert_eq!(built.track.widths[1], 4.0);
    assert_eq!(built.track.checkpoints, vec![2]);
    assert_eq!(built.track.grid, 1.0);
    assert_eq!(built.track.start, 0);
}

#[test]
fn the_oval_centreline_and_one_gate_crossing_are_unchanged() {
    let text = fs::read_to_string("../../domains/physics/crash-sim/scenarios/tracks/oval.track").unwrap();
    let track = Track::parse(&text).unwrap();
    let n = track.points.len();
    let built = generate(&track, &ribbon(n, 0.0, 0.5, 0.5, 0.4)).unwrap();
    assert_eq!(built.track, track);
    assert!(track.on_track(Vec3::new(track.points[0][0], 0.3, track.points[0][1])));
    assert!(!track.on_track(Vec3::new(1.0e3, 0.0, 1.0e3)));

    let g = track.gate(track.start);
    let mid_x = (g.a[0] + g.b[0]) * 0.5;
    let mid_z = (g.a[1] + g.b[1]) * 0.5;
    let back = Vec3::new(mid_x - g.tangent[0], 0.5, mid_z - g.tangent[1]);
    let fwd = Vec3::new(mid_x + g.tangent[0], 0.5, mid_z + g.tangent[1]);
    let mut original = LapTimer::new(&track);
    let mut copied = LapTimer::new(&built.track);
    let a = original.update(back, fwd, 0.0, 1.0).unwrap();
    let b = copied.update(back, fwd, 0.0, 1.0).unwrap();
    assert!(!a.is_empty(), "the step did not cross the start gate");
    assert_eq!(a, b);

    let again = generate(&track, &ribbon(n, 0.0, 0.5, 0.5, 0.4)).unwrap();
    assert_eq!(write_mesh(&built.mesh), write_mesh(&again.mesh));
}

#[test]
fn a_mild_bank_stays_on_the_free_side_and_a_right_angle_does_not() {
    let track = circle(16, 50.0, 8.0);
    let built = generate(&track, &ribbon(16, 0.2, 1.0, 1.0, 1.0)).unwrap();
    for (i, face) in built.mesh.faces.iter().enumerate() {
        if built.mesh.materials[i].name == MAT_ASPHALT {
            assert!(built.mesh.face_normal(i).unwrap().y > 0.0);
            assert_eq!(face.len(), 4);
        }
    }
    for (k, plane) in built.barrier_planes.iter().enumerate() {
        let segment = k / 2;
        let c = Vec3::new(track.points[segment][0], 0.0, track.points[segment][1]);
        assert!(plane.distance(c) > 0.5);
    }
    let err = generate(
        &track,
        &ribbon(16, std::f64::consts::FRAC_PI_2, 1.0, 1.0, 1.0),
    )
    .unwrap_err();
    assert!(err.contains("pi/2"), "{err}");
    let err = generate(&track, &ribbon(16, -2.0, 1.0, 1.0, 1.0)).unwrap_err();
    assert!(err.contains("pi/2"), "{err}");
}

#[test]
fn a_ribbon_that_crosses_itself_or_the_driving_line_is_refused() {
    // A sampled circle wider than its radius puts the centreline on the wall
    // side of the inner barrier. The offset polygon is still simple, so this
    // is the driving-line check, not the polyline check.
    let wide = circle(8, 10.0, 30.0);
    let err = generate(&wide, &ribbon(8, 0.0, 1.0, 1.0, 1.0)).unwrap_err();
    assert!(err.contains("through the wall"), "{err}");

    // A rectangular notch. The centreline does not meet itself. The two prongs
    // are 6 m apart and each barrier edge stands 4 m off its centreline, so
    // those edges cross.
    let notch = Track::parse(
        "track 1\nwidth 4\nstart 0\ngrid 1\ncheckpoint 4\n\
         point 0 0\npoint 10 0\npoint 10 10\npoint 8 10\n\
         point 8 2\npoint 2 2\npoint 2 10\npoint 0 10\n",
    )
    .unwrap();
    let err = generate(&notch, &ribbon(8, 0.0, 1.0, 1.0, 1.0)).unwrap_err();
    assert!(err.contains("meets itself"), "{err}");
}

#[test]
fn opposite_banks_that_lean_the_wall_over_the_driving_line_are_refused() {
    let track = Track::parse(
        "track 1\nwidth 0.4\nstart 0\ngrid 1\ncheckpoint 3\npoint 0 0\npoint 30 0\npoint 60 0\npoint 100 0\npoint 100 40\npoint 0 40\n",
    )
    .unwrap();
    let mut banks = vec![0.0; 6];
    banks[1] = -1.4;
    banks[2] = -0.8;
    let err = generate(
        &track,
        &Ribbon {
            banking: banks,
            curb_m: 0.15,
            grass_m: 0.15,
            wall_m: 10.0,
        },
    )
    .unwrap_err();
    assert!(err.contains("through the wall"), "{err}");
}

#[test]
fn bad_ribbon_arguments_are_refused() {
    let track = rectangle();
    let err = generate(&track, &ribbon(4, 0.0, 0.0, 1.0, 1.0)).unwrap_err();
    assert!(err.contains("curb width"), "{err}");
    let err = generate(&track, &ribbon(4, 0.0, 1.0, -1.0, 1.0)).unwrap_err();
    assert!(err.contains("grass width"), "{err}");
    let err = generate(&track, &ribbon(4, f64::NAN, 1.0, 1.0, 1.0)).unwrap_err();
    assert!(err.contains("banking at point 0"), "{err}");
    let mut short = ribbon(4, 0.0, 1.0, 1.0, 1.0);
    short.banking.pop();
    let err = generate(&track, &short).unwrap_err();
    assert!(err.contains("banking has 3"), "{err}");

    let mut huge = circle(3, 10.0, 4.0);
    huge.points = vec![[0.0, 0.0]; MAX_STATIONS + 1];
    huge.widths = vec![4.0; MAX_STATIONS + 1];
    huge.checkpoints = vec![1];
    let err = generate(&huge, &ribbon(huge.points.len(), 0.0, 1.0, 1.0, 1.0)).unwrap_err();
    assert!(err.contains("at most"), "{err}");
}

#[test]
fn barrier_faces_compile_to_nodes_and_beams() {
    let track = rectangle();
    let built = generate(&track, &ribbon(4, 0.0, 1.0, 1.0, 1.0)).unwrap();
    let editor = Editor::new(built.mesh.clone());
    let materials = [steel()];
    let coupled = compile(
        &editor,
        &Spec {
            chassis: None,
            mass: MassFrom::Panel {
                thickness_m: 0.02,
                density_kg_m3: 200.0,
            },
            beam_material: "steel",
            materials: &materials,
        },
    )
    .unwrap();
    assert_eq!(coupled.body.nodes.len(), built.mesh.pos.len());
    assert!(coupled.body.beams.iter().all(|b| b.rest > 0.0));
    assert!(coupled.body.nodes.iter().all(|n| n.mass > 0.0));
    // The planes are the same faces a caller would append. Their normals are unit length.
    for plane in &built.barrier_planes {
        let len = plane.normal.length();
        assert!((len - 1.0).abs() < 1e-12, "{len}");
    }
}
