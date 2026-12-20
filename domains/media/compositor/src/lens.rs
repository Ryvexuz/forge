//! Brown-Conrady radial/tangential lens distortion, Newton-Raphson undistortion,
//! bilinear image warping, and radial vignette attenuation.

use std::fmt;

use crate::image::{ImageError, ImageRgba};

const MAX_NEWTON_ITERS: usize = 20;
const NEWTON_TOL: f64 = 1e-10;
const MIN_JACOBIAN_DET: f64 = 1e-18;

/// Errors returned by lens model validation, point inversion, distortion warping, and vignetting.
#[derive(Debug, Clone, PartialEq)]
pub enum LensError {
    NonFinite(&'static str),
    BadFocal(f64),
    NoConvergence,
    Image(ImageError),
}

impl fmt::Display for LensError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinite(field) => write!(f, "non-finite lens parameter: {field}"),
            Self::BadFocal(focal) => write!(f, "focal_px must be positive, got {focal}"),
            Self::NoConvergence => write!(f, "undistort Newton iteration did not converge"),
            Self::Image(err) => write!(f, "lens image error: {err}"),
        }
    }
}

impl std::error::Error for LensError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Image(err) => Some(err),
            Self::NonFinite(_) | Self::BadFocal(_) | Self::NoConvergence => None,
        }
    }
}

impl From<ImageError> for LensError {
    fn from(err: ImageError) -> Self {
        Self::Image(err)
    }
}

/// Brown-Conrady radial (`k1`, `k2`, `k3`) and tangential (`p1`, `p2`) lens distortion model.
///
/// Normalized camera coordinates are computed relative to the optical center `(cx, cy)` and
/// focal length `focal_px` in pixels:
/// `x = (u - cx) / focal_px`, `y = (v - cy) / focal_px`.
///
/// With `k1 < 0`, points move inward toward the optical center (barrel distortion); with
/// `k1 > 0`, points move outward away from the optical center (pincushion distortion).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LensModel {
    pub k1: f64,
    pub k2: f64,
    pub k3: f64,
    pub p1: f64,
    pub p2: f64,
    pub cx: f64,
    pub cy: f64,
    pub focal_px: f64,
}

impl LensModel {
    /// Validates that all model parameters are finite and `focal_px > 0.0`.
    pub fn validate(&self) -> Result<(), LensError> {
        if !self.k1.is_finite() {
            return Err(LensError::NonFinite("k1"));
        }
        if !self.k2.is_finite() {
            return Err(LensError::NonFinite("k2"));
        }
        if !self.k3.is_finite() {
            return Err(LensError::NonFinite("k3"));
        }
        if !self.p1.is_finite() {
            return Err(LensError::NonFinite("p1"));
        }
        if !self.p2.is_finite() {
            return Err(LensError::NonFinite("p2"));
        }
        if !self.cx.is_finite() {
            return Err(LensError::NonFinite("cx"));
        }
        if !self.cy.is_finite() {
            return Err(LensError::NonFinite("cy"));
        }
        if !self.focal_px.is_finite() {
            return Err(LensError::NonFinite("focal_px"));
        }
        if self.focal_px <= 0.0 {
            return Err(LensError::BadFocal(self.focal_px));
        }
        Ok(())
    }

    #[inline]
    fn is_zero_distortion(&self) -> bool {
        self.k1 == 0.0 && self.k2 == 0.0 && self.k3 == 0.0 && self.p1 == 0.0 && self.p2 == 0.0
    }

    #[inline]
    fn distort_normalized(&self, x: f64, y: f64) -> (f64, f64) {
        let r2 = x * x + y * y;
        let r4 = r2 * r2;
        let r6 = r4 * r2;
        let radial = 1.0 + self.k1 * r2 + self.k2 * r4 + self.k3 * r6;
        let two_xy = 2.0 * x * y;
        let dx_tan = self.p1 * two_xy + self.p2 * (r2 + 2.0 * x * x);
        let dy_tan = self.p1 * (r2 + 2.0 * y * y) + self.p2 * two_xy;
        (x * radial + dx_tan, y * radial + dy_tan)
    }

    #[inline]
    fn jacobian_normalized(&self, x: f64, y: f64) -> (f64, f64, f64) {
        let r2 = x * x + y * y;
        let r4 = r2 * r2;
        let r6 = r4 * r2;
        let radial = 1.0 + self.k1 * r2 + self.k2 * r4 + self.k3 * r6;
        let d_radial_dr = 2.0 * self.k1 + 4.0 * self.k2 * r2 + 6.0 * self.k3 * r4;

        let j00 = radial + x * x * d_radial_dr + 2.0 * self.p1 * y + 6.0 * self.p2 * x;
        let j01 = x * y * d_radial_dr + 2.0 * self.p1 * x + 2.0 * self.p2 * y;
        let j11 = radial + y * y * d_radial_dr + 6.0 * self.p1 * y + 2.0 * self.p2 * x;
        (j00, j01, j11)
    }

    /// Maps an undistorted pixel coordinate to its distorted pixel coordinate.
    #[must_use]
    pub fn distort_point(&self, pt: [f64; 2]) -> [f64; 2] {
        if self.is_zero_distortion()
            && self.cx.is_finite()
            && self.cy.is_finite()
            && self.focal_px.is_finite()
            && self.focal_px > 0.0
        {
            return pt;
        }
        let x = (pt[0] - self.cx) / self.focal_px;
        let y = (pt[1] - self.cy) / self.focal_px;
        let (xd, yd) = self.distort_normalized(x, y);
        [xd * self.focal_px + self.cx, yd * self.focal_px + self.cy]
    }

    /// Inverts [`Self::distort_point`] using damped-free 2D Newton-Raphson iteration
    /// (at most 20 iterations, tolerance `1e-10`), mapping a distorted pixel coordinate
    /// back to its undistorted pixel coordinate.
    pub fn undistort_point(&self, pt: [f64; 2]) -> Result<[f64; 2], LensError> {
        self.validate()?;
        if !pt[0].is_finite() {
            return Err(LensError::NonFinite("x"));
        }
        if !pt[1].is_finite() {
            return Err(LensError::NonFinite("y"));
        }
        if self.is_zero_distortion() {
            return Ok(pt);
        }

        let xd = (pt[0] - self.cx) / self.focal_px;
        let yd = (pt[1] - self.cy) / self.focal_px;
        if !xd.is_finite() || !yd.is_finite() {
            return Err(LensError::NoConvergence);
        }

        let scale = self.focal_px.max(1.0);
        let mut x = xd;
        let mut y = yd;

        for iter in 0..=MAX_NEWTON_ITERS {
            let (fx, fy) = self.distort_normalized(x, y);
            let err_x = fx - xd;
            let err_y = fy - yd;
            if !err_x.is_finite() || !err_y.is_finite() {
                return Err(LensError::NoConvergence);
            }

            let (j00, j01, j11) = self.jacobian_normalized(x, y);
            let det = j00 * j11 - j01 * j01;

            if err_x.abs() * scale <= NEWTON_TOL && err_y.abs() * scale <= NEWTON_TOL {
                if !det.is_finite() || j00 <= 0.0 || det <= MIN_JACOBIAN_DET {
                    return Err(LensError::NoConvergence);
                }
                let ux = x * self.focal_px + self.cx;
                let uy = y * self.focal_px + self.cy;
                if !ux.is_finite() || !uy.is_finite() {
                    return Err(LensError::NoConvergence);
                }
                return Ok([ux, uy]);
            }
            if iter == MAX_NEWTON_ITERS {
                break;
            }

            if !det.is_finite() || det.abs() < MIN_JACOBIAN_DET {
                return Err(LensError::NoConvergence);
            }

            let step_x = (j11 * err_x - j01 * err_y) / det;
            let step_y = (-j01 * err_x + j00 * err_y) / det;
            x -= step_x;
            y -= step_y;
            if !x.is_finite() || !y.is_finite() {
                return Err(LensError::NoConvergence);
            }
        }

        Err(LensError::NoConvergence)
    }
}

/// Applies lens distortion to an undistorted image using bilinear backward sampling.
///
/// Each destination pixel `(x, y)` in the distorted output is mapped back via
/// [`LensModel::undistort_point`] and sampled from `img` with [`ImageRgba::sample_bilinear`].
/// Pixels outside the invertible domain of the lens (e.g., beyond a strong barrel fold)
/// sample as transparent black `[0.0, 0.0, 0.0, 0.0]`.
pub fn apply_distortion(
    img: &ImageRgba,
    lens: &LensModel,
    max_dim: usize,
) -> Result<ImageRgba, LensError> {
    img.validate()?;
    lens.validate()?;
    if img.width > max_dim || img.height > max_dim {
        return Err(LensError::Image(ImageError::InvalidDimensions));
    }

    let mut pixels = Vec::with_capacity(img.pixels.len());
    for y in 0..img.height {
        for x in 0..img.width {
            let px = match lens.undistort_point([x as f64, y as f64]) {
                Ok(src) if src[0].is_finite() && src[1].is_finite() => {
                    img.sample_bilinear(src[0], src[1])
                }
                Ok(_) | Err(LensError::NoConvergence) => [0.0, 0.0, 0.0, 0.0],
                Err(err) => return Err(err),
            };
            pixels.push(px);
        }
    }

    ImageRgba::from_pixels(img.width, img.height, max_dim, pixels).map_err(LensError::Image)
}

/// Removes lens distortion from a distorted image using bilinear backward sampling.
///
/// Each destination pixel `(x, y)` in the undistorted output is mapped forward via
/// [`LensModel::distort_point`] and sampled from `img` with [`ImageRgba::sample_bilinear`].
pub fn remove_distortion(
    img: &ImageRgba,
    lens: &LensModel,
    max_dim: usize,
) -> Result<ImageRgba, LensError> {
    img.validate()?;
    lens.validate()?;
    if img.width > max_dim || img.height > max_dim {
        return Err(LensError::Image(ImageError::InvalidDimensions));
    }

    let mut pixels = Vec::with_capacity(img.pixels.len());
    for y in 0..img.height {
        for x in 0..img.width {
            let src = lens.distort_point([x as f64, y as f64]);
            let px = if src[0].is_finite() && src[1].is_finite() {
                img.sample_bilinear(src[0], src[1])
            } else {
                [0.0, 0.0, 0.0, 0.0]
            };
            pixels.push(px);
        }
    }

    ImageRgba::from_pixels(img.width, img.height, max_dim, pixels).map_err(LensError::Image)
}

/// Applies radial vignette attenuation to RGB channels while leaving alpha unchanged.
///
/// - `strength` must be finite and in `0.0..=1.0` (`0.0` is identity, `1.0` darkens corners to 0).
/// - `falloff` must be finite and strictly positive (`> 0.0`).
///
/// The normalized radius `r_norm` is `0.0` at the image center `((w - 1)/2, (h - 1)/2)` and
/// `1.0` at the image corners, yielding gain `1.0 - strength * r_norm.powf(falloff)`.
pub fn apply_vignette(
    img: &ImageRgba,
    strength: f64,
    falloff: f64,
) -> Result<ImageRgba, LensError> {
    img.validate()?;
    if !strength.is_finite() {
        return Err(LensError::NonFinite("strength"));
    }
    if !falloff.is_finite() {
        return Err(LensError::NonFinite("falloff"));
    }
    if !(0.0..=1.0).contains(&strength) || falloff <= 0.0 {
        return Err(LensError::Image(ImageError::InvalidValue));
    }

    let cx = (img.width - 1) as f64 * 0.5;
    let cy = (img.height - 1) as f64 * 0.5;
    let max_r = cx.hypot(cy);

    let mut pixels = Vec::with_capacity(img.pixels.len());
    for y in 0..img.height {
        let dy = y as f64 - cy;
        for x in 0..img.width {
            let p = img.get(x, y);
            let gain = if strength == 0.0 || max_r == 0.0 {
                1.0_f32
            } else {
                let r_norm = (x as f64 - cx).hypot(dy) / max_r;
                (1.0 - strength * r_norm.powf(falloff)).clamp(0.0, 1.0) as f32
            };
            pixels.push([p[0] * gain, p[1] * gain, p[2] * gain, p[3]]);
        }
    }

    Ok(ImageRgba {
        width: img.width,
        height: img.height,
        pixels,
    })
}
