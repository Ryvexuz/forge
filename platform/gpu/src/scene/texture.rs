//! Square textures and the generators for common natural surfaces.
use super::Vec3;
use noise::{cells, fbm, gradient, ridged, smooth};

/// A tiling surface: colour with height, and a normal with roughness and metalness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Texture {
    size: usize,
    /// sRGB colour, then linear height.
    pub(super) color: Vec<[u8; 4]>,
    /// Normal x and y, then roughness and metalness. All but the normal multiply the material.
    pub(super) detail: Vec<[u8; 4]>,
}

/// One texel of a generated surface.
#[derive(Clone, Copy, Debug)]
struct Texel {
    color: Vec3,
    height: f32,
    roughness: f32,
}

impl Texture {
    /// Wraps decoded images of `size` by `size` texels.
    ///
    /// `color` is sRGB with a height in alpha. `detail` holds the normal's x and y, roughness and
    /// metalness. The normal's y follows the texture's v, so flip the green channel of an
    /// OpenGL or glTF normal map. `None` when a length does not match or the size is not a power
    /// of two.
    #[must_use]
    pub fn new(size: usize, color: Vec<[u8; 4]>, detail: Vec<[u8; 4]>) -> Option<Self> {
        let fits =
            size.is_power_of_two() && color.len() == size * size && detail.len() == size * size;
        fits.then_some(Self {
            size,
            color,
            detail,
        })
    }

    #[must_use]
    pub const fn size(&self) -> usize {
        self.size
    }

    /// Its colour on the whole, in linear light.
    pub(super) fn mean(&self) -> Vec3 {
        super::bounce::mean(&super::Picture {
            width: self.size as u32,
            height: self.size as u32,
            rgba: self.color.as_flattened().to_vec(),
        })
    }

    /// Builds a texture from a height field. `depth` is the relief as a share of the tile width.
    fn generate(size: usize, depth: f32, texel: impl Fn(f32, f32) -> Texel) -> Self {
        let size = size.next_power_of_two();
        let at = |v: usize| (v as f32 + 0.5) / size as f32;
        let texels: Vec<Texel> = (0..size * size)
            .map(|i| texel(at(i % size), at(i / size)))
            .collect();
        let slope = 0.5 * depth * size as f32;
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let detail = (0..size * size)
            .map(|i| {
                let (x, y) = (i % size, i / size);
                let h = |x: usize, y: usize| texels[(y % size) * size + x % size].height;
                let dx = (h(x + size - 1, y) - h(x + 1, y)) * slope;
                let dy = (h(x, y + size - 1) - h(x, y + 1)) * slope;
                let scale = 0.5 / (dx * dx + dy * dy + 1.0).sqrt();
                [
                    byte(0.5 + dx * scale),
                    byte(0.5 + dy * scale),
                    byte(texels[i].roughness),
                    255,
                ]
            })
            .collect();
        let color = texels
            .iter()
            .map(|t| {
                let [r, g, b] = t.color.map(|c| byte(srgb_from_linear(c)));
                [r, g, b, byte(t.height)]
            })
            .collect();
        Self {
            size,
            color,
            detail,
        }
    }

    /// Matted turf: soft clumps under crossing fibres.
    #[must_use]
    pub fn turf(size: usize) -> Self {
        Self::generate(size, 0.020, |u, v| {
            let warp = 0.02 * fbm(u, v, 6, 2, 90);
            let clump = 0.5 + 0.55 * fbm(u, v, 7, 4, 1);
            let along = gradient((u + warp) * 96.0, v * 22.0, [96, 22], 11).abs();
            let across = gradient(u * 24.0, (v + warp) * 88.0, [24, 88], 12).abs();
            let height =
                (0.62 * clump + 0.26 * along.max(across) + 0.18 * fbm(u, v, 48, 2, 5) + 0.08)
                    .clamp(0.0, 1.0);
            Texel {
                color: [0.40 + 0.75 * height; 3],
                height,
                roughness: 1.0,
            }
        })
    }

    /// Fractured rock: blocks with worn faces.
    #[must_use]
    pub fn rock(size: usize) -> Self {
        Self::generate(size, 0.035, |u, v| {
            let (wu, wv) = (
                u + 0.035 * fbm(u, v, 5, 3, 31),
                v + 0.035 * fbm(u, v, 5, 3, 32),
            );
            let (edge, id) = cells(wu, wv, 7, 33);
            let (fine, chip) = cells(wu, wv, 23, 34);
            let block = smooth(0.0, 0.16, edge) * (0.7 + 0.3 * id);
            let facet = smooth(0.0, 0.25, fine) * (0.6 + 0.4 * chip);
            let height =
                (0.34 * block + 0.16 * facet + 0.52 * ridged(u, v, 4, 6, 35)).clamp(0.0, 1.0);
            Texel {
                color: [0.30 + 0.85 * height; 3],
                height,
                roughness: 1.0 - 0.18 * smooth(0.55, 0.9, height),
            }
        })
    }

    /// Wind-packed snow: low drifts with a fine grain.
    #[must_use]
    pub fn snow(size: usize) -> Self {
        Self::generate(size, 0.014, |u, v| {
            let drift = ridged(u + 0.05 * fbm(u, v, 3, 2, 51), v, 3, 3, 52);
            let grain = gradient(u * 128.0, v * 128.0, [128; 2], 53);
            let height =
                (0.25 + 0.55 * drift + 0.16 * fbm(u, v, 14, 3, 54) + 0.07 * grain).clamp(0.0, 1.0);
            Texel {
                color: [0.80, 0.83, 0.87].map(|c| c + (1.0 - c) * height),
                height,
                roughness: 1.0,
            }
        })
    }

    /// Plates parted by deep cracks: cooled lava, dried mud, old paving.
    #[must_use]
    pub fn cracked(size: usize) -> Self {
        Self::generate(size, 0.030, |u, v| {
            let (wu, wv) = (
                u + 0.045 * fbm(u, v, 6, 4, 71),
                v + 0.045 * fbm(u, v, 6, 4, 72),
            );
            let (edge, id) = cells(wu, wv, 6, 73);
            let (hair, _) = cells(wu, wv, 17, 74);
            let plate = smooth(0.0, 0.26, edge);
            let rough = 0.5 + 0.6 * fbm(u, v, 12, 5, 75);
            let height = (plate
                * (0.42 + 0.22 * id + 0.36 * rough)
                * (0.75 + 0.25 * smooth(0.0, 0.12, hair)))
            .clamp(0.0, 1.0);
            Texel {
                color: [0.35 + 0.80 * height; 3],
                height,
                roughness: 1.0 - 0.25 * smooth(0.5, 0.9, height),
            }
        })
    }

    /// Mip chains of both images, largest first.
    ///
    /// Colours are averaged as light. Roughness rises where averaging flattens the normals, so
    /// bumps too small to see still spread the highlight.
    pub(super) fn mips(&self) -> [Vec<Vec<[u8; 4]>>; 2] {
        let mut color = vec![self.color.clone()];
        let mut detail = vec![self.detail.clone()];
        let to_linear: Vec<f32> = (0..256)
            .map(|v| linear_from_srgb(v as f32 / 255.0))
            .collect();
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        // Full precision between levels, or rounding would pile up.
        let mut level: Vec<[f32; 8]> = self
            .color
            .iter()
            .zip(&self.detail)
            .map(|(c, d)| {
                let [x, y] = [d[0], d[1]].map(|v| f32::from(v) / 127.5 - 1.0);
                let z = (1.0 - x * x - y * y).max(0.0).sqrt();
                let rough = f32::from(d[2]) / 255.0;
                let [r, g, b] = [c[0], c[1], c[2]].map(|v| to_linear[v as usize]);
                [r, g, b, f32::from(c[3]) / 255.0, x, y, z, rough]
            })
            .collect();
        let mut metal: Vec<f32> = self
            .detail
            .iter()
            .map(|d| f32::from(d[3]) / 255.0)
            .collect();
        let mut size = self.size;
        while size > 1 {
            let half = size / 2;
            let quad = |i: usize| {
                let (x, y) = (i % half * 2, i / half * 2);
                [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| (y + dy) * size + x + dx)
            };
            metal = (0..half * half)
                .map(|i| quad(i).iter().map(|&j| metal[j]).sum::<f32>() * 0.25)
                .collect();
            level = (0..half * half)
                .map(|i| {
                    let q = quad(i);
                    std::array::from_fn(|k| q.iter().map(|&j| level[j][k]).sum::<f32>() * 0.25)
                })
                .collect();
            size = half;
            color.push(
                level
                    .iter()
                    .map(|t| {
                        let [r, g, b] = [t[0], t[1], t[2]].map(|c| byte(srgb_from_linear(c)));
                        [r, g, b, byte(t[3])]
                    })
                    .collect(),
            );
            detail.push(
                level
                    .iter()
                    .zip(&metal)
                    .map(|(t, &metal)| {
                        let len = (t[4] * t[4] + t[5] * t[5] + t[6] * t[6])
                            .sqrt()
                            .clamp(1e-3, 1.0);
                        // The spread of the normals, as extra variance in GGX alpha squared.
                        let spread = ((1.0 - len) / len).min(0.5);
                        let alpha = t[7] * t[7];
                        let rough = (alpha * alpha + spread).min(1.0).powf(0.25).max(t[7]);
                        [
                            byte(0.5 + 0.5 * t[4]),
                            byte(0.5 + 0.5 * t[5]),
                            byte(rough),
                            byte(metal),
                        ]
                    })
                    .collect(),
            );
        }
        [color, detail]
    }
}

pub(super) fn srgb_from_linear(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

pub(super) fn linear_from_srgb(c: f32) -> f32 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// `f32` to half precision, flushing denormals and clamping to the finite range.
pub(super) fn half(v: f32) -> u16 {
    let bits = v.abs().min(65504.0).to_bits();
    let sign = if v < 0.0 { 0x8000 } else { 0 };
    let exponent = (bits >> 23) as i32 - 112;
    if exponent <= 0 {
        return 0;
    }
    sign | ((exponent as u32) << 10 | (bits >> 13 & 0x3ff)) as u16
}

/// Repeatable noise for textures and terrain. The same arguments always give the same value.
pub mod noise {
    use std::f32::consts::FRAC_1_SQRT_2;

    fn hash(x: i32, y: i32, seed: u32) -> u32 {
        let mut n = (x as u32).wrapping_mul(0x8da6_b343)
            ^ (y as u32).wrapping_mul(0xd816_3841)
            ^ seed.wrapping_mul(0xcb1a_b31f);
        n = (n ^ (n >> 13)).wrapping_mul(0x5bd1_e995);
        n = (n ^ (n >> 15)).wrapping_mul(0x27d4_eb2f);
        n ^ (n >> 16)
    }

    fn fraction(h: u32) -> f32 {
        (h & 0xffff) as f32 / 65535.0
    }

    /// Smooth noise in about -1..=1 that repeats every `period` units along x and y.
    #[must_use]
    pub fn gradient(x: f32, y: f32, period: [i32; 2], seed: u32) -> f32 {
        let (fx, fy) = (x.floor(), y.floor());
        let (tx, ty) = (x - fx, y - fy);
        let (ix, iy) = (fx as i32, fy as i32);
        let corner = |dx: i32, dy: i32| {
            let h = hash(
                (ix + dx).rem_euclid(period[0]),
                (iy + dy).rem_euclid(period[1]),
                seed,
            );
            let (px, py) = (tx - dx as f32, ty - dy as f32);
            // Eight evenly spaced gradients.
            let (gx, gy) = [
                (1.0, 0.0),
                (FRAC_1_SQRT_2, FRAC_1_SQRT_2),
                (0.0, 1.0),
                (-FRAC_1_SQRT_2, FRAC_1_SQRT_2),
                (-1.0, 0.0),
                (-FRAC_1_SQRT_2, -FRAC_1_SQRT_2),
                (0.0, -1.0),
                (FRAC_1_SQRT_2, -FRAC_1_SQRT_2),
            ][(h & 7) as usize];
            gx * px + gy * py
        };
        let ease = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let (u, v) = (ease(tx), ease(ty));
        let near = corner(0, 0) * (1.0 - u) + corner(1, 0) * u;
        let far = corner(0, 1) * (1.0 - u) + corner(1, 1) * u;
        (near * (1.0 - v) + far * v) * 1.5
    }

    /// Several octaves of [`gradient`] noise over a unit square that tiles.
    #[must_use]
    pub fn fbm(u: f32, v: f32, period: i32, octaves: u32, seed: u32) -> f32 {
        let (mut sum, mut amp, mut p) = (0.0, 0.5, period);
        for octave in 0..octaves {
            sum += amp * gradient(u * p as f32, v * p as f32, [p; 2], seed + octave);
            amp *= 0.5;
            p *= 2;
        }
        sum
    }

    /// Sharp crests in 0..=1, tiling like [`fbm`].
    #[must_use]
    pub fn ridged(u: f32, v: f32, period: i32, octaves: u32, seed: u32) -> f32 {
        let (mut sum, mut amp, mut p) = (0.0, 0.5, period);
        for octave in 0..octaves {
            let n = 1.0 - gradient(u * p as f32, v * p as f32, [p; 2], seed + octave).abs();
            sum += amp * n * n;
            amp *= 0.5;
            p *= 2;
        }
        sum
    }

    /// Distance to the nearest cell border, and a random value for the cell.
    #[must_use]
    pub fn cells(u: f32, v: f32, period: i32, seed: u32) -> (f32, f32) {
        let (x, y) = (u * period as f32, v * period as f32);
        let (ix, iy) = (x.floor() as i32, y.floor() as i32);
        let (mut first, mut second, mut id) = (9.0_f32, 9.0_f32, 0.0);
        for cy in iy - 1..=iy + 1 {
            for cx in ix - 1..=ix + 1 {
                let h = hash(cx.rem_euclid(period), cy.rem_euclid(period), seed);
                let dx = cx as f32 + 0.1 + 0.8 * fraction(h) - x;
                let dy = cy as f32 + 0.1 + 0.8 * fraction(h >> 16) - y;
                let d = dx.hypot(dy);
                if d < first {
                    (second, first, id) = (first, d, fraction(h.rotate_left(9)));
                } else if d < second {
                    second = d;
                }
            }
        }
        (second - first, id)
    }

    pub(super) fn smooth(lo: f32, hi: f32, v: f32) -> f32 {
        let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_tiles() {
        for (x, y) in [(0.3, 5.7), (7.99, 0.01), (3.5, 3.5)] {
            let a = gradient(x, y, [8, 4], 3);
            assert!((a - gradient(x + 8.0, y - 4.0, [8, 4], 3)).abs() < 1e-4);
        }
    }

    #[test]
    fn half_floats_have_the_right_bits() {
        for (v, bits) in [
            (0.0, 0),
            (1.0, 0x3c00),
            (0.5, 0x3800),
            (-2.0, 0xc000),
            (1e9, 0x7bff),
        ] {
            assert_eq!(half(v), bits, "{v}");
        }
    }

    #[test]
    fn mips_average_light_and_turn_lost_bumps_into_roughness() {
        let checker = |a: [u8; 4], b: [u8; 4]| {
            (0..4).map(move |i| if (i % 2) ^ (i / 2) == 0 { a } else { b })
        };
        let color = checker([0, 0, 0, 0], [255; 4]).collect();
        let detail = checker([20, 128, 60, 255], [236, 128, 60, 255]).collect();
        let [color, detail] = Texture::new(2, color, detail).unwrap().mips();
        // Half the light of white is 188 in sRGB, not 128.
        assert_eq!(color[1][0], [188, 188, 188, 128]);
        assert!(detail[1][0][2] > 180, "{:?}", detail[1]);
        assert_eq!(detail[1][0][3], 255);

        let flat = Texture::new(2, vec![[9; 4]; 4], vec![[128, 128, 60, 0]; 4]).unwrap();
        assert_eq!(flat.mips()[1][1][0], [128, 128, 60, 0]);
        assert!(Texture::new(3, vec![[0; 4]; 9], vec![[0; 4]; 9]).is_none());
    }
}
