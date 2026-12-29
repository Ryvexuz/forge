//! Release benchmark for text shaping, wrapping, steady ~2,000-glyph UI frames, and viewport scrolling.

use std::hint::black_box;
use std::time::Instant;

use text::doc::Document;
use text::draw::GlyphCache;
use text::font::{FontFace, OutlineCmd};
use text::image::CoverageBuffer;
use text::layout::{LayoutOptions, StyleSpan, layout_text};
use text::raster::{RasterCmd, rasterize_coverage};
use text::viewport::Viewport;

const REGULAR: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../assets/fonts/Inter-SemiBold.ttf");

fn fnv1a64_u32(words: &[u32]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &w in words {
        h ^= u64::from(w);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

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

    let fonts = vec![
        FontFace::from_bytes(REGULAR.to_vec(), 0).unwrap(),
        FontFace::from_bytes(BOLD.to_vec(), 0).unwrap(),
    ];

    // Realistic UI frame with ~2,000 glyphs across 40 widgets/labels (unchanged across frames,
    // exercising the same path game-ui takes every frame: glyph_index checks + layout_text + draw).
    let widgets: Vec<String> = (0..40)
        .map(|i| {
            format!("Widget #{i:02}: Settings panel entry with score 12,345 and status Ready [OK]")
        })
        .collect();
    let total_chars: usize = widgets.iter().map(|s| s.chars().count()).sum();
    assert!(total_chars >= 2000);

    let wrap_opts = LayoutOptions {
        max_width: 420.0,
        default_font_size_px: 16.0,
        ..LayoutOptions::default()
    };

    // 1. Unchanged UI frame (~2,000 glyphs): per-frame glyph_index check + layout_text + warm GlyphCache draw.
    let mut fb = vec![0xFF18_1A20_u32; 1280 * 720];
    let mut cache = GlyphCache::new(2048);
    // Warm up glyph bitmap cache as in a steady UI frame.
    for (idx, text) in widgets.iter().enumerate() {
        let mut span = StyleSpan::new(0, text.len(), 16.0, [230, 230, 235, 255]);
        span.font_id = Some(idx % 2);
        let laid = layout_text(text, &[span], &fonts, &wrap_opts).unwrap();
        cache.draw_layout_into_bgra_u32(
            &laid,
            &fonts,
            16.0,
            16.0 + (idx as f32) * 16.0,
            &mut fb,
            1280,
            720,
            [0, 0, 1280, 720],
        );
    }

    bench("ui_frame_2k_steady", filter, 8, || {
        fb.fill(0xFF18_1A20);
        let mut covered = 0_u64;
        for (idx, text) in widgets.iter().enumerate() {
            let fid = idx % 2;
            for ch in text.chars() {
                if fonts[fid].glyph_index(ch).is_some() {
                    covered += 1;
                }
            }
            let mut span = StyleSpan::new(0, text.len(), 16.0, [230, 230, 235, 255]);
            span.font_id = Some(fid);
            let laid = layout_text(text, &[span], &fonts, &wrap_opts).unwrap();
            cache.draw_layout_into_bgra_u32(
                &laid,
                &fonts,
                16.0,
                16.0 + (idx as f32) * 16.0,
                &mut fb,
                1280,
                720,
                [0, 0, 1280, 720],
            );
        }
        fnv1a64_u32(&fb) ^ covered
    });

    // 2. Pure layout_text + fallback selection on ~2,000 glyphs with wrapping (no explicit font_id).
    bench("ui_layout_2k_wrap", filter, 8, || {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for text in &widgets {
            let laid = layout_text(text, &[], &fonts, &wrap_opts).unwrap();
            for line in &laid.lines {
                for run in &line.runs {
                    for g in &run.glyphs {
                        h = h.wrapping_mul(0x0100_0000_01b3)
                            ^ u64::from(g.glyph_id)
                            ^ u64::from(g.x.to_bits());
                    }
                }
            }
        }
        h
    });

    // 3. Scrolling viewport: 60 frames scrolling through a 10,000-line seeded document.
    let doc = Document::generate_seeded(10_000, 42);
    bench("scroll_viewport_60f", filter, 3, || {
        let mut vp = Viewport::new(36, 16.0);
        let mut buf = CoverageBuffer::new(1280, 720);
        let mut h = 0_u64;
        for frame in 0..60 {
            let top = frame * 12;
            let stats = vp.render_frame(&doc, &fonts, top, &mut buf, false).unwrap();
            h ^= (stats.lines_shaped_now as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            if frame == 59 {
                h ^= fnv1a64(&buf.data);
            }
        }
        h
    });

    // 4. Cold glyph outline + coverage rasterization for 128 ASCII+Latin glyphs at 24px.
    let sample_gids: Vec<u16> = (33_u32..161)
        .filter_map(|cp| char::from_u32(cp).and_then(|c| fonts[0].glyph_index(c)))
        .collect();
    bench("glyph_raster_128", filter, 10, || {
        let scale = 24.0 / (fonts[0].units_per_em() as f32);
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for &gid in &sample_gids {
            if let Some(outline) = fonts[0].outline_glyph(gid) {
                let cmds: Vec<RasterCmd> = outline
                    .into_iter()
                    .map(|c| match c {
                        OutlineCmd::MoveTo(x, y) => {
                            RasterCmd::MoveTo(x * scale + 2.0, 24.0 - y * scale)
                        }
                        OutlineCmd::LineTo(x, y) => {
                            RasterCmd::LineTo(x * scale + 2.0, 24.0 - y * scale)
                        }
                        OutlineCmd::QuadTo(x1, y1, x2, y2) => RasterCmd::QuadTo(
                            x1 * scale + 2.0,
                            24.0 - y1 * scale,
                            x2 * scale + 2.0,
                            24.0 - y2 * scale,
                        ),
                        OutlineCmd::CubicTo(x1, y1, x2, y2, x3, y3) => RasterCmd::CubicTo(
                            x1 * scale + 2.0,
                            24.0 - y1 * scale,
                            x2 * scale + 2.0,
                            24.0 - y2 * scale,
                            x3 * scale + 2.0,
                            24.0 - y3 * scale,
                        ),
                        OutlineCmd::Close => RasterCmd::Close,
                    })
                    .collect();
                let cov = rasterize_coverage(&cmds, 28, 32);
                h ^= fnv1a64(&cov);
            }
        }
        h
    });
}
