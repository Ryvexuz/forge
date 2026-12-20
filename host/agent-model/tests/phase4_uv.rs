//! Phase 4B: deterministic LSCM UV unwrap, chart packing and OBJ UV export.

mod common;

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, PermissionScope};
use agent_model::export::{ExportFormat, ExportOptions, export_bytes_with, export_to_with};
use agent_model::inspect::inspect;
use agent_model::threemf::MeshPart;
use agent_model::uv::{self, UvAtlas, UvOptions, lscm_chart, unwrap_meshes};
use agent_model::{
    BrepBackend, ErrorCode, EvalOptions, InspectRequest, McpServer, ModelError, ModelSession,
    ServerConfig,
};
use common::{Client, backends, f, get, s, scratch, session, text};

// ---------------------------------------------------------------------------------------------
// Helpers

type V3 = [f64; 3];
type Tris = Vec<[usize; 3]>;

fn eval(ses: &mut ModelSession, code: &str) {
    ses.eval(code, &EvalOptions::default())
        .unwrap_or_else(|e| panic!("eval failed: {e}\n{code}"));
}

fn mesh(name: &str, vertices: Vec<V3>, triangles: Vec<[usize; 3]>) -> MeshPart {
    MeshPart {
        name: name.into(),
        vertices,
        triangles,
    }
}

/// `nx` x `ny` grid of unit-ish cells (spacing `dx`, `dy`) in the XY plane, counter-clockwise.
fn grid(nx: usize, ny: usize, dx: f64, dy: f64) -> (Vec<V3>, Vec<[usize; 3]>) {
    let mut v = Vec::new();
    for j in 0..=ny {
        for i in 0..=nx {
            // A little shear keeps the triangles non-uniform.
            v.push([i as f64 * dx + 0.1 * j as f64, j as f64 * dy, 0.0]);
        }
    }
    let id = |i: usize, j: usize| j * (nx + 1) + i;
    let mut t = Vec::new();
    for j in 0..ny {
        for i in 0..nx {
            t.push([id(i, j), id(i + 1, j), id(i + 1, j + 1)]);
            t.push([id(i, j), id(i + 1, j + 1), id(i, j + 1)]);
        }
    }
    (v, t)
}

/// Rotates about an arbitrary axis and translates (an isometry of R^3).
fn tilt(v: &[V3]) -> Vec<V3> {
    let (a, b) = (0.7f64, -0.4f64);
    v.iter()
        .map(|p| {
            // Rotate about x by a, then about z by b.
            let y = p[1] * a.cos() - p[2] * a.sin();
            let z = p[1] * a.sin() + p[2] * a.cos();
            let x = p[0] * b.cos() - y * b.sin();
            let y2 = p[0] * b.sin() + y * b.cos();
            [x + 5.0, y2 - 3.0, z + 2.0]
        })
        .collect()
}

fn d3(a: V3, b: V3) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn d2(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

fn area_uv(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    0.5 * ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]))
}

/// Brute-force interior intersection of two triangles (independent separating-axis test).
fn overlap_brute(a: &[[f64; 2]; 3], b: &[[f64; 2]; 3]) -> bool {
    for t in [a, b] {
        for k in 0..3 {
            let (p, q) = (t[k], t[(k + 1) % 3]);
            let n = [q[1] - p[1], p[0] - q[0]];
            let pr = |u: &[[f64; 2]; 3]| {
                let d: Vec<f64> = u.iter().map(|x| x[0] * n[0] + x[1] * n[1]).collect();
                (
                    d.iter().cloned().fold(f64::INFINITY, f64::min),
                    d.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
                )
            };
            let ((a0, a1), (b0, b1)) = (pr(a), pr(b));
            let tol = 1e-9 * (n[0].abs() + n[1].abs());
            if a1 <= b0 + tol || b1 <= a0 + tol {
                return false;
            }
        }
    }
    true
}

/// Structural checks every packed atlas must pass.
fn check_atlas(a: &UvAtlas, margin: f64) {
    let m = &a.metrics;
    assert_eq!(m.flipped_triangles, 0, "no flipped triangles");
    assert_eq!(m.overlap_count, 0, "no overlaps");
    let mut all = Vec::new();
    for p in &a.parts {
        assert_eq!(p.tri_uv.len(), p.triangles.len());
        for q in &p.uvs {
            for c in q {
                assert!(c.is_finite(), "finite UV");
                assert!(
                    *c >= margin - 1e-12 && *c <= 1.0 - margin + 1e-12,
                    "UV {c} inside [margin, 1 - margin]"
                );
            }
        }
        // Each vt belongs to exactly one 3D vertex (per-corner UVs split only at seams).
        let mut owner = vec![usize::MAX; p.uvs.len()];
        for (t, uvt) in p.triangles.iter().zip(&p.tri_uv) {
            for k in 0..3 {
                let o = &mut owner[uvt[k]];
                assert!(*o == usize::MAX || *o == t[k], "vt shared by two vertices");
                *o = t[k];
            }
            let q = uvt.map(|i| p.uvs[i]);
            assert!(area_uv(q[0], q[1], q[2]) > 0.0, "positive orientation");
            all.push(q);
        }
        assert!(owner.iter().all(|&o| o != usize::MAX), "every vt is used");
    }
    // Independent brute-force overlap check.
    for i in 0..all.len() {
        for j in i + 1..all.len() {
            assert!(
                !overlap_brute(&all[i], &all[j]),
                "triangles {i} and {j} overlap"
            );
        }
    }
    // Island boxes are separated by the gutter.
    for (i, c) in a.charts.iter().enumerate() {
        for d in &a.charts[i + 1..] {
            let gap_u = (d.bbox[0] - c.bbox[2]).max(c.bbox[0] - d.bbox[2]);
            let gap_v = (d.bbox[1] - c.bbox[3]).max(c.bbox[1] - d.bbox[3]);
            assert!(
                gap_u.max(gap_v) >= margin - 1e-9,
                "islands closer than the margin: {gap_u} {gap_v}"
            );
        }
    }
    assert!(m.total_uv_area > 0.0 && m.total_uv_area <= 1.0);
    assert!(m.packing_efficiency > 0.0 && m.packing_efficiency <= 1.0 + 1e-9);
}

fn uv_session(ses: &ModelSession, part: Option<&str>, opts: &UvOptions) -> UvAtlas {
    uv::unwrap_session(ses, part, opts).unwrap_or_else(|e| panic!("unwrap failed: {e}"))
}

fn uv_req(part: Option<&str>) -> InspectRequest {
    InspectRequest {
        what: Some("uv".into()),
        part: part.map(str::to_string),
        ..Default::default()
    }
}

/// Parsed OBJ: object names, `v`, `vt` and faces of `(v, vt)` 0-based pairs.
struct Obj {
    objects: Vec<String>,
    v: Vec<V3>,
    vt: Vec<[f64; 2]>,
    f: Vec<[(usize, usize); 3]>,
}

fn parse_obj(bytes: &[u8]) -> Obj {
    let text = std::str::from_utf8(bytes).expect("OBJ is UTF-8");
    let mut o = Obj {
        objects: Vec::new(),
        v: Vec::new(),
        vt: Vec::new(),
        f: Vec::new(),
    };
    for line in text.lines() {
        let mut it = line.split(' ');
        let num = |s: &str| -> f64 {
            assert_ne!(s, "-0", "no negative zero");
            assert!(
                !s.contains('e') && !s.contains("NaN") && !s.contains("inf"),
                "{s}"
            );
            s.parse()
                .unwrap_or_else(|_| panic!("bad number {s:?} in {line:?}"))
        };
        match it.next() {
            Some("#") | None => {}
            Some("o") => o.objects.push(it.next().unwrap().to_string()),
            Some("v") => {
                let c: Vec<f64> = it.map(num).collect();
                assert_eq!(c.len(), 3, "{line}");
                o.v.push([c[0], c[1], c[2]]);
            }
            Some("vt") => {
                let c: Vec<f64> = it.map(num).collect();
                assert_eq!(c.len(), 2, "{line}");
                o.vt.push([c[0], c[1]]);
            }
            Some("f") => {
                let c: Vec<(usize, usize)> = it
                    .map(|p| {
                        let (a, b) = p.split_once('/').expect("f v/vt");
                        (
                            a.parse::<usize>().unwrap() - 1,
                            b.parse::<usize>().unwrap() - 1,
                        )
                    })
                    .collect();
                assert_eq!(c.len(), 3, "{line}");
                o.f.push([c[0], c[1], c[2]]);
            }
            Some(other) => panic!("unexpected OBJ record {other:?}"),
        }
    }
    for face in &o.f {
        for &(v, t) in face {
            assert!(v < o.v.len() && t < o.vt.len(), "OBJ index in range");
        }
    }
    o
}

fn code_of(e: &JsonValue) -> &str {
    get(e, &["code"]).as_str().unwrap_or("")
}

// ---------------------------------------------------------------------------------------------
// LSCM exactness on open disks

#[test]
fn planar_grid_lscm_is_an_isometry() {
    let (v, t) = grid(6, 5, 1.5, 1.0);
    let v = tilt(&v);
    let uv = lscm_chart(&v, &t).unwrap();
    assert_eq!(uv.len(), v.len());
    // Pins sit at their true distance, so the conformal solution of a planar chart is the
    // isometry: every pairwise distance is preserved.
    for i in 0..v.len() {
        for j in i + 1..v.len() {
            let (a, b) = (d3(v[i], v[j]), d2(uv[i], uv[j]));
            assert!((a - b).abs() < 1e-6 * a.max(1.0), "{i}-{j}: {a} vs {b}");
        }
    }
    for tri in &t {
        assert!(area_uv(uv[tri[0]], uv[tri[1]], uv[tri[2]]) > 0.0, "no flip");
    }
    // Two pins: one vertex at the origin, one on +u.
    assert!(uv.iter().any(|q| q[0].abs() < 1e-12 && q[1].abs() < 1e-12));
    assert!(uv.iter().any(|q| q[0] > 0.0 && q[1] == 0.0));
}

#[test]
fn planar_patch_unwraps_to_one_conformal_chart() {
    let (v, t) = grid(8, 4, 2.0, 1.0);
    let part = mesh("patch", tilt(&v), t.clone());
    let a = unwrap_meshes(std::slice::from_ref(&part), &UvOptions::default()).unwrap();
    check_atlas(&a, 0.01);
    assert_eq!(a.charts.len(), 1);
    assert_eq!(a.parts[0].seam_edges, 0, "an open patch needs no seams");
    assert_eq!(a.parts[0].uvs.len(), v.len(), "no split vertices");
    let m = &a.metrics;
    assert!((m.conformal_max - 1.0).abs() < 1e-6, "angles preserved");
    assert!((m.area_min - 1.0).abs() < 1e-6 && (m.area_max - 1.0).abs() < 1e-6);
    assert!((m.stretch_linf - 1.0).abs() < 1e-6);
    // Similarity: every 3D edge is scaled by the texel density, angles unchanged.
    let p = &a.parts[0];
    let k = m.texel_density;
    for (tri, uvt) in p.triangles.iter().zip(&p.tri_uv) {
        for e in 0..3 {
            let l3 = d3(p.vertices[tri[e]], p.vertices[tri[(e + 1) % 3]]);
            let l2 = d2(p.uvs[uvt[e]], p.uvs[uvt[(e + 1) % 3]]);
            assert!((l2 - k * l3).abs() < 1e-7, "edge scaled by the density");
        }
    }
    // The longer side runs along u.
    let c = &a.charts[0];
    assert!(c.bbox[2] - c.bbox[0] >= c.bbox[3] - c.bbox[1]);
}

#[test]
fn curved_open_patch_is_one_flip_free_chart() {
    // A 50-degree cylindrical strip: smooth, open, within the chart cone.
    let (n, h) = (10, 6);
    let mut v = Vec::new();
    for j in 0..=h {
        for i in 0..=n {
            let a = (i as f64 / n as f64 - 0.5) * 50f64.to_radians();
            v.push([20.0 * a.sin(), j as f64 * 2.0, 20.0 * a.cos()]);
        }
    }
    let id = |i: usize, j: usize| j * (n + 1) + i;
    let mut t = Vec::new();
    for j in 0..h {
        for i in 0..n {
            t.push([id(i, j), id(i + 1, j + 1), id(i + 1, j)]);
            t.push([id(i, j), id(i, j + 1), id(i + 1, j + 1)]);
        }
    }
    let a = unwrap_meshes(&[mesh("strip", v, t)], &UvOptions::default()).unwrap();
    check_atlas(&a, 0.01);
    assert_eq!(a.charts.len(), 1);
    assert_eq!(a.parts[0].seam_edges, 0);
    // A developable strip unrolls almost exactly.
    assert!(a.metrics.conformal_max < 1.01, "{:?}", a.metrics);
    assert!((a.metrics.area_mean - 1.0).abs() < 0.01);
}

#[test]
fn lscm_chart_fails_closed_on_non_disks() {
    let tet = vec![
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let cases: Vec<(&str, Vec<V3>, Tris)> = vec![
        ("two vertices", vec![[0.0; 3], [1.0, 0.0, 0.0]], vec![]),
        (
            "closed tetrahedron",
            tet.clone(),
            vec![[0, 2, 1], [0, 1, 3], [1, 2, 3], [0, 3, 2]],
        ),
        (
            "non-manifold edge",
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.5, 1.0, 0.0],
                [0.5, -1.0, 0.0],
                [0.5, 0.0, 1.0],
            ],
            vec![[0, 1, 2], [1, 0, 3], [1, 0, 4]],
        ),
        (
            "inconsistent winding",
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.5, 1.0, 0.0],
                [0.5, -1.0, 0.0],
            ],
            vec![[0, 1, 2], [0, 1, 3]],
        ),
        (
            "degenerate",
            vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
            vec![[0, 1, 2]],
        ),
        (
            "non-finite",
            vec![[0.0; 3], [1.0, 0.0, 0.0], [f64::NAN, 1.0, 0.0]],
            vec![[0, 1, 2]],
        ),
        (
            "huge index",
            vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0, 1, usize::MAX]],
        ),
        (
            "unused vertex",
            vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [5.0, 5.0, 5.0]],
            vec![[0, 1, 2]],
        ),
    ];
    for (what, v, t) in cases {
        let e = lscm_chart(&v, &t).unwrap_err();
        assert_eq!(e.code, ErrorCode::KernelError, "{what}: {e}");
    }
    // Annulus (3x3 grid without its centre cell): two boundary loops.
    let (v, t) = grid(3, 3, 1.0, 1.0);
    let t: Vec<[usize; 3]> = t
        .into_iter()
        .enumerate()
        .filter(|(i, _)| i / 2 != 4)
        .map(|(_, t)| t)
        .collect();
    let e = lscm_chart(&v, &t).unwrap_err();
    assert!(e.message.contains("not a disk"), "{e}");
}

// ---------------------------------------------------------------------------------------------
// Closed solids: auto seams, LSCM and packing

#[test]
fn box_unwraps_into_six_isometric_faces() {
    for b in backends() {
        for kernel in ["brep", "mesh"] {
            let mut ses = session(b);
            eval(&mut ses, &format!("kernel {kernel}\na = box(10, 20, 30)"));
            let a = uv_session(&ses, Some("a"), &UvOptions::default());
            check_atlas(&a, 0.01);
            assert_eq!(a.charts.len(), 6, "{kernel}: one chart per face");
            let m = &a.metrics;
            assert!((m.conformal_max - 1.0).abs() < 1e-6);
            assert!((m.area_min - 1.0).abs() < 1e-6 && (m.area_max - 1.0).abs() < 1e-6);
            assert!((m.total_area_mm2 - 2200.0).abs() < 1e-6);
            // Every face edge of the box is a seam; face diagonals are not.
            assert!(a.parts[0].seam_edges >= 12);
            assert_eq!(a.metrics.overlap_count, 0);
        }
    }
}

#[test]
fn cylinder_sphere_and_holed_plate_unwrap_cleanly() {
    for b in backends() {
        for (code, min_charts) in [
            ("a = cylinder(d=20, h=30)", 4),
            ("a = sphere(d=20)", 4),
            ("kernel mesh\na = sphere(d=20)", 4),
            ("a = box(40, 40, 5) | holes(d=6, at=[(20, 20)])", 7),
        ] {
            let mut ses = session(b);
            eval(&mut ses, code);
            let a = uv_session(&ses, None, &UvOptions::default());
            check_atlas(&a, 0.01);
            assert!(
                a.charts.len() >= min_charts,
                "{code}: {} charts",
                a.charts.len()
            );
            assert!(
                a.parts[0].seam_edges > 0,
                "{code}: closed surfaces need seams"
            );
            let m = &a.metrics;
            assert!(m.conformal_mean < 1.1, "{code}: {m:?}");
            assert!(m.area_min > 0.3 && m.area_max < 3.0, "{code}: {m:?}");
            assert!((m.stretch_l2 - 1.0).abs() < 0.1, "{code}: {m:?}");
            // Deterministic: a fresh session gives identical bytes.
            let mut again = session(b);
            eval(&mut again, code);
            let a2 = uv_session(&again, None, &UvOptions::default());
            assert_eq!(text(&a.to_json(true)), text(&a2.to_json(true)), "{code}");
            assert_eq!(a.obj_bytes(), a2.obj_bytes());
        }
    }
}

#[test]
fn multi_part_assembly_shares_one_atlas() {
    let mut ses = session(BrepBackend::Faceted);
    eval(
        &mut ses,
        "base = box(40, 30, 5)\npin = cylinder(d=8, h=20, at=(20, 15, 5))\nball = sphere(d=10, at=(0, 0, 30))",
    );
    let a = uv_session(&ses, None, &UvOptions::default());
    check_atlas(&a, 0.01);
    let names: Vec<&str> = a.parts.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["ball", "base", "pin"], "parts in name order");
    // Charts are grouped by part, in part order.
    let order: Vec<usize> = a.charts.iter().map(|c| c.part).collect();
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(order, sorted);
    let v = inspect(&ses, &uv_req(None)).unwrap();
    let per = get(&v, &["per_part"]).as_array().unwrap();
    assert_eq!(per.len(), 3);
    let total: i64 = per
        .iter()
        .map(|p| get(p, &["chart_count"]).as_i64().unwrap())
        .sum();
    assert_eq!(total, get(&v, &["chart_count"]).as_i64().unwrap());
    assert_eq!(get(&v, &["overlap"]), &JsonValue::Bool(false));
    assert_eq!(get(&v, &["flipped_triangles"]).as_i64(), Some(0));
    // Uniform texel density: a single part's chart areas keep their ratios in the atlas.
    let base = a.parts.iter().position(|p| p.name == "base").unwrap();
    for c in a.charts.iter().filter(|c| c.part == base) {
        let k2 = a.metrics.texel_density.powi(2);
        assert!((c.uv_area - k2 * c.area_mm2).abs() < 1e-9 * c.area_mm2.max(1.0));
    }
    // One part only.
    let pin = inspect(&ses, &uv_req(Some("pin"))).unwrap();
    assert_eq!(get(&pin, &["per_part"]).as_array().unwrap().len(), 1);
    let e = inspect(&ses, &uv_req(Some("nope"))).unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownName);
}

// ---------------------------------------------------------------------------------------------
// Options

#[test]
fn seam_angle_controls_sharp_seams() {
    let oct = "a = extrude(polygon([(10,0),(7.07,7.07),(0,10),(-7.07,7.07),(-10,0),(-7.07,-7.07),(0,-10),(7.07,-7.07)]), 10)";
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, oct);
    let count = |deg: f64| {
        let a = uv_session(
            &ses,
            None,
            &UvOptions {
                seam_angle_deg: deg,
                ..UvOptions::default()
            },
        );
        check_atlas(&a, 0.01);
        (a.charts.len(), a.parts[0].seam_edges)
    };
    // 45-degree side creases: seams at 30, joined at 50 (the 60-degree cone still splits).
    let (c30, s30) = count(30.0);
    let (c50, s50) = count(50.0);
    let (c180, _) = count(180.0);
    assert_eq!(c30, 10, "8 sides + 2 caps");
    assert!(c50 < c30 && s50 < s30, "{c50} {s50}");
    assert!(c180 <= c50);
    // seam_angle 0 cuts at every crease.
    let mut sph = session(BrepBackend::Faceted);
    eval(&mut sph, "a = sphere(d=20)");
    let d = uv_session(&sph, None, &UvOptions::default()).charts.len();
    let z = uv_session(
        &sph,
        None,
        &UvOptions {
            seam_angle_deg: 0.0,
            margin: 0.0,
        },
    );
    check_atlas(&z, 0.0);
    assert!(z.charts.len() > d);
    // Through inspect: options echoed.
    let v = inspect(
        &ses,
        &InspectRequest {
            seam_angle_deg: Some(50.0),
            margin: Some(0.05),
            ..uv_req(None)
        },
    )
    .unwrap();
    assert_eq!(f(get(&v, &["options", "seam_angle_deg"])), 50.0);
    assert_eq!(f(get(&v, &["options", "margin"])), 0.05);
    assert_eq!(get(&v, &["chart_count"]).as_i64(), Some(c50 as i64));
}

#[test]
fn margin_is_honoured_and_invalid_options_rejected() {
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "a = cylinder(d=20, h=30)");
    for margin in [0.0, 0.05, 0.2] {
        let a = uv_session(
            &ses,
            None,
            &UvOptions {
                margin,
                ..UvOptions::default()
            },
        );
        check_atlas(&a, margin);
    }
    for (deg, margin) in [
        (f64::NAN, 0.01),
        (f64::INFINITY, 0.01),
        (-1.0, 0.01),
        (180.5, 0.01),
        (30.0, -0.01),
        (30.0, f64::NAN),
        (30.0, 0.25),
        (30.0, 1.0),
    ] {
        let o = UvOptions {
            seam_angle_deg: deg,
            margin,
        };
        let e = uv::unwrap_session(&ses, None, &o).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument, "{deg} {margin}");
        let e = inspect(
            &ses,
            &InspectRequest {
                seam_angle_deg: Some(deg),
                margin: Some(margin),
                ..uv_req(None)
            },
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument);
    }
    // A margin that leaves no room for the charts fails closed.
    let mut sph = session(BrepBackend::Faceted);
    eval(&mut sph, "a = sphere(d=20)");
    let e = uv::unwrap_session(
        &sph,
        None,
        &UvOptions {
            seam_angle_deg: 0.0,
            margin: 0.2,
        },
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::BadArgument, "{e}");
}

// ---------------------------------------------------------------------------------------------
// Fail closed on bad meshes; non-manifold input is split, not rejected

#[test]
fn defective_meshes_fail_closed() {
    let tri = vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let cases: Vec<(&str, MeshPart)> = vec![
        ("empty", mesh("e", vec![], vec![])),
        ("no triangles", mesh("e", tri.clone(), vec![])),
        (
            "nan",
            mesh(
                "n",
                vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, f64::NAN, 0.0]],
                vec![[0, 1, 2]],
            ),
        ),
        (
            "inf",
            mesh(
                "i",
                vec![[0.0; 3], [f64::INFINITY, 0.0, 0.0], [0.0, 1.0, 0.0]],
                vec![[0, 1, 2]],
            ),
        ),
        (
            "huge coordinate",
            mesh(
                "h",
                vec![[0.0; 3], [1e300, 0.0, 0.0], [0.0, 1e300, 0.0]],
                vec![[0, 1, 2]],
            ),
        ),
        (
            "huge index",
            mesh("x", tri.clone(), vec![[0, 1, usize::MAX]]),
        ),
        ("repeated index", mesh("r", tri.clone(), vec![[0, 1, 1]])),
        (
            "zero area",
            mesh(
                "z",
                vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
                vec![[0, 1, 2]],
            ),
        ),
    ];
    for (what, m) in cases {
        let e: ModelError = unwrap_meshes(&[m], &UvOptions::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::KernelError, "{what}: {e}");
        assert!(e.hint.is_some(), "{what}: has a hint");
    }
    assert_eq!(
        unwrap_meshes(&[], &UvOptions::default()).unwrap_err().code,
        ErrorCode::BadArgument
    );
    // A defect in any part fails the whole atlas.
    let good = mesh("g", tri.clone(), vec![[0, 1, 2]]);
    let bad = mesh("b", tri, vec![[0, 1, 7]]);
    assert!(unwrap_meshes(&[good, bad], &UvOptions::default()).is_err());
}

#[test]
fn non_manifold_and_pinched_meshes_are_split_into_manifold_charts() {
    // Three triangles on one edge (a "book") plus an inconsistently wound neighbour.
    let v = vec![
        [0.0, 0.0, 0.0],
        [10.0, 0.0, 0.0],
        [5.0, 8.0, 0.0],
        [5.0, -6.0, -5.0],
        [5.0, -3.0, 8.0],
        [5.0, 16.0, 0.0],
    ];
    let t = vec![[0, 1, 2], [1, 0, 3], [1, 0, 4], [2, 0, 5]];
    let a = unwrap_meshes(&[mesh("book", v, t)], &UvOptions::default()).unwrap();
    check_atlas(&a, 0.01);
    assert_eq!(
        a.charts.len(),
        4,
        "every page and the flipped neighbour stand alone"
    );
    assert_eq!(a.parts[0].seam_edges, 2);

    // 3x3 grid without the centre and one corner-adjacent cell: two cells meet at a single
    // vertex (a pinch) while the rest stays edge-connected.
    let (v, t) = grid(3, 3, 1.0, 1.0);
    let t: Vec<[usize; 3]> = t
        .into_iter()
        .enumerate()
        .filter(|(i, _)| i / 2 != 4 && i / 2 != 8)
        .map(|(_, t)| t)
        .collect();
    let a = unwrap_meshes(&[mesh("pinch", v.clone(), t)], &UvOptions::default()).unwrap();
    check_atlas(&a, 0.01);
    assert_eq!(a.charts.len(), 1);
    assert!(
        a.parts[0].uvs.len() > v.len() - 1,
        "the pinch vertex is split"
    );
    assert!(
        (a.metrics.conformal_max - 1.0).abs() < 1e-6,
        "planar stays exact"
    );

    // Annulus: cut into a disk with a connecting seam.
    let (v, t) = grid(3, 3, 1.0, 1.0);
    let t: Vec<[usize; 3]> = t
        .into_iter()
        .enumerate()
        .filter(|(i, _)| i / 2 != 4)
        .map(|(_, t)| t)
        .collect();
    let a = unwrap_meshes(&[mesh("ring", v.clone(), t)], &UvOptions::default()).unwrap();
    check_atlas(&a, 0.01);
    assert_eq!(a.charts.len(), 1);
    assert!(a.parts[0].seam_edges >= 1, "a connecting seam");
    assert!(a.parts[0].uvs.len() > v.len(), "seam vertices split");
}

#[test]
fn self_overlapping_charts_are_split_until_clean() {
    // A 1.5-turn helical ramp: every normal is within a few degrees of +z and the strip is one
    // disk, but both its conformal map and its projection overlap themselves.
    let (n, rings) = (72usize, 2usize);
    let mut v = Vec::new();
    for i in 0..=n {
        let a = i as f64 / n as f64 * 3.0 * std::f64::consts::PI;
        for r in 0..=rings {
            let rad = 10.0 + 2.5 * r as f64;
            v.push([rad * a.cos(), rad * a.sin(), 0.3 * a]);
        }
    }
    let id = |i: usize, r: usize| i * (rings + 1) + r;
    let mut t = Vec::new();
    for i in 0..n {
        for r in 0..rings {
            t.push([id(i, r), id(i, r + 1), id(i + 1, r + 1)]);
            t.push([id(i, r), id(i + 1, r + 1), id(i + 1, r)]);
        }
    }
    let part = mesh("ramp", v.clone(), t.clone());
    // As one chart the map overlaps.
    let single = lscm_chart(&v, &t).unwrap();
    let tris: Vec<[[f64; 2]; 3]> = t.iter().map(|x| x.map(|i| single[i])).collect();
    let span = single.iter().flatten().fold(0.0f64, |m, c| m.max(c.abs()));
    let unit: Vec<[[f64; 2]; 3]> = tris
        .iter()
        .map(|x| x.map(|p| [0.5 + 0.5 * p[0] / span, 0.5 + 0.5 * p[1] / span]))
        .collect();
    assert!(
        agent_model::uv::count_overlaps(&unit) > 0,
        "the test shape overlaps"
    );
    let a = unwrap_meshes(std::slice::from_ref(&part), &UvOptions::default()).unwrap();
    check_atlas(&a, 0.01);
    assert!(a.charts.len() >= 2, "split into {} charts", a.charts.len());
    let b = unwrap_meshes(&[part], &UvOptions::default()).unwrap();
    assert_eq!(a.obj_bytes(), b.obj_bytes(), "deterministic split");
}

// ---------------------------------------------------------------------------------------------
// OBJ export

#[test]
fn obj_export_carries_uvs_and_is_deterministic() {
    for b in backends() {
        let mut ses = session(b);
        eval(
            &mut ses,
            "a = box(10, 20, 30)\nb = sphere(d=12, at=(30, 0, 0))",
        );
        let opts = ExportOptions::default();
        let bytes = export_bytes_with(&ses, "a", ExportFormat::Obj, &opts).unwrap();
        assert_eq!(
            bytes,
            export_bytes_with(&ses, "a", ExportFormat::Obj, &opts).unwrap()
        );
        let o = parse_obj(&bytes);
        assert_eq!(o.objects, ["a"]);
        assert_eq!(o.v.len(), 8);
        assert_eq!(o.f.len(), 12);
        assert_eq!(o.vt.len(), 24, "box corners split per face chart");
        for q in &o.vt {
            assert!((0.0..=1.0).contains(&q[0]) && (0.0..=1.0).contains(&q[1]));
        }
        // Faces keep the outward winding in 3D and stay counter-clockwise in UV.
        for face in &o.f {
            let q = face.map(|(_, t)| o.vt[t]);
            assert!(area_uv(q[0], q[1], q[2]) > 0.0);
        }
        // Each vt names one vertex; a box corner has three (one per face).
        let mut owner = vec![usize::MAX; o.vt.len()];
        for face in &o.f {
            for &(v, t) in face {
                assert!(owner[t] == usize::MAX || owner[t] == v);
                owner[t] = v;
            }
        }
        // Same UVs as inspect.
        let atlas = uv_session(&ses, Some("a"), &UvOptions::default());
        assert_eq!(atlas.obj_bytes(), bytes);

        // Assembly: both parts in one atlas with global numbering.
        let asm = export_bytes_with(&ses, "*", ExportFormat::Obj, &opts).unwrap();
        let o = parse_obj(&asm);
        assert_eq!(o.objects, ["a", "b"]);
        let all: Vec<[[f64; 2]; 3]> = o.f.iter().map(|f| f.map(|(_, t)| o.vt[t])).collect();
        assert!(
            agent_model::uv::count_overlaps(&all) == 0,
            "assembly islands do not overlap"
        );
        assert_eq!(
            asm,
            export_bytes_with(&ses, "*", ExportFormat::Obj, &opts).unwrap()
        );
        // Options reach the writer.
        let wide = ExportOptions {
            uv: UvOptions {
                margin: 0.1,
                ..UvOptions::default()
            },
            ..ExportOptions::default()
        };
        let o = parse_obj(&export_bytes_with(&ses, "a", ExportFormat::Obj, &wide).unwrap());
        assert!(
            o.vt.iter()
                .flatten()
                .all(|c| *c >= 0.1 - 1e-6 && *c <= 0.9 + 1e-6)
        );
        let bad = ExportOptions {
            uv: UvOptions {
                margin: -1.0,
                ..UvOptions::default()
            },
            ..ExportOptions::default()
        };
        let e = export_bytes_with(&ses, "a", ExportFormat::Obj, &bad).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument);
    }
    // Mesh-kernel parts export too.
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "kernel mesh\nm = cylinder(d=10, h=4)");
    let o = parse_obj(
        &export_bytes_with(&ses, "m", ExportFormat::Obj, &ExportOptions::default()).unwrap(),
    );
    assert!(o.vt.len() > o.v.len(), "seams split vertices");
    assert_eq!(ExportFormat::parse("obj").unwrap().extension(), "obj");
}

#[test]
fn obj_export_respects_sandbox_and_symlinks() {
    let root = scratch("obj-sandbox");
    let mut ses = session(BrepBackend::Faceted);
    eval(&mut ses, "a = box(10, 10, 10)");
    let opts = ExportOptions::default();
    for bad in ["../escape", "/etc/passwd", "a/b", "", "x.obj", "..", "*"] {
        let e = export_to_with(&ses, &root, "a", ExportFormat::Obj, Some(bad), &opts).unwrap_err();
        assert_eq!(e.code, ErrorCode::PathRejected, "`{bad}`: {e}");
    }
    assert!(std::fs::read_dir(&root).unwrap().next().is_none());
    #[cfg(unix)]
    {
        let victim = scratch("obj-victim").join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, root.join("a.obj")).unwrap();
        let rec = export_to_with(&ses, &root, "a", ExportFormat::Obj, None, &opts).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(
            !std::fs::symlink_metadata(&rec.path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        parse_obj(&std::fs::read(&rec.path).unwrap());
        let _ = std::fs::remove_dir_all(victim.parent().unwrap());
    }
    // Same guards through MCP `export` and the fused `eval` `out`.
    let mut c = Client::ready(BrepBackend::Faceted, Some(root.clone()));
    assert!(!c.eval("a = box(10, 10, 10)").1);
    let (e, err) = c.tool(
        "export",
        json_obj(vec![
            ("part", s("a")),
            ("format", s("obj")),
            ("name", s("../../x")),
        ]),
    );
    assert!(err && code_of(&e) == "path_rejected");
    let rev = c.server.session().rev();
    let (e, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("b = box(1, 1, 1)")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![
                    ("part", s("b")),
                    ("format", s("obj")),
                    ("name", s("../b")),
                ])]),
            ),
        ]),
    );
    assert!(err && code_of(&e) == "path_rejected");
    assert_eq!(c.server.session().rev(), rev, "refused before commit");
    let _ = std::fs::remove_dir_all(&root);
}

fn denied_server(out: std::path::PathBuf) -> Client {
    let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    let mut cfg = ServerConfig {
        scopes: [PermissionScope::ReadOnly, PermissionScope::SceneMutate]
            .into_iter()
            .collect(),
        out_root: Some(out),
        ..ServerConfig::default()
    };
    cfg.deny.insert("export".into());
    c.server = McpServer::new(session(BrepBackend::Faceted), cfg);
    c.rpc("initialize", json_obj(vec![]));
    c
}

#[test]
fn obj_honours_deny_export_on_export_and_eval() {
    let root = scratch("obj-deny");
    let mut c = denied_server(root.clone());
    assert!(!c.eval("a = box(10, 10, 10)").1);
    let (code, _) = c.tool_rpc_error(
        "export",
        json_obj(vec![("part", s("a")), ("format", s("obj"))]),
    );
    assert_eq!(code, agent_model::mcp::POLICY_DENIED);
    let rev = c.server.session().rev();
    let (code, _) = c.tool_rpc_error(
        "eval",
        json_obj(vec![
            ("code", s("b = box(2, 2, 2)")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![("part", s("b")), ("format", s("obj"))])]),
            ),
        ]),
    );
    assert_eq!(code, agent_model::mcp::POLICY_DENIED);
    assert_eq!(c.server.session().rev(), rev, "denied eval does not commit");
    assert!(c.server.session().part("b").is_none());
    // inspect what=uv stays available (read-only).
    let (v, err) = c.tool("inspect", json_obj(vec![("what", s("uv"))]));
    assert!(!err, "{}", text(&v));
    assert!(
        std::fs::read_dir(&root).unwrap().next().is_none(),
        "nothing written"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------------------------
// MCP and CLI

#[test]
fn mcp_inspect_uv_and_export_obj() {
    let root = scratch("obj-mcp");
    let mut c = Client::ready(BrepBackend::Faceted, Some(root.clone()));
    assert!(
        !c.eval("a = box(10, 20, 30)\nb = cylinder(d=10, h=10, at=(30, 0, 0))")
            .1
    );
    let (v, err) = c.tool(
        "inspect",
        json_obj(vec![("what", s("uv")), ("part", s("a"))]),
    );
    assert!(!err, "{}", text(&v));
    assert_eq!(get(&v, &["chart_count"]).as_i64(), Some(6));
    assert_eq!(get(&v, &["flipped_triangles"]).as_i64(), Some(0));
    assert_eq!(get(&v, &["overlap"]), &JsonValue::Bool(false));
    assert!(get(&v, &["rev"]).as_i64().is_some());
    assert!(v.get("uv").is_none(), "compact by default");
    let (full, err) = c.tool(
        "inspect",
        json_obj(vec![
            ("what", s("uv")),
            ("part", s("a")),
            ("detail", s("full")),
            ("seam_angle_deg", JsonValue::Float(45.0)),
            ("margin", JsonValue::Float(0.02)),
        ]),
    );
    assert!(!err);
    let uvp = &get(&full, &["uv"]).as_array().unwrap()[0];
    assert_eq!(get(uvp, &["vt"]).as_array().unwrap().len(), 24);
    assert_eq!(get(uvp, &["f"]).as_array().unwrap().len(), 12);
    assert_eq!(f(get(&full, &["options", "margin"])), 0.02);
    let (e, err) = c.tool(
        "inspect",
        json_obj(vec![("what", s("uv")), ("margin", JsonValue::Float(-0.5))]),
    );
    assert!(err && code_of(&e) == "bad_argument");
    let (e, err) = c.tool(
        "inspect",
        json_obj(vec![
            ("what", s("uv")),
            ("seam_angle_deg", JsonValue::Int(400)),
        ]),
    );
    assert!(err && code_of(&e) == "bad_argument");

    // export format=obj.
    let (r, err) = c.tool(
        "export",
        json_obj(vec![
            ("part", s("a")),
            ("format", s("obj")),
            ("margin", JsonValue::Float(0.03)),
        ]),
    );
    assert!(!err, "{}", text(&r));
    assert_eq!(get(&r, &["format"]).as_str(), Some("obj"));
    let path = get(&r, &["path"]).as_str().unwrap().to_string();
    assert!(path.ends_with("a.obj"));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        get(&r, &["sha256"]).as_str().unwrap(),
        foundation::sha256::sha256_hex(&bytes)
    );
    assert!(
        parse_obj(&bytes)
            .vt
            .iter()
            .flatten()
            .all(|c| *c >= 0.03 - 1e-6)
    );
    let (e, err) = c.tool(
        "export",
        json_obj(vec![
            ("part", s("a")),
            ("format", s("obj")),
            ("margin", JsonValue::Float(0.5)),
        ]),
    );
    assert!(err && code_of(&e) == "bad_argument");

    // eval out: obj per part and the assembly; bad options refuse before commit.
    let rev = c.server.session().rev();
    let (e, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("c = box(5, 5, 5, at=(0, 40, 0))")),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![
                    ("part", s("c")),
                    ("format", s("obj")),
                    ("seam_angle_deg", JsonValue::Int(-3)),
                ])]),
            ),
        ]),
    );
    assert!(err && code_of(&e) == "bad_argument");
    assert_eq!(c.server.session().rev(), rev);
    let (d, err) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s("c = box(5, 5, 5, at=(0, 40, 0))")),
            (
                "out",
                JsonValue::Array(vec![
                    json_obj(vec![("part", s("c")), ("format", s("obj"))]),
                    json_obj(vec![("part", s("*")), ("format", s("obj"))]),
                ]),
            ),
        ]),
    );
    assert!(!err, "{}", text(&d));
    assert!(root.join("c.obj").is_file());
    let asm = parse_obj(&std::fs::read(root.join("assembly.obj")).unwrap());
    assert_eq!(asm.objects, ["a", "b", "c"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cli_inspect_uv_and_export_obj() {
    let exe = env!("CARGO_BIN_EXE_forge-model");
    let dir = scratch("obj-cli");
    let script = dir.join("parts.fmodel");
    std::fs::write(
        &script,
        "a = box(10, 10, 10)\nb = sphere(d=10, at=(20, 0, 0))\n",
    )
    .unwrap();
    let out = dir.join("out");
    std::fs::create_dir(&out).unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(exe)
            .args(args)
            .args(["--brep-backend", "faceted"])
            .arg(&script)
            .output()
            .unwrap()
    };
    let o = out.display().to_string();
    let r = run(&["export", "--out", &o, "--format", "obj"]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let a = std::fs::read(out.join("a.obj")).unwrap();
    assert_eq!(parse_obj(&a).objects, ["a"]);
    assert!(out.join("b.obj").is_file());
    let r = run(&[
        "export", "--out", &o, "--format", "obj", "--part", "*", "--margin", "0.02",
    ]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let asm = std::fs::read(out.join("assembly.obj")).unwrap();
    assert_eq!(parse_obj(&asm).objects, ["a", "b"]);
    // Deterministic across processes.
    let r = run(&[
        "export", "--out", &o, "--format", "obj", "--part", "*", "--margin", "0.02",
    ]);
    assert!(r.status.success());
    assert_eq!(std::fs::read(out.join("assembly.obj")).unwrap(), asm);
    let r = run(&["export", "--out", &o, "--format", "obj", "--margin", "-1"]);
    assert_eq!(r.status.code(), Some(2));
    let v = agent_api::parse_json(&String::from_utf8_lossy(&r.stdout)).unwrap();
    assert_eq!(code_of(&v), "bad_argument");

    let r = run(&[
        "inspect",
        "--what",
        "uv",
        "--part",
        "b",
        "--seam-angle",
        "40",
    ]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stdout));
    let v = agent_api::parse_json(&String::from_utf8_lossy(&r.stdout)).unwrap();
    assert_eq!(get(&v, &["flipped_triangles"]).as_i64(), Some(0));
    assert_eq!(f(get(&v, &["options", "seam_angle_deg"])), 40.0);
    let r = run(&["inspect", "--what", "uv", "--margin", "0.3"]);
    assert_eq!(r.status.code(), Some(1));
    let v = agent_api::parse_json(&String::from_utf8_lossy(&r.stdout)).unwrap();
    assert_eq!(code_of(&v), "bad_argument");
    let help = std::process::Command::new(exe)
        .arg("--help")
        .output()
        .unwrap();
    let h = String::from_utf8_lossy(&help.stdout);
    assert!(h.contains("--seam-angle") && h.contains("obj"));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------------------------
// Budgets

#[test]
fn budgets_hold() {
    let list = agent_model::mcp::tools_list();
    let t = agent_model::diff::estimate_tokens(&text(&list));
    assert!(t <= 900, "tools/list ~{t} tokens");
    assert!(
        std::mem::size_of::<ModelError>() <= 128,
        "ModelError is {} bytes",
        std::mem::size_of::<ModelError>()
    );
    let ses = session(BrepBackend::Faceted);
    for topic in ["uv", "export"] {
        let v = inspect(
            &ses,
            &InspectRequest {
                topic: Some(topic.into()),
                ..Default::default()
            },
        )
        .unwrap();
        let doc = get(&v, &["doc"]).as_str().unwrap();
        assert!(agent_model::diff::estimate_tokens(doc) <= 700, "{topic}");
    }
    let names = agent_model::inspect::topic_names();
    assert!(names.contains(&"uv".to_string()));
    // Unknown inspect targets list uv.
    let e = inspect(
        &ses,
        &InspectRequest {
            what: Some("nope".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(e.hint.as_deref().unwrap_or("").contains("uv"));
    // The schema advertises the new enums.
    let txt = text(&list);
    assert!(txt.contains("\"obj\"") && txt.contains("\"uv\""));
}
