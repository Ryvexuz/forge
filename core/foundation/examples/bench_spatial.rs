use foundation::aabb::Aabb3;
use foundation::bench::{measure, speedup_ratio};
use foundation::rng::Rng;
use foundation::spatial_hash::SpatialHash;
use foundation::vec::Vec3;

fn main() {
    let mut rng = Rng::from_seed(0x00BE_EF01);
    let mut grid = SpatialHash::new(2.0);
    let mut boxes = Vec::with_capacity(10_000);
    for i in 0..10_000 {
        let p = Vec3::new(rng.range_f32(-100.0, 100.0), rng.range_f32(-100.0, 100.0), rng.range_f32(-100.0, 100.0));
        let b = Aabb3::new(p - Vec3::splat(0.4), p + Vec3::splat(0.4));
        grid.insert(b, i);
        boxes.push(b);
    }

    let queries: Vec<Aabb3> = (0..500)
        .map(|_| {
            let p = Vec3::new(rng.range_f32(-100.0, 100.0), rng.range_f32(-100.0, 100.0), rng.range_f32(-100.0, 100.0));
            Aabb3::new(p - Vec3::splat(1.0), p + Vec3::splat(1.0))
        })
        .collect();

    let mut out = Vec::new();
    let naive = measure(1, || {
        let mut hits = 0usize;
        for &q in &queries {
            for b in &boxes {
                if b.intersects(q) {
                    hits += 1;
                }
            }
        }
        hits
    });
    let accel = measure(1, || {
        let mut hits = 0usize;
        for &q in &queries {
            grid.query_aabb(q, &mut out);
            hits += out.len();
        }
        hits
    });
    println!(
        "spatial_hash: naive={:.3}ms accel={:.3}ms speedup={:.2}x",
        naive.as_secs_f64() * 1e3,
        accel.as_secs_f64() * 1e3,
        speedup_ratio(naive, accel)
    );
}
