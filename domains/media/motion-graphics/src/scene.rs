//! Hierarchical 2D layer transforms, `vector2d` arbitrary Bezier trim-path, shaped Unicode
//! per-glyph text animators, `reflect` round-trip, and `VideoFrame` alpha-over rasterizer.

use std::collections::BTreeMap;
use std::fmt;

use mediaio::video::VideoFrame;
use text::font::FontFace;
use vector2d::geom::Matrix;
use vector2d::paint::Color;
use vector2d::path::{FillRule, Path};
use vector2d::render::render as render_vector_scene;
use vector2d::scene::{DrawCmd, PaintRef, Scene};
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle};

use crate::composite::composite_premultiplied_rgba_over_video_frame;
use crate::expr::{ExprContext, ExprError, eval_expression};
use crate::keyframe::{TransformTrack, expand_repeater_transforms};
use crate::motion_blur::{LinearPremulAccumulator, ShutterConfig, shutter_sample_times};
use crate::reflect_codec::{
    load_comp_reflect_text, load_comp_reflect_text_with_fonts, save_comp_reflect_text,
};
use crate::shaped_text::{EvaluatedGlyph, ShapedTextStyle, evaluate_shaped_text};
use crate::trim::{TrimPath, trim_path};

const DEFAULT_BG_RGBA: [u8; 4] = [12, 16, 24, 255];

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
        Self {
            tx: 0.0,
            ty: 0.0,
            sx: 1.0,
            sy: 1.0,
            rot_rad: 0.0,
        }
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

    /// Converts this 2D transform into a `vector2d::geom::Matrix` matching [`Self::apply`].
    #[must_use]
    pub fn to_matrix(self) -> Matrix {
        let (s, c) = self.rot_rad.sin_cos();
        Matrix::new(
            (self.sx * c) as f32,
            (self.sx * s) as f32,
            (-self.sy * s) as f32,
            (self.sy * c) as f32,
            self.tx as f32,
            self.ty as f32,
        )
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
    /// Arbitrary `vector2d` Bezier/line/arc path with animated arc-length trim-path, fill & stroke.
    VectorPath {
        path: Path,
        trim: TrimPath,
        trim_start_expr: Option<String>,
        trim_end_expr: Option<String>,
        trim_offset_expr: Option<String>,
        fill_rgba: Option<[u8; 4]>,
        fill_rule: FillRule,
        stroke_rgba: Option<[u8; 4]>,
        stroke_style: StrokeStyle,
        opacity: f64,
    },
    /// Multi-script Unicode text shaped via `text::shape_run` with per-glyph animators.
    ShapedText {
        style: ShapedTextStyle,
        opacity: f64,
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
    Vector(String),
    Text(String),
    Reflect(String),
    InvalidVideoFrame,
    InvalidParameter(&'static str),
    NoFontLoaded,
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CycleDetected => write!(f, "cycle in layer hierarchy"),
            Self::InvalidParent => write!(f, "layer parent out of bounds"),
            Self::LayerLimitExceeded => write!(f, "layer limit exceeded"),
            Self::InvalidDimensions => write!(f, "invalid render dimensions"),
            Self::Expr(e) => write!(f, "{e}"),
            Self::Vector(e) => write!(f, "vector error: {e}"),
            Self::Text(e) => write!(f, "text error: {e}"),
            Self::Reflect(e) => write!(f, "reflect error: {e}"),
            Self::InvalidVideoFrame => write!(f, "invalid video frame layout"),
            Self::InvalidParameter(msg) => write!(f, "invalid parameter: {msg}"),
            Self::NoFontLoaded => {
                write!(f, "no font face registered on MotionComp for shaped text")
            }
        }
    }
}

impl std::error::Error for SceneError {}

impl From<ExprError> for SceneError {
    fn from(v: ExprError) -> Self {
        Self::Expr(v)
    }
}

#[derive(Debug, Clone)]
pub struct MotionComp {
    pub width: usize,
    pub height: usize,
    pub max_layers: usize,
    pub max_expr_ops: usize,
    pub duration: f64,
    pub layers: Vec<MotionLayer>,
    background: [u8; 4],
    fonts: Vec<FontFace>,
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
            background: DEFAULT_BG_RGBA,
            fonts: Vec::new(),
        })
    }

    #[must_use]
    pub const fn background(&self) -> [u8; 4] {
        self.background
    }

    pub fn set_background(&mut self, rgba: [u8; 4]) {
        self.background = rgba;
    }

    /// Registers a parsed font face for `LayerContent::ShapedText` shaping and fallback.
    pub fn add_font(&mut self, face: FontFace) -> usize {
        let id = self.fonts.len();
        self.fonts.push(face);
        id
    }

    /// Parses and registers raw TrueType/OpenType font bytes for shaped Unicode text layers.
    pub fn add_font_bytes(&mut self, bytes: Vec<u8>) -> Result<usize, SceneError> {
        let face = FontFace::from_bytes(bytes, 0).map_err(|e| SceneError::Text(e.to_string()))?;
        Ok(self.add_font(face))
    }

    #[must_use]
    pub fn fonts(&self) -> &[FontFace] {
        &self.fonts
    }

    pub fn add_layer(&mut self, layer: MotionLayer) -> Result<(), SceneError> {
        if self.layers.len() >= self.max_layers {
            return Err(SceneError::LayerLimitExceeded);
        }
        self.layers.push(layer);
        Ok(())
    }

    pub fn eval_world_transforms(&self, t: f64) -> Result<Vec<Transform2D>, SceneError> {
        self.eval_world_transforms_impl(t, None)
    }

    /// Like [`Self::eval_world_transforms`], but keyframed [`TransformTrack`] channels (keyed by
    /// layer index) replace the static local transform channels before expressions are added and
    /// the hierarchy is composed. The result is indexed like `self.layers`.
    pub fn eval_world_transforms_with_tracks(
        &self,
        t: f64,
        tracks: &BTreeMap<usize, TransformTrack>,
    ) -> Result<Vec<Transform2D>, SceneError> {
        self.eval_world_transforms_impl(t, Some(tracks))
    }

    fn validate_tracks(
        &self,
        tracks: Option<&BTreeMap<usize, TransformTrack>>,
    ) -> Result<(), SceneError> {
        if let Some(map) = tracks
            && map.keys().any(|&k| k >= self.layers.len())
        {
            return Err(SceneError::InvalidParameter(
                "transform track refers to a missing layer index",
            ));
        }
        Ok(())
    }

    fn eval_world_transforms_impl(
        &self,
        t: f64,
        tracks: Option<&BTreeMap<usize, TransformTrack>>,
    ) -> Result<Vec<Transform2D>, SceneError> {
        self.validate_tracks(tracks)?;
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
            let mut tr = match tracks.and_then(|m| m.get(&idx)) {
                Some(track) => track.eval_transform(l.transform, t)?,
                None => l.transform,
            };
            let ctx = ExprContext {
                t,
                index: idx as f64,
                duration: self.duration,
            };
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
    pub fn sample_glyphs(
        &self,
        layer_idx: usize,
        world: Transform2D,
        t: f64,
    ) -> Vec<(f64, f64, f64)> {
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
            let local_t =
                ((t - (gi as f64) * stagger_per_glyph) / anim_duration.max(1e-6)).clamp(0.0, 1.0);
            let ease = local_t * local_t * (3.0 - 2.0 * local_t);
            let lx = (gi as f64) * glyph_advance;
            let ly = lift_y * (1.0 - ease);
            let (wx, wy) = world.apply(lx, ly);
            out.push((wx, wy, ease));
        }
        out
    }

    /// Evaluates shaped Unicode glyphs and per-glyph animator states for a `ShapedText` layer at `t`.
    pub fn sample_shaped_glyphs(
        &self,
        layer_idx: usize,
        world: Transform2D,
        t: f64,
    ) -> Result<Vec<EvaluatedGlyph>, SceneError> {
        let Some(layer) = self.layers.get(layer_idx) else {
            return Err(SceneError::InvalidParameter("layer index out of bounds"));
        };
        let LayerContent::ShapedText { ref style, .. } = layer.content else {
            return Ok(Vec::new());
        };
        let rendered = evaluate_shaped_text(&self.fonts, style, world, t)?;
        Ok(rendered.into_iter().map(|r| r.info).collect())
    }

    /// Builds a unified `vector2d::scene::Scene` containing all layers evaluated at time `t`.
    pub fn build_vector_scene(&self, t: f64, background: Color) -> Result<Scene, SceneError> {
        self.build_vector_scene_impl(t, background, None)
    }

    /// Like [`Self::build_vector_scene`], applying per-layer [`TransformTrack`]s (keyed by layer
    /// index): keyframed transforms, opacity multipliers, in/out visibility and repeaters.
    pub fn build_vector_scene_with_tracks(
        &self,
        t: f64,
        background: Color,
        tracks: &BTreeMap<usize, TransformTrack>,
    ) -> Result<Scene, SceneError> {
        self.build_vector_scene_impl(t, background, Some(tracks))
    }

    fn build_vector_scene_impl(
        &self,
        t: f64,
        background: Color,
        tracks: Option<&BTreeMap<usize, TransformTrack>>,
    ) -> Result<Scene, SceneError> {
        if !t.is_finite() {
            return Err(SceneError::InvalidParameter("render time must be finite"));
        }
        let width = u32::try_from(self.width).map_err(|_| SceneError::InvalidDimensions)?;
        let height = u32::try_from(self.height).map_err(|_| SceneError::InvalidDimensions)?;
        let worlds = self.eval_world_transforms_impl(t, tracks)?;
        let mut scene = Scene::new(width, height, background);

        for (idx, layer) in self.layers.iter().enumerate() {
            let w = worlds[idx];
            let Some(track) = tracks.and_then(|m| m.get(&idx)) else {
                self.push_layer_commands(&mut scene, idx, layer, w, 1.0, "", t)?;
                continue;
            };
            if !track.is_visible(t) {
                continue;
            }
            let op_mul = track.eval_opacity(1.0, t)?;
            if op_mul <= 0.0 {
                continue;
            }
            match &track.repeater {
                None => self.push_layer_commands(&mut scene, idx, layer, w, op_mul, "", t)?,
                Some(cfg) => {
                    for (k, (cw, cop)) in
                        expand_repeater_transforms(w, cfg)?.into_iter().enumerate()
                    {
                        let mul = op_mul * cop;
                        if mul <= 0.0 {
                            continue;
                        }
                        let suffix = format!("_rep{k}");
                        self.push_layer_commands(&mut scene, idx, layer, cw, mul, &suffix, t)?;
                    }
                }
            }
        }
        Ok(scene)
    }

    /// Appends draw commands for one layer (or one repeater copy) with world transform `w` and an
    /// opacity multiplier `op_mul`; `suffix` disambiguates command ids of repeater copies.
    #[allow(clippy::too_many_arguments)]
    fn push_layer_commands(
        &self,
        scene: &mut Scene,
        idx: usize,
        layer: &MotionLayer,
        w: Transform2D,
        op_mul: f64,
        suffix: &str,
        t: f64,
    ) -> Result<(), SceneError> {
        match &layer.content {
            LayerContent::RectShape {
                width: rw,
                height: rh,
                trim_start,
                trim_end,
                rgba,
            } => {
                let s0 = trim_start.clamp(0.0, 1.0);
                let s1 = trim_end.clamp(s0, 1.0);
                let x0 = s0 * (*rw) - 0.5 * (*rw);
                let x1 = s1 * (*rw) - 0.5 * (*rw);
                let y0 = -0.5 * (*rh);
                let y1 = 0.5 * (*rh);
                if x1 > x0 && y1 > y0 {
                    let mut p = Path::new();
                    p.move_to(x0 as f32, y0 as f32);
                    p.line_to(x1 as f32, y0 as f32);
                    p.line_to(x1 as f32, y1 as f32);
                    p.line_to(x0 as f32, y1 as f32);
                    p.close();
                    scene.commands.push(DrawCmd::Fill {
                        id: format!("layer_{idx}{suffix}_rect"),
                        paint: PaintRef::Solid(Color::from_rgba8(
                            rgba[0], rgba[1], rgba[2], rgba[3],
                        )),
                        fill_rule: FillRule::NonZero,
                        opacity: op_mul as f32,
                        clip: None,
                        transform: w.to_matrix(),
                        path: p,
                    });
                }
            }
            LayerContent::TextAnimator {
                glyph_size, rgba, ..
            } => {
                let glyphs = self.sample_glyphs(idx, w, t);
                let r = (0.5 * (*glyph_size) * w.sx.abs().min(w.sy.abs())) as f32;
                if r > 0.0 {
                    let color = Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]);
                    for (gi, (gx, gy, op)) in glyphs.into_iter().enumerate() {
                        if op > 0.01 {
                            let mut p = Path::new();
                            let x = gx as f32;
                            let y = gy as f32;
                            p.move_to(x - r, y - r);
                            p.line_to(x + r, y - r);
                            p.line_to(x + r, y + r);
                            p.line_to(x - r, y + r);
                            p.close();
                            scene.commands.push(DrawCmd::Fill {
                                id: format!("layer_{idx}{suffix}_glyph_{gi}"),
                                paint: PaintRef::Solid(color),
                                fill_rule: FillRule::NonZero,
                                opacity: (op * op_mul).clamp(0.0, 1.0) as f32,
                                clip: None,
                                transform: Matrix::IDENTITY,
                                path: p,
                            });
                        }
                    }
                }
            }
            LayerContent::VectorPath {
                path,
                trim,
                trim_start_expr,
                trim_end_expr,
                trim_offset_expr,
                fill_rgba,
                fill_rule,
                stroke_rgba,
                stroke_style,
                opacity,
            } => {
                if !opacity.is_finite() {
                    return Err(SceneError::InvalidParameter("layer opacity must be finite"));
                }
                let op = (opacity.clamp(0.0, 1.0) * op_mul) as f32;
                if op <= 0.0 {
                    return Ok(());
                }
                let ctx = ExprContext {
                    t,
                    index: idx as f64,
                    duration: self.duration,
                };
                let mut active_trim = *trim;
                if let Some(expr) = trim_start_expr {
                    active_trim.start = eval_expression(expr, ctx, self.max_expr_ops)?;
                }
                if let Some(expr) = trim_end_expr {
                    active_trim.end = eval_expression(expr, ctx, self.max_expr_ops)?;
                }
                if let Some(expr) = trim_offset_expr {
                    active_trim.offset = eval_expression(expr, ctx, self.max_expr_ops)?;
                }
                let trimmed = trim_path(path, active_trim)?;
                if trimmed.cmds.is_empty() {
                    return Ok(());
                }
                let mat = w.to_matrix();
                if let Some(fc) = fill_rgba {
                    scene.commands.push(DrawCmd::Fill {
                        id: format!("layer_{idx}{suffix}_fill"),
                        paint: PaintRef::Solid(Color::from_rgba8(fc[0], fc[1], fc[2], fc[3])),
                        fill_rule: *fill_rule,
                        opacity: op,
                        clip: None,
                        transform: mat,
                        path: trimmed.clone(),
                    });
                }
                if let Some(sc) = stroke_rgba {
                    scene.commands.push(DrawCmd::Stroke {
                        id: format!("layer_{idx}{suffix}_stroke"),
                        paint: PaintRef::Solid(Color::from_rgba8(sc[0], sc[1], sc[2], sc[3])),
                        style: *stroke_style,
                        opacity: op,
                        clip: None,
                        transform: mat,
                        path: trimmed,
                    });
                }
            }
            LayerContent::ShapedText { style, opacity } => {
                if !opacity.is_finite() {
                    return Err(SceneError::InvalidParameter("layer opacity must be finite"));
                }
                let layer_op = opacity.clamp(0.0, 1.0) * op_mul;
                if layer_op <= 0.0 {
                    return Ok(());
                }
                let glyphs = evaluate_shaped_text(&self.fonts, style, w, t)?;
                for rg in glyphs {
                    let eff_op = (rg.info.opacity * layer_op).clamp(0.0, 1.0) as f32;
                    if eff_op <= 0.001 {
                        continue;
                    }
                    let Some(outline) = rg.outline else {
                        continue;
                    };
                    if let Some(fc) = style.fill_rgba {
                        scene.commands.push(DrawCmd::Fill {
                            id: format!("layer_{idx}{suffix}_sg_fill_{}", rg.info.index),
                            paint: PaintRef::Solid(Color::from_rgba8(fc[0], fc[1], fc[2], fc[3])),
                            fill_rule: FillRule::NonZero,
                            opacity: eff_op,
                            clip: None,
                            transform: rg.matrix,
                            path: outline.clone(),
                        });
                    }
                    if let Some(sc) = style.stroke_rgba.filter(|_| style.stroke_width > 0.0) {
                        scene.commands.push(DrawCmd::Stroke {
                            id: format!("layer_{idx}{suffix}_sg_stroke_{}", rg.info.index),
                            paint: PaintRef::Solid(Color::from_rgba8(sc[0], sc[1], sc[2], sc[3])),
                            style: StrokeStyle {
                                width: style.stroke_width as f32,
                                cap: LineCap::Round,
                                join: LineJoin::Round,
                                miter_limit: 4.0,
                            },
                            opacity: eff_op,
                            clip: None,
                            transform: rg.matrix,
                            path: outline,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Renders the composition onto its opaque background via `vector2d::render::render`.
    pub fn render_frame(&self, t: f64) -> Result<Vec<[u8; 4]>, SceneError> {
        let bg = Color::from_rgba8(
            self.background[0],
            self.background[1],
            self.background[2],
            self.background[3],
        );
        let scene = self.build_vector_scene(t, bg)?;
        let img = render_vector_scene(&scene, scene.width, scene.height)
            .map_err(|e| SceneError::Vector(e.to_string()))?;
        Ok(img.data.as_chunks::<4>().0.to_vec())
    }

    /// Renders the composition over transparent black as premultiplied sRGB8 RGBA.
    pub fn render_overlay_premultiplied(&self, t: f64) -> Result<Vec<[u8; 4]>, SceneError> {
        let scene = self.build_vector_scene(t, Color::TRANSPARENT)?;
        let img = render_vector_scene(&scene, scene.width, scene.height)
            .map_err(|e| SceneError::Vector(e.to_string()))?;
        Ok(img.data.as_chunks::<4>().0.to_vec())
    }

    /// Renders the composition over transparent black as straight sRGB8 RGBA.
    pub fn render_overlay_straight(&self, t: f64) -> Result<Vec<[u8; 4]>, SceneError> {
        let premul = self.render_overlay_premultiplied(t)?;
        Ok(premul
            .into_iter()
            .map(|p| {
                let a = p[3];
                if a == 0 {
                    [0, 0, 0, 0]
                } else if a == 255 {
                    p
                } else {
                    let scale = 255.0 / f32::from(a);
                    [
                        (f32::from(p[0]) * scale).clamp(0.0, 255.0).round() as u8,
                        (f32::from(p[1]) * scale).clamp(0.0, 255.0).round() as u8,
                        (f32::from(p[2]) * scale).clamp(0.0, 255.0).round() as u8,
                        a,
                    ]
                }
            })
            .collect())
    }

    /// Composites this motion composition directly over a BT.709 limited-range YUV 4:2:0 `VideoFrame`
    /// using linear-light Porter-Duff Source-Over blending.
    pub fn composite_over_video_frame(
        &self,
        t: f64,
        frame: &mut VideoFrame,
    ) -> Result<(), SceneError> {
        if !frame.is_valid_layout() {
            return Err(SceneError::InvalidVideoFrame);
        }
        let scene = self.build_vector_scene(t, Color::TRANSPARENT)?;
        let img = render_vector_scene(&scene, frame.width, frame.height)
            .map_err(|e| SceneError::Vector(e.to_string()))?;
        composite_premultiplied_rgba_over_video_frame(&img.data, frame.width, frame.height, frame)
    }

    /// Renders the composition onto its background with per-layer [`TransformTrack`]s applied.
    pub fn render_frame_with_tracks(
        &self,
        t: f64,
        tracks: &BTreeMap<usize, TransformTrack>,
    ) -> Result<Vec<[u8; 4]>, SceneError> {
        self.render_rgba_impl(
            t,
            self.background_color(),
            self.width,
            self.height,
            Some(tracks),
        )
    }

    /// Renders the composition onto its background with temporal motion blur.
    ///
    /// Sub-frames at [`shutter_sample_times`] are averaged in linear light (premultiplied). With a
    /// single sample the result is bit-identical to [`Self::render_frame`] at that sample time
    /// (which is exactly `t` for a centered shutter, `phase = -angle / 2`).
    pub fn render_frame_motion_blur(
        &self,
        t: f64,
        shutter: ShutterConfig,
    ) -> Result<Vec<[u8; 4]>, SceneError> {
        self.motion_blur_impl(
            t,
            shutter,
            self.background_color(),
            self.width,
            self.height,
            None,
        )
    }

    /// [`Self::render_frame_motion_blur`] with per-layer [`TransformTrack`]s applied at every
    /// sub-frame.
    pub fn render_frame_motion_blur_with_tracks(
        &self,
        t: f64,
        shutter: ShutterConfig,
        tracks: &BTreeMap<usize, TransformTrack>,
    ) -> Result<Vec<[u8; 4]>, SceneError> {
        self.motion_blur_impl(
            t,
            shutter,
            self.background_color(),
            self.width,
            self.height,
            Some(tracks),
        )
    }

    /// Renders a motion-blurred overlay over transparent black as premultiplied sRGB8 RGBA.
    ///
    /// With a single sample the result is bit-identical to
    /// [`Self::render_overlay_premultiplied`] at that sample time.
    pub fn render_overlay_motion_blur_premultiplied(
        &self,
        t: f64,
        shutter: ShutterConfig,
    ) -> Result<Vec<[u8; 4]>, SceneError> {
        self.motion_blur_impl(
            t,
            shutter,
            Color::TRANSPARENT,
            self.width,
            self.height,
            None,
        )
    }

    /// Composites a motion-blurred overlay over a BT.709 limited-range YUV 4:2:0 `VideoFrame`
    /// using linear-light Source-Over, like [`Self::composite_over_video_frame`].
    ///
    /// With a single sample the result is bit-identical to [`Self::composite_over_video_frame`]
    /// at that sample time.
    pub fn composite_motion_blur_over_video_frame(
        &self,
        t: f64,
        shutter: ShutterConfig,
        frame: &mut VideoFrame,
    ) -> Result<(), SceneError> {
        if !frame.is_valid_layout() {
            return Err(SceneError::InvalidVideoFrame);
        }
        let w = usize::try_from(frame.width).map_err(|_| SceneError::InvalidDimensions)?;
        let h = usize::try_from(frame.height).map_err(|_| SceneError::InvalidDimensions)?;
        let premul = self.motion_blur_impl(t, shutter, Color::TRANSPARENT, w, h, None)?;
        composite_premultiplied_rgba_over_video_frame(
            premul.as_flattened(),
            frame.width,
            frame.height,
            frame,
        )
    }

    fn background_color(&self) -> Color {
        Color::from_rgba8(
            self.background[0],
            self.background[1],
            self.background[2],
            self.background[3],
        )
    }

    fn render_rgba_impl(
        &self,
        t: f64,
        background: Color,
        width: usize,
        height: usize,
        tracks: Option<&BTreeMap<usize, TransformTrack>>,
    ) -> Result<Vec<[u8; 4]>, SceneError> {
        let w = u32::try_from(width).map_err(|_| SceneError::InvalidDimensions)?;
        let h = u32::try_from(height).map_err(|_| SceneError::InvalidDimensions)?;
        let scene = self.build_vector_scene_impl(t, background, tracks)?;
        let img =
            render_vector_scene(&scene, w, h).map_err(|e| SceneError::Vector(e.to_string()))?;
        Ok(img.data.as_chunks::<4>().0.to_vec())
    }

    fn motion_blur_impl(
        &self,
        t: f64,
        shutter: ShutterConfig,
        background: Color,
        width: usize,
        height: usize,
        tracks: Option<&BTreeMap<usize, TransformTrack>>,
    ) -> Result<Vec<[u8; 4]>, SceneError> {
        let times = shutter_sample_times(t, shutter)?;
        if let [only] = times.as_slice() {
            return self.render_rgba_impl(*only, background, width, height, tracks);
        }
        let pixels = width
            .checked_mul(height)
            .ok_or(SceneError::InvalidDimensions)?;
        let mut acc = LinearPremulAccumulator::new(pixels);
        for &ts in &times {
            let frame = self.render_rgba_impl(ts, background, width, height, tracks)?;
            acc.add(&frame)?;
        }
        acc.finish()
    }

    /// Serializes this multi-layer composition into versioned `reflect` text format.
    pub fn save_reflect_text(&self) -> Result<String, SceneError> {
        save_comp_reflect_text(self)
    }

    /// Deserializes a `MotionComp` from versioned `reflect` text format.
    pub fn load_reflect_text(text: &str, max_dim: usize) -> Result<Self, SceneError> {
        load_comp_reflect_text(text, max_dim)
    }

    /// Deserializes a `MotionComp` from versioned `reflect` text format and registers `fonts`.
    pub fn load_reflect_text_with_fonts(
        text: &str,
        max_dim: usize,
        fonts: Vec<FontFace>,
    ) -> Result<Self, SceneError> {
        load_comp_reflect_text_with_fonts(text, max_dim, fonts)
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
