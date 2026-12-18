//! Streaming file-backed video plate compositing through [`CompGraph`] to lossless FFV1 Matroska.
//!
//! Decodes bound [`CompOp::Source`] video plates frame-by-frame via [`VideoStreamReader`] using
//! [`CodecRegistry::royalty_free_only`] (CPU-only LGPL FFmpeg, zero GPU driver probes), converts
//! BT.709 limited-range YUV420p to linear `f32` [`ImageRgba`], optionally updates
//! [`CompOp::PlanarWarp`] nodes via frame-to-frame [`track_planar_homography`] cumulative
//! homographies, evaluates [`CompGraph`], converts display RGBA8 back to BT.709 limited-range
//! YUV420p with 2x2 chroma averaging in reusable scratch buffers, and streams lossless FFV1 into
//! an atomically staged Matroska file.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use color::{ColorPipeline, ColorPipelineSpec};
use foundation::sha256::sha256_reader;
use mediaio::codec::{
    CodecBackendId, CodecError, CodecRegistry, ColorMetadata, Rational, VideoCodec,
    VideoStreamConfig,
};
use mediaio::limits::DecodeLimits;
use mediaio::pipeline::{MediaStreamWriter, StreamReaderOptions, VideoStreamReader};
use mediaio::video::VideoFrame;
use mediaio::yuv::{YuvSpec, rgb_to_yuv_bt709_limited, yuv420_to_rgba8_into};

use crate::graph::{CompGraph, CompOp, GraphError, NodeId};
use crate::image::ImageRgba;
use crate::tracker::{Homography, PlanarQuad, PlanarTrackParams, track_planar_homography};

const DEFAULT_MAX_DIM: usize = 8192;
const DEFAULT_FPS: u32 = 30;
const MIN_FPS: u32 = 1;
const MAX_FPS: u32 = 1000;
const BT709_CODE: u8 = 1;
const SRGB_TRANSFER_CODE: u8 = 13;
const STAGING_ATTEMPTS: usize = 64;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Binds a [`CompOp::Source`] node in [`CompGraph`] to a video file stream on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoPlateBinding {
    /// Target [`CompOp::Source`] node in the compositor graph.
    pub node: NodeId,
    /// Path to the input video file (must be non-empty, `..`-free, and have no symlink or
    /// reparse-point components, including ancestor directories).
    pub path: PathBuf,
    /// Container stream index to decode, or `None` to select the first video track.
    pub stream_index: Option<usize>,
}

impl VideoPlateBinding {
    /// Creates a binding targeting the first video track of `path`.
    #[must_use]
    pub fn new(node: NodeId, path: impl Into<PathBuf>) -> Self {
        Self {
            node,
            path: path.into(),
            stream_index: None,
        }
    }

    /// Creates a binding targeting an explicit container `stream_index` of `path`.
    #[must_use]
    pub fn with_stream_index(node: NodeId, path: impl Into<PathBuf>, stream_index: usize) -> Self {
        Self {
            node,
            path: path.into(),
            stream_index: Some(stream_index),
        }
    }
}

/// Drives a [`CompOp::PlanarWarp`] node from frame-to-frame planar homography tracking on a bound
/// video plate.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanarTrackBinding {
    /// Bound [`VideoPlateBinding::node`] whose decoded frames are tracked.
    pub source_node: NodeId,
    /// Target [`CompOp::PlanarWarp`] node updated per frame via [`CompGraph::set_op`].
    pub warp_node: NodeId,
    /// Initial 4-point planar quad on `reference_frame` (in image pixel coordinates).
    pub initial_quad: PlanarQuad,
    /// Parameters forwarded to [`track_planar_homography`].
    pub params: PlanarTrackParams,
    /// Source video frame index where `initial_quad` is defined (defaults to `0`).
    /// Must be `<= frame_range.start` when a partial frame range is configured.
    pub reference_frame: usize,
}

impl PlanarTrackBinding {
    /// Creates a planar track binding anchored at frame `0` with default tracking parameters.
    #[must_use]
    pub fn new(source_node: NodeId, warp_node: NodeId, initial_quad: PlanarQuad) -> Self {
        Self {
            source_node,
            warp_node,
            initial_quad,
            params: PlanarTrackParams::default(),
            reference_frame: 0,
        }
    }

    /// Overrides the [`PlanarTrackParams`] used for each frame-to-frame step.
    #[must_use]
    pub fn with_params(mut self, params: PlanarTrackParams) -> Self {
        self.params = params;
        self
    }

    /// Sets the source frame index where `initial_quad` is defined.
    #[must_use]
    pub fn with_reference_frame(mut self, reference_frame: usize) -> Self {
        self.reference_frame = reference_frame;
        self
    }
}

/// Per-frame planar tracking diagnostics recorded in [`VideoCompReport::track_scores`].
#[derive(Debug, Clone, PartialEq)]
pub struct TrackFrameScore {
    /// Updated [`CompOp::PlanarWarp`] node ID.
    pub warp_node: NodeId,
    /// Source video frame index (`0`-based).
    pub frame_index: usize,
    /// Normalized cross-correlation score (`1.0` on `reference_frame`).
    pub ncc_score: f64,
    /// Photometric luma RMSE (`0.0` on `reference_frame`).
    pub rmse: f64,
    /// IC-LK iterations executed (`0` on `reference_frame`).
    pub iterations: usize,
    /// Cumulative homography mapping `reference_frame` coordinates to `frame_index` coordinates.
    pub homography: Homography,
    /// Tracked 4 corners in `frame_index` coordinates (`initial_quad` transformed by `homography`).
    pub corners: [[f64; 2]; 4],
}

/// Configuration for [`render_video_comp`].
#[derive(Debug, Clone, PartialEq)]
pub struct VideoCompConfig {
    /// Output Matroska file path (must be `..`-free and have no symlink or reparse-point
    /// components, including ancestor directories).
    pub destination: PathBuf,
    /// Explicit decode limits enforced when opening input video plates and bounding frame count.
    pub decode_limits: DecodeLimits,
    /// Optional `[start, end)` source frame range to render; `None` renders the full clip.
    pub frame_range: Option<Range<usize>>,
    /// Input/output YUV colorimetry specification (currently [`YuvSpec::BT709_LIMITED`]).
    pub yuv_spec: YuvSpec,
    /// Optional color pipeline for linear-to-display RGBA8 conversion; `None` uses standard sRGB
    /// transfer ([`color::linear::linear_to_srgb_u8`]).
    pub color_pipeline: Option<ColorPipelineSpec>,
    /// Maximum allowed width or height in pixels.
    pub max_dim: usize,
    /// Optional explicit output framerate in frames per second; `None` infers from the first plate
    /// with a known framerate (falling back to `30` when container metadata omits framerate).
    /// Because [`VideoStreamConfig::encode`] takes integer `u32` FPS, fractional NTSC rates such
    /// as `30000/1001` are rounded to whole FPS (`30`) on output and can drift over long clips.
    pub fps: Option<u32>,
    /// Whether an existing regular file at `destination` may be replaced atomically.
    /// Symlinks and directories are always rejected regardless of this flag.
    /// When `false`, destination existence is checked before renaming the staged file rather than
    /// via a no-clobber rename syscall, so a concurrent external writer creating `destination` in
    /// between those two steps may be overwritten.
    pub overwrite: bool,
}

impl VideoCompConfig {
    /// Creates a config with explicit destination and decode limits, BT.709 limited YUV, default
    /// sRGB display transfer, `max_dim = 8192`, inferred `fps`, and `overwrite = false`.
    #[must_use]
    pub fn new(destination: impl Into<PathBuf>, decode_limits: DecodeLimits) -> Self {
        Self {
            destination: destination.into(),
            decode_limits,
            frame_range: None,
            yuv_spec: YuvSpec::BT709_LIMITED,
            color_pipeline: None,
            max_dim: DEFAULT_MAX_DIM,
            fps: None,
            overwrite: false,
        }
    }
}

/// Summary returned after [`render_video_comp`] atomically publishes the rendered Matroska file.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoCompReport {
    /// Number of composited frames encoded and written to `destination`.
    pub frames_written: usize,
    /// Output frame width in pixels.
    pub width: u32,
    /// Output frame height in pixels.
    pub height: u32,
    /// Output stream framerate in frames per second.
    pub fps: u32,
    /// Codec backend used to decode each bound [`CompOp::Source`] plate.
    pub input_backends: BTreeMap<NodeId, CodecBackendId>,
    /// Codec backend used to encode the output FFV1 Matroska stream.
    pub output_backend: CodecBackendId,
    /// Per-emitted-frame planar tracking diagnostics for every [`PlanarTrackBinding`].
    pub track_scores: Vec<TrackFrameScore>,
    /// Lowercase hex SHA-256 digest of the published Matroska file on disk.
    pub output_sha256: String,
}

/// Structured fail-closed errors returned by [`render_video_comp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoCompError {
    InvalidConfig(String),
    UnsafePath {
        path: PathBuf,
        detail: String,
    },
    DestinationExists(PathBuf),
    MissingNode(NodeId),
    InvalidNodeKind {
        node: NodeId,
        expected: &'static str,
    },
    UnboundTrackSource {
        warp_node: NodeId,
        source_node: NodeId,
    },
    DuplicateBinding(NodeId),
    InvalidDimensions {
        width: u32,
        height: u32,
        detail: String,
    },
    MismatchedPlateDimensions {
        node: NodeId,
        expected: (u32, u32),
        actual: (u32, u32),
    },
    UnsupportedPlateColorimetry {
        node: NodeId,
        detail: String,
    },
    MismatchedPlateFramerate {
        node: NodeId,
        expected: Rational,
        actual: Rational,
    },
    EmptyFrameRange {
        start: usize,
        end: usize,
    },
    FrameLimitExceeded {
        frame_index: usize,
        max_frames: u64,
    },
    MidStreamEof {
        node: NodeId,
        frame_index: usize,
    },
    UnsupportedYuv(YuvSpec),
    TrackingFailed {
        warp_node: NodeId,
        source_node: NodeId,
        frame_index: usize,
        detail: String,
    },
    Graph(GraphError),
    Color(String),
    Codec(String),
    Yuv(String),
    Io(String),
}

impl fmt::Display for VideoCompError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid video comp config: {msg}"),
            Self::UnsafePath { path, detail } => {
                write!(f, "unsafe path {}: {detail}", path.display())
            }
            Self::DestinationExists(path) => {
                write!(f, "destination already exists: {}", path.display())
            }
            Self::MissingNode(id) => write!(f, "missing compositor node {id}"),
            Self::InvalidNodeKind { node, expected } => {
                write!(f, "node {node} does not match expected kind {expected}")
            }
            Self::UnboundTrackSource {
                warp_node,
                source_node,
            } => write!(
                f,
                "planar track for warp node {warp_node} references unbound source node {source_node}"
            ),
            Self::DuplicateBinding(id) => write!(f, "duplicate binding for node {id}"),
            Self::InvalidDimensions {
                width,
                height,
                detail,
            } => write!(f, "invalid video dimensions {width}x{height}: {detail}"),
            Self::MismatchedPlateDimensions {
                node,
                expected: (ew, eh),
                actual: (aw, ah),
            } => write!(
                f,
                "plate node {node} dimensions {aw}x{ah} do not match expected {ew}x{eh}"
            ),
            Self::UnsupportedPlateColorimetry { node, detail } => {
                write!(f, "plate node {node} has unsupported colorimetry: {detail}")
            }
            Self::MismatchedPlateFramerate {
                node,
                expected,
                actual,
            } => write!(
                f,
                "plate node {node} framerate {}/{} does not match expected {}/{}",
                actual.num, actual.den, expected.num, expected.den
            ),
            Self::EmptyFrameRange { start, end } => {
                write!(f, "empty or out-of-range frame slice {start}..{end}")
            }
            Self::FrameLimitExceeded {
                frame_index,
                max_frames,
            } => write!(
                f,
                "frame index {frame_index} exceeds DecodeLimits::max_frames ({max_frames})"
            ),
            Self::MidStreamEof { node, frame_index } => {
                write!(
                    f,
                    "plate node {node} reached end-of-stream early at frame {frame_index}"
                )
            }
            Self::UnsupportedYuv(spec) => {
                write!(f, "unsupported YUV colorimetry {spec:?}")
            }
            Self::TrackingFailed {
                warp_node,
                source_node,
                frame_index,
                detail,
            } => write!(
                f,
                "planar tracking failed for warp node {warp_node} (source {source_node}) at frame {frame_index}: {detail}"
            ),
            Self::Graph(err) => write!(f, "compositor graph error: {err}"),
            Self::Color(msg) => write!(f, "color pipeline error: {msg}"),
            Self::Codec(msg) => write!(f, "codec error: {msg}"),
            Self::Yuv(msg) => write!(f, "YUV conversion error: {msg}"),
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
        }
    }
}

impl std::error::Error for VideoCompError {}

impl From<GraphError> for VideoCompError {
    fn from(err: GraphError) -> Self {
        Self::Graph(err)
    }
}

struct OpenPlate {
    node: NodeId,
    reader: VideoStreamReader,
    needs_preroll_from: Option<usize>,
}

struct TrackRuntime {
    source_plate_idx: usize,
    source_node: NodeId,
    warp_node: NodeId,
    warp_input: NodeId,
    base_homography: Homography,
    initial_quad: PlanarQuad,
    params: PlanarTrackParams,
    reference_frame: usize,
    prev_frame: Option<ImageRgba>,
    curr_quad: PlanarQuad,
    cumulative: Homography,
}

struct GraphRestoreGuard<'a> {
    graph: &'a mut CompGraph,
    saved_ops: Vec<(NodeId, CompOp)>,
}

impl<'a> GraphRestoreGuard<'a> {
    fn new(graph: &'a mut CompGraph, saved_ops: Vec<(NodeId, CompOp)>) -> Self {
        Self { graph, saved_ops }
    }

    fn graph_mut(&mut self) -> &mut CompGraph {
        self.graph
    }
}

impl Drop for GraphRestoreGuard<'_> {
    fn drop(&mut self) {
        for (node, op) in self.saved_ops.drain(..) {
            let _ = self.graph.set_op(node, op);
        }
    }
}

struct StagedVideoWriter {
    writer: Option<MediaStreamWriter>,
    staging_path: Option<PathBuf>,
    destination_abs: PathBuf,
    destination_display: PathBuf,
    overwrite: bool,
    backend: CodecBackendId,
}

impl StagedVideoWriter {
    fn create(
        registry: &CodecRegistry,
        destination_abs: PathBuf,
        config: &VideoCompConfig,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self, VideoCompError> {
        let destination_display = config.destination.clone();
        let overwrite = config.overwrite;
        let is_default_srgb = config.color_pipeline.is_none();
        ensure_parent_dir(&destination_abs, &destination_display)?;
        let staging_path = create_sibling_staging_file(&destination_abs, &destination_display)?;

        // Guard the newly created staging file immediately so any failure in `create_with_registry`
        // cleans it up on drop.
        let mut guard = Self {
            writer: None,
            staging_path: Some(staging_path),
            destination_abs,
            destination_display,
            overwrite,
            backend: CodecBackendId::FfmpegRoyaltyFree,
        };

        let mut video_cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, width, height, fps);
        video_cfg.color = Some(ColorMetadata {
            primaries: Some(BT709_CODE),
            transfer: is_default_srgb.then_some(SRGB_TRANSFER_CODE),
            matrix: Some(BT709_CODE),
            full_range: Some(false),
        });

        let staging_ref = guard
            .staging_path
            .as_deref()
            .ok_or_else(|| VideoCompError::Io("staging file missing".into()))?;
        let writer = MediaStreamWriter::create_with_registry(
            registry,
            staging_ref,
            Some("matroska"),
            Some(&video_cfg),
            None,
        )
        .map_err(|e| VideoCompError::Codec(e.to_string()))?;

        let backend = writer.video_backend().ok_or_else(|| {
            VideoCompError::Codec("output video stream opened without a backend".into())
        })?;
        guard.writer = Some(writer);
        guard.backend = backend;
        Ok(guard)
    }

    fn write_frame(&mut self, frame: &VideoFrame) -> Result<(), VideoCompError> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| VideoCompError::Codec("output video writer is closed".into()))?;
        writer
            .write_video_frame(frame)
            .map_err(|e| VideoCompError::Codec(e.to_string()))
    }

    fn finish(mut self) -> Result<(CodecBackendId, String), VideoCompError> {
        let writer = self
            .writer
            .take()
            .ok_or_else(|| VideoCompError::Codec("output video writer is already closed".into()))?;
        writer
            .finish()
            .map_err(|e| VideoCompError::Codec(e.to_string()))?;

        let staging = self
            .staging_path
            .as_deref()
            .ok_or_else(|| VideoCompError::Io("staging file missing before publish".into()))?;

        let mut file = File::open(staging).map_err(|e| {
            VideoCompError::Io(format!(
                "opening staged output {} for SHA-256: {e}",
                staging.display()
            ))
        })?;
        let (_, sha256) = sha256_reader(&mut file).map_err(|e| {
            VideoCompError::Io(format!("hashing staged output {}: {e}", staging.display()))
        })?;
        drop(file);

        check_destination_slot(
            &self.destination_abs,
            &self.destination_display,
            self.overwrite,
        )?;

        fs::rename(staging, &self.destination_abs).map_err(|e| {
            VideoCompError::Io(format!(
                "renaming staged output {} to {}: {e}",
                staging.display(),
                self.destination_display.display()
            ))
        })?;
        self.staging_path = None;
        Ok((self.backend, sha256))
    }
}

impl Drop for StagedVideoWriter {
    fn drop(&mut self) {
        // Close the FFmpeg writer before unlinking the staging file (required on Windows).
        drop(self.writer.take());
        if let Some(path) = self.staging_path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Streams file-backed video plates through `graph` and encodes the composited `output_node`
/// frame-by-frame to a lossless FFV1 Matroska file at `config.destination`.
///
/// Uses [`CodecRegistry::royalty_free_only`] for every reader and writer, stages output into a
/// sibling temporary file created with `create_new`, and atomically renames to `config.destination`
/// only after `finish()` succeeds. Any validation, decoding, tracking, evaluation, or encoding
/// error cleans up the staging file and leaves `config.destination` untouched.
///
/// # Graph preservation
/// The original [`CompOp`] of every bound [`CompOp::Source`] and [`CompOp::PlanarWarp`] node is
/// saved before rendering and restored on every exit path (both success and error), so callers can
/// safely reuse the same [`CompGraph`] across multiple renders.
///
/// # Colorimetry, alpha, and framerate notes
/// - Input plates are validated against BT.709 limited-range colorimetry: full-range streams and
///   non-BT.709 matrix or primaries tags are rejected; untagged streams are accepted.
/// - All plates with a known container framerate must match as exact rationals.
/// - Output is encoded as BT.709 limited-range YUV420p FFV1; the composited alpha channel is
///   dropped on output.
/// - When `config.color_pipeline` is `None`, the output stream is tagged with H.273 transfer code
///   `13` (sRGB), matching Desktop Studio (note that `nle::file_variant` currently requires
///   transfer code `1`).
/// - Because the Matroska encoder configuration accepts integer `u32` FPS, fractional NTSC rates
///   such as `30000/1001` are rounded to whole FPS on output.
pub fn render_video_comp(
    graph: &mut CompGraph,
    output_node: NodeId,
    plates: &[VideoPlateBinding],
    tracks: &[PlanarTrackBinding],
    config: &VideoCompConfig,
) -> Result<VideoCompReport, VideoCompError> {
    if plates.is_empty() {
        return Err(VideoCompError::InvalidConfig(
            "at least one VideoPlateBinding is required".into(),
        ));
    }
    if config.yuv_spec != YuvSpec::BT709_LIMITED {
        return Err(VideoCompError::UnsupportedYuv(config.yuv_spec));
    }
    if config.max_dim == 0 {
        return Err(VideoCompError::InvalidConfig(
            "max_dim must be greater than zero".into(),
        ));
    }
    if let Some(fps) = config.fps
        && !(MIN_FPS..=MAX_FPS).contains(&fps)
    {
        return Err(VideoCompError::InvalidConfig(format!(
            "fps {fps} must be within {MIN_FPS}..={MAX_FPS}"
        )));
    }
    let (range_start, range_end) = match &config.frame_range {
        Some(range) => {
            if range.start >= range.end {
                return Err(VideoCompError::EmptyFrameRange {
                    start: range.start,
                    end: range.end,
                });
            }
            (range.start, Some(range.end))
        }
        None => (0usize, None),
    };

    if graph.node(output_node).is_none() {
        return Err(VideoCompError::MissingNode(output_node));
    }

    // Validate destination path before touching disk or opening codecs.
    let destination_abs = validate_destination_path(&config.destination, config.overwrite)?;

    // Build optional ColorPipeline up front so configuration errors fail before I/O.
    let compiled_pipeline: Option<ColorPipeline> = match &config.color_pipeline {
        Some(spec) => Some(
            spec.build()
                .map_err(|e| VideoCompError::Color(e.to_string()))?,
        ),
        None => None,
    };

    // Validate all plate bindings and paths.
    let mut plate_index_by_node: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut validated_plate_paths: Vec<PathBuf> = Vec::with_capacity(plates.len());
    for (idx, plate) in plates.iter().enumerate() {
        if plate_index_by_node.insert(plate.node, idx).is_some() {
            return Err(VideoCompError::DuplicateBinding(plate.node));
        }
        match graph.node(plate.node) {
            None => return Err(VideoCompError::MissingNode(plate.node)),
            Some(CompOp::Source(_)) => {}
            Some(_) => {
                return Err(VideoCompError::InvalidNodeKind {
                    node: plate.node,
                    expected: "CompOp::Source",
                });
            }
        }
        validated_plate_paths.push(validate_input_path(&plate.path)?);
    }

    // Validate all planar track bindings and capture initial PlanarWarp inputs & base homographies.
    let mut seen_warp_nodes: BTreeSet<NodeId> = BTreeSet::new();
    let mut track_runtimes: Vec<TrackRuntime> = Vec::with_capacity(tracks.len());
    let mut plate_preroll_from: Vec<Option<usize>> = vec![None; plates.len()];
    for track in tracks {
        if !seen_warp_nodes.insert(track.warp_node) {
            return Err(VideoCompError::DuplicateBinding(track.warp_node));
        }
        let Some(&source_plate_idx) = plate_index_by_node.get(&track.source_node) else {
            return Err(VideoCompError::UnboundTrackSource {
                warp_node: track.warp_node,
                source_node: track.source_node,
            });
        };
        let (warp_input, base_homography) = match graph.node(track.warp_node) {
            None => return Err(VideoCompError::MissingNode(track.warp_node)),
            Some(CompOp::PlanarWarp { input, homography }) => (*input, *homography),
            Some(_) => {
                return Err(VideoCompError::InvalidNodeKind {
                    node: track.warp_node,
                    expected: "CompOp::PlanarWarp",
                });
            }
        };
        if track.reference_frame > range_start {
            return Err(VideoCompError::InvalidConfig(format!(
                "planar track reference_frame {} exceeds frame_range start {}",
                track.reference_frame, range_start
            )));
        }
        validate_track_params(&track.params)?;
        if !track
            .initial_quad
            .corners
            .iter()
            .flatten()
            .all(|v| v.is_finite())
        {
            return Err(VideoCompError::InvalidConfig(format!(
                "planar track initial_quad for warp node {} contains non-finite coordinates",
                track.warp_node
            )));
        }

        plate_preroll_from[source_plate_idx] = Some(match plate_preroll_from[source_plate_idx] {
            Some(existing) => existing.min(track.reference_frame),
            None => track.reference_frame,
        });

        track_runtimes.push(TrackRuntime {
            source_plate_idx,
            source_node: track.source_node,
            warp_node: track.warp_node,
            warp_input,
            base_homography,
            initial_quad: track.initial_quad,
            params: track.params,
            reference_frame: track.reference_frame,
            prev_frame: None,
            curr_quad: track.initial_quad,
            cumulative: Homography::identity(),
        });
    }

    // Open every plate through the royalty-free CPU-only registry.
    let registry = CodecRegistry::royalty_free_only();
    let mut open_plates: Vec<OpenPlate> = Vec::with_capacity(plates.len());
    let mut input_backends: BTreeMap<NodeId, CodecBackendId> = BTreeMap::new();
    let mut expected_dims: Option<(u32, u32)> = None;
    let mut expected_rate: Option<Rational> = None;
    let mut inferred_fps: Option<u32> = None;

    for (idx, (plate, abs_path)) in plates.iter().zip(&validated_plate_paths).enumerate() {
        let reader = VideoStreamReader::open_with_registry(
            &registry,
            abs_path,
            &config.decode_limits,
            StreamReaderOptions {
                stream_index: plate.stream_index,
                policy: None,
                backend: None,
            },
        )
        .map_err(|e| VideoCompError::Codec(e.to_string()))?;

        let w = reader.track().width.unwrap_or(reader.config().width);
        let h = reader.track().height.unwrap_or(reader.config().height);
        validate_dimensions(w, h, config.max_dim, &config.decode_limits)?;
        validate_plate_colorimetry(plate.node, reader.track().color.or(reader.config().color))?;

        match expected_dims {
            None => {
                expected_dims = Some((w, h));
            }
            Some((ew, eh)) if (w, h) != (ew, eh) => {
                return Err(VideoCompError::MismatchedPlateDimensions {
                    node: plate.node,
                    expected: (ew, eh),
                    actual: (w, h),
                });
            }
            Some(_) => {}
        }

        let plate_rate = reader
            .track()
            .framerate
            .and_then(valid_positive_rational)
            .or_else(|| reader.config().framerate.and_then(valid_positive_rational));
        if let Some(rate) = plate_rate {
            match expected_rate {
                None => {
                    expected_rate = Some(rate);
                    inferred_fps = rational_to_fps(rate);
                }
                Some(expected) if !rationals_equal(expected, rate) => {
                    return Err(VideoCompError::MismatchedPlateFramerate {
                        node: plate.node,
                        expected,
                        actual: rate,
                    });
                }
                Some(_) => {}
            }
        }

        input_backends.insert(plate.node, reader.backend());
        open_plates.push(OpenPlate {
            node: plate.node,
            reader,
            needs_preroll_from: plate_preroll_from[idx],
        });
    }

    let (width, height) = expected_dims.ok_or_else(|| {
        VideoCompError::InvalidConfig("failed to resolve plate dimensions".into())
    })?;
    let width_usize = width as usize;
    let height_usize = height as usize;
    let (cw, ch) = VideoFrame::chroma_dimensions(width, height);
    let chroma_width = cw as usize;
    let chroma_len = chroma_width * (ch as usize);
    let luma_len = width_usize * height_usize;
    let rgba_bytes = luma_len
        .checked_mul(4)
        .ok_or_else(|| VideoCompError::InvalidDimensions {
            width,
            height,
            detail: "RGBA byte length overflow".into(),
        })?;

    // Validate planar track quads against resolved frame dimensions before writing any files.
    if !track_runtimes.is_empty() {
        if width < 8 || height < 8 {
            return Err(VideoCompError::InvalidDimensions {
                width,
                height,
                detail: "planar tracking requires frame dimensions >= 8x8".into(),
            });
        }
        let max_x = (width - 1) as f64;
        let max_y = (height - 1) as f64;
        for tr in &track_runtimes {
            for [x, y] in tr.initial_quad.corners {
                if !(0.0..=max_x).contains(&x) || !(0.0..=max_y).contains(&y) {
                    return Err(VideoCompError::InvalidConfig(format!(
                        "planar track initial_quad corner ({x}, {y}) out of frame bounds {width}x{height} for warp node {}",
                        tr.warp_node
                    )));
                }
            }
        }
    }

    let fps = config.fps.or(inferred_fps).unwrap_or(DEFAULT_FPS);

    // Precompute exact sRGB8 -> linear f32 table using `color::linear::srgb_to_linear_f32`.
    let srgb_lut: [f32; 256] = std::array::from_fn(|i| srgb_to_linear_f32(i as f32 / 255.0));

    // Reusable per-frame scratch buffers (zero per-frame scratch reallocations).
    let mut rgba8_scratch = vec![0u8; rgba_bytes];
    let mut out_frame = VideoFrame {
        width,
        height,
        y: vec![0u8; luma_len],
        u: vec![0u8; chroma_len],
        v: vec![0u8; chroma_len],
        pts: 0,
    };

    let mut staged_writer: Option<StagedVideoWriter> = None;
    let mut frames_written: usize = 0;
    let mut track_scores: Vec<TrackFrameScore> = Vec::new();
    let mut decoded_images: Vec<Option<ImageRgba>> = vec![None; open_plates.len()];

    // Snapshot original ops of all bound Source and PlanarWarp nodes so they are restored on every
    // exit path (success or error) and callers can safely reuse the same CompGraph.
    let mut saved_ops: Vec<(NodeId, CompOp)> =
        Vec::with_capacity(open_plates.len() + track_runtimes.len());
    for plate in &open_plates {
        let op = graph
            .node(plate.node)
            .cloned()
            .ok_or(VideoCompError::MissingNode(plate.node))?;
        saved_ops.push((plate.node, op));
    }
    for tr in &track_runtimes {
        let op = graph
            .node(tr.warp_node)
            .cloned()
            .ok_or(VideoCompError::MissingNode(tr.warp_node))?;
        saved_ops.push((tr.warp_node, op));
    }
    let mut graph_guard = GraphRestoreGuard::new(graph, saved_ops);

    let mut frame_index: usize = 0;
    loop {
        if let Some(end) = range_end
            && frame_index >= end
        {
            break;
        }

        let over_frame_limit = frame_index as u64 >= config.decode_limits.max_frames;
        let in_emit_range = frame_index >= range_start;
        let mut eof_nodes: Vec<NodeId> = Vec::new();
        let mut any_frame = false;

        for (idx, plate) in open_plates.iter_mut().enumerate() {
            decoded_images[idx] = None;
            let frame_opt = plate.reader.next_frame().map_err(|e| {
                if over_frame_limit && matches!(e, CodecError::LimitsExceeded(_)) {
                    VideoCompError::FrameLimitExceeded {
                        frame_index,
                        max_frames: config.decode_limits.max_frames,
                    }
                } else {
                    VideoCompError::Codec(e.to_string())
                }
            })?;

            let Some(vf) = frame_opt else {
                eof_nodes.push(plate.node);
                continue;
            };
            any_frame = true;

            if over_frame_limit {
                return Err(VideoCompError::FrameLimitExceeded {
                    frame_index,
                    max_frames: config.decode_limits.max_frames,
                });
            }

            if vf.width != width || vf.height != height {
                return Err(VideoCompError::MismatchedPlateDimensions {
                    node: plate.node,
                    expected: (width, height),
                    actual: (vf.width, vf.height),
                });
            }

            let need_image = in_emit_range
                || plate
                    .needs_preroll_from
                    .is_some_and(|ref_frame| frame_index >= ref_frame);

            if need_image {
                yuv420_to_rgba8_into(
                    vf,
                    config.yuv_spec,
                    &mut rgba8_scratch,
                    width_usize,
                    height_usize,
                    chroma_width,
                )
                .map_err(|e| VideoCompError::Yuv(e.to_string()))?;

                let img = rgba8_srgb_to_linear_image(
                    &rgba8_scratch,
                    width_usize,
                    height_usize,
                    config.max_dim,
                    &srgb_lut,
                )?;
                decoded_images[idx] = Some(img);
            }
        }

        if !eof_nodes.is_empty() {
            if any_frame {
                // One or more plates ended earlier than sibling plates.
                return Err(VideoCompError::MidStreamEof {
                    node: eof_nodes[0],
                    frame_index,
                });
            }
            // All plates reached simultaneous EOF.
            if let Some(end) = range_end {
                if frames_written == 0 {
                    return Err(VideoCompError::EmptyFrameRange {
                        start: range_start,
                        end,
                    });
                }
                return Err(VideoCompError::MidStreamEof {
                    node: open_plates[0].node,
                    frame_index,
                });
            }
            if frames_written == 0 {
                return Err(VideoCompError::EmptyFrameRange { start: 0, end: 0 });
            }
            break;
        }

        // Advance planar trackers for this frame (including pre-roll frames before `range_start`).
        for tr in &mut track_runtimes {
            if frame_index < tr.reference_frame {
                continue;
            }
            let curr_img = decoded_images[tr.source_plate_idx]
                .as_ref()
                .ok_or_else(|| VideoCompError::TrackingFailed {
                    warp_node: tr.warp_node,
                    source_node: tr.source_node,
                    frame_index,
                    detail: "tracked source plate frame missing".into(),
                })?;

            if frame_index == tr.reference_frame {
                copy_image_into_slot(&mut tr.prev_frame, curr_img);
                tr.curr_quad = tr.initial_quad;
                tr.cumulative = Homography::identity();
                if in_emit_range {
                    graph_guard.graph_mut().set_op(
                        tr.warp_node,
                        CompOp::PlanarWarp {
                            input: tr.warp_input,
                            homography: tr.base_homography,
                        },
                    )?;
                    track_scores.push(TrackFrameScore {
                        warp_node: tr.warp_node,
                        frame_index,
                        ncc_score: 1.0,
                        rmse: 0.0,
                        iterations: 0,
                        homography: Homography::identity(),
                        corners: tr.initial_quad.corners,
                    });
                }
            } else {
                let prev =
                    tr.prev_frame
                        .as_ref()
                        .ok_or_else(|| VideoCompError::TrackingFailed {
                            warp_node: tr.warp_node,
                            source_node: tr.source_node,
                            frame_index,
                            detail: "missing previous reference frame for planar tracking".into(),
                        })?;

                let res = track_planar_homography(prev, curr_img, tr.curr_quad, &tr.params)
                    .ok_or_else(|| VideoCompError::TrackingFailed {
                        warp_node: tr.warp_node,
                        source_node: tr.source_node,
                        frame_index,
                        detail: "track_planar_homography failed to converge".into(),
                    })?;

                let cum = res.homography.compose(&tr.cumulative).ok_or_else(|| {
                    VideoCompError::TrackingFailed {
                        warp_node: tr.warp_node,
                        source_node: tr.source_node,
                        frame_index,
                        detail: "cumulative homography composition became non-finite".into(),
                    }
                })?;

                let next_quad = tr.initial_quad.transform(&cum).ok_or_else(|| {
                    VideoCompError::TrackingFailed {
                        warp_node: tr.warp_node,
                        source_node: tr.source_node,
                        frame_index,
                        detail: "tracked quad corners became non-finite".into(),
                    }
                })?;

                let warp_h = cum.compose(&tr.base_homography).ok_or_else(|| {
                    VideoCompError::TrackingFailed {
                        warp_node: tr.warp_node,
                        source_node: tr.source_node,
                        frame_index,
                        detail: "warp homography composition became non-finite".into(),
                    }
                })?;
                if !warp_h.is_finite() || warp_h.inverse().is_none() {
                    return Err(VideoCompError::TrackingFailed {
                        warp_node: tr.warp_node,
                        source_node: tr.source_node,
                        frame_index,
                        detail: "resulting warp homography is singular".into(),
                    });
                }

                tr.cumulative = cum;
                tr.curr_quad = next_quad;
                copy_image_into_slot(&mut tr.prev_frame, curr_img);

                if in_emit_range {
                    graph_guard.graph_mut().set_op(
                        tr.warp_node,
                        CompOp::PlanarWarp {
                            input: tr.warp_input,
                            homography: warp_h,
                        },
                    )?;
                    track_scores.push(TrackFrameScore {
                        warp_node: tr.warp_node,
                        frame_index,
                        ncc_score: res.ncc_score,
                        rmse: res.rmse,
                        iterations: res.iterations,
                        homography: cum,
                        corners: next_quad.corners,
                    });
                }
            }
        }

        if in_emit_range {
            for (idx, plate) in open_plates.iter().enumerate() {
                let img = decoded_images[idx].take().ok_or_else(|| {
                    VideoCompError::Codec(format!(
                        "missing decoded image for plate node {} at frame {frame_index}",
                        plate.node
                    ))
                })?;
                graph_guard
                    .graph_mut()
                    .set_op(plate.node, CompOp::Source(img))?;
            }

            if let Some(pipeline) = &compiled_pipeline {
                let (ew, eh, display_rgba8) = graph_guard
                    .graph_mut()
                    .eval_to_display_rgba8(output_node, pipeline)?;
                if ew != width_usize || eh != height_usize {
                    return Err(VideoCompError::InvalidDimensions {
                        width: u32::try_from(ew).unwrap_or(u32::MAX),
                        height: u32::try_from(eh).unwrap_or(u32::MAX),
                        detail: format!(
                            "compositor output {ew}x{eh} does not match video stream {width}x{height}"
                        ),
                    });
                }
                rgba8_pixels_to_yuv420_bt709_limited_into(&display_rgba8, &mut out_frame);
            } else {
                let linear = graph_guard.graph_mut().eval(output_node)?;
                if linear.width != width_usize || linear.height != height_usize {
                    return Err(VideoCompError::InvalidDimensions {
                        width: u32::try_from(linear.width).unwrap_or(u32::MAX),
                        height: u32::try_from(linear.height).unwrap_or(u32::MAX),
                        detail: format!(
                            "compositor output {}x{} does not match video stream {width}x{height}",
                            linear.width, linear.height
                        ),
                    });
                }
                linear_image_to_srgb_rgba8_into(&linear, &mut rgba8_scratch);
                rgba8_bytes_to_yuv420_bt709_limited_into(&rgba8_scratch, &mut out_frame);
            }

            out_frame.pts = i64::try_from(frames_written).map_err(|_| {
                VideoCompError::InvalidConfig("frame counter overflowed i64 PTS".into())
            })?;

            let writer = match &mut staged_writer {
                Some(w) => w,
                None => {
                    let created = StagedVideoWriter::create(
                        &registry,
                        destination_abs.clone(),
                        config,
                        width,
                        height,
                        fps,
                    )?;
                    staged_writer.insert(created)
                }
            };
            writer.write_frame(&out_frame)?;
            frames_written += 1;
        }

        frame_index += 1;
    }

    let Some(writer) = staged_writer else {
        return Err(VideoCompError::EmptyFrameRange {
            start: range_start,
            end: range_end.unwrap_or(range_start),
        });
    };

    let (output_backend, output_sha256) = writer.finish()?;

    Ok(VideoCompReport {
        frames_written,
        width,
        height,
        fps,
        input_backends,
        output_backend,
        track_scores,
        output_sha256,
    })
}

fn validate_dimensions(
    width: u32,
    height: u32,
    max_dim: usize,
    limits: &DecodeLimits,
) -> Result<(), VideoCompError> {
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(VideoCompError::InvalidDimensions {
            width,
            height,
            detail: "dimensions must be non-zero and even for YUV420p".into(),
        });
    }
    if (width as usize) > max_dim || (height as usize) > max_dim {
        return Err(VideoCompError::InvalidDimensions {
            width,
            height,
            detail: format!("dimensions exceed max_dim ({max_dim})"),
        });
    }
    limits
        .check_dimensions(width, height, 4)
        .map_err(|detail| VideoCompError::InvalidDimensions {
            width,
            height,
            detail,
        })?;
    Ok(())
}

fn validate_track_params(params: &PlanarTrackParams) -> Result<(), VideoCompError> {
    if params.max_iters == 0
        || params.pyramid_levels == 0
        || !params.convergence_eps.is_finite()
        || params.convergence_eps <= 0.0
        || !(0..=128).contains(&params.search_radius)
    {
        return Err(VideoCompError::InvalidConfig(
            "invalid PlanarTrackParams".into(),
        ));
    }
    if let Some(h0) = params.initial_homography
        && (!h0.is_finite() || h0.inverse().is_none())
    {
        return Err(VideoCompError::InvalidConfig(
            "PlanarTrackParams::initial_homography is non-finite or singular".into(),
        ));
    }
    Ok(())
}

fn validate_plate_colorimetry(
    node: NodeId,
    color: Option<ColorMetadata>,
) -> Result<(), VideoCompError> {
    let Some(c) = color else {
        return Ok(());
    };
    if c.full_range == Some(true) {
        return Err(VideoCompError::UnsupportedPlateColorimetry {
            node,
            detail: "full-range video; only BT.709 limited range is supported".into(),
        });
    }
    if let Some(m) = c.matrix
        && m != BT709_CODE
    {
        return Err(VideoCompError::UnsupportedPlateColorimetry {
            node,
            detail: format!("matrix code {m}; only BT.709 limited range is supported"),
        });
    }
    if let Some(p) = c.primaries
        && p != BT709_CODE
    {
        return Err(VideoCompError::UnsupportedPlateColorimetry {
            node,
            detail: format!("primaries code {p}; only BT.709 limited range is supported"),
        });
    }
    Ok(())
}

fn valid_positive_rational(r: Rational) -> Option<Rational> {
    (r.num > 0 && r.den > 0).then_some(r)
}

fn rationals_equal(a: Rational, b: Rational) -> bool {
    debug_assert!(a.num > 0 && a.den > 0 && b.num > 0 && b.den > 0);
    i64::from(a.num) * i64::from(b.den) == i64::from(b.num) * i64::from(a.den)
}

fn copy_image_into_slot(slot: &mut Option<ImageRgba>, src: &ImageRgba) {
    if let Some(dst) = slot
        && dst.width == src.width
        && dst.height == src.height
        && dst.pixels.len() == src.pixels.len()
    {
        dst.pixels.copy_from_slice(&src.pixels);
    } else {
        *slot = Some(src.clone());
    }
}

fn rational_to_fps(r: Rational) -> Option<u32> {
    if r.num <= 0 || r.den <= 0 {
        return None;
    }
    let val = (f64::from(r.num) / f64::from(r.den)).round();
    if !val.is_finite() || val < f64::from(MIN_FPS) || val > f64::from(MAX_FPS) {
        return None;
    }
    Some(val as u32)
}

fn rgba8_srgb_to_linear_image(
    rgba8: &[u8],
    width: usize,
    height: usize,
    max_dim: usize,
    srgb_lut: &[f32; 256],
) -> Result<ImageRgba, VideoCompError> {
    let mut pixels = Vec::with_capacity(width * height);
    for px in rgba8.as_chunks::<4>().0 {
        pixels.push([
            srgb_lut[usize::from(px[0])],
            srgb_lut[usize::from(px[1])],
            srgb_lut[usize::from(px[2])],
            f32::from(px[3]) / 255.0,
        ]);
    }
    ImageRgba::from_pixels(width, height, max_dim, pixels)
        .map_err(|e| VideoCompError::Graph(GraphError::Image(e)))
}

fn linear_image_to_srgb_rgba8_into(linear: &ImageRgba, out: &mut [u8]) {
    debug_assert_eq!(out.len(), linear.pixels.len() * 4);
    for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(&linear.pixels) {
        dst[0] = linear_to_srgb_u8(src[0]);
        dst[1] = linear_to_srgb_u8(src[1]);
        dst[2] = linear_to_srgb_u8(src[2]);
        dst[3] = (src[3].clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

/// Converts tightly packed RGBA8 bytes (`w * h * 4`) to BT.709 limited-range YUV420p with 2x2
/// chroma averaging (`(sum + 2) / 4`). Requires even `out.width` and `out.height`.
fn rgba8_bytes_to_yuv420_bt709_limited_into(rgba: &[u8], out: &mut VideoFrame) {
    let width = out.width as usize;
    let half_width = width / 2;
    for (ci, (u_slot, v_slot)) in out.u.iter_mut().zip(out.v.iter_mut()).enumerate() {
        let base = (ci / half_width) * width * 2 + (ci % half_width) * 2;
        let mut cb = 0u16;
        let mut cr = 0u16;
        for yi in [base, base + 1, base + width, base + width + 1] {
            let px = yi * 4;
            let (y, u, v) = rgb_to_yuv_bt709_limited(rgba[px], rgba[px + 1], rgba[px + 2]);
            out.y[yi] = y;
            cb += u16::from(u);
            cr += u16::from(v);
        }
        *u_slot = ((cb + 2) / 4) as u8;
        *v_slot = ((cr + 2) / 4) as u8;
    }
}

/// Converts `[u8; 4]` RGBA8 display pixels (`w * h`) to BT.709 limited-range YUV420p with 2x2
/// chroma averaging (`(sum + 2) / 4`). Requires even `out.width` and `out.height`.
fn rgba8_pixels_to_yuv420_bt709_limited_into(rgba: &[[u8; 4]], out: &mut VideoFrame) {
    let width = out.width as usize;
    let half_width = width / 2;
    for (ci, (u_slot, v_slot)) in out.u.iter_mut().zip(out.v.iter_mut()).enumerate() {
        let base = (ci / half_width) * width * 2 + (ci % half_width) * 2;
        let mut cb = 0u16;
        let mut cr = 0u16;
        for yi in [base, base + 1, base + width, base + width + 1] {
            let [r, g, b, _] = rgba[yi];
            let (y, u, v) = rgb_to_yuv_bt709_limited(r, g, b);
            out.y[yi] = y;
            cb += u16::from(u);
            cr += u16::from(v);
        }
        *u_slot = ((cb + 2) / 4) as u8;
        *v_slot = ((cr + 2) / 4) as u8;
    }
}

#[cfg(windows)]
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn validate_basic_path(path: &Path, label: &str) -> Result<PathBuf, VideoCompError> {
    if path.as_os_str().is_empty() {
        return Err(VideoCompError::UnsafePath {
            path: path.to_path_buf(),
            detail: format!("{label} path is empty"),
        });
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(VideoCompError::UnsafePath {
            path: path.to_path_buf(),
            detail: format!("{label} path contains a `..` component"),
        });
    }
    if path.file_name().is_none() {
        return Err(VideoCompError::UnsafePath {
            path: path.to_path_buf(),
            detail: format!("{label} path has no file name"),
        });
    }
    std::path::absolute(path)
        .map_err(|e| VideoCompError::Io(format!("resolving {label} {}: {e}", path.display())))
}

fn check_ancestors_no_links(parent: &Path, display_path: &Path) -> Result<bool, VideoCompError> {
    let mut parent_exists = false;
    for ancestor in parent.ancestors() {
        if ancestor.parent().is_none() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(VideoCompError::UnsafePath {
                        path: display_path.to_path_buf(),
                        detail: format!(
                            "ancestor {} is a symbolic link or reparse point",
                            ancestor.display()
                        ),
                    });
                }
                if !meta.is_dir() {
                    return Err(VideoCompError::UnsafePath {
                        path: display_path.to_path_buf(),
                        detail: format!("ancestor {} is not a directory", ancestor.display()),
                    });
                }
                if ancestor == parent {
                    parent_exists = true;
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(VideoCompError::Io(format!(
                    "inspecting ancestor {}: {e}",
                    ancestor.display()
                )));
            }
        }
    }
    Ok(parent_exists)
}

fn validate_input_path(path: &Path) -> Result<PathBuf, VideoCompError> {
    let abs = validate_basic_path(path, "input")?;
    let Some(parent) = abs.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(VideoCompError::UnsafePath {
            path: path.to_path_buf(),
            detail: "input path has no parent directory".into(),
        });
    };
    let _ = check_ancestors_no_links(parent, path)?;
    match fs::symlink_metadata(&abs) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                return Err(VideoCompError::UnsafePath {
                    path: path.to_path_buf(),
                    detail: "input path is a symbolic link or reparse point".into(),
                });
            }
            if meta.is_dir() {
                return Err(VideoCompError::UnsafePath {
                    path: path.to_path_buf(),
                    detail: "input path is a directory".into(),
                });
            }
            Ok(abs)
        }
        Err(e) => Err(VideoCompError::Io(format!(
            "inspecting input {}: {e}",
            path.display()
        ))),
    }
}

fn check_destination_slot(
    abs: &Path,
    display_path: &Path,
    overwrite: bool,
) -> Result<(), VideoCompError> {
    match fs::symlink_metadata(abs) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                Err(VideoCompError::UnsafePath {
                    path: display_path.to_path_buf(),
                    detail: "destination is a symbolic link or reparse point".into(),
                })
            } else if meta.is_dir() {
                Err(VideoCompError::UnsafePath {
                    path: display_path.to_path_buf(),
                    detail: "destination is a directory".into(),
                })
            } else if !overwrite {
                Err(VideoCompError::DestinationExists(
                    display_path.to_path_buf(),
                ))
            } else {
                Ok(())
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(VideoCompError::Io(format!(
            "inspecting destination {}: {e}",
            display_path.display()
        ))),
    }
}

fn validate_destination_path(path: &Path, overwrite: bool) -> Result<PathBuf, VideoCompError> {
    let abs = validate_basic_path(path, "destination")?;
    check_destination_slot(&abs, path, overwrite)?;
    let Some(parent) = abs.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(VideoCompError::UnsafePath {
            path: path.to_path_buf(),
            detail: "destination path has no parent directory".into(),
        });
    };
    let _ = check_ancestors_no_links(parent, path)?;
    Ok(abs)
}

fn ensure_parent_dir(abs: &Path, display_path: &Path) -> Result<(), VideoCompError> {
    let Some(parent) = abs.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(VideoCompError::UnsafePath {
            path: display_path.to_path_buf(),
            detail: "destination path has no parent directory".into(),
        });
    };
    let parent_exists = check_ancestors_no_links(parent, display_path)?;
    if !parent_exists {
        fs::create_dir_all(parent).map_err(|e| {
            VideoCompError::Io(format!(
                "creating parent directory {}: {e}",
                parent.display()
            ))
        })?;
        let meta = fs::symlink_metadata(parent).map_err(|e| {
            VideoCompError::Io(format!(
                "inspecting parent directory {}: {e}",
                parent.display()
            ))
        })?;
        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            return Err(VideoCompError::UnsafePath {
                path: display_path.to_path_buf(),
                detail: format!("parent {} is not a real directory", parent.display()),
            });
        }
    }
    Ok(())
}

fn create_sibling_staging_file(
    destination_abs: &Path,
    display_path: &Path,
) -> Result<PathBuf, VideoCompError> {
    let parent = destination_abs
        .parent()
        .ok_or_else(|| VideoCompError::UnsafePath {
            path: display_path.to_path_buf(),
            detail: "destination path has no parent directory".into(),
        })?;
    let base_name = destination_abs
        .file_name()
        .ok_or_else(|| VideoCompError::UnsafePath {
            path: display_path.to_path_buf(),
            detail: "destination path has no file name".into(),
        })?;
    let pid = std::process::id();

    for _ in 0..STAGING_ATTEMPTS {
        let seq = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(base_name);
        name.push(format!(".comp-video-{pid}-{seq}.tmp"));
        let candidate = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                drop(file);
                return Ok(candidate);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(VideoCompError::Io(format!(
                    "creating staging file {}: {e}",
                    candidate.display()
                )));
            }
        }
    }

    Err(VideoCompError::Io(format!(
        "could not allocate unique sibling staging file in {}",
        parent.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DirCleanup(PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn unique_temp_dir(tag: &str) -> DirCleanup {
        let seq = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "forge-comp-video-unit-{tag}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        DirCleanup(dir)
    }

    #[test]
    fn linear_to_srgb_output_applies_srgb_oetf_not_linear_clamp() {
        // Linear 0.21404114 corresponds to sRGB 0.5 (~128), whereas linear clamping yields 55.
        let img = ImageRgba::filled(2, 2, 16, [0.214_041_14, 0.0, 1.0, 1.0]).expect("filled");
        let mut out = vec![0u8; 2 * 2 * 4];
        linear_image_to_srgb_rgba8_into(&img, &mut out);
        assert!((i16::from(out[0]) - 128).abs() <= 1, "got {}", out[0]);
        assert_eq!(out[1], 0);
        assert_eq!(out[2], 255);
        assert_eq!(out[3], 255);
    }

    #[test]
    fn rgba8_to_yuv420_averages_2x2_chroma_with_rounding() {
        let pixels = [
            [255u8, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [128, 128, 128, 255],
        ];
        let mut flat = Vec::with_capacity(16);
        for p in pixels {
            flat.extend_from_slice(&p);
        }
        let mut frame_bytes = VideoFrame {
            width: 2,
            height: 2,
            y: vec![0; 4],
            u: vec![0; 1],
            v: vec![0; 1],
            pts: 0,
        };
        let mut frame_pixels = frame_bytes.clone();
        rgba8_bytes_to_yuv420_bt709_limited_into(&flat, &mut frame_bytes);
        rgba8_pixels_to_yuv420_bt709_limited_into(&pixels, &mut frame_pixels);
        assert_eq!(frame_bytes, frame_pixels);

        let mut sum_u = 0u16;
        let mut sum_v = 0u16;
        for (i, [r, g, b, _]) in pixels.into_iter().enumerate() {
            let (y, u, v) = rgb_to_yuv_bt709_limited(r, g, b);
            assert_eq!(frame_bytes.y[i], y);
            sum_u += u16::from(u);
            sum_v += u16::from(v);
        }
        assert_eq!(frame_bytes.u[0], ((sum_u + 2) / 4) as u8);
        assert_eq!(frame_bytes.v[0], ((sum_v + 2) / 4) as u8);
    }

    #[test]
    fn destination_validation_rejects_traversal_existing_and_overwrite_flag() {
        let tmp = unique_temp_dir("dest");
        assert!(matches!(
            validate_destination_path(&tmp.0.join("../escape.mkv"), false),
            Err(VideoCompError::UnsafePath { .. })
        ));
        assert!(matches!(
            validate_destination_path(Path::new(""), false),
            Err(VideoCompError::UnsafePath { .. })
        ));

        let existing = tmp.0.join("existing.mkv");
        fs::write(&existing, b"keep").expect("write existing");
        assert!(matches!(
            validate_destination_path(&existing, false),
            Err(VideoCompError::DestinationExists(_))
        ));
        assert!(validate_destination_path(&existing, true).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn destination_validation_rejects_symlinks_even_with_overwrite() {
        use std::os::unix::fs::symlink;
        let tmp = unique_temp_dir("symlink");
        let target = tmp.0.join("real.mkv");
        fs::write(&target, b"real").expect("write target");
        let link = tmp.0.join("link.mkv");
        symlink(&target, &link).expect("create symlink");
        assert!(matches!(
            validate_destination_path(&link, false),
            Err(VideoCompError::UnsafePath { .. })
        ));
        assert!(matches!(
            validate_destination_path(&link, true),
            Err(VideoCompError::UnsafePath { .. })
        ));

        let dangling = tmp.0.join("dangling.mkv");
        symlink(tmp.0.join("missing.mkv"), &dangling).expect("create dangling symlink");
        assert!(matches!(
            validate_destination_path(&dangling, true),
            Err(VideoCompError::UnsafePath { .. })
        ));
    }

    #[test]
    fn rational_to_fps_handles_valid_and_invalid_values() {
        assert_eq!(rational_to_fps(Rational::new(24, 1)), Some(24));
        assert_eq!(rational_to_fps(Rational::new(30_000, 1001)), Some(30));
        assert_eq!(rational_to_fps(Rational::new(0, 1)), None);
        assert_eq!(rational_to_fps(Rational::new(24, 0)), None);
        assert_eq!(rational_to_fps(Rational::new(-24, 1)), None);
    }

    #[test]
    fn rational_comparison_and_validation_handle_reduced_and_ntsc_rates() {
        assert_eq!(
            valid_positive_rational(Rational::new(24, 1)),
            Some(Rational::new(24, 1))
        );
        assert_eq!(valid_positive_rational(Rational::new(0, 1)), None);
        assert_eq!(valid_positive_rational(Rational::new(24, 0)), None);
        assert_eq!(valid_positive_rational(Rational::new(-24, 1)), None);
        assert_eq!(valid_positive_rational(Rational::new(24, -1)), None);

        assert!(rationals_equal(
            Rational::new(24, 1),
            Rational::new(24_000, 1_000)
        ));
        assert!(rationals_equal(
            Rational::new(24_000, 1001),
            Rational::new(48_000, 2002)
        ));
        assert!(!rationals_equal(Rational::new(24, 1), Rational::new(30, 1)));
        assert!(!rationals_equal(
            Rational::new(30_000, 1001),
            Rational::new(30, 1)
        ));
        assert!(rationals_equal(
            Rational::new(i32::MAX, 1),
            Rational::new(i32::MAX, 1)
        ));
    }

    #[test]
    fn plate_colorimetry_validation_matches_bt709_limited_rules() {
        // Untagged or partially untagged BT.709 limited metadata is accepted.
        assert!(validate_plate_colorimetry(1, None).is_ok());
        assert!(
            validate_plate_colorimetry(
                1,
                Some(ColorMetadata {
                    primaries: Some(1),
                    transfer: Some(1),
                    matrix: Some(1),
                    full_range: Some(false),
                })
            )
            .is_ok()
        );
        // Output files tagged with sRGB transfer (13) remain valid BT.709 limited inputs.
        assert!(
            validate_plate_colorimetry(
                1,
                Some(ColorMetadata {
                    primaries: Some(1),
                    transfer: Some(13),
                    matrix: Some(1),
                    full_range: Some(false),
                })
            )
            .is_ok()
        );
        assert!(
            validate_plate_colorimetry(
                1,
                Some(ColorMetadata {
                    primaries: None,
                    transfer: None,
                    matrix: Some(1),
                    full_range: None,
                })
            )
            .is_ok()
        );

        // Full range rejected.
        let err = validate_plate_colorimetry(
            7,
            Some(ColorMetadata {
                primaries: Some(1),
                transfer: Some(1),
                matrix: Some(1),
                full_range: Some(true),
            }),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            VideoCompError::UnsupportedPlateColorimetry { node: 7, ref detail }
            if detail.contains("full-range")
        ));

        // Non-709 matrix (BT.601 = 6, BT.2020 = 9, RGB/identity = 0) rejected.
        for bad_matrix in [0u8, 5, 6, 9] {
            let err = validate_plate_colorimetry(
                8,
                Some(ColorMetadata {
                    primaries: Some(1),
                    transfer: Some(1),
                    matrix: Some(bad_matrix),
                    full_range: Some(false),
                }),
            )
            .unwrap_err();
            assert!(matches!(
                err,
                VideoCompError::UnsupportedPlateColorimetry { node: 8, ref detail }
                if detail.contains("matrix")
            ));
        }

        // Non-709 primaries (BT.601 = 6, BT.2020 = 9, Display P3 = 12) rejected.
        for bad_primaries in [5u8, 6, 9, 12] {
            let err = validate_plate_colorimetry(
                9,
                Some(ColorMetadata {
                    primaries: Some(bad_primaries),
                    transfer: Some(1),
                    matrix: Some(1),
                    full_range: Some(false),
                }),
            )
            .unwrap_err();
            assert!(matches!(
                err,
                VideoCompError::UnsupportedPlateColorimetry { node: 9, ref detail }
                if detail.contains("primaries")
            ));
        }
    }

    #[test]
    fn max_frames_allows_exact_clip_length_and_rejects_excess() {
        let tmp = unique_temp_dir("max-frames");
        let plate_path = tmp.0.join("plate.mkv");
        let (w, h, clip_frames) = (16u32, 16u32, 3usize);

        // Encode a 3-frame FFV1 plate via the royalty-free CPU-only registry.
        let registry = CodecRegistry::royalty_free_only();
        let cfg = VideoStreamConfig::encode(VideoCodec::Ffv1, w, h, 24);
        let mut writer = MediaStreamWriter::create_with_registry(
            &registry,
            &plate_path,
            Some("matroska"),
            Some(&cfg),
            None,
        )
        .expect("create plate writer");
        let mut frame = VideoFrame {
            width: w,
            height: h,
            y: vec![128; (w * h) as usize],
            u: vec![128; ((w / 2) * (h / 2)) as usize],
            v: vec![128; ((w / 2) * (h / 2)) as usize],
            pts: 0,
        };
        for i in 0..clip_frames {
            frame.y.fill(40 + (i as u8) * 30);
            frame.pts = i as i64;
            writer.write_video_frame(&frame).expect("write plate frame");
        }
        writer.finish().expect("finish plate");

        let mut graph = CompGraph::new(4);
        let src = graph
            .add_node(CompOp::Source(
                ImageRgba::filled(2, 2, 16, [0.0, 0.0, 0.0, 1.0]).expect("placeholder"),
            ))
            .expect("add source");
        let plates = [VideoPlateBinding::new(src, &plate_path)];

        // Exact boundary: max_frames == clip_frames must succeed cleanly at EOF.
        let ok_dir = tmp.0.join("ok");
        fs::create_dir_all(&ok_dir).expect("create ok dir");
        let ok_dst = ok_dir.join("out.mkv");
        let mut exact_limits = DecodeLimits::standard_4k();
        exact_limits.max_frames = clip_frames as u64;
        let ok_cfg = VideoCompConfig::new(&ok_dst, exact_limits);
        let report = render_video_comp(&mut graph, src, &plates, &[], &ok_cfg)
            .expect("exact max_frames == clip_frames must succeed");
        assert_eq!(report.frames_written, clip_frames);
        assert_eq!(report.output_backend, CodecBackendId::FfmpegRoyaltyFree);
        assert!(ok_dst.is_file());

        // One frame below clip length: must fail closed with FrameLimitExceeded and zero leftovers.
        let fail_dir = tmp.0.join("fail");
        fs::create_dir_all(&fail_dir).expect("create fail dir");
        let fail_dst = fail_dir.join("out.mkv");
        let mut short_limits = DecodeLimits::standard_4k();
        short_limits.max_frames = (clip_frames - 1) as u64;
        let fail_cfg = VideoCompConfig::new(&fail_dst, short_limits);
        let err = render_video_comp(&mut graph, src, &plates, &[], &fail_cfg)
            .expect_err("max_frames == clip_frames - 1 must fail");
        assert_eq!(
            err,
            VideoCompError::FrameLimitExceeded {
                frame_index: clip_frames - 1,
                max_frames: (clip_frames - 1) as u64,
            }
        );
        assert!(!fail_dst.exists());
        assert_eq!(
            fs::read_dir(&fail_dir).expect("read fail dir").count(),
            0,
            "staging temp file must be cleaned up on FrameLimitExceeded"
        );
    }
}
