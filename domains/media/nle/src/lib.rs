//! Node 3.16: Nonlinear timeline edits, decoded preview and streaming movie delivery.

pub mod config;
pub mod movie;
pub mod preview;
pub mod render_queue;
pub mod timeline;

pub use config::{ConfigError, NleConfig};
pub use movie::{MovieQueue, MovieReport};
pub use preview::{CacheStats, Preview, PreviewFrame};
pub use render_queue::{RenderError, RenderReport, execute_render_queue};
pub use timeline::{
    ClipId, EditError, MediaClip, NleTimeline, ResolutionTier, ResolvedSample, TimelineState,
    TrackId, TrackKind, VideoMix,
};
