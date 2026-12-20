//! Phase 4C: localized CSG. Booleans only cut the triangles near the other operand; far
//! components are kept (verbatim) or dropped wholesale; disjoint and nested operands never split.

mod common;

use std::collections::BTreeSet;

use agent_model::kernel::blend::{self, BlendEdge};
use agent_model::kernel::csg::{CsgPath, CsgStats, boolean_full, boolean_localized};
use agent_model::kernel::mesh::{box_mesh, cylinder_mesh, sphere_mesh, stats};
use agent_model::kernel::{BoolKind, localize};
use agent_model::print_check::{PrintCheckOptions, check_meshes};
use agent_model::threemf::MeshPart;
use agent_model::{BrepBackend, ErrorCode, EvalOptions, InspectRequest, ModelError};
use common::{get, session, text};
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::vec3::Vec3;

// ---------------------------------------------------------------------------------------------
// Helpers

type P = [f64; 3];

/// Closed box whose faces are subdivided into an `n[0] x n[1] x n[2]` lattice (two triangles per
/// cell), wound outward.
fn grid_box(origin: P, size: P, n: [usize; 3]) -> Mesh {
    let mut index = std::collections::BTreeMap::new();
    let mut verts: Vec<Vec3> = Vec::new();
    let mut id = |l: [usize; 3]| -> usize {
        *index.entry(l).or_insert_with(|| {
            let p: P = std::array::from_fn(|k| origin[k] + size[k] * l[k] as f64 / n[k] as f64);
            verts.push(Vec3::new(p[0], p[1], p[2]));
            verts.len() - 1
        })
    };
    let mut tris = Vec::new();
    for ax in 0..3 {
        let (u, v) = ((ax + 1) % 3, (ax + 2) % 3);
        for side in [0, n[ax]] {
            for i in 0..n[u] {
                for j in 0..n[v] {
                    let at = |di: usize, dj: usize| {
                        let mut l = [0; 3];
                        l[ax] = side;
                        l[u] = i + di;
                        l[v] = j + dj;
                        l
                    };
                    let (a, b, c, d) = (id(at(0, 0)), id(at(1, 0)), id(at(1, 1)), id(at(0, 1)));
                    if side == 0 {
                        tris.push([a, c, b]);
                        tris.push([a, d, c]);
                    } else {
                        tris.push([a, b, c]);
                        tris.push([a, c, d]);
                    }
                }
            }
        }
    }
    let m = Mesh::from_triangles(verts, &tris).unwrap();
    assert!(m.is_watertight());
    m
}

/// The 100 x 100 x 5 test plate: 7040 triangles.
fn plate() -> Mesh {
    grid_box([0.0; 3], [100.0, 100.0, 5.0], [40, 40, 2])
}

fn vol(m: &Mesh) -> f64 {
    stats(m).volume_mm3
}

fn pts(m: &Mesh) -> Vec<P> {
    m.vertices.iter().map(|p| [p.x, p.y, p.z]).collect()
}

/// Rotation-invariant (winding-preserving) bit key of a triangle.
fn key(t: [P; 3]) -> [[u64; 3]; 3] {
    let b = t.map(|p| p.map(|c| if c == 0.0 { 0.0f64 } else { c }.to_bits()));
    let m = (0..3).min_by_key(|&k| b[k]).unwrap();
    [b[m], b[(m + 1) % 3], b[(m + 2) % 3]]
}

fn tri_keys(m: &Mesh) -> BTreeSet<[[u64; 3]; 3]> {
    let (v, t) = m.to_triangles();
    t.iter()
        .map(|t| key(t.map(|i| [v[i].x, v[i].y, v[i].z])))
        .collect()
}

fn bbox(m: &Mesh) -> (P, P) {
    let s = stats(m);
    (s.bbox_min, s.bbox_max)
}

/// Distance between two boxes (0 when they meet).
fn box_gap(a: (P, P), b: (P, P)) -> f64 {
    (0..3)
        .map(|k| (a.0[k] - b.1[k]).max(b.0[k] - a.1[k]).max(0.0))
        .fold(0.0, f64::max)
}

fn tri_bbox(t: [P; 3]) -> (P, P) {
    let lo = std::array::from_fn(|k| t.iter().map(|p| p[k]).fold(f64::INFINITY, f64::min));
    let hi = std::array::from_fn(|k| t.iter().map(|p| p[k]).fold(f64::NEG_INFINITY, f64::max));
    (lo, hi)
}

/// Asserts every triangle of `orig` more than `margin` from `tool_box` appears verbatim in
/// `out` (reversed when `reversed`), and that every new (Steiner) vertex lies near the tool or
/// inside the box of an original triangle that was re-triangulated (not preserved). Returns the
/// number of far triangles.
fn assert_far_verbatim(
    orig: &Mesh,
    out: &Mesh,
    tool_box: (P, P),
    margin: f64,
    reversed: bool,
) -> usize {
    let have = tri_keys(out);
    let (v, t) = orig.to_triangles();
    let mut far = 0;
    let mut touched = Vec::new();
    for tri in &t {
        let mut p = tri.map(|i| [v[i].x, v[i].y, v[i].z]);
        let near = box_gap(tri_bbox(p), tool_box) <= margin;
        if reversed {
            p.swap(1, 2);
        }
        if !have.contains(&key(p)) {
            assert!(near, "far triangle {p:?} was not preserved");
            touched.push(tri_bbox(p));
        }
        far += usize::from(!near);
    }
    let originals: BTreeSet<[u64; 3]> = pts(orig).iter().map(|p| p.map(f64::to_bits)).collect();
    for p in pts(out) {
        if originals.contains(&p.map(f64::to_bits)) || box_gap((p, p), tool_box) <= margin {
            continue;
        }
        assert!(
            touched.iter().any(|b| box_gap((p, p), *b) <= 1e-6),
            "new vertex {p:?} outside the re-triangulated region"
        );
    }
    far
}

fn closed_and_printable(m: &Mesh) {
    let s = stats(m);
    assert!(s.watertight && s.finite, "result is not a closed solid");
    assert_eq!(s.degenerate, 0, "degenerate triangles");
    let (v, t) = m.to_triangles();
    let part = MeshPart {
        name: "r".into(),
        vertices: v.iter().map(|p| [p.x, p.y, p.z]).collect(),
        triangles: t,
    };
    let r = check_meshes(&[part], &PrintCheckOptions::default()).unwrap();
    assert!(
        r.watertight && r.manifold,
        "print check: not watertight/manifold"
    );
}

fn local(a: &Mesh, b: &Mesh, kind: BoolKind) -> (Mesh, CsgStats) {
    boolean_localized(a, b, kind).unwrap_or_else(|e| panic!("{kind:?}: {e}"))
}

fn same_mesh(a: &Mesh, b: &Mesh) -> bool {
    a.to_triangles() == b.to_triangles()
}

fn cyl_volume(r: f64, h: f64) -> f64 {
    vol(&cylinder_mesh([0.0; 3], r, h).unwrap())
}

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

// ---------------------------------------------------------------------------------------------
// Disjoint and nested fast paths

#[test]
fn disjoint_boxes_take_the_fast_path() {
    let a = box_mesh([0.0; 3], [10.0; 3]).unwrap();
    let b = box_mesh([20.0, 0.0, 0.0], [10.0, 5.0, 5.0]).unwrap();
    let (u, st) = local(&a, &b, BoolKind::Union);
    assert!(st.disjoint_fast_path && st.path == CsgPath::Disjoint);
    assert_eq!((st.a_far_kept, st.b_far_kept), (12, 12));
    assert!(u.is_watertight());
    assert!(close(vol(&u), 1250.0, 1e-9));
    assert_eq!(u.faces.len(), 24);
    assert_eq!(stats(&u).euler, 4, "two sphere-like shells");
    let mut both = tri_keys(&a);
    both.extend(tri_keys(&b));
    assert_eq!(tri_keys(&u), both, "union concatenates verbatim");

    let (c, st) = local(&a, &b, BoolKind::Cut);
    assert!(st.disjoint_fast_path);
    assert_eq!(st.b_far_dropped, 12);
    assert_eq!(tri_keys(&c), tri_keys(&a), "cut keeps A verbatim");
    assert!(close(vol(&c), 1000.0, 1e-9));

    let e = boolean_localized(&a, &b, BoolKind::Intersect).unwrap_err();
    assert_eq!(e.code, ErrorCode::KernelError);
    assert!(
        e.message.contains("intersect produced an empty result"),
        "{e}"
    );
    // The full boolean agrees on all three.
    assert!(close(
        vol(&boolean_full(&a, &b, BoolKind::Union).unwrap()),
        1250.0,
        1e-9
    ));
    assert!(close(
        vol(&boolean_full(&a, &b, BoolKind::Cut).unwrap()),
        1000.0,
        1e-9
    ));
    assert!(boolean_full(&a, &b, BoolKind::Intersect).is_err());
}

#[test]
fn nested_box_gives_cavity_inner_and_outer() {
    let big = box_mesh([0.0; 3], [20.0; 3]).unwrap();
    let small = box_mesh([5.0; 3], [5.0; 3]).unwrap();

    let (u, st) = local(&big, &small, BoolKind::Union);
    assert_eq!(st.path, CsgPath::Nested);
    assert!(!st.disjoint_fast_path);
    assert_eq!((st.a_far_kept, st.b_far_dropped), (12, 12));
    assert_eq!(tri_keys(&u), tri_keys(&big), "union is the outer box");
    assert!(close(vol(&u), 8000.0, 1e-9));

    let (c, st) = local(&big, &small, BoolKind::Cut);
    assert_eq!(st.path, CsgPath::Nested);
    assert_eq!((st.a_far_kept, st.b_far_kept), (12, 12));
    assert!(c.is_watertight());
    assert!(close(vol(&c), 8000.0 - 125.0, 1e-9), "hollow cavity");
    assert_eq!(stats(&c).euler, 4, "outer shell plus cavity shell");
    // The inner shell is the small box reversed (facing into the cavity).
    let keys = tri_keys(&c);
    let (v, t) = small.to_triangles();
    for tri in &t {
        let p = [tri[0], tri[2], tri[1]].map(|i| [v[i].x, v[i].y, v[i].z]);
        assert!(
            keys.contains(&key(p)),
            "cavity triangle not reversed verbatim"
        );
    }
    assert!(tri_keys(&big).is_subset(&keys));

    let (i, st) = local(&big, &small, BoolKind::Intersect);
    assert_eq!(st.path, CsgPath::Nested);
    assert_eq!((st.a_far_dropped, st.b_far_kept), (12, 12));
    assert_eq!(tri_keys(&i), tri_keys(&small), "intersect is the inner box");

    // Cutting the big box out of the small one leaves nothing: structured error.
    let e = boolean_localized(&small, &big, BoolKind::Cut).unwrap_err();
    assert_eq!(e.code, ErrorCode::KernelError);
    assert!(e.message.contains("cut produced an empty result"), "{e}");
    // The full boolean gives the same volumes.
    assert!(close(
        vol(&boolean_full(&big, &small, BoolKind::Cut).unwrap()),
        7875.0,
        1e-9
    ));
    assert!(close(
        vol(&boolean_full(&big, &small, BoolKind::Intersect).unwrap()),
        125.0,
        1e-9
    ));
}

#[test]
fn overlapping_boxes_without_surface_contact_are_nested() {
    // A square frame; B floats inside the frame's opening: the boxes overlap, the solids do not.
    let outer = box_mesh([0.0; 3], [30.0, 30.0, 5.0]).unwrap();
    let opening = box_mesh([10.0, 10.0, -1.0], [10.0, 10.0, 7.0]).unwrap();
    let frame = boolean_full(&outer, &opening, BoolKind::Cut).unwrap();
    let inner = box_mesh([12.0, 12.0, 1.0], [6.0, 6.0, 3.0]).unwrap();
    let (u, st) = local(&frame, &inner, BoolKind::Union);
    assert_eq!(st.path, CsgPath::Nested);
    assert!(close(vol(&u), vol(&frame) + 108.0, 1e-9));
    assert_eq!(tri_keys(&u).len(), frame.faces.len() + 12);
    let (c, st) = local(&frame, &inner, BoolKind::Cut);
    assert_eq!(st.path, CsgPath::Nested);
    assert_eq!(tri_keys(&c), tri_keys(&frame));
    assert!(boolean_localized(&frame, &inner, BoolKind::Intersect).is_err());
}

#[test]
fn nested_solid_with_an_existing_cavity() {
    let big = box_mesh([0.0; 3], [20.0; 3]).unwrap();
    let small = box_mesh([5.0; 3], [5.0; 3]).unwrap();
    let (hollow, _) = local(&big, &small, BoolKind::Cut);
    assert!(close(vol(&hollow), 7875.0, 1e-9));
    let outer = box_mesh([-10.0; 3], [40.0; 3]).unwrap();
    // Cutting the hollow box out of a bigger one leaves a 20 mm cavity with the small box as an
    // island inside it: three shells, every far component kept or dropped whole.
    let (c, st) = local(&outer, &hollow, BoolKind::Cut);
    assert_eq!(st.path, CsgPath::Nested, "{st:?}");
    assert_eq!((st.a_far_kept, st.b_far_kept), (12, 24), "{st:?}");
    assert!(c.is_watertight());
    assert!(
        close(vol(&c), 64_000.0 - 8000.0 + 125.0, 1e-9),
        "{}",
        vol(&c)
    );
    assert_eq!(stats(&c).euler, 6, "outer shell, cavity shell, island");
    let (u, st) = local(&outer, &hollow, BoolKind::Union);
    assert_eq!((st.path, st.b_far_dropped), (CsgPath::Nested, 24));
    assert_eq!(tri_keys(&u), tri_keys(&outer));
    let (i, st) = local(&outer, &hollow, BoolKind::Intersect);
    assert_eq!((st.path, st.a_far_dropped), (CsgPath::Nested, 12));
    assert_eq!(
        tri_keys(&i),
        tri_keys(&hollow),
        "intersect is the hollow box"
    );
    assert!(close(vol(&i), 7875.0, 1e-9));
    // The full boolean agrees.
    assert!(close(
        vol(&boolean_full(&outer, &hollow, BoolKind::Cut).unwrap()),
        vol(&c),
        1e-9
    ));
}

// ---------------------------------------------------------------------------------------------
// Localized booleans on a high-poly plate

#[test]
fn localized_hole_preserves_far_triangles() {
    let a = plate();
    assert_eq!(a.faces.len(), 7040);
    assert!(close(vol(&a), 50_000.0, 1e-6));
    let tool = cylinder_mesh([50.3, 50.7, -1.0], 4.0, 7.0).unwrap();
    let (c, st) = local(&a, &tool, BoolKind::Cut);
    assert_eq!(st.path, CsgPath::LocalExact);
    assert!(!st.disjoint_fast_path);
    assert!(st.a_far_kept > 6000, "{st:?}");
    assert!(st.a_active < 300, "{st:?}");
    assert_eq!(
        st.a_active + st.a_far_kept + st.a_far_dropped,
        st.a_triangles
    );
    closed_and_printable(&c);
    let expected = 50_000.0 - cyl_volume(4.0, 5.0);
    assert!(close(vol(&c), expected, 1e-6), "{} vs {expected}", vol(&c));
    assert_eq!(bbox(&c), bbox(&a));
    let far = assert_far_verbatim(&a, &c, bbox(&tool), 2.6, false);
    assert!(far > 6000 && far <= st.a_far_kept, "{far} far triangles");
    // Bit-identical to the full exact boolean, and deterministic.
    let full = boolean_full(&a, &tool, BoolKind::Cut).unwrap();
    assert!(
        same_mesh(&c, &full),
        "localized result differs from the full boolean"
    );
    let (again, st2) = local(&a, &tool, BoolKind::Cut);
    assert!(same_mesh(&c, &again) && st == st2);
}

#[test]
fn localized_flush_boss_stays_exact() {
    let a = plate();
    // Flush (coplanar) contact: `mesh_kernel` resolves the coplanar overlap exactly.
    let boss = cylinder_mesh([50.3, 50.7, 5.0], 4.0, 6.0).unwrap();
    let (u, st) = local(&a, &boss, BoolKind::Union);
    assert_eq!(st.path, CsgPath::LocalExact, "{st:?}");
    assert!(st.a_far_kept > 6000, "{st:?}");
    closed_and_printable(&u);
    let expected = 50_000.0 + cyl_volume(4.0, 6.0);
    assert!(close(vol(&u), expected, 1e-6), "{} vs {expected}", vol(&u));
    let (lo, hi) = bbox(&u);
    assert_eq!(lo, [0.0; 3]);
    assert!(close(hi[2], 11.0, 1e-12) && hi[0] == 100.0 && hi[1] == 100.0);
    assert_far_verbatim(&a, &u, bbox(&boss), 2.6, false);
    assert!(same_mesh(
        &u,
        &boolean_full(&a, &boss, BoolKind::Union).unwrap()
    ));
}

/// The four top edges of the test plate, as faceted blend edges.
fn top_edges() -> [BlendEdge; 4] {
    let z = [0.0, 0.0, 1.0];
    let down = [0.0, 0.0, -1.0];
    [
        ([0.0, 0.0], [100.0, 0.0], [0.0, -1.0]),
        ([100.0, 0.0], [100.0, 100.0], [1.0, 0.0]),
        ([100.0, 100.0], [0.0, 100.0], [0.0, 1.0]),
        ([0.0, 100.0], [0.0, 0.0], [-1.0, 0.0]),
    ]
    .map(|(a, b, n): ([f64; 2], [f64; 2], [f64; 2])| BlendEdge {
        a: [a[0], a[1], 5.0],
        b: [b[0], b[1], 5.0],
        n: [z, [n[0], n[1], 0.0]],
        t: [[-n[0], -n[1], 0.0], down],
    })
}

#[test]
fn localized_bsp_fillets_around_corners() {
    // Each fillet tool overlaps the previous one at a mitred corner, where the exact kernel
    // refuses the near-coincident tangent faces; the localized BSP clips only the edge strip.
    let mut m = plate();
    let mut bsp = 0;
    for (i, e) in top_edges().iter().enumerate() {
        let t = blend::tool(e, 1.0, true).unwrap();
        assert!(!t.add);
        let before = m.clone();
        let (next, st) = local(&m, &t.mesh, BoolKind::Cut);
        assert!(
            matches!(st.path, CsgPath::LocalExact | CsgPath::LocalBsp),
            "edge {i}: {st:?}"
        );
        bsp += usize::from(st.path == CsgPath::LocalBsp);
        assert!(st.a_far_kept > 6000, "edge {i}: {st:?}");
        closed_and_printable(&next);
        // A polygonal fillet of r = 1 along a 100 mm edge removes a bit more than (1 - pi/4) * 100.
        let removed = vol(&before) - vol(&next);
        assert!(
            removed > 21.0 && removed < 23.0,
            "edge {i} removed {removed}"
        );
        // Same geometry as the full boolean.
        let full = boolean_full(&before, &t.mesh, BoolKind::Cut).unwrap();
        assert!(close(vol(&full), vol(&next), 1e-6), "edge {i}");
        assert_eq!(bbox(&full), bbox(&next));
        assert_far_verbatim(&before, &next, bbox(&t.mesh), 2.6, false);
        let (again, st2) = local(&before, &t.mesh, BoolKind::Cut);
        assert!(
            same_mesh(&next, &again) && st == st2,
            "edge {i} not deterministic"
        );
        m = next;
    }
    assert!(
        bsp >= 2,
        "the corner fillets should reach the localized BSP"
    );
}

#[test]
fn localized_corner_overlap_all_three_ops_with_high_poly_tool() {
    let a = plate();
    let b = grid_box([95.3, 95.7, -2.1], [20.0, 20.0, 10.0], [8, 8, 4]);
    let overlap = (100.0 - 95.3) * (100.0 - 95.7) * 5.0;
    let (va, vb) = (vol(&a), vol(&b));
    for (kind, expected) in [
        (BoolKind::Union, va + vb - overlap),
        (BoolKind::Cut, va - overlap),
        (BoolKind::Intersect, overlap),
    ] {
        let (m, st) = local(&a, &b, kind);
        assert_eq!(st.path, CsgPath::LocalExact, "{kind:?} {st:?}");
        closed_and_printable_if_fits(&m);
        assert!(
            close(vol(&m), expected, 1e-6),
            "{kind:?}: {} vs {expected}",
            vol(&m)
        );
        assert!(
            same_mesh(&m, &boolean_full(&a, &b, kind).unwrap()),
            "{kind:?}"
        );
        match kind {
            BoolKind::Union => {
                assert!(st.a_far_kept > 6000 && st.b_far_kept > 0, "{st:?}");
                assert_far_verbatim(&a, &m, bbox(&b), 0.5, false);
                assert_far_verbatim(&b, &m, bbox(&a), 0.5, false);
            }
            BoolKind::Cut => {
                assert!(st.a_far_kept > 6000 && st.b_far_dropped > 0, "{st:?}");
                assert_far_verbatim(&a, &m, bbox(&b), 0.5, false);
            }
            BoolKind::Intersect => {
                assert!(st.a_far_dropped > 6000 && st.b_far_dropped > 0, "{st:?}");
                assert_eq!(st.a_far_kept + st.b_far_kept, 0);
            }
        }
    }
}

fn closed_and_printable_if_fits(m: &Mesh) {
    let s = stats(m);
    assert!(s.watertight && s.finite && s.degenerate == 0);
    let (lo, hi) = (s.bbox_min, s.bbox_max);
    if (0..3).all(|k| hi[k] - lo[k] <= 256.0) {
        closed_and_printable(m);
    }
}

// ---------------------------------------------------------------------------------------------
// Coplanar, tangent and grazing contact

#[test]
fn flush_pocket_and_stacked_block_on_high_poly_plate() {
    let a = plate();
    // Pocket whose floor is inside and whose top is coplanar with the plate top.
    let pocket = box_mesh([30.3, 30.7, 3.0], [10.0, 10.0, 2.0]).unwrap();
    let (c, st) = local(&a, &pocket, BoolKind::Cut);
    assert!(
        matches!(st.path, CsgPath::LocalExact | CsgPath::LocalBsp),
        "{st:?}"
    );
    assert!(st.a_far_kept > 5000, "{st:?}");
    closed_and_printable(&c);
    assert!(close(vol(&c), 50_000.0 - 200.0, 1e-6), "{}", vol(&c));
    assert_far_verbatim(&a, &c, bbox(&pocket), 2.6, false);

    // A block resting on the top face (face contact only): union adds its volume.
    let block = box_mesh([60.3, 10.7, 5.0], [7.0, 3.0, 4.0]).unwrap();
    let (u, st) = local(&a, &block, BoolKind::Union);
    assert!(
        matches!(st.path, CsgPath::LocalExact | CsgPath::LocalBsp),
        "{st:?}"
    );
    assert!(st.a_far_kept > 6000, "{st:?}");
    closed_and_printable(&u);
    assert!(close(vol(&u), 50_000.0 + 84.0, 1e-6), "{}", vol(&u));
    assert_far_verbatim(&a, &u, bbox(&block), 2.6, false);
    // Resting blocks share no volume: intersect is empty, cut leaves the plate.
    assert!(boolean_localized(&a, &block, BoolKind::Intersect).is_err());
    let (c2, _) = local(&a, &block, BoolKind::Cut);
    assert!(close(vol(&c2), 50_000.0, 1e-6));
}

#[test]
fn edge_touching_boxes_fail_closed() {
    let a = box_mesh([0.0; 3], [10.0; 3]).unwrap();
    let b = box_mesh([10.0, 10.0, 0.0], [10.0; 3]).unwrap();
    // Only an edge is shared: the union is non-manifold, so it is refused with a structured error.
    let e = boolean_localized(&a, &b, BoolKind::Union).unwrap_err();
    assert_eq!(e.code, ErrorCode::KernelError);
    // Cut of an edge-touching box leaves A's volume; intersect has none.
    match boolean_localized(&a, &b, BoolKind::Cut) {
        Ok((m, _)) => {
            assert!(m.is_watertight());
            assert!(close(vol(&m), 1000.0, 1e-9));
        }
        Err(e) => assert_eq!(e.code, ErrorCode::KernelError),
    }
    assert!(boolean_localized(&a, &b, BoolKind::Intersect).is_err());
}

#[test]
fn grazing_sphere_cut_and_tangent_cylinder() {
    let a = plate();
    // A sphere dipping 0.5 mm into the top face.
    let s = sphere_mesh([20.3, 70.7, 5.0 + 3.5], 4.0).unwrap();
    let (c, st) = local(&a, &s, BoolKind::Cut);
    assert_eq!(st.path, CsgPath::LocalExact, "{st:?}");
    closed_and_printable(&c);
    let removed = 50_000.0 - vol(&c);
    // Exact cap volume for r = 4, h = 0.5 is pi h^2 (3r - h) / 3 = 2.88; the faceted sphere is
    // inscribed, so it removes a little less.
    assert!(removed > 2.0 && removed < 2.89, "removed {removed}");
    let (i, _) = local(&a, &s, BoolKind::Intersect);
    assert!(close(vol(&i), removed, 1e-6));
    assert_far_verbatim(&a, &c, bbox(&s), 2.6, false);

    // A sphere resting on the top face touches it at one point (zero-volume contact); the
    // point-contact rule must not depend on the plate triangulation under it.
    sphere_point_contact_is_triangulation_independent(&a);

    // A horizontal cylinder whose side just touches the top face along a line: no overlap.
    let tangent = {
        let base = cylinder_mesh([0.0, 0.0, 0.0], 2.0, 10.0).unwrap();
        let (v, t) = base.to_triangles();
        // Rotate z -> x and lift so the lowest generator lies on z = 5.
        let lowest = v.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
        let v: Vec<Vec3> = v
            .iter()
            .map(|p| Vec3::new(p.z + 40.3, p.y + 40.7, p.x - lowest + 5.0))
            .collect();
        let m = Mesh::from_triangles(v, &t.iter().map(|t| [t[0], t[2], t[1]]).collect::<Vec<_>>())
            .unwrap();
        assert!(vol(&m) > 0.0);
        m
    };
    match boolean_localized(&a, &tangent, BoolKind::Cut) {
        Ok((m, _)) => {
            assert!(m.is_watertight());
            assert!(close(vol(&m), 50_000.0, 1e-6), "{}", vol(&m));
        }
        Err(e) => assert_eq!(e.code, ErrorCode::KernelError),
    }
}

/// A sphere resting on the plate's top face with its lowest vertex on a face interior, on a grid
/// edge and on a grid vertex: union is refused in all three (the shells would touch at a point),
/// cut leaves the plate and intersect is empty, the same way each time.
fn sphere_point_contact_is_triangulation_independent(a: &Mesh) {
    // The plate's top grid has a 2.5 mm pitch: (50, 50) is a vertex, (50, 51.25) is on an edge.
    for (place, c) in [
        ("face interior", [50.3, 50.7]),
        ("edge", [50.0, 51.25]),
        ("vertex", [50.0, 50.0]),
    ] {
        let rest = sphere_mesh([c[0], c[1], 9.0], 4.0).unwrap();
        assert_eq!(bbox(&rest).0[2], 5.0, "{place}");
        let e = boolean_localized(a, &rest, BoolKind::Union)
            .map(|(_, st)| st)
            .expect_err(place);
        assert_eq!(e.code, ErrorCode::KernelError, "{place}: {e}");
        assert!(
            e.hint.as_deref().is_some_and(|h| h.contains("at a point")),
            "{place}: {e}"
        );
        let (c, st) = local(a, &rest, BoolKind::Cut);
        assert!(st.a_far_kept > 6000, "{place}: {st:?}");
        closed_and_printable(&c);
        assert!(close(vol(&c), 50_000.0, 1e-6), "{place}: {}", vol(&c));
        assert_eq!(stats(&c).euler, 2, "{place}: one shell");
        assert!(
            boolean_localized(a, &rest, BoolKind::Intersect).is_err(),
            "{place}"
        );
        // The full boolean follows the same rule.
        assert!(boolean_full(a, &rest, BoolKind::Union).is_err(), "{place}");
    }
}

#[test]
fn high_poly_edge_touching_boxes_fail_closed_on_the_local_path() {
    let a = grid_box([0.0; 3], [10.0; 3], [8, 8, 8]);
    let b = grid_box([10.0, 10.0, 0.0], [10.0; 3], [8, 8, 8]);
    let e = boolean_localized(&a, &b, BoolKind::Union).unwrap_err();
    assert_eq!(e.code, ErrorCode::KernelError, "{e}");
    assert!(boolean_localized(&a, &b, BoolKind::Intersect).is_err());
    // Cut leaves A: only the triangles along the shared edge are active.
    let (c, st) = local(&a, &b, BoolKind::Cut);
    assert!(
        matches!(st.path, CsgPath::LocalExact | CsgPath::LocalBsp),
        "{st:?}"
    );
    assert!(st.a_far_kept > 0 && st.a_active < st.a_triangles, "{st:?}");
    assert_eq!(
        st.a_active + st.a_far_kept + st.a_far_dropped,
        st.a_triangles
    );
    closed_and_printable(&c);
    assert!(close(vol(&c), 1000.0, 1e-9), "{}", vol(&c));
    assert_far_verbatim(&a, &c, bbox(&b), 1.3, false);
    // A box resting edge-on high-poly plate face: the local BSP keeps the plate far triangles.
    let p = plate();
    let bar = grid_box([40.3, 40.7, 5.0], [10.0, 10.0, 3.0], [4, 4, 2]);
    let (u, st) = local(&p, &bar, BoolKind::Union);
    assert!(
        matches!(st.path, CsgPath::LocalExact | CsgPath::LocalBsp),
        "{st:?}"
    );
    assert!(st.a_far_kept > 6000, "{st:?}");
    closed_and_printable(&u);
    assert!(close(vol(&u), 50_000.0 + 300.0, 1e-6), "{}", vol(&u));
}

// ---------------------------------------------------------------------------------------------
// Chains

#[test]
fn chained_holes_and_bosses_stay_local_and_deterministic() {
    let run = || {
        let mut m = plate();
        let centers = [
            [15.3, 15.7],
            [84.3, 15.7],
            [15.3, 84.7],
            [84.3, 84.7],
            [50.3, 50.7],
        ];
        let mut log = Vec::new();
        for c in centers {
            let tool = cylinder_mesh([c[0], c[1], -1.0], 3.0, 7.0).unwrap();
            let before = m.clone();
            let (next, st) = local(&m, &tool, BoolKind::Cut);
            assert_eq!(st.path, CsgPath::LocalExact, "{st:?}");
            assert!(st.a_far_kept > 6000, "{st:?}");
            assert_far_verbatim(&before, &next, bbox(&tool), 2.6, false);
            log.push(st);
            m = next;
        }
        for c in [[32.3, 32.7], [67.3, 67.7]] {
            let boss = cylinder_mesh([c[0], c[1], 5.0], 2.5, 3.0).unwrap();
            let before = m.clone();
            let (next, st) = local(&m, &boss, BoolKind::Union);
            assert_eq!(st.path, CsgPath::LocalExact, "{st:?}");
            assert!(st.a_far_kept > 6000, "{st:?}");
            assert_far_verbatim(&before, &next, bbox(&boss), 2.6, false);
            log.push(st);
            m = next;
        }
        (m, log)
    };
    let (m, log) = run();
    closed_and_printable(&m);
    let expected = 50_000.0 - 5.0 * cyl_volume(3.0, 5.0) + 2.0 * cyl_volume(2.5, 3.0);
    assert!(close(vol(&m), expected, 1e-6), "{} vs {expected}", vol(&m));
    assert_eq!(
        stats(&m).euler,
        2 - 2 * 5,
        "genus 5 after five through holes"
    );
    let (again, log2) = run();
    assert!(
        same_mesh(&m, &again) && log == log2,
        "chain is not deterministic"
    );
}

#[test]
fn performance_sanity_on_multi_thousand_triangle_meshes() {
    let a = grid_box([0.0; 3], [120.0, 120.0, 6.0], [60, 60, 3]);
    assert!(a.faces.len() > 15_000);
    let tool = cylinder_mesh([60.3, 60.7, -1.0], 5.0, 8.0).unwrap();
    let t0 = std::time::Instant::now();
    let (c, st) = local(&a, &tool, BoolKind::Cut);
    let dt = t0.elapsed();
    assert_eq!(st.path, CsgPath::LocalExact);
    assert!(st.a_active * 20 < st.a_triangles, "{st:?}");
    assert!(c.is_watertight());
    let expected = 120.0 * 120.0 * 6.0 - cyl_volume(5.0, 6.0);
    assert!(close(vol(&c), expected, 1e-6));
    // Generous bound (unoptimized test builds); the work is proportional to the active band.
    assert!(dt.as_secs_f64() < 60.0, "localized cut took {dt:?}");
}

// ---------------------------------------------------------------------------------------------
// Fail-closed inputs

#[test]
fn invalid_inputs_fail_closed() {
    let good = box_mesh([0.0; 3], [10.0; 3]).unwrap();
    let mut nan = box_mesh([2.0; 3], [3.0; 3]).unwrap();
    nan.vertices[0].x = f64::NAN;
    for kind in [BoolKind::Union, BoolKind::Cut, BoolKind::Intersect] {
        let e = boolean_localized(&good, &nan, kind).unwrap_err();
        assert_eq!(e.code, ErrorCode::KernelError);
        assert!(e.message.contains("non-finite"), "{e}");
        let mut inf = good.clone();
        inf.vertices[3].z = f64::INFINITY;
        assert!(boolean_localized(&inf, &good, kind).is_err());
    }
    // Empty, open and degenerate operands never panic; any result is a closed solid.
    let open = {
        let (v, t) = good.to_triangles();
        Mesh::from_triangles(v, &t[1..]).unwrap()
    };
    let flat = box_mesh([1.0; 3], [5.0, 5.0, 0.0]).unwrap();
    for other in [Mesh::default(), open, flat] {
        for kind in [BoolKind::Union, BoolKind::Cut, BoolKind::Intersect] {
            match boolean_localized(&good, &other, kind) {
                Ok((m, _)) => assert!(m.is_watertight() && stats(&m).finite),
                Err(e) => assert_eq!(e.code, ErrorCode::KernelError),
            }
        }
    }
    // Huge coordinates: far-off operands are disjoint; extents near f64::MAX are refused or exact.
    let far = box_mesh([1e15, 1e15, 1e15], [10.0; 3]).unwrap();
    let (u, st) = local(&good, &far, BoolKind::Union);
    assert!(st.disjoint_fast_path && u.is_watertight());
    let v = vec![
        Vec3::new(-1.7e308, -1.7e308, -1.7e308),
        Vec3::new(1.7e308, -1.7e308, -1.7e308),
        Vec3::new(0.0, 1.7e308, -1.7e308),
        Vec3::new(0.0, 0.0, 1.7e308),
    ];
    let huge = Mesh::from_triangles(v, &[[0, 2, 1], [0, 1, 3], [1, 2, 3], [2, 0, 3]]).unwrap();
    assert!(huge.is_watertight());
    match boolean_localized(&huge, &good, BoolKind::Cut) {
        Ok((m, _)) => assert!(m.is_watertight() && stats(&m).finite),
        Err(e) => assert_eq!(e.code, ErrorCode::KernelError),
    }
}

#[test]
fn huge_finite_coordinates_are_not_localized() {
    // Overlapping boxes around 1e200: squared lengths overflow there, so nothing is localized
    // (path `Full`, every triangle active) and any result is a finite closed solid.
    let a = grid_box([1e200; 3], [1e199; 3], [3, 3, 3]);
    let b = grid_box([1.05e200; 3], [1e199; 3], [3, 3, 3]);
    for kind in [BoolKind::Union, BoolKind::Cut, BoolKind::Intersect] {
        match boolean_localized(&a, &b, kind) {
            Ok((m, st)) => {
                assert_eq!(st.path, CsgPath::Full, "{kind:?}");
                assert_eq!((st.a_active, st.b_active), (a.faces.len(), b.faces.len()));
                assert_eq!(st.a_far_kept + st.b_far_kept, 0, "{kind:?}");
                assert!(m.is_watertight() && stats(&m).finite, "{kind:?}");
            }
            Err(e) => assert_eq!(e.code, ErrorCode::KernelError, "{kind:?}: {e}"),
        }
    }
    // Disjoint operands at that scale still take the exact concatenation fast path.
    let c = grid_box([-1e200; 3], [1e199; 3], [2, 2, 2]);
    let (u, st) = local(&a, &c, BoolKind::Union);
    assert!(st.disjoint_fast_path && u.is_watertight());
    assert_eq!(u.faces.len(), a.faces.len() + c.faces.len());
    // Just past the localization limit the same plate-and-hole cut runs the full boolean.
    let shift = 2e9;
    let p = grid_box([shift, 0.0, 0.0], [100.0, 100.0, 5.0], [10, 10, 2]);
    let tool = cylinder_mesh([shift + 50.3, 50.7, -1.0], 4.0, 7.0).unwrap();
    match boolean_localized(&p, &tool, BoolKind::Cut) {
        Ok((m, st)) => {
            assert_eq!(st.path, CsgPath::Full);
            assert!(m.is_watertight());
        }
        Err(e) => assert_eq!(e.code, ErrorCode::KernelError, "{e}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Integration through eval

#[test]
fn eval_plate_with_holes_reaches_the_localized_path() {
    let mut ses = session(BrepBackend::Faceted);
    let holes = [
        (20, 20),
        (60, 20),
        (100, 20),
        (140, 20),
        (180, 20),
        (20, 100),
        (60, 100),
        (100, 100),
    ];
    let at = holes
        .iter()
        .map(|(x, y)| format!("({x},{y})"))
        .collect::<Vec<_>>()
        .join(", ");
    let code = format!("plate = box(200, 120, 6) | holes(d=5, at=[{at}], through=true)");
    ses.eval(&code, &EvalOptions::default())
        .unwrap_or_else(|e| panic!("{e}"));
    let st = localize::last_stats().expect("a triangle boolean ran");
    assert_eq!(st.path, CsgPath::LocalExact, "{st:?}");
    assert!(st.a_far_kept > 0 && st.a_active < st.a_triangles, "{st:?}");
    let part = ses.part("plate").unwrap();
    assert!(part.summary.closed && part.summary.valid);
    let expected = 200.0 * 120.0 * 6.0 - holes.len() as f64 * cyl_volume(2.5, 6.0);
    assert!(
        (part.summary.volume_mm3 - expected).abs() <= 1e-6 * expected,
        "{} vs {expected}",
        part.summary.volume_mm3
    );
    // A flush boss on the holed plate: the coplanar contact is localized too (small operands
    // take the same path order as large ones), a closed solid with the boss volume added.
    let before = part.summary.volume_mm3;
    ses.eval(
        "part = plate | union(cylinder(d=10, h=4, at=(40, 60, 6)))",
        &EvalOptions::default(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let st = localize::last_stats().expect("the boss union ran");
    assert!(
        matches!(st.path, CsgPath::LocalExact | CsgPath::LocalBsp),
        "{st:?}"
    );
    assert!(st.a_far_kept > 0 && st.a_active < st.a_triangles, "{st:?}");
    let p = ses.part("part").unwrap();
    assert!(p.summary.closed && p.summary.valid);
    assert!(close(
        p.summary.volume_mm3,
        before + cyl_volume(5.0, 4.0),
        1e-6
    ));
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
    // Localized CSG adds nothing to the tool surface.
    let txt = text(&list);
    assert!(!txt.contains("localiz") && !txt.contains("CsgStats"));
    let ses = session(BrepBackend::Faceted);
    let v = agent_model::inspect::inspect(
        &ses,
        &InspectRequest {
            topic: Some("print".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(get(&v, &["doc"]).as_str().is_some());
}
