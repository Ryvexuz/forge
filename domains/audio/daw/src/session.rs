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
    pub fn new(
        sample_rate: u32,
        max_tracks: usize,
        max_buses: usize,
        limiter_ceiling: f64,
    ) -> Self {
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

    pub fn add_bus(
        &mut self,
        name: &str,
        gain: f64,
        delay_samples: usize,
        delay_feedback: f64,
    ) -> Result<usize, SessionError> {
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
            cur = self
                .buses
                .get(&cur)
                .ok_or(SessionError::MissingBus(cur))?
                .output_bus;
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
        let t = self
            .tracks
            .get_mut(&track_id)
            .ok_or(SessionError::MissingTrack(track_id))?;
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
        let t = self
            .tracks
            .get_mut(&track_id)
            .ok_or(SessionError::MissingTrack(track_id))?;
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

    pub fn mixdown_stereo(
        &self,
        total_frames: usize,
        bpm: f64,
    ) -> Result<(Vec<[f64; 2]>, MixStats), SessionError> {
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
        let master_bus = self
            .buses
            .get(&MASTER_BUS)
            .ok_or(SessionError::MissingBus(MASTER_BUS))?;
        if total_frames == 0
            || !master_bus.gain.is_finite()
            || !self.limiter_ceiling.is_finite()
            || self.limiter_ceiling <= 0.0
        {
            return Err(SessionError::InvalidRange);
        }
        let any_solo = self.tracks.values().any(|t| t.solo);
        // Map bus IDs to dense Vec indices once so hot inner loops never touch a BTreeMap.
        let bus_ids: Vec<usize> = self.buses.keys().copied().collect();
        let bus_idx_of = |id: usize| -> Result<usize, SessionError> {
            bus_ids
                .binary_search(&id)
                .map_err(|_| SessionError::MissingBus(id))
        };
        let master_idx = bus_idx_of(MASTER_BUS)?;
        let mut bus_bufs: Vec<Vec<[f64; 2]>> = bus_ids
            .iter()
            .map(|_| vec![[0.0_f64; 2]; total_frames])
            .collect();

        const TILE: usize = 1024;
        let mut pre_tile = [[0.0_f64; 2]; TILE];
        let mut post_tile = [[0.0_f64; 2]; TILE];

        for tr in self.tracks.values() {
            if tr.mute || (any_solo && !tr.solo) {
                continue;
            }
            let main_bus_idx = bus_idx_of(tr.output_bus)?;
            let mut resolved_sends: Vec<(usize, f64, bool)> = Vec::with_capacity(tr.sends.len());
            for s in &tr.sends {
                resolved_sends.push((bus_idx_of(s.target_bus)?, s.gain, s.pre_fader));
            }
            let midi_buf = match tr.midi_clip.as_ref() {
                Some(m) => Some(render_midi(m)?),
                None => None,
            };
            let angle = (tr.pan.clamp(-1.0, 1.0) + 1.0) * std::f64::consts::FRAC_PI_4;
            let (pan_l, pan_r) = (angle.cos(), angle.sin());
            let audio_clip = tr.audio_clip.as_slice();
            let midi_slice = midi_buf.as_deref();
            let pts = tr.gain_lane.points();
            let default_gain = tr.gain_lane.default_value;
            let mut seg_idx = 0usize;

            let mut base = 0usize;
            while base < total_frames {
                let len = (total_frames - base).min(TILE);
                // 1. Assemble `pre_tile[..len]` from audio clip and/or MIDI clip
                let audio_avail = audio_clip.len().saturating_sub(base).min(len);
                if let Some(mb) = midi_slice {
                    let mb_chunk = &mb[base..base + len];
                    if audio_avail > 0 {
                        let ac = &audio_clip[base..base + audio_avail];
                        for k in 0..audio_avail {
                            pre_tile[k][0] = ac[k][0] + mb_chunk[k][0];
                            pre_tile[k][1] = ac[k][1] + mb_chunk[k][1];
                        }
                    }
                    if audio_avail < len {
                        pre_tile[audio_avail..len].copy_from_slice(&mb_chunk[audio_avail..len]);
                    }
                } else {
                    if audio_avail > 0 {
                        pre_tile[..audio_avail]
                            .copy_from_slice(&audio_clip[base..base + audio_avail]);
                    }
                    if audio_avail < len {
                        pre_tile[audio_avail..len].fill([0.0, 0.0]);
                    }
                }

                // 2. Apply gain automation lane (segment walk, no per-frame binary search) + pan
                let mut k = 0usize;
                while k < len {
                    let sample_i = (base + k) as u64;
                    if pts.is_empty() {
                        let gain_sq = default_gain * std::f64::consts::SQRT_2;
                        let gl = gain_sq * pan_l;
                        let gr = gain_sq * pan_r;
                        for j in k..len {
                            post_tile[j][0] = pre_tile[j][0] * gl;
                            post_tile[j][1] = pre_tile[j][1] * gr;
                        }
                        break;
                    } else if sample_i <= pts[0].sample {
                        let take = ((pts[0].sample - sample_i + 1) as usize).min(len - k);
                        let gain_sq = pts[0].value * std::f64::consts::SQRT_2;
                        let gl = gain_sq * pan_l;
                        let gr = gain_sq * pan_r;
                        for j in k..k + take {
                            post_tile[j][0] = pre_tile[j][0] * gl;
                            post_tile[j][1] = pre_tile[j][1] * gr;
                        }
                        k += take;
                    } else if sample_i >= pts[pts.len() - 1].sample {
                        let gain_sq = pts[pts.len() - 1].value * std::f64::consts::SQRT_2;
                        let gl = gain_sq * pan_l;
                        let gr = gain_sq * pan_r;
                        for j in k..len {
                            post_tile[j][0] = pre_tile[j][0] * gl;
                            post_tile[j][1] = pre_tile[j][1] * gr;
                        }
                        break;
                    } else {
                        while seg_idx + 1 < pts.len() && pts[seg_idx + 1].sample <= sample_i {
                            seg_idx += 1;
                        }
                        let p0 = pts[seg_idx];
                        let p1 = pts[seg_idx + 1];
                        let span = (p1.sample - p0.sample) as f64;
                        let dv = p1.value - p0.value;
                        let take = ((p1.sample - sample_i) as usize).min(len - k);
                        for off in 0..take {
                            let u = ((sample_i + off as u64) - p0.sample) as f64 / span;
                            let auto_g = p0.value + dv * u;
                            let gain_sq = auto_g * std::f64::consts::SQRT_2;
                            let j = k + off;
                            post_tile[j][0] = pre_tile[j][0] * gain_sq * pan_l;
                            post_tile[j][1] = pre_tile[j][1] * gain_sq * pan_r;
                        }
                        k += take;
                    }
                }

                // 3. Accumulate into main bus and send buses
                let main_dst = &mut bus_bufs[main_bus_idx][base..base + len];
                for j in 0..len {
                    main_dst[j][0] += post_tile[j][0];
                    main_dst[j][1] += post_tile[j][1];
                }
                for &(target_idx, send_gain, pre_fader) in &resolved_sends {
                    let src_tile = if pre_fader {
                        &pre_tile[..len]
                    } else {
                        &post_tile[..len]
                    };
                    let dst = &mut bus_bufs[target_idx][base..base + len];
                    for j in 0..len {
                        dst[j][0] += src_tile[j][0] * send_gain;
                        dst[j][1] += src_tile[j][1] * send_gain;
                    }
                }
                base += len;
            }
        }

        // Topological bus propagation to MASTER_BUS (in-place feedback, zero full-buffer clones)
        let order = self.topo_aux_buses()?;
        for bid in order {
            let bus = &self.buses[&bid];
            if bus.mute {
                continue;
            }
            let src_idx = bus_idx_of(bid)?;
            let target_idx = bus_idx_of(bus.output_bus)?;
            if bus.delay_samples > 0 && bus.delay_feedback > 0.0 {
                let delay = bus.delay_samples;
                let fb = bus.delay_feedback;
                let buf = &mut bus_bufs[src_idx];
                for i in delay..total_frames {
                    let prev = buf[i - delay];
                    buf[i][0] += prev[0] * fb;
                    buf[i][1] += prev[1] * fb;
                }
            }
            let bus_gain = bus.gain;
            let (src_buf, dst_buf) = if src_idx < target_idx {
                let (left, right) = bus_bufs.split_at_mut(target_idx);
                (left[src_idx].as_slice(), right[0].as_mut_slice())
            } else {
                let (left, right) = bus_bufs.split_at_mut(src_idx);
                (right[0].as_slice(), left[target_idx].as_mut_slice())
            };
            for (d, s) in dst_buf.iter_mut().zip(src_buf.iter()) {
                d[0] += s[0] * bus_gain;
                d[1] += s[1] * bus_gain;
            }
        }

        // Master bus gain + smooth limiter within ceiling
        let mut master = std::mem::take(&mut bus_bufs[master_idx]);
        let ceil = self.limiter_ceiling;
        let inv_ceil = 1.0 / ceil;
        let mut peak = 0.0_f64;
        let mut sq_sum = 0.0_f64;
        if master_bus.mute {
            master.fill([0.0, 0.0]);
        } else {
            let mg = master_bus.gain;
            for sample in master.iter_mut() {
                for ch in sample.iter_mut() {
                    let mut v = *ch * mg;
                    if !v.is_finite() {
                        return Err(SessionError::InvalidRange);
                    }
                    let abs_v = v.abs();
                    if abs_v > ceil {
                        v = (v.signum() * ceil * (abs_v * inv_ceil).tanh()).clamp(-ceil, ceil);
                    }
                    *ch = v;
                    peak = peak.max(v.abs());
                    sq_sum += v * v;
                }
            }
        }
        let rms = (sq_sum / (2.0 * total_frames as f64)).sqrt();
        Ok((
            master,
            MixStats {
                frames: total_frames,
                peak,
                rms,
            },
        ))
    }

    fn topo_aux_buses(&self) -> Result<Vec<usize>, SessionError> {
        let aux_ids: Vec<usize> = self
            .buses
            .keys()
            .copied()
            .filter(|&id| id != MASTER_BUS)
            .collect();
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
                cur = self
                    .buses
                    .get(&cur)
                    .ok_or(SessionError::MissingBus(cur))?
                    .output_bus;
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
