//! Linear ASC-CDL / Lift-Gamma-Gain color wheels grading.

use crate::image::ImageRgba;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorWheelsGrade {
    pub lift: [f32; 3],
    pub gamma: [f32; 3],
    pub gain: [f32; 3],
    pub saturation: f32,
    pub exposure_stops: f32,
}

impl Default for ColorWheelsGrade {
    fn default() -> Self {
        Self {
            lift: [0.0, 0.0, 0.0],
            gamma: [1.0, 1.0, 1.0],
            gain: [1.0, 1.0, 1.0],
            saturation: 1.0,
            exposure_stops: 0.0,
        }
    }
}

#[inline]
#[must_use]
pub fn grade_pixel_scalar(rgb: [f32; 3], g: &ColorWheelsGrade) -> [f32; 3] {
    let exp_mul = 2.0_f32.powf(g.exposure_stops);
    let mut c = [0.0_f32; 3];
    for ch in 0..3 {
        let base = ((rgb[ch] * exp_mul * g.gain[ch]) + g.lift[ch]).clamp(0.0, 100.0);
        let p = 1.0 / g.gamma[ch].max(1e-4);
        c[ch] = base.powf(p).clamp(0.0, 1.0);
    }
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    for val in &mut c {
        *val = (luma + (*val - luma) * g.saturation).clamp(0.0, 1.0);
    }
    c
}

#[must_use]
pub fn apply_color_grade(img: &ImageRgba, grade: &ColorWheelsGrade) -> ImageRgba {
    let pixels = img
        .pixels
        .iter()
        .map(|&p| {
            let rgb = grade_pixel_scalar([p[0], p[1], p[2]], grade);
            [rgb[0], rgb[1], rgb[2], p[3]]
        })
        .collect();
    ImageRgba {
        width: img.width,
        height: img.height,
        pixels,
    }
}
