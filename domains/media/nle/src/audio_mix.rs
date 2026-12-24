//! Multi-track stereo audio mixer with per-clip gain and linear or equal-power fades.
//!
//! Sources are 32-bit float stereo frames (16-bit PCM converts losslessly with
//! [`pcm16_to_f32`]). Mixing is block based, so a long timeline never needs a
//! whole-program buffer. The mixer never hides overload: [`MixStats`] reports
//! the peak, samples above full scale and non-finite samples of each block.

use crate::{ClipId, NleTimeline, TrackKind};
use std::{collections::BTreeMap, f32::consts::FRAC_PI_2, sync::Arc};

pub type StereoF32 = [f32; 2];

/// Gain law of a fade. Equal power keeps `in^2 + out^2 == 1` across a crossfade;
/// linear keeps `in + out == 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FadeCurve {
    Linear,
    EqualPower,
}

impl FadeCurve {
    /// Gain for normalised fade position `x` in `[0, 1]`.
    #[must_use]
    pub fn gain(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::Linear => x,
            Self::EqualPower => (x * FRAC_PI_2).sin(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fade {
    pub frames: u64,
    pub curve: FadeCurve,
}

impl Fade {
    pub const NONE: Self = Self {
        frames: 0,
        curve: FadeCurve::Linear,
    };

    #[must_use]
    pub const fn new(frames: u64, curve: FadeCurve) -> Self {
        Self { frames, curve }
    }
}

/// A region of a source placed on a mixer track.
#[derive(Debug, Clone)]
pub struct MixClip {
    pub track: usize,
    /// First output frame.
    pub start: u64,
    /// First source frame.
    pub source_in: u64,
    pub frames: u64,
    pub gain_db: f32,
    /// Fade-in gain at clip offset `i < n` is `curve(i / n)`.
    pub fade_in: Fade,
    /// Fade-out gain at offset `j` of the last `n` frames is `curve(1 - j / n)`.
    /// A fade-out and a fade-in over the same frames sum to unity (linear) or unity power.
    pub fade_out: Fade,
    pub source: Arc<[StereoF32]>,
}

impl MixClip {
    #[must_use]
    pub fn end(&self) -> u64 {
        self.start + self.frames
    }

    fn envelope(&self, offset: u64) -> f32 {
        let mut g = 1.0;
        let fi = self.fade_in;
        if offset < fi.frames {
            g *= fi.curve.gain(offset as f32 / fi.frames as f32);
        }
        let fo = self.fade_out;
        let tail = self.frames - fo.frames;
        if fo.frames > 0 && offset >= tail {
            g *= fo
                .curve
                .gain(1.0 - (offset - tail) as f32 / fo.frames as f32);
        }
        g
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixTrack {
    pub gain_db: f32,
    pub mute: bool,
}

impl Default for MixTrack {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            mute: false,
        }
    }
}

/// Block statistics. `clipped` counts channel samples whose magnitude exceeds 1.0.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MixStats {
    pub frames: u64,
    pub peak: f32,
    pub clipped: u64,
    pub non_finite: u64,
}

impl MixStats {
    pub fn merge(&mut self, other: Self) {
        self.frames += other.frames;
        self.peak = self.peak.max(other.peak);
        self.clipped += other.clipped;
        self.non_finite += other.non_finite;
    }
}

const GAIN_RANGE_DB: std::ops::RangeInclusive<f32> = -96.0..=24.0;

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn valid_db(db: f32) -> bool {
    db.is_finite() && GAIN_RANGE_DB.contains(&db)
}

#[derive(Debug, Clone)]
pub struct AudioMixer {
    sample_rate: u32,
    master_gain_db: f32,
    tracks: Vec<MixTrack>,
    clips: Vec<MixClip>,
    // First sample of each loaded buffer in the original source. MixClip
    // remains buffer-relative so its slice and public constructor stay valid.
    source_origins: Vec<u64>,
}

impl AudioMixer {
    pub fn new(sample_rate: u32) -> Result<Self, String> {
        if !(8_000..=384_000).contains(&sample_rate) {
            return Err("unsupported mixer sample rate".into());
        }
        Ok(Self {
            sample_rate,
            master_gain_db: 0.0,
            tracks: Vec::new(),
            clips: Vec::new(),
            source_origins: Vec::new(),
        })
    }

    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    #[must_use]
    pub fn tracks(&self) -> &[MixTrack] {
        &self.tracks
    }

    #[must_use]
    pub fn clips(&self) -> &[MixClip] {
        &self.clips
    }

    /// Record start, original source in-point and duration in stereo samples.
    /// Includes the offset of an already trimmed input buffer exactly once.
    pub fn timeline_spans(&self) -> impl Iterator<Item = (u64, u64, u64)> + '_ {
        self.clips
            .iter()
            .zip(&self.source_origins)
            .map(|(clip, &first)| (clip.start, first + clip.source_in, clip.frames))
    }

    pub fn add_track(&mut self, track: MixTrack) -> Result<usize, String> {
        if !valid_db(track.gain_db) {
            return Err("track gain outside -96..=24 dB".into());
        }
        self.tracks.push(track);
        Ok(self.tracks.len() - 1)
    }

    pub fn set_track(&mut self, index: usize, track: MixTrack) -> Result<(), String> {
        if !valid_db(track.gain_db) {
            return Err("track gain outside -96..=24 dB".into());
        }
        *self.tracks.get_mut(index).ok_or("missing mixer track")? = track;
        Ok(())
    }

    pub fn set_master_gain_db(&mut self, db: f32) -> Result<(), String> {
        if !valid_db(db) {
            return Err("master gain outside -96..=24 dB".into());
        }
        self.master_gain_db = db;
        Ok(())
    }

    /// Validate and place a clip. Sources must be finite and long enough, and
    /// the fades must fit inside the clip without overlapping.
    pub fn add_clip(&mut self, clip: MixClip) -> Result<usize, String> {
        if clip.track >= self.tracks.len() {
            return Err("missing mixer track".into());
        }
        if !valid_db(clip.gain_db) {
            return Err("clip gain outside -96..=24 dB".into());
        }
        let end = clip
            .source_in
            .checked_add(clip.frames)
            .ok_or("clip range overflow")?;
        if clip.frames == 0
            || end > clip.source.len() as u64
            || clip.start.checked_add(clip.frames).is_none()
        {
            return Err("clip outside source media".into());
        }
        if clip
            .fade_in
            .frames
            .checked_add(clip.fade_out.frames)
            .is_none_or(|n| n > clip.frames)
        {
            return Err("fades longer than clip".into());
        }
        if clip.source[clip.source_in as usize..end as usize]
            .iter()
            .flatten()
            .any(|v| !v.is_finite())
        {
            return Err("non-finite source samples".into());
        }
        self.clips.push(clip);
        self.source_origins.push(0);
        Ok(self.clips.len() - 1)
    }

    /// One past the last output frame of any clip.
    #[must_use]
    pub fn duration_frames(&self) -> u64 {
        self.clips.iter().map(MixClip::end).max().unwrap_or(0)
    }

    /// Mix output frames `start .. start + out.len()` into `out` (overwritten).
    pub fn mix_into(&self, start: u64, out: &mut [StereoF32]) -> MixStats {
        out.fill([0.0; 2]);
        let master = db_to_gain(self.master_gain_db);
        let block_end = start.saturating_add(out.len() as u64);
        for clip in &self.clips {
            let track = self.tracks[clip.track];
            if track.mute || clip.end() <= start || clip.start >= block_end {
                continue;
            }
            let gain = db_to_gain(clip.gain_db) * db_to_gain(track.gain_db) * master;
            let from = clip.start.max(start);
            let to = clip.end().min(block_end);
            for t in from..to {
                let offset = t - clip.start;
                let g = gain * clip.envelope(offset);
                let src = clip.source[(clip.source_in + offset) as usize];
                let dst = &mut out[(t - start) as usize];
                dst[0] += src[0] * g;
                dst[1] += src[1] * g;
            }
        }
        let mut stats = MixStats {
            frames: out.len() as u64,
            ..MixStats::default()
        };
        for &v in out.iter().flatten() {
            if !v.is_finite() {
                stats.non_finite += 1;
                continue;
            }
            stats.peak = stats.peak.max(v.abs());
            if v.abs() > 1.0 {
                stats.clipped += 1;
            }
        }
        stats
    }

    /// Mix to 16-bit PCM. Overloaded samples saturate and are counted in `clipped`.
    pub fn mix_pcm16(&self, start: u64, frames: usize) -> (Vec<[i16; 2]>, MixStats) {
        let mut buf = vec![[0.0; 2]; frames];
        let stats = self.mix_into(start, &mut buf);
        let pcm = buf
            .iter()
            .map(|f| f.map(|v| (v.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16))
            .collect();
        (pcm, stats)
    }

    /// Build a mixer from the audio tracks of an edit. Each audio track becomes
    /// a mixer track in id order. Clip boundaries must land on whole samples.
    /// `sources` maps asset ids to buffers; `fades` and `gains_db` are per clip.
    pub fn from_timeline(
        edit: &NleTimeline,
        sample_rate: u32,
        sources: &BTreeMap<u32, Arc<[StereoF32]>>,
        fades: &BTreeMap<ClipId, (Fade, Fade)>,
        gains_db: &BTreeMap<ClipId, f32>,
    ) -> Result<Self, String> {
        Self::from_timeline_windows(
            edit,
            sample_rate,
            sources,
            &BTreeMap::new(),
            fades,
            gains_db,
        )
    }

    /// Build from sources whose leading samples may have been skipped during
    /// decode. Each origin is the absolute sample index at the buffer's start.
    /// An omitted origin means the entire source was loaded. The buffer must
    /// end at the declared source end and contain the complete clip window.
    pub fn from_timeline_windows(
        edit: &NleTimeline,
        sample_rate: u32,
        sources: &BTreeMap<u32, Arc<[StereoF32]>>,
        origins: &BTreeMap<u32, u64>,
        fades: &BTreeMap<ClipId, (Fade, Fade)>,
        gains_db: &BTreeMap<ClipId, f32>,
    ) -> Result<Self, String> {
        let mut mixer = Self::new(sample_rate)?;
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
        let mut track_index = BTreeMap::new();
        for &id in state.tracks.keys() {
            if state.track_kind(id) == Some(TrackKind::Audio) {
                track_index.insert(id, mixer.add_track(MixTrack::default())?);
            }
        }
        for clip in state.clips.values() {
            let Some(&track) = track_index.get(&clip.track_id) else {
                continue;
            };
            let source = sources.get(&clip.asset_id).ok_or("unbound audio asset")?;
            let origin = origins.get(&clip.asset_id).copied().unwrap_or(0);
            if to_samples(clip.source_total_ticks)?.checked_sub(origin) != Some(source.len() as u64)
            {
                return Err("audio source length mismatch".into());
            }
            let source_in = to_samples(clip.source_in_tick)?
                .checked_sub(origin)
                .ok_or("audio clip starts before the loaded source window")?;
            let (fade_in, fade_out) = fades
                .get(&clip.id)
                .copied()
                .unwrap_or((Fade::NONE, Fade::NONE));
            let index = mixer.add_clip(MixClip {
                track,
                start: to_samples(clip.start_tick)?,
                source_in,
                frames: to_samples(clip.duration_ticks)?,
                gain_db: gains_db.get(&clip.id).copied().unwrap_or(0.0),
                fade_in,
                fade_out,
                source: source.clone(),
            })?;
            mixer.source_origins[index] = origin;
        }
        Ok(mixer)
    }
}

/// Convert interleaved-pair 16-bit PCM to float in `[-1, 1)`.
#[must_use]
pub fn pcm16_to_f32(pcm: &[[i16; 2]]) -> Vec<StereoF32> {
    pcm.iter()
        .map(|f| f.map(|v| f32::from(v) / 32_768.0))
        .collect()
}
