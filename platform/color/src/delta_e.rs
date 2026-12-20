//! CIELAB, CIELCh, and perceptual colour-difference metrics (CIE76, CIE94, CIEDE2000, CMC l:c).
//!
//! All calculations are deterministic, use plain `f64`, contain no `unsafe`, and validate inputs
//! fail-closed: any non-finite input (`NaN` or `±Inf`) or invalid parameter (non-positive white
//! point components, negative chroma, or non-positive weighting factors) yields `NaN` without
//! panicking.
//!
//! # Symmetry
//!
//! - [`delta_e76`] and [`delta_e2000`] are symmetric: `ΔE(a, b) == ΔE(b, a)` (within floating-point
//!   precision).
//! - [`delta_e94`] and [`delta_e_cmc`] are **asymmetric** by definition: their weighting functions
//!   (`S_L`, `S_C`, `S_H`) are evaluated at the reference (first) colour `a`.
//! - All metrics return `0.0` for identical finite colours (`ΔE(x, x) == 0.0`).

/// Exact CIE rational threshold `ε = 216 / 24389 = (6 / 29)^3`.
pub const CIE_EPSILON: f64 = 216.0 / 24_389.0;

/// Exact CIE rational slope `κ = 24389 / 27 = (29 / 3)^3`.
pub const CIE_KAPPA: f64 = 24_389.0 / 27.0;

/// CIE 1931 2° standard illuminant D65 reference white (`Y = 1.0`).
pub const D65_XYZ: Xyz = Xyz {
    x: 0.95047,
    y: 1.0,
    z: 1.08883,
};

/// CIE 1931 2° standard illuminant D50 reference white (`Y = 1.0`).
pub const D50_XYZ: Xyz = Xyz {
    x: 0.96422,
    y: 1.0,
    z: 0.82521,
};

/// Exact linear sRGB -> CIE XYZ (D65) 3×3 matrix derived from the IEC 61966-2-1 primaries
/// `R(0.64, 0.33)`, `G(0.30, 0.60)`, `B(0.15, 0.06)` and `D65 = (0.95047, 1.0, 1.08883)`.
const SRGB_TO_XYZ_D65: [[f64; 3]; 3] = [
    [
        0.412_456_439_089_692_2,
        0.357_576_077_643_909,
        0.180_437_483_266_398_9,
    ],
    [
        0.212_672_851_405_622_5,
        0.715_152_155_287_818,
        0.072_174_993_306_559_6,
    ],
    [
        0.019_333_895_582_329_3,
        0.119_192_025_881_303,
        0.950_304_078_536_367_9,
    ],
];

/// CIE 1931 XYZ tristimulus coordinates (normalized so reference white has `y = 1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Xyz {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Xyz {
    /// All-`NaN` sentinel returned on invalid inputs.
    pub const NAN: Self = Self {
        x: f64::NAN,
        y: f64::NAN,
        z: f64::NAN,
    };

    /// Constructs a new `Xyz` tristimulus value.
    #[inline]
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// Returns `true` if all three components are finite (`!is_nan() && !is_infinite()`).
    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

/// CIE 1976 `L*a*b*` colour coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lab {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

impl Lab {
    /// All-`NaN` sentinel returned on invalid inputs.
    pub const NAN: Self = Self {
        l: f64::NAN,
        a: f64::NAN,
        b: f64::NAN,
    };

    /// Constructs a new `Lab` colour.
    #[inline]
    #[must_use]
    pub const fn new(l: f64, a: f64, b: f64) -> Self {
        Self { l, a, b }
    }

    /// Returns `true` if all three components are finite.
    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.l.is_finite() && self.a.is_finite() && self.b.is_finite()
    }
}

/// Cylindrical CIELCh (`L*`, chroma `C*`, hue angle `h°` in `[0, 360)`) coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LCh {
    pub l: f64,
    pub c: f64,
    pub h_deg: f64,
}

impl LCh {
    /// All-`NaN` sentinel returned on invalid inputs.
    pub const NAN: Self = Self {
        l: f64::NAN,
        c: f64::NAN,
        h_deg: f64::NAN,
    };

    /// Constructs a new `LCh` colour.
    #[inline]
    #[must_use]
    pub const fn new(l: f64, c: f64, h_deg: f64) -> Self {
        Self { l, c, h_deg }
    }

    /// Returns `true` if all three components are finite.
    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.l.is_finite() && self.c.is_finite() && self.h_deg.is_finite()
    }
}

/// Reference white point for CIE XYZ <-> CIELAB conversions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WhitePoint {
    /// CIE standard illuminant D50: `(0.96422, 1.0, 0.82521)`.
    D50,
    /// CIE standard illuminant D65: `(0.95047, 1.0, 1.08883)`.
    D65,
    /// Custom reference white tristimulus value (all components must be finite and strictly positive).
    Custom(Xyz),
}

impl WhitePoint {
    /// Returns the XYZ tristimulus coordinates of this white point.
    #[inline]
    #[must_use]
    pub const fn xyz(self) -> Xyz {
        match self {
            Self::D50 => D50_XYZ,
            Self::D65 => D65_XYZ,
            Self::Custom(xyz) => xyz,
        }
    }

    #[inline]
    fn validated_xyz(self) -> Option<Xyz> {
        let w = self.xyz();
        if w.is_finite() && w.x > 0.0 && w.y > 0.0 && w.z > 0.0 {
            Some(w)
        } else {
            None
        }
    }
}

/// Application preset for [`delta_e94`] (CIE 116-1995).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cie94App {
    /// Graphic arts: `k_L = 1.0`, `K_1 = 0.045`, `K_2 = 0.015`.
    Graphics,
    /// Textiles: `k_L = 2.0`, `K_1 = 0.048`, `K_2 = 0.014`.
    Textiles,
}

#[inline]
fn lab_f(t: f64) -> f64 {
    if t > CIE_EPSILON {
        t.cbrt()
    } else {
        (CIE_KAPPA * t + 16.0) / 116.0
    }
}

/// Converts CIE XYZ tristimulus values to CIELAB relative to `wp`.
///
/// Uses the exact CIE rational constants `ε = 216/24389` and `κ = 24389/27`.
/// Returns [`Lab::NAN`] if `xyz` is non-finite or `wp` has non-finite or non-positive components.
#[must_use]
pub fn xyz_to_lab(xyz: Xyz, wp: WhitePoint) -> Lab {
    let Some(w) = wp.validated_xyz() else {
        return Lab::NAN;
    };
    if !xyz.is_finite() {
        return Lab::NAN;
    }

    let xr = xyz.x / w.x;
    let yr = xyz.y / w.y;
    let zr = xyz.z / w.z;
    if !xr.is_finite() || !yr.is_finite() || !zr.is_finite() {
        return Lab::NAN;
    }

    let fx = lab_f(xr);
    let fy = lab_f(yr);
    let fz = lab_f(zr);

    // For `yr <= CIE_EPSILON`, `116 * ((κ * yr + 16) / 116) - 16 == κ * yr`, avoiding cancellation
    // near black (`yr = 0` maps to exact `L = 0.0`).
    let l = if yr > CIE_EPSILON {
        116.0 * fy - 16.0
    } else {
        CIE_KAPPA * yr
    };
    let a = 500.0 * (fx - fy);
    let b = 200.0 * (fy - fz);
    let out = Lab { l, a, b };
    if out.is_finite() { out } else { Lab::NAN }
}

/// Converts CIELAB coordinates to CIE XYZ relative to `wp`.
///
/// Exact inverse of [`xyz_to_lab`] using `ε = 216/24389` and `κ = 24389/27`.
/// Returns [`Xyz::NAN`] if `lab` is non-finite or `wp` has non-finite or non-positive components.
#[must_use]
pub fn lab_to_xyz(lab: Lab, wp: WhitePoint) -> Xyz {
    let Some(w) = wp.validated_xyz() else {
        return Xyz::NAN;
    };
    if !lab.is_finite() {
        return Xyz::NAN;
    }

    let fy = (lab.l + 16.0) / 116.0;
    let fx = lab.a / 500.0 + fy;
    let fz = fy - lab.b / 200.0;

    let fx3 = fx * fx * fx;
    let xr = if fx3 > CIE_EPSILON {
        fx3
    } else {
        (116.0 * fx - 16.0) / CIE_KAPPA
    };

    // `CIE_KAPPA * CIE_EPSILON == 8.0` exactly.
    let yr = if lab.l > CIE_KAPPA * CIE_EPSILON {
        fy * fy * fy
    } else {
        lab.l / CIE_KAPPA
    };

    let fz3 = fz * fz * fz;
    let zr = if fz3 > CIE_EPSILON {
        fz3
    } else {
        (116.0 * fz - 16.0) / CIE_KAPPA
    };

    let out = Xyz {
        x: xr * w.x,
        y: yr * w.y,
        z: zr * w.z,
    };
    if out.is_finite() { out } else { Xyz::NAN }
}

#[inline]
fn hue_deg_from_ab(a: f64, b: f64, c: f64) -> f64 {
    if c == 0.0 {
        return 0.0;
    }
    let mut h = b.atan2(a).to_degrees();
    if h < 0.0 {
        h += 360.0;
    }
    if h >= 360.0 || h == 0.0 { 0.0 } else { h }
}

/// Converts Cartesian [`Lab`] to cylindrical [`LCh`].
///
/// Hue angle `h_deg` is normalized to `[0.0, 360.0)`, and chroma `0.0` yields `h_deg = 0.0`.
/// Returns [`LCh::NAN`] if any input component is non-finite.
#[must_use]
pub fn lab_to_lch(lab: Lab) -> LCh {
    if !lab.is_finite() {
        return LCh::NAN;
    }
    let c = lab.a.hypot(lab.b);
    if !c.is_finite() {
        return LCh::NAN;
    }
    let h_deg = hue_deg_from_ab(lab.a, lab.b, c);
    LCh { l: lab.l, c, h_deg }
}

/// Converts cylindrical [`LCh`] to Cartesian [`Lab`].
///
/// Returns [`Lab::NAN`] if any input component is non-finite or if chroma `c < 0.0`.
#[must_use]
pub fn lch_to_lab(lch: LCh) -> Lab {
    if !lch.is_finite() || lch.c < 0.0 {
        return Lab::NAN;
    }
    if lch.c == 0.0 {
        return Lab {
            l: lch.l,
            a: 0.0,
            b: 0.0,
        };
    }
    let h_rad = lch.h_deg.rem_euclid(360.0).to_radians();
    let (sin_h, cos_h) = h_rad.sin_cos();
    Lab {
        l: lch.l,
        a: lch.c * cos_h,
        b: lch.c * sin_h,
    }
}

/// Local unclamped extended IEC 61966-2-1 sRGB EOTF (sign-preserving for negative inputs).
#[inline]
fn srgb_eotf_unclamped(c: f64) -> f64 {
    let abs = c.abs();
    if abs <= 0.04045 {
        c / 12.92
    } else {
        c.signum() * ((abs + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts sRGB `[r, g, b]` to CIELAB under [`WhitePoint::D65`].
///
/// Uses a self-contained IEC 61966-2-1 sRGB EOTF and sRGB-to-XYZ D65 matrix without clamping
/// out-of-range values (`< 0.0` or `> 1.0`). Returns [`Lab::NAN`] if any input channel is
/// non-finite.
#[must_use]
pub fn srgb_to_lab_d65(rgb: [f64; 3]) -> Lab {
    if !rgb[0].is_finite() || !rgb[1].is_finite() || !rgb[2].is_finite() {
        return Lab::NAN;
    }
    let r = srgb_eotf_unclamped(rgb[0]);
    let g = srgb_eotf_unclamped(rgb[1]);
    let b = srgb_eotf_unclamped(rgb[2]);
    let xyz = Xyz {
        x: SRGB_TO_XYZ_D65[0][0] * r + SRGB_TO_XYZ_D65[0][1] * g + SRGB_TO_XYZ_D65[0][2] * b,
        y: SRGB_TO_XYZ_D65[1][0] * r + SRGB_TO_XYZ_D65[1][1] * g + SRGB_TO_XYZ_D65[1][2] * b,
        z: SRGB_TO_XYZ_D65[2][0] * r + SRGB_TO_XYZ_D65[2][1] * g + SRGB_TO_XYZ_D65[2][2] * b,
    };
    xyz_to_lab(xyz, WhitePoint::D65)
}

/// CIE 1976 Euclidean colour difference (`ΔE*ab`).
///
/// Symmetric: `delta_e76(a, b) == delta_e76(b, a)`. Returns `NaN` on any non-finite input.
#[must_use]
pub fn delta_e76(a: Lab, b: Lab) -> f64 {
    if !a.is_finite() || !b.is_finite() {
        return f64::NAN;
    }
    let dl = a.l - b.l;
    let da = a.a - b.a;
    let db = a.b - b.b;
    dl.hypot(da.hypot(db))
}

/// CIE 1994 colour difference (`ΔE*94`, CIE 116-1995).
///
/// **Asymmetric**: `a` is the reference (standard) colour and `b` is the sample colour; `S_C` and
/// `S_H` are evaluated from the chroma `C*` of `a`, so in general `delta_e94(a, b, app) !=
/// delta_e94(b, a, app)`. Returns `NaN` on any non-finite input.
#[must_use]
pub fn delta_e94(a: Lab, b: Lab, app: Cie94App) -> f64 {
    if !a.is_finite() || !b.is_finite() {
        return f64::NAN;
    }
    let (k_l, k_1, k_2) = match app {
        Cie94App::Graphics => (1.0, 0.045, 0.015),
        Cie94App::Textiles => (2.0, 0.048, 0.014),
    };

    let dl = a.l - b.l;
    let c1 = a.a.hypot(a.b);
    let c2 = b.a.hypot(b.b);
    let dc = c1 - c2;
    let da = a.a - b.a;
    let db = a.b - b.b;
    let dh_sq = (da * da + db * db - dc * dc).max(0.0);

    let sc = 1.0 + k_1 * c1;
    let sh = 1.0 + k_2 * c1;

    let tl = dl / k_l;
    let tc = dc / sc;
    let th = dh_sq.sqrt() / sh;
    tl.hypot(tc.hypot(th))
}

/// Overflow-safe evaluation of `c^7 / (c^7 + 25^7)` for `c >= 0`.
#[inline]
fn c7_ratio(c: f64) -> f64 {
    const POW25_7: f64 = 6_103_515_625.0; // 25^7 exact in f64
    if c <= 25.0 {
        let c7 = c.powi(7);
        c7 / (c7 + POW25_7)
    } else {
        1.0 / (1.0 + (25.0 / c).powi(7))
    }
}

/// CIEDE2000 colour difference (`ΔE00`) per Sharma, Wu, and Dalal (2005).
///
/// Implements equations (2)–(22) of Sharma et al. (*Color Research and Application* 30(1):21–30,
/// 2005), including all hue-difference wrap branches and all four mean-hue branches (including the
/// zero-chroma `C'_1 * C'_2 == 0` case).
///
/// Symmetric: `delta_e2000(a, b, kl, kc, kh) == delta_e2000(b, a, kl, kc, kh)`.
/// Standard reference conditions use `kl = 1.0, kc = 1.0, kh = 1.0`.
/// Returns `NaN` if any coordinate is non-finite or any parametric factor (`kl`, `kc`, `kh`) is
/// non-finite or `<= 0.0`.
#[must_use]
pub fn delta_e2000(a: Lab, b: Lab, kl: f64, kc: f64, kh: f64) -> f64 {
    if !a.is_finite()
        || !b.is_finite()
        || !kl.is_finite()
        || !kc.is_finite()
        || !kh.is_finite()
        || kl <= 0.0
        || kc <= 0.0
        || kh <= 0.0
    {
        return f64::NAN;
    }

    // Step 1: Calculate C'_i and h'_i (Eqs. 2-7).
    let c1 = a.a.hypot(a.b);
    let c2 = b.a.hypot(b.b);
    let c_bar = 0.5 * (c1 + c2);
    let g = 0.5 * (1.0 - c7_ratio(c_bar).sqrt());

    let a1p = (1.0 + g) * a.a;
    let a2p = (1.0 + g) * b.a;
    let c1p = a1p.hypot(a.b);
    let c2p = a2p.hypot(b.b);
    let h1p = hue_deg_from_ab(a1p, a.b, c1p);
    let h2p = hue_deg_from_ab(a2p, b.b, c2p);

    // Step 2: Calculate ΔL', ΔC', ΔH' (Eqs. 8-11).
    let dlp = b.l - a.l;
    let dcp = c2p - c1p;
    let zero_chroma = c1p == 0.0 || c2p == 0.0;

    let dhp = if zero_chroma {
        0.0
    } else {
        let diff = h2p - h1p;
        if diff.abs() <= 180.0 {
            diff
        } else if diff > 180.0 {
            diff - 360.0
        } else {
            diff + 360.0
        }
    };
    let d_big_hp = 2.0 * c1p.sqrt() * c2p.sqrt() * (0.5 * dhp).to_radians().sin();

    // Step 3: Calculate CIEDE2000 ΔE00 (Eqs. 12-22).
    let l_barp = 0.5 * (a.l + b.l);
    let c_barp = 0.5 * (c1p + c2p);

    let h_barp = if zero_chroma {
        h1p + h2p
    } else if (h1p - h2p).abs() <= 180.0 {
        0.5 * (h1p + h2p)
    } else if h1p + h2p < 360.0 {
        0.5 * (h1p + h2p + 360.0)
    } else {
        0.5 * (h1p + h2p - 360.0)
    };

    let t = 1.0 - 0.17 * (h_barp - 30.0).to_radians().cos()
        + 0.24 * (2.0 * h_barp).to_radians().cos()
        + 0.32 * (3.0 * h_barp + 6.0).to_radians().cos()
        - 0.20 * (4.0 * h_barp - 63.0).to_radians().cos();

    let delta_theta = 30.0 * (-((h_barp - 275.0) / 25.0).powi(2)).exp();
    let rc = 2.0 * c7_ratio(c_barp).sqrt();

    let l_barp_minus_50_sq = (l_barp - 50.0).powi(2);
    let sl = 1.0 + (0.015 * l_barp_minus_50_sq) / (20.0 + l_barp_minus_50_sq).sqrt();
    let sc = 1.0 + 0.045 * c_barp;
    let sh = 1.0 + 0.015 * c_barp * t;
    let rt = -(2.0 * delta_theta).to_radians().sin() * rc;

    let tl = dlp / (kl * sl);
    let tc = dcp / (kc * sc);
    let th = d_big_hp / (kh * sh);

    (tl * tl + tc * tc + th * th + rt * tc * th).max(0.0).sqrt()
}

/// CMC `l:c` (1984) colour difference (`ΔE_CMC(l:c)`, ISO 105-J03 / BS 6923 / AATCC 173).
///
/// Common presets are CMC(2:1) (`l = 2.0, c = 1.0`) for acceptability and CMC(1:1)
/// (`l = 1.0, c = 1.0`) for perceptibility.
///
/// **Asymmetric**: `a` is the reference (standard) colour and `b` is the sample colour; `S_L`,
/// `S_C`, and `S_H` are evaluated at `a`, so in general `delta_e_cmc(a, b, l, c) !=
/// delta_e_cmc(b, a, l, c)`.
/// Returns `NaN` if any coordinate is non-finite or `l` / `c` is non-finite or `<= 0.0`.
#[must_use]
pub fn delta_e_cmc(a: Lab, b: Lab, l: f64, c: f64) -> f64 {
    if !a.is_finite() || !b.is_finite() || !l.is_finite() || !c.is_finite() || l <= 0.0 || c <= 0.0
    {
        return f64::NAN;
    }

    let c1 = a.a.hypot(a.b);
    let c2 = b.a.hypot(b.b);
    let h1 = hue_deg_from_ab(a.a, a.b, c1);

    let dl = a.l - b.l;
    let dc = c1 - c2;
    let da = a.a - b.a;
    let db = a.b - b.b;
    let dh_sq = (da * da + db * db - dc * dc).max(0.0);

    let sl = if a.l < 16.0 {
        0.511
    } else {
        (0.040_975 * a.l) / (1.0 + 0.017_65 * a.l)
    };
    let sc = (0.0638 * c1) / (1.0 + 0.0131 * c1) + 0.638;

    let f = if c1 <= 10.0 {
        let c1_4 = c1.powi(4);
        (c1_4 / (c1_4 + 1900.0)).sqrt()
    } else {
        (1.0 / (1.0 + 1900.0 / c1.powi(4))).sqrt()
    };

    let t = if (164.0..=345.0).contains(&h1) {
        0.56 + (0.2 * (h1 + 168.0).to_radians().cos()).abs()
    } else {
        0.36 + (0.4 * (h1 + 35.0).to_radians().cos()).abs()
    };
    let sh = sc * (f * t + 1.0 - f);

    let tl = dl / (l * sl);
    let tc = dc / (c * sc);
    let th = dh_sq.sqrt() / sh;
    tl.hypot(tc.hypot(th))
}
