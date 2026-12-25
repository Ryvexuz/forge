//! Acyclic named submix graph with bounded pre-allocated buses, auxiliary sends, and per-bus
//! zero-allocation effect chains.
//!
//! By default [`SubmixGraphDesc::default_five_bus`] builds the standard five-bus layout
//! (`Master`, `Music`, `Effects`, `Voice`, `Interface`), and callers can extend it with arbitrary
//! named submixes, parent routes, aux sends, and ordered per-bus effect chains up to
//! [`MAX_SUBMIXES`]. All buffers and effect states are pre-allocated up front; cycles and invalid
//! topologies are rejected before the mixer starts.

use std::collections::VecDeque;

use audio_device::biquad::FilterKind;

use crate::effects::{BusStrip, SmoothBiquad, Smoother, db_to_linear};
use crate::error::AudioError;
use crate::spatial::MAX_OUTPUT_CHANNELS;

/// Hard upper bound on submix buses in one mixer graph (allocated up front).
pub const MAX_SUBMIXES: usize = 32;
/// Maximum number of auxiliary sends per submix bus.
pub const MAX_SENDS_PER_BUS: usize = 4;
/// Maximum number of insert effects in one submix bus's effect chain.
pub const MAX_EFFECTS_PER_BUS: usize = 4;
/// Maximum stereo delay time supported by [`BusEffectSpec::StereoDelay`] in milliseconds.
const MAX_BUS_DELAY_MS: f32 = 500.0;
const DENORMAL_FLUSH: f32 = 1e-25;

/// Handle identifying a bus/submix node inside a [`SubmixGraphDesc`] and [`crate::Mixer`].
///
/// The five built-in constants (`BusId::Master`, `BusId::Music`, `BusId::Effects`,
/// `BusId::Voice`, `BusId::Interface`) match the default five-bus layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BusId(pub u16);

impl BusId {
    pub const MASTER: Self = Self(0);
    pub const MUSIC: Self = Self(1);
    pub const EFFECTS: Self = Self(2);
    pub const VOICE: Self = Self(3);
    pub const INTERFACE: Self = Self(4);

    // Backwards-compatible aliases matching the original five-bus enum variants.
    #[allow(non_upper_case_globals)]
    pub const Master: Self = Self::MASTER;
    #[allow(non_upper_case_globals)]
    pub const Music: Self = Self::MUSIC;
    #[allow(non_upper_case_globals)]
    pub const Effects: Self = Self::EFFECTS;
    #[allow(non_upper_case_globals)]
    pub const Voice: Self = Self::VOICE;
    #[allow(non_upper_case_globals)]
    pub const Interface: Self = Self::INTERFACE;

    /// Default five-bus count.
    pub const DEFAULT_COUNT: usize = 5;
    /// Default five buses in index order.
    pub const DEFAULT_ALL: [Self; Self::DEFAULT_COUNT] = [
        Self::MASTER,
        Self::MUSIC,
        Self::EFFECTS,
        Self::VOICE,
        Self::INTERFACE,
    ];

    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Auxiliary post-fader send from one submix bus into another downstream submix bus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubmixSend {
    pub target: BusId,
    /// Linear send level (`0.0..=2.0`).
    pub gain: f32,
}

/// Insert effect descriptor for one slot in a submix bus's effect chain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BusEffectSpec {
    /// Bypassed (no-op) slot.
    Bypass,
    /// 2-pole RBJ low-pass filter.
    LowPass { cutoff_hz: f32, q: f32 },
    /// 2-pole RBJ high-pass filter.
    HighPass { cutoff_hz: f32, q: f32 },
    /// Constant 0 dB peak RBJ band-pass filter.
    BandPass { center_hz: f32, q: f32 },
    /// Parametric peaking EQ band.
    PeakingEq { freq_hz: f32, q: f32, gain_db: f32 },
    /// Feed-forward multichannel-linked dynamics compressor.
    Compressor {
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
        makeup_db: f32,
    },
    /// Feedback delay effect (up to 500 ms; delay buffer pre-allocated when present in graph).
    StereoDelay {
        delay_ms: f32,
        feedback: f32,
        mix: f32,
    },
    /// Smoothed dB trim stage.
    Gain { gain_db: f32 },
}

/// Configuration for one named submix bus in a [`SubmixGraphDesc`].
#[derive(Debug, Clone, PartialEq)]
pub struct SubmixSpec {
    pub id: BusId,
    pub name: String,
    /// Primary downstream bus (`None` only for `BusId::Master`).
    pub parent: Option<BusId>,
    /// Auxiliary post-fader sends to downstream buses (up to [`MAX_SENDS_PER_BUS`]).
    pub sends: Vec<SubmixSend>,
    /// Ordered per-bus insert effect chain (up to [`MAX_EFFECTS_PER_BUS`]).
    pub effects: Vec<BusEffectSpec>,
    /// Initial linear volume (`1.0` = unity).
    pub volume: f32,
    /// Initial global FDN reverb send (`0.0..=1.0`).
    pub reverb_send: f32,
}

/// Acyclic named submix graph descriptor validated before mixer construction.
#[derive(Debug, Clone, PartialEq)]
pub struct SubmixGraphDesc {
    nodes: Vec<SubmixSpec>,
}

impl Default for SubmixGraphDesc {
    fn default() -> Self {
        Self::default_five_bus()
    }
}

impl SubmixGraphDesc {
    /// Builds the standard five-bus layout (`Master`, `Music`, `Effects`, `Voice`, `Interface`),
    /// where `Music`, `Effects`, `Voice`, and `Interface` all feed `Master`.
    #[must_use]
    pub fn default_five_bus() -> Self {
        Self {
            nodes: vec![
                SubmixSpec {
                    id: BusId::MASTER,
                    name: "master".into(),
                    parent: None,
                    sends: Vec::new(),
                    effects: Vec::new(),
                    volume: 1.0,
                    reverb_send: 0.0,
                },
                SubmixSpec {
                    id: BusId::MUSIC,
                    name: "music".into(),
                    parent: Some(BusId::MASTER),
                    sends: Vec::new(),
                    effects: Vec::new(),
                    volume: 1.0,
                    reverb_send: 0.0,
                },
                SubmixSpec {
                    id: BusId::EFFECTS,
                    name: "effects".into(),
                    parent: Some(BusId::MASTER),
                    sends: Vec::new(),
                    effects: Vec::new(),
                    volume: 1.0,
                    reverb_send: 0.0,
                },
                SubmixSpec {
                    id: BusId::VOICE,
                    name: "voice".into(),
                    parent: Some(BusId::MASTER),
                    sends: Vec::new(),
                    effects: Vec::new(),
                    volume: 1.0,
                    reverb_send: 0.0,
                },
                SubmixSpec {
                    id: BusId::INTERFACE,
                    name: "interface".into(),
                    parent: Some(BusId::MASTER),
                    sends: Vec::new(),
                    effects: Vec::new(),
                    volume: 1.0,
                    reverb_send: 0.0,
                },
            ],
        }
    }

    /// Adds a new named submix bus routing into `parent` and returns its [`BusId`].
    pub fn add_bus(&mut self, name: impl Into<String>, parent: BusId) -> Result<BusId, AudioError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(AudioError::InvalidConfig(
                "submix bus name must not be empty".into(),
            ));
        }
        if self.nodes.len() >= MAX_SUBMIXES {
            return Err(AudioError::LimitsExceeded(format!(
                "submix graph cannot exceed {MAX_SUBMIXES} buses"
            )));
        }
        if self
            .nodes
            .iter()
            .any(|n| n.name.eq_ignore_ascii_case(&name))
        {
            return Err(AudioError::InvalidConfig(format!(
                "duplicate submix bus name `{name}`"
            )));
        }
        let id = BusId(self.nodes.len() as u16);
        self.nodes.push(SubmixSpec {
            id,
            name,
            parent: Some(parent),
            sends: Vec::new(),
            effects: Vec::new(),
            volume: 1.0,
            reverb_send: 0.0,
        });
        Ok(id)
    }

    /// Changes `bus`'s primary parent route (validated for cycles during [`Self::validate`]).
    pub fn set_parent(&mut self, bus: BusId, parent: BusId) -> Result<(), AudioError> {
        if bus == BusId::MASTER {
            return Err(AudioError::InvalidConfig(
                "master bus cannot have a parent".into(),
            ));
        }
        let node = self.node_mut(bus)?;
        node.parent = Some(parent);
        Ok(())
    }

    /// Adds an auxiliary send from `from` to `to` at linear `gain`.
    pub fn add_send(&mut self, from: BusId, to: BusId, gain: f32) -> Result<(), AudioError> {
        let node = self.node_mut(from)?;
        if node.sends.len() >= MAX_SENDS_PER_BUS {
            return Err(AudioError::LimitsExceeded(format!(
                "bus `{}` exceeds maximum of {MAX_SENDS_PER_BUS} sends",
                node.name
            )));
        }
        node.sends.push(SubmixSend {
            target: to,
            gain: if gain.is_finite() {
                gain.clamp(0.0, 2.0)
            } else {
                0.0
            },
        });
        Ok(())
    }

    /// Appends an insert effect to `bus`'s effect chain (up to [`MAX_EFFECTS_PER_BUS`]).
    pub fn add_effect(&mut self, bus: BusId, effect: BusEffectSpec) -> Result<usize, AudioError> {
        let node = self.node_mut(bus)?;
        if node.effects.len() >= MAX_EFFECTS_PER_BUS {
            return Err(AudioError::LimitsExceeded(format!(
                "bus `{}` exceeds maximum of {MAX_EFFECTS_PER_BUS} effects",
                node.name
            )));
        }
        let slot = node.effects.len();
        node.effects.push(effect);
        Ok(slot)
    }

    /// Looks up a bus handle by case-insensitive name.
    #[must_use]
    pub fn find_by_name(&self, name: &str) -> Option<BusId> {
        self.nodes
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(name))
            .map(|n| n.id)
    }

    #[must_use]
    pub fn nodes(&self) -> &[SubmixSpec] {
        &self.nodes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn node_mut(&mut self, id: BusId) -> Result<&mut SubmixSpec, AudioError> {
        self.nodes
            .get_mut(id.index())
            .ok_or_else(|| AudioError::InvalidConfig(format!("unknown bus id {}", id.0)))
    }

    /// Validates the submix graph (bounds, targets, Master sink, and strict acyclicity) and
    /// returns the deterministic topological evaluation order (upstream leaves first, `Master` last).
    ///
    /// If `ducking_pair` is `Some((sidechain, target))` and both exist, also enforces that
    /// `sidechain` evaluates before `target` (rejecting a feedback cycle if `target` feeds
    /// `sidechain`).
    pub fn validate(&self, ducking_pair: Option<(BusId, BusId)>) -> Result<Vec<usize>, AudioError> {
        let n = self.nodes.len();
        if n == 0 || n > MAX_SUBMIXES {
            return Err(AudioError::InvalidConfig(format!(
                "submix graph must have 1..={MAX_SUBMIXES} buses, got {n}"
            )));
        }
        if self.nodes[0].id != BusId::MASTER || self.nodes[0].parent.is_some() {
            return Err(AudioError::InvalidConfig(
                "bus 0 must be Master with no parent".into(),
            ));
        }

        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut indegree = vec![0usize; n];

        for (i, node) in self.nodes.iter().enumerate() {
            if node.id.index() != i {
                return Err(AudioError::InvalidConfig(format!(
                    "bus `{}` id {} does not match index {i}",
                    node.name, node.id.0
                )));
            }
            if node.effects.len() > MAX_EFFECTS_PER_BUS {
                return Err(AudioError::LimitsExceeded(format!(
                    "bus `{}` has {} effects (max {MAX_EFFECTS_PER_BUS})",
                    node.name,
                    node.effects.len()
                )));
            }
            if node.sends.len() > MAX_SENDS_PER_BUS {
                return Err(AudioError::LimitsExceeded(format!(
                    "bus `{}` has {} sends (max {MAX_SENDS_PER_BUS})",
                    node.name,
                    node.sends.len()
                )));
            }
            if i != 0 && node.parent.is_none() {
                return Err(AudioError::InvalidConfig(format!(
                    "non-master bus `{}` must have a parent bus",
                    node.name
                )));
            }
            if let Some(parent) = node.parent {
                let p = parent.index();
                if p >= n || p == i {
                    return Err(AudioError::InvalidConfig(format!(
                        "bus `{}` has invalid parent bus {}",
                        node.name, parent.0
                    )));
                }
                adj[i].push(p);
                indegree[p] += 1;
            }
            for send in &node.sends {
                let t = send.target.index();
                if t >= n || t == i {
                    return Err(AudioError::InvalidConfig(format!(
                        "bus `{}` has invalid send target {}",
                        node.name, send.target.0
                    )));
                }
                adj[i].push(t);
                indegree[t] += 1;
            }
        }

        // Ensure side-chain source bus evaluates before ducked target bus.
        if let Some((sc, tgt)) = ducking_pair {
            let si = sc.index();
            let ti = tgt.index();
            if si < n && ti < n && si != ti {
                adj[si].push(ti);
                indegree[ti] += 1;
            }
        }

        // Kahn's algorithm with deterministic index ordering.
        let mut queue = VecDeque::new();
        for (i, &deg) in indegree.iter().enumerate() {
            if deg == 0 {
                queue.push_back(i);
            }
        }
        let mut order = Vec::with_capacity(n);
        while let Some(u) = queue.pop_front() {
            order.push(u);
            for &v in &adj[u] {
                indegree[v] -= 1;
                if indegree[v] == 0 {
                    queue.push_back(v);
                }
            }
        }

        if order.len() != n {
            return Err(AudioError::InvalidConfig(
                "submix graph contains a cycle".into(),
            ));
        }
        Ok(order)
    }
}

/// Pre-allocated per-slot DSP state for one insert effect on a submix bus (zero RT allocations).
pub(crate) struct BusEffectSlot {
    spec: BusEffectSpec,
    sample_rate: f64,
    smooth_frames: u32,
    biquads: [SmoothBiquad; MAX_OUTPUT_CHANNELS],
    comp_env: f32,
    comp_gain: f32,
    gain_smoother: Smoother,
    delay_buf: Option<Box<[f32]>>,
    delay_max_frames: usize,
    delay_write: usize,
    delay_channels: usize,
}

impl BusEffectSlot {
    pub fn new(spec: BusEffectSpec, sample_rate: u32, channels: usize, smooth_frames: u32) -> Self {
        let sr = f64::from(sample_rate.max(1));
        let ch = channels.clamp(1, MAX_OUTPUT_CHANNELS);
        let delay_max_frames = ((f64::from(MAX_BUS_DELAY_MS) * 1e-3 * sr).ceil() as usize).max(16);
        let delay_buf = if matches!(spec, BusEffectSpec::StereoDelay { .. }) {
            Some(vec![0.0_f32; (delay_max_frames + 1) * ch].into_boxed_slice())
        } else {
            None
        };
        let mut slot = Self {
            spec: BusEffectSpec::Bypass,
            sample_rate: sr,
            smooth_frames,
            biquads: [SmoothBiquad::passthrough(); MAX_OUTPUT_CHANNELS],
            comp_env: 0.0,
            comp_gain: 1.0,
            gain_smoother: Smoother::new(1.0),
            delay_buf,
            delay_max_frames,
            delay_write: 0,
            delay_channels: ch,
        };
        slot.set_spec(spec, true);
        slot
    }

    /// Updates effect parameters live without allocating.
    /// Note: switching into `StereoDelay` on a slot that did not pre-allocate a delay buffer acts
    /// as bypass to strictly preserve the zero-allocation audio-thread contract.
    pub fn set_spec(&mut self, spec: BusEffectSpec, snap: bool) {
        let same_kind = std::mem::discriminant(&self.spec) == std::mem::discriminant(&spec);
        self.spec = spec;
        match spec {
            BusEffectSpec::Bypass => {}
            BusEffectSpec::LowPass { cutoff_hz, q } => {
                if !same_kind {
                    for b in &mut self.biquads {
                        b.reset();
                    }
                }
                for b in &mut self.biquads {
                    b.set_filter(
                        FilterKind::LowPass,
                        self.sample_rate,
                        f64::from(cutoff_hz),
                        f64::from(q),
                    );
                }
            }
            BusEffectSpec::HighPass { cutoff_hz, q } => {
                if !same_kind {
                    for b in &mut self.biquads {
                        b.reset();
                    }
                }
                for b in &mut self.biquads {
                    b.set_filter(
                        FilterKind::HighPass,
                        self.sample_rate,
                        f64::from(cutoff_hz),
                        f64::from(q),
                    );
                }
            }
            BusEffectSpec::BandPass { center_hz, q } => {
                if !same_kind {
                    for b in &mut self.biquads {
                        b.reset();
                    }
                }
                for b in &mut self.biquads {
                    b.set_filter(
                        FilterKind::BandPass,
                        self.sample_rate,
                        f64::from(center_hz),
                        f64::from(q),
                    );
                }
            }
            BusEffectSpec::PeakingEq {
                freq_hz,
                q,
                gain_db,
            } => {
                if !same_kind {
                    for b in &mut self.biquads {
                        b.reset();
                    }
                }
                let g = f64::from(gain_db).clamp(-48.0, 48.0);
                for b in &mut self.biquads {
                    b.set_filter(
                        FilterKind::Peaking { gain_db: g },
                        self.sample_rate,
                        f64::from(freq_hz),
                        f64::from(q),
                    );
                }
            }
            BusEffectSpec::Compressor { .. } => {
                if !same_kind {
                    self.comp_env = 0.0;
                    self.comp_gain = 1.0;
                }
            }
            BusEffectSpec::StereoDelay { .. } => {
                if !same_kind && let Some(buf) = &mut self.delay_buf {
                    buf.fill(0.0);
                    self.delay_write = 0;
                }
            }
            BusEffectSpec::Gain { gain_db } => {
                let lin = db_to_linear(gain_db.clamp(-96.0, 24.0));
                if snap {
                    self.gain_smoother.reset(lin);
                } else {
                    self.gain_smoother.set_target(lin, self.smooth_frames);
                }
            }
        }
    }

    pub fn process_in_place(&mut self, buf: &mut [f32], channels: usize, frames: usize) {
        match self.spec {
            BusEffectSpec::Bypass => {}
            BusEffectSpec::LowPass { .. }
            | BusEffectSpec::HighPass { .. }
            | BusEffectSpec::BandPass { .. }
            | BusEffectSpec::PeakingEq { .. } => {
                for frame in 0..frames {
                    let base = frame * channels;
                    for c in 0..channels {
                        buf[base + c] = self.biquads[c].process(buf[base + c]);
                    }
                }
            }
            BusEffectSpec::Gain { .. } => {
                for frame in 0..frames {
                    let g = self.gain_smoother.next_value();
                    let base = frame * channels;
                    for s in &mut buf[base..base + channels] {
                        *s *= g;
                    }
                }
            }
            BusEffectSpec::Compressor {
                threshold_db,
                ratio,
                attack_ms,
                release_ms,
                makeup_db,
            } => {
                let sr = self.sample_rate as f32;
                let thresh_db = threshold_db.clamp(-96.0, 0.0);
                let ratio = ratio.max(1.0);
                let att = one_pole(attack_ms.max(0.2), sr);
                let rel = one_pole(release_ms.max(1.0), sr);
                let makeup = db_to_linear(makeup_db.clamp(-24.0, 24.0));
                let slope = 1.0 - 1.0 / ratio;

                for frame in 0..frames {
                    let base = frame * channels;
                    let mut peak = 0.0_f32;
                    for &s in &buf[base..base + channels] {
                        peak = peak.max(s.abs());
                    }
                    let c_env = if peak > self.comp_env { att } else { rel };
                    self.comp_env = peak + c_env * (self.comp_env - peak);
                    if self.comp_env < DENORMAL_FLUSH {
                        self.comp_env = 0.0;
                    }
                    let desired = if self.comp_env > 1e-8 {
                        let env_db = 20.0 * self.comp_env.log10();
                        if env_db > thresh_db {
                            let over = env_db - thresh_db;
                            db_to_linear(-over * slope)
                        } else {
                            1.0
                        }
                    } else {
                        1.0
                    };
                    let c_g = if desired < self.comp_gain { att } else { rel };
                    self.comp_gain = desired + c_g * (self.comp_gain - desired);
                    let total_gain = self.comp_gain * makeup;
                    for s in &mut buf[base..base + channels] {
                        *s *= total_gain;
                    }
                }
            }
            BusEffectSpec::StereoDelay {
                delay_ms,
                feedback,
                mix,
            } => {
                let Some(delay_buf) = self.delay_buf.as_deref_mut() else {
                    return;
                };
                let ch = channels.min(self.delay_channels);
                let ring_len = self.delay_max_frames + 1;
                let delay_frames =
                    ((delay_ms.clamp(1.0, MAX_BUS_DELAY_MS) * 1e-3 * self.sample_rate as f32)
                        .round() as usize)
                        .clamp(1, self.delay_max_frames);
                let fb = feedback.clamp(0.0, 0.95);
                let wet_mix = mix.clamp(0.0, 1.0);
                let dry_mix = 1.0 - wet_mix;

                for frame in 0..frames {
                    let base = frame * channels;
                    let r_pos = (self.delay_write + ring_len - delay_frames) % ring_len;
                    let r_off = r_pos * self.delay_channels;
                    let w_off = self.delay_write * self.delay_channels;
                    for c in 0..ch {
                        let dry = buf[base + c];
                        let delayed = delay_buf[r_off + c];
                        let next_fb = dry + delayed * fb;
                        delay_buf[w_off + c] = if next_fb.abs() < DENORMAL_FLUSH {
                            0.0
                        } else {
                            next_fb
                        };
                        buf[base + c] = dry * dry_mix + delayed * wet_mix;
                    }
                    self.delay_write = (self.delay_write + 1) % ring_len;
                }
            }
        }
    }
}

/// Pre-allocated audio-thread runtime node for one submix bus.
pub(crate) struct SubmixNode {
    pub strip: BusStrip,
    pub parent: Option<usize>,
    pub sends: [(usize, Smoother); MAX_SENDS_PER_BUS],
    pub send_count: usize,
    pub effects: [BusEffectSlot; MAX_EFFECTS_PER_BUS],
    pub buffer: Box<[f32]>,
}

/// Validated, pre-allocated submix graph executed by the real-time mixer.
pub(crate) struct SubmixRuntime {
    pub nodes: Box<[SubmixNode]>,
    pub topo_order: Box<[usize]>,
}

impl SubmixRuntime {
    pub fn build(
        desc: &SubmixGraphDesc,
        sample_rate: u32,
        channels: usize,
        max_block_frames: usize,
        smooth_frames: u32,
        ducking_pair: Option<(BusId, BusId)>,
    ) -> Result<Self, AudioError> {
        let topo = desc.validate(ducking_pair)?;
        let mut nodes = Vec::with_capacity(desc.nodes.len());
        for spec in &desc.nodes {
            let mut strip = BusStrip::new(sample_rate);
            strip.set_volume(spec.volume, Some(0));
            strip.set_reverb_send(spec.reverb_send, Some(0));

            let mut sends = [(0usize, Smoother::new(0.0)); MAX_SENDS_PER_BUS];
            let send_count = spec.sends.len().min(MAX_SENDS_PER_BUS);
            for (i, s) in spec.sends.iter().take(send_count).enumerate() {
                sends[i] = (s.target.index(), Smoother::new(s.gain.clamp(0.0, 2.0)));
            }

            let effects = std::array::from_fn(|slot_idx| {
                let eff = spec
                    .effects
                    .get(slot_idx)
                    .copied()
                    .unwrap_or(BusEffectSpec::Bypass);
                BusEffectSlot::new(eff, sample_rate, channels, smooth_frames)
            });

            nodes.push(SubmixNode {
                strip,
                parent: spec.parent.map(BusId::index),
                sends,
                send_count,
                effects,
                buffer: vec![0.0_f32; max_block_frames * channels].into_boxed_slice(),
            });
        }
        Ok(Self {
            nodes: nodes.into_boxed_slice(),
            topo_order: topo.into_boxed_slice(),
        })
    }

    pub fn set_send_gain(&mut self, from: BusId, to: BusId, gain: f32, smooth_frames: u32) {
        let Some(node) = self.nodes.get_mut(from.index()) else {
            return;
        };
        let target = to.index();
        let g = if gain.is_finite() {
            gain.clamp(0.0, 2.0)
        } else {
            0.0
        };
        for (st, sm) in &mut node.sends[..node.send_count] {
            if *st == target {
                sm.set_target(g, smooth_frames);
                return;
            }
        }
    }
}

#[inline]
fn one_pole(ms: f32, sr: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms * 1e-3 * sr)).exp()
    }
}
