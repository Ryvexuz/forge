//! Node 3.16: Integer-tick multitrack nonlinear editor and deterministic 4K render queue.

pub mod config;
pub mod render_queue;
pub mod timeline;

pub use config::{ConfigError, NleConfig};
pub use render_queue::{execute_render_queue, RenderError, RenderReport};
pub use timeline::{ClipId, EditError, MediaClip, NleTimeline, ResolutionTier, ResolvedSample, TimelineState, TrackId};
