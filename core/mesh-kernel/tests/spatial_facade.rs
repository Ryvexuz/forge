//! `MeshSpatialBackend` facade: generic `&dyn` callers, `FoundationBvhSpatialBackend`
//! vs `ParrySpatialBackend` geometric parity, and identical fail-closed validation.

use mesh_kernel::r#gen::{self, SeededRng};
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::spatial::{
    MeshSpatialBackend, ParrySpatialBackend, PointProjectionHit, RayCulling, RayIntersectionHit,
    SpatialBackendKind, SpatialMeshQuery, SpatialQueryError,
};
use mesh_kernel::spatial_bvh::FoundationBvhSpatialBackend;
use mesh_kernel::vec3::Vec3;

const TOL: f64 = 1e-5;
const CULLINGS: [RayCulling; 3] = [
    RayCulling::TwoSided,
    RayCulling::IgnoreBackfaces,
    RayCulling::IgnoreFrontfaces,
];

struct Fixture {
    name: String,
    vertices: Vec<Vec3>,
    triangles: Vec<[usize; 3]>,
}

fn fixture(name: impl Into<String>, mesh: r#gen::Mesh) -> Fixture {
    Fixture {
        name: name.into(),
        vertices: mesh
            .vertices
            .iter()
            .map(|&[x, y, z]| Vec3::new(x, y, z))
            .collect(),
        triangles: mesh.triangles,
    }
}

fn fixtures() -> Vec<Fixture> {
    let mut all = vec![
        fixture("box48", r#gen::closed_box_with_triangles(48).unwrap()),
        fixture("box300", r#gen::closed_box_with_triangles(300).unwrap()),
        fixture("icosphere2", r#gen::icosphere(2).unwrap()),
        fixture("icosphere3", r#gen::icosphere(3).unwrap()),
    ];
    for seed in [3_u64, 17, 2026] {
        all.push(fixture(
            format!("jittered{seed}"),
            r#gen::jittered_closed_mesh(seed).unwrap(),
        ));
    }
    all
}

fn backends(
    f: &Fixture,
    oriented: bool,
) -> (Box<dyn MeshSpatialBackend>, Box<dyn MeshSpatialBackend>) {
    let parry = SpatialBackendKind::Parry
        .build_from_triangles_f64(&f.vertices, &f.triangles, oriented)
        .unwrap();
    let bvh = SpatialBackendKind::FoundationBvh
        .build_from_triangles_f64(&f.vertices, &f.triangles, oriented)
        .unwrap();
    assert_eq!(parry.kind(), SpatialBackendKind::Parry);
    assert_eq!(bvh.kind(), SpatialBackendKind::FoundationBvh);
    (parry, bvh)
}

fn uniform(rng: &mut SeededRng, lo: f64, hi: f64) -> f64 {
    lo + (hi - lo) * rng.next_f64_unit()
}

fn random_point(rng: &mut SeededRng, extent: f64) -> Vec3 {
    Vec3::new(
        uniform(rng, -extent, extent),
        uniform(rng, -extent, extent),
        uniform(rng, -extent, extent),
    )
}

fn close(a: Vec3, b: Vec3, tol: f64) -> bool {
    (a - b).length() < tol
}

// ---------------------------------------------------------------------------
// A custom, non-parry, non-BVH backend: brute force + generalized winding number.
// It proves the trait is implementable by third parties and gives an independent
// containment oracle.
// ---------------------------------------------------------------------------

struct BruteForceWindingBackend {
    vertices: Vec<Vec3>,
    triangles: Vec<[usize; 3]>,
}

impl BruteForceWindingBackend {
    fn corners(&self, t: usize) -> [Vec3; 3] {
        self.triangles[t].map(|i| self.vertices[i])
    }

    fn closest_on_triangle(p: Vec3, [a, b, c]: [Vec3; 3]) -> Vec3 {
        // Ericson, Real-Time Collision Detection 5.1.5 (written independently here).
        let (ab, ac, ap) = (b - a, c - a, p - a);
        let (d1, d2) = (ab.dot(ap), ac.dot(ap));
        if d1 <= 0.0 && d2 <= 0.0 {
            return a;
        }
        let bp = p - b;
        let (d3, d4) = (ab.dot(bp), ac.dot(bp));
        if d3 >= 0.0 && d4 <= d3 {
            return b;
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            return a + ab * (d1 / (d1 - d3));
        }
        let cp = p - c;
        let (d5, d6) = (ab.dot(cp), ac.dot(cp));
        if d6 >= 0.0 && d5 <= d6 {
            return c;
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            return a + ac * (d2 / (d2 - d6));
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
            return b + (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)));
        }
        let denom = 1.0 / (va + vb + vc);
        a + ab * (vb * denom) + ac * (vc * denom)
    }

    fn distance_to_triangle(&self, p: Vec3, t: usize) -> f64 {
        (p - Self::closest_on_triangle(p, self.corners(t))).length()
    }

    /// Generalized winding number (Jacobson et al. 2013, van Oosterom-Strackee solid angle).
    fn winding_number(&self, p: Vec3) -> f64 {
        let mut total = 0.0;
        for t in 0..self.triangles.len() {
            let [a, b, c] = self.corners(t).map(|v| v - p);
            let (la, lb, lc) = (a.length(), b.length(), c.length());
            let num = a.dot(b.cross(c));
            let den = la * lb * lc + a.dot(b) * lc + b.dot(c) * la + c.dot(a) * lb;
            total += 2.0 * num.atan2(den);
        }
        total / (4.0 * std::f64::consts::PI)
    }

    fn nearest(&self, p: Vec3) -> PointProjectionHit {
        let mut best = PointProjectionHit {
            point: p,
            distance: f64::INFINITY,
            is_inside: false,
            triangle_id: 0,
        };
        for t in 0..self.triangles.len() {
            let q = Self::closest_on_triangle(p, self.corners(t));
            let d = (p - q).length();
            if d < best.distance {
                best = PointProjectionHit {
                    point: q,
                    distance: d,
                    is_inside: false,
                    triangle_id: t as u32,
                };
            }
        }
        best.is_inside = self.winding_number(p) > 0.5;
        best
    }
}

impl MeshSpatialBackend for BruteForceWindingBackend {
    fn kind(&self) -> SpatialBackendKind {
        // Custom backends reuse an existing tag; the facade does not dispatch on it.
        SpatialBackendKind::FoundationBvh
    }

    fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    fn project_point(&self, point: Vec3, _solid: bool) -> PointProjectionHit {
        self.nearest(point)
    }

    fn project_point_with_max_dist(
        &self,
        point: Vec3,
        _solid: bool,
        max_dist: f64,
    ) -> Option<PointProjectionHit> {
        let hit = self.nearest(point);
        (max_dist.is_finite() && max_dist >= 0.0 && hit.distance < max_dist).then_some(hit)
    }

    fn contains_point(&self, point: Vec3) -> bool {
        self.winding_number(point) > 0.5
    }

    fn cast_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_toi: f64,
        _solid: bool,
        culling: RayCulling,
    ) -> Option<RayIntersectionHit> {
        let mut best: Option<RayIntersectionHit> = None;
        for t in 0..self.triangles.len() {
            let [a, b, c] = self.corners(t);
            let n = (b - a).cross(c - a);
            let facing = n.dot(dir);
            let keep = match culling {
                RayCulling::TwoSided => facing != 0.0,
                RayCulling::IgnoreBackfaces => facing < 0.0,
                RayCulling::IgnoreFrontfaces => facing > 0.0,
            };
            if !keep {
                continue;
            }
            // Plane hit + inside-triangle test via barycentric signs.
            let toi = (a - origin).dot(n) / facing;
            if !(toi >= 0.0 && toi < max_toi) {
                continue;
            }
            let q = origin + dir * toi;
            let inside = [(a, b), (b, c), (c, a)]
                .iter()
                .all(|&(u, v)| (v - u).cross(q - u).dot(n) >= 0.0);
            if inside && best.is_none_or(|h| toi < h.time_of_impact) {
                let n = n.normalized();
                best = Some(RayIntersectionHit {
                    time_of_impact: toi,
                    point: q,
                    normal: if (origin - a).dot(n) < 0.0 { -n } else { n },
                    triangle_id: t as u32,
                });
            }
        }
        best
    }

    fn query_aabb(&self, min: Vec3, max: Vec3) -> Vec<u32> {
        (0..self.triangles.len())
            .filter(|&t| {
                let [a, b, c] = self.corners(t);
                let lo = [
                    a.x.min(b.x).min(c.x),
                    a.y.min(b.y).min(c.y),
                    a.z.min(b.z).min(c.z),
                ];
                let hi = [
                    a.x.max(b.x).max(c.x),
                    a.y.max(b.y).max(c.y),
                    a.z.max(b.z).max(c.z),
                ];
                lo[0] <= max.x
                    && hi[0] >= min.x
                    && lo[1] <= max.y
                    && hi[1] >= min.y
                    && lo[2] <= max.z
                    && hi[2] >= min.z
            })
            .map(|t| t as u32)
            .collect()
    }
}

/// A generic caller that only knows the Broadsword trait.
fn surface_report(backend: &dyn MeshSpatialBackend) -> (usize, bool, bool, f64, Option<f64>) {
    let inside = backend.contains_point(Vec3::new(0.05, -0.02, 0.03));
    let outside = backend.contains_point(Vec3::new(4.0, 0.0, 0.0));
    let dist = backend.distance_to_point(Vec3::new(3.0, 0.0, 0.0), false);
    let toi = backend
        .cast_ray(
            Vec3::new(5.0, 0.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            f64::INFINITY,
            false,
            RayCulling::IgnoreBackfaces,
        )
        .map(|h| h.time_of_impact);
    (backend.triangle_count(), inside, outside, dist, toi)
}

#[test]
fn generic_dyn_caller_drives_parry_foundation_and_custom_backends() {
    let cube = fixture("box48", r#gen::closed_box_with_triangles(48).unwrap());
    let (parry, bvh) = backends(&cube, true);
    let custom = BruteForceWindingBackend {
        vertices: cube.vertices.clone(),
        triangles: cube.triangles.clone(),
    };
    let list: [&dyn MeshSpatialBackend; 3] = [parry.as_ref(), bvh.as_ref(), &custom];
    for backend in list {
        let (count, inside, outside, dist, toi) = surface_report(backend);
        assert_eq!(count, 48);
        assert!(inside, "{:?} must contain the cube centre", backend.kind());
        assert!(!outside);
        assert!((dist - 2.0).abs() < TOL, "distance {dist}");
        assert!((toi.expect("ray must hit +X face") - 4.0).abs() < TOL);
    }
    // Default kind is the unchanged parry path.
    assert_eq!(SpatialBackendKind::default(), SpatialBackendKind::Parry);
}

#[test]
fn parry_trait_impl_is_bit_identical_to_inherent_methods() {
    let f = fixture("icosphere2", r#gen::icosphere(2).unwrap());
    let query: ParrySpatialBackend =
        SpatialMeshQuery::from_triangles_f64(&f.vertices, &f.triangles, true).unwrap();
    let dynq: &dyn MeshSpatialBackend = &query;
    let mut rng = SeededRng::new(11);
    for _ in 0..200 {
        let p = random_point(&mut rng, 2.0);
        assert_eq!(dynq.project_point(p, false), query.project_point(p, false));
        assert_eq!(
            dynq.project_point_with_max_dist(p, true, 0.5),
            query.project_point_with_max_dist(p, true, 0.5)
        );
        assert_eq!(
            dynq.distance_to_point(p, false).to_bits(),
            query.distance_to_point(p, false).to_bits()
        );
        assert_eq!(dynq.contains_point(p), query.contains_point(p));
        let d = random_point(&mut rng, 1.0);
        for culling in CULLINGS {
            assert_eq!(
                dynq.cast_ray(p, d, 10.0, false, culling),
                query.cast_ray(p, d, 10.0, false, culling)
            );
        }
        let mut expected = query.intersect_aabb(p, p + Vec3::new(0.5, 0.5, 0.5));
        expected.sort_unstable();
        assert_eq!(dynq.query_aabb(p, p + Vec3::new(0.5, 0.5, 0.5)), expected);
    }
}

#[test]
fn point_projection_and_containment_parity() {
    let mut rng = SeededRng::new(0x0006_a405);
    let mut compared = 0_usize;
    let mut containment = 0_usize;
    let mut max_dist_checks = 0_usize;
    let mut ties = 0_usize;
    let mut interior = 0_usize;
    for f in fixtures() {
        let custom = BruteForceWindingBackend {
            vertices: f.vertices.clone(),
            triangles: f.triangles.clone(),
        };
        for oriented in [true, false] {
            let (parry, bvh) = backends(&f, oriented);
            assert_eq!(parry.triangle_count(), bvh.triangle_count());
            for i in 0..120 {
                // Every fourth sample is drawn near the mesh so interiors are well covered.
                let p = random_point(&mut rng, if i % 4 == 0 { 1.2 } else { 2.5 });
                let hp = parry.project_point(p, false);
                let hb = bvh.project_point(p, false);
                assert!(
                    (hp.distance - hb.distance).abs() < TOL,
                    "{} oriented={oriented} p={p:?}: parry {} vs bvh {}",
                    f.name,
                    hp.distance,
                    hb.distance
                );
                if !close(hp.point, hb.point, TOL) {
                    // parry works in f32: when two triangles are equidistant within f32
                    // rounding it may pick the other one. Prove it is a genuine tie: the
                    // exact f64 distance to parry's triangle equals the optimum.
                    let other = custom.distance_to_triangle(p, hp.triangle_id as usize);
                    assert!(
                        (other - hb.distance).abs() < 1e-6,
                        "{} p={p:?}: {hp:?} vs {hb:?} (exact distance to parry triangle {other})",
                        f.name
                    );
                    ties += 1;
                }
                // The foundation backend is exact in f64: equal to the brute-force oracle.
                let hc = custom.project_point(p, false);
                assert!((hb.distance - hc.distance).abs() < 1e-12, "{}", f.name);
                compared += 1;

                // Points well away from the surface classify identically.
                if hp.distance > 1e-3 {
                    assert_eq!(
                        hp.is_inside, hb.is_inside,
                        "{} oriented={oriented} p={p:?}",
                        f.name
                    );
                    assert_eq!(
                        parry.contains_point(p),
                        bvh.contains_point(p),
                        "{} oriented={oriented} p={p:?}",
                        f.name
                    );
                    let signed_p = parry.distance_to_point(p, false);
                    let signed_b = bvh.distance_to_point(p, false);
                    assert!((signed_p - signed_b).abs() < TOL);
                    if oriented {
                        // Pseudo-normal classification agrees with the winding number.
                        assert_eq!(
                            bvh.contains_point(p),
                            custom.contains_point(p),
                            "{}",
                            f.name
                        );
                        interior += usize::from(bvh.contains_point(p));
                    } else {
                        assert!(
                            !bvh.contains_point(p),
                            "off-surface point is not on the surface"
                        );
                    }
                    containment += 1;
                }

                let max_dist = uniform(&mut rng, 0.0, 2.0);
                if (hp.distance - max_dist).abs() > 1e-4 {
                    let a = parry.project_point_with_max_dist(p, false, max_dist);
                    let b = bvh.project_point_with_max_dist(p, false, max_dist);
                    assert_eq!(a.is_some(), b.is_some(), "{} max_dist={max_dist}", f.name);
                    if let (Some(a), Some(b)) = (a, b) {
                        assert!((a.distance - b.distance).abs() < TOL);
                    }
                    max_dist_checks += 1;
                }
            }
            for bad in [-1.0, f64::NAN, f64::INFINITY] {
                let p = Vec3::new(0.3, 0.2, 0.1);
                assert!(parry.project_point_with_max_dist(p, false, bad).is_none());
                assert!(bvh.project_point_with_max_dist(p, false, bad).is_none());
            }
        }
    }
    eprintln!(
        "projection parity: compared={compared} containment={containment} max_dist={max_dist_checks} f32_ties={ties} interior={interior}"
    );
    assert!(compared >= 500, "compared {compared}");
    // Exact ties are rare; the closest point itself must agree for >= 98% of queries.
    assert!(ties * 50 <= compared, "ties {ties} of {compared}");
    assert!(containment >= 500, "containment {containment}");
    assert!(interior >= 100, "interior points exercised: {interior}");
    assert!(max_dist_checks >= 500, "max_dist {max_dist_checks}");
}

#[test]
fn surface_points_are_on_surface_for_both_backends() {
    // Vertices are exactly on the surface: both report distance 0 and "inside" (on surface).
    let f = fixture("icosphere2", r#gen::icosphere(2).unwrap());
    let (parry, bvh) = backends(&f, false);
    for &v in f.vertices.iter().take(40) {
        assert!(parry.contains_point(v));
        assert!(bvh.contains_point(v));
        assert!(bvh.project_point(v, false).distance < 1e-12);
    }
}

#[test]
fn raycast_parity_across_all_culling_modes() {
    let mut rng = SeededRng::new(0x05ee_d405);
    let mut rays = 0_usize;
    let mut hits = 0_usize;
    let mut culled_hits = [0_usize; 3];
    for f in fixtures() {
        let custom = BruteForceWindingBackend {
            vertices: f.vertices.clone(),
            triangles: f.triangles.clone(),
        };
        let (parry, bvh) = backends(&f, true);
        for i in 0..80 {
            let origin = random_point(&mut rng, 3.0);
            // Half the rays aim into the mesh, half go in random directions.
            let dir = if i % 2 == 0 {
                random_point(&mut rng, 0.7) - origin
            } else {
                random_point(&mut rng, 1.0)
            };
            let max_toi = if i % 5 == 0 { 2.0 } else { f64::INFINITY };
            for (k, culling) in CULLINGS.into_iter().enumerate() {
                let a = parry.cast_ray(origin, dir, max_toi, false, culling);
                let b = bvh.cast_ray(origin, dir, max_toi, false, culling);
                let c = custom.cast_ray(origin, dir, max_toi, false, culling);
                rays += 1;
                assert_eq!(
                    a.is_some(),
                    b.is_some(),
                    "{} {culling:?} origin={origin:?} dir={dir:?}: parry {a:?} bvh {b:?}",
                    f.name
                );
                assert_eq!(b.is_some(), c.is_some(), "{} {culling:?}", f.name);
                if let (Some(a), Some(b), Some(c)) = (a, b, c) {
                    hits += 1;
                    culled_hits[k] += 1;
                    let scale = dir.length().max(1.0);
                    assert!(
                        (a.time_of_impact - b.time_of_impact).abs() * scale < TOL,
                        "{} {culling:?}: toi {} vs {}",
                        f.name,
                        a.time_of_impact,
                        b.time_of_impact
                    );
                    assert!(close(a.point, b.point, TOL));
                    assert!((b.time_of_impact - c.time_of_impact).abs() < 1e-9);
                    if a.triangle_id == b.triangle_id {
                        assert!(close(a.normal, b.normal, TOL), "{a:?} vs {b:?}");
                    }
                    // Normal faces the ray origin's side.
                    assert!(b.normal.dot(origin - b.point) >= -TOL);
                }
            }
        }
    }
    eprintln!("raycast parity: rays={rays} hits={hits} per_mode={culled_hits:?}");
    assert!(rays >= 500, "rays {rays}");
    assert!(hits >= 250, "hits {hits}");
    assert!(
        culled_hits.iter().all(|&h| h > 50),
        "per-mode hits {culled_hits:?}"
    );
}

#[test]
fn raycast_culling_semantics_on_a_box() {
    let f = fixture("box48", r#gen::closed_box_with_triangles(48).unwrap());
    let (parry, bvh) = backends(&f, true);
    for backend in [parry.as_ref(), bvh.as_ref()] {
        let outside = Vec3::new(5.0, 0.15, -0.2);
        let inward = Vec3::new(-1.0, 0.0, 0.0);
        let front = backend
            .cast_ray(outside, inward, 20.0, false, RayCulling::IgnoreBackfaces)
            .unwrap();
        assert!((front.time_of_impact - 4.0).abs() < TOL);
        assert!(front.normal.x > 0.9);
        let back = backend
            .cast_ray(outside, inward, 20.0, false, RayCulling::IgnoreFrontfaces)
            .unwrap();
        assert!((back.time_of_impact - 6.0).abs() < TOL, "{back:?}");
        let exit = backend
            .cast_ray(
                Vec3::default(),
                Vec3::new(1.0, 0.0, 0.0),
                10.0,
                false,
                RayCulling::IgnoreFrontfaces,
            )
            .unwrap();
        assert!((exit.time_of_impact - 1.0).abs() < TOL);
        assert!(
            backend
                .cast_ray(
                    Vec3::default(),
                    Vec3::new(1.0, 0.0, 0.0),
                    10.0,
                    false,
                    RayCulling::IgnoreBackfaces
                )
                .is_none()
        );
        // max_toi is a strict bound; degenerate inputs fail closed.
        assert!(
            backend
                .cast_ray(outside, inward, 3.9, false, RayCulling::TwoSided)
                .is_none()
        );
        assert!(
            backend
                .cast_ray(outside, inward, -1.0, false, RayCulling::TwoSided)
                .is_none()
        );
        assert!(
            backend
                .cast_ray(outside, Vec3::default(), 9.0, false, RayCulling::TwoSided)
                .is_none()
        );
        let nan = Vec3::new(f64::NAN, 0.0, 0.0);
        assert!(
            backend
                .cast_ray(nan, inward, 9.0, false, RayCulling::TwoSided)
                .is_none()
        );
        assert!(
            backend
                .cast_ray(outside, nan, 9.0, false, RayCulling::TwoSided)
                .is_none()
        );
    }
}

#[test]
fn query_aabb_triangle_sets_are_identical() {
    let mut rng = SeededRng::new(0xaabb);
    let mut queries = 0_usize;
    let mut non_empty = 0_usize;
    for f in fixtures() {
        let custom = BruteForceWindingBackend {
            vertices: f.vertices.clone(),
            triangles: f.triangles.clone(),
        };
        let (parry, bvh) = backends(&f, false);
        for _ in 0..80 {
            let c = random_point(&mut rng, 1.6);
            let h = Vec3::new(
                uniform(&mut rng, 0.0, 0.6),
                uniform(&mut rng, 0.0, 0.6),
                uniform(&mut rng, 0.0, 0.6),
            );
            let (min, max) = (c - h, c + h);
            let a = parry.query_aabb(min, max);
            let b = bvh.query_aabb(min, max);
            assert_eq!(a, b, "{} [{min:?}, {max:?}]", f.name);
            assert_eq!(b, custom.query_aabb(min, max));
            assert!(b.windows(2).all(|w| w[0] < w[1]), "sorted and deduplicated");
            queries += 1;
            non_empty += usize::from(!b.is_empty());
        }
        let everything = bvh.query_aabb(Vec3::new(-9.0, -9.0, -9.0), Vec3::new(9.0, 9.0, 9.0));
        assert_eq!(everything.len(), bvh.triangle_count());
    }
    eprintln!("query_aabb parity: queries={queries} non_empty={non_empty}");
    assert!(queries >= 500, "queries {queries}");
    assert!(non_empty >= 150, "non-empty {non_empty}");
}

/// `(name, vertices, triangles, expected error)`.
type Case<V, I> = (&'static str, Vec<V>, Vec<[I; 3]>, SpatialQueryError);

#[test]
fn identical_fail_closed_validation() {
    let tri = [[0_usize, 1, 2]];
    let good = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
    ];
    let with = |i: usize, v: Vec3| {
        let mut vs = good.clone();
        vs[i] = v;
        vs
    };
    let cases: Vec<Case<Vec3, usize>> = vec![
        ("empty", good.clone(), vec![], SpatialQueryError::EmptyMesh),
        (
            "empty-no-verts",
            vec![],
            vec![],
            SpatialQueryError::EmptyMesh,
        ),
        (
            "nan",
            with(1, Vec3::new(f64::NAN, 0.0, 0.0)),
            tri.to_vec(),
            SpatialQueryError::NonFiniteCoordinate,
        ),
        (
            "inf",
            with(2, Vec3::new(0.0, f64::INFINITY, 0.0)),
            tri.to_vec(),
            SpatialQueryError::NonFiniteCoordinate,
        ),
        (
            "-inf",
            with(0, Vec3::new(0.0, 0.0, f64::NEG_INFINITY)),
            tri.to_vec(),
            SpatialQueryError::NonFiniteCoordinate,
        ),
        (
            "oob",
            good.clone(),
            vec![[0, 1, 3]],
            SpatialQueryError::InvalidIndex,
        ),
        (
            "nan+oob",
            with(0, Vec3::new(f64::NAN, 0.0, 0.0)),
            vec![[0, 1, 7]],
            SpatialQueryError::NonFiniteCoordinate,
        ),
    ];
    for (name, verts, tris, expected) in cases {
        for oriented in [false, true] {
            let parry = SpatialMeshQuery::from_triangles_f64(&verts, &tris, oriented).err();
            let bvh =
                FoundationBvhSpatialBackend::from_triangles_f64(&verts, &tris, oriented).err();
            assert_eq!(parry, Some(expected), "{name} parry");
            assert_eq!(bvh, Some(expected), "{name} bvh");
            for kind in [SpatialBackendKind::Parry, SpatialBackendKind::FoundationBvh] {
                assert_eq!(
                    kind.build_from_triangles_f64(&verts, &tris, oriented).err(),
                    Some(expected),
                    "{name} {kind:?}"
                );
            }
        }
    }

    let good32 = [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let cases32: Vec<Case<[f32; 3], u32>> = vec![
        (
            "empty",
            good32.to_vec(),
            vec![],
            SpatialQueryError::EmptyMesh,
        ),
        (
            "nan",
            vec![good32[0], [f32::NAN, 0.0, 0.0], good32[2]],
            vec![[0, 1, 2]],
            SpatialQueryError::NonFiniteCoordinate,
        ),
        (
            "inf",
            vec![good32[0], good32[1], [0.0, f32::INFINITY, 0.0]],
            vec![[0, 1, 2]],
            SpatialQueryError::NonFiniteCoordinate,
        ),
        (
            "oob",
            good32.to_vec(),
            vec![[0, 1, 3]],
            SpatialQueryError::InvalidIndex,
        ),
    ];
    for (name, verts, tris, expected) in cases32 {
        for kind in [SpatialBackendKind::Parry, SpatialBackendKind::FoundationBvh] {
            assert_eq!(
                kind.build_from_triangles_f32(&verts, &tris, true).err(),
                Some(expected),
                "{name} {kind:?}"
            );
        }
    }

    // Half-edge mesh entry point: same success and same triangle count.
    let fixture = r#gen::closed_box_with_triangles(48).unwrap();
    let mesh = Mesh::from_triangles(
        fixture
            .vertices
            .iter()
            .map(|&[x, y, z]| Vec3::new(x, y, z))
            .collect(),
        &fixture.triangles,
    )
    .unwrap();
    for kind in [SpatialBackendKind::Parry, SpatialBackendKind::FoundationBvh] {
        let b = kind.build_from_mesh(&mesh, true).unwrap();
        assert_eq!(b.triangle_count(), 48);
        assert!(b.contains_point(Vec3::new(0.2, 0.1, -0.3)));
    }
    let oriented = FoundationBvhSpatialBackend::from_mesh_oriented(&mesh).unwrap();
    assert!(oriented.is_oriented());
    assert!(
        !FoundationBvhSpatialBackend::from_mesh(&mesh)
            .unwrap()
            .is_oriented()
    );
}

// ---------------------------------------------------------------------------
// GAP4-05b hostile inputs.
// ---------------------------------------------------------------------------

/// Runs `f` on a worker thread and fails (instead of hanging the suite) if it does not
/// finish within `secs`.
fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(std::time::Duration::from_secs(secs))
        .expect("query did not terminate")
}

#[test]
fn far_origin_ray_terminates_when_step_rounds_away() {
    // Unit icosphere(6): 81,920 triangles, BVH cell ~0.16. At x = 4e15 one ulp is 0.5,
    // so `s + cell` rounds back to `s`: the march must still make progress.
    let f = fixture("icosphere6", r#gen::icosphere(6).unwrap());
    let bvh =
        FoundationBvhSpatialBackend::from_triangles_f64(&f.vertices, &f.triangles, false).unwrap();
    let (miss, hit) = within(60, move || {
        let dir = Vec3::new(-1.0, 0.0, 0.0);
        let miss = bvh.cast_ray(
            Vec3::new(4e15, 0.99, 0.99),
            dir,
            f64::INFINITY,
            false,
            RayCulling::TwoSided,
        );
        let hit = bvh.cast_ray(
            Vec3::new(4e15, 0.0, 0.0),
            dir,
            f64::INFINITY,
            false,
            RayCulling::IgnoreBackfaces,
        );
        (miss, hit)
    });
    // (0.99, 0.99) is inside the bounds but sqrt(2) * 0.99 > 1 off the sphere's axis.
    assert!(miss.is_none(), "{miss:?}");
    let hit = hit.expect("axis ray hits the sphere");
    // The sphere surface on +X is at x = 1 (up to tessellation); at this origin one ulp
    // of the time of impact is 0.5.
    assert!((hit.time_of_impact - (4e15 - 1.0)).abs() <= 1.0, "{hit:?}");
}

#[test]
fn non_finite_query_points_are_never_inside_or_projected() {
    let mut bad = Vec::new();
    for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        bad.extend([
            Vec3::new(v, 0.0, 0.0),
            Vec3::new(0.0, v, 0.0),
            Vec3::new(0.0, 0.0, v),
        ]);
    }
    for f in fixtures() {
        for oriented in [true, false] {
            let (parry, bvh) = backends(&f, oriented);
            for &p in &bad {
                let ctx = format!("{} oriented={oriented} p={p:?}", f.name);
                assert!(!bvh.contains_point(p), "{ctx}");
                assert_eq!(parry.contains_point(p), bvh.contains_point(p), "{ctx}");
                let hit = bvh.project_point(p, false);
                assert!(hit.distance.is_nan(), "{ctx}: {hit:?}");
                assert!(!hit.is_inside, "{ctx}");
                assert_eq!(
                    [hit.point.x, hit.point.y, hit.point.z].map(f64::to_bits),
                    [p.x, p.y, p.z].map(f64::to_bits),
                    "{ctx}"
                );
                assert!(bvh.distance_to_point(p, false).is_nan(), "{ctx}");
                assert!(bvh.distance_to_point(p, true).is_nan(), "{ctx}");
                for max_dist in [0.5, 1e300] {
                    assert!(
                        bvh.project_point_with_max_dist(p, false, max_dist)
                            .is_none(),
                        "{ctx}"
                    );
                }
            }
        }
    }
}

#[test]
fn sliver_triangle_projects_on_its_longest_edge() {
    // |(b - a) x (c - a)|^2 = 1e-26: below foundation's face-projection threshold.
    let vertices = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.5, 1e-13, 0.0),
    ];
    let triangles = vec![[0, 1, 2]];
    let oracle = BruteForceWindingBackend {
        vertices: vertices.clone(),
        triangles: triangles.clone(),
    };
    let bvh =
        FoundationBvhSpatialBackend::from_triangles_f64(&vertices, &triangles, false).unwrap();
    for p in [
        // Projects inside the sliver's face strip, where foundation collapses to vertex `a`.
        Vec3::new(0.5, 5e-14, 1.0),
        Vec3::new(0.3, 2e-14, -0.4),
        Vec3::new(0.5, 0.0, 1.0),
        Vec3::new(0.25, -0.3, 0.2),
        Vec3::new(0.9, 0.4, -0.1),
        Vec3::new(-0.5, 0.0, 0.0),
        Vec3::new(1.5, 0.2, 0.0),
    ] {
        let hit = bvh.project_point(p, false);
        let exact = oracle.distance_to_triangle(p, 0);
        assert!(
            (hit.distance - exact).abs() < 1e-9,
            "p={p:?}: {hit:?} vs {exact}"
        );
    }
}

#[test]
fn tiny_well_shaped_triangle_projects_on_its_face() {
    // |(b - a) x (c - a)|^2 = 1e-28 is under foundation's absolute face threshold, but the
    // triangle is a perfectly good right triangle: no jump to vertex `a`.
    for offset in [Vec3::default(), Vec3::new(0.25, -0.5, 0.125)] {
        let vertices = vec![
            offset,
            offset + Vec3::new(1e-7, 0.0, 0.0),
            offset + Vec3::new(0.0, 1e-7, 0.0),
        ];
        let triangles = vec![[0, 1, 2]];
        let oracle = BruteForceWindingBackend {
            vertices: vertices.clone(),
            triangles: triangles.clone(),
        };
        let bvh =
            FoundationBvhSpatialBackend::from_triangles_f64(&vertices, &triangles, false).unwrap();
        for p in [
            Vec3::new(3e-8, 3e-8, 1e-8),
            Vec3::new(1e-8, 2e-8, -4e-8),
            Vec3::new(2e-7, 2e-7, 0.0),
            Vec3::new(-1e-7, 5e-8, 3e-8),
        ] {
            let p = offset + p;
            let hit = bvh.project_point(p, false);
            let exact = oracle.distance_to_triangle(p, 0);
            assert!(
                (hit.distance - exact).abs() <= 1e-6 * exact,
                "offset={offset:?} p={p:?}: {hit:?} vs {exact}"
            );
        }
    }
}

#[test]
fn deep_bvh_queries_match_brute_force() {
    // Centroids at x = 2^k: every midpoint split peels off only the farthest triangle,
    // so the foundation tree is ~96 levels deep, past `DBvh`'s 64-entry ray stack.
    const N: i32 = 100;
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    for k in 0..N {
        let x = 2.0_f64.powi(k);
        let base = vertices.len();
        vertices.extend([
            Vec3::new(x, 0.0, 0.0),
            Vec3::new(x, 1.0, 0.0),
            Vec3::new(x, 0.0, 1.0),
        ]);
        triangles.push([base, base + 1, base + 2]);
    }
    let oracle = BruteForceWindingBackend {
        vertices: vertices.clone(),
        triangles: triangles.clone(),
    };
    let bvh =
        FoundationBvhSpatialBackend::from_triangles_f64(&vertices, &triangles, false).unwrap();
    for k in 0..N {
        let x = 2.0_f64.powi(k);
        let p = Vec3::new(x, 0.6, 0.6);
        let hit = bvh.project_point(p, false);
        assert_eq!(hit.triangle_id, k as u32, "k={k}");
        assert!((hit.distance - 0.2 / 2.0_f64.sqrt()).abs() < 1e-12, "k={k}");
        assert!(!bvh.contains_point(p));
        assert_eq!(
            bvh.query_aabb(p - Vec3::new(0.5, 1.0, 1.0), p),
            vec![k as u32]
        );
    }
    let probes = [
        (Vec3::new(-1.0, 0.2, 0.2), Vec3::new(1.0, 0.0, 0.0)),
        (
            Vec3::new(2.0_f64.powi(N - 1) + 1.0, 0.2, 0.2),
            Vec3::new(-1.0, 0.0, 0.0),
        ),
        (Vec3::new(3.0, 0.2, 0.2), Vec3::new(1.0, 0.0, 0.0)),
        (Vec3::new(3.0, 0.2, 0.2), Vec3::new(-1.0, 0.0, 0.0)),
    ];
    for (origin, dir) in probes {
        for culling in CULLINGS {
            let b = bvh.cast_ray(origin, dir, f64::INFINITY, false, culling);
            let c = oracle.cast_ray(origin, dir, f64::INFINITY, false, culling);
            assert_eq!(
                b.map(|h| h.triangle_id),
                c.map(|h| h.triangle_id),
                "{origin:?} {dir:?} {culling:?}"
            );
            if let (Some(b), Some(c)) = (b, c) {
                let scale = c.time_of_impact.abs().max(1.0);
                assert!((b.time_of_impact - c.time_of_impact).abs() <= 1e-12 * scale);
            }
        }
    }
}
