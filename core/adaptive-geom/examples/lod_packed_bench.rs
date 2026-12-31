use adaptive_geom::{Surface, welded};
use meshopt::ffi;
use scene::gltf_packed::{Packed, unpack};
use std::time::Instant;

type BallMesh = (Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[f32; 2]>, Vec<u32>);

fn make_ball(side: u32) -> BallMesh {
    let reach = |[x, y, z]: [f32; 3]| {
        1.0 + 0.04 * (7.0 * x).sin() * (6.0 * y).cos() + 0.01 * (31.0 * z + 17.0 * x).sin()
    };
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    for face in 0..6 {
        let (axis, sign) = (face % 3, if face < 3 { 1.0 } else { -1.0 });
        let first = positions.len() as u32;
        for i in 0..=side {
            for j in 0..=side {
                let [u, v] = [i, j].map(|k| k as f32 / side as f32);
                let mut p = [0.0; 3];
                p[axis] = sign;
                p[(axis + 1) % 3] = (2.0 * i as f32 - side as f32) / side as f32;
                p[(axis + 2) % 3] = (2.0 * j as f32 - side as f32) / side as f32;
                let length = p.iter().map(|v| v * v).sum::<f32>().sqrt();
                let way = p.map(|v| v / length);
                positions.push(way.map(|v| v * reach(way)));
                normals.push(way);
                uvs.push([u, v]);
            }
        }
        for i in 0..side {
            for j in 0..side {
                let a = first + i * (side + 1) + j;
                let (b, c, d) = (a + side + 1, a + 1, a + side + 2);
                let two = if sign > 0.0 {
                    [a, b, d, a, d, c]
                } else {
                    [a, d, b, a, c, d]
                };
                indices.extend(two);
            }
        }
    }
    (positions, normals, uvs, indices)
}

fn main() {
    let (pos, norm, uv, idx) = make_ball(96); // 110,592 tris
    let t0 = Instant::now();
    let w = welded(&pos, 1e-4);
    let weld_ms = t0.elapsed().as_secs_f64() * 1e3;

    let surface = Surface {
        indices: &idx,
        positions: &w,
        normals: &norm,
        uvs: &uv,
        colors: &[],
        more: &[],
        held: &[],
    };
    let t0 = Instant::now();
    let coarse = surface.versions(true, &[0.002]).unwrap().all.remove(0);
    let coarser_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t0 = Instant::now();
    let pieces = surface.tree(true).unwrap().pieces;
    let pieces_ms = t0.elapsed().as_secs_f64() * 1e3;

    // Meshopt packed views decode benchmark (500k verts x 16B = 8 MB, plus 500k tris)
    let vcount = 500_000usize;
    let vdata: Vec<[f32; 4]> = (0..vcount)
        .map(|i| [0.001, 0.002, 0.0003, 0.01].map(|k| (i as f32 * k).sin()))
        .collect();
    let vpacked = meshopt::encode_vertex_buffer(&vdata).unwrap();
    let t0 = Instant::now();
    let vout = unpack(
        &Packed {
            bytes: &vpacked,
            stride: 16,
            count: vcount,
            mode: "ATTRIBUTES",
            filter: "NONE",
        },
        vcount * 16,
    )
    .unwrap();
    let unpack_v_ms = t0.elapsed().as_secs_f64() * 1e3;

    let tpacked = meshopt::encode_index_buffer(&idx, pos.len()).unwrap();
    let t0 = Instant::now();
    let tout = unpack(
        &Packed {
            bytes: &tpacked,
            stride: 4,
            count: idx.len(),
            mode: "TRIANGLES",
            filter: "NONE",
        },
        idx.len() * 4,
    )
    .unwrap();
    let unpack_t_ms = t0.elapsed().as_secs_f64() * 1e3;

    // Octahedral 8-byte filter
    let fcount = 200_000usize;
    let mut oct_floats = Vec::with_capacity(fcount * 4);
    for i in 0..fcount {
        let a = i as f32 * 0.013;
        let b = i as f32 * 0.007;
        let x = a.sin() * b.cos();
        let y = b.sin();
        let z = a.cos() * b.cos();
        oct_floats.extend([x, y, z, 0.0]);
    }
    let mut oct_encoded = vec![[0_u32; 2]; fcount];
    // SAFETY: oct_floats has fcount*4 f32s and oct_encoded has fcount*8 bytes.
    unsafe {
        ffi::meshopt_encodeFilterOct(
            oct_encoded.as_mut_ptr().cast(),
            fcount,
            8,
            14,
            oct_floats.as_ptr(),
        );
    }
    let oct_packed = meshopt::encode_vertex_buffer(&oct_encoded).unwrap();
    let t0 = Instant::now();
    let oct_out = unpack(
        &Packed {
            bytes: &oct_packed,
            stride: 8,
            count: fcount,
            mode: "ATTRIBUTES",
            filter: "OCTAHEDRAL",
        },
        fcount * 8,
    )
    .unwrap();
    let unpack_oct_ms = t0.elapsed().as_secs_f64() * 1e3;

    println!(
        "lod_packed_bench tris={} weld_ms={weld_ms:.2} coarser_ms={coarser_ms:.2} (out_tris={}) pieces_ms={pieces_ms:.2} (pieces={}) unpack_v500k_ms={unpack_v_ms:.2} unpack_t110k_ms={unpack_t_ms:.2} unpack_oct200k_ms={unpack_oct_ms:.2} bytes={}/{}/{}",
        idx.len() / 3,
        coarse.len() / 3,
        pieces.all.len(),
        vout.len(),
        tout.len(),
        oct_out.len(),
    );
}
