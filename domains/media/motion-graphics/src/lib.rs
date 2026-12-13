//! Node 3.17: Motion graphics engine (Bezier easing, expressions, shapes, text animators, rasterizer).

pub mod config;
pub mod curve;
pub mod expr;
pub mod scene;
pub mod title;

pub use config::{ConfigError, MoGraphConfig};
pub use curve::{CubicBezierEase, CurveError};
pub use expr::{eval_expression, ExprContext, ExprError};
pub use scene::{hash_frame_rgba8, LayerContent, MotionComp, MotionLayer, SceneError, Transform2D};
