//! Hierarchical 2D layer transforms, shape trim_path, per-glyph text animator, and rasterizer.

use std::fmt;

use crate::expr::{eval_expression, ExprContext, ExprError};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2D {
    pub tx: f64,
    pub ty: f64,
    pub sx: f64,
    pub sy: f64,
    pub rot_rad: f64,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self { tx: 0.0, ty: 0.0, sx: 1.0, sy: 1.0, rot_rad: 0.0 }
    }
}

impl Transform2D {
    #[must_use]
    pub fn apply(self, x: f64, y: f64) -> (f64, f64) {
        let sx = x * self.sx;
        let sy = y * self.sy;
        let (s, c) = self.rot_rad.sin_cos();
        (self.tx + sx * c - sy * s, self.ty + sx * s + sy * c)
    }

    #[must_use]
    pub fn compose(parent: Self, child: Self) -> Self {
        let (tx, ty) = parent.apply(child.tx, child.ty);
        Self {
            tx,
            ty,
            sx: parent.sx * child.sx,
            sy: parent.sy * child.sy,
            rot_rad: parent.rot_rad + child.rot_rad,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LayerContent {
    RectShape {
        width: f64,
        height: f64,
        trim_start: f64,
        trim_end: f64,
        rgba: [u8; 4],
    },
    TextAnimator {
        text: String,
        glyph_advance: f64,
        glyph_size: f64,
        stagger_per_glyph: f64,
        anim_duration: f64,
        lift_y: f64,
        rgba: [u8; 4],
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MotionLayer {
    pub id: usize,
    pub parent: Option<usize>,
    pub transform: Transform2D,
    pub tx_expr: Option<String>,
    pub ty_expr: Option<String>,
    pub content: LayerContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneError {
    CycleDetected,
    InvalidParent,
    LayerLimitExceeded,
    InvalidDimensions,
    Expr(ExprError),
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CycleDetected => write!(f, "cycle in layer hierarchy"),
            Self::InvalidParent => write!(f, "layer parent out of bounds"),
            Self::LayerLimitExceeded => write!(f, "layer limit exceeded"),
            Self::InvalidDimensions => write!(f, "invalid render dimensions"),
            Self::Expr(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SceneError {}

impl From<ExprError> for SceneError {
    fn from(v: ExprError) -> Self {
        Self::Expr(v)
    }
}

pub struct MotionComp {
    pub width: usize,
    pub height: usize,
    pub max_layers: usize,
    pub max_expr_ops: usize,
    pub duration: f64,
    pub layers: Vec<MotionLayer>,
}

impl MotionComp {
    pub fn new(
        width: usize,
        height: usize,
        max_dim: usize,
        max_layers: usize,
        max_expr_ops: usize,
        duration: f64,
    ) -> Result<Self, SceneError> {
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(SceneError::InvalidDimensions);
        }
        Ok(Self {
            width,
            height,
            max_layers,
            max_expr_ops,
            duration,
            layers: Vec::new(),
        })
    }

    pub fn add_layer(&mut self, layer: MotionLayer) -> Result<(), SceneError> {
        if self.layers.len() >= self.max_layers {
            return Err(SceneError::LayerLimitExceeded);
        }
        self.layers.push(layer);
        Ok(())
    }

    pub fn eval_world_transforms(&self, t: f64) -> Result<Vec<Transform2D>, SceneError> {
        let n = self.layers.len();
        for i in 0..n {
            let mut cur = self.layers[i].parent;
            let mut steps = 0;
            while let Some(p) = cur {
                if p >= n {
                    return Err(SceneError::InvalidParent);
                }
                if p == i || steps >= n {
                    return Err(SceneError::CycleDetected);
                }
                cur = self.layers[p].parent;
                steps += 1;
            }
        }
        let mut local = Vec::with_capacity(n);
        for (idx, l) in self.layers.iter().enumerate() {
            let mut tr = l.transform;
            let ctx = ExprContext { t, index: idx as f64, duration: self.duration };
            if let Some(expr) = &l.tx_expr {
                tr.tx += eval_expression(expr, ctx, self.max_expr_ops)?;
            }
            if let Some(expr) = &l.ty_expr {
                tr.ty += eval_expression(expr, ctx, self.max_expr_ops)?;
            }
            local.push(tr);
        }

        let mut world = vec![None::<Transform2D>; n];
        let mut remaining = n;
        while remaining > 0 {
            let mut prog = false;
            for i in 0..n {
                if world[i].is_some() {
                    continue;
                }
                match self.layers[i].parent {
                    None => {
                        world[i] = Some(local[i]);
                        remaining -= 1;
                        prog = true;
                    }
                    Some(p) => {
                        if let Some(pw) = world[p] {
                            world[i] = Some(Transform2D::compose(pw, local[i]));
                            remaining -= 1;
                            prog = true;
                        }
                    }
                }
            }
            if !prog {
                return Err(SceneError::CycleDetected);
            }
        }
        Ok(world.into_iter().map(|w| w.unwrap()).collect())
    }

    /// Evaluates per-glyph `(center_x, center_y, opacity)` range-selector stagger at time `t`.
    #[must_use]
    pub fn sample_glyphs(&self, layer_idx: usize, world: Transform2D, t: f64) -> Vec<(f64, f64, f64)> {
        let LayerContent::TextAnimator {
            ref text,
            glyph_advance,
            stagger_per_glyph,
            anim_duration,
            lift_y,
            ..
        } = self.layers[layer_idx].content
        else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(text.len());
        for (gi, ch) in text.chars().enumerate() {
            if ch.is_whitespace() {
                continue;
            }
            let local_t = ((t - (gi as f64) * stagger_per_glyph) / anim_duration.max(1e-6)).clamp(0.0, 1.0);
            let ease = local_t * local_t * (3.0 - 2.0 * local_t);
            let lx = (gi as f64) * glyph_advance;
            let ly = lift_y * (1.0 - ease);
            let (wx, wy) = world.apply(lx, ly);
            out.push((wx, wy, ease));
        }
        out
    }

    pub fn render_frame(&self, t: f64) -> Result<Vec<[u8; 4]>, SceneError> {
        let worlds = self.eval_world_transforms(t)?;
        let mut fb = vec![[12_u8, 16, 24, 255]; self.width * self.height];

        for (idx, layer) in self.layers.iter().enumerate() {
            let w = worlds[idx];
            match &layer.content {
                LayerContent::RectShape {
                    width,
                    height,
                    trim_start,
                    trim_end,
                    rgba,
                } => {
                    let s0 = trim_start.clamp(0.0, 1.0);
                    let s1 = trim_end.clamp(s0, 1.0);
                    let x0 = s0 * (*width);
                    let x1 = s1 * (*width);
                    let (cx, cy) = w.apply(0.5 * (x0 + x1) - 0.5 * (*width), 0.0);
                    let half_w = 0.5 * (x1 - x0) * w.sx.abs();
                    let half_h = 0.5 * (*height) * w.sy.abs();
                    blend_box(&mut fb, self.width, self.height, cx, cy, half_w, half_h, *rgba, 1.0);
                }
                LayerContent::TextAnimator { glyph_size, rgba, .. } => {
                    let glyphs = self.sample_glyphs(idx, w, t);
                    let r = 0.5 * (*glyph_size) * w.sx.abs().min(w.sy.abs());
                    for (gx, gy, op) in glyphs {
                        if op > 0.01 {
                            blend_box(&mut fb, self.width, self.height, gx, gy, r, r, *rgba, op);
                        }
                    }
                }
            }
        }
        Ok(fb)
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_box(
    fb: &mut [[u8; 4]],
    w: usize,
    h: usize,
    cx: f64,
    cy: f64,
    hw: f64,
    hh: f64,
    rgba: [u8; 4],
    opacity: f64,
) {
    if hw <= 0.0 || hh <= 0.0 {
        return;
    }
    let min_x = (cx - hw).floor().max(0.0) as isize;
    let max_x = ((cx + hw).ceil() as isize).min(w as isize - 1);
    let min_y = (cy - hh).floor().max(0.0) as isize;
    let max_y = ((cy + hh).ceil() as isize).min(h as isize - 1);
    let a = (f64::from(rgba[3]) / 255.0) * opacity.clamp(0.0, 1.0);
    for py in min_y..=max_y {
        for px in min_x..=max_x {
            let p = &mut fb[(py as usize) * w + (px as usize)];
            for c in 0..3 {
                p[c] = (f64::from(p[c]) * (1.0 - a) + f64::from(rgba[c]) * a).round() as u8;
            }
        }
    }
}

#[must_use]
pub fn hash_frame_rgba8(pixels: &[[u8; 4]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in pixels {
        for &b in p {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}
