//! Differential yardstick: owned QEM simplification beside `meshopt` on the same inputs.
//!
//! Prints triangle counts, sampled Hausdorff distance, time and peak RSS. `meshopt` remains
//! the runtime default; this example is the oracle comparison for R21.

use adaptive_geom::optimize::{simplify_qem, simplify_qem_owned};
use adaptive_geom::{sampled_hausdorff, BiomePropKind, SourceMesh, Surface};
use scene::gltf::import_glb;
use std::path::{Path, PathBuf};
use std::time::Instant;

const RATIOS: [f32; 4] = [0.50, 0.25, 0.10, 0.03];

struct Mesh {
    name: String,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<[u32; 3]>,
}

fn from_source(name: &str, mesh: SourceMesh) -> Mesh {
    let uvs = mesh.positions.iter().map(|p| [p[0], p[2]]).collect();
    Mesh {
        name: name.to_owned(),
        positions: mesh.positions,
        normals: mesh.normals,
        uvs,
        indices: mesh.indices,
    }
}

fn load_glb(path: &Path) -> Option<Mesh> {
    let bytes = std::fs::read(path).ok()?;
    let doc = import_glb(&bytes).ok()?;
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    for mesh in &doc.meshes {
        for prim in &mesh.primitives {
            let base = positions.len() as u32;
            positions.extend_from_slice(&prim.positions);
            if prim.normals.len() == prim.positions.len() {
                normals.extend_from_slice(&prim.normals);
            } else {
                normals.extend(std::iter::repeat_n([0.0, 1.0, 0.0], prim.positions.len()));
            }
            if prim.texcoords.len() == prim.positions.len() {
                uvs.extend_from_slice(&prim.texcoords);
            } else {
                uvs.extend(std::iter::repeat_n([0.0, 0.0], prim.positions.len()));
            }
            if prim.indices.is_empty() {
                for i in (0..prim.positions.len() as u32).step_by(3) {
                    if i + 2 < prim.positions.len() as u32 {
                        indices.push([base + i, base + i + 1, base + i + 2]);
                    }
                }
            } else {
                for tri in prim.indices.as_chunks::<3>().0 {
                    indices.push([base + tri[0], base + tri[1], base + tri[2]]);
                }
            }
        }
    }
    if indices.is_empty() {
        return None;
    }
    Some(Mesh {
        name: path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("glb")
            .to_owned(),
        positions,
        normals,
        uvs,
        indices,
    })
}

fn rss_kb() -> u64 {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for key in ["VmHWM:", "VmRSS:"] {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix(key) {
                return rest
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
            }
        }
    }
    0
}

fn extent(positions: &[[f32; 3]]) -> f32 {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in positions {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f32::max).max(1e-6)
}

fn time_ms(mut f: impl FnMut()) -> f64 {
    let t0 = Instant::now();
    f();
    t0.elapsed().as_secs_f64() * 1e3
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn main() {
    let mut meshes = vec![
        from_source("icosphere_5k", SourceMesh::icosphere(4, 10.0)),
        from_source("icosphere_20k", SourceMesh::icosphere(5, 10.0)),
        from_source("terrain_10k", SourceMesh::terrain_grid(71, 71, 142.0, 18.0)),
        from_source(
            "pine",
            SourceMesh::biome_prop(BiomePropKind::AlpinePine, 11),
        ),
        from_source("canopy_64", SourceMesh::canopy_forest(64, 7)),
        from_source(
            "stress_thin_bars",
            SourceMesh::terrain_grid(96, 8, 96.0, 1.5),
        ),
    ];
    let root = workspace_root();
    for rel in [
        "domains/game/game-runtime/examples/wood/models/stone_small.glb",
        "domains/game/game-runtime/examples/wood/models/stump.glb",
        "domains/game/game-runtime/examples/wood/props/wooden_stool.glb",
        "domains/game/game-runtime/examples/wood/models/pine_a.glb",
        "domains/game/game-runtime/examples/ferry/models/oak.glb",
        "domains/game/game-runtime/examples/foundry/models/crate.glb",
    ] {
        if let Some(mesh) = load_glb(&root.join(rel)) {
            meshes.push(mesh);
        }
    }

    println!(
        "{:<16} {:>7} {:>6} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}",
        "mesh",
        "src",
        "ratio",
        "tris_m",
        "tris_o",
        "haus_m",
        "haus_o",
        "ms_m",
        "ms_o",
        "rss_m",
        "rss_o",
        "err_o"
    );

    for mesh in &meshes {
        let scale = extent(&mesh.positions);
        for ratio in RATIOS {
            let target = ((mesh.indices.len() as f32) * ratio).round() as usize;
            let target = target.max(4);
            let mut theirs = None;
            let ms_m = time_ms(|| {
                theirs = Some(simplify_qem(
                    &mesh.positions,
                    &mesh.indices,
                    target,
                    1.0,
                    false,
                ));
            });
            let rss_m = rss_kb();
            let mut ours = None;
            let ms_o = time_ms(|| {
                ours = Some(simplify_qem_owned(
                    &mesh.positions,
                    &mesh.indices,
                    target,
                    1.0,
                    false,
                ));
            });
            let rss_o = rss_kb();
            let theirs = theirs.unwrap();
            let ours = ours.unwrap();
            let haus_m = sampled_hausdorff(&mesh.positions, &mesh.indices, &theirs.indices) / scale;
            let haus_o = sampled_hausdorff(&mesh.positions, &mesh.indices, &ours.indices) / scale;
            println!(
                "{:<16} {:>7} {:>6.2} {:>8} {:>8} {:>8.5} {:>8.5} {:>8.2} {:>8.2} {:>8} {:>8} {:>8.5}",
                mesh.name,
                mesh.indices.len(),
                ratio,
                theirs.indices.len(),
                ours.indices.len(),
                haus_m,
                haus_o,
                ms_m,
                ms_o,
                rss_m,
                rss_o,
                ours.relative_error
            );
        }

        // Attribute-aware coarser path used by runtime LOD pieces.
        if mesh.normals.len() == mesh.positions.len() && mesh.uvs.len() == mesh.positions.len() {
            let flat: Vec<u32> = mesh.indices.iter().flatten().copied().collect();
            let surface = Surface {
                indices: &flat,
                positions: &mesh.positions,
                normals: &mesh.normals,
                uvs: &mesh.uvs,
                more: &[],
                held: &[],
            };
            let error = 0.01 * scale;
            let t_m = Instant::now();
            let coarse_m = surface.coarser(error);
            let ms_m = t_m.elapsed().as_secs_f64() * 1e3;
            let t_o = Instant::now();
            let coarse_o = surface.coarser_owned(error);
            let ms_o = t_o.elapsed().as_secs_f64() * 1e3;
            println!(
                "{:<16} coarser@{:.4}: meshopt_tris={} owned_tris={} ms_m={:.2} ms_o={:.2}",
                mesh.name,
                error,
                coarse_m.len() / 3,
                coarse_o.len() / 3,
                ms_m,
                ms_o
            );
        }
    }
}
