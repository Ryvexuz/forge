//! Node 3.17: Motion graphics engine (Bezier easing, expressions, arbitrary vector2d Bezier
//! trim-path shapes, shaped Unicode per-glyph text animators, reflect serialization, and
//! VideoFrame alpha-over title sequence rasterizer).

pub mod composite;
pub mod config;
pub mod curve;
pub mod expr;
pub mod reflect_codec;
pub mod scene;
pub mod shaped_text;
pub mod title;
pub mod trim;

pub use composite::{
    alpha_over_rgba8, composite_premultiplied_rgba_over_video_frame,
    composite_straight_rgba_over_video_frame,
};
pub use config::{ConfigError, MoGraphConfig};
pub use curve::{CubicBezierEase, CurveError};
pub use expr::{ExprContext, ExprError, eval_expression};
pub use reflect_codec::{
    COMP_REFLECT_LIMITS, MotionCompRecord, MotionLayerRecord, comp_from_reflect_record,
    comp_to_reflect_record, load_comp_reflect_text, load_comp_reflect_text_with_fonts,
    save_comp_reflect_text,
};
pub use scene::{LayerContent, MotionComp, MotionLayer, SceneError, Transform2D, hash_frame_rgba8};
pub use shaped_text::{EvaluatedGlyph, GlyphAnimator, ShapedTextStyle};
pub use trim::{TrimMode, TrimPath, path_arc_length, trim_path};
