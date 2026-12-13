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
    let n = area as f64;
    let mut tmpl = Vec::with_capacity(roi.width * roi.height);
    let mut t_mean = 0.0_f64;
    for dy in 0..roi.height {
        for dx in 0..roi.width {
            let l = template_frame.luma(roi.x0 + dx, roi.y0 + dy);
            tmpl.push(l);
            t_mean += l;
        }
    }
    t_mean /= n;
    let t_var: f64 = tmpl.iter().map(|v| (v - t_mean) * (v - t_mean)).sum();
    if t_var <= 1e-12 {
        return None;
    }

    let mut scores = vec![f64::NEG_INFINITY; sw * sw];
    let mut best_ix = 0_isize;
    let mut best_iy = 0_isize;
    let mut best_score = f64::NEG_INFINITY;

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
            let mut s_vals = Vec::with_capacity(tmpl.len());
            let mut s_mean = 0.0_f64;
            for py in 0..roi.height {
                for px in 0..roi.width {
                    let l = search_frame.luma(rx0 as usize + px, ry0 as usize + py);
                    s_vals.push(l);
                    s_mean += l;
                }
            }
            s_mean /= n;
            let mut num = 0.0_f64;
            let mut s_var = 0.0_f64;
            for (tv, sv) in tmpl.iter().zip(s_vals.iter()) {
                let dt = *tv - t_mean;
                let ds = *sv - s_mean;
                num += dt * ds;
                s_var += ds * ds;
            }
            let denom = (t_var * s_var).sqrt();
            if denom <= 1e-12 {
                continue;
            }
            let ncc = num / denom;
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
    let mut r_vals = Vec::with_capacity(tmpl.len());
    let mut r_mean = 0.0_f64;
    for py in 0..roi.height {
        for px in 0..roi.width {
            let p = search_frame.sample_bilinear(rx + px as f64, ry + py as f64);
            let l = 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]);
            r_vals.push(l);
            r_mean += l;
        }
    }
    r_mean /= n;
    let mut num = 0.0_f64;
    let mut r_var = 0.0_f64;
    for (tv, rv) in tmpl.iter().zip(r_vals.iter()) {
        let dt = *tv - t_mean;
        let ds = *rv - r_mean;
        num += dt * ds;
        r_var += ds * ds;
    }
    let refined_score = {
        let denom = (t_var * r_var).sqrt();
        if denom > 1e-12 { num / denom } else { best_score }
    };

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
