//! Deterministic spatial and procedural audio synthesis for `game-runtime` (`std`-only).

use std::f32::consts::{FRAC_PI_2, TAU};

const MAX_RECENT_EVENTS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameAudioKind {
    CrystalPickup,
    PlayerJump,
    DroneAlert,
    DamageHit,
    Footstep,
    MissionComplete,
}

impl GameAudioKind {
    pub const fn base_freq_hz(self) -> f32 {
        match self {
            Self::CrystalPickup => 880.0,
            Self::PlayerJump => 320.0,
            Self::DroneAlert => 540.0,
            Self::DamageHit => 145.0,
            Self::Footstep => 195.0,
            Self::MissionComplete => 660.0,
        }
    }

    pub const fn duration_secs(self) -> f32 {
        match self {
            Self::CrystalPickup => 0.28,
            Self::PlayerJump => 0.18,
            Self::DroneAlert => 0.24,
            Self::DamageHit => 0.30,
            Self::Footstep => 0.09,
            Self::MissionComplete => 0.50,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialAudioEvent {
    pub tick: u64,
    pub kind: GameAudioKind,
    pub world_pos: [f32; 3],
    pub gain: f32,
    pub pan: f32,
    pub freq_hz: f32,
}

#[derive(Clone, Debug)]
pub struct GameAudioEngine {
    pub listener_pos: [f32; 3],
    pub listener_right: [f32; 3],
    pub master_gain: f32,
    pub current_tick: u64,
    events: Vec<SpatialAudioEvent>,
}

impl Default for GameAudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl GameAudioEngine {
    pub fn new() -> Self {
        Self {
            listener_pos: [0.0, 0.0, 0.0],
            listener_right: [1.0, 0.0, 0.0],
            master_gain: 0.75,
            current_tick: 0,
            events: Vec::new(),
        }
    }

    pub fn set_listener(&mut self, pos: [f32; 3], right: [f32; 3]) {
        self.listener_pos = pos;
        let l2 = right[0] * right[0] + right[1] * right[1] + right[2] * right[2];
        if l2 > 1e-12 {
            let inv = 1.0 / l2.sqrt();
            self.listener_right = [right[0] * inv, right[1] * inv, right[2] * inv];
        } else {
            self.listener_right = [1.0, 0.0, 0.0];
        }
    }

    /// Computes distance attenuation `1.0 / (1.0 + 0.08 * dist)` and stereo pan
    /// `dot(to_src, cam_right).clamp(-1.0, 1.0)`.
    pub fn compute_spatial_gain_pan(
        listener_pos: [f32; 3],
        listener_right: [f32; 3],
        src_pos: [f32; 3],
    ) -> (f32, f32) {
        let dx = src_pos[0] - listener_pos[0];
        let dy = src_pos[1] - listener_pos[1];
        let dz = src_pos[2] - listener_pos[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        let attenuation = 1.0 / (1.0 + 0.08 * dist);
        let pan = if dist > 1e-5 {
            let r_len = (listener_right[0] * listener_right[0]
                + listener_right[1] * listener_right[1]
                + listener_right[2] * listener_right[2])
            .sqrt();
            if r_len > 1e-6 {
                let inv_d = 1.0 / dist;
                let inv_r = 1.0 / r_len;
                let dot = (dx * inv_d) * (listener_right[0] * inv_r)
                    + (dy * inv_d) * (listener_right[1] * inv_r)
                    + (dz * inv_d) * (listener_right[2] * inv_r);
                dot.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        } else {
            0.0
        };
        (attenuation, pan)
    }

    pub fn emit(
        &mut self,
        tick: u64,
        kind: GameAudioKind,
        world_pos: [f32; 3],
        base_gain: f32,
    ) -> SpatialAudioEvent {
        let (atten, pan) =
            Self::compute_spatial_gain_pan(self.listener_pos, self.listener_right, world_pos);
        let gain = if base_gain.is_finite() {
            base_gain.clamp(0.0, 2.0) * atten
        } else {
            0.0
        };
        let ev = SpatialAudioEvent {
            tick,
            kind,
            world_pos,
            gain,
            pan,
            freq_hz: kind.base_freq_hz(),
        };
        self.push_event(ev);
        ev
    }

    pub fn push_event(&mut self, ev: SpatialAudioEvent) {
        self.current_tick = self.current_tick.max(ev.tick);
        if self.events.len() >= MAX_RECENT_EVENTS {
            let drop_n = self.events.len() + 1 - MAX_RECENT_EVENTS;
            self.events.drain(..drop_n);
        }
        self.events.push(ev);
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.current_tick = 0;
    }

    pub fn recent_events(&self) -> &[SpatialAudioEvent] {
        &self.events
    }

    pub fn advance_tick(&mut self, tick: u64) {
        self.current_tick = self.current_tick.max(tick);
    }

    /// Synthesizes an interleaved stereo PCM16 block (`frames * 2` samples: `[L0, R0, L1, R1, ...]`)
    /// weighted by each active event's spatial `gain` and stereo `pan`.
    pub fn mix_pcm16_block(&self, sample_rate: u32, frames: usize) -> Vec<i16> {
        let mut out = vec![0_i16; frames * 2];
        if sample_rate == 0 || frames == 0 || self.events.is_empty() {
            return out;
        }

        let inv_sr = 1.0 / sample_rate as f32;
        let master = self.master_gain.clamp(0.0, 2.0);
        let mut accum_l = vec![0.0_f32; frames];
        let mut accum_r = vec![0.0_f32; frames];

        for ev in &self.events {
            if !ev.gain.is_finite() || ev.gain <= 1e-5 || !ev.freq_hz.is_finite() || ev.freq_hz <= 0.0 {
                continue;
            }
            let age_ticks = self.current_tick.saturating_sub(ev.tick);
            let age_secs = age_ticks as f32 / 60.0;
            let dur = ev.kind.duration_secs();
            if age_secs >= dur {
                continue;
            }

            let pan = ev.pan.clamp(-1.0, 1.0);
            let angle = (pan + 1.0) * 0.5 * FRAC_PI_2;
            let w_l = angle.cos().max(0.0);
            let w_r = angle.sin().max(0.0);
            let amp = ev.gain.clamp(0.0, 2.0) * master;

            for i in 0..frames {
                let t_ev = age_secs + i as f32 * inv_sr;
                if t_ev >= dur {
                    break;
                }
                let progress = (t_ev / dur).clamp(0.0, 1.0);
                let attack = (t_ev / 0.003).clamp(0.15, 1.0);
                let decay = (1.0 - progress).powi(2);
                let env = attack * decay;

                let sample = match ev.kind {
                    GameAudioKind::CrystalPickup => {
                        let f = ev.freq_hz * (1.0 + 0.35 * progress);
                        let ph = TAU * f * t_ev;
                        0.72 * ph.sin() + 0.28 * (ph * 1.5).sin()
                    }
                    GameAudioKind::MissionComplete => {
                        let step = if progress < 0.33 {
                            1.0
                        } else if progress < 0.66 {
                            1.25
                        } else {
                            1.5
                        };
                        let ph = TAU * (ev.freq_hz * step) * t_ev;
                        0.68 * ph.sin() + 0.32 * (ph * 2.0).sin()
                    }
                    GameAudioKind::PlayerJump => {
                        let f = ev.freq_hz * (1.0 + 0.55 * progress);
                        (TAU * f * t_ev).sin()
                    }
                    GameAudioKind::DroneAlert => {
                        let mod_f = if ((t_ev * 22.0) as i32) % 2 == 0 {
                            ev.freq_hz
                        } else {
                            ev.freq_hz * 1.18
                        };
                        let ph = TAU * mod_f * t_ev;
                        (ph.sin() + 0.35 * (ph * 2.0).sin()) * 0.75
                    }
                    GameAudioKind::DamageHit => {
                        let f = ev.freq_hz * (1.0 - 0.45 * progress);
                        let ph = TAU * f * t_ev;
                        (ph.sin() + 0.4 * (ph * 0.5).sin()).tanh()
                    }
                    GameAudioKind::Footstep => {
                        let f = ev.freq_hz * (1.0 - 0.5 * progress);
                        (TAU * f * t_ev).sin() * 0.85
                    }
                };

                let val = sample * env * amp;
                accum_l[i] += val * w_l;
                accum_r[i] += val * w_r;
            }
        }

        for i in 0..frames {
            let l = accum_l[i].clamp(-1.0, 1.0);
            let r = accum_r[i].clamp(-1.0, 1.0);
            out[i * 2] = (l * 32767.0).round() as i16;
            out[i * 2 + 1] = (r * 32767.0).round() as i16;
        }
        out
    }
}
