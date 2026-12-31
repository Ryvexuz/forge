use mesh_kernel::r#gen;
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::predicates::{incircle, insphere, orient3d};
use mesh_kernel::spatial::{RayCulling, SpatialMeshQuery};
use mesh_kernel::vec3::Vec3;
use std::time::Instant;

fn convert(fixture: r#gen::Mesh) -> Mesh {
    Mesh::from_triangles(
        fixture
            .vertices
            .into_iter()
            .map(|[x, y, z]| Vec3::new(x, y, z))
            .collect(),
        &fixture.triangles,
    )
    .unwrap()
}

fn naive_ray_triangle(origin: Vec3, dir: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<f64> {
    let e1 = b - a;
    let e2 = c - a;
    let pvec = dir.cross(e2);
    let det = e1.dot(pvec);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    let tvec = origin - a;
    let u = tvec.dot(pvec) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let qvec = tvec.cross(e1);
    let v = dir.dot(qvec) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(qvec) * inv_det;
    if t >= 0.0 { Some(t) } else { None }
}

fn naive_raycast(verts: &[Vec3], tris: &[[usize; 3]], origin: Vec3, dir: Vec3) -> Option<f64> {
    let mut best = f64::INFINITY;
    for &[ia, ib, ic] in tris {
        if let Some(t) = naive_ray_triangle(origin, dir, verts[ia], verts[ib], verts[ic])
            && t < best
        {
            best = t;
        }
    }
    if best.is_finite() { Some(best) } else { None }
}

fn bench_mesh(target_tris: usize, n_queries: usize, n_naive: usize) {
    let mesh = convert(r#gen::closed_box_with_triangles(target_tris).unwrap());
    let (verts, tris) = mesh.to_triangles();
    let actual_tris = tris.len();

    let t_build = Instant::now();
    let query = SpatialMeshQuery::from_mesh(&mesh).unwrap();
    let build_ms = t_build.elapsed().as_secs_f64() * 1000.0;

    let mut rays = Vec::with_capacity(n_queries);
    let mut pts = Vec::with_capacity(n_queries);
    let mut state = 0x1234_5678_9ABC_DEF0_u64;
    let mut next_f = || -> f64 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((state >> 40) as f64) / ((1u64 << 24) as f64)
    };
    for _ in 0..n_queries {
        let ox = (next_f() - 0.5) * 2.0;
        let oy = (next_f() - 0.5) * 2.0;
        rays.push((Vec3::new(ox, oy, 5.0), Vec3::new(0.0, 0.0, -1.0)));
        pts.push(Vec3::new(
            (next_f() - 0.5) * 4.0,
            (next_f() - 0.5) * 4.0,
            (next_f() - 0.5) * 4.0,
        ));
    }

    let t_naive = Instant::now();
    let mut naive_hits = 0usize;
    for &(o, d) in &rays[..n_naive] {
        if naive_raycast(&verts, &tris, o, d).is_some() {
            naive_hits += 1;
        }
    }
    let naive_s = t_naive.elapsed().as_secs_f64();
    let naive_mqueries_s = (n_naive as f64 / naive_s) / 1e6;

    let t_bvh_ray = Instant::now();
    let mut bvh_hits = 0usize;
    for &(o, d) in &rays {
        if query
            .cast_ray(o, d, 20.0, false, RayCulling::TwoSided)
            .is_some()
        {
            bvh_hits += 1;
        }
    }
    let bvh_ray_s = t_bvh_ray.elapsed().as_secs_f64();
    let bvh_ray_mqueries_s = (n_queries as f64 / bvh_ray_s) / 1e6;

    let t_bvh_pt = Instant::now();
    let mut dist_sum = 0.0_f64;
    for &p in &pts {
        dist_sum += query.project_point(p, false).distance;
    }
    let bvh_pt_s = t_bvh_pt.elapsed().as_secs_f64();
    let bvh_pt_mqueries_s = (n_queries as f64 / bvh_pt_s) / 1e6;

    println!(
        "tris={} bvh_build_ms={:.2} naive_ray={:.5} Mq/s ({} hits) tree_ray={:.3} Mq/s ({} hits, {:.1}x) tree_proj={:.3} Mq/s (dsum={:.1})",
        actual_tris,
        build_ms,
        naive_mqueries_s,
        naive_hits,
        bvh_ray_mqueries_s,
        bvh_hits,
        bvh_ray_mqueries_s / naive_mqueries_s.max(1e-9),
        bvh_pt_mqueries_s,
        dist_sum,
    );
}

fn main() {
    bench_mesh(10_000, 100_000, 2_000);
    bench_mesh(100_000, 100_000, 200);

    let t_pred = Instant::now();
    let mut acc = 0_i64;
    for i in 0..500_000_u32 {
        let eps = 1e-12 * ((i & 3) as f64 - 1.5);
        acc += i64::from(
            orient3d(
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.25, 0.25, eps],
            )
            .unwrap(),
        );
        acc += i64::from(incircle([1.0, 0.0], [0.0, 1.0], [-1.0, 0.0], [0.0, -1.0 + eps]).unwrap());
        acc += i64::from(
            insphere(
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [-1.0, 0.0, 0.0],
                [0.0, -1.0 + eps, 0.0],
            )
            .unwrap(),
        );
    }
    let pred_s = t_pred.elapsed().as_secs_f64();
    println!(
        "robust_predicates: 1.5M adaptive queries in {:.2}ms ({:.2} Mpreds/s, acc={})",
        pred_s * 1000.0,
        1.5 / pred_s,
        acc
    );
}
