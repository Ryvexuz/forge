use adaptive_geom::SourceMesh;
use adaptive_geom::optimize::{
    analyze_acmr, build_meshlets, optimize_mesh_overdraw, optimize_mesh_pipeline,
    optimize_mesh_vertex_cache, simplify_qem, simplify_qem_with_locks,
};

#[test]
fn a_good_order_needs_far_fewer_vertices() {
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
fn fewer_triangles_keep_what_is_locked_and_pieces_have_them_all() {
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

/// A simpler version over the same vertices.
fn coarser(surface: &adaptive_geom::Surface, error: f32) -> Vec<u32> {
    surface.versions(false, &[error]).unwrap().all.remove(0)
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
        let less = coarser(&surface, error);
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
    // Where nothing may stray only rows go, along which the wave is straight. It has the same shape as long as every one of
    // its columns is there and no triangle reaches over one.
    let same = coarser(&surface, 0.0);
    for corners in same.as_chunks::<3>().0 {
        let across = corners.map(|i| positions[i as usize][0]);
        let wide = across.into_iter().fold(f32::MIN, f32::max)
            - across.into_iter().fold(f32::MAX, f32::min);
        assert!(wide < 1.01 / 48.0, "{wide}");
    }
    let area = |own: &[u32]| -> f32 {
        let from_above = |t: &[u32; 3]| {
            let [a, b, c] = t.map(|i| positions[i as usize]);
            0.5 * ((b[0] - a[0]) * (c[2] - a[2]) - (b[2] - a[2]) * (c[0] - a[0])).abs()
        };
        own.as_chunks::<3>().0.iter().map(from_above).sum()
    };
    assert!((area(&same) - area(&indices)).abs() < 1e-4);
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
    assert_eq!(coarser(&flat, 0.01).len(), 6);
    let kept = adaptive_geom::Surface {
        held: &held,
        ..flat
    };
    assert_eq!(used(&coarser(&kept, 0.01), 0.0), 25);
    let folds = adaptive_geom::Surface {
        colors: &[],
        more: &more,
        ..flat
    };
    let folds = coarser(&folds, 0.01);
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
        let less = coarser(&surface, error);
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

/// The triangles of all pieces, each beginning with its lowest vertex, in order.
fn all_of(batch: &adaptive_geom::optimize::MeshletBatch) -> Vec<[u32; 3]> {
    let mut all = Vec::new();
    for d in &batch.descriptors {
        let (v, t) = (d.vertex_offset as usize, d.triangle_offset as usize);
        for own in &batch.triangle_indices[t..t + d.triangle_count as usize] {
            all.push(own.map(|i| {
                assert!(u32::from(i) < d.vertex_count);
                batch.vertex_indices[v + usize::from(i)]
            }));
        }
    }
    same(all)
}

fn same(mut all: Vec<[u32; 3]>) -> Vec<[u32; 3]> {
    for t in &mut all {
        let least = (0..3).min_by_key(|k| t[*k]).unwrap();
        t.rotate_left(least);
    }
    all.sort_unstable();
    all
}

#[test]
fn pieces_hold_what_they_say_and_only_backs_are_left_out() {
    let ball = SourceMesh::icosphere(4, 5.0);
    let land = SourceMesh::terrain_grid(200, 200, 128.0, 16.0);
    // With vertices of its own for each triangle, and for every other one.
    let mut apart = land.clone();
    let mut half = land.clone();
    for (mesh, step) in [(&mut apart, 1), (&mut half, 2)] {
        for t in mesh.indices.iter_mut().step_by(step) {
            for i in t {
                mesh.positions.push(mesh.positions[*i as usize]);
                *i = mesh.positions.len() as u32 - 1;
            }
        }
    }
    for mesh in [&ball, &land, &apart, &half] {
        for (vertices, triangles, cone) in [(64, 124, 0.5), (128, 128, 0.0), (3, 1, 1.0)] {
            let batch = build_meshlets(&mesh.positions, &mesh.indices, vertices, triangles, cone);
            assert_eq!(all_of(&batch), same(mesh.indices.clone()));
            let mut gone = 0;
            for d in &batch.descriptors {
                assert!(d.vertex_count as usize <= vertices);
                assert!(d.triangle_count as usize <= triangles);
                let at = |i: usize| {
                    let i = batch.vertex_indices[d.vertex_offset as usize + i];
                    mesh.positions[i as usize]
                };
                for i in 0..d.vertex_count as usize {
                    assert!(long(less(at(i), d.center)) <= d.radius);
                }
                for eye in [[0.0, 40.0, 0.0], [9.0, 1.0, -3.0], [-80.0, -20.0, 30.0]] {
                    let to = less(d.center, eye);
                    if dot(to, d.cone_axis) < d.cone_cutoff * long(to) + d.radius {
                        continue;
                    }
                    gone += 1;
                    let own = &batch.triangle_indices[d.triangle_offset as usize..];
                    for t in &own[..d.triangle_count as usize] {
                        let [a, b, c] = t.map(|i| at(usize::from(i)));
                        let way = cross(less(b, a), less(c, a));
                        assert!(dot(way, less(eye, a)) <= 1e-3, "a front was left out");
                    }
                }
            }
            assert!(gone > 0, "nothing was left out from behind");
        }
    }
}

fn less(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn long(a: [f32; 3]) -> f32 {
    dot(a, a).sqrt()
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Triangles that share nothing, have no surface, are there twice or are nowhere at all.
#[test]
fn odd_triangles_do_no_harm() {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<[u32; 3]> = Vec::new();
    for i in 0..300_u32 {
        let x = i as f32 * 0.5;
        positions.extend([[x, 0.0, 0.0], [x + 0.4, 0.0, 0.0], [x, 0.0, 0.4]]);
        indices.push([3 * i, 3 * i + 1, 3 * i + 2]);
    }
    indices.push([0, 1, 2]);
    indices.push([4, 4, 5]);
    indices.push([7, 7, 7]);
    positions.extend([[f32::NAN; 3], [f32::INFINITY, 0.0, 0.0]]);
    indices.push([900, 901, 0]);
    let batch = build_meshlets(&positions, &indices, 64, 124, 0.5);
    assert_eq!(all_of(&batch), same(indices.clone()));
    let ordered = optimize_mesh_vertex_cache(&indices, positions.len());
    assert_eq!(same(ordered.clone()), same(indices.clone()));
    let hidden = optimize_mesh_overdraw(&ordered, &positions, 1.05);
    assert_eq!(same(hidden), same(indices.clone()));
    assert!(
        build_meshlets(&positions, &[], 64, 124, 0.5)
            .descriptors
            .is_empty()
    );
    assert!(optimize_mesh_vertex_cache(&[], 5).is_empty());
    assert!(optimize_mesh_overdraw(&[], &positions, 1.05).is_empty());
}

#[test]
fn where_a_surface_ends_it_stays_if_asked() {
    let land = SourceMesh::terrain_grid(24, 24, 64.0, 0.0);
    let end = |p: &[f32; 3]| p[0].abs().max(p[2].abs()) > 31.9;
    let count = |indices: &[[u32; 3]]| {
        let mut all: Vec<u32> = indices.as_flattened().to_vec();
        all.sort_unstable();
        all.dedup();
        let ends = all.iter().filter(|i| end(&land.positions[**i as usize]));
        ends.count()
    };
    let locked = simplify_qem(&land.positions, &land.indices, 10, 0.5, true);
    assert_eq!(count(&locked.indices), 4 * 24);
    let free = simplify_qem(&land.positions, &land.indices, 10, 0.5, false);
    assert!(free.indices.len() <= 10 && !free.indices.is_empty());
}
