//! Multi-keyframe scalar animation tracks (Hold / Linear / cubic Bezier ease / Hermite), per-layer
//! transform & opacity tracks with in/out visibility windows, and linear/radial layer repeaters.
//!
//! Interpolation follows the `timeline::curve::Curve` convention: the *left* keyframe of a segment
//! selects how that segment is interpolated. [`KeyframeTrack::to_timeline_curve`] exports a track
//! into an equivalent `timeline` curve sampled in integer ticks.

use timeline::curve::Curve;
use timeline::time::Time;
use timeline::track::{Interp, Keyframe};

use crate::curve::CubicBezierEase;
use crate::scene::{SceneError, Transform2D};

/// Largest magnitude (seconds × ticks/s) exported to integer ticks without losing `f64` precision.
const MAX_EXACT_TICK: f64 = 9_007_199_254_740_992.0; // 2^53

/// Maximum number of copies produced by [`expand_repeater_transforms`].
pub const MAX_REPEATER_COPIES: usize = 256;

/// How the segment that *starts* at a keyframe is interpolated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyframeInterp {
    /// Holds this keyframe's value until the next keyframe (step).
    Hold,
    /// Linear interpolation to the next keyframe.
    Linear,
    /// CSS-style `cubic-bezier` ease between this keyframe's value and the next one.
    Bezier(CubicBezierEase),
    /// Cubic Hermite spline. `out_tangent` is the slope (value units per second) leaving this
    /// keyframe; `in_tangent` is the slope arriving at the next keyframe.
    Hermite { in_tangent: f64, out_tangent: f64 },
}

/// A scalar keyframe at `time` seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScalarKeyframe {
    pub time: f64,
    pub value: f64,
    pub interp: KeyframeInterp,
}

/// A validated, immutable scalar keyframe track (times strictly increasing, all values finite).
#[derive(Debug, Clone, PartialEq)]
pub struct KeyframeTrack {
    keys: Vec<ScalarKeyframe>,
}

fn validate_interp(interp: KeyframeInterp) -> Result<(), SceneError> {
    match interp {
        KeyframeInterp::Hold | KeyframeInterp::Linear => Ok(()),
        KeyframeInterp::Bezier(e) => {
            if ![e.x1, e.y1, e.x2, e.y2].iter().all(|v| v.is_finite())
                || !(0.0..=1.0).contains(&e.x1)
                || !(0.0..=1.0).contains(&e.x2)
            {
                Err(SceneError::InvalidParameter(
                    "bezier keyframe ease must be finite with x1, x2 in [0, 1]",
                ))
            } else {
                Ok(())
            }
        }
        KeyframeInterp::Hermite {
            in_tangent,
            out_tangent,
        } => {
            if in_tangent.is_finite() && out_tangent.is_finite() {
                Ok(())
            } else {
                Err(SceneError::InvalidParameter(
                    "hermite keyframe tangents must be finite",
                ))
            }
        }
    }
}

impl KeyframeTrack {
    /// Validates and wraps `keys`.
    ///
    /// Rejects an empty track, non-finite times/values/tangents/ease control points and times that
    /// are not strictly increasing.
    pub fn new(keys: Vec<ScalarKeyframe>) -> Result<Self, SceneError> {
        if keys.is_empty() {
            return Err(SceneError::InvalidParameter(
                "keyframe track must not be empty",
            ));
        }
        for k in &keys {
            if !k.time.is_finite() || !k.value.is_finite() {
                return Err(SceneError::InvalidParameter(
                    "keyframe time and value must be finite",
                ));
            }
            validate_interp(k.interp)?;
        }
        if keys.windows(2).any(|w| w[0].time >= w[1].time) {
            return Err(SceneError::InvalidParameter(
                "keyframe times must be strictly increasing",
            ));
        }
        Ok(Self { keys })
    }

    /// Convenience constructor for a constant (single keyframe) track.
    pub fn constant(value: f64) -> Result<Self, SceneError> {
        Self::new(vec![ScalarKeyframe {
            time: 0.0,
            value,
            interp: KeyframeInterp::Hold,
        }])
    }

    #[must_use]
    pub fn keyframes(&self) -> &[ScalarKeyframe] {
        &self.keys
    }

    /// Start and end time of the keyed range in seconds.
    #[must_use]
    pub fn time_range(&self) -> (f64, f64) {
        (self.keys[0].time, self.keys[self.keys.len() - 1].time)
    }

    /// Samples the track at `t` seconds in `O(log n)`, clamping to the first/last value outside the
    /// keyed range.
    pub fn evaluate(&self, t: f64) -> Result<f64, SceneError> {
        if !t.is_finite() {
            return Err(SceneError::InvalidParameter(
                "keyframe sample time must be finite",
            ));
        }
        let first = &self.keys[0];
        let last = &self.keys[self.keys.len() - 1];
        if t <= first.time {
            return Ok(first.value);
        }
        if t >= last.time {
            return Ok(last.value);
        }
        let index = self.keys.partition_point(|k| k.time <= t);
        let (a, b) = (&self.keys[index - 1], &self.keys[index]);
        let duration = b.time - a.time;
        let u = ((t - a.time) / duration).clamp(0.0, 1.0);
        let value = match a.interp {
            KeyframeInterp::Hold => a.value,
            KeyframeInterp::Linear => (1.0 - u) * a.value + u * b.value,
            KeyframeInterp::Bezier(ease) => {
                let p = ease.eval(u).map_err(|_| {
                    SceneError::InvalidParameter("bezier keyframe ease evaluation failed")
                })?;
                a.value + p * (b.value - a.value)
            }
            KeyframeInterp::Hermite {
                in_tangent,
                out_tangent,
            } => {
                let m0 = out_tangent * duration;
                let m1 = in_tangent * duration;
                let s = u * u * (3.0 - 2.0 * u);
                let w = 1.0 - u;
                (1.0 - s) * a.value + s * b.value + (w * w * u) * m0 - (w * u * u) * m1
            }
        };
        if value.is_finite() {
            Ok(value)
        } else {
            Err(SceneError::InvalidParameter(
                "keyframe evaluation overflowed",
            ))
        }
    }

    /// Exports this track as a `timeline::curve::Curve` whose positions are integer ticks
    /// (`time * ticks_per_sec`, rounded).
    ///
    /// Handle conventions match `Curve::new`: every key carries `[incoming, outgoing]` handles;
    /// Bezier outgoing `x` lies in `[0, dur]`, incoming `x` in `[-dur, 0]` with CSS-normalized `y`;
    /// Hermite handles use a non-zero `x` so that `(y / x) * dur` equals the slope times the
    /// segment duration in seconds.
    pub fn to_timeline_curve(&self, ticks_per_sec: i64) -> Result<Curve, SceneError> {
        if ticks_per_sec <= 0 {
            return Err(SceneError::InvalidParameter(
                "ticks_per_sec must be positive",
            ));
        }
        let tps = ticks_per_sec as f64;
        let mut ticks = Vec::with_capacity(self.keys.len());
        for k in &self.keys {
            let scaled = (k.time * tps).round();
            if !scaled.is_finite() || scaled.abs() >= MAX_EXACT_TICK {
                return Err(SceneError::InvalidParameter(
                    "keyframe time out of tick range",
                ));
            }
            ticks.push(scaled as i64);
        }
        if ticks.windows(2).any(|w| w[0] >= w[1]) {
            return Err(SceneError::InvalidParameter(
                "keyframe times collapse at this tick resolution",
            ));
        }

        let mut out = Vec::with_capacity(self.keys.len());
        for (i, k) in self.keys.iter().enumerate() {
            let incoming = if i == 0 {
                (0.0, 0.0)
            } else {
                let prev = &self.keys[i - 1];
                let dur = (ticks[i] - ticks[i - 1]) as f64;
                match prev.interp {
                    KeyframeInterp::Hold | KeyframeInterp::Linear => (0.0, 0.0),
                    KeyframeInterp::Bezier(e) => ((e.x2 - 1.0) * dur, e.y2),
                    KeyframeInterp::Hermite { in_tangent, .. } => (1.0, in_tangent / tps),
                }
            };
            let next_dur = ticks.get(i + 1).map(|n| (n - ticks[i]) as f64);
            let (interp, outgoing) = match (k.interp, next_dur) {
                (KeyframeInterp::Hold, _) => (Interp::Step, (0.0, 0.0)),
                (KeyframeInterp::Linear, _) => (Interp::Linear, (0.0, 0.0)),
                (KeyframeInterp::Bezier(e), Some(dur)) => (Interp::Bezier, (e.x1 * dur, e.y1)),
                (KeyframeInterp::Bezier(_), None) => (Interp::Bezier, (0.0, 0.0)),
                (KeyframeInterp::Hermite { out_tangent, .. }, _) => {
                    (Interp::Hermite, (1.0, out_tangent / tps))
                }
            };
            out.push(Keyframe {
                time: Time(ticks[i]),
                value: k.value,
                interp,
                handles: Some([incoming, outgoing]),
            });
        }
        Curve::new(out).map_err(|_| {
            SceneError::InvalidParameter("keyframe track is not representable as a timeline curve")
        })
    }
}

/// Per-layer animation: optional keyframed transform channels, an opacity channel, an in/out
/// visibility window and an optional repeater.
///
/// A present channel *replaces* the corresponding static value of the layer's base transform;
/// layer expressions (`tx_expr`, `ty_expr`) are still added on top by
/// [`crate::MotionComp::eval_world_transforms_with_tracks`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransformTrack {
    pub tx: Option<KeyframeTrack>,
    pub ty: Option<KeyframeTrack>,
    pub sx: Option<KeyframeTrack>,
    pub sy: Option<KeyframeTrack>,
    pub rot_rad: Option<KeyframeTrack>,
    /// Layer opacity multiplier in `[0, 1]` applied on top of the content's own opacity.
    pub opacity: Option<KeyframeTrack>,
    /// Optional linear/radial cloner applied to this layer's content at render time.
    pub repeater: Option<RepeaterConfig>,
    in_time: Option<f64>,
    out_time: Option<f64>,
}

impl TransformTrack {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_tx(mut self, track: KeyframeTrack) -> Self {
        self.tx = Some(track);
        self
    }

    #[must_use]
    pub fn with_ty(mut self, track: KeyframeTrack) -> Self {
        self.ty = Some(track);
        self
    }

    #[must_use]
    pub fn with_sx(mut self, track: KeyframeTrack) -> Self {
        self.sx = Some(track);
        self
    }

    #[must_use]
    pub fn with_sy(mut self, track: KeyframeTrack) -> Self {
        self.sy = Some(track);
        self
    }

    #[must_use]
    pub fn with_rot_rad(mut self, track: KeyframeTrack) -> Self {
        self.rot_rad = Some(track);
        self
    }

    #[must_use]
    pub fn with_opacity(mut self, track: KeyframeTrack) -> Self {
        self.opacity = Some(track);
        self
    }

    #[must_use]
    pub fn with_repeater(mut self, cfg: RepeaterConfig) -> Self {
        self.repeater = Some(cfg);
        self
    }

    /// Restricts layer visibility to `[in_time, out_time)` seconds (either bound optional).
    pub fn with_visibility_window(
        mut self,
        in_time: Option<f64>,
        out_time: Option<f64>,
    ) -> Result<Self, SceneError> {
        if in_time.is_some_and(|v| !v.is_finite()) || out_time.is_some_and(|v| !v.is_finite()) {
            return Err(SceneError::InvalidParameter(
                "visibility window bounds must be finite",
            ));
        }
        if let (Some(i), Some(o)) = (in_time, out_time)
            && i > o
        {
            return Err(SceneError::InvalidParameter(
                "visibility in_time must not exceed out_time",
            ));
        }
        self.in_time = in_time;
        self.out_time = out_time;
        Ok(self)
    }

    /// The `(in_time, out_time)` visibility window.
    #[must_use]
    pub const fn visibility_window(&self) -> (Option<f64>, Option<f64>) {
        (self.in_time, self.out_time)
    }

    /// Evaluates the animated local transform at `t`, falling back to `base` for absent channels.
    pub fn eval_transform(&self, base: Transform2D, t: f64) -> Result<Transform2D, SceneError> {
        let ch = |track: &Option<KeyframeTrack>, v: f64| -> Result<f64, SceneError> {
            match track {
                Some(k) => k.evaluate(t),
                None => Ok(v),
            }
        };
        Ok(Transform2D {
            tx: ch(&self.tx, base.tx)?,
            ty: ch(&self.ty, base.ty)?,
            sx: ch(&self.sx, base.sx)?,
            sy: ch(&self.sy, base.sy)?,
            rot_rad: ch(&self.rot_rad, base.rot_rad)?,
        })
    }

    /// Evaluates the opacity channel at `t` (or `base_opacity` when absent), clamped to `[0, 1]`.
    pub fn eval_opacity(&self, base_opacity: f64, t: f64) -> Result<f64, SceneError> {
        let v = match &self.opacity {
            Some(k) => k.evaluate(t)?,
            None => base_opacity,
        };
        if !v.is_finite() {
            return Err(SceneError::InvalidParameter("opacity must be finite"));
        }
        Ok(v.clamp(0.0, 1.0))
    }

    /// Whether the layer is visible at `t` (`in_time <= t < out_time`). Non-finite `t` is hidden.
    #[must_use]
    pub fn is_visible(&self, t: f64) -> bool {
        t.is_finite() && self.in_time.is_none_or(|i| t >= i) && self.out_time.is_none_or(|o| t < o)
    }
}

/// Linear / radial cloner configuration.
///
/// Copy `k` (0-based) gets the local transform `radial_k ∘ offset^k`, where `offset^k` is `offset`
/// composed with itself `k` times and `radial_k` (only when `radial_radius > 0`) places the copy at
/// angle `2πk / copies` on a circle of `radial_radius`, rotated tangentially. Opacity ramps
/// linearly from `start_opacity` (copy 0) to `end_opacity` (last copy).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RepeaterConfig {
    pub copies: usize,
    pub offset: Transform2D,
    pub start_opacity: f64,
    pub end_opacity: f64,
    pub radial_radius: f64,
}

impl Default for RepeaterConfig {
    fn default() -> Self {
        Self {
            copies: 1,
            offset: Transform2D::default(),
            start_opacity: 1.0,
            end_opacity: 1.0,
            radial_radius: 0.0,
        }
    }
}

fn transform_is_finite(t: Transform2D) -> bool {
    [t.tx, t.ty, t.sx, t.sy, t.rot_rad]
        .iter()
        .all(|v| v.is_finite())
}

/// Expands a repeater into `(world_transform, opacity)` pairs, one per copy, relative to `base`.
pub fn expand_repeater_transforms(
    base: Transform2D,
    cfg: &RepeaterConfig,
) -> Result<Vec<(Transform2D, f64)>, SceneError> {
    if !(1..=MAX_REPEATER_COPIES).contains(&cfg.copies) {
        return Err(SceneError::InvalidParameter(
            "repeater copies must be in 1..=256",
        ));
    }
    if !transform_is_finite(base) || !transform_is_finite(cfg.offset) {
        return Err(SceneError::InvalidParameter(
            "repeater transforms must be finite",
        ));
    }
    if !cfg.radial_radius.is_finite() || cfg.radial_radius < 0.0 {
        return Err(SceneError::InvalidParameter(
            "repeater radial radius must be finite and non-negative",
        ));
    }
    if !(0.0..=1.0).contains(&cfg.start_opacity) || !(0.0..=1.0).contains(&cfg.end_opacity) {
        return Err(SceneError::InvalidParameter(
            "repeater opacities must lie in [0, 1]",
        ));
    }
    let n = cfg.copies;
    let mut out = Vec::with_capacity(n);
    let mut progressive = Transform2D::default();
    for k in 0..n {
        let local = if cfg.radial_radius > 0.0 {
            let theta = std::f64::consts::TAU * (k as f64) / (n as f64);
            let (s, c) = theta.sin_cos();
            let radial = Transform2D {
                tx: cfg.radial_radius * c,
                ty: cfg.radial_radius * s,
                rot_rad: theta,
                ..Transform2D::default()
            };
            Transform2D::compose(radial, progressive)
        } else {
            progressive
        };
        let world = Transform2D::compose(base, local);
        if !transform_is_finite(world) {
            return Err(SceneError::InvalidParameter(
                "repeater transform overflowed",
            ));
        }
        let f = if n == 1 {
            0.0
        } else {
            k as f64 / (n - 1) as f64
        };
        let opacity =
            (cfg.start_opacity + (cfg.end_opacity - cfg.start_opacity) * f).clamp(0.0, 1.0);
        out.push((world, opacity));
        progressive = Transform2D::compose(progressive, cfg.offset);
    }
    Ok(out)
}
