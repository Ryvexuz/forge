//! Long-form UHD (3840x2160) delivery render with progress and cooperative cancel.
//!
//! [`Render4kJob`] drives [`nle::StreamingRenderPipeline`] at
//! [`ResolutionTier::Full4K`]. Pictures come from a [`StreamingPreview`] whose
//! decoded-frame cache is capped by [`Render4kConfig::cache_budget_bytes`], and
//! each frame is handed to the sink and released before the next one is
//! produced, so resident memory does not grow with the length of the edit.
//!
//! Progress is reported in chunks of [`Render4kConfig::progress_chunk_frames`]
//! frames and always once for the last frame. The cancel token is checked
//! before every frame reaches the sink. A cancelled or failed render drops the
//! sink unfinished; sinks such as `MovieSink` remove their staging files on
//! drop and never touch a previous deliverable. The result is then
//! [`Render4kError::Cancelled`] or the error.
//!
//! The job knows no codec. Compose it with any [`FrameAudioSink`] through
//! [`Render4kJob::run`] (owns the sink and its `finish`) or
//! [`Render4kJob::render_into`] (borrows it; the caller finishes or drops it).

use nle::{
    AudioMixer, FrameAudioSink, FrameSource, NleTimeline, RenderedFrame, ResolutionTier,
    StreamingPreview, StreamingRenderPipeline, StreamingRenderReport,
};
use std::{
    fmt,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// UHD delivery size.
pub const UHD_4K: (u32, u32) = (3840, 2160);
/// Proxy tier size of the preview a job builds; same 16:9 aspect as [`UHD_4K`].
pub const PROXY_720P: (u32, u32) = (1280, 720);
/// Bytes of one straight RGBA UHD picture.
pub const UHD_FRAME_BYTES: usize = UHD_4K.0 as usize * UHD_4K.1 as usize * 4;
/// Default decoded-picture budget: four UHD frames (about 133 MB).
pub const DEFAULT_CACHE_FRAMES: usize = 4;

const CANCELLED: &str = "render cancelled";

/// Settings of a [`Render4kJob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Render4kConfig {
    /// Timeline and delivery frame rate.
    pub fps: u32,
    /// Upper bound of decoded pictures held by the preview cache. Must fit one UHD frame.
    pub cache_budget_bytes: usize,
    /// Progress is reported every this many frames, and for the last frame.
    pub progress_chunk_frames: u64,
    /// Timeline frames to render; `None` renders the whole edit.
    pub range: Option<Range<u64>>,
    /// Frames slower than this are counted as dropped in the report.
    pub frame_deadline: Option<Duration>,
}

impl Render4kConfig {
    /// Whole edit, a four-frame cache and one progress report per second of video.
    #[must_use]
    pub fn new(fps: u32) -> Self {
        Self {
            fps,
            cache_budget_bytes: DEFAULT_CACHE_FRAMES * UHD_FRAME_BYTES,
            progress_chunk_frames: u64::from(fps.max(1)),
            range: None,
            frame_deadline: None,
        }
    }

    /// Cache budget expressed in whole UHD frames.
    #[must_use]
    pub fn with_cache_frames(mut self, frames: usize) -> Self {
        self.cache_budget_bytes = frames.saturating_mul(UHD_FRAME_BYTES);
        self
    }

    #[must_use]
    pub fn with_progress_chunk(mut self, frames: u64) -> Self {
        self.progress_chunk_frames = frames;
        self
    }

    #[must_use]
    pub fn with_range(mut self, range: Range<u64>) -> Self {
        self.range = Some(range);
        self
    }

    #[must_use]
    pub fn with_frame_deadline(mut self, deadline: Duration) -> Self {
        self.frame_deadline = Some(deadline);
        self
    }

    pub fn validate(&self) -> Result<(), Render4kError> {
        if !(1..=240).contains(&self.fps) {
            return Err(Render4kError::Config(format!(
                "frame rate {} outside 1..=240",
                self.fps
            )));
        }
        if self.cache_budget_bytes < UHD_FRAME_BYTES {
            return Err(Render4kError::Config(
                "cache budget below one 3840x2160 frame".into(),
            ));
        }
        if self.progress_chunk_frames == 0 {
            return Err(Render4kError::Config(
                "progress chunk must be at least one frame".into(),
            ));
        }
        if let Some(r) = &self.range
            && r.start >= r.end
        {
            return Err(Render4kError::Config("empty render range".into()));
        }
        Ok(())
    }
}

/// One progress report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderProgress {
    /// Frames delivered to the sink so far.
    pub frame: u64,
    pub total_frames: u64,
    /// `frame / total_frames * 100`, exactly 100 on the last frame.
    pub percent: f32,
    /// Sink bytes from the job's byte meter, 0 without one.
    pub bytes_written: u64,
    pub elapsed_ms: u64,
}

/// Why a render did not produce a deliverable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Render4kError {
    /// The cancel token was set. The sink was dropped unfinished.
    Cancelled {
        frames_rendered: u64,
    },
    Config(String),
    /// The pipeline or the sink failed while rendering.
    Render(String),
    /// The sink failed to finish (encode, mux or publish).
    Finish(String),
}

impl fmt::Display for Render4kError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled { frames_rendered } => {
                write!(f, "4K render cancelled after {frames_rendered} frames")
            }
            Self::Config(e) => write!(f, "4K render config: {e}"),
            Self::Render(e) => write!(f, "4K render: {e}"),
            Self::Finish(e) => write!(f, "4K render finish: {e}"),
        }
    }
}

impl std::error::Error for Render4kError {}

/// Totals of a completed render.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Render4kReport {
    pub render: StreamingRenderReport,
    pub total_frames: u64,
    pub progress_reports: u64,
    /// Sink bytes from the byte meter when rendering ended, or after `finish` in [`Render4kJob::run`].
    pub bytes_written: u64,
}

/// A completed render and whatever the sink's `finish` returned.
#[derive(Debug, Clone, PartialEq)]
pub struct Render4kOutcome<T> {
    pub report: Render4kReport,
    pub output: T,
}

/// A cancellable UHD render of an edit into a sink.
#[derive(Debug, Clone)]
pub struct Render4kJob {
    config: Render4kConfig,
    pipeline: StreamingRenderPipeline,
    cancel: Arc<AtomicBool>,
    bytes: Option<Arc<AtomicU64>>,
}

impl Render4kJob {
    pub fn new(config: Render4kConfig) -> Result<Self, Render4kError> {
        config.validate()?;
        let mut pipeline = StreamingRenderPipeline::new(ResolutionTier::Full4K);
        if let Some(range) = config.range.clone() {
            pipeline = pipeline.with_range(range);
        }
        if let Some(deadline) = config.frame_deadline {
            pipeline = pipeline.with_frame_deadline(deadline);
        }
        Ok(Self {
            config,
            pipeline,
            cancel: Arc::new(AtomicBool::new(false)),
            bytes: None,
        })
    }

    /// Share a cancel token, for example with a delivery job that also mixes audio.
    #[must_use]
    pub fn with_cancel_token(mut self, token: Arc<AtomicBool>) -> Self {
        self.cancel = token;
        self
    }

    /// Report `bytes_written` from this meter, for example `MovieSink::byte_meter`.
    #[must_use]
    pub fn with_byte_meter(mut self, meter: Arc<AtomicU64>) -> Self {
        self.bytes = Some(meter);
        self
    }

    /// Token checked before every frame. Store `true` to cancel.
    #[must_use]
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn config(&self) -> &Render4kConfig {
        &self.config
    }

    #[must_use]
    pub fn pipeline(&self) -> &StreamingRenderPipeline {
        &self.pipeline
    }

    /// A UHD/720p streaming preview over `source` whose cache holds at most
    /// [`Render4kConfig::cache_budget_bytes`] of decoded pictures.
    pub fn preview<S: FrameSource>(&self, source: S) -> Result<StreamingPreview<S>, Render4kError> {
        StreamingPreview::new(
            source,
            self.config.fps,
            UHD_4K,
            PROXY_720P,
            self.config.cache_budget_bytes,
        )
        .map_err(Render4kError::Config)
    }

    /// Frames this job renders from `edit`.
    pub fn total_frames(&self, edit: &NleTimeline) -> Result<u64, Render4kError> {
        let edit_frames =
            StreamingRenderPipeline::edit_frames(edit).map_err(Render4kError::Config)?;
        let range = self.config.range.clone().unwrap_or(0..edit_frames);
        if range.end > edit_frames {
            return Err(Render4kError::Config(format!(
                "render range {range:?} outside the {edit_frames}-frame edit"
            )));
        }
        if range.is_empty() {
            return Err(Render4kError::Config("edit has no frames".into()));
        }
        Ok(range.end - range.start)
    }

    fn bytes_written(&self) -> u64 {
        self.bytes.as_ref().map_or(0, |m| m.load(Ordering::Relaxed))
    }

    /// Render into a borrowed sink. On success the caller finishes the sink; on
    /// error or [`Render4kError::Cancelled`] the caller must drop or abort it.
    pub fn render_into<S, K>(
        &self,
        edit: &NleTimeline,
        preview: &mut StreamingPreview<S>,
        mixer: Option<&AudioMixer>,
        sink: &mut K,
        progress: &mut dyn FnMut(&RenderProgress),
    ) -> Result<Render4kReport, Render4kError>
    where
        S: FrameSource,
        K: FrameAudioSink + ?Sized,
    {
        if preview.size(ResolutionTier::Full4K) != UHD_4K {
            return Err(Render4kError::Config(format!(
                "preview full tier is {:?}, expected {UHD_4K:?}",
                preview.size(ResolutionTier::Full4K)
            )));
        }
        if preview.fps() != self.config.fps {
            return Err(Render4kError::Config(format!(
                "preview runs at {} fps, job at {}",
                preview.fps(),
                self.config.fps
            )));
        }
        if preview.cache().max_bytes() > self.config.cache_budget_bytes {
            return Err(Render4kError::Config(format!(
                "preview cache budget {} exceeds the job's {} bytes",
                preview.cache().max_bytes(),
                self.config.cache_budget_bytes
            )));
        }
        let total_frames = self.total_frames(edit)?;
        let started = Instant::now();
        if self.is_cancelled() {
            return Err(Render4kError::Cancelled { frames_rendered: 0 });
        }
        let mut metered = Metered {
            job: self,
            inner: sink,
            progress,
            started,
            total_frames,
            frames: 0,
            reports: 0,
            cancelled: false,
        };
        let result = self.pipeline.render(edit, preview, mixer, &mut metered);
        let (frames, reports, cancelled) = (metered.frames, metered.reports, metered.cancelled);
        match result {
            _ if cancelled || self.is_cancelled() => Err(Render4kError::Cancelled {
                frames_rendered: frames,
            }),
            Err(e) => Err(Render4kError::Render(e)),
            Ok(render) if render.frames != total_frames => Err(Render4kError::Render(format!(
                "rendered {} of {total_frames} frames",
                render.frames
            ))),
            Ok(render) => Ok(Render4kReport {
                render,
                total_frames,
                progress_reports: reports,
                bytes_written: self.bytes_written(),
            }),
        }
    }

    /// Render into an owned sink, then publish it with `finish`. A cancelled
    /// or failed render drops the sink unfinished, which for `MovieSink`
    /// removes all staging and leaves any previous deliverable untouched.
    pub fn run<S, K, T, E>(
        &self,
        edit: &NleTimeline,
        preview: &mut StreamingPreview<S>,
        mixer: Option<&AudioMixer>,
        mut sink: K,
        progress: &mut dyn FnMut(&RenderProgress),
        finish: impl FnOnce(K) -> Result<T, E>,
    ) -> Result<Render4kOutcome<T>, Render4kError>
    where
        S: FrameSource,
        K: FrameAudioSink,
        E: fmt::Display,
    {
        let mut report = self.render_into(edit, preview, mixer, &mut sink, progress)?;
        // A cancel that lands after the last frame still wins over publishing.
        if self.is_cancelled() {
            drop(sink);
            return Err(Render4kError::Cancelled {
                frames_rendered: report.render.frames,
            });
        }
        let output = finish(sink).map_err(|e| Render4kError::Finish(e.to_string()))?;
        report.bytes_written = self.bytes_written();
        Ok(Render4kOutcome { report, output })
    }
}

/// Forwards frames to the real sink, checking the cancel token first and
/// reporting chunked progress after each delivered frame.
struct Metered<'a, K: ?Sized> {
    job: &'a Render4kJob,
    inner: &'a mut K,
    progress: &'a mut dyn FnMut(&RenderProgress),
    started: Instant,
    total_frames: u64,
    frames: u64,
    reports: u64,
    cancelled: bool,
}

impl<K: FrameAudioSink + ?Sized> FrameAudioSink for Metered<'_, K> {
    fn write_frame(&mut self, frame: &RenderedFrame<'_>) -> Result<(), String> {
        if self.job.is_cancelled() {
            self.cancelled = true;
            return Err(CANCELLED.into());
        }
        self.inner.write_frame(frame)?;
        self.frames += 1;
        let last = self.frames == self.total_frames;
        if last
            || self
                .frames
                .is_multiple_of(self.job.config.progress_chunk_frames)
        {
            self.reports += 1;
            (self.progress)(&RenderProgress {
                frame: self.frames,
                total_frames: self.total_frames,
                percent: if last {
                    100.0
                } else {
                    (self.frames as f64 * 100.0 / self.total_frames as f64) as f32
                },
                bytes_written: self.job.bytes_written(),
                elapsed_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            });
        }
        Ok(())
    }
}
