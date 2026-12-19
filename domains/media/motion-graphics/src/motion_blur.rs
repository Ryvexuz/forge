//! Temporal motion blur: shutter-angle/phase sub-frame sampling and linear-light accumulation of
//! premultiplied sRGB8 frames.
//!
//! The shutter opens at `t + phase / 360 / fps` and closes `angle / 360 / fps` seconds later.
//! Sub-frames are taken at the midpoints of `samples` equal strata of that interval (an unbiased
//! box-filter estimate), so a centered shutter (`phase = -angle / 2`) with one sample lands exactly
//! on `t`.

use color::linear::{linear_to_srgb_f64, srgb_to_linear_f64};

use crate::scene::SceneError;

/// Maximum number of temporal sub-frames per output frame.
pub const MAX_SHUTTER_SAMPLES: usize = 32;

/// Shutter description for temporal motion blur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShutterConfig {
    /// Fraction of the frame interval the shutter stays open, in degrees `(0, 360]`.
    pub shutter_angle_deg: f64,
    /// Shutter open offset relative to the frame time, in degrees `[-360, 360]`.
    pub shutter_phase_deg: f64,
    /// Number of sub-frame samples `1..=32`.
    pub samples: usize,
    /// Frame rate in frames per second (> 0).
    pub fps: f64,
}

impl ShutterConfig {
    /// Builds and validates a shutter configuration.
    pub fn new(
        shutter_angle_deg: f64,
        shutter_phase_deg: f64,
        samples: usize,
        fps: f64,
    ) -> Result<Self, SceneError> {
        let cfg = Self {
            shutter_angle_deg,
            shutter_phase_deg,
            samples,
            fps,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Film-style centered shutter (`phase = -angle / 2`), which samples symmetrically around `t`.
    pub fn centered(shutter_angle_deg: f64, samples: usize, fps: f64) -> Result<Self, SceneError> {
        Self::new(shutter_angle_deg, -0.5 * shutter_angle_deg, samples, fps)
    }

    /// Checks every field against its documented range.
    pub fn validate(&self) -> Result<(), SceneError> {
        if !self.shutter_angle_deg.is_finite()
            || self.shutter_angle_deg <= 0.0
            || self.shutter_angle_deg > 360.0
        {
            return Err(SceneError::InvalidParameter(
                "shutter angle must be in (0, 360] degrees",
            ));
        }
        if !self.shutter_phase_deg.is_finite()
            || !(-360.0..=360.0).contains(&self.shutter_phase_deg)
        {
            return Err(SceneError::InvalidParameter(
                "shutter phase must be in [-360, 360] degrees",
            ));
        }
        if !(1..=MAX_SHUTTER_SAMPLES).contains(&self.samples) {
            return Err(SceneError::InvalidParameter(
                "shutter samples must be in 1..=32",
            ));
        }
        if !self.fps.is_finite() || self.fps <= 0.0 {
            return Err(SceneError::InvalidParameter(
                "shutter fps must be finite and positive",
            ));
        }
        Ok(())
    }

    /// Shutter `(open, close)` times in seconds for the frame at `t`.
    pub fn interval(&self, t: f64) -> Result<(f64, f64), SceneError> {
        self.validate()?;
        if !t.is_finite() {
            return Err(SceneError::InvalidParameter("frame time must be finite"));
        }
        let open = t + self.shutter_phase_deg / 360.0 / self.fps;
        let close = t + (self.shutter_phase_deg + self.shutter_angle_deg) / 360.0 / self.fps;
        Ok((open, close))
    }
}

/// Returns `cfg.samples` stratified (stratum-midpoint) sub-frame times inside the open shutter of
/// the frame at `t`, in increasing order.
pub fn shutter_sample_times(t: f64, cfg: ShutterConfig) -> Result<Vec<f64>, SceneError> {
    cfg.validate()?;
    if !t.is_finite() {
        return Err(SceneError::InvalidParameter("frame time must be finite"));
    }
    let n = cfg.samples as f64;
    let times: Vec<f64> = (0..cfg.samples)
        .map(|i| {
            // Offset is formed in degrees first so a centered single sample is exactly `t`.
            let deg = cfg.shutter_phase_deg + cfg.shutter_angle_deg * ((i as f64 + 0.5) / n);
            t + deg / 360.0 / cfg.fps
        })
        .collect();
    if times.iter().any(|v| !v.is_finite()) {
        return Err(SceneError::InvalidParameter(
            "shutter sample time overflowed",
        ));
    }
    Ok(times)
}

/// Linear-light accumulator for premultiplied sRGB8 RGBA frames.
///
/// Each sample is unpremultiplied, decoded to linear light, re-premultiplied and summed; the
/// average is converted back to premultiplied sRGB8 (sRGB-encoded straight color × alpha), the same
/// encoding `vector2d::render` produces.
pub(crate) struct LinearPremulAccumulator {
    sum: Vec<[f64; 4]>,
    decode: [f64; 256],
    count: usize,
}

impl LinearPremulAccumulator {
    pub(crate) fn new(pixels: usize) -> Self {
        let mut decode = [0.0_f64; 256];
        for (i, d) in decode.iter_mut().enumerate() {
            *d = srgb_to_linear_f64(i as f64 / 255.0);
        }
        Self {
            sum: vec![[0.0; 4]; pixels],
            decode,
            count: 0,
        }
    }

    pub(crate) fn add(&mut self, frame: &[[u8; 4]]) -> Result<(), SceneError> {
        if frame.len() != self.sum.len() {
            return Err(SceneError::InvalidDimensions);
        }
        for (acc, p) in self.sum.iter_mut().zip(frame) {
            let a8 = p[3];
            if a8 == 0 {
                continue;
            }
            let a = f64::from(a8) / 255.0;
            for c in 0..3 {
                let lin = if a8 == 255 {
                    self.decode[usize::from(p[c])]
                } else {
                    let straight = (f64::from(p[c]) / f64::from(a8)).min(1.0);
                    srgb_to_linear_f64(straight)
                };
                acc[c] += lin * a;
            }
            acc[3] += a;
        }
        self.count += 1;
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<Vec<[u8; 4]>, SceneError> {
        if self.count == 0 {
            return Err(SceneError::InvalidParameter("no motion blur samples"));
        }
        let inv = 1.0 / self.count as f64;
        Ok(self
            .sum
            .into_iter()
            .map(|acc| {
                let a = (acc[3] * inv).clamp(0.0, 1.0);
                let a8 = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                if a8 == 0 {
                    return [0, 0, 0, 0];
                }
                let mut out = [0_u8, 0, 0, a8];
                for c in 0..3 {
                    let straight_lin = (acc[c] * inv / a).clamp(0.0, 1.0);
                    let enc = linear_to_srgb_f64(straight_lin) * a;
                    out[c] = (enc * 255.0).round().clamp(0.0, f64::from(a8)) as u8;
                }
                out
            })
            .collect())
    }
}
