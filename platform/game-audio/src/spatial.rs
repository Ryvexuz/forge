//! 3D spatial audio math: listener, sources, distance attenuation models, sound cones,
//! classical Doppler pitch shift, constant-power Stereo / 5.1 / 7.1 panning, and hooks for
//! occlusion and reverb zones.
//!
//! # Coordinate system
//! Right-handed 3D space: `+X` = right, `+Y` = up, `-Z` = forward (or arbitrary orthonormal
//! `forward`/`up` basis where `right = normalize(forward × up)`).
//!
//! # Headphone 3D (HRTF)
//! Measured head-related transfer function (HRTF) binaural panning uses a compact minimum-phase +
//! separate-ITD dataset derived from the SADIE II Database (Subject D2 — KEMAR, 48 kHz, Apache
//! License 2.0 — see `data/hrtf/PROVENANCE.md`). Each [`Listener`] can switch between
//! [`ListenerOutputMode::Speakers`] (constant-power amplitude panning) and
//! [`ListenerOutputMode::Headphones`] (binaural HRTF with separate per-ear ITD delay lines).

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use crate::effects::ReverbParams;

/// Maximum number of output channels supported by the mixer (7.1 surround = 8 channels).
pub const MAX_OUTPUT_CHANNELS: usize = 8;

/// Maximum number of control points in a [`DistanceModel::CustomCurve`].
pub const MAX_CURVE_POINTS: usize = 16;

/// Output speaker configuration matching `audio_device::channel_map::ChannelLayout` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakerLayout {
    /// 2 channels: `FL, FR`.
    Stereo,
    /// 6 channels: `FL, FR, FC, LFE, BL, BR` (ITU-R BS.775).
    Surround51,
    /// 8 channels: `FL, FR, FC, LFE, BL, BR, SL, SR` (ITU-R BS.2051 / SMPTE).
    Surround71,
}

impl SpeakerLayout {
    /// Number of interleaved output channels for this layout.
    #[must_use]
    pub const fn channels(self) -> usize {
        match self {
            Self::Stereo => 2,
            Self::Surround51 => 6,
            Self::Surround71 => 8,
        }
    }
}

/// Per-listener spatial output mode switching between loudspeaker panning and binaural HRTF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListenerOutputMode {
    /// Constant-power loudspeaker amplitude panning across the active [`SpeakerLayout`].
    #[default]
    Speakers,
    /// Measured binaural headphone 3D spatialization (SADIE II D2 KEMAR minimum-phase HRIRs +
    /// separate per-ear fractional ITD delay lines) rendered to stereo channels `L`/`R`.
    Headphones,
}

/// 3D listener pose, velocity, and speaker/headphone output mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Listener {
    pub position: [f32; 3],
    pub velocity: [f32; 3],
    pub forward: [f32; 3],
    pub up: [f32; 3],
    pub output_mode: ListenerOutputMode,
}

impl Default for Listener {
    fn default() -> Self {
        Self {
            position: [0.0, 0.0, 0.0],
            velocity: [0.0, 0.0, 0.0],
            forward: [0.0, 0.0, -1.0],
            up: [0.0, 1.0, 0.0],
            output_mode: ListenerOutputMode::Speakers,
        }
    }
}

impl Listener {
    /// Returns a copy of this listener with `output_mode` set.
    #[must_use]
    pub const fn with_output_mode(mut self, output_mode: ListenerOutputMode) -> Self {
        self.output_mode = output_mode;
        self
    }

    /// Computes the orthonormal `(right, up, forward)` basis of the listener.
    #[must_use]
    pub fn basis(&self) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let fwd = normalize_or(self.forward, [0.0, 0.0, -1.0]);
        let up_hint = normalize_or(self.up, [0.0, 1.0, 0.0]);
        let right = normalize_or(cross(fwd, up_hint), [1.0, 0.0, 0.0]);
        let up = normalize_or(cross(right, fwd), [0.0, 1.0, 0.0]);
        (right, up, fwd)
    }
}

/// Distance attenuation model for 3D sound sources.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DistanceModel {
    /// Clamped inverse distance attenuation:
    /// `gain = ref_distance / (ref_distance + rolloff * (d - ref_distance))`
    /// where `d = distance.clamp(ref_distance, max_distance)`.
    Inverse {
        ref_distance: f32,
        max_distance: f32,
        rolloff: f32,
    },
    /// Linear rolloff from `1.0` at `ref_distance` to `0.0` at `max_distance`.
    Linear {
        ref_distance: f32,
        max_distance: f32,
    },
    /// Fixed-capacity piecewise-linear `(distance, gain)` curve (`Copy`, zero-allocation).
    CustomCurve {
        points: [(f32, f32); MAX_CURVE_POINTS],
        len: usize,
    },
}

impl Default for DistanceModel {
    fn default() -> Self {
        Self::Inverse {
            ref_distance: 1.0,
            max_distance: 100.0,
            rolloff: 1.0,
        }
    }
}

impl DistanceModel {
    /// Builds a [`DistanceModel::CustomCurve`] from sorted `(distance, gain)` control points.
    /// Extra points beyond [`MAX_CURVE_POINTS`] are ignored; distances are sorted ascending.
    #[must_use]
    pub fn custom_curve(pts: &[(f32, f32)]) -> Self {
        let mut buf = [(0.0_f32, 1.0_f32); MAX_CURVE_POINTS];
        let count = pts.len().min(MAX_CURVE_POINTS);
        buf[..count].copy_from_slice(&pts[..count]);
        buf[..count].sort_by(|a, b| a.0.total_cmp(&b.0));
        Self::CustomCurve {
            points: buf,
            len: count,
        }
    }

    /// Evaluates the distance gain in `[0.0, 1.0]` for `distance >= 0.0`.
    #[must_use]
    pub fn attenuation(&self, distance: f32) -> f32 {
        let dist = if distance.is_finite() {
            distance.max(0.0)
        } else {
            return 0.0;
        };
        match *self {
            Self::Inverse {
                ref_distance,
                max_distance,
                rolloff,
            } => {
                let ref_d = ref_distance.max(1e-4);
                let max_d = max_distance.max(ref_d);
                let r = rolloff.max(0.0);
                let d = dist.clamp(ref_d, max_d);
                let denom = ref_d + r * (d - ref_d);
                if denom > 0.0 {
                    (ref_d / denom).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            }
            Self::Linear {
                ref_distance,
                max_distance,
            } => {
                let ref_d = ref_distance.max(0.0);
                let max_d = max_distance.max(ref_d + 1e-4);
                let d = dist.clamp(ref_d, max_d);
                (1.0 - (d - ref_d) / (max_d - ref_d)).clamp(0.0, 1.0)
            }
            Self::CustomCurve { points, len } => {
                if len == 0 {
                    return 1.0;
                }
                let active = &points[..len.min(MAX_CURVE_POINTS)];
                if dist <= active[0].0 {
                    return active[0].1.clamp(0.0, 1.0);
                }
                for w in active.windows(2) {
                    let (d0, g0) = w[0];
                    let (d1, g1) = w[1];
                    if dist <= d1 {
                        let span = d1 - d0;
                        let t = if span > 1e-6 { (dist - d0) / span } else { 0.0 };
                        return (g0 + (g1 - g0) * t).clamp(0.0, 1.0);
                    }
                }
                active[active.len() - 1].1.clamp(0.0, 1.0)
            }
        }
    }
}

/// Directional sound cone centered on a source's `direction` vector.
///
/// Angles are **full** cone angles in radians (`0.0..=2π`), matching OpenAL and Unreal conventions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoundCone {
    /// Full angle inside which gain is `1.0`.
    pub inner_angle_rad: f32,
    /// Full angle outside which gain equals `outer_gain`.
    pub outer_angle_rad: f32,
    /// Gain outside the outer cone (`0.0..=1.0`).
    pub outer_gain: f32,
    /// Optional low-pass cutoff (Hz) applied at the outer cone (interpolated from 20 kHz).
    pub outer_lpf_hz: Option<f32>,
}

impl Default for SoundCone {
    fn default() -> Self {
        Self::omnidirectional()
    }
}

impl SoundCone {
    /// Omnidirectional cone (full gain in all directions).
    #[must_use]
    pub const fn omnidirectional() -> Self {
        Self {
            inner_angle_rad: 2.0 * PI,
            outer_angle_rad: 2.0 * PI,
            outer_gain: 1.0,
            outer_lpf_hz: None,
        }
    }

    /// Evaluates `(gain, optional_lpf_hz)` given the unit vector `src_dir` and unit vector
    /// `dir_to_listener` pointing from the source toward the listener.
    #[must_use]
    pub fn evaluate(&self, src_dir: [f32; 3], dir_to_listener: [f32; 3]) -> (f32, Option<f32>) {
        let inner = self.inner_angle_rad.clamp(0.0, 2.0 * PI);
        let outer = self.outer_angle_rad.clamp(inner, 2.0 * PI);
        if inner >= 2.0 * PI - 1e-5 {
            return (1.0, None);
        }
        let cos_half = dot(src_dir, dir_to_listener).clamp(-1.0, 1.0);
        let full_angle = 2.0 * cos_half.acos();

        let t = if full_angle <= inner {
            0.0
        } else if full_angle >= outer || (outer - inner) <= 1e-5 {
            1.0
        } else {
            (full_angle - inner) / (outer - inner)
        };
        let gain = (1.0 + (self.outer_gain.clamp(0.0, 1.0) - 1.0) * t).clamp(0.0, 1.0);
        let lpf = self.outer_lpf_hz.map(|outer_hz| {
            // Log-frequency interpolation from 20 kHz (open) to outer_hz.
            let open_hz = 20_000.0_f32;
            let clamped = outer_hz.clamp(80.0, open_hz);
            open_hz * (clamped / open_hz).powf(t)
        });
        (gain, lpf)
    }
}

/// Classical Doppler shift configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DopplerConfig {
    /// Speed of sound in meters per second (default `343.0` m/s in dry air at 20 °C).
    pub speed_of_sound: f32,
    /// Global Doppler exaggeration scale (`0.0` disables Doppler, `1.0` = physically accurate).
    pub factor: f32,
    /// Minimum pitch multiplier clamp (prevents stalling/reversal).
    pub min_ratio: f32,
    /// Maximum pitch multiplier clamp (prevents supersonic singularity).
    pub max_ratio: f32,
}

impl Default for DopplerConfig {
    fn default() -> Self {
        Self {
            speed_of_sound: 343.0,
            factor: 1.0,
            min_ratio: 0.25,
            max_ratio: 4.0,
        }
    }
}

/// Computes the classical Doppler frequency multiplier `f_obs / f_src`:
/// `ratio = (c - factor * v_listener_away) / (c - factor * v_source_toward)`.
#[must_use]
pub fn compute_doppler_ratio(
    listener_pos: [f32; 3],
    listener_vel: [f32; 3],
    source_pos: [f32; 3],
    source_vel: [f32; 3],
    config: &DopplerConfig,
    source_doppler_scale: f32,
) -> f32 {
    let eff_factor = (config.factor * source_doppler_scale).max(0.0);
    if eff_factor <= 1e-6 || config.speed_of_sound <= 1.0 {
        return 1.0;
    }
    let to_listener = sub(listener_pos, source_pos);
    let dist = len(to_listener);
    if dist <= 1e-5 {
        return 1.0;
    }
    let u = scale(to_listener, 1.0 / dist);
    // Positive `v_ls` means listener moves away from source; positive `v_ss` means source moves toward listener.
    let v_ls = dot(listener_vel, u);
    let v_ss = dot(source_vel, u);
    let c = config.speed_of_sound;
    let num = (c - eff_factor * v_ls).max(1.0);
    let den = (c - eff_factor * v_ss).max(1.0);
    (num / den).clamp(config.min_ratio.max(0.05), config.max_ratio.max(1.0))
}

/// 3D spatial properties attached to a playing voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Source3D {
    pub position: [f32; 3],
    pub velocity: [f32; 3],
    pub direction: [f32; 3],
    /// `0.0` = pure 2D (no 3D attenuation/panning), `1.0` = full 3D spatialization.
    pub spatial_blend: f32,
    pub distance_model: DistanceModel,
    pub cone: SoundCone,
    /// Per-source Doppler multiplier (`0.0` disables Doppler on this voice).
    pub doppler_scale: f32,
}

impl Default for Source3D {
    fn default() -> Self {
        Self {
            position: [0.0, 0.0, 0.0],
            velocity: [0.0, 0.0, 0.0],
            direction: [0.0, 0.0, -1.0],
            spatial_blend: 1.0,
            distance_model: DistanceModel::default(),
            cone: SoundCone::omnidirectional(),
            doppler_scale: 1.0,
        }
    }
}

/// Computed spatialization result applied to a voice in the mixer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialResult {
    /// Combined distance + cone attenuation (`0.0..=1.0`).
    pub attenuation: f32,
    /// Per-output-channel constant-power panning gains (indices `0..layout.channels()`).
    pub channel_gains: [f32; MAX_OUTPUT_CHANNELS],
    /// Doppler pitch ratio multiplier.
    pub doppler_ratio: f32,
    /// Optional cone low-pass cutoff frequency in Hz.
    pub cone_lpf_hz: Option<f32>,
    /// Unit direction from listener to source in listener-local `(right, up, forward)` space.
    pub listener_dir: [f32; 3],
}

/// Evaluates full 3D spatialization for `source` relative to `listener` on `layout`.
#[must_use]
pub fn evaluate_spatial(
    listener: &Listener,
    source: &Source3D,
    doppler: &DopplerConfig,
    layout: SpeakerLayout,
) -> SpatialResult {
    let basis = listener.basis();
    evaluate_spatial_with_basis(listener, basis, source, doppler, layout)
}

/// Evaluates full 3D spatialization reusing a precomputed listener orthonormal `(right, up, fwd)`
/// basis (avoids recomputing 3 `sqrt`s and 2 cross products per voice on listener updates).
#[inline]
pub(crate) fn evaluate_spatial_with_basis(
    listener: &Listener,
    basis: ([f32; 3], [f32; 3], [f32; 3]),
    source: &Source3D,
    doppler: &DopplerConfig,
    layout: SpeakerLayout,
) -> SpatialResult {
    let blend = source.spatial_blend.clamp(0.0, 1.0);
    if blend <= 1e-6 {
        let mut flat_gains = [0.0_f32; MAX_OUTPUT_CHANNELS];
        center_gains(layout, &mut flat_gains);
        return SpatialResult {
            attenuation: 1.0,
            channel_gains: flat_gains,
            doppler_ratio: 1.0,
            cone_lpf_hz: None,
            listener_dir: [0.0, 0.0, 1.0],
        };
    }

    let to_source = sub(source.position, listener.position);
    let dist_sq = dot(to_source, to_source);
    let dist = dist_sq.sqrt();
    let inv_dist = if dist > 1e-5 { 1.0 / dist } else { 0.0 };
    let dist_atten = source.distance_model.attenuation(dist);

    let (cone_atten, cone_lpf) = if dist > 1e-5 && source.cone.inner_angle_rad < 2.0 * PI - 1e-5 {
        let dir_to_listener = scale(to_source, -inv_dist);
        let src_dir = normalize_or(source.direction, [0.0, 0.0, -1.0]);
        source.cone.evaluate(src_dir, dir_to_listener)
    } else {
        (1.0, None)
    };

    let (right, up, fwd) = basis;
    let mut pan_3d = [0.0_f32; MAX_OUTPUT_CHANNELS];
    let listener_dir = if dist > 1e-5 {
        let dir = scale(to_source, inv_dist);
        let x_right = dot(dir, right);
        let y_up = dot(dir, up);
        let z_fwd = dot(dir, fwd);
        compute_pan_gains(layout, x_right, z_fwd, &mut pan_3d);
        [x_right, y_up, z_fwd]
    } else {
        center_gains(layout, &mut pan_3d);
        [0.0, 0.0, 1.0]
    };

    let blended = if blend >= 1.0 - 1e-6 {
        pan_3d
    } else {
        // Blend between 2D center gains and 3D pan gains while preserving constant power.
        let mut flat_gains = [0.0_f32; MAX_OUTPUT_CHANNELS];
        center_gains(layout, &mut flat_gains);
        let mut out = [0.0_f32; MAX_OUTPUT_CHANNELS];
        let ch = layout.channels();
        let mut power = 0.0_f32;
        for c in 0..ch {
            let g = flat_gains[c] * (1.0 - blend) + pan_3d[c] * blend;
            out[c] = g;
            power += g * g;
        }
        if power > 1e-8 {
            let inv = 1.0 / power.sqrt();
            for g in out.iter_mut().take(ch) {
                *g *= inv;
            }
        }
        out
    };

    let raw_atten = dist_atten * cone_atten;
    let attenuation = 1.0 + (raw_atten - 1.0) * blend;

    let eff_factor = (doppler.factor * source.doppler_scale).max(0.0);
    let raw_doppler = if eff_factor <= 1e-6 || doppler.speed_of_sound <= 1.0 || dist <= 1e-5 {
        1.0
    } else {
        let has_vel = listener.velocity[0] != 0.0
            || listener.velocity[1] != 0.0
            || listener.velocity[2] != 0.0
            || source.velocity[0] != 0.0
            || source.velocity[1] != 0.0
            || source.velocity[2] != 0.0;
        if !has_vel {
            1.0
        } else {
            // `u` points from source toward listener (`-to_source / dist`).
            let u = scale(to_source, -inv_dist);
            let v_ls = dot(listener.velocity, u);
            let v_ss = dot(source.velocity, u);
            let c = doppler.speed_of_sound;
            let num = (c - eff_factor * v_ls).max(1.0);
            let den = (c - eff_factor * v_ss).max(1.0);
            (num / den).clamp(doppler.min_ratio.max(0.05), doppler.max_ratio.max(1.0))
        }
    };
    let doppler_ratio = 1.0 + (raw_doppler - 1.0) * blend;

    SpatialResult {
        attenuation,
        channel_gains: blended,
        doppler_ratio,
        cone_lpf_hz: cone_lpf,
        listener_dir,
    }
}

/// Fills equal-power center panning gains for `layout`.
pub fn center_gains(layout: SpeakerLayout, out: &mut [f32; MAX_OUTPUT_CHANNELS]) {
    *out = [0.0; MAX_OUTPUT_CHANNELS];
    match layout {
        SpeakerLayout::Stereo => {
            let c = FRAC_PI_4.cos();
            out[0] = c;
            out[1] = c;
        }
        SpeakerLayout::Surround51 | SpeakerLayout::Surround71 => {
            // Center speaker (FC = index 2) carries full unit power at azimuth 0°.
            out[2] = 1.0;
        }
    }
}

/// Computes constant-power panning gains (`sum(g^2) == 1.0`) for a unit horizontal direction
/// `(x_right, z_fwd)` where `+x_right` is right and `+z_fwd` is straight ahead.
pub fn compute_pan_gains(
    layout: SpeakerLayout,
    x_right: f32,
    z_fwd: f32,
    out: &mut [f32; MAX_OUTPUT_CHANNELS],
) {
    *out = [0.0; MAX_OUTPUT_CHANNELS];
    match layout {
        SpeakerLayout::Stereo => {
            let pan = x_right.clamp(-1.0, 1.0);
            let angle = (pan + 1.0) * FRAC_PI_4;
            let (s, c) = angle.sin_cos();
            out[0] = c.max(0.0);
            out[1] = s.max(0.0);
        }
        SpeakerLayout::Surround51 => {
            // Standard ITU-R BS.775 speaker azimuths in degrees (0° = front, +90° = right):
            // BL=-110°(4), FL=-30°(0), FC=0°(2), FR=+30°(1), BR=+110°(5); LFE(3) excluded.
            const RING_51: [(f32, usize); 5] = [
                (-110.0 * PI / 180.0, 4),
                (-30.0 * PI / 180.0, 0),
                (0.0, 2),
                (30.0 * PI / 180.0, 1),
                (110.0 * PI / 180.0, 5),
            ];
            let az = x_right.atan2(z_fwd);
            vbap_ring(&RING_51, az, out);
        }
        SpeakerLayout::Surround71 => {
            // Standard ITU-R BS.2051 / SMPTE 7.1 azimuths in degrees:
            // BL=-135°(4), SL=-90°(6), FL=-30°(0), FC=0°(2), FR=+30°(1), SR=+90°(7), BR=+135°(5).
            const RING_71: [(f32, usize); 7] = [
                (-135.0 * PI / 180.0, 4),
                (-90.0 * PI / 180.0, 6),
                (-30.0 * PI / 180.0, 0),
                (0.0, 2),
                (30.0 * PI / 180.0, 1),
                (90.0 * PI / 180.0, 7),
                (135.0 * PI / 180.0, 5),
            ];
            let az = x_right.atan2(z_fwd);
            vbap_ring(&RING_71, az, out);
        }
    }
}

/// Pairwise constant-power VBAP around a sorted horizontal speaker ring (`angles` ascending in
/// `(-PI, PI]`). Guarantees `g_a^2 + g_b^2 == 1.0` everywhere.
fn vbap_ring(ring: &[(f32, usize)], az: f32, out: &mut [f32; MAX_OUTPUT_CHANNELS]) {
    let n = ring.len();
    for i in 0..n - 1 {
        let (a0, ch0) = ring[i];
        let (a1, ch1) = ring[i + 1];
        if az >= a0 && az <= a1 {
            let t = ((az - a0) / (a1 - a0)).clamp(0.0, 1.0);
            let angle = t * FRAC_PI_2;
            out[ch0] = angle.cos();
            out[ch1] = angle.sin();
            return;
        }
    }
    // Wrap-around rear arc between last speaker (e.g. +110°/+135°) and first speaker (-110°/-135°).
    let (a_last, ch_last) = ring[n - 1];
    let (a_first, ch_first) = ring[0];
    let span = (a_first + 2.0 * PI) - a_last;
    let rel = if az >= a_last {
        az - a_last
    } else {
        (az + 2.0 * PI) - a_last
    };
    let t = (rel / span).clamp(0.0, 1.0);
    let angle = t * FRAC_PI_2;
    out[ch_last] = angle.cos();
    out[ch_first] = angle.sin();
}

/// Result returned by a game-supplied [`OcclusionQuery`] hook for one `(listener, source)` ray.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcclusionResult {
    /// Occlusion factor in `[0.0, 1.0]` (`0.0` = clear line of sight, `1.0` = fully blocked).
    pub factor: f32,
    /// Linear gain multiplier applied to the voice (`0.0..=1.0`).
    pub gain_scale: f32,
    /// Optional low-pass filter cutoff frequency in Hz (e.g. `800.0` Hz behind a wall).
    pub lpf_hz: Option<f32>,
}

impl Default for OcclusionResult {
    fn default() -> Self {
        Self::unobstructed()
    }
}

impl OcclusionResult {
    /// Unobstructed line of sight (unity gain, no occlusion low-pass).
    #[must_use]
    pub const fn unobstructed() -> Self {
        Self {
            factor: 0.0,
            gain_scale: 1.0,
            lpf_hz: None,
        }
    }

    /// Builds a standard occlusion result from a normalized `factor in [0.0, 1.0]`,
    /// attenuating up to `max_atten_db` (e.g. `-12.0` dB) and sweeping LPF down to `min_lpf_hz`.
    #[must_use]
    pub fn from_factor(factor: f32, max_atten_db: f32, min_lpf_hz: f32) -> Self {
        let f = factor.clamp(0.0, 1.0);
        if f <= 1e-5 {
            return Self::unobstructed();
        }
        let gain_scale = 10.0_f32.powf((max_atten_db.min(0.0) * f) / 20.0);
        let open_hz = 20_000.0_f32;
        let clamped_min = min_lpf_hz.clamp(120.0, open_hz);
        let lpf_hz = open_hz * (clamped_min / open_hz).powf(f);
        Self {
            factor: f,
            gain_scale,
            lpf_hz: Some(lpf_hz),
        }
    }
}

/// Hook trait allowing gameplay/physics raycasters to supply per-source acoustic occlusion.
pub trait OcclusionQuery: Send + Sync {
    fn query(&self, listener_pos: [f32; 3], source_pos: [f32; 3]) -> OcclusionResult;
}

/// Geometric volume defining an environmental reverb zone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoneBounds {
    Sphere { center: [f32; 3], radius: f32 },
    Aabb { min: [f32; 3], max: [f32; 3] },
}

impl ZoneBounds {
    /// Signed distance outside the volume (`<= 0.0` when inside).
    #[must_use]
    pub fn distance_outside(&self, pos: [f32; 3]) -> f32 {
        match *self {
            Self::Sphere { center, radius } => (len(sub(pos, center)) - radius.max(0.0)).max(0.0),
            Self::Aabb { min, max } => {
                let dx = (min[0] - pos[0]).max(0.0).max(pos[0] - max[0]);
                let dy = (min[1] - pos[1]).max(0.0).max(pos[1] - max[1]);
                let dz = (min[2] - pos[2]).max(0.0).max(pos[2] - max[2]);
                (dx * dx + dy * dy + dz * dz).sqrt()
            }
        }
    }
}

/// Environmental reverb zone with smooth fade-in distance and priority.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverbZone {
    pub id: u32,
    pub bounds: ZoneBounds,
    /// Higher-priority zones override lower-priority overlapping zones.
    pub priority: i32,
    /// Distance outside `bounds` over which the zone fades smoothly from `1.0` to `0.0`.
    pub fade_distance: f32,
    /// Wet reverb send level contributed by this zone (`0.0..=1.0`).
    pub wet_send: f32,
    /// Acoustic reverb preset applied when inside this zone.
    pub params: ReverbParams,
}

impl ReverbZone {
    /// Evaluates membership weight in `[0.0, 1.0]` at `pos`.
    #[must_use]
    pub fn weight_at(&self, pos: [f32; 3]) -> f32 {
        let d = self.bounds.distance_outside(pos);
        if d <= 0.0 {
            1.0
        } else if self.fade_distance > 1e-5 && d < self.fade_distance {
            (1.0 - d / self.fade_distance).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Manages environmental [`ReverbZone`] volumes and computes blended reverb parameters at any point.
#[derive(Debug, Clone, Default)]
pub struct ReverbZoneManager {
    zones: Vec<ReverbZone>,
    default_params: ReverbParams,
}

impl ReverbZoneManager {
    #[must_use]
    pub fn new(default_params: ReverbParams) -> Self {
        Self {
            zones: Vec::new(),
            default_params,
        }
    }

    pub fn add_zone(&mut self, zone: ReverbZone) {
        self.zones.retain(|z| z.id != zone.id);
        self.zones.push(zone);
        // Sort highest priority first, tie-break by id for determinism.
        self.zones
            .sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
    }

    pub fn remove_zone(&mut self, id: u32) -> bool {
        let before = self.zones.len();
        self.zones.retain(|z| z.id != id);
        self.zones.len() != before
    }

    #[must_use]
    pub fn zones(&self) -> &[ReverbZone] {
        &self.zones
    }

    /// Evaluates the blended `(ReverbParams, wet_send)` at `pos`.
    /// Higher-priority zones dominate according to their fade weight; remaining weight falls
    /// through to lower-priority zones and finally to `default_params` with `0.0` zone send.
    #[must_use]
    pub fn evaluate(&self, pos: [f32; 3]) -> (ReverbParams, f32) {
        let mut remaining = 1.0_f32;
        let mut decay = 0.0_f32;
        let mut damping = 0.0_f32;
        let mut pre_delay_ms = 0.0_f32;
        let mut wet_level = 0.0_f32;
        let mut room_size = 0.0_f32;
        let mut zone_send = 0.0_f32;

        for zone in &self.zones {
            if remaining <= 1e-5 {
                break;
            }
            let w = zone.weight_at(pos);
            if w <= 1e-5 {
                continue;
            }
            let contrib = (w * remaining).min(remaining);
            decay += zone.params.decay_secs * contrib;
            damping += zone.params.damping * contrib;
            pre_delay_ms += zone.params.pre_delay_ms * contrib;
            wet_level += zone.params.wet_level * contrib;
            room_size += zone.params.room_size * contrib;
            zone_send += zone.wet_send.clamp(0.0, 1.0) * contrib;
            remaining -= contrib;
        }

        if remaining > 0.0 {
            decay += self.default_params.decay_secs * remaining;
            damping += self.default_params.damping * remaining;
            pre_delay_ms += self.default_params.pre_delay_ms * remaining;
            wet_level += self.default_params.wet_level * remaining;
            room_size += self.default_params.room_size * remaining;
        }

        (
            ReverbParams {
                decay_secs: decay,
                damping,
                pre_delay_ms,
                wet_level,
                room_size,
            },
            zone_send.clamp(0.0, 1.0),
        )
    }
}

#[inline]
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
fn scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn len(a: [f32; 3]) -> f32 {
    dot(a, a).sqrt()
}

#[inline]
fn normalize_or(a: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let l = len(a);
    if l.is_finite() && l > 1e-6 {
        scale(a, 1.0 / l)
    } else {
        fallback
    }
}
