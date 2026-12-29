//! Chroma keyer (screen-matte extraction + linear spill suppression).

use threads::Pool;
use threads::prelude::*;

use crate::image::ImageRgba;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromaKeyParams {
    pub screen_rgb: [f32; 3],
    pub tolerance_low: f32,
    pub tolerance_high: f32,
    pub spill_suppress: f32,
}

impl Default for ChromaKeyParams {
    fn default() -> Self {
        Self {
            screen_rgb: [0.05, 0.85, 0.12],
            tolerance_low: 0.18,
            tolerance_high: 0.42,
            spill_suppress: 0.85,
        }
    }
}

#[inline]
#[must_use]
pub fn chroma_key_pixel(p: [f32; 4], params: &ChromaKeyParams) -> [f32; 4] {
    let denom = (params.tolerance_high - params.tolerance_low).max(1e-5);
    // Greenness metric vs max(R, B) + euclidean screen chroma proximity
    let dr = p[0] - params.screen_rgb[0];
    let dg = p[1] - params.screen_rgb[1];
    let db = p[2] - params.screen_rgb[2];
    let dist = (dr * dr + dg * dg + db * db).sqrt();
    let raw_alpha = ((dist - params.tolerance_low) / denom).clamp(0.0, 1.0);
    let alpha = raw_alpha * raw_alpha * (3.0 - 2.0 * raw_alpha);

    // Spill suppression caps excess screen green to avg(R, B) proportional to spill_suppress
    let rb_limit = 0.5 * (p[0] + p[2]);
    let g = if p[1] > rb_limit {
        let excess = p[1] - rb_limit;
        p[1] - excess * params.spill_suppress.clamp(0.0, 1.0)
    } else {
        p[1]
    };
    [
        p[0].clamp(0.0, 1.0),
        g.clamp(0.0, 1.0),
        p[2].clamp(0.0, 1.0),
        (p[3] * alpha).clamp(0.0, 1.0),
    ]
}

#[must_use]
pub fn apply_chroma_key(img: &ImageRgba, params: &ChromaKeyParams) -> ImageRgba {
    apply_chroma_key_slice(img.width, img.height, &img.pixels, params)
}

pub(crate) fn apply_chroma_key_slice(
    width: usize,
    height: usize,
    src_pixels: &[[f32; 4]],
    params: &ChromaKeyParams,
) -> ImageRgba {
    let mut pixels = vec![[0.0_f32; 4]; src_pixels.len()];
    if src_pixels.len() >= 16_384 {
        Pool::shared().run(|| {
            pixels
                .par_chunks_mut(4096)
                .zip(src_pixels.par_chunks(4096))
                .for_each(|(dst, src)| {
                    for (d, &p) in dst.iter_mut().zip(src) {
                        *d = chroma_key_pixel(p, params);
                    }
                });
        });
    } else {
        for (d, &p) in pixels.iter_mut().zip(src_pixels) {
            *d = chroma_key_pixel(p, params);
        }
    }
    ImageRgba {
        width,
        height,
        pixels,
    }
}
