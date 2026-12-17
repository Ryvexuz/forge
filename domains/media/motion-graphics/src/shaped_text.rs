//! Multi-script Unicode shaping via `text::shape_run` and per-glyph motion animators.

use text::bidi::itemize_runs;
use text::fallback::split_run_by_fallback;
use text::font::{FontFace, OutlineCmd};
use text::shape::{ScriptTag, TextDirection, shape_run};
use vector2d::geom::Matrix;
use vector2d::path::Path;

use crate::curve::CubicBezierEase;
use crate::scene::{SceneError, Transform2D};

/// Per-glyph range-selector motion animator (position, scale, rotation, opacity, tracking).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlyphAnimator {
    pub stagger_per_glyph: f64,
    pub anim_duration: f64,
    pub start_time: f64,
    pub ease: CubicBezierEase,
    pub offset_x: f64,
    pub offset_y: f64,
    pub start_scale_x: f64,
    pub start_scale_y: f64,
    pub start_rotation_rad: f64,
    pub start_opacity: f64,
    pub end_opacity: f64,
    pub start_tracking: f64,
    pub end_tracking: f64,
    pub range_start: f64,
    pub range_end: f64,
}

impl Default for GlyphAnimator {
    fn default() -> Self {
        Self {
            stagger_per_glyph: 0.05,
            anim_duration: 0.35,
            start_time: 0.0,
            ease: CubicBezierEase::EASE_IN_OUT,
            offset_x: 0.0,
            offset_y: 0.0,
            start_scale_x: 1.0,
            start_scale_y: 1.0,
            start_rotation_rad: 0.0,
            start_opacity: 0.0,
            end_opacity: 1.0,
            start_tracking: 0.0,
            end_tracking: 0.0,
            range_start: 0.0,
            range_end: 1.0,
        }
    }
}

impl GlyphAnimator {
    pub fn validate(&self) -> Result<(), SceneError> {
        let vals = [
            self.stagger_per_glyph,
            self.anim_duration,
            self.start_time,
            self.offset_x,
            self.offset_y,
            self.start_scale_x,
            self.start_scale_y,
            self.start_rotation_rad,
            self.start_opacity,
            self.end_opacity,
            self.start_tracking,
            self.end_tracking,
            self.range_start,
            self.range_end,
        ];
        if !vals.iter().all(|v| v.is_finite()) {
            return Err(SceneError::InvalidParameter(
                "glyph animator parameters must be finite",
            ));
        }
        if self.stagger_per_glyph < 0.0 || self.anim_duration <= 0.0 {
            return Err(SceneError::InvalidParameter(
                "glyph animator stagger must be >= 0 and duration > 0",
            ));
        }
        CubicBezierEase::new(self.ease.x1, self.ease.y1, self.ease.x2, self.ease.y2)
            .map_err(|_| SceneError::InvalidParameter("invalid glyph animator easing curve"))?;
        Ok(())
    }

    /// Evaluates eased progress in `[0, 1]` for glyph `glyph_index` out of `glyph_count` at time `t`.
    pub fn eval_progress(
        &self,
        glyph_index: usize,
        glyph_count: usize,
        t: f64,
    ) -> Result<f64, SceneError> {
        let r_lo = self.range_start.min(self.range_end).clamp(0.0, 1.0);
        let r_hi = self.range_start.max(self.range_end).clamp(0.0, 1.0);
        let norm_idx = if glyph_count <= 1 {
            0.0
        } else {
            glyph_index as f64 / (glyph_count - 1) as f64
        };
        if norm_idx < r_lo - 1e-9 || norm_idx > r_hi + 1e-9 {
            return Ok(1.0);
        }
        let local_t = ((t - self.start_time - (glyph_index as f64) * self.stagger_per_glyph)
            / self.anim_duration.max(1e-6))
        .clamp(0.0, 1.0);
        self.ease
            .eval(local_t)
            .map_err(|_| SceneError::InvalidParameter("non-finite time in glyph animator"))
    }
}

/// Configuration for a shaped Unicode text layer rendered via `text::shape_run` and `vector2d`.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedTextStyle {
    pub text: String,
    pub font_size: f64,
    pub prefer_bold: bool,
    pub prefer_italic: bool,
    pub base_direction: Option<TextDirection>,
    pub fill_rgba: Option<[u8; 4]>,
    pub stroke_rgba: Option<[u8; 4]>,
    pub stroke_width: f64,
    pub animator: GlyphAnimator,
}

impl ShapedTextStyle {
    #[must_use]
    pub fn new(text: impl Into<String>, font_size: f64, fill_rgba: [u8; 4]) -> Self {
        Self {
            text: text.into(),
            font_size,
            prefer_bold: false,
            prefer_italic: false,
            base_direction: None,
            fill_rgba: Some(fill_rgba),
            stroke_rgba: None,
            stroke_width: 1.0,
            animator: GlyphAnimator::default(),
        }
    }

    pub fn validate(&self) -> Result<(), SceneError> {
        if !self.font_size.is_finite() || self.font_size <= 0.0 {
            return Err(SceneError::InvalidParameter(
                "shaped text font_size must be finite and > 0",
            ));
        }
        if !self.stroke_width.is_finite() || self.stroke_width < 0.0 {
            return Err(SceneError::InvalidParameter(
                "shaped text stroke_width must be finite and >= 0",
            ));
        }
        self.animator.validate()
    }
}

/// Evaluated per-glyph state at a specific composition time `t`.
#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedGlyph {
    pub index: usize,
    pub glyph_id: u16,
    pub font_index: usize,
    pub cluster: u32,
    pub script: ScriptTag,
    pub direction: TextDirection,
    pub progress: f64,
    pub world_x: f64,
    pub world_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation_rad: f64,
    pub opacity: f64,
}

/// Evaluated glyph together with its outline path (if non-blank) and final device-space matrix.
#[derive(Debug, Clone)]
pub(crate) struct RenderedGlyph {
    pub info: EvaluatedGlyph,
    pub outline: Option<Path>,
    pub matrix: Matrix,
}

struct RawShapedGlyph {
    glyph_id: u16,
    font_index: usize,
    cluster: u32,
    script: ScriptTag,
    direction: TextDirection,
    x_advance: i32,
    y_advance: i32,
    x_offset: i32,
    y_offset: i32,
}

fn glyph_outline_to_path(
    face: &FontFace,
    glyph_id: u16,
    x_offset: i32,
    y_offset: i32,
    scale: f32,
) -> Option<Path> {
    let cmds = face.outline_glyph(glyph_id)?;
    if cmds.is_empty() {
        return None;
    }
    let mut path = Path::new();
    let xo = x_offset as f32;
    let yo = y_offset as f32;
    let map_x = |u: f32| (u + xo) * scale;
    let map_y = |v: f32| -(v + yo) * scale;
    for cmd in cmds {
        match cmd {
            OutlineCmd::MoveTo(a, b) => path.move_to(map_x(a), map_y(b)),
            OutlineCmd::LineTo(a, b) => path.line_to(map_x(a), map_y(b)),
            OutlineCmd::QuadTo(a, b, c, d) => {
                path.quad_to(map_x(a), map_y(b), map_x(c), map_y(d));
            }
            OutlineCmd::CubicTo(a, b, c, d, e, f) => {
                path.cubic_to(map_x(a), map_y(b), map_x(c), map_y(d), map_x(e), map_y(f));
            }
            OutlineCmd::Close => path.close(),
        }
    }
    if path.cmds.is_empty() {
        None
    } else {
        Some(path)
    }
}

/// Shapes Unicode text with bidi itemization, font fallback, `text::shape_run`, and evaluates per-glyph animators.
pub(crate) fn evaluate_shaped_text(
    fonts: &[FontFace],
    style: &ShapedTextStyle,
    world: Transform2D,
    t: f64,
) -> Result<Vec<RenderedGlyph>, SceneError> {
    style.validate()?;
    if style.text.is_empty() {
        return Ok(Vec::new());
    }
    if fonts.is_empty() {
        return Err(SceneError::NoFontLoaded);
    }

    let base_level = style.base_direction.map(|d| match d {
        TextDirection::Ltr => 0_u8,
        TextDirection::Rtl => 1_u8,
    });
    let runs = itemize_runs(&style.text, base_level, false);

    let mut raw_glyphs: Vec<RawShapedGlyph> = Vec::new();
    for run in runs {
        let run_slice = &style.text[run.byte_start..run.byte_end];
        let segments = split_run_by_fallback(
            fonts,
            run_slice,
            run.byte_start,
            run.script,
            style.prefer_bold,
            style.prefer_italic,
        );
        // Inside an RTL run, visual order of fallback segments runs right-to-left.
        let ordered_segments: Vec<(usize, usize, usize)> = if run.direction == TextDirection::Rtl {
            segments.into_iter().rev().collect()
        } else {
            segments
        };
        for (seg_start, seg_end, font_idx) in ordered_segments {
            let seg_slice = &style.text[seg_start..seg_end];
            let shaped = shape_run(&fonts[font_idx], seg_slice, run.script, run.direction, &[])
                .map_err(|e| SceneError::Text(e.to_string()))?;
            for g in shaped {
                raw_glyphs.push(RawShapedGlyph {
                    glyph_id: g.glyph_id,
                    font_index: font_idx,
                    cluster: g.cluster.saturating_add(seg_start as u32),
                    script: run.script,
                    direction: run.direction,
                    x_advance: g.x_advance,
                    y_advance: g.y_advance,
                    x_offset: g.x_offset,
                    y_offset: g.y_offset,
                });
            }
        }
    }

    let glyph_count = raw_glyphs.len();
    let world_mat = world.to_matrix();
    let anim = &style.animator;
    let mut pen_x = 0.0_f64;
    let mut pen_y = 0.0_f64;
    let mut out = Vec::with_capacity(glyph_count);

    for (gi, g) in raw_glyphs.into_iter().enumerate() {
        let face = &fonts[g.font_index];
        let font_scale = style.font_size / f64::from(face.units_per_em());
        let progress = anim.eval_progress(gi, glyph_count, t)?;
        let inv = 1.0 - progress;

        let dx = anim.offset_x * inv;
        let dy = anim.offset_y * inv;
        let sx = anim.start_scale_x + (1.0 - anim.start_scale_x) * progress;
        let sy = anim.start_scale_y + (1.0 - anim.start_scale_y) * progress;
        let rot = anim.start_rotation_rad * inv;
        let opacity = (anim.start_opacity + (anim.end_opacity - anim.start_opacity) * progress)
            .clamp(0.0, 1.0);
        let tracking = anim.start_tracking + (anim.end_tracking - anim.start_tracking) * progress;

        let adv_x = f64::from(g.x_advance) * font_scale;
        let adv_y = f64::from(g.y_advance) * font_scale;
        let anchor_x = 0.5 * adv_x;
        let anchor_y = -0.35 * f64::from(face.ascender()) * font_scale;

        let local_x = pen_x + anchor_x + dx;
        let local_y = pen_y + anchor_y + dy;
        let (world_x, world_y) = world.apply(local_x, local_y);

        let glyph_mat = Matrix::translate(local_x as f32, local_y as f32)
            .multiply(Matrix::rotate(rot as f32))
            .multiply(Matrix::scale(sx as f32, sy as f32))
            .multiply(Matrix::translate(-anchor_x as f32, -anchor_y as f32));
        let matrix = world_mat.multiply(glyph_mat);

        let outline =
            glyph_outline_to_path(face, g.glyph_id, g.x_offset, g.y_offset, font_scale as f32);

        out.push(RenderedGlyph {
            info: EvaluatedGlyph {
                index: gi,
                glyph_id: g.glyph_id,
                font_index: g.font_index,
                cluster: g.cluster,
                script: g.script,
                direction: g.direction,
                progress,
                world_x,
                world_y,
                scale_x: sx,
                scale_y: sy,
                rotation_rad: rot,
                opacity,
            },
            outline,
            matrix,
        });

        pen_x += adv_x + tracking;
        pen_y -= adv_y;
    }

    Ok(out)
}
