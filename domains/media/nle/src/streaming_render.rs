//! Codec-agnostic streaming render of an edit, frame by frame, to a caller sink.
//!
//! [`StreamingRenderPipeline`] walks an [`NleTimeline`] one output frame at a
//! time. Pictures come from a [`StreamingPreview`], so resident decoded video
//! never exceeds its [`crate::FrameCache`] byte budget however long the edit
//! is. Audio comes from an [`AudioMixer`] in blocks aligned to the video
//! frames: frame `i` carries samples `floor(i * rate / fps) ..
//! floor((i + 1) * rate / fps)`, so a render of `n` frames delivers exactly
//! `floor(n * rate / fps)` stereo samples. Nothing here knows about codecs; an
//! encoder or muxer is just another [`FrameAudioSink`].
//!
//! Timeline gaps (no active video clip) render as opaque black and are counted
//! in [`StreamingRenderReport::gap_frames`]. Missing or mismatched media are
//! errors, never placeholders.

use crate::{
    AudioMixer, FrameSource, NleTimeline, ResolutionTier, ResolvedSample, StereoF32,
    StreamingPreview, TransitionKind,
};
use std::{
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

/// One rendered output frame and the audio that plays during it.
#[derive(Debug, Clone, Copy)]
pub struct RenderedFrame<'a> {
    /// Output frame index (counted from the start of the render range).
    pub index: u64,
    /// Timeline tick of the frame.
    pub tick: u64,
    pub width: u32,
    pub height: u32,
    /// Straight sRGB8 RGBA, row major, `width * height * 4` bytes.
    pub rgba: &'a [u8],
    /// Topmost video sample, `None` in a timeline gap.
    pub incoming: Option<&'a ResolvedSample>,
    /// Outgoing sample while a transition is running.
    pub outgoing: Option<&'a ResolvedSample>,
    /// Kind of the running transition, if any.
    pub transition: Option<TransitionKind>,
    /// Index of the first audio sample of this frame (relative to the render start).
    pub audio_first_sample: u64,
    /// Stereo samples of this frame; empty when rendering without audio.
    pub audio: &'a [StereoF32],
}

/// Receives frames in order. An error aborts the render and is returned.
pub trait FrameAudioSink {
    fn write_frame(&mut self, frame: &RenderedFrame<'_>) -> Result<(), String>;
}

/// Totals of one render.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StreamingRenderReport {
    pub frames: u64,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub audio_samples: u64,
    pub gap_frames: u64,
    pub transition_frames: u64,
    /// Highest resident cache payload seen so far by the preview's cache.
    pub peak_cache_bytes: usize,
    pub cache_budget_bytes: usize,
    /// Cache evictions, hits and misses during this render.
    pub cache_evictions: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    /// Largest absolute output sample.
    pub audio_peak: f32,
    /// Channel samples above full scale.
    pub audio_clipped: u64,
    pub audio_non_finite: u64,
    /// Frames whose production plus delivery took longer than the deadline.
    /// They are still delivered; a real-time player would have dropped them.
    pub dropped_frames: u64,
    pub slowest_frame: Duration,
    pub elapsed: Duration,
}

/// Settings of a [`StreamingRenderPipeline`].
#[derive(Debug, Clone, PartialEq)]
pub struct StreamingRenderPipeline {
    tier: ResolutionTier,
    frame_deadline: Option<Duration>,
    range: Option<Range<u64>>,
}

impl StreamingRenderPipeline {
    /// Render at `tier` with no deadline over the whole edit.
    #[must_use]
    pub fn new(tier: ResolutionTier) -> Self {
        Self {
            tier,
            frame_deadline: None,
            range: None,
        }
    }

    /// Count frames that take longer than `deadline` as dropped.
    #[must_use]
    pub fn with_frame_deadline(mut self, deadline: Duration) -> Self {
        self.frame_deadline = Some(deadline);
        self
    }

    /// Use the real-time deadline of one frame period at the timeline rate.
    #[must_use]
    pub fn with_realtime_deadline(self, fps: u32) -> Self {
        self.with_frame_deadline(Duration::from_secs(1) / fps.max(1))
    }

    /// Render only output frames `range` (timeline frame indices).
    #[must_use]
    pub fn with_range(mut self, range: Range<u64>) -> Self {
        self.range = Some(range);
        self
    }

    #[must_use]
    pub fn tier(&self) -> ResolutionTier {
        self.tier
    }

    /// Output frames of the whole edit: every clip, video or audio, rounded up to whole frames.
    pub fn edit_frames(edit: &NleTimeline) -> Result<u64, String> {
        let step = edit.state().frame_ticks().ok_or("invalid timeline clock")?;
        Ok(edit.total_duration_ticks().div_ceil(step))
    }

    /// Render the edit into `sink`. With `mixer`, its sample rate sets the audio
    /// clock and every frame carries its aligned block of mixed audio.
    pub fn render<S: FrameSource, K: FrameAudioSink + ?Sized>(
        &self,
        edit: &NleTimeline,
        preview: &mut StreamingPreview<S>,
        mixer: Option<&AudioMixer>,
        sink: &mut K,
    ) -> Result<StreamingRenderReport, String> {
        let begin = Instant::now();
        let state = edit.state();
        let step = state.frame_ticks().ok_or("invalid timeline clock")?;
        let fps = u32::try_from(state.fps).map_err(|_| "timeline frame rate overflow")?;
        if fps != preview.fps() {
            return Err("timeline and preview frame rates differ".into());
        }
        let total = Self::edit_frames(edit)?;
        let range = self.range.clone().unwrap_or(0..total);
        if range.start > range.end || range.end > total {
            return Err("render range outside the edit".into());
        }
        let (width, height) = preview.size(self.tier);
        let full = preview.size(ResolutionTier::Full4K);
        let proxy = preview.size(ResolutionTier::Proxy720p);
        let dims = |(w, h): (u32, u32)| (w as usize, h as usize);
        // Allocated on the first gap frame only.
        let mut black: Option<Vec<u8>> = None;
        let rate = mixer.map_or(0, AudioMixer::sample_rate);
        let audio_at = |frame: u64| -> Result<u64, String> {
            let n = u128::from(frame) * u128::from(rate) / u128::from(fps);
            u64::try_from(n).map_err(|_| "audio clock overflow".to_string())
        };
        let before = preview.stats();
        let mut report = StreamingRenderReport {
            fps,
            width,
            height,
            sample_rate: rate,
            cache_budget_bytes: preview.cache().max_bytes(),
            ..StreamingRenderReport::default()
        };
        let mut audio = Vec::new();
        let origin = audio_at(range.start)?;
        for frame in range.clone() {
            let started = Instant::now();
            let tick = frame.checked_mul(step).ok_or("render tick overflow")?;
            let shown = edit
                .resolve_mix_at_tick(tick, self.tier, dims(full), dims(proxy))
                .map(|_| preview.seek_tick(edit, tick, self.tier))
                .transpose()?;
            let first = audio_at(frame)?;
            let samples = usize::try_from(audio_at(frame + 1)? - first)
                .map_err(|_| "audio block overflow")?;
            audio.resize(samples, [0.0; 2]);
            if let Some(mixer) = mixer {
                let stats = mixer.mix_into(first, &mut audio);
                report.audio_peak = report.audio_peak.max(stats.peak);
                report.audio_clipped += stats.clipped;
                report.audio_non_finite += stats.non_finite;
            }
            let transition = shown
                .as_ref()
                .and_then(|f| f.outgoing.as_ref().map(|_| f.sample.clip_id))
                .map(|incoming| state.transition_kind(incoming));
            report.gap_frames += u64::from(shown.is_none());
            report.transition_frames += u64::from(transition.is_some());
            sink.write_frame(&RenderedFrame {
                index: frame - range.start,
                tick,
                width,
                height,
                rgba: match &shown {
                    Some(f) => &f.rgba[..],
                    None => black.get_or_insert_with(|| {
                        [0, 0, 0, 255].repeat(width as usize * height as usize)
                    }),
                },
                incoming: shown.as_ref().map(|f| &f.sample),
                outgoing: shown.as_ref().and_then(|f| f.outgoing.as_ref()),
                transition,
                audio_first_sample: first - origin,
                audio: &audio,
            })?;
            report.frames += 1;
            report.audio_samples += audio.len() as u64;
            let took = started.elapsed();
            report.slowest_frame = report.slowest_frame.max(took);
            if self.frame_deadline.is_some_and(|d| took > d) {
                report.dropped_frames += 1;
            }
        }
        let after = preview.stats();
        report.peak_cache_bytes = after.peak_bytes;
        report.cache_evictions = after.evictions - before.evictions;
        report.cache_hits = after.hits - before.hits;
        report.cache_misses = after.misses - before.misses;
        report.elapsed = begin.elapsed();
        Ok(report)
    }
}
