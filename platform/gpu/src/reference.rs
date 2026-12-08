//! Pure std CPU references, FNV-1a hashing, PPM writer, and parity comparison helpers.

use bytemuck::{Pod, Zeroable};
use std::io::Write;
use std::path::Path;

pub const COMPUTE_INT_COUNT: usize = 1_048_576;
pub const MATMUL_DIM: usize = 256;
pub const RENDER_SIZE: u32 = 256;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct TriVertex {
    pub pos: [f32; 3],
    pub color: [f32; 4],
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn generate_u32_input(n: usize) -> Vec<u32> {
    let mut state: u32 = 0x1234_5678;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        out.push(state & 0x0000_00ff);
    }
    out
}

/// CPU reference matching `shaders/prefix_sum.wgsl`:
/// workgroup-size-256 inclusive prefix sums + 16-bucket low-4-bit histogram.
pub fn cpu_prefix_sum_histogram(input: &[u32]) -> (Vec<u32>, [u32; 16]) {
    let mut out = Vec::with_capacity(input.len());
    let mut hist = [0_u32; 16];
    for chunk in input.chunks(256) {
        let mut acc = 0_u32;
        for &v in chunk {
            acc = acc.wrapping_add(v);
            out.push(acc);
            hist[(v & 15) as usize] += 1;
        }
    }
    (out, hist)
}

pub fn generate_mat_pair(dim: usize) -> (Vec<f32>, Vec<f32>) {
    let mut state: u32 = 0x9e37_79b9;
    let mut next_f32 = || -> f32 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        0.1 + (((state & 0xffff) as f32) / 65535.0) * 0.9
    };
    let len = dim * dim;
    let a: Vec<f32> = (0..len).map(|_| next_f32()).collect();
    let b: Vec<f32> = (0..len).map(|_| next_f32()).collect();
    (a, b)
}

/// High-precision f64-accumulated CPU reference matrix multiply rounded to f32.
pub fn cpu_matmul_256(a: &[f32], b: &[f32], dim: usize) -> Vec<f32> {
    let mut c = vec![0.0_f32; dim * dim];
    for row in 0..dim {
        for col in 0..dim {
            let mut sum = 0.0_f64;
            for k in 0..dim {
                sum += (a[row * dim + k] as f64) * (b[k * dim + col] as f64);
            }
            c[row * dim + col] = sum as f32;
        }
    }
    c
}

pub fn fixed_12_triangles() -> Vec<TriVertex> {
    let palette: [[f32; 4]; 12] = [
        [0.9, 0.2, 0.2, 1.0],
        [0.2, 0.8, 0.2, 1.0],
        [0.2, 0.3, 0.9, 1.0],
        [0.9, 0.8, 0.1, 1.0],
        [0.8, 0.2, 0.8, 1.0],
        [0.1, 0.8, 0.8, 1.0],
        [0.9, 0.5, 0.2, 1.0],
        [0.5, 0.9, 0.3, 1.0],
        [0.3, 0.6, 0.9, 1.0],
        [0.9, 0.4, 0.6, 1.0],
        [0.6, 0.4, 0.9, 1.0],
        [0.8, 0.8, 0.8, 1.0],
    ];
    let mut verts = Vec::with_capacity(36);
    for (i, &color) in palette.iter().enumerate() {
        let fi = i as f32;
        let cx = -0.65 + (i % 4) as f32 * 0.43;
        let cy = -0.55 + (i / 4) as f32 * 0.55;
        let z = 0.2 + fi * 0.05;
        let r = 0.28;
        verts.push(TriVertex { pos: [cx, cy + r, z], color });
        verts.push(TriVertex { pos: [cx - r * 0.9, cy - r * 0.7, z], color });
        verts.push(TriVertex { pos: [cx + r * 0.9, cy - r * 0.7, z], color });
    }
    verts
}

/// CPU pixel-center reference rasterizer for `fixed_12_triangles` (NDC [-1, 1], depth [0, 1], Less).
pub fn cpu_raster_triangles(size: u32, verts: &[TriVertex]) -> Vec<u8> {
    let w = size as usize;
    let h = size as usize;
    let mut rgba = vec![0_u8; w * h * 4];
    // Clear RGBA8 = (16, 20, 28, 255), depth = 1.0.
    for px in rgba.as_chunks_mut::<4>().0 {
        px[0] = 16;
        px[1] = 20;
        px[2] = 28;
        px[3] = 255;
    }
    let mut depth = vec![1.0_f32; w * h];

    let to_screen = |ndc: [f32; 3]| -> [f32; 3] {
        let sx = (ndc[0] * 0.5 + 0.5) * (w as f32);
        let sy = (0.5 - ndc[1] * 0.5) * (h as f32);
        [sx, sy, ndc[2]]
    };

    let edge = |ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32| -> f32 {
        (px - ax) * (by - ay) - (py - ay) * (bx - ax)
    };

    for tri in verts.as_chunks::<3>().0 {
        let a = to_screen(tri[0].pos);
        let b = to_screen(tri[1].pos);
        let c = to_screen(tri[2].pos);
        let area = edge(a[0], a[1], b[0], b[1], c[0], c[1]);
        if area.abs() <= 1e-8 {
            continue;
        }
        let sign = if area > 0.0 { 1.0 } else { -1.0 };

        let min_x = a[0].min(b[0]).min(c[0]).floor().max(0.0) as usize;
        let max_x = a[0].max(b[0]).max(c[0]).ceil().min((w - 1) as f32) as usize;
        let min_y = a[1].min(b[1]).min(c[1]).floor().max(0.0) as usize;
        let max_y = a[1].max(b[1]).max(c[1]).ceil().min((h - 1) as f32) as usize;

        for py_i in min_y..=max_y {
            for px_i in min_x..=max_x {
                let px = px_i as f32 + 0.5;
                let py = py_i as f32 + 0.5;
                let w0 = edge(b[0], b[1], c[0], c[1], px, py) * sign;
                let w1 = edge(c[0], c[1], a[0], a[1], px, py) * sign;
                let w2 = edge(a[0], a[1], b[0], b[1], px, py) * sign;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let inv = 1.0 / (area * sign);
                    let l0 = w0 * inv;
                    let l1 = w1 * inv;
                    let l2 = w2 * inv;
                    let z = l0 * a[2] + l1 * b[2] + l2 * c[2];
                    let idx = py_i * w + px_i;
                    if z < depth[idx] {
                        depth[idx] = z;
                        for ch in 0..4 {
                            let val = (l0 * tri[0].color[ch]
                                + l1 * tri[1].color[ch]
                                + l2 * tri[2].color[ch])
                                .clamp(0.0, 1.0);
                            rgba[idx * 4 + ch] = (val * 255.0).round() as u8;
                        }
                    }
                }
            }
        }
    }
    rgba
}

pub fn ulp_diff_f32(a: f32, b: f32) -> u32 {
    if a == b {
        return 0;
    }
    if a.is_nan() || b.is_nan() {
        return u32::MAX;
    }
    let to_ordered = |v: f32| -> i32 {
        let bits = v.to_bits() as i32;
        if bits < 0 {
            i32::MIN.wrapping_sub(bits)
        } else {
            bits
        }
    };
    to_ordered(a).abs_diff(to_ordered(b))
}

pub fn max_ulp_diff(a: &[f32], b: &[f32]) -> u32 {
    a.iter().zip(b).map(|(&x, &y)| ulp_diff_f32(x, y)).max().unwrap_or(0)
}

pub fn count_u32_mismatches(a: &[u32], b: &[u32]) -> usize {
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}

pub fn compare_rgba8(a: &[u8], b: &[u8], max_diff: u8) -> (usize, u8) {
    let mut bad = 0usize;
    let mut max_seen = 0_u8;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
        let d = (0..4).map(|i| pa[i].abs_diff(pb[i])).max().unwrap_or(0);
        if d > max_seen {
            max_seen = d;
        }
        if d > max_diff {
            bad += 1;
        }
    }
    (bad, max_seen)
}

pub fn write_ppm_p6(path: &Path, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::File::create(path)?;
    writeln!(f, "P6\n{width} {height}\n255")?;
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[0..3]);
    }
    f.write_all(&rgb)
}
