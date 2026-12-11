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

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let b = i * 4;
            *word = u32::from_be_bytes([chunk[b], chunk[b + 1], chunk[b + 2], chunk[b + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(temp1);
            d = c; c = b; b = a; a = temp1.wrapping_add(temp2);
        }
        for (acc, val) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *acc = acc.wrapping_add(val);
        }
    }
    let mut out = String::with_capacity(64);
    for w in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{w:08x}");
    }
    out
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
    (wall_ms, max_pen, ke_final, ke_drift, sha256_hex(&snap))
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
