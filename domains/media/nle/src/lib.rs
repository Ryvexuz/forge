//! Node 3.16: Nonlinear timeline edits, decoded preview, streaming movie delivery,
//! a bounded streaming frame cache, a multi-track audio mixer, proxy-to-full
//! relinking, a codec-agnostic streaming render pipeline and a file-backed
//! FFV1/Matroska variant decoder.

pub mod audio_mix;
pub mod cache;
pub mod config;
pub mod edl;
pub mod file_variant;
pub mod linear_preview;
pub mod loudness_meter;
pub mod movie;
pub mod preview;
pub mod proxy_relink;
pub mod render_queue;
pub mod retime;
pub mod stream_export;
pub mod streaming_render;
pub mod timecode;
pub mod timeline;

pub use audio_mix::{
    AudioMixer, Fade, FadeCurve, MixClip, MixStats, MixTrack, StereoF32, pcm16_to_f32,
};
pub use cache::{
    FrameCache, FrameKey, FrameSource, StreamCacheStats, StreamFrame, StreamingPreview,
    compose_transition_srgb8, dissolve_srgb8, wipe_split_column,
};
pub use config::{ConfigError, NleConfig};
pub use edl::{
    EdlDocument, EdlEditType, EdlError, EdlEvent, EdlTrack, MAX_EDL_BYTES, MAX_EDL_EVENTS,
    export_timeline_edl, format_edl, import_edl_into_timeline, parse_edl,
};
pub use file_variant::{FileVariantDecoder, FileVariantError, FileVariantSpec};
pub use linear_preview::{
    LinearDisplayFrame, LinearFrame, LinearPreview, render_linear_frame_to_display,
};
pub use movie::{MovieQueue, MovieReport};
pub use preview::{CacheStats, Preview, PreviewFrame};
pub use proxy_relink::{
    AssetMediaVariant, ProxyAssetRegistry, RelinkError, RelinkReport, VariantDecoder,
};
pub use render_queue::{RenderError, RenderReport, execute_render_queue};
pub use stream_export::{
    MatroskaExportConfig, MatroskaExportError, MatroskaExportReport, MatroskaStreamSink,
};
pub use streaming_render::{
    FrameAudioSink, RenderedFrame, StreamingRenderPipeline, StreamingRenderReport,
};
pub use timecode::{Timecode, TimecodeError, TimecodeRate};
pub use timeline::{
    ClipId, EditError, MediaClip, NleTimeline, ResolutionTier, ResolvedSample, TimelineState,
    TrackId, TrackKind, TransitionKind, VideoMix,
};
pub use timeline::{IntegrityIssue, IntegrityReport};
