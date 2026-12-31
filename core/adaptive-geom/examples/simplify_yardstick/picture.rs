//! Draws a model as a game would show it, without a graphics card: its pictures, a sun and light from the sky,
//! nine points for each pixel.
use crate::models::{Shape, Texture, V3, Vertex, cross, dot, sub, unit};

/// Points along each side of a pixel.
const FINE: usize = 3;

pub struct Picture {
    pub size: usize,
    /// Light, times how much of the pixel it covers, and that.
    pub pixels: Vec<[f32; 4]>,
}

/// Six ways to look at it: around it, some from above and one from below.
pub const VIEWS: [V3; 6] = [
    [0.55, 0.35, 0.76],
    [-0.8, 0.2, 0.56],
    [0.95, 0.1, -0.3],
    [-0.3, 0.5, -0.81],
    [0.1, 0.95, 0.3],
    [0.2, -0.4, 0.9],
];

fn texel(texture: &Texture, uv: [f32; 2], level: usize) -> [f32; 4] {
    let (w, h, texels) = &texture.levels[level.min(texture.levels.len() - 1)];
    let (x, y) = (uv[0] * *w as f32 - 0.5, uv[1] * *h as f32 - 0.5);
    let (i, j) = (x.floor(), y.floor());
    let (s, t) = (x - i, y - j);
    let at = |i: f32, j: f32| {
        let (i, j) = (
            (i as i64).rem_euclid(i64::from(*w)),
            (j as i64).rem_euclid(i64::from(*h)),
        );
        texels[(j * i64::from(*w) + i) as usize]
    };
    let (a, b, c, d) = (
        at(i, j),
        at(i + 1.0, j),
        at(i, j + 1.0),
        at(i + 1.0, j + 1.0),
    );
    std::array::from_fn(|k| {
        (a[k] * (1.0 - s) + b[k] * s) * (1.0 - t) + (c[k] * (1.0 - s) + d[k] * s) * t
    })
}

/// `size` pixels are two and a bit times the radius.
pub fn draw(
    shape: &Shape,
    vertices: &[Vertex],
    indices: &[u32],
    toward: V3,
    size: usize,
) -> Picture {
    let wide = size * FINE;
    let toward = unit(toward);
    let right = unit(cross([0.0, 1.0, 0.0], toward));
    let up = cross(toward, right);
    let half = wide as f32 * 0.5;
    let scale = half / 1.05;
    let flat: Vec<V3> = (vertices.iter())
        .map(|v| {
            [
                half + dot(v.at, right) * scale,
                half - dot(v.at, up) * scale,
                dot(v.at, toward),
            ]
        })
        .collect();
    let sun = unit(std::array::from_fn(|k| {
        toward[k] * 0.5 + right[k] * 0.6 + up[k] * 0.7
    }));
    let mut depth = vec![f32::MIN; wide * wide];
    let mut color = vec![[0.0_f32; 3]; wide * wide];
    for t in indices.as_chunks::<3>().0 {
        let [a, b, c] = t.map(|i| flat[i as usize]);
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area == 0.0 || !area.is_finite() {
            continue;
        }
        let corners = t.map(|i| &vertices[i as usize]);
        let look = &shape.looks[corners[0].part as usize];
        // Downwards counts up here, so what faces us turns the other way. The renderer leaves the backs out too.
        if area > 0.0 && !look.both_sides {
            continue;
        }
        let level = look.texture.as_ref().map_or(0, |texture| {
            let [p, q, r] = corners.map(|v| v.uv);
            let painted = (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]);
            let (w, h, _) = texture.levels[0];
            let texels = (painted * w as f32 * h as f32 / area).abs();
            (0.5 * texels.max(1.0).log2()).round() as usize
        });
        let span = |k: usize| {
            let lo = a[k].min(b[k]).min(c[k]).floor().max(0.0) as usize;
            let hi = a[k].max(b[k]).max(c[k]).ceil().clamp(0.0, wide as f32) as usize;
            lo..hi
        };
        for y in span(1) {
            for x in span(0) {
                let p = [x as f32 + 0.5, y as f32 + 0.5];
                let side =
                    |a: V3, b: V3| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
                let share = [side(b, c) / area, side(c, a) / area, side(a, b) / area];
                if share.iter().any(|s| *s < 0.0) {
                    continue;
                }
                let far = a[2] * share[0] + b[2] * share[1] + c[2] * share[2];
                let at = y * wide + x;
                if far <= depth[at] {
                    continue;
                }
                let mix = |of: fn(&Vertex) -> V3| -> V3 {
                    std::array::from_fn(|k| (0..3).map(|i| of(corners[i])[k] * share[i]).sum())
                };
                let mut own = look.color;
                if let Some(texture) = &look.texture {
                    let uv =
                        std::array::from_fn(|k| (0..3).map(|i| corners[i].uv[k] * share[i]).sum());
                    let there = texel(texture, uv, level);
                    own = std::array::from_fn(|k| own[k] * there[k]);
                }
                if look.cutoff.is_some_and(|cutoff| own[3] < cutoff) {
                    continue;
                }
                let mut normal = unit(mix(|v| v.normal));
                // Leaves are lit on both sides.
                if dot(normal, toward) < 0.0 && look.cutoff.is_some() {
                    normal = normal.map(|v| -v);
                }
                let light = 1.9 * dot(normal, sun).max(0.0) + 0.45 + 0.25 * normal[1];
                let tint = mix(|v| v.color);
                depth[at] = far;
                color[at] = std::array::from_fn(|k| own[k] * tint[k] * light);
            }
        }
    }
    let mut pixels = vec![[0.0_f32; 4]; size * size];
    for (i, far) in depth.iter().enumerate() {
        if *far > f32::MIN {
            let to = &mut pixels[i / wide / FINE * size + i % wide / FINE];
            let [r, g, b] = color[i];
            for (to, v) in to.iter_mut().zip([r, g, b, 1.0]) {
                *to += v / (FINE * FINE) as f32;
            }
        }
    }
    Picture { size, pixels }
}

impl Picture {
    /// As a screen shows it before something of a middling grey, from 0 to 1.
    pub fn shown(&self) -> impl Iterator<Item = V3> {
        self.pixels.iter().map(|[r, g, b, covers]| {
            [r, g, b].map(|v| (v + 0.2 * (1.0 - covers)).clamp(0.0, 1.0).powf(1.0 / 2.2))
        })
    }
}

/// What somebody sees of the difference between two pictures of the same.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seen {
    /// How far the colours are apart where one of them covers something, root of the mean square, of 255.
    pub color: f32,
    /// How much the outline is off, in percent of what it covers.
    pub outline: f32,
    /// How much less of the structure is there (100 minus SSIM in percent).
    pub structure: f32,
    /// How much more it covers, in percent. Below zero when it has become thinner.
    pub covers: f32,
}

pub fn compare(right: &Picture, other: &Picture) -> Seen {
    let size = right.size;
    let (a, b): (Vec<V3>, Vec<V3>) = (right.shown().collect(), other.shown().collect());
    let (mut sum, mut count, mut outline, mut covered, mut more) =
        (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    for i in 0..a.len() {
        let (p, q) = (right.pixels[i][3], other.pixels[i][3]);
        if p > 0.0 || q > 0.0 {
            let apart = sub(a[i], b[i]);
            sum += f64::from(dot(apart, apart) / 3.0);
            count += 1.0;
        }
        outline += f64::from((p - q).abs());
        more += f64::from(q - p);
        covered += f64::from(p);
    }
    let light = |v: &V3| f64::from(0.21 * v[0] + 0.72 * v[1] + 0.07 * v[2]);
    let (x, y): (Vec<f64>, Vec<f64>) =
        (a.iter().map(light).collect(), b.iter().map(light).collect());
    let (mut alike, mut windows) = (0.0, 0.0);
    for top in (0..size.saturating_sub(7)).step_by(2) {
        for left in (0..size.saturating_sub(7)).step_by(2) {
            let (mut mx, mut my, mut xx, mut yy, mut xy, mut any) =
                (0.0, 0.0, 0.0, 0.0, 0.0, false);
            for i in (top..top + 8).flat_map(|r| r * size + left..r * size + left + 8) {
                let (p, q) = (x[i], y[i]);
                any |= right.pixels[i][3] + other.pixels[i][3] > 0.0;
                (mx, my, xx, yy, xy) = (mx + p, my + q, xx + p * p, yy + q * q, xy + p * q);
            }
            if any {
                let n = 64.0;
                (mx, my) = (mx / n, my / n);
                let (vx, vy, vxy) = (xx / n - mx * mx, yy / n - my * my, xy / n - mx * my);
                let (c1, c2) = (0.0001, 0.0009);
                alike += (2.0 * mx * my + c1) * (2.0 * vxy + c2)
                    / ((mx * mx + my * my + c1) * (vx + vy + c2));
                windows += 1.0;
            }
        }
    }
    Seen {
        color: ((sum / f64::max(count, 1.0)).sqrt() * 255.0) as f32,
        outline: (outline / f64::max(covered, 1e-9) * 100.0) as f32,
        structure: ((1.0 - alike / f64::max(windows, 1.0)) * 100.0) as f32,
        covers: (more / f64::max(covered, 1e-9) * 100.0) as f32,
    }
}

impl Seen {
    pub fn mean(all: &[Self]) -> Self {
        let of = |f: fn(&Self) -> f32| all.iter().map(f).sum::<f32>() / all.len().max(1) as f32;
        Self {
            color: of(|s| s.color),
            outline: of(|s| s.outline),
            structure: of(|s| s.structure),
            covers: of(|s| s.covers),
        }
    }
}
