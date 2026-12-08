//! Edge-aware joint à-trous denoiser using noisy radiance + normal/albedo AOVs only.

use crate::integrator::RenderOutput;
use crate::math::Vec3;

const KERNEL: [f64; 5] = [1.0 / 16.0, 1.0 / 4.0, 3.0 / 8.0, 1.0 / 4.0, 1.0 / 16.0];

/// Applies a 3-pass joint cross-bilateral à-trous filter (`step = 1, 2, 4`) guided by normal & albedo AOVs.
#[must_use]
pub fn denoise_atrous(output: &RenderOutput, sigma_color: f64, sigma_normal: f64, sigma_albedo: f64) -> Vec<Vec3> {
    let w = output.width as usize;
    let h = output.height as usize;
    let mut cur = output.radiance.clone();
    let mut next = vec![Vec3::ZERO; cur.len()];
    let inv_sc2 = 1.0 / (sigma_color * sigma_color).max(1e-8);
    let inv_sn2 = 1.0 / (sigma_normal * sigma_normal).max(1e-8);
    let inv_sa2 = 1.0 / (sigma_albedo * sigma_albedo).max(1e-8);

    for pass in 0..3 {
        let step = 1_isize << pass;
        let phi_c = inv_sc2 * (1.0 / f64::from(1_u32 << pass));
        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                let c0 = cur[idx];
                let n0 = output.normal[idx];
                let a0 = output.albedo[idx];
                let mut sum = Vec3::ZERO;
                let mut wsum = 0.0_f64;

                for (ky, &wy) in KERNEL.iter().enumerate() {
                    let dy = (ky as isize - 2) * step;
                    let sy = ((y as isize) + dy).clamp(0, (h as isize) - 1) as usize;
                    for (kx, &wx) in KERNEL.iter().enumerate() {
                        let dx = (kx as isize - 2) * step;
                        let sx = ((x as isize) + dx).clamp(0, (w as isize) - 1) as usize;
                        let sidx = sy * w + sx;

                        let dc = cur[sidx] - c0;
                        let dn = output.normal[sidx] - n0;
                        let da = output.albedo[sidx] - a0;

                        let wc = (-dc.length_sq() * phi_c).exp();
                        let wn = (-dn.length_sq() * inv_sn2).exp();
                        let wa = (-da.length_sq() * inv_sa2).exp();
                        let weight = wx * wy * wc * wn * wa;
                        sum += cur[sidx] * weight;
                        wsum += weight;
                    }
                }
                next[idx] = if wsum > 1e-12 { sum / wsum } else { c0 };
            }
        }
        cur.copy_from_slice(&next);
    }
    cur
}
