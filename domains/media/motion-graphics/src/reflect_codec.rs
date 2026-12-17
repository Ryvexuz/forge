//! Versioned `reflect` schema and text serialization/deserialization for `MotionComp`.

use reflect::desc::Reflect;
use reflect::limits::Limits;
use reflect::macros::Field;
use reflect::text::{load_text, save_text};
use text::font::FontFace;
use text::shape::TextDirection;
use vector2d::path::{FillRule, Path, PathCmd};
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle};

use crate::curve::CubicBezierEase;
use crate::scene::{LayerContent, MotionComp, MotionLayer, SceneError, Transform2D};
use crate::shaped_text::{GlyphAnimator, ShapedTextStyle};
use crate::trim::{TrimMode, TrimPath};

/// Reflection text limits for multi-layer `MotionComp` title sequences.
pub const COMP_REFLECT_LIMITS: Limits = Limits {
    max_text_file_bytes: 512 * 1024,
    max_list_length: 4096,
    max_path_length: 256,
    max_nesting_depth: 12,
};

reflect::reflect! {
    pub enum LayerKindRecord {
        RectShape,
        TextAnimator,
        VectorPath,
        ShapedText,
    }
}

reflect::reflect! {
    pub enum TrimModeRecord {
        Sequential,
        Simultaneous,
    }
}

reflect::reflect! {
    pub enum FillRuleRecord {
        NonZero,
        EvenOdd,
    }
}

reflect::reflect! {
    pub enum LineCapRecord {
        Butt,
        Square,
        Round,
    }
}

reflect::reflect! {
    pub enum LineJoinRecord {
        Miter,
        Bevel,
        Round,
    }
}

reflect::reflect! {
    pub enum PathCmdKindRecord {
        MoveTo,
        LineTo,
        QuadTo,
        CubicTo,
        ArcTo,
        Close,
    }
}

reflect::reflect! {
    pub enum TextDirectionRecord {
        Ltr,
        Rtl,
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct Transform2DRecord {
        pub tx: f64,
        pub ty: f64,
        pub sx: f64,
        pub sy: f64,
        pub rot_rad: f64,
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct PathCmdRecord {
        pub kind: PathCmdKindRecord,
        pub x: f64,
        pub y: f64,
        pub c1x: f64,
        pub c1y: f64,
        pub c2x: f64,
        pub c2y: f64,
        pub rx: f64,
        pub ry: f64,
        pub x_axis_rotation_deg: f64,
        pub large_arc: bool,
        pub sweep: bool,
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct RectShapeRecord {
        pub width: f64,
        pub height: f64,
        pub trim_start: f64,
        pub trim_end: f64,
        pub rgba: [u64; 4],
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct LegacyTextRecord {
        pub text: String,
        pub glyph_advance: f64,
        pub glyph_size: f64,
        pub stagger_per_glyph: f64,
        pub anim_duration: f64,
        pub lift_y: f64,
        pub rgba: [u64; 4],
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct VectorPathRecord {
        pub cmds: Vec<PathCmdRecord>,
        pub trim_start: f64,
        pub trim_end: f64,
        pub trim_offset: f64,
        pub trim_mode: TrimModeRecord,
        pub trim_start_expr: Option<String>,
        pub trim_end_expr: Option<String>,
        pub trim_offset_expr: Option<String>,
        pub fill_rgba: Option<[u64; 4]>,
        pub fill_rule: FillRuleRecord,
        pub stroke_rgba: Option<[u64; 4]>,
        pub stroke_width: f64,
        pub stroke_cap: LineCapRecord,
        pub stroke_join: LineJoinRecord,
        pub stroke_miter_limit: f64,
        pub opacity: f64,
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct GlyphAnimatorRecord {
        pub stagger_per_glyph: f64,
        pub anim_duration: f64,
        pub start_time: f64,
        pub ease_x1: f64,
        pub ease_y1: f64,
        pub ease_x2: f64,
        pub ease_y2: f64,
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
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct ShapedTextRecord {
        pub text: String,
        pub font_size: f64,
        pub prefer_bold: bool,
        pub prefer_italic: bool,
        pub base_direction: Option<TextDirectionRecord>,
        pub fill_rgba: Option<[u64; 4]>,
        pub stroke_rgba: Option<[u64; 4]>,
        pub stroke_width: f64,
        pub opacity: f64,
        pub animator: GlyphAnimatorRecord,
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct MotionLayerRecord {
        pub id: u64,
        pub parent: Option<u64>,
        pub transform: Transform2DRecord,
        pub tx_expr: Option<String>,
        pub ty_expr: Option<String>,
        pub kind: LayerKindRecord,
        pub rect: Option<RectShapeRecord>,
        pub legacy_text: Option<LegacyTextRecord>,
        pub vector_path: Option<VectorPathRecord>,
        pub shaped_text: Option<ShapedTextRecord>,
    }
}

reflect::reflect! {
    #[reflect(version = 1)]
    pub struct MotionCompRecord {
        pub width: u64,
        pub height: u64,
        pub max_layers: u64,
        pub max_expr_ops: u64,
        pub duration: f64,
        pub background_rgba: [u64; 4],
        pub layers: Vec<MotionLayerRecord>,
    }
}

fn rgba_to_u64(c: [u8; 4]) -> [u64; 4] {
    [
        u64::from(c[0]),
        u64::from(c[1]),
        u64::from(c[2]),
        u64::from(c[3]),
    ]
}

fn rgba_from_u64(c: [u64; 4]) -> Result<[u8; 4], SceneError> {
    let mut out = [0_u8; 4];
    for i in 0..4 {
        out[i] = u8::try_from(c[i])
            .map_err(|_| SceneError::Reflect(format!("color channel {i} out of u8 range")))?;
    }
    Ok(out)
}

fn opt_rgba_from_u64(c: Option<[u64; 4]>) -> Result<Option<[u8; 4]>, SceneError> {
    c.map(rgba_from_u64).transpose()
}

fn path_cmd_to_record(cmd: PathCmd) -> PathCmdRecord {
    let zero = PathCmdRecord {
        kind: PathCmdKindRecord::Close,
        x: 0.0,
        y: 0.0,
        c1x: 0.0,
        c1y: 0.0,
        c2x: 0.0,
        c2y: 0.0,
        rx: 0.0,
        ry: 0.0,
        x_axis_rotation_deg: 0.0,
        large_arc: false,
        sweep: false,
    };
    match cmd {
        PathCmd::MoveTo { x, y } => PathCmdRecord {
            kind: PathCmdKindRecord::MoveTo,
            x: f64::from(x),
            y: f64::from(y),
            ..zero
        },
        PathCmd::LineTo { x, y } => PathCmdRecord {
            kind: PathCmdKindRecord::LineTo,
            x: f64::from(x),
            y: f64::from(y),
            ..zero
        },
        PathCmd::QuadTo { cx, cy, x, y } => PathCmdRecord {
            kind: PathCmdKindRecord::QuadTo,
            x: f64::from(x),
            y: f64::from(y),
            c1x: f64::from(cx),
            c1y: f64::from(cy),
            ..zero
        },
        PathCmd::CubicTo {
            c1x,
            c1y,
            c2x,
            c2y,
            x,
            y,
        } => PathCmdRecord {
            kind: PathCmdKindRecord::CubicTo,
            x: f64::from(x),
            y: f64::from(y),
            c1x: f64::from(c1x),
            c1y: f64::from(c1y),
            c2x: f64::from(c2x),
            c2y: f64::from(c2y),
            ..zero
        },
        PathCmd::ArcTo {
            rx,
            ry,
            x_axis_rotation_deg,
            large_arc,
            sweep,
            x,
            y,
        } => PathCmdRecord {
            kind: PathCmdKindRecord::ArcTo,
            x: f64::from(x),
            y: f64::from(y),
            rx: f64::from(rx),
            ry: f64::from(ry),
            x_axis_rotation_deg: f64::from(x_axis_rotation_deg),
            large_arc,
            sweep,
            ..zero
        },
        PathCmd::Close => zero,
    }
}

fn path_cmd_from_record(rec: &PathCmdRecord) -> PathCmd {
    match rec.kind {
        PathCmdKindRecord::MoveTo => PathCmd::MoveTo {
            x: rec.x as f32,
            y: rec.y as f32,
        },
        PathCmdKindRecord::LineTo => PathCmd::LineTo {
            x: rec.x as f32,
            y: rec.y as f32,
        },
        PathCmdKindRecord::QuadTo => PathCmd::QuadTo {
            cx: rec.c1x as f32,
            cy: rec.c1y as f32,
            x: rec.x as f32,
            y: rec.y as f32,
        },
        PathCmdKindRecord::CubicTo => PathCmd::CubicTo {
            c1x: rec.c1x as f32,
            c1y: rec.c1y as f32,
            c2x: rec.c2x as f32,
            c2y: rec.c2y as f32,
            x: rec.x as f32,
            y: rec.y as f32,
        },
        PathCmdKindRecord::ArcTo => PathCmd::ArcTo {
            rx: rec.rx as f32,
            ry: rec.ry as f32,
            x_axis_rotation_deg: rec.x_axis_rotation_deg as f32,
            large_arc: rec.large_arc,
            sweep: rec.sweep,
            x: rec.x as f32,
            y: rec.y as f32,
        },
        PathCmdKindRecord::Close => PathCmd::Close,
    }
}

fn layer_to_record(layer: &MotionLayer) -> MotionLayerRecord {
    let transform = Transform2DRecord {
        tx: layer.transform.tx,
        ty: layer.transform.ty,
        sx: layer.transform.sx,
        sy: layer.transform.sy,
        rot_rad: layer.transform.rot_rad,
    };
    let mut rec = MotionLayerRecord {
        id: layer.id as u64,
        parent: layer.parent.map(|p| p as u64),
        transform,
        tx_expr: layer.tx_expr.clone(),
        ty_expr: layer.ty_expr.clone(),
        kind: LayerKindRecord::RectShape,
        rect: None,
        legacy_text: None,
        vector_path: None,
        shaped_text: None,
    };
    match &layer.content {
        LayerContent::RectShape {
            width,
            height,
            trim_start,
            trim_end,
            rgba,
        } => {
            rec.kind = LayerKindRecord::RectShape;
            rec.rect = Some(RectShapeRecord {
                width: *width,
                height: *height,
                trim_start: *trim_start,
                trim_end: *trim_end,
                rgba: rgba_to_u64(*rgba),
            });
        }
        LayerContent::TextAnimator {
            text,
            glyph_advance,
            glyph_size,
            stagger_per_glyph,
            anim_duration,
            lift_y,
            rgba,
        } => {
            rec.kind = LayerKindRecord::TextAnimator;
            rec.legacy_text = Some(LegacyTextRecord {
                text: text.clone(),
                glyph_advance: *glyph_advance,
                glyph_size: *glyph_size,
                stagger_per_glyph: *stagger_per_glyph,
                anim_duration: *anim_duration,
                lift_y: *lift_y,
                rgba: rgba_to_u64(*rgba),
            });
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
            rec.kind = LayerKindRecord::VectorPath;
            rec.vector_path = Some(VectorPathRecord {
                cmds: path.cmds.iter().copied().map(path_cmd_to_record).collect(),
                trim_start: trim.start,
                trim_end: trim.end,
                trim_offset: trim.offset,
                trim_mode: match trim.mode {
                    TrimMode::Sequential => TrimModeRecord::Sequential,
                    TrimMode::Simultaneous => TrimModeRecord::Simultaneous,
                },
                trim_start_expr: trim_start_expr.clone(),
                trim_end_expr: trim_end_expr.clone(),
                trim_offset_expr: trim_offset_expr.clone(),
                fill_rgba: fill_rgba.map(rgba_to_u64),
                fill_rule: match fill_rule {
                    FillRule::NonZero => FillRuleRecord::NonZero,
                    FillRule::EvenOdd => FillRuleRecord::EvenOdd,
                },
                stroke_rgba: stroke_rgba.map(rgba_to_u64),
                stroke_width: f64::from(stroke_style.width),
                stroke_cap: match stroke_style.cap {
                    LineCap::Butt => LineCapRecord::Butt,
                    LineCap::Square => LineCapRecord::Square,
                    LineCap::Round => LineCapRecord::Round,
                },
                stroke_join: match stroke_style.join {
                    LineJoin::Miter => LineJoinRecord::Miter,
                    LineJoin::Bevel => LineJoinRecord::Bevel,
                    LineJoin::Round => LineJoinRecord::Round,
                },
                stroke_miter_limit: f64::from(stroke_style.miter_limit),
                opacity: *opacity,
            });
        }
        LayerContent::ShapedText { style, opacity } => {
            rec.kind = LayerKindRecord::ShapedText;
            rec.shaped_text = Some(ShapedTextRecord {
                text: style.text.clone(),
                font_size: style.font_size,
                prefer_bold: style.prefer_bold,
                prefer_italic: style.prefer_italic,
                base_direction: style.base_direction.map(|d| match d {
                    TextDirection::Ltr => TextDirectionRecord::Ltr,
                    TextDirection::Rtl => TextDirectionRecord::Rtl,
                }),
                fill_rgba: style.fill_rgba.map(rgba_to_u64),
                stroke_rgba: style.stroke_rgba.map(rgba_to_u64),
                stroke_width: style.stroke_width,
                opacity: *opacity,
                animator: GlyphAnimatorRecord {
                    stagger_per_glyph: style.animator.stagger_per_glyph,
                    anim_duration: style.animator.anim_duration,
                    start_time: style.animator.start_time,
                    ease_x1: style.animator.ease.x1,
                    ease_y1: style.animator.ease.y1,
                    ease_x2: style.animator.ease.x2,
                    ease_y2: style.animator.ease.y2,
                    offset_x: style.animator.offset_x,
                    offset_y: style.animator.offset_y,
                    start_scale_x: style.animator.start_scale_x,
                    start_scale_y: style.animator.start_scale_y,
                    start_rotation_rad: style.animator.start_rotation_rad,
                    start_opacity: style.animator.start_opacity,
                    end_opacity: style.animator.end_opacity,
                    start_tracking: style.animator.start_tracking,
                    end_tracking: style.animator.end_tracking,
                    range_start: style.animator.range_start,
                    range_end: style.animator.range_end,
                },
            });
        }
    }
    rec
}

fn layer_from_record(rec: MotionLayerRecord) -> Result<MotionLayer, SceneError> {
    let id =
        usize::try_from(rec.id).map_err(|_| SceneError::Reflect("layer id out of range".into()))?;
    let parent = rec
        .parent
        .map(|p| {
            usize::try_from(p).map_err(|_| SceneError::Reflect("parent id out of range".into()))
        })
        .transpose()?;
    let transform = Transform2D {
        tx: rec.transform.tx,
        ty: rec.transform.ty,
        sx: rec.transform.sx,
        sy: rec.transform.sy,
        rot_rad: rec.transform.rot_rad,
    };
    let content = match rec.kind {
        LayerKindRecord::RectShape => {
            let r = rec
                .rect
                .ok_or_else(|| SceneError::Reflect("missing rect payload".into()))?;
            LayerContent::RectShape {
                width: r.width,
                height: r.height,
                trim_start: r.trim_start,
                trim_end: r.trim_end,
                rgba: rgba_from_u64(r.rgba)?,
            }
        }
        LayerKindRecord::TextAnimator => {
            let t = rec
                .legacy_text
                .ok_or_else(|| SceneError::Reflect("missing legacy_text payload".into()))?;
            LayerContent::TextAnimator {
                text: t.text,
                glyph_advance: t.glyph_advance,
                glyph_size: t.glyph_size,
                stagger_per_glyph: t.stagger_per_glyph,
                anim_duration: t.anim_duration,
                lift_y: t.lift_y,
                rgba: rgba_from_u64(t.rgba)?,
            }
        }
        LayerKindRecord::VectorPath => {
            let vp = rec
                .vector_path
                .ok_or_else(|| SceneError::Reflect("missing vector_path payload".into()))?;
            let path = Path::from_cmds(vp.cmds.iter().map(path_cmd_from_record).collect());
            path.validate()
                .map_err(|e| SceneError::Vector(e.to_string()))?;
            let trim = TrimPath {
                start: vp.trim_start,
                end: vp.trim_end,
                offset: vp.trim_offset,
                mode: match vp.trim_mode {
                    TrimModeRecord::Sequential => TrimMode::Sequential,
                    TrimModeRecord::Simultaneous => TrimMode::Simultaneous,
                },
            };
            trim.validate()?;
            let stroke_style = StrokeStyle {
                width: vp.stroke_width as f32,
                cap: match vp.stroke_cap {
                    LineCapRecord::Butt => LineCap::Butt,
                    LineCapRecord::Square => LineCap::Square,
                    LineCapRecord::Round => LineCap::Round,
                },
                join: match vp.stroke_join {
                    LineJoinRecord::Miter => LineJoin::Miter,
                    LineJoinRecord::Bevel => LineJoin::Bevel,
                    LineJoinRecord::Round => LineJoin::Round,
                },
                miter_limit: vp.stroke_miter_limit as f32,
            };
            if !vp.opacity.is_finite() {
                return Err(SceneError::InvalidParameter("layer opacity must be finite"));
            }
            LayerContent::VectorPath {
                path,
                trim,
                trim_start_expr: vp.trim_start_expr,
                trim_end_expr: vp.trim_end_expr,
                trim_offset_expr: vp.trim_offset_expr,
                fill_rgba: opt_rgba_from_u64(vp.fill_rgba)?,
                fill_rule: match vp.fill_rule {
                    FillRuleRecord::NonZero => FillRule::NonZero,
                    FillRuleRecord::EvenOdd => FillRule::EvenOdd,
                },
                stroke_rgba: opt_rgba_from_u64(vp.stroke_rgba)?,
                stroke_style,
                opacity: vp.opacity,
            }
        }
        LayerKindRecord::ShapedText => {
            let st = rec
                .shaped_text
                .ok_or_else(|| SceneError::Reflect("missing shaped_text payload".into()))?;
            let ease = CubicBezierEase::new(
                st.animator.ease_x1,
                st.animator.ease_y1,
                st.animator.ease_x2,
                st.animator.ease_y2,
            )
            .map_err(|e| SceneError::Reflect(e.to_string()))?;
            let style = ShapedTextStyle {
                text: st.text,
                font_size: st.font_size,
                prefer_bold: st.prefer_bold,
                prefer_italic: st.prefer_italic,
                base_direction: st.base_direction.map(|d| match d {
                    TextDirectionRecord::Ltr => TextDirection::Ltr,
                    TextDirectionRecord::Rtl => TextDirection::Rtl,
                }),
                fill_rgba: opt_rgba_from_u64(st.fill_rgba)?,
                stroke_rgba: opt_rgba_from_u64(st.stroke_rgba)?,
                stroke_width: st.stroke_width,
                animator: GlyphAnimator {
                    stagger_per_glyph: st.animator.stagger_per_glyph,
                    anim_duration: st.animator.anim_duration,
                    start_time: st.animator.start_time,
                    ease,
                    offset_x: st.animator.offset_x,
                    offset_y: st.animator.offset_y,
                    start_scale_x: st.animator.start_scale_x,
                    start_scale_y: st.animator.start_scale_y,
                    start_rotation_rad: st.animator.start_rotation_rad,
                    start_opacity: st.animator.start_opacity,
                    end_opacity: st.animator.end_opacity,
                    start_tracking: st.animator.start_tracking,
                    end_tracking: st.animator.end_tracking,
                    range_start: st.animator.range_start,
                    range_end: st.animator.range_end,
                },
            };
            style.validate()?;
            if !st.opacity.is_finite() {
                return Err(SceneError::InvalidParameter("layer opacity must be finite"));
            }
            LayerContent::ShapedText {
                style,
                opacity: st.opacity,
            }
        }
    };
    Ok(MotionLayer {
        id,
        parent,
        transform,
        tx_expr: rec.tx_expr,
        ty_expr: rec.ty_expr,
        content,
    })
}

/// Converts a `MotionComp` into its versioned reflected record.
pub fn comp_to_reflect_record(comp: &MotionComp) -> MotionCompRecord {
    MotionCompRecord {
        width: comp.width as u64,
        height: comp.height as u64,
        max_layers: comp.max_layers as u64,
        max_expr_ops: comp.max_expr_ops as u64,
        duration: comp.duration,
        background_rgba: rgba_to_u64(comp.background()),
        layers: comp.layers.iter().map(layer_to_record).collect(),
    }
}

/// Reconstructs and validates a `MotionComp` from a reflected record.
pub fn comp_from_reflect_record(
    record: MotionCompRecord,
    max_dim: usize,
) -> Result<MotionComp, SceneError> {
    let width = usize::try_from(record.width).map_err(|_| SceneError::InvalidDimensions)?;
    let height = usize::try_from(record.height).map_err(|_| SceneError::InvalidDimensions)?;
    let max_layers = usize::try_from(record.max_layers)
        .map_err(|_| SceneError::Reflect("max_layers out of range".into()))?;
    let max_expr_ops = usize::try_from(record.max_expr_ops)
        .map_err(|_| SceneError::Reflect("max_expr_ops out of range".into()))?;
    if !record.duration.is_finite() || record.duration <= 0.0 {
        return Err(SceneError::InvalidParameter(
            "duration must be finite and > 0",
        ));
    }
    let mut comp = MotionComp::new(
        width,
        height,
        max_dim,
        max_layers,
        max_expr_ops,
        record.duration,
    )?;
    comp.set_background(rgba_from_u64(record.background_rgba)?);
    for layer_rec in record.layers {
        comp.add_layer(layer_from_record(layer_rec)?)?;
    }
    Ok(comp)
}

/// Serializes a `MotionComp` into canonical versioned `reflect` text.
pub fn save_comp_reflect_text(comp: &MotionComp) -> Result<String, SceneError> {
    let record = comp_to_reflect_record(comp);
    save_text(
        &MotionCompRecord::desc(),
        &record.to_value(),
        &COMP_REFLECT_LIMITS,
    )
    .map_err(|e| SceneError::Reflect(e.to_string()))
}

/// Loads a `MotionComp` from canonical versioned `reflect` text.
pub fn load_comp_reflect_text(text: &str, max_dim: usize) -> Result<MotionComp, SceneError> {
    let loaded = load_text(&MotionCompRecord::desc(), text, &COMP_REFLECT_LIMITS)
        .map_err(|e| SceneError::Reflect(e.to_string()))?;
    if !loaded.notes.is_empty() {
        return Err(SceneError::Reflect(
            "unsupported or migrated fields in comp record".into(),
        ));
    }
    let record = MotionCompRecord::from_value(loaded.value)
        .ok_or_else(|| SceneError::Reflect("invalid MotionCompRecord value".into()))?;
    comp_from_reflect_record(record, max_dim)
}

/// Loads a `MotionComp` from canonical versioned `reflect` text and attaches `fonts`.
pub fn load_comp_reflect_text_with_fonts(
    text: &str,
    max_dim: usize,
    fonts: Vec<FontFace>,
) -> Result<MotionComp, SceneError> {
    let mut comp = load_comp_reflect_text(text, max_dim)?;
    for face in fonts {
        comp.add_font(face);
    }
    Ok(comp)
}
