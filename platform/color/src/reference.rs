//! Shared straight-alpha ACES 2.0 display patches for image hosts.
//!
//! The reference was captured through OpenColorIO 2.6.0's native CPU processor,
//! using the forward view below. Decode sRGB inputs before the view. Its output
//! already includes the display transfer, so quantize directly. Alpha stays
//! linear and unassociated, including at zero opacity.

pub const CONFIG: &str = "ocio://studio-config-v5.0.0_aces-v2.1_ocio-v2.6";
pub const SOURCE: &str = "Linear Rec.709 (sRGB)";
pub const DISPLAY: &str = "sRGB - Display";
pub const VIEW: &str = "ACES 2.0 - SDR 100 nits (Rec.709)";

/// Maximum absolute error per display channel for native RGBA32F.
pub const NATIVE_TOLERANCE: f32 = 2e-5;
/// Edge length for the trilinear GPU LUT with the ACES HDR log2 shaper.
pub const LUT_SIZE: u32 = 65;
/// Maximum absolute error per 8-bit display channel for that LUT.
pub const GPU_CODE_TOLERANCE: u8 = 2;

#[derive(Debug, Clone, Copy)]
pub struct Patch {
    pub linear_rgb: [f32; 3],
    pub display_rgb: [f32; 3],
    pub alpha: f32,
}

impl Patch {
    #[must_use]
    pub fn input(self) -> [f32; 4] {
        let [r, g, b] = self.linear_rgb;
        [r, g, b, self.alpha]
    }

    #[must_use]
    pub fn display_codes(self) -> [u8; 3] {
        self.display_rgb.map(|c| (c * 255.0).round() as u8)
    }

    /// Check the unquantized output so NaNs cannot pass as black.
    #[must_use]
    pub fn matches_display(self, rgba: [f32; 4]) -> bool {
        rgba[3] == self.alpha
            && self
                .display_rgb
                .iter()
                .zip(rgba)
                .all(|(expected, actual)| (expected - actual).abs() <= NATIVE_TOLERANCE)
    }
}

const fn patch(linear_rgb: [f32; 3], display_rgb: [f32; 3], alpha: f32) -> Patch {
    Patch {
        linear_rgb,
        display_rgb,
        alpha,
    }
}

/// Black, sRGB transfer knee, shadows, midtones, HDR and mixed-channel colors.
pub const PATCHES: [Patch; 12] = [
    patch([0.0; 3], [0.0, 0.0, 0.0], 1.0),
    patch(
        [0.0031308; 3],
        [0.0007132063, 0.00071320613, 0.00071320625],
        0.25,
    ),
    patch([0.01; 3], [0.009204932, 0.0092049455, 0.009204942], 0.5),
    patch([0.18; 3], [0.3491876, 0.34918812, 0.34918788], 0.75),
    patch([0.5; 3], [0.56554663, 0.5655466, 0.56554663], 1.0),
    patch([1.0; 3], [0.706683, 0.70668364, 0.70668334], 0.25),
    patch([4.0; 3], [0.89986926, 0.8998691, 0.89986926], 0.5),
    patch([16.0; 3], [0.9747283, 0.9747283, 0.9747284], 0.75),
    patch([0.05, 0.2, 0.6], [0.16375133, 0.3675318, 0.6278931], 0.0),
    patch([0.7, 0.3, 0.1], [0.660769, 0.46067792, 0.2885074], 0.25),
    patch([1.2, 0.3, 0.08], [0.8172224, 0.46769118, 0.2820322], 0.5),
    patch([0.1, 0.8, 0.25], [0.3657249, 0.6734309, 0.4513123], 0.75),
];
