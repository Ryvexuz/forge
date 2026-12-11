use std::time::Instant;

use rigid_body::body::{BodyDesc, BodyId, BodyKind};
use rigid_body::replay::serialize_world_snapshot;
use rigid_body::settings::Rigid31Settings;
use rigid_body::step::World;
use rigid_body::{RigidBackend, Vec3};
use std::path::Path;

fn total_ke(world: &World, ids: &[BodyId]) -> f64 {
    let mut ke = 0.0;
    for &id in ids {
        let b = world.arena.get(id).unwrap();
        if let BodyKind::Dynamic {
            mass,
            inertia_local,
            ..
        } = b.kind
        {
            let w_local = b.orientation.inv_rotate_vec3(b.angular_velocity);
            let rot_e = 0.5
                * (inertia_local.x * w_local.x * w_local.x
                    + inertia_local.y * w_local.y * w_local.y
                    + inertia_local.z * w_local.z * w_local.z);
            ke += 0.5 * mass * b.linear_velocity.norm_sq() + rot_e;
        }
    }
    ke
}


fn bench_backend(backend: RigidBackend, steps: usize) -> (f64, f64, f64, f64, String) {
    let settings =
        Rigid31Settings::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let dt = 1.0 / 60.0;
    let mut world = World::with_backend(settings, Vec3::new(0.0, -9.81, 0.0), backend).unwrap();
    let mut plane = BodyDesc::static_plane(Vec3::Y, 0.0);
    plane.friction = 0.6;
    world.add_body(&plane).unwrap();

    let mut ids = Vec::with_capacity(1000);
    for layer in 0..10 {
        for ix in 0..10 {
            for iz in 0..10 {
                let x = (ix as f64 - 4.5) * 2.0;
                let z = (iz as f64 - 4.5) * 2.0;
                let y = 0.52 + (layer as f64) * 1.02;
                let mut desc = BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(x, y, z));
                desc.friction = 0.6;
                ids.push(world.add_body(&desc).unwrap());
            }
        }
    }

    let t0 = Instant::now();
    let mut ke_prev = 0.0;
    for step in 0..steps {
        world.step(dt).unwrap();
        if step + 30 == steps {
            ke_prev = total_ke(&world, &ids);
        }
    }
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let ke_final = total_ke(&world, &ids);
    let ke_drift = (ke_final - ke_prev).abs();

    let mut max_pen = 0.0_f64;
    for &id in &ids {
        let b = world.arena.get(id).unwrap();
        max_pen = max_pen.max(0.5 - b.position.y);
    }
    for ix in 0..10 {
        for iz in 0..10 {
            for layer in 0..9 {
                let a = world.arena.get(ids[layer * 100 + ix * 10 + iz]).unwrap();
                let b = world
                    .arena
                    .get(ids[(layer + 1) * 100 + ix * 10 + iz])
                    .unwrap();
                let pen = (a.position.y + 0.5) - (b.position.y - 0.5);
                if pen > max_pen {
                    max_pen = pen;
                }
            }
        }
    }
    let snap = serialize_world_snapshot(&world).unwrap();
    (wall_ms, max_pen, ke_final, ke_drift, foundation::sha256::sha256_hex(&snap))
}

fn main() {
    let steps = 240;
    println!("=== rigid-body --release A3/A5 Head-to-Head Benchmark (1,000 boxes, 10x10x10, {steps} steps @ 60Hz) ===");
    println!(
        "{:<12} {:>10} {:>12} {:>12} {:>12}  {}",
        "Backend", "Wall (ms)", "MaxPen (m)", "FinalKE (J)", "KE Drift", "Replay SHA-256 (run1 == run2)"
    );
    for backend in [RigidBackend::BuiltinPgs, RigidBackend::Rapier3d] {
        let (ms, pen, ke, drift, h1) = bench_backend(backend, steps);
        let (_, _, _, _, h2) = bench_backend(backend, steps);
        assert_eq!(h1, h2, "non-deterministic replay for {backend:?}");
        println!(
            "{:<12} {:>10.2} {:>12.6} {:>12.6} {:>12.6}  {}",
            format!("{backend:?}"),
            ms,
            pen,
            ke,
            drift,
            h1
        );
    }
}
