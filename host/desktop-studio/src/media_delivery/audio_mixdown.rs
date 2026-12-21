//! Multi-track audio mixdown for Media delivery (roadmap 4.6).
//!
//! Wraps [`nle::AudioMixer`] and [`nle::loudness_meter::LoudnessMeter`] to render
//! drift-free, video-aligned stereo audio blocks and streamed PCM16 stereo WAV
//! deliverables. Exposes exact frame-aligned PCM slices and buffers so
//! `media_delivery::deliver` can feed `media_delivery::movie_sink` directly.
//!
//! Uses only exact integer/rational clock math:
//! `aligned_sample_count(frames) = floor(frames * sample_rate * fps.den / fps.num)`.

use desktop_studio::media_workspace::MediaWorkspace;
use nle::{
    AudioMixer, ClipId, Fade, FrameSource, MixClip, MixTrack, NleTimeline, StereoF32, TrackId,
    TrackKind,
    loudness_meter::{ChannelRole, LoudnessMeter, LoudnessReport},
};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufWriter, Write as _},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Default delivery sample rate (48 kHz broadcast/video standard).
pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;

/// Default block size in stereo frames for streaming mixdown and WAV output.
pub const DEFAULT_BLOCK_FRAMES: usize = 8_192;

/// Minimum/maximum gain in dB accepted by [`nle::AudioMixer`].
pub const MIN_GAIN_DB: f32 = -96.0;
pub const MAX_GAIN_DB: f32 = 24.0;

const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 384_000;
const STEREO_CHANNELS: [ChannelRole; 2] = [ChannelRole::Left, ChannelRole::Right];
const WAV_HEADER_BYTES: usize = 44;
const BYTES_PER_STEREO_PCM16_FRAME: u64 = 4;

/// Exact rational video frame rate (`num / den` frames per second).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VideoRate {
    pub num: u32,
    pub den: u32,
}

impl VideoRate {
    pub const FPS_23_976: Self = Self {
        num: 24_000,
        den: 1_001,
    };
    pub const FPS_24: Self = Self { num: 24, den: 1 };
    pub const FPS_25: Self = Self { num: 25, den: 1 };
    pub const FPS_29_97: Self = Self {
        num: 30_000,
        den: 1_001,
    };
    pub const FPS_30: Self = Self { num: 30, den: 1 };
    pub const FPS_59_94: Self = Self {
        num: 60_000,
        den: 1_001,
    };
    pub const FPS_60: Self = Self { num: 60, den: 1 };

    #[must_use]
    pub const fn integer(fps: u32) -> Self {
        Self { num: fps, den: 1 }
    }

    pub const fn new(num: u32, den: u32) -> Result<Self, &'static str> {
        if num == 0 || den == 0 {
            return Err("video frame rate numerator and denominator must be non-zero");
        }
        Ok(Self { num, den })
    }

    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.num) / f64::from(self.den)
    }
}

/// Exact video-aligned sample count: `floor(frames * sample_rate / fps)`.
///
/// Computed in `u128` rational arithmetic so fractional rates (e.g. `30000/1001`)
/// and non-integer samples-per-frame (e.g. 44.1 kHz at 24 fps) accumulate zero drift.
pub fn aligned_sample_count(frames: u64, sample_rate: u32, fps: VideoRate) -> Result<u64, String> {
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(format!(
            "unsupported delivery sample rate {sample_rate} Hz (expected {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE})"
        ));
    }
    if fps.num == 0 || fps.den == 0 {
        return Err("video frame rate numerator and denominator must be non-zero".into());
    }
    let numerator = u128::from(frames)
        .checked_mul(u128::from(sample_rate))
        .and_then(|v| v.checked_mul(u128::from(fps.den)))
        .ok_or("audio sample alignment overflow")?;
    let samples = numerator / u128::from(fps.num);
    u64::try_from(samples).map_err(|_| "aligned sample count exceeds u64".into())
}

/// Exact sample range belonging to output video frame `frame_index`.
///
/// Adjacent frames satisfy `range(i).end == range(i + 1).start`, so the union
/// over `0..total_frames` partitions `0..aligned_sample_count(total_frames, ..)`
/// with zero sample drift.
pub fn frame_sample_range(
    frame_index: u64,
    sample_rate: u32,
    fps: VideoRate,
) -> Result<Range<u64>, String> {
    let next_frame = frame_index
        .checked_add(1)
        .ok_or("video frame index overflow")?;
    let start = aligned_sample_count(frame_index, sample_rate, fps)?;
    let end = aligned_sample_count(next_frame, sample_rate, fps)?;
    Ok(start..end)
}

/// Convert a decibel gain value to linear amplitude multiplier.
#[must_use]
pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Convert a positive linear amplitude multiplier to decibels, validated against
/// [`MIN_GAIN_DB`]..=[`MAX_GAIN_DB`].
pub fn linear_to_db(linear: f32) -> Result<f32, String> {
    if !linear.is_finite() || linear <= 0.0 {
        return Err("linear gain must be finite and strictly positive".into());
    }
    let db = 20.0 * linear.log10();
    validate_gain_db(db, "linear gain")?;
    Ok(db)
}

fn validate_gain_db(db: f32, context: &str) -> Result<(), String> {
    if !db.is_finite() || !(MIN_GAIN_DB..=MAX_GAIN_DB).contains(&db) {
        return Err(format!(
            "{context} {db} dB outside supported range {MIN_GAIN_DB}..={MAX_GAIN_DB} dB"
        ));
    }
    Ok(())
}

/// How a clip's timeline span is anchored to the delivery audio clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipTiming {
    /// Aligned to exact video frame boundaries:
    /// `start = floor(start_frame * sample_rate / fps)`,
    /// `end = floor((start_frame + duration_frames) * sample_rate / fps)`.
    VideoFrames {
        start_frame: u64,
        duration_frames: u64,
    },
    /// Already resolved to exact sample offsets at the delivery sample rate.
    Samples {
        start_sample: u64,
        sample_count: u64,
    },
}

impl ClipTiming {
    /// Resolve this clip's `[start, end)` range in delivery-rate stereo samples.
    pub fn resolve_sample_range(
        self,
        sample_rate: u32,
        fps: VideoRate,
    ) -> Result<Range<u64>, String> {
        match self {
            Self::VideoFrames {
                start_frame,
                duration_frames,
            } => {
                let end_frame = start_frame
                    .checked_add(duration_frames)
                    .ok_or("clip video frame range overflow")?;
                let start = aligned_sample_count(start_frame, sample_rate, fps)?;
                let end = aligned_sample_count(end_frame, sample_rate, fps)?;
                if end <= start {
                    return Err("clip resolves to zero audio samples".into());
                }
                Ok(start..end)
            }
            Self::Samples {
                start_sample,
                sample_count,
            } => {
                if sample_count == 0 {
                    return Err("clip sample count must be > 0".into());
                }
                let end = start_sample
                    .checked_add(sample_count)
                    .ok_or("clip sample range overflow")?;
                Ok(start_sample..end)
            }
        }
    }

    /// Video frame span `(start_frame, end_frame)` if video-frame anchored.
    #[must_use]
    pub const fn video_frame_span(self) -> Option<(u64, u64)> {
        match self {
            Self::VideoFrames {
                start_frame,
                duration_frames,
            } => match start_frame.checked_add(duration_frames) {
                Some(end_frame) => Some((start_frame, end_frame)),
                None => None,
            },
            Self::Samples { .. } => None,
        }
    }
}

/// Per-track mixing parameters for [`MixdownSpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct MixdownTrackSpec {
    pub name: String,
    pub gain_db: f32,
    pub mute: bool,
    pub solo: bool,
}

impl Default for MixdownTrackSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            gain_db: 0.0,
            mute: false,
            solo: false,
        }
    }
}

impl MixdownTrackSpec {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_gain_db(mut self, gain_db: f32) -> Self {
        self.gain_db = gain_db;
        self
    }

    pub fn with_linear_gain(mut self, linear: f32) -> Result<Self, String> {
        self.gain_db = linear_to_db(linear)?;
        Ok(self)
    }

    #[must_use]
    pub const fn with_mute(mut self, mute: bool) -> Self {
        self.mute = mute;
        self
    }

    #[must_use]
    pub const fn with_solo(mut self, solo: bool) -> Self {
        self.solo = solo;
        self
    }
}

/// Per-clip mixing parameters and stereo source buffer for [`MixdownSpec`].
#[derive(Debug, Clone)]
pub struct MixdownClipSpec {
    pub clip_id: Option<ClipId>,
    pub label: String,
    pub track: usize,
    pub timing: ClipTiming,
    pub source_in_samples: u64,
    pub gain_db: f32,
    pub fade_in: Fade,
    pub fade_out: Fade,
    pub source: Arc<[StereoF32]>,
}

impl MixdownClipSpec {
    /// Construct a clip anchored to video frame boundaries `(start_frame, duration_frames)`.
    #[must_use]
    pub fn from_video_frames(
        label: impl Into<String>,
        track: usize,
        start_frame: u64,
        duration_frames: u64,
        source: Arc<[StereoF32]>,
    ) -> Self {
        Self {
            clip_id: None,
            label: label.into(),
            track,
            timing: ClipTiming::VideoFrames {
                start_frame,
                duration_frames,
            },
            source_in_samples: 0,
            gain_db: 0.0,
            fade_in: Fade::NONE,
            fade_out: Fade::NONE,
            source,
        }
    }

    /// Construct a clip anchored to exact delivery-rate sample offsets.
    #[must_use]
    pub fn from_samples(
        label: impl Into<String>,
        track: usize,
        start_sample: u64,
        sample_count: u64,
        source: Arc<[StereoF32]>,
    ) -> Self {
        Self {
            clip_id: None,
            label: label.into(),
            track,
            timing: ClipTiming::Samples {
                start_sample,
                sample_count,
            },
            source_in_samples: 0,
            gain_db: 0.0,
            fade_in: Fade::NONE,
            fade_out: Fade::NONE,
            source,
        }
    }

    #[must_use]
    pub const fn with_clip_id(mut self, id: ClipId) -> Self {
        self.clip_id = Some(id);
        self
    }

    #[must_use]
    pub const fn with_source_in(mut self, source_in_samples: u64) -> Self {
        self.source_in_samples = source_in_samples;
        self
    }

    #[must_use]
    pub const fn with_gain_db(mut self, gain_db: f32) -> Self {
        self.gain_db = gain_db;
        self
    }

    pub fn with_linear_gain(mut self, linear: f32) -> Result<Self, String> {
        self.gain_db = linear_to_db(linear)?;
        Ok(self)
    }

    #[must_use]
    pub const fn with_fades(mut self, fade_in: Fade, fade_out: Fade) -> Self {
        self.fade_in = fade_in;
        self.fade_out = fade_out;
        self
    }
}

/// Complete specification of a multi-track audio mixdown pass.
///
/// Solo/mute semantics:
/// - If no track has `solo == true`, a track is audible iff `!track.mute`.
/// - If one or more tracks have `solo == true`, a track is audible iff `track.solo && !track.mute`.
#[derive(Debug, Clone)]
pub struct MixdownSpec {
    pub sample_rate: u32,
    pub fps: VideoRate,
    pub total_frames: u64,
    pub master_gain_db: f32,
    pub block_frames: usize,
    pub measure_loudness: bool,
    pub tracks: Vec<MixdownTrackSpec>,
    pub clips: Vec<MixdownClipSpec>,
}

impl Default for MixdownSpec {
    fn default() -> Self {
        Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            fps: VideoRate::FPS_24,
            total_frames: 0,
            master_gain_db: 0.0,
            block_frames: DEFAULT_BLOCK_FRAMES,
            measure_loudness: true,
            tracks: Vec::new(),
            clips: Vec::new(),
        }
    }
}

impl MixdownSpec {
    #[must_use]
    pub fn new(sample_rate: u32, fps: VideoRate, total_frames: u64) -> Self {
        Self {
            sample_rate,
            fps,
            total_frames,
            ..Self::default()
        }
    }

    /// Exact target stereo sample count: `floor(total_frames * sample_rate / fps)`.
    pub fn expected_sample_count(&self) -> Result<u64, String> {
        aligned_sample_count(self.total_frames, self.sample_rate, self.fps)
    }

    /// True if any track is soloed.
    #[must_use]
    pub fn any_solo(&self) -> bool {
        self.tracks.iter().any(|t| t.solo)
    }

    /// Effective mute state of track `index` after applying solo/mute rules.
    #[must_use]
    pub fn track_effectively_muted(&self, track: &MixdownTrackSpec) -> bool {
        if self.any_solo() {
            track.mute || !track.solo
        } else {
            track.mute
        }
    }

    /// Validate all timing, rate, gain, track and clip constraints without rendering.
    pub fn validate(&self) -> Result<(), String> {
        self.expected_sample_count()?;
        if self.block_frames == 0 {
            return Err("mixdown block_frames must be > 0".into());
        }
        validate_gain_db(self.master_gain_db, "master gain")?;
        let _ = self.build_mixer()?;
        Ok(())
    }

    /// Build a configured [`nle::AudioMixer`] preserving 1:1 clip order for A/V sync checks.
    pub fn build_mixer(&self) -> Result<AudioMixer, String> {
        let _ = self.expected_sample_count()?;
        if self.block_frames == 0 {
            return Err("mixdown block_frames must be > 0".into());
        }
        validate_gain_db(self.master_gain_db, "master gain")?;

        let mut mixer = AudioMixer::new(self.sample_rate)?;
        mixer.set_master_gain_db(self.master_gain_db)?;

        let any_solo = self.any_solo();
        for (idx, track) in self.tracks.iter().enumerate() {
            validate_gain_db(track.gain_db, &format!("track {idx} ({}) gain", track.name))?;
            let effective_mute = if any_solo {
                track.mute || !track.solo
            } else {
                track.mute
            };
            mixer.add_track(MixTrack {
                gain_db: track.gain_db,
                mute: effective_mute,
            })?;
        }

        for clip in &self.clips {
            if clip.track >= self.tracks.len() {
                return Err(format!(
                    "clip '{}' references missing track {}",
                    clip.label, clip.track
                ));
            }
            let range = clip
                .timing
                .resolve_sample_range(self.sample_rate, self.fps)?;
            mixer.add_clip(MixClip {
                track: clip.track,
                start: range.start,
                source_in: clip.source_in_samples,
                frames: range.end - range.start,
                gain_db: clip.gain_db,
                fade_in: clip.fade_in,
                fade_out: clip.fade_out,
                source: Arc::clone(&clip.source),
            })?;
        }

        Ok(mixer)
    }

    /// Build a [`MixdownSpec`] from an existing [`nle::AudioMixer`].
    ///
    /// Note: [`nle::AudioMixer`] does not expose a getter for `master_gain_db`,
    /// so `master_gain_db` defaults to `0.0`.
    pub fn from_mixer(mixer: &AudioMixer, fps: VideoRate, total_frames: u64) -> Result<Self, String> {
        let sample_rate = mixer.sample_rate();
        let _ = aligned_sample_count(total_frames, sample_rate, fps)?;
        let tracks = mixer
            .tracks()
            .iter()
            .enumerate()
            .map(|(i, t)| MixdownTrackSpec {
                name: format!("A{}", i + 1),
                gain_db: t.gain_db,
                mute: t.mute,
                solo: false,
            })
            .collect();
        let clips = mixer
            .clips()
            .iter()
            .enumerate()
            .map(|(i, c)| MixdownClipSpec {
                clip_id: None,
                label: format!("clip_{i}"),
                track: c.track,
                timing: ClipTiming::Samples {
                    start_sample: c.start,
                    sample_count: c.frames,
                },
                source_in_samples: c.source_in,
                gain_db: c.gain_db,
                fade_in: c.fade_in,
                fade_out: c.fade_out,
                source: Arc::clone(&c.source),
            })
            .collect();
        Ok(Self {
            sample_rate,
            fps,
            total_frames,
            tracks,
            clips,
            ..Self::default()
        })
    }

    /// Build a [`MixdownSpec`] directly from a [`MediaWorkspace`].
    pub fn from_media_workspace<S: FrameSource + Clone + Send + 'static>(
        ws: &MediaWorkspace<S>,
    ) -> Result<Self, String> {
        let cfg = ws.config();
        let mixer = ws.mixer()?;
        Self::from_mixer(&mixer, VideoRate::integer(cfg.fps), ws.frame_count())
    }

    /// Build a [`MixdownSpec`] from an [`nle::NleTimeline`] with optional per-track
    /// gain/mute/solo overrides and per-clip fades/gains.
    #[allow(clippy::too_many_arguments)]
    pub fn from_timeline(
        edit: &NleTimeline,
        sample_rate: u32,
        fps: VideoRate,
        total_frames: u64,
        sources: &BTreeMap<u32, Arc<[StereoF32]>>,
        fades: &BTreeMap<ClipId, (Fade, Fade)>,
        gains_db: &BTreeMap<ClipId, f32>,
        track_overrides: &BTreeMap<TrackId, MixdownTrackSpec>,
    ) -> Result<Self, String> {
        let _ = aligned_sample_count(total_frames, sample_rate, fps)?;
        let state = edit.state();
        let tps = u128::from(state.ticks_per_sec);
        if tps == 0 {
            return Err("invalid timeline clock".into());
        }
        let to_samples = |ticks: u64| -> Result<u64, String> {
            let scaled = u128::from(ticks) * u128::from(sample_rate);
            if !scaled.is_multiple_of(tps) {
                return Err("audio clip not on a sample boundary".into());
            }
            u64::try_from(scaled / tps).map_err(|_| "audio clip overflow".into())
        };

        let mut tracks = Vec::new();
        let mut track_index = BTreeMap::new();
        for (&id, name) in &state.tracks {
            if state.track_kind(id) == Some(TrackKind::Audio) {
                let spec = track_overrides
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| MixdownTrackSpec::new(name.clone()));
                track_index.insert(id, tracks.len());
                tracks.push(spec);
            }
        }

        let mut clips = Vec::new();
        for clip in state.clips.values() {
            let Some(&track) = track_index.get(&clip.track_id) else {
                continue;
            };
            let source = sources
                .get(&clip.asset_id)
                .ok_or_else(|| format!("unbound audio asset {}", clip.asset_id))?;
            if to_samples(clip.source_total_ticks)? != source.len() as u64 {
                return Err(format!("audio source length mismatch for asset {}", clip.asset_id));
            }
            let (fade_in, fade_out) = fades
                .get(&clip.id)
                .copied()
                .unwrap_or((Fade::NONE, Fade::NONE));
            clips.push(MixdownClipSpec {
                clip_id: Some(clip.id),
                label: format!("clip_{}", clip.id),
                track,
                timing: ClipTiming::Samples {
                    start_sample: to_samples(clip.start_tick)?,
                    sample_count: to_samples(clip.duration_ticks)?,
                },
                source_in_samples: to_samples(clip.source_in_tick)?,
                gain_db: gains_db.get(&clip.id).copied().unwrap_or(0.0),
                fade_in,
                fade_out,
                source: Arc::clone(source),
            });
        }

        let spec = Self {
            sample_rate,
            fps,
            total_frames,
            tracks,
            clips,
            ..Self::default()
        };
        spec.validate()?;
        Ok(spec)
    }
}

/// Statistics produced by a mixdown pass.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MixStats {
    /// Total stereo sample frames mixed (matches exact video-aligned sample count).
    pub sample_count: u64,
    /// Maximum absolute linear sample amplitude across both channels (may exceed `1.0`).
    pub peak_amplitude: f32,
    /// Number of channel samples whose magnitude exceeded `1.0` (clipping overs).
    pub overs: u64,
    /// Number of non-finite (`NaN` or infinite) channel samples encountered.
    pub non_finite: u64,
    /// Number of streaming blocks mixed.
    pub blocks: u64,
    /// Gated integrated loudness in LUFS via ITU-R BS.1770-4 (when enabled and >= 400 ms above gate).
    pub integrated_lufs: Option<f64>,
    /// Full ITU-R BS.1770-4 / EBU R128 loudness report when loudness metering is enabled.
    pub loudness: Option<LoudnessReport>,
}

impl MixStats {
    /// True when the mixdown contains no clipping overs and no non-finite samples.
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.overs == 0 && self.non_finite == 0
    }

    fn merge_block(&mut self, block: nle::MixStats) {
        self.sample_count += block.frames;
        self.peak_amplitude = self.peak_amplitude.max(block.peak);
        self.overs += block.clipped;
        self.non_finite += block.non_finite;
        self.blocks += 1;
    }

    /// Convert raw [`nle::MixStats`] (without loudness metering) into [`MixStats`].
    #[must_use]
    pub fn from_nle_stats(stats: nle::MixStats) -> Self {
        Self {
            sample_count: stats.frames,
            peak_amplitude: stats.peak,
            overs: stats.clipped,
            non_finite: stats.non_finite,
            blocks: u64::from(stats.frames > 0),
            integrated_lufs: None,
            loudness: None,
        }
    }
}

/// Per-clip A/V sync offset audit comparing spec boundaries against mixer placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSyncCheck {
    pub clip_index: usize,
    pub label: String,
    pub track: usize,
    pub expected_start_sample: u64,
    pub actual_start_sample: u64,
    pub expected_end_sample: u64,
    pub actual_end_sample: u64,
    pub start_drift_samples: i64,
    pub end_drift_samples: i64,
}

impl ClipSyncCheck {
    #[must_use]
    pub const fn is_exact(&self) -> bool {
        self.start_drift_samples == 0 && self.end_drift_samples == 0
    }
}

/// Report verifying exact sample count alignment and zero drift at clip transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvSyncReport {
    pub total_frames: u64,
    pub sample_rate: u32,
    pub fps: VideoRate,
    pub expected_total_samples: u64,
    pub actual_total_samples: u64,
    pub max_abs_drift_samples: u64,
    /// Number of contiguous video-frame clip transitions verified with zero gap/overlap.
    pub verified_transitions: usize,
    pub boundary_checks: Vec<ClipSyncCheck>,
}

impl AvSyncReport {
    /// True iff total sample count matches `floor(total_frames * sample_rate / fps)`
    /// and every checked clip boundary has zero sample drift.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.actual_total_samples == self.expected_total_samples
            && self.max_abs_drift_samples == 0
            && self.boundary_checks.iter().all(ClipSyncCheck::is_exact)
    }
}

fn signed_sample_diff(actual: u64, expected: u64) -> Result<i64, String> {
    let diff = i128::from(actual) - i128::from(expected);
    i64::try_from(diff).map_err(|_| "A/V sync drift exceeds i64".into())
}

/// Verify that `mixer` places every clip from `spec` on exact expected sample
/// boundaries and that touching video-frame clips on the same track transition
/// with zero gap and zero overlap.
pub fn verify_av_sync(spec: &MixdownSpec, mixer: &AudioMixer) -> Result<AvSyncReport, String> {
    let expected_total_samples = spec.expected_sample_count()?;
    if mixer.sample_rate() != spec.sample_rate {
        return Err(format!(
            "mixer sample rate {} Hz does not match spec {} Hz",
            mixer.sample_rate(),
            spec.sample_rate
        ));
    }
    if mixer.clips().len() != spec.clips.len() {
        return Err(format!(
            "mixer clip count {} does not match spec clip count {}",
            mixer.clips().len(),
            spec.clips.len()
        ));
    }

    let mut boundary_checks = Vec::with_capacity(spec.clips.len());
    let mut max_abs_drift_samples = 0u64;
    let mut by_track: BTreeMap<usize, Vec<(u64, u64, u64, u64)>> = BTreeMap::new();

    for (idx, (clip_spec, mixer_clip)) in spec.clips.iter().zip(mixer.clips().iter()).enumerate() {
        let expected = clip_spec
            .timing
            .resolve_sample_range(spec.sample_rate, spec.fps)?;
        let actual_start = mixer_clip.start;
        let actual_end = mixer_clip.end();
        let start_drift = signed_sample_diff(actual_start, expected.start)?;
        let end_drift = signed_sample_diff(actual_end, expected.end)?;
        max_abs_drift_samples = max_abs_drift_samples
            .max(start_drift.unsigned_abs())
            .max(end_drift.unsigned_abs());

        if let Some((sf, ef)) = clip_spec.timing.video_frame_span() {
            by_track
                .entry(clip_spec.track)
                .or_default()
                .push((sf, ef, actual_start, actual_end));
        }

        boundary_checks.push(ClipSyncCheck {
            clip_index: idx,
            label: clip_spec.label.clone(),
            track: clip_spec.track,
            expected_start_sample: expected.start,
            actual_start_sample: actual_start,
            expected_end_sample: expected.end,
            actual_end_sample: actual_end,
            start_drift_samples: start_drift,
            end_drift_samples: end_drift,
        });
    }

    let mut verified_transitions = 0usize;
    for mut spans in by_track.into_values() {
        spans.sort_by_key(|&(sf, ef, _, _)| (sf, ef));
        for pair in spans.windows(2) {
            let (_, prev_ef, _, prev_end_sample) = pair[0];
            let (next_sf, _, next_start_sample, _) = pair[1];
            if prev_ef == next_sf {
                let transition_drift = next_start_sample.abs_diff(prev_end_sample);
                max_abs_drift_samples = max_abs_drift_samples.max(transition_drift);
                if transition_drift != 0 {
                    return Err(format!(
                        "A/V sync drift of {transition_drift} samples at frame boundary {next_sf}"
                    ));
                }
                verified_transitions += 1;
            }
        }
    }

    Ok(AvSyncReport {
        total_frames: spec.total_frames,
        sample_rate: spec.sample_rate,
        fps: spec.fps,
        expected_total_samples,
        actual_total_samples: expected_total_samples,
        max_abs_drift_samples,
        verified_transitions,
        boundary_checks,
    })
}

/// One streamed block of mixed stereo `f32` audio.
#[derive(Debug, Clone, Copy)]
pub struct AudioMixBlock<'a> {
    pub start_sample: u64,
    pub samples: &'a [StereoF32],
}

/// Convert a single `f32` sample to saturating signed 16-bit PCM, matching
/// [`nle::AudioMixer::mix_pcm16`] bit-for-bit.
#[inline]
#[must_use]
pub fn f32_to_pcm16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
}

/// Mixed stereo buffer aligned to an exact video frame count.
///
/// Designed so `media_delivery::deliver` can inspect stats/sync and pass either
/// full buffers or exact per-frame slices directly to `movie_sink`.
#[derive(Debug, Clone)]
pub struct MixedAudioBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub total_frames: u64,
    pub fps: VideoRate,
    pub stereo_f32: Vec<StereoF32>,
    pub stats: MixStats,
    pub sync: AvSyncReport,
}

impl MixedAudioBuffer {
    #[must_use]
    pub fn sample_count(&self) -> u64 {
        self.stereo_f32.len() as u64
    }

    #[must_use]
    pub fn as_stereo_f32(&self) -> &[StereoF32] {
        &self.stereo_f32
    }

    #[must_use]
    pub fn interleaved_f32(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.stereo_f32.len() * 2);
        for &[l, r] in &self.stereo_f32 {
            out.push(l);
            out.push(r);
        }
        out
    }

    #[must_use]
    pub fn to_stereo_i16(&self) -> Vec<[i16; 2]> {
        self.stereo_f32
            .iter()
            .map(|&[l, r]| [f32_to_pcm16(l), f32_to_pcm16(r)])
            .collect()
    }

    #[must_use]
    pub fn to_interleaved_i16(&self) -> Vec<i16> {
        let mut out = Vec::with_capacity(self.stereo_f32.len() * 2);
        for &[l, r] in &self.stereo_f32 {
            out.push(f32_to_pcm16(l));
            out.push(f32_to_pcm16(r));
        }
        out
    }

    /// Exact stereo `f32` samples for output video frame `frame_index`.
    pub fn frame_slice_f32(&self, frame_index: u64) -> Result<&[StereoF32], String> {
        if frame_index >= self.total_frames {
            return Err(format!(
                "video frame {frame_index} out of range (total {})",
                self.total_frames
            ));
        }
        let range = frame_sample_range(frame_index, self.sample_rate, self.fps)?;
        let start = usize::try_from(range.start).map_err(|_| "frame sample offset overflow")?;
        let end = usize::try_from(range.end).map_err(|_| "frame sample end overflow")?;
        self.stereo_f32
            .get(start..end)
            .ok_or_else(|| "mixed audio buffer shorter than video frame range".into())
    }

    /// Exact stereo `i16` samples for output video frame `frame_index`.
    pub fn frame_slice_i16(&self, frame_index: u64) -> Result<Vec<[i16; 2]>, String> {
        let slice = self.frame_slice_f32(frame_index)?;
        Ok(slice
            .iter()
            .map(|&[l, r]| [f32_to_pcm16(l), f32_to_pcm16(r)])
            .collect())
    }

    /// Encode the full mixed buffer as a canonical 44-byte header PCM16 stereo WAV.
    pub fn encode_wav_bytes(&self) -> Result<Vec<u8>, String> {
        let _ = wav_data_len(self.sample_count())
            .ok_or("mixed audio exceeds the 4 GiB RIFF/WAVE limit")?;
        Ok(mediaio::encode_pcm16_stereo_wav_bytes(
            self.sample_rate,
            &self.to_interleaved_i16(),
        ))
    }
}

/// Stream the mixdown block-by-block through `on_block` without allocating a
/// whole-program buffer. Computes peak, overs, and optional BS.1770 loudness.
pub fn stream_mix_blocks(
    spec: &MixdownSpec,
    mut on_block: impl FnMut(AudioMixBlock<'_>) -> Result<(), String>,
) -> Result<(MixStats, AvSyncReport), String> {
    let mixer = spec.build_mixer()?;
    let sync = verify_av_sync(spec, &mixer)?;
    if !sync.is_locked() {
        return Err(format!(
            "A/V sync drift detected (max {} samples)",
            sync.max_abs_drift_samples
        ));
    }

    let total_samples = sync.expected_total_samples;
    let block_cap = spec.block_frames.min(total_samples.max(1) as usize);
    let mut block = vec![[0.0f32; 2]; block_cap];
    let mut meter = if spec.measure_loudness {
        Some(LoudnessMeter::new(spec.sample_rate, &STEREO_CHANNELS).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let mut interleaved = if meter.is_some() {
        Vec::with_capacity(block_cap * 2)
    } else {
        Vec::new()
    };

    let mut stats = MixStats::default();
    let mut cursor = 0u64;
    while cursor < total_samples {
        let n = (total_samples - cursor).min(spec.block_frames as u64) as usize;
        let slice = &mut block[..n];
        let block_stats = mixer.mix_into(cursor, slice);
        if block_stats.non_finite > 0 {
            return Err("audio mix produced non-finite samples".into());
        }
        if let Some(m) = &mut meter {
            interleaved.clear();
            for &[l, r] in slice.iter() {
                interleaved.push(l);
                interleaved.push(r);
            }
            m.push_interleaved(&interleaved).map_err(|e| e.to_string())?;
        }
        stats.merge_block(block_stats);
        on_block(AudioMixBlock {
            start_sample: cursor,
            samples: slice,
        })?;
        cursor += n as u64;
    }

    if let Some(m) = meter {
        let report = m.report();
        stats.integrated_lufs = report.integrated_lufs;
        stats.loudness = Some(report);
    }

    Ok((stats, sync))
}

/// Stream the mixdown one exact video frame at a time:
/// `on_frame(frame_index, first_sample, stereo_samples)`.
///
/// The sum of delivered slice lengths equals `aligned_sample_count(total_frames, ..)`
/// with zero sample drift and bounded memory.
pub fn stream_mix_frame_aligned(
    spec: &MixdownSpec,
    mut on_frame: impl FnMut(u64, u64, &[StereoF32]) -> Result<(), String>,
) -> Result<(MixStats, AvSyncReport), String> {
    let mixer = spec.build_mixer()?;
    let sync = verify_av_sync(spec, &mixer)?;
    if !sync.is_locked() {
        return Err(format!(
            "A/V sync drift detected (max {} samples)",
            sync.max_abs_drift_samples
        ));
    }

    let mut meter = if spec.measure_loudness {
        Some(LoudnessMeter::new(spec.sample_rate, &STEREO_CHANNELS).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let mut frame_buf: Vec<StereoF32> = Vec::new();
    let mut interleaved: Vec<f32> = Vec::new();
    let mut stats = MixStats::default();

    for frame_index in 0..spec.total_frames {
        let range = frame_sample_range(frame_index, spec.sample_rate, spec.fps)?;
        let count = usize::try_from(range.end - range.start)
            .map_err(|_| "per-frame audio block exceeds usize")?;
        frame_buf.resize(count, [0.0; 2]);
        let block_stats = mixer.mix_into(range.start, &mut frame_buf);
        if block_stats.non_finite > 0 {
            return Err("audio mix produced non-finite samples".into());
        }
        if let Some(m) = &mut meter {
            interleaved.clear();
            interleaved.reserve(count * 2);
            for &[l, r] in &frame_buf {
                interleaved.push(l);
                interleaved.push(r);
            }
            m.push_interleaved(&interleaved).map_err(|e| e.to_string())?;
        }
        stats.merge_block(block_stats);
        on_frame(frame_index, range.start, &frame_buf)?;
    }

    if let Some(m) = meter {
        let report = m.report();
        stats.integrated_lufs = report.integrated_lufs;
        stats.loudness = Some(report);
    }

    Ok((stats, sync))
}

/// Mix the entire specification into an in-memory [`MixedAudioBuffer`] using the
/// same block-by-block streaming path as [`stream_mix_blocks`].
pub fn mix_to_buffer(spec: &MixdownSpec) -> Result<MixedAudioBuffer, String> {
    let expected = spec.expected_sample_count()?;
    let capacity = usize::try_from(expected)
        .map_err(|_| "mixed audio buffer exceeds platform address space")?;
    let mut stereo_f32 = Vec::with_capacity(capacity);
    let (stats, sync) = stream_mix_blocks(spec, |block| {
        stereo_f32.extend_from_slice(block.samples);
        Ok(())
    })?;
    debug_assert_eq!(stereo_f32.len() as u64, sync.expected_total_samples);
    Ok(MixedAudioBuffer {
        sample_rate: spec.sample_rate,
        channels: 2,
        total_frames: spec.total_frames,
        fps: spec.fps,
        stereo_f32,
        stats,
        sync,
    })
}

/// Result of writing a streamed PCM16 stereo WAV deliverable.
#[derive(Debug, Clone)]
pub struct WavMixdownReport {
    pub path: PathBuf,
    pub sample_rate: u32,
    pub channels: u16,
    pub wav_bytes: u64,
    pub data_bytes: u32,
    pub stats: MixStats,
    pub sync: AvSyncReport,
}

/// Compute the PCM16 stereo WAV `data` chunk byte length if it fits RIFF/WAVE.
pub fn wav_data_len(sample_frames: u64) -> Option<u32> {
    let len = u32::try_from(sample_frames.checked_mul(BYTES_PER_STEREO_PCM16_FRAME)?).ok()?;
    len.checked_add(WAV_HEADER_BYTES as u32 - 8)?;
    Some(len)
}

/// Canonical 44-byte RIFF/WAVE PCM16 stereo header matching `mediaio::wav`.
#[must_use]
pub fn wav_header_pcm16_stereo(sample_rate: u32, data_len: u32) -> [u8; WAV_HEADER_BYTES] {
    let byte_rate = sample_rate * 4;
    let riff_size = data_len + 36;
    let mut h = [0u8; WAV_HEADER_BYTES];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&2u16.to_le_bytes());
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&4u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

fn temp_sibling_path(dest: &Path) -> Result<PathBuf, String> {
    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
    let file_name = dest
        .file_name()
        .ok_or("WAV destination must include a file name")?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    Ok(dest.with_file_name(format!(
        ".{}.partial-{}-{stamp}-{seq}",
        file_name.to_string_lossy(),
        std::process::id()
    )))
}

fn reject_symlink_or_dir(dest: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err("refusing to write WAV through a symlink".into())
        }
        Ok(meta) if meta.is_dir() => Err("WAV destination is a directory".into()),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Stream the mixdown to `dest` as a canonical PCM16 stereo RIFF/WAVE file.
///
/// Writes to a unique sibling temp file (`create_new`), syncs to disk, verifies
/// exact header and data byte count, and publishes via atomic `rename`. Any error
/// or cancellation from `on_progress` removes the temp file and leaves any
/// previous file at `dest` untouched.
pub fn write_mixdown_wav(
    spec: &MixdownSpec,
    dest: &Path,
    mut on_progress: impl FnMut(f32) -> Result<(), String>,
) -> Result<WavMixdownReport, String> {
    if dest.as_os_str().is_empty() {
        return Err("WAV destination path is empty".into());
    }
    let total_samples = spec.expected_sample_count()?;
    let data_bytes = wav_data_len(total_samples)
        .ok_or("audio mixdown exceeds the 4 GiB RIFF/WAVE limit")?;
    let _ = spec
        .sample_rate
        .checked_mul(4)
        .ok_or("sample rate too high for WAV byte rate")?;

    // Validate before touching the filesystem.
    spec.validate()?;
    reject_symlink_or_dir(dest)?;

    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("create WAV output directory: {e}"))?;

    let temp_path = temp_sibling_path(dest)?;
    let write_result = (|| -> Result<(MixStats, AvSyncReport), String> {
        let file = fs::File::create_new(&temp_path)
            .map_err(|e| format!("create temporary WAV {}: {e}", temp_path.display()))?;
        let mut writer = BufWriter::new(file);
        writer
            .write_all(&wav_header_pcm16_stereo(spec.sample_rate, data_bytes))
            .map_err(|e| format!("write WAV header: {e}"))?;

        let mut payload_bytes = 0u64;
        let mut pcm_bytes = Vec::with_capacity(spec.block_frames.min(total_samples.max(1) as usize) * 4);
        let (stats, sync) = stream_mix_blocks(spec, |block| {
            let fraction = if total_samples == 0 {
                1.0
            } else {
                block.start_sample as f32 / total_samples as f32
            };
            on_progress(fraction)?;
            pcm_bytes.clear();
            for &[l, r] in block.samples {
                pcm_bytes.extend_from_slice(&f32_to_pcm16(l).to_le_bytes());
                pcm_bytes.extend_from_slice(&f32_to_pcm16(r).to_le_bytes());
            }
            writer
                .write_all(&pcm_bytes)
                .map_err(|e| format!("write WAV payload: {e}"))?;
            payload_bytes += pcm_bytes.len() as u64;
            Ok(())
        })?;

        if payload_bytes != u64::from(data_bytes) {
            return Err(format!(
                "WAV payload byte count mismatch: wrote {payload_bytes}, header declared {data_bytes}"
            ));
        }

        let file = writer
            .into_inner()
            .map_err(|e| format!("flush WAV buffer: {}", e.error()))?;
        file.sync_all().map_err(|e| format!("sync WAV file: {e}"))?;

        on_progress(1.0)?;
        reject_symlink_or_dir(dest)?;
        fs::rename(&temp_path, dest)
            .map_err(|e| format!("publish WAV {}: {e}", dest.display()))?;
        Ok((stats, sync))
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }

    let (stats, sync) = write_result?;
    Ok(WavMixdownReport {
        path: dest.to_path_buf(),
        sample_rate: spec.sample_rate,
        channels: 2,
        wav_bytes: WAV_HEADER_BYTES as u64 + u64::from(data_bytes),
        data_bytes,
        stats,
        sync,
    })
}
