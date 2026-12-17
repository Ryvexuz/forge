//! Alpha-over compositing helpers for `mediaio::video::VideoFrame` and RGBA8 buffers.

use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use mediaio::video::VideoFrame;
use mediaio::yuv::{rgb_to_yuv_bt709_limited, yuv_bt709_limited_pixel};

use crate::scene::SceneError;

fn composite_rgba_over_video_frame_impl(
    rgba: &[u8],
    width: u32,
    height: u32,
    premultiplied: bool,
    frame: &mut VideoFrame,
) -> Result<(), SceneError> {
    if !frame.is_valid_layout() {
        return Err(SceneError::InvalidVideoFrame);
    }
    if width == 0 || height == 0 || frame.width != width || frame.height != height {
        return Err(SceneError::InvalidDimensions);
    }
    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(SceneError::InvalidDimensions)?;
    if rgba.len() != expected_len {
        return Err(SceneError::InvalidDimensions);
    }

    let w = width as usize;
    let h = height as usize;
    let (cw, ch) = VideoFrame::chroma_dimensions(width, height);
    let cw = cw as usize;
    let ch = ch as usize;

    for cy in 0..ch {
        let y0 = cy * 2;
        let y_end = (y0 + 2).min(h);
        for cx in 0..cw {
            let x0 = cx * 2;
            let x_end = (x0 + 2).min(w);

            // Fast path: preserve background bit-for-bit when every pixel in this 2x2 cell is transparent.
            let mut any_alpha = false;
            for py in y0..y_end {
                for px in x0..x_end {
                    let off = (py * w + px) * 4;
                    if rgba[off + 3] != 0 {
                        any_alpha = true;
                        break;
                    }
                }
                if any_alpha {
                    break;
                }
            }
            if !any_alpha {
                continue;
            }

            let cell = cy * cw + cx;
            let orig_u = frame.u[cell];
            let orig_v = frame.v[cell];
            let mut cb_sum = 0_u32;
            let mut cr_sum = 0_u32;
            let mut count = 0_u32;

            for py in y0..y_end {
                for px in x0..x_end {
                    count += 1;
                    let idx = py * w + px;
                    let off = idx * 4;
                    let pa = rgba[off + 3];
                    if pa == 0 {
                        cb_sum += u32::from(orig_u);
                        cr_sum += u32::from(orig_v);
                        continue;
                    }

                    let alpha = f32::from(pa) / 255.0;
                    let (sr, sg, sb) = if premultiplied {
                        let inv_a = 1.0 / f32::from(pa);
                        (
                            (f32::from(rgba[off]) * inv_a).clamp(0.0, 1.0),
                            (f32::from(rgba[off + 1]) * inv_a).clamp(0.0, 1.0),
                            (f32::from(rgba[off + 2]) * inv_a).clamp(0.0, 1.0),
                        )
                    } else {
                        (
                            f32::from(rgba[off]) / 255.0,
                            f32::from(rgba[off + 1]) / 255.0,
                            f32::from(rgba[off + 2]) / 255.0,
                        )
                    };

                    let bg = yuv_bt709_limited_pixel(frame.y[idx], orig_u, orig_v);
                    let inv = 1.0 - alpha;
                    let out_r = linear_to_srgb_u8(
                        srgb_to_linear_f32(f32::from(bg[0]) / 255.0) * inv
                            + srgb_to_linear_f32(sr) * alpha,
                    );
                    let out_g = linear_to_srgb_u8(
                        srgb_to_linear_f32(f32::from(bg[1]) / 255.0) * inv
                            + srgb_to_linear_f32(sg) * alpha,
                    );
                    let out_b = linear_to_srgb_u8(
                        srgb_to_linear_f32(f32::from(bg[2]) / 255.0) * inv
                            + srgb_to_linear_f32(sb) * alpha,
                    );
                    let (luma, cb, cr) = rgb_to_yuv_bt709_limited(out_r, out_g, out_b);
                    frame.y[idx] = luma;
                    cb_sum += u32::from(cb);
                    cr_sum += u32::from(cr);
                }
            }

            frame.u[cell] = ((cb_sum + count / 2) / count) as u8;
            frame.v[cell] = ((cr_sum + count / 2) / count) as u8;
        }
    }

    Ok(())
}

/// Composites a premultiplied sRGB8 RGBA overlay over a BT.709 limited-range YUV 4:2:0 `VideoFrame`.
///
/// Leaves all pixels where foreground alpha is 0 untouched and preserves `frame.pts`.
pub fn composite_premultiplied_rgba_over_video_frame(
    rgba_premul: &[u8],
    width: u32,
    height: u32,
    frame: &mut VideoFrame,
) -> Result<(), SceneError> {
    composite_rgba_over_video_frame_impl(rgba_premul, width, height, true, frame)
}

/// Composites a straight sRGB8 RGBA overlay over a BT.709 limited-range YUV 4:2:0 `VideoFrame`.
///
/// Leaves all pixels where foreground alpha is 0 untouched and preserves `frame.pts`.
pub fn composite_straight_rgba_over_video_frame(
    rgba: &[u8],
    width: u32,
    height: u32,
    frame: &mut VideoFrame,
) -> Result<(), SceneError> {
    composite_rgba_over_video_frame_impl(rgba, width, height, false, frame)
}

/// Porter-Duff Source-Over compositing of premultiplied RGBA8 foreground over straight RGBA8 background.
pub fn alpha_over_rgba8(
    bg_straight: &[[u8; 4]],
    fg_premul: &[[u8; 4]],
) -> Result<Vec<[u8; 4]>, SceneError> {
    if bg_straight.len() != fg_premul.len() {
        return Err(SceneError::InvalidDimensions);
    }
    let mut out = Vec::with_capacity(bg_straight.len());
    for (&bg, &fg) in bg_straight.iter().zip(fg_premul.iter()) {
        if fg[3] == 0 {
            out.push(bg);
            continue;
        }
        let fa = f64::from(fg[3]) / 255.0;
        let ba = f64::from(bg[3]) / 255.0;
        let out_a = fa + ba * (1.0 - fa);
        if out_a <= 1e-12 {
            out.push([0, 0, 0, 0]);
            continue;
        }
        let inv = 1.0 - fa;
        let mut px = [0_u8; 4];
        for c in 0..3 {
            let fg_p = f64::from(fg[c]) / 255.0;
            let bg_p = (f64::from(bg[c]) / 255.0) * ba;
            let straight = ((fg_p + bg_p * inv) / out_a).clamp(0.0, 1.0);
            px[c] = (straight * 255.0).round() as u8;
        }
        px[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
        out.push(px);
    }
    Ok(out)
}
