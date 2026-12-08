use foundation::bench::{measure, speedup_ratio};
use foundation::bvh::Bvh;
use foundation::intersect::{ray_triangle, Ray, Triangle};
use foundation::rng::Rng;
use foundation::vec::Vec3;

fn main() {
    let mut rng = Rng::from_seed(0x00BE_EF03);
    let mut tris = Vec::with_capacity(10_000);
    for _ in 0..10_000 {
        let c = Vec3::new(rng.range_f32(-100.0, 100.0), rng.range_f32(-100.0, 100.0), rng.range_f32(-100.0, 100.0));
        tris.push(Triangle {
            a: c + Vec3::new(0.3, 0.0, 0.0),
            b: c + Vec3::new(0.0, 0.3, 0.0),
            c: c + Vec3::new(0.0, 0.0, 0.3),
        });
    }
    let bvh = Bvh::build(tris.clone());
    let rays: Vec<Ray> = (0..200)
        .map(|_| {
            let o = Vec3::new(rng.range_f32(-110.0, 110.0), rng.range_f32(-110.0, 110.0), rng.range_f32(-110.0, 110.0));
            let d = Vec3::new(rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0), rng.range_f32(-1.0, 1.0)).normalize();
            Ray::new(o, d)
        })
        .collect();

    let naive = measure(1, || {
        let mut hits = 0usize;
        for &r in &rays {
            for t in &tris {
                if ray_triangle(r, *t).is_some() {
                    hits += 1;
                }
            }
        }
        hits
    });
    let accel_closest = measure(1, || {
        let mut hits = 0usize;
        for &r in &rays {
            if bvh.closest_hit(r, 500.0).is_some() {
                hits += 1;
            }
        }
        hits
    });
    let accel_any = measure(1, || {
        let mut hits = 0usize;
        for &r in &rays {
            if bvh.any_hit(r, 500.0) {
                hits += 1;
            }
        }
        hits
    });
    println!(
        "bvh closest_hit: naive={:.3}ms accel={:.3}ms speedup={:.2}x",
        naive.as_secs_f64() * 1e3,
        accel_closest.as_secs_f64() * 1e3,
        speedup_ratio(naive, accel_closest)
    );
    println!(
        "bvh any_hit: naive={:.3}ms accel={:.3}ms speedup={:.2}x",
        naive.as_secs_f64() * 1e3,
        accel_any.as_secs_f64() * 1e3,
        speedup_ratio(naive, accel_any)
    );
}
