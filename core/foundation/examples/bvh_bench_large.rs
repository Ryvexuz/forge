use foundation::aabb::{Aabb3, DAabb3};
use foundation::bvh::{Bvh, DBvh};
use foundation::intersect::{DRay, DTriangle, Ray, Triangle};
use foundation::rng::Rng;
use foundation::vec::{DVec3, Vec3};
use std::time::Instant;

fn terrain_tris(nx: usize, nz: usize) -> Vec<Triangle> {
    let vx = nx + 1;
    let vz = nz + 1;
    let mut verts = Vec::with_capacity(vx * vz);
    for iz in 0..vz {
        let z = (iz as f32 / nz as f32) * 200.0 - 100.0;
        for ix in 0..vx {
            let x = (ix as f32 / nx as f32) * 200.0 - 100.0;
            let y = (x * 0.05).sin() * (z * 0.05).cos() * 12.0 + ((x + z) * 0.13).sin() * 3.0;
            verts.push(Vec3::new(x, y, z));
        }
    }
    let mut tris = Vec::with_capacity(nx * nz * 2);
    for iz in 0..nz {
        for ix in 0..nx {
            let i00 = iz * vx + ix;
            let i10 = i00 + 1;
            let i01 = (iz + 1) * vx + ix;
            let i11 = i01 + 1;
            tris.push(Triangle { a: verts[i00], b: verts[i01], c: verts[i10] });
            tris.push(Triangle { a: verts[i10], b: verts[i01], c: verts[i11] });
        }
    }
    tris
}

fn main() {
    let tris = terrain_tris(224, 224); // 100,352 tris
    let n_tris = tris.len();
    let dtris: Vec<DTriangle> = tris
        .iter()
        .map(|t| DTriangle {
            a: DVec3::from(t.a),
            b: DVec3::from(t.b),
            c: DVec3::from(t.c),
        })
        .collect();

    let mut rng = Rng::from_seed(0xB440_1234);
    let n_rays = 50_000usize;
    let rays: Vec<Ray> = (0..n_rays)
        .map(|_| {
            let o = Vec3::new(
                rng.range_f32(-110.0, 110.0),
                rng.range_f32(25.0, 80.0),
                rng.range_f32(-110.0, 110.0),
            );
            let target = Vec3::new(
                rng.range_f32(-100.0, 100.0),
                rng.range_f32(-15.0, 15.0),
                rng.range_f32(-100.0, 100.0),
            );
            Ray::new(o, (target - o).normalize())
        })
        .collect();
    let drays: Vec<DRay> = rays
        .iter()
        .map(|r| DRay::new(DVec3::from(r.origin), DVec3::from(r.dir)))
        .collect();

    let n_boxes = 20_000usize;
    let boxes: Vec<Aabb3> = (0..n_boxes)
        .map(|_| {
            let c = Vec3::new(
                rng.range_f32(-100.0, 100.0),
                rng.range_f32(-12.0, 12.0),
                rng.range_f32(-100.0, 100.0),
            );
            Aabb3::from_center_half_extents(c, Vec3::splat(2.5))
        })
        .collect();
    let dboxes: Vec<DAabb3> = boxes
        .iter()
        .map(|b| DAabb3::new(DVec3::from(b.min), DVec3::from(b.max)))
        .collect();

    let t0 = Instant::now();
    let bvh = Bvh::build(tris);
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let mut hits = 0usize;
    let mut idx_sum = 0u64;
    let mut t_sum = 0.0_f64;
    for &r in &rays {
        if let Some(h) = bvh.closest_hit(r, 500.0) {
            hits += 1;
            idx_sum = idx_sum.wrapping_add(h.tri_index as u64);
            t_sum += f64::from(h.t);
        }
    }
    let closest_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let mut any_hits = 0usize;
    for &r in &rays {
        if bvh.any_hit(r, 500.0) {
            any_hits += 1;
        }
    }
    let any_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let mut out = Vec::new();
    let mut aabb_total = 0usize;
    for &b in &boxes {
        bvh.query_aabb(b, &mut out);
        aabb_total += out.len();
    }
    let aabb_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let dbvh = DBvh::build(dtris);
    let dbuild_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let mut dhits = 0usize;
    let mut didx_sum = 0u64;
    for &r in &drays[..20_000] {
        if let Some(h) = dbvh.closest_hit(r, 500.0) {
            dhits += 1;
            didx_sum = didx_sum.wrapping_add(h.tri_index as u64);
        }
    }
    let dclosest_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let mut daabb_total = 0usize;
    for &b in &dboxes {
        dbvh.query_aabb(b, &mut out);
        daabb_total += out.len();
    }
    let daabb_ms = t0.elapsed().as_secs_f64() * 1e3;

    println!(
        "bvh_f32 tris={n_tris} build_ms={build_ms:.2} closest_50k_ms={closest_ms:.2} any_50k_ms={any_ms:.2} aabb_20k_ms={aabb_ms:.2} hits={hits}/{any_hits} idx_sum={idx_sum} t_sum={t_sum:.2} aabb_total={aabb_total}"
    );
    println!(
        "bvh_f64 tris={n_tris} build_ms={dbuild_ms:.2} closest_20k_ms={dclosest_ms:.2} aabb_20k_ms={daabb_ms:.2} hits={dhits} idx_sum={didx_sum} aabb_total={daabb_total}"
    );
}
