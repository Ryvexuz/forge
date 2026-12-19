//! Multitrack DAW session, punch-in recording, DAG bus routing, limiter mixdown, and PCM16 WAV codec.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::automation::AutomationLane;
use crate::midi::MidiClip;
use crate::tempo_map::{TempoMap, render_midi_with_tempo_map};

pub const MASTER_BUS: usize = 0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BusSend {
    pub target_bus: usize,
    pub gain: f64,
    pub pre_fader: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DawTrack {
    pub id: usize,
    pub name: String,
    pub armed: bool,
    pub mute: bool,
    pub solo: bool,
    pub pan: f64,
    pub gain_lane: AutomationLane,
    pub audio_clip: Vec<[f64; 2]>,
    pub midi_clip: Option<MidiClip>,
    pub output_bus: usize,
    pub sends: Vec<BusSend>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuxBus {
    pub id: usize,
    pub name: String,
    pub gain: f64,
    pub mute: bool,
    pub output_bus: usize,
    pub delay_samples: usize,
    pub delay_feedback: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MixStats {
    pub frames: usize,
    pub peak: f64,
    pub rms: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    TrackLimitExceeded,
    BusLimitExceeded,
    MissingTrack(usize),
    MissingBus(usize),
    TrackNotArmed(usize),
    InvalidRange,
    RoutingCycle,
    CorruptWav(&'static str),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TrackLimitExceeded => write!(f, "track limit exceeded"),
            Self::BusLimitExceeded => write!(f, "bus limit exceeded"),
            Self::MissingTrack(id) => write!(f, "missing track {id}"),
            Self::MissingBus(id) => write!(f, "missing bus {id}"),
            Self::TrackNotArmed(id) => write!(f, "track {id} is not armed for recording"),
            Self::InvalidRange => write!(f, "invalid sample/punch range"),
            Self::RoutingCycle => write!(f, "bus routing cycle detected"),
            Self::CorruptWav(m) => write!(f, "corrupt WAV stream: {m}"),
        }
    }
}

impl std::error::Error for SessionError {}

pub struct DawSession {
    pub sample_rate: u32,
    pub max_tracks: usize,
    pub max_buses: usize,
    pub limiter_ceiling: f64,
    next_track_id: usize,
    next_bus_id: usize,
    pub tracks: BTreeMap<usize, DawTrack>,
    pub buses: BTreeMap<usize, AuxBus>,
}

impl DawSession {
    #[must_use]
    pub fn new(sample_rate: u32, max_tracks: usize, max_buses: usize, limiter_ceiling: f64) -> Self {
        let mut buses = BTreeMap::new();
        buses.insert(
            MASTER_BUS,
            AuxBus {
                id: MASTER_BUS,
                name: "Master".into(),
                gain: 1.0,
                mute: false,
                output_bus: MASTER_BUS,
                delay_samples: 0,
                delay_feedback: 0.0,
            },
        );
        Self {
            sample_rate,
            max_tracks,
            max_buses,
            limiter_ceiling,
            next_track_id: 1,
            next_bus_id: 1,
            tracks: BTreeMap::new(),
            buses,
        }
    }

    pub fn add_bus(&mut self, name: &str, gain: f64, delay_samples: usize, delay_feedback: f64) -> Result<usize, SessionError> {
        if self.buses.len() >= self.max_buses {
            return Err(SessionError::BusLimitExceeded);
        }
        let id = self.next_bus_id;
        self.next_bus_id += 1;
        self.buses.insert(
            id,
            AuxBus {
                id,
                name: name.to_string(),
                gain,
                mute: false,
                output_bus: MASTER_BUS,
                delay_samples,
                delay_feedback: delay_feedback.clamp(0.0, 0.85),
            },
        );
        Ok(id)
    }

    pub fn set_bus_output(&mut self, bus_id: usize, target_bus: usize) -> Result<(), SessionError> {
        if bus_id == MASTER_BUS {
            return Err(SessionError::RoutingCycle);
        }
        if !self.buses.contains_key(&bus_id) || !self.buses.contains_key(&target_bus) {
            return Err(SessionError::MissingBus(target_bus));
        }
        // Check reachability from `target_bus` back to `bus_id` before mutation
        let mut cur = target_bus;
        let mut seen = BTreeSet::new();
        while cur != MASTER_BUS {
            if cur == bus_id || !seen.insert(cur) {
                return Err(SessionError::RoutingCycle);
            }
            cur = self.buses.get(&cur).ok_or(SessionError::MissingBus(cur))?.output_bus;
        }
        self.buses.get_mut(&bus_id).unwrap().output_bus = target_bus;
        Ok(())
    }

    pub fn add_track(&mut self, name: &str) -> Result<usize, SessionError> {
        if self.tracks.len() >= self.max_tracks {
            return Err(SessionError::TrackLimitExceeded);
        }
        let id = self.next_track_id;
        self.next_track_id += 1;
        self.tracks.insert(
            id,
            DawTrack {
                id,
                name: name.to_string(),
                armed: false,
                mute: false,
                solo: false,
                pan: 0.0,
                gain_lane: AutomationLane::new(1.0),
                audio_clip: Vec::new(),
                midi_clip: None,
                output_bus: MASTER_BUS,
                sends: Vec::new(),
            },
        );
        Ok(id)
    }

    pub fn add_send(&mut self, track_id: usize, send: BusSend) -> Result<(), SessionError> {
        if !self.buses.contains_key(&send.target_bus) {
            return Err(SessionError::MissingBus(send.target_bus));
        }
        let t = self.tracks.get_mut(&track_id).ok_or(SessionError::MissingTrack(track_id))?;
        t.sends.push(send);
        Ok(())
    }

    /// Captures `incoming` samples strictly into `[punch_in..punch_out)` when armed; untouched outside.
    pub fn record_punch_in(
        &mut self,
        track_id: usize,
        punch_in: usize,
        punch_out: usize,
        incoming: &[[f64; 2]],
    ) -> Result<(), SessionError> {
        let t = self.tracks.get_mut(&track_id).ok_or(SessionError::MissingTrack(track_id))?;
        if !t.armed {
            return Err(SessionError::TrackNotArmed(track_id));
        }
        if punch_in >= punch_out || incoming.len() < punch_out - punch_in {
            return Err(SessionError::InvalidRange);
        }
        if t.audio_clip.len() < punch_out {
            t.audio_clip.resize(punch_out, [0.0, 0.0]);
        }
        let len = punch_out - punch_in;
        t.audio_clip[punch_in..punch_out].copy_from_slice(&incoming[..len]);
        Ok(())
    }

    pub fn mixdown_stereo(&self, total_frames: usize, bpm: f64) -> Result<(Vec<[f64; 2]>, MixStats), SessionError> {
        if !bpm.is_finite() || bpm <= 0.0 {
            return Err(SessionError::InvalidRange);
        }
        self.mixdown_stereo_with(total_frames, |m| {
            Ok(m.render_stereo(total_frames, self.sample_rate, bpm))
        })
    }

    /// Mixes down all tracks and buses using a [`TempoMap`] for MIDI clip rendering.
    ///
    /// Matches [`Self::mixdown_stereo`] bit-for-bit at constant tempo when `sample_rate`
    /// matches `self.sample_rate`.
    pub fn mixdown_stereo_with_tempo_map(
        &self,
        tempo_map: &TempoMap,
        total_frames: usize,
        sample_rate: u32,
    ) -> Result<(Vec<[f64; 2]>, MixStats), SessionError> {
        if sample_rate == 0 {
            return Err(SessionError::InvalidRange);
        }
        self.mixdown_stereo_with(total_frames, |m| {
            render_midi_with_tempo_map(m, tempo_map, total_frames, sample_rate)
                .map_err(|_| SessionError::InvalidRange)
        })
    }

    fn mixdown_stereo_with<F>(
        &self,
        total_frames: usize,
        render_midi: F,
    ) -> Result<(Vec<[f64; 2]>, MixStats), SessionError>
    where
        F: Fn(&MidiClip) -> Result<Vec<[f64; 2]>, SessionError>,
    {
        let master_bus = self.buses.get(&MASTER_BUS).ok_or(SessionError::MissingBus(MASTER_BUS))?;
        if total_frames == 0
            || !master_bus.gain.is_finite()
            || !self.limiter_ceiling.is_finite()
            || self.limiter_ceiling <= 0.0
        {
            return Err(SessionError::InvalidRange);
        }
        let any_solo = self.tracks.values().any(|t| t.solo);
        let mut bus_bufs: BTreeMap<usize, Vec<[f64; 2]>> = self
            .buses
            .keys()
            .map(|&id| (id, vec![[0.0_f64; 2]; total_frames]))
            .collect();

        for tr in self.tracks.values() {
            if tr.mute || (any_solo && !tr.solo) {
                continue;
            }
            if !bus_bufs.contains_key(&tr.output_bus) {
                return Err(SessionError::MissingBus(tr.output_bus));
            }
            let midi_buf = match tr.midi_clip.as_ref() {
                Some(m) => Some(render_midi(m)?),
                None => None,
            };
            let angle = (tr.pan.clamp(-1.0, 1.0) + 1.0) * std::f64::consts::FRAC_PI_4;
            let (pan_l, pan_r) = (angle.cos(), angle.sin());

            for i in 0..total_frames {
                let mut pre = [0.0_f64; 2];
                if let Some(s) = tr.audio_clip.get(i) {
                    pre[0] += s[0];
                    pre[1] += s[1];
                }
                if let Some(ref mb) = midi_buf {
                    pre[0] += mb[i][0];
                    pre[1] += mb[i][1];
                }
                let auto_g = tr.gain_lane.value_at(i as u64);
                let gain_sq = auto_g * std::f64::consts::SQRT_2;
                let post = [pre[0] * gain_sq * pan_l, pre[1] * gain_sq * pan_r];

                let main_dst = bus_bufs.get_mut(&tr.output_bus).unwrap();
                main_dst[i][0] += post[0];
                main_dst[i][1] += post[1];

                for s in &tr.sends {
                    let send_src = if s.pre_fader { pre } else { post };
                    let dst = bus_bufs.get_mut(&s.target_bus).ok_or(SessionError::MissingBus(s.target_bus))?;
                    dst[i][0] += send_src[0] * s.gain;
                    dst[i][1] += send_src[1] * s.gain;
                }
            }
        }

        // Topological bus propagation to MASTER_BUS
        let order = self.topo_aux_buses()?;
        for bid in order {
            let bus = &self.buses[&bid];
            if bus.mute {
                continue;
            }
            let mut processed = bus_bufs[&bid].clone();
            if bus.delay_samples > 0 && bus.delay_feedback > 0.0 {
                for i in bus.delay_samples..total_frames {
                    processed[i][0] += processed[i - bus.delay_samples][0] * bus.delay_feedback;
                    processed[i][1] += processed[i - bus.delay_samples][1] * bus.delay_feedback;
                }
            }
            let target = bus.output_bus;
            let dst = bus_bufs.get_mut(&target).unwrap();
            for (i, d) in dst.iter_mut().enumerate() {
                d[0] += processed[i][0] * bus.gain;
                d[1] += processed[i][1] * bus.gain;
            }
        }

        // Master bus gain + smooth limiter within ceiling
        let mut master = bus_bufs.remove(&MASTER_BUS).ok_or(SessionError::MissingBus(MASTER_BUS))?;
        let ceil = self.limiter_ceiling;
        let mut peak = 0.0_f64;
        let mut sq_sum = 0.0_f64;
        for sample in master.iter_mut() {
            for ch in sample.iter_mut() {
                *ch = if master_bus.mute { 0.0 } else { *ch * master_bus.gain };
                if !ch.is_finite() {
                    return Err(SessionError::InvalidRange);
                }
                let abs_v = ch.abs();
                if abs_v > ceil {
                    *ch = ch.signum() * ceil * (abs_v / ceil).tanh();
                }
                *ch = ch.clamp(-ceil, ceil);
                peak = peak.max(ch.abs());
                sq_sum += (*ch) * (*ch);
            }
        }
        let rms = (sq_sum / (2.0 * total_frames as f64)).sqrt();
        Ok((master, MixStats { frames: total_frames, peak, rms }))
    }

    fn topo_aux_buses(&self) -> Result<Vec<usize>, SessionError> {
        let aux_ids: Vec<usize> = self.buses.keys().copied().filter(|&id| id != MASTER_BUS).collect();
        // Depth from MASTER_BUS: deeper buses process before shallower buses
        let mut depth_list = Vec::with_capacity(aux_ids.len());
        for &id in &aux_ids {
            let mut d = 0_usize;
            let mut cur = id;
            let mut seen = BTreeSet::new();
            while cur != MASTER_BUS {
                if !seen.insert(cur) {
                    return Err(SessionError::RoutingCycle);
                }
                cur = self.buses.get(&cur).ok_or(SessionError::MissingBus(cur))?.output_bus;
                d += 1;
            }
            depth_list.push((d, id));
        }
        depth_list.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(depth_list.into_iter().map(|(_, id)| id).collect())
    }
}

pub fn encode_pcm16_wav(sample_rate: u32, samples: &[[f64; 2]]) -> Vec<u8> {
    let mut interleaved = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        for &ch in s {
            let q = (ch.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            interleaved.push(q);
        }
    }
    mediaio::encode_pcm16_stereo_wav_bytes(sample_rate, &interleaved)
}

pub fn decode_pcm16_wav(bytes: &[u8]) -> Result<(u32, Vec<[i16; 2]>), SessionError> {
    let decoded = mediaio::wav::decode_wav(bytes, &mediaio::limits::DecodeLimits::standard_4k())
        .map_err(|_| SessionError::CorruptWav("bad RIFF/WAVE header"))?;
    if decoded.channels != 2 || decoded.format != mediaio::audio::AudioSampleFormat::I16 {
        return Err(SessionError::CorruptWav("unsupported PCM16 stereo layout"));
    }
    let out = decoded
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
        .collect();
    Ok((decoded.sample_rate, out))
}
