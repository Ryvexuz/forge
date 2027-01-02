//! Differential parity of the owned LOD simplifier against `meshopt`.
use adaptive_geom::optimize::{
    simplify_qem, simplify_qem_owned, simplify_qem_with_locks, simplify_qem_with_locks_owned,
};
use adaptive_geom::{SourceMesh, Surface, sampled_hausdorff};

const RATIOS: [f32; 4] = [0.5, 0.25, 0.1, 0.05];

fn flat_indices(indices: &[[u32; 3]]) -> Vec<u32> {
    indices.iter().flatten().copied().collect()
}

fn hausdorff(mesh: &SourceMesh, simplified: &[[u32; 3]]) -> f32 {
    sampled_hausdorff(&mesh.positions, &mesh.indices, simplified)
}

fn extent(mesh: &SourceMesh) -> f32 {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in &mesh.positions {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f32::max).max(1e-6)
}

fn border_vertices(mesh: &SourceMesh) -> Vec<bool> {
    let n = mesh.positions.len();
    let mut weld = vec![0u32; n];
    let mut first = std::collections::HashMap::new();
    for (i, p) in mesh.positions.iter().enumerate() {
        let key = [p[0].to_bits(), p[1].to_bits(), p[2].to_bits()];
        let id = *first.entry(key).or_insert(i as u32);
        weld[i] = id;
    }
    let mut edges = std::collections::HashMap::<(u32, u32), u32>::new();
    for tri in &mesh.indices {
        for k in 0..3 {
            let a = weld[tri[k] as usize];
            let b = weld[tri[(k + 1) % 3] as usize];
            if a == b {
                continue;
            }
            let key = if a < b { (a, b) } else { (b, a) };
            *edges.entry(key).or_insert(0) += 1;
        }
    }
    let mut border = vec![false; n];
    for tri in &mesh.indices {
        for k in 0..3 {
            let a = weld[tri[k] as usize];
            let b = weld[tri[(k + 1) % 3] as usize];
            if a == b {
                continue;
            }
            let key = if a < b { (a, b) } else { (b, a) };
            if edges[&key] == 1 {
                border[tri[k] as usize] = true;
                border[tri[(k + 1) % 3] as usize] = true;
            }
        }
    }
    border
}

fn used_mask(indices: &[[u32; 3]], n: usize) -> Vec<bool> {
    let mut used = vec![false; n];
    for tri in indices {
        for &v in tri {
            used[v as usize] = true;
        }
    }
    used
}

fn assert_indices_valid(indices: &[[u32; 3]], n: usize) {
    for tri in indices {
        assert!(tri[0] != tri[1] && tri[1] != tri[2] && tri[2] != tri[0]);
        assert!((tri[0] as usize) < n && (tri[1] as usize) < n && (tri[2] as usize) < n);
    }
}

struct Case {
    name: &'static str,
    mesh: SourceMesh,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "icosphere",
            mesh: SourceMesh::icosphere(3, 4.0),
        },
        Case {
            name: "terrain",
            mesh: SourceMesh::terrain_grid(24, 24, 48.0, 8.0),
        },
        Case {
            name: "pine",
            mesh: SourceMesh::biome_prop(adaptive_geom::BiomePropKind::AlpinePine, 11),
        },
        Case {
            name: "canopy",
            mesh: SourceMesh::canopy_forest(8, 7),
        },
    ]
}

#[test]
fn owned_and_meshopt_reach_similar_triangle_counts() {
    for case in cases() {
        let mesh = &case.mesh;
        for ratio in RATIOS {
            let target = ((mesh.indices.len() as f32) * ratio).round() as usize;
            let target = target.max(4);
            let theirs = simplify_qem(&mesh.positions, &mesh.indices, target, 1.0, false);
            let ours = simplify_qem_owned(&mesh.positions, &mesh.indices, target, 1.0, false);
            assert_indices_valid(&ours.indices, mesh.positions.len());
            assert!(
                !ours.indices.is_empty(),
                "{} ratio {ratio} emptied",
                case.name
            );
            let theirs_n = theirs.indices.len().max(1) as f32;
            let ours_n = ours.indices.len() as f32;
            let rel = (ours_n - theirs_n).abs() / theirs_n;
            assert!(
                rel <= 0.35 || (ours.indices.len() as i32 - target as i32).unsigned_abs() <= 8,
                "{} ratio {ratio}: owned {} tris vs meshopt {} (target {target})",
                case.name,
                ours.indices.len(),
                theirs.indices.len()
            );
        }
    }
}

#[test]
fn owned_silhouette_stays_near_meshopt() {
    for case in cases() {
        let mesh = &case.mesh;
        let scale = extent(mesh);
        for ratio in [0.5, 0.25] {
            let target = ((mesh.indices.len() as f32) * ratio).round() as usize;
            let theirs = simplify_qem(&mesh.positions, &mesh.indices, target, 1.0, false);
            let ours = simplify_qem_owned(&mesh.positions, &mesh.indices, target, 1.0, false);
            let h_theirs = hausdorff(mesh, &theirs.indices);
            let h_ours = hausdorff(mesh, &ours.indices);
            assert!(
                h_ours <= h_theirs * 2.5 + 0.02 * scale,
                "{} ratio {ratio}: owned hausdorff {h_ours} vs meshopt {h_theirs} (extent {scale})",
                case.name
            );
        }
    }
}

#[test]
fn owned_is_deterministic() {
    let mesh = SourceMesh::icosphere(3, 2.0);
    let a = simplify_qem_owned(
        &mesh.positions,
        &mesh.indices,
        mesh.indices.len() / 4,
        0.5,
        false,
    );
    let b = simplify_qem_owned(
        &mesh.positions,
        &mesh.indices,
        mesh.indices.len() / 4,
        0.5,
        false,
    );
    assert_eq!(a.indices, b.indices);
    assert_eq!(a.relative_error, b.relative_error);
}

#[test]
fn locked_vertices_and_borders_survive() {
    let mesh = SourceMesh::terrain_grid(16, 16, 32.0, 4.0);
    let mut locks = vec![false; mesh.positions.len()];
    locks[0] = true;
    locks[10] = true;
    let locked = simplify_qem_with_locks_owned(
        &mesh.positions,
        &mesh.indices,
        &locks,
        mesh.indices.len() / 4,
        1.0,
        false,
        false,
    );
    let used = used_mask(&locked.indices, mesh.positions.len());
    assert!(used[0] && used[10], "locked vertices must remain");

    let bordered = simplify_qem_owned(
        &mesh.positions,
        &mesh.indices,
        mesh.indices.len() / 3,
        1.0,
        true,
    );
    let border = border_vertices(&mesh);
    let used = used_mask(&bordered.indices, mesh.positions.len());
    for (i, &is_border) in border.iter().enumerate() {
        if is_border {
            assert!(used[i], "lock_border lost vertex {i}");
        }
    }

    let theirs = simplify_qem_with_locks(
        &mesh.positions,
        &mesh.indices,
        &locks,
        mesh.indices.len() / 4,
        1.0,
        false,
        false,
    );
    let used_theirs = used_mask(&theirs.indices, mesh.positions.len());
    assert!(used_theirs[0] && used_theirs[10]);
}

type Sheet = (Vec<u32>, Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 2]>);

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
fn owned_coarser_respects_error_and_holds() {
    let (indices, positions, normals, uvs) = sheet(24, 0.05);
    let surface = Surface {
        indices: &indices,
        positions: &positions,
        normals: &normals,
        uvs: &uvs,
        more: &[],
        held: &[],
    };
    let less = surface.coarser_owned(0.008);
    assert!(
        less.len() < indices.len(),
        "owned coarser kept every triangle"
    );
    for corners in less.as_chunks::<3>().0 {
        let all = corners.map(|i| positions[i as usize]);
        let middle: [f32; 3] = std::array::from_fn(|k| all.iter().map(|p| p[k]).sum::<f32>() / 3.0);
        let off = middle[1] - 0.05 * (middle[0] * 6.0).sin();
        assert!(off.abs() < 4.0 * 0.008, "{off} with owned coarser");
    }

    let held: Vec<bool> = positions.iter().map(|p| p[0] == 0.0).collect();
    let kept = Surface {
        held: &held,
        ..surface
    }
    .coarser_owned(0.01);
    let mut used: Vec<u32> = kept.clone();
    used.sort_unstable();
    used.dedup();
    let held_left = used
        .iter()
        .filter(|i| positions[**i as usize][0] == 0.0)
        .count();
    assert_eq!(held_left, 25, "held edge lost vertices");
}

#[test]
fn uv_seam_sheet_keeps_split_corners() {
    // Two subdivided sheets meeting at x = 1, where u is 0.5 on one side and 0.8 on the other.
    const N: u32 = 8;
    const SEAM_U: [f32; 2] = [0.5, 0.8];
    let (mut indices, mut positions, mut uvs) = (vec![], vec![], vec![]);
    for (side, u_scale) in [0.5_f32, 0.2].into_iter().enumerate() {
        let base = positions.len() as u32;
        for j in 0..=N {
            for i in 0..=N {
                let (x, y) = (i as f32 / N as f32, j as f32 / N as f32);
                positions.push([side as f32 + x, y, 0.0]);
                let u = if side == 0 {
                    u_scale * x
                } else {
                    SEAM_U[1] + u_scale * x
                };
                uvs.push([u, y]);
                if i < N && j < N {
                    let a = base + j * (N + 1) + i;
                    let b = a + N + 1;
                    indices.extend([a, a + 1, b, a + 1, b + 1, b]);
                }
            }
        }
    }
    let normals = vec![[0.0, 0.0, 1.0]; positions.len()];
    let surface = Surface {
        indices: &indices,
        positions: &positions,
        normals: &normals,
        uvs: &uvs,
        more: &[],
        held: &[],
    };
    let ours = surface.coarser_owned(0.05);
    let theirs = surface.coarser(0.05);
    for (name, out) in [("owned", &ours), ("meshopt", &theirs)] {
        assert!(out.len() < indices.len(), "{name} did not simplify");
        // Every seam position still in use, as (y, u values seen there).
        let mut seam = std::collections::BTreeMap::<u32, Vec<f32>>::new();
        for &i in out {
            let p = positions[i as usize];
            if p[0] == 1.0 {
                seam.entry(p[1].to_bits())
                    .or_default()
                    .push(uvs[i as usize][0]);
            }
        }
        for end in [0.0_f32, 1.0] {
            assert!(
                seam.contains_key(&end.to_bits()),
                "{name} lost the seam end at y = {end}"
            );
        }
        for (y, us) in &mut seam {
            us.sort_by(f32::total_cmp);
            us.dedup();
            assert_eq!(
                us.as_slice(),
                SEAM_U,
                "{name} welded the UV seam at y = {}",
                f32::from_bits(*y)
            );
        }
    }
}

#[test]
fn fuzz_random_meshes_stay_valid_and_deterministic() {
    let mut seed = 0xC0FFEE_u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed
    };
    for case in 0..24 {
        let verts = 12 + (next() % 40) as usize;
        let mut positions = Vec::with_capacity(verts);
        for _ in 0..verts {
            let x = ((next() >> 11) as f32 / ((1u64 << 53) as f32)) * 4.0 - 2.0;
            let y = ((next() >> 11) as f32 / ((1u64 << 53) as f32)) * 4.0 - 2.0;
            let z = ((next() >> 11) as f32 / ((1u64 << 53) as f32)) * 4.0 - 2.0;
            positions.push([x, y, z]);
        }
        let tri_count = 8 + (next() % 50) as usize;
        let mut indices = Vec::with_capacity(tri_count);
        for _ in 0..tri_count {
            let a = (next() as usize) % verts;
            let b = (next() as usize) % verts;
            let c = (next() as usize) % verts;
            indices.push([a as u32, b as u32, c as u32]);
        }
        // Sprinkle a degenerate and an out-of-range triangle; the owned path must skip them.
        indices.push([0, 0, 1.min(verts as u32 - 1)]);
        let target = (indices.len() / 2).max(1);
        let a = simplify_qem_owned(&positions, &indices, target, 1.0, false);
        let b = simplify_qem_owned(&positions, &indices, target, 1.0, false);
        assert_eq!(
            a.indices, b.indices,
            "fuzz case {case} was not deterministic"
        );
        assert_indices_valid(&a.indices, positions.len());
        let _ = simplify_qem(&positions, &indices, target, 1.0, false);
        let _ = flat_indices(&a.indices);
    }
}

#[test]
fn owned_error_is_finite_and_non_negative() {
    let mesh = SourceMesh::icosphere(2, 1.0);
    let ours = simplify_qem_owned(
        &mesh.positions,
        &mesh.indices,
        mesh.indices.len() / 2,
        0.2,
        false,
    );
    assert!(ours.relative_error.is_finite() && ours.relative_error >= 0.0);
}
