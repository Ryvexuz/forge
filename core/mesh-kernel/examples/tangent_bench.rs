use mesh_kernel::tangent::compute_corner_tangents;
use mesh_kernel::vec3::Vec3;
use std::time::Instant;

type GridMesh = (Vec<Vec3>, Vec<Vec3>, Vec<[f64; 2]>, Vec<[usize; 3]>);

fn make_grid(nx: usize, nz: usize) -> GridMesh {
    let vx = nx + 1;
    let vz = nz + 1;
    let mut pos = Vec::with_capacity(vx * vz);
    let mut norm = Vec::with_capacity(vx * vz);
    let mut uvs = Vec::with_capacity(vx * vz);
    for iz in 0..vz {
        let v = iz as f64 / nz as f64;
        let z = v * 20.0 - 10.0;
        for ix in 0..vx {
            let u = ix as f64 / nx as f64;
            let x = u * 20.0 - 10.0;
            let y = (x * 0.4).sin() * (z * 0.4).cos();
            let dx = 0.4 * (x * 0.4).cos() * (z * 0.4).cos();
            let dz = -0.4 * (x * 0.4).sin() * (z * 0.4).sin();
            pos.push(Vec3::new(x, y, z));
            norm.push(Vec3::new(-dx, 1.0, -dz).normalized());
            uvs.push([u * 4.0, v * 4.0]);
        }
    }
    let mut tris = Vec::with_capacity(nx * nz * 2);
    for iz in 0..nz {
        for ix in 0..nx {
            let i00 = iz * vx + ix;
            let i10 = i00 + 1;
            let i01 = (iz + 1) * vx + ix;
            let i11 = i01 + 1;
            tris.push([i00, i01, i10]);
            tris.push([i10, i01, i11]);
        }
    }
    (pos, norm, uvs, tris)
}

fn main() {
    let (pos, norm, uvs, tris) = make_grid(224, 224); // 100,352 tris, 301,056 corners
    let t0 = Instant::now();
    let res = compute_corner_tangents(&pos, &norm, &uvs, &tris).expect("tangents");
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let mut sum = 0.0_f64;
    for t in &res {
        sum += t[0] + t[1] + t[2] + t[3];
    }
    println!(
        "tangent_bench tris={} corners={} ms={ms:.2} sum={sum:.6}",
        tris.len(),
        res.len()
    );
}
