//! CPU compositor tying flattening, filling, stroking, gradients, clipping, and blending together.
//!
//! ## Alpha & Compositing Maths (`Premultiplied Source-Over`)
//!
//! All [`Rgba8Image`] output pixels are **premultiplied RGBA8**:
//! - Background color `(br, bg, bb, ba)` in straight `[0, 1]` is premultiplied to
//!   `dst = (br * ba, bg * ba, bb * ba, ba)`.
//! - For each draw command, pixel `(x, y)` computes coverage `cov` in `[0, 1]`
//!   (from `raster::fill`, optionally multiplied by `clip::apply_clip` and `opacity`).
//! - The shape's [`Paint`] is sampled at pixel center `(x + 0.5, y + 0.5)` to straight
//!   `(sr, sg, sb, sa)`.
//! - Effective premultiplied source contribution is:
//!   `alpha = sa * cov`
//!   `src_premul = (sr * alpha, sg * alpha, sb * alpha, alpha)`
//! - Source-over blending onto destination `dst = (dr, dg, db, da)`:
//!   `out_r = src_premul.r + dr * (1.0 - alpha)`
//!   `out_g = src_premul.g + dg * (1.0 - alpha)`
//!   `out_b = src_premul.b + db * (1.0 - alpha)`
//!   `out_a = alpha + da * (1.0 - alpha)`
//! - Finally each channel is clamped to `[0.0, 1.0]` and quantized as `(v * 255.0).round() as u8`.

use std::collections::HashMap;
use std::fmt;

use crate::clip::apply_clip;
use crate::flatten::flatten;
use crate::geom::Matrix;
use crate::image::{Mask, Rgba8Image};
use crate::paint::{Color, Paint, PreparedPaint};
use crate::path::{FillRule, PathError};
use crate::raster::{fill, fill_rows};
use crate::scene::{DrawCmd, PaintRef, Scene};
use crate::stroke::{StrokeError, stroke};

/// Default curve flattening tolerance in destination pixels.
pub const DEFAULT_FLATTEN_TOLERANCE: f32 = 0.005;

/// Errors returned by [`render`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    InvalidDimensions,
    Path(PathError),
    Stroke(StrokeError),
    UnknownGradient(String),
    UnknownClip(String),
    Gpu(String),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "render width and height must be > 0"),
            Self::Path(e) => write!(f, "path error: {e}"),
            Self::Stroke(e) => write!(f, "stroke error: {e}"),
            Self::UnknownGradient(id) => write!(f, "unknown gradient id '{id}'"),
            Self::UnknownClip(id) => write!(f, "unknown clip id '{id}'"),
            Self::Gpu(msg) => write!(f, "GPU backend error: {msg}"),
        }
    }
}

impl std::error::Error for RenderError {}

impl From<PathError> for RenderError {
    fn from(e: PathError) -> Self {
        Self::Path(e)
    }
}

impl From<StrokeError> for RenderError {
    fn from(e: StrokeError) -> Self {
        Self::Stroke(e)
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_row(
    dst_row: &mut [[f32; 4]],
    y: u32,
    x_start: usize,
    cov_slice: &[f32],
    clip_row: Option<&[f32]>,
    paint: &PreparedPaint<'_>,
    opacity: f32,
) {
    if opacity <= 0.0 {
        return;
    }
    match *paint {
        PreparedPaint::Solid(src) => {
            if src.a <= 0.0 {
                return;
            }
            match clip_row {
                Some(cr) => {
                    for (i, &raw_cov) in cov_slice.iter().enumerate() {
                        let x = x_start + i;
                        let base_cov = (raw_cov * cr[x]).clamp(0.0, 1.0);
                        let cov = (base_cov * opacity).clamp(0.0, 1.0);
                        if cov <= 0.0 {
                            continue;
                        }
                        let alpha = (src.a * cov).clamp(0.0, 1.0);
                        if alpha <= 0.0 {
                            continue;
                        }
                        let inv = 1.0 - alpha;
                        let d = &mut dst_row[x];
                        d[0] = src.r * alpha + d[0] * inv;
                        d[1] = src.g * alpha + d[1] * inv;
                        d[2] = src.b * alpha + d[2] * inv;
                        d[3] = alpha + d[3] * inv;
                    }
                }
                None => {
                    for (i, &raw_cov) in cov_slice.iter().enumerate() {
                        let cov = (raw_cov * opacity).clamp(0.0, 1.0);
                        if cov <= 0.0 {
                            continue;
                        }
                        let alpha = (src.a * cov).clamp(0.0, 1.0);
                        if alpha <= 0.0 {
                            continue;
                        }
                        let inv = 1.0 - alpha;
                        let d = &mut dst_row[x_start + i];
                        d[0] = src.r * alpha + d[0] * inv;
                        d[1] = src.g * alpha + d[1] * inv;
                        d[2] = src.b * alpha + d[2] * inv;
                        d[3] = alpha + d[3] * inv;
                    }
                }
            }
        }
        _ => match clip_row {
            Some(cr) => {
                for (i, &raw_cov) in cov_slice.iter().enumerate() {
                    let x = x_start + i;
                    let base_cov = (raw_cov * cr[x]).clamp(0.0, 1.0);
                    let cov = (base_cov * opacity).clamp(0.0, 1.0);
                    if cov <= 0.0 {
                        continue;
                    }
                    let src = paint.sample_pixel(x as u32, y);
                    let alpha = (src.a * cov).clamp(0.0, 1.0);
                    if alpha <= 0.0 {
                        continue;
                    }
                    let inv = 1.0 - alpha;
                    let d = &mut dst_row[x];
                    d[0] = src.r * alpha + d[0] * inv;
                    d[1] = src.g * alpha + d[1] * inv;
                    d[2] = src.b * alpha + d[2] * inv;
                    d[3] = alpha + d[3] * inv;
                }
            }
            None => {
                for (i, &raw_cov) in cov_slice.iter().enumerate() {
                    let cov = (raw_cov * opacity).clamp(0.0, 1.0);
                    if cov <= 0.0 {
                        continue;
                    }
                    let x = x_start + i;
                    let src = paint.sample_pixel(x as u32, y);
                    let alpha = (src.a * cov).clamp(0.0, 1.0);
                    if alpha <= 0.0 {
                        continue;
                    }
                    let inv = 1.0 - alpha;
                    let d = &mut dst_row[x];
                    d[0] = src.r * alpha + d[0] * inv;
                    d[1] = src.g * alpha + d[1] * inv;
                    d[2] = src.b * alpha + d[2] * inv;
                    d[3] = alpha + d[3] * inv;
                }
            }
        },
    }
}

fn resolve_paint<'a>(
    paint_ref: &PaintRef,
    gradients: &'a HashMap<&'a str, &'a Paint>,
    solid_holder: &'a mut Option<Paint>,
) -> Result<&'a Paint, RenderError> {
    match paint_ref {
        PaintRef::Solid(c) => {
            *solid_holder = Some(Paint::Solid(*c));
            Ok(solid_holder.as_ref().expect("just set"))
        }
        PaintRef::Gradient(id) => gradients
            .get(id.as_str())
            .copied()
            .ok_or_else(|| RenderError::UnknownGradient(id.clone())),
    }
}

/// Renders `scene` into a `width x height` premultiplied [`Rgba8Image`].
///
/// Scales the scene uniformly to `(width, height)` only via the scene's own transforms;
/// when `width != scene.width` or `height != scene.height`, coordinates are scaled by
/// `(width / scene.width, height / scene.height)` when `scene.width > 0 && scene.height > 0`.
pub fn render(scene: &Scene, width: u32, height: u32) -> Result<Rgba8Image, RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidDimensions);
    }

    let scene_scale = if scene.width > 0
        && scene.height > 0
        && (scene.width != width || scene.height != height)
    {
        Matrix::scale(
            (width as f32) / (scene.width as f32),
            (height as f32) / (scene.height as f32),
        )
    } else {
        Matrix::IDENTITY
    };

    let mut gradients: HashMap<&str, &Paint> = HashMap::with_capacity(scene.gradients.len());
    let mut scaled_gradients: Vec<(String, Paint)> = Vec::new();
    if scene_scale == Matrix::IDENTITY {
        for g in &scene.gradients {
            gradients.insert(g.id.as_str(), &g.paint);
        }
    } else {
        scaled_gradients.reserve(scene.gradients.len());
        for g in &scene.gradients {
            let scaled = match &g.paint {
                Paint::Solid(c) => Paint::Solid(*c),
                Paint::LinearGradient {
                    x1,
                    y1,
                    x2,
                    y2,
                    spread,
                    stops,
                    transform,
                } => Paint::LinearGradient {
                    x1: *x1,
                    y1: *y1,
                    x2: *x2,
                    y2: *y2,
                    spread: *spread,
                    stops: stops.clone(),
                    transform: scene_scale.multiply(*transform),
                },
                Paint::RadialGradient {
                    cx,
                    cy,
                    r,
                    fx,
                    fy,
                    spread,
                    stops,
                    transform,
                } => Paint::RadialGradient {
                    cx: *cx,
                    cy: *cy,
                    r: *r,
                    fx: *fx,
                    fy: *fy,
                    spread: *spread,
                    stops: stops.clone(),
                    transform: scene_scale.multiply(*transform),
                },
            };
            scaled_gradients.push((g.id.clone(), scaled));
        }
        for (id, p) in &scaled_gradients {
            gradients.insert(id.as_str(), p);
        }
    }

    let mut clip_masks: HashMap<&str, Mask> = HashMap::with_capacity(scene.clips.len());
    for clip_def in &scene.clips {
        let polys = flatten(
            &clip_def.path,
            scene_scale.multiply(clip_def.transform),
            DEFAULT_FLATTEN_TOLERANCE,
        )?;
        let mut mask = fill(&polys, clip_def.fill_rule, width, height);
        if let Some(parent_id) = &clip_def.parent_clip {
            let parent = clip_masks
                .get(parent_id.as_str())
                .ok_or_else(|| RenderError::UnknownClip(parent_id.clone()))?;
            mask = apply_clip(&mask, parent);
        }
        clip_masks.insert(clip_def.id.as_str(), mask);
    }

    let bg: Color = scene.background;
    let bg_a = bg.a.clamp(0.0, 1.0);
    let init_px = [
        bg.r.clamp(0.0, 1.0) * bg_a,
        bg.g.clamp(0.0, 1.0) * bg_a,
        bg.b.clamp(0.0, 1.0) * bg_a,
        bg_a,
    ];
    let mut fb = vec![init_px; (width as usize) * (height as usize)];

    let w_usize = width as usize;
    for cmd in &scene.commands {
        match cmd {
            DrawCmd::Fill {
                paint,
                fill_rule,
                opacity,
                clip,
                transform,
                path,
                ..
            } => {
                let polys = flatten(
                    path,
                    scene_scale.multiply(*transform),
                    DEFAULT_FLATTEN_TOLERANCE,
                )?;
                let cmask = match clip {
                    Some(cid) => Some(
                        clip_masks
                            .get(cid.as_str())
                            .ok_or_else(|| RenderError::UnknownClip(cid.clone()))?,
                    ),
                    None => None,
                };
                let mut holder = None;
                let resolved = resolve_paint(paint, &gradients, &mut holder)?;
                let prepared = PreparedPaint::prepare(resolved);
                if *opacity <= 0.0 || matches!(prepared, PreparedPaint::Solid(c) if c.a <= 0.0) {
                    continue;
                }
                fill_rows(&polys, *fill_rule, width, height, |py, x_start, row_cov| {
                    let row_off = py * w_usize;
                    let clip_row = cmask.map(|m| &m.coverage[row_off..row_off + w_usize]);
                    blend_row(
                        &mut fb[row_off..row_off + w_usize],
                        py as u32,
                        x_start,
                        row_cov,
                        clip_row,
                        &prepared,
                        *opacity,
                    );
                });
            }
            DrawCmd::Stroke {
                paint,
                style,
                opacity,
                clip,
                transform,
                path,
                ..
            } => {
                let total_xform = scene_scale.multiply(*transform);
                let sx = (total_xform.a * total_xform.a + total_xform.b * total_xform.b).sqrt();
                let sy = (total_xform.c * total_xform.c + total_xform.d * total_xform.d).sqrt();
                let max_scale = sx.max(sy).max(1e-3);
                let user_tol = (DEFAULT_FLATTEN_TOLERANCE / max_scale).clamp(1e-4, 0.25);
                let user_polys = flatten(path, Matrix::IDENTITY, user_tol)?;
                let mut stroke_polys = stroke(&user_polys, *style)?;
                for poly in &mut stroke_polys {
                    for pt in &mut poly.points {
                        *pt = total_xform.apply(*pt);
                    }
                }
                let cmask = match clip {
                    Some(cid) => Some(
                        clip_masks
                            .get(cid.as_str())
                            .ok_or_else(|| RenderError::UnknownClip(cid.clone()))?,
                    ),
                    None => None,
                };
                let mut holder = None;
                let resolved = resolve_paint(paint, &gradients, &mut holder)?;
                let prepared = PreparedPaint::prepare(resolved);
                if *opacity <= 0.0 || matches!(prepared, PreparedPaint::Solid(c) if c.a <= 0.0) {
                    continue;
                }
                fill_rows(
                    &stroke_polys,
                    FillRule::NonZero,
                    width,
                    height,
                    |py, x_start, row_cov| {
                        let row_off = py * w_usize;
                        let clip_row = cmask.map(|m| &m.coverage[row_off..row_off + w_usize]);
                        blend_row(
                            &mut fb[row_off..row_off + w_usize],
                            py as u32,
                            x_start,
                            row_cov,
                            clip_row,
                            &prepared,
                            *opacity,
                        );
                    },
                );
            }
        }
    }

    let mut img = Rgba8Image::new(width, height);
    for (i, px) in fb.iter().enumerate() {
        let off = i * 4;
        img.data[off] = (px[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        img.data[off + 1] = (px[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        img.data[off + 2] = (px[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        img.data[off + 3] = (px[3].clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    Ok(img)
}
