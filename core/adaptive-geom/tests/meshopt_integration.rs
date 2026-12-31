use adaptive_geom::SourceMesh;
use adaptive_geom::optimize::{
    analyze_acmr, build_meshlets, optimize_mesh_overdraw, optimize_mesh_pipeline,
    optimize_mesh_vertex_cache, simplify_qem, simplify_qem_with_locks,
};

#[test]
fn meshopt_acmr_overdraw_and_pipeline_improve_locality() {
    let terrain = SourceMesh::terrain_grid(64, 64, 128.0, 16.0);
    // Scramble index order to represent unoptimized ingestion order.
    let mut scrambled = terrain.indices.clone();
    let n = scrambled.len();
    for i in 0..n {
        let j = (i * 7919 + 104_729) % n;
        scrambled.swap(i, j);
    }

    let before = analyze_acmr(&scrambled, terrain.positions.len());
    let opt_vcache = optimize_mesh_vertex_cache(&scrambled, terrain.positions.len());
    let after = analyze_acmr(&opt_vcache, terrain.positions.len());
    assert!(
        after.acmr < before.acmr * 0.5,
        "expected sharp ACMR reduction: before={} after={}",
        before.acmr,
        after.acmr
    );
    assert!(after.atvr < before.atvr);

    let overdraw_opt = optimize_mesh_overdraw(&opt_vcache, &terrain.positions, 1.05);
    assert_eq!(overdraw_opt.len(), opt_vcache.len());

    let (p, nm, col, idx) = optimize_mesh_pipeline(
        &terrain.positions,
        &terrain.normals,
        &terrain.colors,
        &scrambled,
    );
    assert_eq!(p.len(), terrain.positions.len());
    assert_eq!(nm.len(), terrain.normals.len());
    assert_eq!(col.len(), terrain.colors.len());
    assert_eq!(idx.len(), scrambled.len());
}

#[test]
fn meshopt_qem_simplify_and_meshlets() {
    let ico = SourceMesh::icosphere(4, 5.0);
    let target_tris = ico.indices.len() / 4;
    let simp = simplify_qem(&ico.positions, &ico.indices, target_tris, 0.1, false);
    assert!(!simp.indices.is_empty());
    assert!(simp.indices.len() <= target_tris + 32);

    // Verify locked vertices remain referenced in locked QEM simplification.
    let mut locks = vec![false; ico.positions.len()];
    locks[0] = true;
    locks[1] = true;
    let locked_simp = simplify_qem_with_locks(
        &ico.positions,
        &ico.indices,
        &locks,
        ico.indices.len() / 2,
        0.25,
        false,
        false,
    );
    let has_v0 = locked_simp.indices.iter().any(|t| t.contains(&0));
    let has_v1 = locked_simp.indices.iter().any(|t| t.contains(&1));
    assert!(
        has_v0 && has_v1,
        "locked vertices must survive simplification"
    );

    // Meshlet builder respects bounds and preserves all triangles.
    let batch = build_meshlets(&ico.positions, &ico.indices, 128, 128, 0.25);
    assert!(!batch.descriptors.is_empty());
    let total_tris: u32 = batch.descriptors.iter().map(|d| d.triangle_count).sum();
    assert_eq!(total_tris as usize, ico.indices.len());
    for d in &batch.descriptors {
        assert!(d.vertex_count <= 128);
        assert!(d.triangle_count <= 128);
        assert!(d.radius > 0.0 && d.radius.is_finite());
    }
}

type Sheet = (Vec<u32>, Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 2]>);

/// A wavy square of `n` by `n` cells, one metre wide.
fn sheet(n: u32, wave: f32) -> Sheet {
    let (mut indices, mut positions, mut normals, mut uvs) = (vec![], vec![], vec![], vec![]);
    for j in 0..=n {
        for i in 0..=n {
            let (u, v) = (i as f32 / n as f32, j as f32 / n as f32);
            let slope = wave * 6.0 * (u * 6.0).cos();
            let long = slope.hypot(1.0);
            positions.push([u, wave * (u * 6.0).sin(), v]);
            normals.push([-slope / long, 1.0 / long, 0.0]);
            uvs.push([u, v]);
            if i < n && j < n {
                let a = j * (n + 1) + i;
                let b = a + n + 1;
                indices.extend([a, b, a + 1, a + 1, b, b + 1]);
            }
        }
    }
    (indices, positions, normals, uvs)
}

#[test]
fn a_coarser_surface_stays_within_its_error() {
    let (indices, positions, normals, uvs) = sheet(48, 0.05);
    let surface = adaptive_geom::Surface {
        indices: &indices,
        positions: &positions,
        normals: &normals,
        uvs: &uvs,
        colors: &[],
        more: &[],
        held: &[],
    };
    let mut before = indices.len();
    for error in [0.0005, 0.002, 0.008] {
        let less = surface.coarser(error);
        assert!(less.len() * 10 < before * 9, "{} of {before}", less.len());
        before = less.len();
        // Its height differs from the wave by no more than that, wherever a triangle is.
        for corners in less.as_chunks::<3>().0 {
            let all = corners.map(|i| positions[i as usize]);
            let middle: [f32; 3] =
                std::array::from_fn(|k| all.iter().map(|p| p[k]).sum::<f32>() / 3.0);
            let off = middle[1] - 0.05 * (middle[0] * 6.0).sin();
            assert!(off.abs() < 2.0 * error, "{off} with {error}");
        }
    }
    assert_eq!(surface.coarser(0.0), indices);
}

#[test]
fn what_is_held_and_what_else_a_vertex_has_stays() {
    let (indices, positions, normals, uvs) = sheet(24, 0.0);
    let held: Vec<bool> = positions.iter().map(|p| p[0] == 0.0).collect();
    // A pose would fold it in the middle.
    let more: Vec<f32> = (positions.iter()).map(|p| (p[0] - 0.5).max(0.0)).collect();
    let flat = adaptive_geom::Surface {
        indices: &indices,
        positions: &positions,
        normals: &normals,
        uvs: &uvs,
        colors: &[],
        more: &[],
        held: &[],
    };
    let used = |indices: &[u32], x: f32| {
        let mut all: Vec<u32> = indices.to_vec();
        all.sort_unstable();
        all.dedup();
        let there = all.iter().filter(|i| positions[**i as usize][0] == x);
        there.count()
    };
    assert_eq!(flat.coarser(0.01).len(), 6);
    let kept = adaptive_geom::Surface {
        held: &held,
        ..flat
    };
    assert_eq!(used(&kept.coarser(0.01), 0.0), 25);
    let folds = adaptive_geom::Surface {
        colors: &[],
        more: &more,
        ..flat
    };
    let folds = folds.coarser(0.01);
    assert!(folds.len() >= 12 && used(&folds, 0.5) >= 2);
}

#[test]
fn places_that_are_nearly_the_same_become_one() {
    let near = 1e-3;
    let points = [
        [0.5, 1.0, -2.0],
        [0.5004, 0.9997, -2.0003],
        [0.502, 1.0, -2.0],
        [0.5, 1.0, -2.0],
        // On the other side of where a grid would have its lines.
        [0.0, 0.0, 0.0],
        [-0.0001, -0.0001, -0.0001],
    ];
    let welded = adaptive_geom::welded(&points, near);
    assert_eq!(
        welded,
        [
            points[0], points[0], points[2], points[0], points[4], points[4]
        ]
    );
    assert_eq!(adaptive_geom::welded(&points, 0.0), points);
}

/// A plate of two metres with a dome in its middle. A thin ring around the foot of the dome keeps the plate flat, as
/// people build models whose edges are to look round.
#[test]
fn a_plate_stays_flat_next_to_what_is_round() {
    const AROUND: usize = 128;
    const RINGS: usize = 12;
    let (mut positions, mut normals, mut uvs) = (Vec::new(), Vec::new(), Vec::new());
    let mut ring = |at: &dyn Fn(f32, f32) -> ([f32; 3], [f32; 3])| {
        for i in 0..AROUND {
            let (s, c) = (i as f32 / AROUND as f32 * std::f32::consts::TAU).sin_cos();
            let (p, n) = at(s, c);
            positions.push(p);
            normals.push(n);
            uvs.push([p[0] * 0.5 + 0.5, p[2] * 0.5 + 0.5]);
        }
    };
    let edge = |s: f32, c: f32| 1.0 / s.abs().max(c.abs());
    ring(&|s, c| ([s * edge(s, c), 0.0, c * edge(s, c)], [0.0, 1.0, 0.0]));
    ring(&|s, c| ([s * 0.402, 0.0, c * 0.402], [0.0, 1.0, 0.0]));
    for k in 0..RINGS {
        let (up, out) = (k as f32 / RINGS as f32 * std::f32::consts::FRAC_PI_2).sin_cos();
        // At the foot it is half that of the dome and half that of the plate.
        let way = if k == 0 { [0.707, 0.707] } else { [out, up] };
        ring(&|s, c| {
            (
                [s * 0.4 * out, 0.1 * up, c * 0.4 * out],
                [s * way[0], way[1], c * way[0]],
            )
        });
    }
    let mut indices = Vec::new();
    for k in 0..=RINGS as u32 {
        let round = AROUND as u32;
        for i in 0..round {
            let (a, b) = (k * round + i, k * round + (i + 1) % round);
            indices.extend([a, b, a + round, a + round, b, b + round]);
        }
    }
    let surface = adaptive_geom::Surface {
        indices: &indices,
        positions: &positions,
        normals: &normals,
        uvs: &uvs,
        colors: &[],
        more: &[],
        held: &[],
    };
    for error in [0.001, 0.003] {
        let less = surface.coarser(error);
        assert!(less.len() * 10 < indices.len() * 9, "{}", less.len());
        // By how much the plate leans anywhere, for each triangle that has much of it.
        for corners in less.as_chunks::<3>().0 {
            let [a, b, c] = corners.map(|i| positions[i as usize]);
            let twice = (b[0] - a[0]) * (c[2] - a[2]) - (b[2] - a[2]) * (c[0] - a[0]);
            let flat = a[1] == 0.0 && b[1] == 0.0 && c[1] == 0.0;
            if flat && twice.abs() > 0.005 {
                let least = corners
                    .map(|i| normals[i as usize][1])
                    .into_iter()
                    .fold(1.0, f32::min);
                assert!(least > 0.99, "{least} with {error} on {twice}");
            }
        }
    }
}
