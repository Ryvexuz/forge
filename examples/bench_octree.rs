use foundation::aabb::Aabb3;
use foundation::bench::{measure, speedup_ratio};
use foundation::octree::Octree;
use foundation::rng::Rng;
use foundation::vec::Vec3;

fn main() {
    let mut rng = Rng::from_seed(0x00BE_EF02);
    let mut tree = Octree::new(Aabb3::new(Vec3::splat(-100.0), Vec3::splat(100.0)));
    let mut boxes = Vec::with_capacity(10_000);
    for i in 0..10_000 {
        let p = Vec3::new(rng.range_f32(-99.0, 99.0), rng.range_f32(-99.0, 99.0), rng.range_f32(-99.0, 99.0));
        let b = Aabb3::new(p - Vec3::splat(0.4), p + Vec3::splat(0.4));
        tree.insert(b, i);
        boxes.push(b);
    }

    let queries: Vec<Aabb3> = (0..500)
        .map(|_| {
            let p = Vec3::new(rng.range_f32(-99.0, 99.0), rng.range_f32(-99.0, 99.0), rng.range_f32(-99.0, 99.0));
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
            tree.query_aabb(q, &mut out);
            hits += out.len();
        }
        hits
    });
    println!(
        "octree: naive={:.3}ms accel={:.3}ms speedup={:.2}x",
        naive.as_secs_f64() * 1e3,
        accel.as_secs_f64() * 1e3,
        speedup_ratio(naive, accel)
    );
}
