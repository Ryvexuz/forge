//! Round dabs sampled at integer pixel coordinates, with straight-alpha source-over.

/// Invalid parameters are rejected before any destination pixels are changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DabError {
    InvalidDiameter,
    InvalidPressure,
    InvalidHardness,
    InvalidOpacity,
    InvalidCenter,
    InvalidBuffer,
}

impl std::fmt::Display for DabError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidDiameter => "dab diameter must be finite and positive",
            Self::InvalidPressure => "dab pressure must be finite and in 0..=1",
            Self::InvalidHardness => "dab hardness must be finite and in 0..=1",
            Self::InvalidOpacity => "dab opacity must be finite and in 0..=1",
            Self::InvalidCenter => "dab center must be finite and within bounds",
            Self::InvalidBuffer => "pixel buffer length does not match width * height * 4",
        })
    }
}

impl std::error::Error for DabError {}

#[derive(Debug, Clone, Copy)]
pub struct RoundDab {
    diameter: f64,
    pressure: f64,
    hardness: f64,
    opacity: f64,
}

impl RoundDab {
    /// Diameter must be positive and finite. The other parameters are finite
    /// fractions in [0, 1]. Pressure scales diameter linearly.
    pub fn new(
        diameter: f64,
        pressure: f64,
        hardness: f64,
        opacity: f64,
    ) -> Result<Self, DabError> {
        if !diameter.is_finite() || diameter <= 0.0 {
            return Err(DabError::InvalidDiameter);
        }
        for (value, error) in [
            (pressure, DabError::InvalidPressure),
            (hardness, DabError::InvalidHardness),
            (opacity, DabError::InvalidOpacity),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(error);
            }
        }
        Ok(Self {
            diameter,
            pressure,
            hardness,
            opacity,
        })
    }

    pub fn diameter(&self) -> f64 {
        self.diameter
    }

    pub fn pressure(&self) -> f64 {
        self.pressure
    }

    pub fn hardness(&self) -> f64 {
        self.hardness
    }

    pub fn opacity(&self) -> f64 {
        self.opacity
    }

    pub fn radius(&self) -> f64 {
        (self.diameter * self.pressure) * 0.5
    }

    /// Source alpha at a pixel's displacement from the centre, before any
    /// storage conversion. The outer boundary is excluded even at hardness 1.
    #[inline]
    pub fn alpha_at(&self, dx: f64, dy: f64) -> f64 {
        let radius = (self.diameter * self.pressure) * 0.5;
        self.alpha_at_with_radius(dx, dy, radius)
    }

    #[inline]
    pub(crate) fn alpha_at_with_radius(&self, dx: f64, dy: f64, radius: f64) -> f64 {
        let distance = dx.hypot(dy);
        if !distance.is_finite() || distance >= radius {
            return 0.0;
        }
        let normalized = distance / radius;
        let coverage = if normalized <= self.hardness {
            1.0
        } else {
            (1.0 - normalized) / (1.0 - self.hardness)
        };
        coverage * self.opacity
    }

    /// Stamp RGB ink into tightly packed RGBA8. Hardness is the fraction of
    /// radius with full coverage; the remainder falls linearly to zero.
    /// The radius boundary is excluded, including at hardness 1.
    pub fn stamp(
        &self,
        pixels: &mut [u8],
        width: usize,
        height: usize,
        center: [f64; 2],
        color: [u8; 3],
    ) -> Result<(), DabError> {
        if width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(pixels.len()) {
            return Err(DabError::InvalidBuffer);
        }
        if !center.iter().all(|v| v.is_finite()) {
            return Err(DabError::InvalidCenter);
        }
        // Multiplication only by fractions cannot overflow. Underflow denotes
        // a dab smaller than the representable radius, which has no coverage.
        let radius = (self.diameter * self.pressure) * 0.5;
        if radius == 0.0 || self.opacity == 0.0 {
            return Ok(());
        }
        let (Some((x0, x1)), Some((y0, y1))) = (
            axis_range(center[0], radius, width),
            axis_range(center[1], radius, height),
        ) else {
            return Ok(());
        };
        let c0 = f64::from(color[0]);
        let c1 = f64::from(color[1]);
        let c2 = f64::from(color[2]);
        let chunks = pixels.as_chunks_mut::<4>().0;
        for py in y0..y1 {
            let dy = py as f64 - center[1];
            if dy.abs() >= radius {
                continue;
            }
            let row = &mut chunks[py * width..(py + 1) * width];
            for (px, pixel) in row[x0..x1].iter_mut().enumerate() {
                let source_alpha =
                    self.alpha_at_with_radius((x0 + px) as f64 - center[0], dy, radius);
                if source_alpha == 0.0 {
                    continue;
                }
                let retained_alpha = f64::from(pixel[3]) / 255.0 * (1.0 - source_alpha);
                let alpha = source_alpha + retained_alpha;
                if alpha > 0.0 {
                    pixel[0] = ((c0 * source_alpha + f64::from(pixel[0]) * retained_alpha) / alpha)
                        .round() as u8;
                    pixel[1] = ((c1 * source_alpha + f64::from(pixel[1]) * retained_alpha) / alpha)
                        .round() as u8;
                    pixel[2] = ((c2 * source_alpha + f64::from(pixel[2]) * retained_alpha) / alpha)
                        .round() as u8;
                    pixel[3] = (alpha * 255.0).round() as u8;
                }
            }
        }
        Ok(())
    }
}

/// Tight half-open integer pixel range `[start, end)` containing every integer coordinate `p`
/// with `|p - center| < radius` inside `0..extent`.
#[inline]
pub(crate) fn axis_range(center: f64, radius: f64, extent: usize) -> Option<(usize, usize)> {
    if extent == 0 {
        return None;
    }
    if !radius.is_finite() {
        return Some((0, extent));
    }
    let lo_f = (center - radius).floor();
    let hi_f = (center + radius).ceil();
    if !lo_f.is_finite() || !hi_f.is_finite() {
        return Some((0, extent));
    }
    let last_f = (extent - 1) as f64;
    if hi_f < 0.0 || lo_f > last_f {
        return None;
    }
    let start = if lo_f <= 0.0 {
        0
    } else {
        (lo_f as usize).min(extent - 1)
    };
    let end_incl = if hi_f >= last_f {
        extent - 1
    } else {
        (hi_f as usize).min(extent - 1)
    };
    (start <= end_incl).then_some((start, end_incl + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bbox_stamp_matches_full_canvas_scan_bit_for_bit() {
        let dab = RoundDab::new(29.0, 0.85, 0.35, 0.72).unwrap();
        let (w, h) = (97, 83);
        let init: Vec<u8> = (0..w * h * 4)
            .map(|i| ((i * 37 + 11) & 0xff) as u8)
            .collect();
        for center in [
            [-5.25, 10.5],
            [0.0, 0.0],
            [48.3, 41.7],
            [96.4, 82.9],
            [120.0, 40.0],
        ] {
            let mut fast = init.clone();
            dab.stamp(&mut fast, w, h, center, [211, 73, 19]).unwrap();

            let mut reference = init.clone();
            for (i, pixel) in reference.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let dx = i % w;
                let dy = i / w;
                let sa = dab.alpha_at(dx as f64 - center[0], dy as f64 - center[1]);
                if sa == 0.0 {
                    continue;
                }
                let ra = f64::from(pixel[3]) / 255.0 * (1.0 - sa);
                let a = sa + ra;
                if a > 0.0 {
                    for (c, &col) in [211_u8, 73, 19].iter().enumerate() {
                        pixel[c] =
                            ((f64::from(col) * sa + f64::from(pixel[c]) * ra) / a).round() as u8;
                    }
                    pixel[3] = (a * 255.0).round() as u8;
                }
            }
            assert_eq!(fast, reference, "mismatch at center {center:?}");
        }
    }
}
