//! Art-directed atmosphere for the CPU renderer.
//!
//! Colour depends only on the world-space view direction, so the horizon, clouds
//! and sun hold still while the camera turns or moves. Distant geometry fades into
//! that same function, which hides the edge of the terrain slab.
//!
//! The atmosphere is smooth, so it is evaluated on a coarse screen lattice and
//! interpolated in fixed point. Only the small box around the sun is shaded per pixel.
use super::{BiomeTheme, CamBasis, dot3, norm3};

/// Angular radii in radians. The disc is larger than life to read at 720p.
const SUN_RADIUS: f32 = 0.0227;
const CORONA_RADIUS: f32 = 0.105;
/// Haze leaves the play space around the runner clear.
const HAZE_START_M: f32 = 24.0;
const HAZE_RANGE_M: f32 = 45.0;
const HAZE_MAX: f32 = 0.9;
/// Fractional bits of the interpolated colour channels.
const FIXED_ONE: f32 = 65536.0;

/// One frame's atmosphere. Colours are display-space 0..=255.
pub(super) struct Sky {
    sun: [f32; 3],
    zenith: [f32; 3],
    horizon: [f32; 3],
    haze: [f32; 3],
    deep: [f32; 3],
    glow: [f32; 3],
    cloud: [f32; 3],
}

impl Sky {
    pub(super) fn new(theme: &BiomeTheme, sun_dir: [f32; 3]) -> Self {
        Self {
            sun: sun_dir,
            zenith: theme.sky_top,
            horizon: theme.sky_horizon,
            haze: theme.fog_color.map(|v| v * 255.0),
            deep: theme.sky_deep,
            glow: theme.sky_glow,
            cloud: theme.cloud_color,
        }
    }

    /// Cloudless atmosphere along a unit direction, plus the broad forward-scatter
    /// weight shared with the clouds.
    fn air(&self, dir: [f32; 3]) -> ([f32; 3], f32) {
        let y = dir[1];
        let mu = dot3(dir, self.sun);
        // The haze band has zero slope at the horizon, so the change of base
        // colour underneath it cannot show as a line.
        let r = y * if y >= 0.0 { 9.0 } else { 2.6 };
        let band = 1.0 / (1.0 + r * r);
        let band = band * band;
        let base = if y >= 0.0 {
            let thin = 1.0 - y;
            mix(self.zenith, self.horizon, thin * thin * thin)
        } else {
            self.deep
        };
        let half = 0.5 + 0.5 * mu;
        let scatter = half * half * half * half;
        let m2 = mu.max(0.0) * mu.max(0.0);
        let m8 = m2 * m2 * m2 * m2;
        let m16 = m8 * m8;
        let m64 = m16 * m16 * m16 * m16;
        let warm = scatter * (0.20 + 0.45 * band) + 0.20 * m8 + 0.30 * m64;
        let col = mix(mix(base, self.haze, band), self.glow, warm.min(1.0));
        (col, scatter)
    }

    /// Everything but the sun disc along a unit direction.
    fn radiance(&self, dir: [f32; 3]) -> [f32; 3] {
        let (col, scatter) = self.air(dir);
        let fade = smooth(0.03, 0.18, dir[1]);
        if fade <= 0.0 {
            return col;
        }
        // Thin streaks on a curved shell: the offset bounds foreshortening near
        // the horizon, where a flat plane would alias.
        let k = 1.0 / (dir[1] + 0.18);
        let (x, z) = (dir[0] * k * 0.6, dir[2] * k * 1.2);
        let n = 0.65 * noise(x, z) + 0.35 * noise(x * 2.1 + 17.3, z * 2.1 + 5.9);
        let cover = 0.5 * smooth(0.42, 0.78, n) * fade;
        mix(col, mix(self.cloud, self.glow, 0.5 * scatter), cover)
    }

    /// Ambient fill: a neutral base tinted by sky above and haze below.
    pub(super) fn ambient(&self, normal_y: f32) -> [f32; 3] {
        let up = 0.5 + 0.5 * normal_y.clamp(-1.0, 1.0);
        let fill = mix(self.haze.map(|v| v * 0.6), self.horizon, up);
        let base = [0.045, 0.060, 0.085];
        std::array::from_fn(|k| base[k] + fill[k] * (0.09 / 255.0))
    }

    /// Fade a lit 0..=1 colour into the sky behind it.
    pub(super) fn apply_haze(&self, col: [f32; 3], pos: [f32; 3], eye: [f32; 3]) -> [f32; 3] {
        let rel = [pos[0] - eye[0], pos[1] - eye[1], pos[2] - eye[2]];
        let dist = dot3(rel, rel).sqrt();
        if dist <= HAZE_START_M {
            return col;
        }
        let (air, _) = self.air(rel.map(|v| v / dist));
        mix(col, air.map(|v| v / 255.0), haze_amount(dist, pos[1]))
    }

    pub(super) fn render(&self, buf: &mut [u8], w: usize, h: usize, cam: &CamBasis, depth: &[f32]) {
        if w == 0 || h == 0 {
            return;
        }
        self.fill(buf, w, h, cam, depth);
        self.draw_sun(buf, w, h, cam, depth);
    }

    fn fill(&self, buf: &mut [u8], w: usize, h: usize, cam: &CamBasis, depth: &[f32]) {
        // Keep the lattice's angular size steady in small previews. Rows are
        // finer because the horizon band is mostly a vertical gradient.
        let cell_w = (h / 45).clamp(2, 16);
        let cell_h = (h / 180).clamp(1, 4);
        let points = w.div_ceil(cell_w) + 1;
        let sample = |line: &mut Vec<[f32; 3]>, py: usize| {
            line.clear();
            line.extend((0..points).map(|i| {
                self.radiance(pixel_dir(cam, i * cell_w, py))
                    .map(|v| v.clamp(0.0, 255.0) * FIXED_ONE)
            }));
        };
        let mut top = Vec::with_capacity(points);
        let mut bottom = Vec::with_capacity(points);
        let mut line: Vec<[i32; 3]> = Vec::with_capacity(points);
        let mut sampled = None;

        for (py, row) in buf.chunks_exact_mut(w * 4).take(h).enumerate() {
            let z = &depth[py * w..(py + 1) * w];
            if !z.contains(&0.) {
                continue;
            }
            let sub = py % cell_h;
            let base = py - sub;
            if sampled != Some(base) {
                // Resume on the original lattice after fully occluded rows.
                if sampled == base.checked_sub(cell_h) && sampled.is_some() {
                    std::mem::swap(&mut top, &mut bottom);
                } else {
                    sample(&mut top, base);
                }
                sample(&mut bottom, base + cell_h);
                sampled = Some(base);
            }
            let t = sub as f32 / cell_h as f32;
            line.clear();
            line.extend(
                top.iter()
                    .zip(&bottom)
                    .map(|(&a, &b)| mix(a, b, t).map(|v| v as i32)),
            );
            for ((span, ends), mask) in row
                .chunks_mut(cell_w * 4)
                .zip(line.windows(2))
                .zip(z.chunks(cell_w))
            {
                let mut c = ends[0];
                // Truncating division keeps every step between the two ends, and
                // dither stays below one level, so a channel cannot overflow.
                let step: [i32; 3] =
                    std::array::from_fn(|k| (ends[1][k] - ends[0][k]) / cell_w as i32);
                for (i, px) in span.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    // cell_w need not be a multiple of four, but the pattern only
                    // has to be fixed on screen, not continuous between spans.
                    let d = DITHER[py & 3][i & 3];
                    if mask[i] == 0. {
                        *px = [
                            ((c[2] + d) >> 16) as u8,
                            ((c[1] + d) >> 16) as u8,
                            ((c[0] + d) >> 16) as u8,
                            255,
                        ];
                    }
                    c = std::array::from_fn(|k| c[k] + step[k]);
                }
            }
        }
    }

    /// Disc and inner corona, measured as angles so they keep their size and
    /// shape on the sky wherever they fall in the frame.
    fn draw_sun(&self, buf: &mut [u8], w: usize, h: usize, cam: &CamBasis, depth: &[f32]) {
        let sun = [
            dot3(self.sun, cam.right),
            dot3(self.sun, cam.up),
            dot3(self.sun, cam.forward),
        ];
        let (Some((x0, x1)), Some((y0, y1))) = (
            cone_extent(sun[0], sun[2], cam.cx, cam.proj_scale, w),
            cone_extent(-sun[1], sun[2], cam.cy, cam.proj_scale, h),
        ) else {
            return;
        };
        let core = mix(self.glow, [255.0; 3], 0.75);
        let corona = chord(CORONA_RADIUS);
        let corona_sq = corona * corona;
        let disc = chord(SUN_RADIUS);
        // About one and a half pixels of edge softening.
        let sharpness = cam.proj_scale / 1.5;
        for py in y0..y1 {
            let v = (cam.cy - (py as f32 + 0.5)) / cam.proj_scale;
            for px in x0..x1 {
                if depth[py * w + px] != 0. {
                    continue;
                }
                let u = (px as f32 + 0.5 - cam.cx) / cam.proj_scale;
                let inv = 1.0 / (u * u + v * v + 1.0).sqrt();
                let d = [u * inv - sun[0], v * inv - sun[1], inv - sun[2]];
                let dist_sq = dot3(d, d);
                if dist_sq >= corona_sq {
                    continue;
                }
                let fall = 1.0 - dist_sq / corona_sq;
                let halo = 0.55 * fall * fall;
                let body = ((disc - dist_sq.sqrt()) * sharpness + 0.5).clamp(0.0, 1.0);
                let k = halo + (1.0 - halo) * body;
                let dither = DITHER[py & 3][px & 3] as f32 / FIXED_ONE;
                let off = (py * w + px) * 4;
                for (value, target) in buf[off..off + 3]
                    .iter_mut()
                    .zip([core[2], core[1], core[0]])
                {
                    let old = f32::from(*value);
                    *value = (old + (target - old) * k + dither) as u8;
                }
            }
        }
    }
}

/// 4x4 ordered dither in fixed point, centred within each of its 16 steps.
const DITHER: [[i32; 4]; 4] = [
    [2048, 34816, 10240, 43008],
    [51200, 18432, 59392, 26624],
    [14336, 47104, 6144, 38912],
    [63488, 30720, 55296, 22528],
];

/// Smooth onset, then saturation. Peaks stand slightly clear of valley haze.
fn haze_amount(dist: f32, height: f32) -> f32 {
    let x = (dist - HAZE_START_M).max(0.0) / HAZE_RANGE_M;
    let x = x * x;
    HAZE_MAX * x / (1.0 + x) / (1.0 + 0.035 * height.max(0.0))
}

/// World direction through the centre of a pixel.
fn pixel_dir(cam: &CamBasis, px: usize, py: usize) -> [f32; 3] {
    let u = (px as f32 + 0.5 - cam.cx) / cam.proj_scale;
    let v = (cam.cy - (py as f32 + 0.5)) / cam.proj_scale;
    norm3(
        std::array::from_fn(|k| cam.forward[k] + cam.right[k] * u + cam.up[k] * v),
        cam.forward,
    )
}

/// Pixel range along one screen axis covered by the corona cone, or `None` when
/// it lies wholly behind the camera on that axis.
fn cone_extent(
    axis: f32,
    depth: f32,
    centre: f32,
    scale: f32,
    limit: usize,
) -> Option<(usize, usize)> {
    use std::f32::consts::FRAC_PI_2;
    let flat = axis.hypot(depth);
    let radius = CORONA_RADIUS.sin();
    if flat <= radius {
        return Some((0, limit));
    }
    let angle = axis.atan2(depth);
    let spread = (radius / flat).asin();
    let (lo, hi) = (angle - spread, angle + spread);
    if lo >= FRAC_PI_2 || hi <= -FRAC_PI_2 {
        return None;
    }
    let start = if lo <= -FRAC_PI_2 {
        0.0
    } else {
        (centre + lo.tan() * scale).floor()
    };
    let end = if hi >= FRAC_PI_2 {
        limit as f32
    } else {
        (centre + hi.tan() * scale).ceil()
    };
    let end = end.clamp(0.0, limit as f32) as usize;
    let start = start.max(0.0) as usize;
    (start < end).then_some((start, end))
}

/// Distance between two unit vectors separated by `angle`.
fn chord(angle: f32) -> f32 {
    2.0 * (angle * 0.5).sin()
}

#[inline]
fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}

#[inline]
fn smooth(lo: f32, hi: f32, v: f32) -> f32 {
    let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Value noise in 0..=1 with one feature per unit.
fn noise(x: f32, z: f32) -> f32 {
    let (fx, fz) = (x.floor(), z.floor());
    let (u, v) = (smooth(0.0, 1.0, x - fx), smooth(0.0, 1.0, z - fz));
    let (ix, iz) = (fx as i32, fz as i32);
    let near = hash(ix, iz) * (1.0 - u) + hash(ix + 1, iz) * u;
    let far = hash(ix, iz + 1) * (1.0 - u) + hash(ix + 1, iz + 1) * u;
    near * (1.0 - v) + far * v
}

fn hash(x: i32, z: i32) -> f32 {
    let n = (x as u32).wrapping_mul(0x8da6_b343) ^ (z as u32).wrapping_mul(0xd816_3841);
    let n = (n ^ (n >> 13)).wrapping_mul(0x5bd1_e995);
    ((n ^ (n >> 15)) & 0xffff) as f32 / 65535.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use adaptive_geom::CameraView;
    use live_link::level::LevelBiome;

    const BIOMES: [LevelBiome; 3] = [LevelBiome::Alpine, LevelBiome::Forest, LevelBiome::Volcanic];

    fn sun_dir() -> [f32; 3] {
        norm3([0.45, 0.85, 0.30], [0.0, 1.0, 0.0])
    }

    fn sky(biome: LevelBiome) -> Sky {
        Sky::new(&BiomeTheme::from_biome(biome), sun_dir())
    }

    fn towards(yaw: f32, pitch: f32) -> [f32; 3] {
        let (sy, cy) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        [sy * cp, sp, -cy * cp]
    }

    fn camera(eye: [f32; 3], forward: [f32; 3], w: usize, h: usize) -> CamBasis {
        let view = CameraView {
            eye,
            forward,
            fov_y_rad: 60.0_f32.to_radians(),
            viewport_w: w as u32,
            viewport_h: h as u32,
            enable_frustum: true,
            enable_backface: false,
        };
        CamBasis::from_camera(&view, w, h)
    }

    fn rendered(sky: &Sky, cam: &CamBasis, w: usize, h: usize) -> Vec<u8> {
        let mut buf = vec![0; w * h * 4];
        sky.render(&mut buf, w, h, cam, &vec![0.; w * h]);
        buf
    }

    fn rgb(buf: &[u8], w: usize, x: usize, y: usize) -> [f32; 3] {
        let i = (y * w + x) * 4;
        [buf[i + 2], buf[i + 1], buf[i]].map(f32::from)
    }

    fn worst(a: [f32; 3], b: [f32; 3]) -> f32 {
        (0..3).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max)
    }

    fn angle(a: [f32; 3], b: [f32; 3]) -> f32 {
        let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        2.0 * (dot3(d, d).sqrt() * 0.5).asin()
    }

    #[test]
    fn sky_stays_fixed_in_the_world_as_the_camera_turns_and_moves() {
        const W: usize = 1280;
        const H: usize = 720;
        for biome in BIOMES {
            let sky = sky(biome);
            let a = camera([0.0, 5.0, 0.0], towards(0.0, 0.05), W, H);
            let b = camera([0.0, 5.0, 0.0], towards(0.35, -0.12), W, H);
            let moved = camera([30.0, 9.0, -20.0], towards(0.0, 0.05), W, H);
            let frame_a = rendered(&sky, &a, W, H);
            let frame_b = rendered(&sky, &b, W, H);
            assert!(
                frame_a == rendered(&sky, &moved, W, H),
                "{biome:?} parallax"
            );

            let mut shared = 0;
            for y in (0..H).step_by(9) {
                for x in (0..W).step_by(13) {
                    let dir = pixel_dir(&a, x, y);
                    let c = [dot3(dir, b.right), dot3(dir, b.up), dot3(dir, b.forward)];
                    if c[2] <= 0.05 {
                        continue;
                    }
                    let (bx, by, _) = b.project_cam(c);
                    if bx < 0.0 || by < 0.0 || bx >= W as f32 || by >= H as f32 {
                        continue;
                    }
                    shared += 1;
                    let there = rgb(&frame_b, W, bx as usize, by as usize);
                    let error = worst(rgb(&frame_a, W, x, y), there);
                    assert!(error <= 6.0, "{biome:?} {dir:?} differs by {error}");
                }
            }
            assert!(shared > 2000, "views barely overlap: {shared}");
        }
    }

    #[test]
    fn interpolated_sky_matches_direct_evaluation_at_every_preview_size() {
        for (w, h) in [(1280, 720), (640, 360), (320, 180)] {
            for biome in BIOMES {
                let sky = sky(biome);
                for (yaw, pitch) in [(0.0, -0.1), (2.16, 0.25), (2.0, 0.5)] {
                    let cam = camera([0.0; 3], towards(yaw, pitch), w, h);
                    let mut buf = vec![0; w * h * 4];
                    sky.fill(&mut buf, w, h, &cam, &vec![0.; w * h]);
                    for y in (0..h).step_by(3) {
                        for x in (0..w).step_by(7) {
                            let exact = sky.radiance(pixel_dir(&cam, x, y));
                            let error = worst(rgb(&buf, w, x, y), exact);
                            assert!(error <= 4.0, "{biome:?} {w}x{h} ({x},{y}): {error}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sun_keeps_its_angular_size_across_the_frame() {
        const W: usize = 1280;
        const H: usize = 720;
        let sky = sky(LevelBiome::Alpine);
        let core = mix(sky.glow, [255.0; 3], 0.75);
        let yaw = sun_dir()[0].atan2(-sun_dir()[2]);
        let pitch = sun_dir()[1].asin();
        // Centred, towards a corner, and partly outside the top edge.
        for (dyaw, dpitch) in [(0.0, 0.0), (0.6, -0.3), (0.0, -0.52)] {
            let cam = camera([0.0; 3], towards(yaw + dyaw, pitch + dpitch), W, H);
            let mut air = vec![0; W * H * 4];
            sky.fill(&mut air, W, H, &cam, &vec![0.; W * H]);
            let full = rendered(&sky, &cam, W, H);
            let edge = 2.0 / cam.proj_scale;
            let (mut inside, mut halo) = (0, 0);
            for y in 0..H {
                for x in 0..W {
                    let off = angle(pixel_dir(&cam, x, y), sky.sun);
                    let (before, after) = (rgb(&air, W, x, y), rgb(&full, W, x, y));
                    if off < SUN_RADIUS - edge {
                        inside += 1;
                        assert!(worst(after, core) <= 1.0, "hole in the disc at ({x},{y})");
                    } else if off > SUN_RADIUS + edge && off < CORONA_RADIUS * 0.5 {
                        halo += 1;
                        assert!(after[2] > before[2], "gap in the corona at ({x},{y})");
                        assert!(worst(after, core) > 10.0, "disc too large at ({x},{y})");
                    } else if off > CORONA_RADIUS + edge {
                        assert_eq!(before, after, "sun leaked to ({x},{y})");
                    }
                }
            }
            assert!(inside > 100 && halo > 100, "sun missing: {inside} {halo}");
        }
        // A camera facing away must not show a mirrored sun.
        let away = camera([0.0; 3], sun_dir().map(|v| -v), W, H);
        let mut air = vec![0; W * H * 4];
        sky.fill(&mut air, W, H, &away, &vec![0.; W * H]);
        assert!(air == rendered(&sky, &away, W, H));
    }

    #[test]
    fn distant_ground_dissolves_into_the_sky_behind_it() {
        let eye = [3.0_f32, 0.0, -7.0];
        for biome in BIOMES {
            let sky = sky(biome);
            for i in 0..16 {
                for y in [-0.10_f32, -0.04, 0.0] {
                    let dir = towards(i as f32 * std::f32::consts::TAU / 16.0, y);
                    let behind = sky.radiance(dir).map(|v| v / 255.0);
                    let hazed = |dist: f32| {
                        let pos = std::array::from_fn(|k| eye[k] + dir[k] * dist);
                        sky.apply_haze([0.0; 3], pos, eye)
                    };
                    assert_eq!(hazed(HAZE_START_M - 1.0), [0.0; 3], "play space is hazy");
                    let gaps = [30.0, 60.0, 100.0, 400.0].map(|d| worst(hazed(d), behind));
                    assert!(gaps.is_sorted_by(|a, b| a > b), "{biome:?} {gaps:?}");
                    assert!(gaps[3] < 0.13, "{biome:?} seam {gaps:?}");
                }
            }
        }
        assert!(haze_amount(80.0, 10.0) < haze_amount(80.0, 0.0));
    }

    #[test]
    fn horizon_is_seamless_and_each_biome_has_its_own_palette() {
        let luma = |c: [f32; 3]| 0.21 * c[0] + 0.72 * c[1] + 0.07 * c[2];
        let mut horizons = Vec::new();
        for biome in BIOMES {
            let sky = sky(biome);
            let at = |pitch: f32| sky.radiance(towards(0.4, pitch));
            assert!(worst(at(-0.001), at(0.001)) < 0.5, "{biome:?} horizon line");
            assert!(luma(at(0.0)) > luma(at(1.2)) + 20.0, "{biome:?} zenith");
            assert!(luma(at(0.0)) > luma(at(-1.2)) + 20.0, "{biome:?} depth");
            // The horizon warms towards the sun's side.
            let sunward = sky.radiance(towards(sun_dir()[0].atan2(-sun_dir()[2]), 0.0));
            let opposite = sky.radiance(towards((-sun_dir()[0]).atan2(sun_dir()[2]), 0.0));
            assert!(sunward[0] - sunward[2] > opposite[0] - opposite[2]);
            horizons.push(at(0.0));
        }
        for (i, j) in [(0, 1), (1, 2), (0, 2)] {
            assert!(worst(horizons[i], horizons[j]) > 25.0, "biomes {i} and {j}");
        }
    }

    #[test]
    fn occluded_rows_and_partial_sun_match_background_compositing() {
        let (w, h) = (341, 725);
        let cam = camera([0.; 3], sun_dir(), w, h);
        let sky = sky(LevelBiome::Alpine);
        let reference = rendered(&sky, &cam, w, h);
        let mut depth = vec![1.; w * h];
        for (i, z) in depth.iter_mut().enumerate() {
            if (i / w) % 19 < 7 && i % 3 != 0 {
                *z = 0.;
            }
        }
        let mut buf = vec![19; w * h * 4];
        sky.render(&mut buf, w, h, &cam, &depth);
        for (i, z) in depth.iter().enumerate() {
            let range = 4 * i..4 * i + 4;
            let expected = if *z == 0. {
                &reference[range.clone()]
            } else {
                &[19; 4]
            };
            assert_eq!(&buf[range], expected);
        }
    }

    #[test]
    fn odd_sizes_are_filled_without_touching_spare_memory() {
        let sky = sky(LevelBiome::Forest);
        for (w, h) in [(1, 1), (17, 5), (333, 187), (5, 900)] {
            let cam = camera([0.0; 3], sun_dir(), w, h);
            let mut buf = vec![7; w * h * 4 + 12];
            sky.render(&mut buf, w, h, &cam, &vec![0.; w * h]);
            let (frame, spare) = buf.split_at(w * h * 4);
            assert!(frame.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
            assert!(spare.iter().all(|&v| v == 7));
        }
    }
}
