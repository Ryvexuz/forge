//! Normalized Cross-Correlation (NCC) 2D planar patch tracker with sub-pixel parabolic refinement.

use crate::image::ImageRgba;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackBox {
    pub x0: usize,
    pub y0: usize,
    pub width: usize,
    pub height: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackMatch {
    pub dx: f64,
    pub dy: f64,
    pub score: f64,
}

// Center relative to one sample so summation drift cannot invent texture
// in a nonzero constant patch. Use the same variance floor in every window.
fn center(samples: &mut [f64]) -> Option<f64> {
    let origin = samples[0];
    let mean = samples.iter().map(|v| v - origin).sum::<f64>() / samples.len() as f64;
    let mut variance = 0.0;
    for sample in samples {
        *sample = (*sample - origin) - mean;
        variance += *sample * *sample;
    }
    (variance > 1e-12).then_some(variance)
}

/// Translation only. Search at most 128 pixels in either direction and
/// compare at most 64 million template pixels per call.
pub fn track_patch_ncc(
    template_frame: &ImageRgba,
    search_frame: &ImageRgba,
    roi: TrackBox,
    search_radius: isize,
) -> Option<TrackMatch> {
    if roi.width < 3
        || roi.height < 3
        || roi.x0.checked_add(roi.width)? > template_frame.width
        || roi.y0.checked_add(roi.height)? > template_frame.height
        || search_frame.width != template_frame.width
        || search_frame.height != template_frame.height
    {
        return None;
    }

    if !(0..=128).contains(&search_radius) {
        return None;
    }
    let sw = (search_radius * 2 + 1) as usize;
    let area = roi.width.checked_mul(roi.height)?;
    if area.checked_mul(sw * sw)? > 64_000_000 {
        return None;
    }
    template_frame.validate().ok()?;
    search_frame.validate().ok()?;
    let mut tmpl = Vec::with_capacity(area);
    for dy in 0..roi.height {
        for dx in 0..roi.width {
            tmpl.push(template_frame.luma(roi.x0 + dx, roi.y0 + dy));
        }
    }
    let t_var = center(&mut tmpl)?;
    let correlate = |window: &mut [f64]| -> Option<f64> {
        let variance = center(window)?;
        let dot: f64 = tmpl.iter().zip(window.iter()).map(|(t, s)| t * s).sum();
        Some(dot / (t_var * variance).sqrt())
    };

    let mut scores = vec![f64::NEG_INFINITY; sw * sw];
    let mut best_ix = 0_isize;
    let mut best_iy = 0_isize;
    let mut best_score = f64::NEG_INFINITY;

    let mut window = Vec::with_capacity(area);
    for sy in -search_radius..=search_radius {
        for sx in -search_radius..=search_radius {
            let rx0 = roi.x0 as isize + sx;
            let ry0 = roi.y0 as isize + sy;
            if rx0 < 0
                || ry0 < 0
                || (rx0 as usize + roi.width) > search_frame.width
                || (ry0 as usize + roi.height) > search_frame.height
            {
                continue;
            }
            window.clear();
            for py in 0..roi.height {
                for px in 0..roi.width {
                    window.push(search_frame.luma(rx0 as usize + px, ry0 as usize + py));
                }
            }
            let Some(ncc) = correlate(&mut window) else {
                continue;
            };
            let grid_idx = ((sy + search_radius) as usize) * sw + (sx + search_radius) as usize;
            scores[grid_idx] = ncc;
            if ncc > best_score {
                best_score = ncc;
                best_ix = sx;
                best_iy = sy;
            }
        }
    }

    if !best_score.is_finite() {
        return None;
    }

    // 1D parabolic sub-pixel refinement around the integer peak
    let gx = (best_ix + search_radius) as usize;
    let gy = (best_iy + search_radius) as usize;
    let sub_x = if gx > 0 && gx + 1 < sw {
        let a = scores[gy * sw + gx - 1];
        let b = scores[gy * sw + gx];
        let c = scores[gy * sw + gx + 1];
        if a.is_finite() && c.is_finite() {
            let denom = 2.0 * (a - 2.0 * b + c);
            if denom.abs() > 1e-12 { ((a - c) / denom).clamp(-0.5, 0.5) } else { 0.0 }
        } else {
            0.0
        }
    } else {
        0.0
    };
    let sub_y = if gy > 0 && gy + 1 < sw {
        let a = scores[(gy - 1) * sw + gx];
        let b = scores[gy * sw + gx];
        let c = scores[(gy + 1) * sw + gx];
        if a.is_finite() && c.is_finite() {
            let denom = 2.0 * (a - 2.0 * b + c);
            if denom.abs() > 1e-12 { ((a - c) / denom).clamp(-0.5, 0.5) } else { 0.0 }
        } else {
            0.0
        }
    } else {
        0.0
    };

    // Compute true sub-pixel NCC score at refined (dx, dy)
    let rx = roi.x0 as f64 + best_ix as f64 + sub_x;
    let ry = roi.y0 as f64 + best_iy as f64 + sub_y;
    window.clear();
    for py in 0..roi.height {
        for px in 0..roi.width {
            let p = search_frame.sample_bilinear(rx + px as f64, ry + py as f64);
            let l = 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]);
            window.push(l);
        }
    }
    let refined_score = correlate(&mut window).unwrap_or(best_score);

    // Report the score and position of the same candidate, including at exact matches.
    if refined_score <= best_score {
        return Some(TrackMatch {
            dx: best_ix as f64,
            dy: best_iy as f64,
            score: best_score.clamp(-1.0, 1.0),
        });
    }
    Some(TrackMatch {
        dx: best_ix as f64 + sub_x,
        dy: best_iy as f64 + sub_y,
        score: refined_score.clamp(-1.0, 1.0),
    })
}
