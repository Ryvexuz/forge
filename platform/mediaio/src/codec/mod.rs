//! Broadsword's backend-agnostic codec interface, deterministic hardware-first [`CodecRegistry`],
//! capability probing, and pluggable codec backends.
//!
//! New backends register exclusively in `codec/backends.rs` so `codec/mod.rs` and
//! `codec/registry.rs` remain untouched by future backend work packages.

pub(crate) mod backends;
pub mod registry;
pub mod types;

pub use registry::CodecRegistry;
pub use types::{
    AudioCodec, AudioDecoder, AudioEncoder, AudioStreamConfig, BackendAttempt, BackendProbe,
    BackendStatus, CodecBackendId, CodecCapability, CodecDirection, CodecError, CodecId,
    CodecPolicy, ColorMetadata, EncodedPacket, PacketMeta, Rational, VideoCodec, VideoDecoder,
    VideoEncoder, VideoStreamConfig,
};
