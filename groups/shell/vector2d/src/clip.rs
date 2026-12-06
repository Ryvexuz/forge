//! Coverage clipping and nested clip mask composition.

use crate::image::Mask;

/// Multiplies `mask` coverage by `clip_mask` pixel-by-pixel.
///
/// Pixels outside the clip (`0.0`) become `0.0`, pixels inside (`1.0`) stay unchanged,
/// and edge pixels scale by `mask * clip_mask`. If dimensions differ, takes the minimum
/// overlapping bounds and zeros the remainder.
#[must_use]
pub fn apply_clip(mask: &Mask, clip_mask: &Mask) -> Mask {
    let mut out = Mask::new(mask.width, mask.height);
    let w = mask.width.min(clip_mask.width) as usize;
    let h = mask.height.min(clip_mask.height) as usize;
    let mw = mask.width as usize;
    let cw = clip_mask.width as usize;

    for y in 0..h {
        let m_row = y * mw;
        let c_row = y * cw;
        for x in 0..w {
            out.coverage[m_row + x] =
                (mask.coverage[m_row + x] * clip_mask.coverage[c_row + x]).clamp(0.0, 1.0);
        }
    }
    out
}
