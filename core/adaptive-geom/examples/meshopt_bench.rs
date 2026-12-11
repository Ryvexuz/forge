use adaptive_geom::optimize::{
    analyze_acmr, build_meshlets, optimize_mesh_vertex_cache, simplify_qem,
};
use adaptive_geom::{ClusterDag, SourceMesh, clusterize_mesh};
use std::time::Instant;

fn point_to_tri_dist_sq(p: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    let sub = |u: [f32; 3], v: [f32; 3]| [u[0] - v[0], u[1] - v[1], u[2] - v[2]];
    let dot = |u: [f32; 3], v: [f32; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return dot(ap, ap);
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return dot(bp, bp);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        let q = [a[0] + ab[0] * v, a[1] + ab[1] * v, a[2] + ab[2] * v];
        let d = sub(p, q);
        return dot(d, d);
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return dot(cp, cp);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        let q = [a[0] + ac[0] * w, a[1] + ac[1] * w, a[2] + ac[2] * w];
        let d = sub(p, q);
        return dot(d, d);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let bc = sub(c, b);
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        let q = [b[0] + bc[0] * w, b[1] + bc[1] * w, b[2] + bc[2] * w];
        let d = sub(p, q);
        return dot(d, d);
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    let q = [
        a[0] + ab[0] * v + ac[0] * w,
        a[1] + ab[1] * v + ac[1] * w,
        a[2] + ab[2] * v + ac[2] * w,
    ];
    let d = sub(p, q);
    dot(d, d)
}

fn measure_simplify_errors(mesh: &SourceMesh, simp_indices: &[[u32; 3]]) -> (f32, f32) {
    let mut max_hausdorff_sq = 0.0_f32;
    for &p in &mesh.positions {
        let mut best_sq = f32::INFINITY;
        for &[ia, ib, ic] in simp_indices {
            let d2 = point_to_tri_dist_sq(
                p,
                mesh.positions[ia as usize],
                mesh.positions[ib as usize],
                mesh.positions[ic as usize],
            );
            if d2 < best_sq {
                best_sq = d2;
            }
        }
        if best_sq > max_hausdorff_sq {
            max_hausdorff_sq = best_sq;
        }
    }

    let mut simp_normals = vec![[0.0_f32; 3]; mesh.positions.len()];
    for &[ia, ib, ic] in simp_indices {
        let pa = mesh.positions[ia as usize];
        let pb = mesh.positions[ib as usize];
        let pc = mesh.positions[ic as usize];
        let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
        let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
        let n = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for &vi in &[ia as usize, ib as usize, ic as usize] {
            simp_normals[vi][0] += n[0];
            simp_normals[vi][1] += n[1];
            simp_normals[vi][2] += n[2];
        }
    }

    let mut sum_ang_deg = 0.0_f32;
    let mut count = 0usize;
    for (vi, &sn) in simp_normals.iter().enumerate() {
        let l2 = sn[0] * sn[0] + sn[1] * sn[1] + sn[2] * sn[2];
        if l2 > 1e-12 {
            let inv = 1.0 / l2.sqrt();
            let u = [sn[0] * inv, sn[1] * inv, sn[2] * inv];
            let orig = mesh.normals[vi];
            let dot = (u[0] * orig[0] + u[1] * orig[1] + u[2] * orig[2]).clamp(-1.0, 1.0);
            sum_ang_deg += dot.acos().to_degrees();
            count += 1;
        }
    }
    (max_hausdorff_sq.sqrt(), sum_ang_deg / count.max(1) as f32)
}

fn bench_meshopt_mesh(name: &str, mesh: &SourceMesh) {
    let mut scrambled = mesh.indices.clone();
    let n = scrambled.len();
    for i in 0..n {
        let j = (i * 7919 + 104_729) % n;
        scrambled.swap(i, j);
    }
    let before_scrambled = analyze_acmr(&scrambled, mesh.positions.len());
    let before_native = analyze_acmr(&mesh.indices, mesh.positions.len());

    let t_vcache = Instant::now();
    let opt = optimize_mesh_vertex_cache(&scrambled, mesh.positions.len());
    let vcache_ms = t_vcache.elapsed().as_secs_f64() * 1000.0;
    let after = analyze_acmr(&opt, mesh.positions.len());

    let t_ml = Instant::now();
    let batch = build_meshlets(&mesh.positions, &opt, 128, 128, 0.25);
    let meshlet_ms = t_ml.elapsed().as_secs_f64() * 1000.0;

    let t_dag = Instant::now();
    let dag = ClusterDag::build(mesh);
    let dag_ms = t_dag.elapsed().as_secs_f64() * 1000.0;

    let t_cl = Instant::now();
    let clusters = clusterize_mesh(mesh);
    let clusterize_ms = t_cl.elapsed().as_secs_f64() * 1000.0;

    println!(
        "{name}: tris={} verts={} ACMR_scrambled={:.3} ACMR_grid={:.3} -> ACMR_meshopt={:.3} (vcache_ms={:.2}) meshlets={} (meshlet_ms={:.2}) clusters={} (clusterize_ms={:.2}) dag_levels={} (dag_ms={:.2})",
        mesh.indices.len(),
        mesh.positions.len(),
        before_scrambled.acmr,
        before_native.acmr,
        after.acmr,
        vcache_ms,
        batch.descriptors.len(),
        meshlet_ms,
        clusters.len(),
        clusterize_ms,
        dag.levels.len(),
        dag_ms,
    );
}

fn main() {
    let terrain_10k = SourceMesh::terrain_grid(71, 71, 142.0, 18.0); // 10,082 tris
    let terrain_100k = SourceMesh::terrain_grid(224, 224, 448.0, 48.0); // 100,352 tris
    let ico_82k = SourceMesh::icosphere(6, 10.0); // 81,920 tris

    bench_meshopt_mesh("terrain_10k", &terrain_10k);
    bench_meshopt_mesh("terrain_100k", &terrain_100k);
    bench_meshopt_mesh("icosphere_82k", &ico_82k);

    let ico_5k = SourceMesh::icosphere(4, 10.0);
    let simp_50 = simplify_qem(&ico_5k.positions, &ico_5k.indices, ico_5k.indices.len() / 2, 0.25, false);
    let (h50, n50) = measure_simplify_errors(&ico_5k, &simp_50.indices);
    let simp_25 = simplify_qem(&ico_5k.positions, &ico_5k.indices, ico_5k.indices.len() / 4, 0.25, false);
    let (h25, n25) = measure_simplify_errors(&ico_5k, &simp_25.indices);
    println!(
        "simplify_qem_icosphere_5k: 50% tris={} hausdorff={:.5} mean_norm_deg={:.3} rel_err={:.5} | 25% tris={} hausdorff={:.5} mean_norm_deg={:.3} rel_err={:.5}",
        simp_50.indices.len(),
        h50,
        n50,
        simp_50.relative_error,
        simp_25.indices.len(),
        h25,
        n25,
        simp_25.relative_error,
    );
}
