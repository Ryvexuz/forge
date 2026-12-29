//! Release benchmark for `picture-blocks` and `mediaio` picture loading paths.
//! Build in a lane, then run under `quiet.sh`:
//!   blocks_bench [filter]

use mediaio::image::{ColorTag, Image, SampleFormat};
use mediaio::jpeg::{ChromaSubsampling, JpegEncodeOptions, decode_jpeg, encode_jpeg};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png, encode_png, encode_png_raw};
use picture_blocks::read::{Blocks, Layout, Stored};
use picture_blocks::{Care, File, Kind, pack, pack_light, smaller};
use std::hint::black_box;
use std::time::Instant;

const UASTC_SAMPLE: &[u8] = include_bytes!("../tests/media/Rib_N.ktx2");
const ETC1S_SAMPLE: &[u8] = include_bytes!("../tests/media/Dot_C.ktx2");

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn make_surface(w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0_u8; (w as usize) * (h as usize) * 4];
    let mut s = 0x1234_5678_u32;
    for y in 0..h as usize {
        let fy = y as f32;
        for x in 0..w as usize {
            let fx = x as f32;
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let grain = ((s >> 24) as f32) * (1.0 / 255.0) - 0.5;
            let r = 40.0 + ((fx * 0.017 + fy * 0.011).sin() * 0.5 + 0.5) * 160.0 + grain * 18.0;
            let g = 35.0 + ((fx * 0.013 + fy * 0.019).cos() * 0.5 + 0.5) * 165.0 + grain * 14.0;
            let b = 45.0 + ((fx * 0.023 - fy * 0.009).sin() * 0.5 + 0.5) * 150.0 + grain * 16.0;
            let a = if (x ^ y) & 63 == 0 { 180 } else { 255 };
            let off = (y * w as usize + x) * 4;
            out[off] = r.clamp(0.0, 255.0) as u8;
            out[off + 1] = g.clamp(0.0, 255.0) as u8;
            out[off + 2] = b.clamp(0.0, 255.0) as u8;
            out[off + 3] = a;
        }
    }
    out
}

fn make_normals(w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0_u8; (w as usize) * (h as usize) * 4];
    for y in 0..h as usize {
        let fy = y as f32;
        for x in 0..w as usize {
            let fx = x as f32;
            let nx = (fx * 0.05).sin() * 0.55;
            let ny = (fy * 0.043).cos() * 0.55;
            let nz = (1.0 - nx * nx - ny * ny).max(0.05).sqrt();
            let off = (y * w as usize + x) * 4;
            out[off] = (nx * 110.0 + 128.5) as u8;
            out[off + 1] = (ny * 110.0 + 128.5) as u8;
            out[off + 2] = (nz * 110.0 + 128.5) as u8;
            out[off + 3] = 255;
        }
    }
    out
}

fn make_sky(w: u32, h: u32) -> Vec<[f32; 3]> {
    let mut out = Vec::with_capacity((w as usize) * (h as usize));
    for y in 0..h as usize {
        let down = y as f32 / h as f32;
        for x in 0..w as usize {
            let dx = x as f32 - w as f32 * 0.7;
            let dy = y as f32 - h as f32 * 0.3;
            let sun = 4000.0 * (-(dx * dx + dy * dy) / 1800.0).exp();
            out.push([
                0.05 + down * 0.4 + sun,
                0.10 + down * 0.35 + sun * 0.9,
                0.45 + down * 0.15 + sun * 0.7,
            ]);
        }
    }
    out
}

fn build_ktx2_raw(format: u32, width: u32, height: u32, levels: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"\xabKTX 20\xbb\r\n\x1a\n".to_vec();
    for n in [format, 1, width, height, 0, 0, 1, levels.len() as u32, 0] {
        out.extend(n.to_le_bytes());
    }
    out.resize(80, 0);
    let mut at = 80 + levels.len() * 24;
    for level in levels {
        for n in [at, level.len(), level.len()] {
            out.extend((n as u64).to_le_bytes());
        }
        at += level.len();
    }
    for level in levels {
        out.extend(level);
    }
    out
}

fn build_uastc_512() -> Vec<u8> {
    // Extract level-0 raw UASTC blocks from Rib_N.ktx2 (32x32, zstd-compressed) via File::open check
    // and decompress its first level so we can tile valid UASTC blocks into a 512x512 uncompressed KTX2.
    let dfd_off = u32::from_le_bytes(UASTC_SAMPLE[48..52].try_into().unwrap()) as usize;
    let dfd_len = u32::from_le_bytes(UASTC_SAMPLE[52..56].try_into().unwrap()) as usize;
    let l0_off = u64::from_le_bytes(UASTC_SAMPLE[80..88].try_into().unwrap()) as usize;
    let l0_len = u64::from_le_bytes(UASTC_SAMPLE[88..96].try_into().unwrap()) as usize;
    let l0_raw_len = u64::from_le_bytes(UASTC_SAMPLE[96..104].try_into().unwrap()) as usize;
    let mut dec =
        ruzstd::decoding::StreamingDecoder::new(&UASTC_SAMPLE[l0_off..l0_off + l0_len]).unwrap();
    let mut l0_blocks = vec![0_u8; l0_raw_len];
    std::io::Read::read_exact(&mut dec, &mut l0_blocks).unwrap();

    let side = 512_u32;
    let count = side.ilog2() + 1;
    let mut levels = Vec::with_capacity(count as usize);
    for lvl in 0..count {
        let s = (side >> lvl).max(1) as usize;
        let bytes = s.div_ceil(4) * s.div_ceil(4) * 16;
        let mut data = Vec::with_capacity(bytes);
        while data.len() < bytes {
            let take = (bytes - data.len()).min(l0_blocks.len());
            data.extend_from_slice(&l0_blocks[..take]);
        }
        levels.push(data);
    }
    let mut out = b"\xabKTX 20\xbb\r\n\x1a\n".to_vec();
    for n in [0_u32, 1, side, side, 0, 0, 1, count, 0] {
        out.extend(n.to_le_bytes());
    }
    out.resize(80, 0);
    let dfd_pos = 80 + levels.len() * 24;
    out[48..52].copy_from_slice(&(dfd_pos as u32).to_le_bytes());
    out[52..56].copy_from_slice(&(dfd_len as u32).to_le_bytes());
    let mut at = dfd_pos + dfd_len;
    for level in &levels {
        for n in [at, level.len(), level.len()] {
            out.extend((n as u64).to_le_bytes());
        }
        at += level.len();
    }
    out.extend_from_slice(&UASTC_SAMPLE[dfd_off..dfd_off + dfd_len]);
    for level in &levels {
        out.extend(level);
    }
    out
}

fn bench(name: &str, filter: Option<&str>, iters: usize, mut f: impl FnMut() -> u64) {
    if let Some(pat) = filter
        && !name.contains(pat)
    {
        return;
    }
    // Warmup once
    let mut chk = f();
    let t0 = Instant::now();
    for _ in 0..iters {
        chk ^= black_box(f());
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
    println!("{name:<28} {ms:8.2} ms  chk={chk:016x}");
}

fn main() {
    let filter = std::env::args().nth(1);
    let f = filter.as_deref();

    let rgba_2k = make_surface(2048, 2048);
    let rgba_1k = make_surface(1024, 1024);
    let norm_2k = make_normals(2048, 2048);
    let sky_2k = make_sky(2048, 1024);

    bench("smaller_color_2k", f, 3, || {
        let (_, _, out) = smaller((2048, 2048), &rgba_2k, 256, Kind::Color).unwrap();
        fnv1a(&out)
    });
    bench("smaller_numbers_2k", f, 5, || {
        let (_, _, out) = smaller((2048, 2048), &rgba_2k, 256, Kind::Numbers).unwrap();
        fnv1a(&out)
    });
    bench("pack_color_quick_1k", f, 2, || {
        let p = pack(1024, 1024, &rgba_1k, Kind::Color, Care::Quick);
        fnv1a(&p.levels[0])
    });
    bench("pack_numbers_quick_1k", f, 2, || {
        let p = pack(1024, 1024, &rgba_1k, Kind::Numbers, Care::Quick);
        fnv1a(&p.levels[0])
    });
    bench("pack_single_good_2k", f, 2, || {
        let p = pack(2048, 2048, &rgba_2k, Kind::Single, Care::Good);
        fnv1a(&p.levels[0])
    });
    bench("pack_single_quick_2k", f, 3, || {
        let p = pack(2048, 2048, &rgba_2k, Kind::Single, Care::Quick);
        fnv1a(&p.levels[0])
    });
    bench("pack_relief_good_2k", f, 2, || {
        let p = pack(2048, 2048, &norm_2k, Kind::Relief, Care::Good);
        fnv1a(&p.levels[0])
    });
    bench("pack_relief_quick_2k", f, 3, || {
        let p = pack(2048, 2048, &norm_2k, Kind::Relief, Care::Quick);
        fnv1a(&p.levels[0])
    });
    bench("pack_light_2k", f, 2, || {
        let p = pack_light(2048, 1024, &sky_2k);
        fnv1a(&p.levels[0])
    });

    // Block decoding benchmarks
    let bc7_1k = pack(1024, 1024, &rgba_1k, Kind::Color, Care::Quick);
    let bc5_1k = pack(
        1024,
        1024,
        &make_normals(1024, 1024),
        Kind::Relief,
        Care::Quick,
    );
    let bc4_1k = pack(1024, 1024, &rgba_1k, Kind::Single, Care::Quick);

    bench("read_bc7_1k", f, 3, || {
        let stored = Stored {
            size: [1024, 1024],
            layout: Layout::Blocks(Blocks::Bc7),
            at: 0..bc7_1k.levels[0].len(),
        };
        let mut sum = 0.0_f64;
        stored
            .rows(&bc7_1k.levels[0], |row| {
                sum += f64::from(row[0][0]) + f64::from(row[row.len() - 1][3]);
            })
            .unwrap();
        sum.to_bits()
    });
    bench("read_bc5_1k", f, 5, || {
        let stored = Stored {
            size: [1024, 1024],
            layout: Layout::Blocks(Blocks::Bc5 { signed: false }),
            at: 0..bc5_1k.levels[0].len(),
        };
        let mut sum = 0.0_f64;
        stored
            .rows(&bc5_1k.levels[0], |row| {
                sum += f64::from(row[0][0]) + f64::from(row[row.len() - 1][2]);
            })
            .unwrap();
        sum.to_bits()
    });
    bench("read_bc4_1k", f, 5, || {
        let stored = Stored {
            size: [1024, 1024],
            layout: Layout::Blocks(Blocks::Bc4 { signed: false }),
            at: 0..bc4_1k.levels[0].len(),
        };
        let mut sum = 0.0_f64;
        stored
            .rows(&bc4_1k.levels[0], |row| {
                sum += f64::from(row[0][0]) + f64::from(row[row.len() - 1][0]);
            })
            .unwrap();
        sum.to_bits()
    });

    let ktx2_bc7 = build_ktx2_raw(145, 1024, 1024, &bc7_1k.levels);
    bench("ktx2_bc7_pixels_1k", f, 3, || {
        let file = File::open(ktx2_bc7.clone()).unwrap();
        let (_, _, rgba) = file.pixels(1024, Kind::Color).unwrap();
        fnv1a(&rgba)
    });

    let uastc_512 = build_uastc_512();
    bench("ktx2_uastc_ready_512", f, 3, || {
        let file = File::open(uastc_512.clone()).unwrap();
        let ready = file.ready(512).unwrap().unwrap();
        fnv1a(&ready.levels[0])
    });
    bench("ktx2_uastc_pixels_512", f, 3, || {
        let file = File::open(uastc_512.clone()).unwrap();
        let (_, _, rgba) = file.pixels(512, Kind::Color).unwrap();
        fnv1a(&rgba)
    });
    bench("ktx2_etc1s_ready", f, 15, || {
        let file = File::open(ETC1S_SAMPLE.to_vec()).unwrap();
        let ready = file.ready(128).unwrap().unwrap();
        fnv1a(&ready.levels[0])
    });

    // Mediaio PNG / JPEG benchmarks
    let limits = DecodeLimits::standard_4k();
    let img_2k_rgba = Image::new(
        2048,
        2048,
        4,
        SampleFormat::U8,
        ColorTag::Srgb,
        rgba_2k.clone(),
    )
    .unwrap();
    let png_2k_rgba = encode_png(&img_2k_rgba).unwrap();
    bench("png_decode_2k_rgba", f, 3, || {
        let img = decode_png(&png_2k_rgba, &limits).unwrap();
        fnv1a(&img.data)
    });

    let palette: Vec<u8> = (0..=255_u8)
        .flat_map(|i| [i, i.wrapping_mul(3), 255 - i])
        .collect();
    let trns: Vec<u8> = (0..=255_u8)
        .map(|i| if i < 16 { 128 } else { 255 })
        .collect();
    let idx_data: Vec<u8> = (0..2048 * 2048_usize)
        .map(|i| (i * 7 + (i >> 11) * 13) as u8)
        .collect();
    let png_2k_idx = encode_png_raw(
        2048,
        2048,
        8,
        &PngColorType::Indexed {
            palette_rgb: palette,
            trns_alpha: Some(trns),
        },
        &idx_data,
    )
    .unwrap();
    bench("png_decode_2k_indexed", f, 4, || {
        let img = decode_png(&png_2k_idx, &limits).unwrap();
        fnv1a(&img.data)
    });

    let u16_data: Vec<u8> = rgba_1k
        .iter()
        .flat_map(|&b| (u16::from(b) * 257).to_le_bytes())
        .collect();
    let img_1k_u16 =
        Image::new(1024, 1024, 4, SampleFormat::U16, ColorTag::Srgb, u16_data).unwrap();
    let png_1k_u16 = encode_png(&img_1k_u16).unwrap();
    bench("png_decode_1k_u16", f, 3, || {
        let img = decode_png(&png_1k_u16, &limits).unwrap();
        fnv1a(&img.data)
    });

    let rgb_2k: Vec<u8> = rgba_2k
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let img_2k_rgb = Image::new(2048, 2048, 3, SampleFormat::U8, ColorTag::Srgb, rgb_2k).unwrap();
    let jpg_2k = encode_jpeg(
        &img_2k_rgb,
        JpegEncodeOptions {
            quality: 90,
            subsampling: ChromaSubsampling::Yuv420,
        },
    )
    .unwrap();
    bench("jpeg_decode_2k", f, 5, || {
        let img = decode_jpeg(&jpg_2k, &limits).unwrap();
        fnv1a(&img.data)
    });
}
