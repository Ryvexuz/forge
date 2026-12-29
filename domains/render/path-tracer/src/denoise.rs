//! Edge-aware joint à-trous denoiser using noisy radiance + normal/albedo AOVs only.

use crate::integrator::RenderOutput;
use crate::math::Vec3;
use mediaio::denoise::DenoiseError;
use threads::prelude::*;

const KERNEL: [f64; 5] = [1.0 / 16.0, 1.0 / 4.0, 3.0 / 8.0, 1.0 / 4.0, 1.0 / 16.0];

/// Applies a 3-pass joint cross-bilateral à-trous filter (`step = 1, 2, 4`) guided by normal & albedo AOVs.
#[must_use]
pub fn denoise_atrous(output: &RenderOutput, sigma_color: f64, sigma_normal: f64, sigma_albedo: f64) -> Vec<Vec3> {
    let w = output.width as usize;
    let h = output.height as usize;
    if w == 0 || h == 0 {
        return output.radiance.clone();
    }
    let mut cur = output.radiance.clone();
    let mut next = vec![Vec3::ZERO; cur.len()];
    let inv_sc2 = 1.0 / (sigma_color * sigma_color).max(1e-8);
    let inv_sn2 = 1.0 / (sigma_normal * sigma_normal).max(1e-8);
    let inv_sa2 = 1.0 / (sigma_albedo * sigma_albedo).max(1e-8);
    let normal = &output.normal;
    let albedo = &output.albedo;

    threads::Pool::shared().run(|| {
        for pass in 0..3 {
            let step = 1_isize << pass;
            let phi_c = inv_sc2 * (1.0 / f64::from(1_u32 << pass));
            let cur_ref: &[Vec3] = &cur;
            next.par_chunks_mut(w).enumerate().for_each(|(y, out_row)| {
                let mut sy_idx = [0_usize; 5];
                for (ky, slot) in sy_idx.iter_mut().enumerate() {
                    let dy = (ky as isize - 2) * step;
                    *slot = ((y as isize) + dy).clamp(0, (h as isize) - 1) as usize * w;
                }
                let row_off = y * w;
                for (x, out_px) in out_row.iter_mut().enumerate() {
                    let idx = row_off + x;
                    let c0 = cur_ref[idx];
                    let n0 = normal[idx];
                    let a0 = albedo[idx];
                    let mut sum = Vec3::ZERO;
                    let mut wsum = 0.0_f64;

                    let mut sx_idx = [0_usize; 5];
                    for (kx, slot) in sx_idx.iter_mut().enumerate() {
                        let dx = (kx as isize - 2) * step;
                        *slot = ((x as isize) + dx).clamp(0, (w as isize) - 1) as usize;
                    }

                    for (ky, &wy) in KERNEL.iter().enumerate() {
                        let sy_off = sy_idx[ky];
                        for (kx, &wx) in KERNEL.iter().enumerate() {
                            let sidx = sy_off + sx_idx[kx];
                            let cs = cur_ref[sidx];
                            let dc = cs - c0;
                            let dn = normal[sidx] - n0;
                            let da = albedo[sidx] - a0;

                            let wc = (-dc.length_sq() * phi_c).exp();
                            let wn = (-dn.length_sq() * inv_sn2).exp();
                            let wa = (-da.length_sq() * inv_sa2).exp();
                            let weight = wx * wy * wc * wn * wa;
                            sum += cs * weight;
                            wsum += weight;
                        }
                    }
                    *out_px = if wsum > 1e-12 { sum / wsum } else { c0 };
                }
            });
            std::mem::swap(&mut cur, &mut next);
        }
    });
    cur
}

fn haar_magnitude(raw: &[[f32; 4]], i: usize, stride: usize, channel: usize) -> f64 {
    let sample = |j: usize| f64::from(raw[j][channel]);
    ((sample(i) - sample(i + stride)) - (sample(i + 1) - sample(i + stride + 1))).abs() * 0.5
}

fn noise_variance(samples: &mut [f64]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    // Median |N(0,1)|. A unit-norm Haar stencil preserves white noise variance.
    const HALF_NORMAL_MEDIAN: f64 = 0.674_489_75;
    let n = samples.len();
    let (left, mid, _) = samples.select_nth_unstable_by(n / 2, f64::total_cmp);
    let median = if n.is_multiple_of(2) {
        (left.iter().copied().fold(0.0, f64::max) + *mid) * 0.5
    } else {
        *mid
    };
    (median / HALF_NORMAL_MEDIAN).powi(2)
}

/// Limits detail loss in an already denoised linear HDR frame, in place.
///
/// Supply the original beauty and its matching filtered output (e.g. from
/// [`crate::studio::denoise_hdr_joint_atrous`]). RGB must be finite and
/// nonnegative, alpha finite. Copies beauty alpha. Requires a full frame
/// at least 2 by 2. Rejects invalid input before modifying the output.
///
/// This optional pass trades some noise suppression for resolved lighting.
/// High-frequency textures can inflate the noise estimate and isolated
/// fireflies may return. The estimate assumes locally uncorrelated noise.
pub fn limit_hdr_denoise_residual(
    width: u32,
    height: u32,
    beauty: &[[f32; 4]],
    filtered: &mut [[f32; 4]],
) -> Result<(), DenoiseError> {
    limit_residual(width, height, beauty, filtered, false)
}

/// Like [`limit_hdr_denoise_residual`], but do not restore a peak more than
/// one stop brighter than both the filtered pixel and all eight raw neighbors.
/// Useful for isolated fireflies. This can suppress true one-pixel lights.
/// Leave this mode off when preserving those highlights is important.
pub fn limit_hdr_denoise_residual_reject_isolated_peaks(
    width: u32,
    height: u32,
    beauty: &[[f32; 4]],
    filtered: &mut [[f32; 4]],
) -> Result<(), DenoiseError> {
    limit_residual(width, height, beauty, filtered, true)
}

fn limit_residual(
    width: u32,
    height: u32,
    beauty: &[[f32; 4]],
    filtered: &mut [[f32; 4]],
    reject_isolated: bool,
) -> Result<(), DenoiseError> {
    let (w, h) = (width as usize, height as usize);
    if w < 2 || h < 2 || w.checked_mul(h) != Some(beauty.len()) || filtered.len() != beauty.len() {
        return Err(DenoiseError::InvalidInput(format!(
            "expected matching full frames of at least 2x2, got {w}x{h} with {} and {} pixels",
            beauty.len(),
            filtered.len()
        )));
    }
    if beauty
        .iter()
        .chain(filtered.iter())
        .any(|p| !p[3].is_finite() || p[..3].iter().any(|v| !v.is_finite() || *v < 0.0))
    {
        return Err(DenoiseError::InvalidInput(
            "expected finite RGBA with nonnegative linear radiance".into(),
        ));
    }

    // Estimate frame noise from 2x2 mixed differences. These cancel planar
    // gradients. Exclude fully black blocks so a dark background cannot
    // drive the entire estimate to zero. Reuse the allocation for residuals.
    let mut scratch = Vec::with_capacity(beauty.len());
    let mut frame_noise = 0.0;
    for c in 0..3 {
        scratch.clear();
        for y in 0..h - 1 {
            for x in 0..w - 1 {
                let i = y * w + x;
                if [i, i + 1, i + w, i + w + 1]
                    .iter()
                    .any(|&j| beauty[j][..3].iter().any(|&v| v > 0.0))
                {
                    scratch.push(haar_magnitude(beauty, i, w, c));
                }
            }
        }
        frame_noise += noise_variance(&mut scratch);
    }
    scratch.clear();
    for (a, b) in beauty.iter().zip(filtered.iter()) {
        scratch.push((0..3).map(|c| (f64::from(a[c]) - f64::from(b[c])).powi(2)).sum());
    }

    for (i, pixel) in filtered.iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        let mut energy = 0.0;
        let mut count = 0;
        let peak = |p: &[f32; 4]| p[0].max(p[1]).max(p[2]);
        let mut support = peak(pixel);
        for row in y.saturating_sub(1)..=(y + 1).min(h - 1) {
            for col in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                let j = row * w + col;
                if reject_isolated && j != i {
                    support = support.max(peak(&beauty[j]));
                }
                energy += scratch[j];
                count += 1;
            }
        }
        if reject_isolated && 0.5 * peak(&beauty[i]) > support {
            pixel[3] = beauty[i][3];
            continue;
        }
        energy /= f64::from(count);

        // Pool local 5x5 and frame estimates geometrically. This limits the
        // influence of sharp details on the local scale. Wiener shrinkage
        // retains a larger share of residuals with excess 3x3 energy.
        let mut local_noise = 0.0;
        for c in 0..3 {
            let mut values = [0.0; 16];
            let mut n = 0;
            for row in y.saturating_sub(2)..(y + 2).min(h - 1) {
                for col in x.saturating_sub(2)..(x + 2).min(w - 1) {
                    values[n] = haar_magnitude(beauty, row * w + col, w, c);
                    n += 1;
                }
            }
            local_noise += noise_variance(&mut values[..n]);
        }
        let noise = (frame_noise * local_noise).sqrt();
        let weight = if energy > noise { noise / energy } else { 1.0 };
        for (dst, &src) in pixel[..3].iter_mut().zip(&beauty[i]) {
            *dst = ((1.0 - weight) * f64::from(src) + weight * f64::from(*dst)) as f32;
        }
        pixel[3] = beauty[i][3];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{DenoiseError, limit_hdr_denoise_residual};

    #[test]
    fn residual_uses_shared_rgb_power_and_preserves_alpha() {
        // A single 2x2 block with red Haar coefficient 1, blue residual 2.
        // The same noise estimate applies to every clipped edge neighborhood.
        let mut raw = [[0.0, 1.0, 2.0, 0.25]; 4];
        raw[0][0] = 2.0;
        let mut out = raw;
        for p in &mut out {
            p[2] = 0.0;
            p[3] = 1.0;
        }
        limit_hdr_denoise_residual(2, 2, &raw, &mut out).unwrap();
        let blue = 2.0 - 0.5 / 0.674_489_75_f64.powi(2);
        for (i, p) in out.iter().enumerate() {
            assert!((f64::from(p[2]) - blue).abs() < 1e-6);
            assert_eq!(p[0], if i == 0 { 2.0 } else { 0.0 });
            assert_eq!((p[1], p[3]), (1.0, 0.25));
        }
    }

    #[test]
    fn protects_focused_light_while_reducing_flat_field_error() {
        let mut rng = foundation::rng::Rng::from_seed(1234);
        let mut raw = Vec::new();
        for y in 0..23 {
            for x in 0..31 {
                let light = if (10..=11).contains(&y) && (14..=16).contains(&x) {
                    3.0
                } else {
                    0.0
                };
                let noisy = 0.5 + 0.1 * (rng.next_f32_unit() - 0.5);
                raw.push([noisy + light, noisy, noisy + 0.5 * light, 1.0]);
            }
        }
        let guide = vec![[0.5, 0.5, 0.5, 1.0]; raw.len()];
        let normal = vec![[0.0, 0.0, 1.0, 1.0]; raw.len()];
        for guided in [false, true] {
            let (mut out, _) = crate::studio::denoise_hdr_joint_atrous(
                31,
                23,
                &raw,
                guided.then_some(&guide),
                guided.then_some(&normal),
                None,
            )
            .unwrap();
            let peak = 11 * 31 + 15;
            assert!(out[peak][0] < 3.0);
            limit_hdr_denoise_residual(31, 23, &raw, &mut out).unwrap();
            assert!((out[peak][0] - 3.5).abs() < 0.1);
            assert!((out[peak][2] - 2.0).abs() < 0.1);
            let flat_error =
                |image: &[[f32; 4]]| -> f32 { image[..31 * 7].iter().map(|p| (p[0] - 0.5).powi(2)).sum() };
            assert!(flat_error(&out) < flat_error(&raw) * 0.5);
        }
    }

    #[test]
    fn rejects_invalid_frames_before_writing() {
        let raw = [[1.0; 4]; 4];
        let mut out = [[0.5; 4]; 4];
        for (w, h) in [(0, 4), (1, 4), (3, 2), (u32::MAX, u32::MAX)] {
            assert!(matches!(
                limit_hdr_denoise_residual(w, h, &raw, &mut out),
                Err(DenoiseError::InvalidInput(_))
            ));
        }
        assert!(limit_hdr_denoise_residual(2, 2, &raw, &mut out[..3]).is_err());
        for v in [-0.01, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut bad = raw;
            bad[3][1] = v;
            assert!(limit_hdr_denoise_residual(2, 2, &bad, &mut out).is_err());
            assert!(limit_hdr_denoise_residual(2, 2, &raw, &mut bad).is_err());
        }
        assert_eq!(out, [[0.5; 4]; 4]);
    }

    #[test]
    fn isolated_outlier_rejection_keeps_supported_light_and_alpha() {
        let mut raw = [[0.5, 0.5, 0.5, 0.25]; 81];
        for index in [0, 40, 73, 74] {
            raw[index] = [8.0, 6.0, 4.0, 0.75];
        }
        let mut filtered = [[0.5, 0.5, 0.5, 1.0]; 81];
        let mut original = filtered;
        limit_hdr_denoise_residual(9, 9, &raw, &mut original).unwrap();
        assert_eq!(original[40], raw[40]);
        super::limit_hdr_denoise_residual_reject_isolated_peaks(9, 9, &raw, &mut filtered).unwrap();
        for index in [0, 40] {
            assert_eq!(filtered[index], [0.5, 0.5, 0.5, 0.75]);
        }
        for index in [73, 74] {
            assert_eq!(filtered[index], raw[index]);
        }
    }
}
