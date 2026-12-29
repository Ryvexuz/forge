use std::time::Instant;

use procedural_geometry::subdivision::{BoundaryRule, PolyMesh, catmull_clark, loop_subdivide};

fn unit_cube_quads() -> PolyMesh {
    let positions = vec![
        [-1.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    let faces = vec![
        vec![0, 3, 2, 1],
        vec![4, 5, 6, 7],
        vec![0, 1, 5, 4],
        vec![2, 3, 7, 6],
        vec![0, 4, 7, 3],
        vec![1, 2, 6, 5],
    ];
    PolyMesh::new(positions, faces)
}

fn unit_cube_tris() -> PolyMesh {
    let q = unit_cube_quads();
    let mut faces = Vec::with_capacity(q.faces.len() * 2);
    for f in &q.faces {
        faces.push(vec![f[0], f[1], f[2]]);
        faces.push(vec![f[0], f[2], f[3]]);
    }
    PolyMesh::new(q.positions, faces)
}

fn hash_mesh(m: &PolyMesh) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(&mut h, m.positions.len() as u64);
    mix(&mut h, m.faces.len() as u64);
    for p in &m.positions {
        mix(&mut h, p[0].to_bits());
        mix(&mut h, p[1].to_bits());
        mix(&mut h, p[2].to_bits());
    }
    for f in &m.faces {
        mix(&mut h, f.len() as u64);
        for &v in f {
            mix(&mut h, u64::from(v));
        }
    }
    h
}

fn main() {
    let qcube = unit_cube_quads();
    let t0 = Instant::now();
    let cc = catmull_clark(&qcube, 6, BoundaryRule::Smooth).expect("cc 6"); // 24,576 quads
    let cc_ms = t0.elapsed().as_secs_f64() * 1e3;

    let tcube = unit_cube_tris();
    let t0 = Instant::now();
    let lp = loop_subdivide(&tcube, 6).expect("loop 6"); // 49,152 tris
    let lp_ms = t0.elapsed().as_secs_f64() * 1e3;

    println!(
        "subdiv_bench cc6_ms={cc_ms:.2} (v={} f={} h={:016x}) loop6_ms={lp_ms:.2} (v={} f={} h={:016x})",
        cc.positions.len(),
        cc.faces.len(),
        hash_mesh(&cc),
        lp.positions.len(),
        lp.faces.len(),
        hash_mesh(&lp),
    );
}
