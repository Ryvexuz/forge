//! Release benchmark for color transfer functions, 3D LUT evaluation/parsing, and ICC transforms.

use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

use color::icc::{RenderingIntent, builtin_srgb_icc};
use color::icc_transform::{IccTransform, builtin_adobe_rgb_icc};
use color::linear::linear_to_srgb_u8;
use color::ocio::Lut3D;
use color::ocio_lut::{BakedLut3D, LutDomain, srgb_rgba8_to_linear_rgba32f};

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn bench(name: &str, filter: Option<&str>, iters: usize, mut f: impl FnMut() -> u64) {
    if let Some(pat) = filter
        && !name.contains(pat)
    {
        return;
    }
    let chk = black_box(f());
    let t0 = Instant::now();
    for _ in 0..iters {
        black_box(f());
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0 / (iters as f64);
    println!("{name:<28} {ms:8.3} ms  chk={chk:016x}");
}

fn main() {
    let filter = std::env::args().nth(1);
    let filter = filter.as_deref();

    // 1M linear RGBA32F pixels (1024x1024)
    let n_1k = 1024 * 1024;
    let linear_1k: Vec<[f32; 4]> = (0..n_1k)
        .map(|i| {
            let x = (i & 1023) as f32 / 1023.0;
            let y = (i >> 10) as f32 / 1023.0;
            [
                x * x,
                y * y * 0.8 + 0.001,
                ((x + y) * 0.5).powi(3),
                ((i * 17) & 255) as f32 / 255.0,
            ]
        })
        .collect();

    bench("linear_to_srgb_u8_1m", filter, 8, || {
        let mut out = vec![0_u8; n_1k * 4];
        for (px, dst) in linear_1k.iter().zip(out.as_chunks_mut::<4>().0) {
            dst[0] = linear_to_srgb_u8(px[0]);
            dst[1] = linear_to_srgb_u8(px[1]);
            dst[2] = linear_to_srgb_u8(px[2]);
            dst[3] = (px[3].clamp(0.0, 1.0) * 255.0).round() as u8;
        }
        fnv1a64(&out)
    });

    // 2K RGBA8 sRGB -> linear RGBA32F
    let rgba8_2k: Vec<u8> = (0..2048 * 2048 * 4)
        .map(|i| ((i * 53 + (i >> 4) * 19) & 255) as u8)
        .collect();
    bench("srgb_rgba8_to_lin_2k", filter, 5, || {
        let out = srgb_rgba8_to_linear_rgba32f(&rgba8_2k).unwrap();
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for p in out.iter().step_by(64) {
            for &c in p {
                h ^= u64::from(c.to_bits());
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    });

    // Baked 33^3 HDR Log2Shaper 3D LUT applied to 1024x1024 HDR pixels
    let sz = 33_usize;
    let mut lut_data = Vec::with_capacity(sz * sz * sz);
    for b in 0..sz {
        for g in 0..sz {
            for r in 0..sz {
                let rf = r as f32 / (sz - 1) as f32;
                let gf = g as f32 / (sz - 1) as f32;
                let bf = b as f32 / (sz - 1) as f32;
                lut_data.push([
                    (rf * 0.9 + gf * 0.08 + 0.01).clamp(0.0, 1.0),
                    (gf * 0.92 + bf * 0.06).clamp(0.0, 1.0),
                    (bf * 0.88 + rf * 0.1).clamp(0.0, 1.0),
                    1.0,
                ]);
            }
        }
    }
    let baked = BakedLut3D {
        size: sz as u32,
        domain: LutDomain::aces_hdr_default(),
        data: lut_data,
    };
    let hdr_1k: Vec<[f32; 4]> = linear_1k
        .iter()
        .map(|p| [p[0] * 12.0, p[1] * 8.0, p[2] * 4.0, p[3]])
        .collect();
    bench("baked_lut3d_hdr_1k", filter, 5, || {
        let mut buf = hdr_1k.clone();
        baked.apply_rgba_f32(&mut buf);
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for p in buf.iter().step_by(64) {
            for &c in p {
                h ^= u64::from(c.to_bits());
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    });

    // 33^3 .cube text parse
    let mut cube_text = String::with_capacity(sz * sz * sz * 30);
    let _ = writeln!(cube_text, "TITLE \"Bench33\"");
    let _ = writeln!(cube_text, "LUT_3D_SIZE {sz}");
    let _ = writeln!(cube_text, "DOMAIN_MIN 0.0 0.0 0.0");
    let _ = writeln!(cube_text, "DOMAIN_MAX 1.0 1.0 1.0");
    for b in 0..sz {
        for g in 0..sz {
            for r in 0..sz {
                let _ = writeln!(
                    cube_text,
                    "{:.6} {:.6} {:.6}",
                    r as f64 / (sz - 1) as f64,
                    g as f64 / (sz - 1) as f64,
                    b as f64 / (sz - 1) as f64
                );
            }
        }
    }
    bench("lut3d_parse_cube_33", filter, 8, || {
        let lut = Lut3D::parse_cube(&cube_text).unwrap();
        let mut h = lut.data.len() as u64;
        for p in lut.data.iter().step_by(37) {
            h = h.wrapping_mul(0x0100_0000_01b3) ^ p[0].to_bits() ^ p[1].to_bits() ^ p[2].to_bits();
        }
        h
    });

    // ICC matrix+TRC transform on 512x512 RGBA32F
    let icc_xform = IccTransform::compile(
        &builtin_srgb_icc(),
        &builtin_adobe_rgb_icc(),
        RenderingIntent::RelativeColorimetric,
    )
    .unwrap();
    let srgb_512: Vec<[f32; 4]> = linear_1k[..512 * 512].to_vec();
    bench("icc_transform_512", filter, 5, || {
        let mut buf = srgb_512.clone();
        icc_xform.apply_rgba_f32_slice(&mut buf);
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for p in buf.iter().step_by(32) {
            for &c in p {
                h ^= u64::from(c.to_bits());
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    });
}
