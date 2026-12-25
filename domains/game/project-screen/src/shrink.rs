//! Makes small pictures of large ones, row by row, so that a picture never has to be in memory
//! as a whole. Colours are mixed as light, weighted by how opaque they are.

use std::sync::LazyLock;

/// Red, green, blue and alpha. The colour is linear light, already multiplied by alpha.
pub type Light = [f32; 4];

const STEPS: usize = 4096;

static LIGHT: LazyLock<Vec<f32>> = LazyLock::new(|| {
    let linear = |step: usize| {
        let c = step as f32 / (STEPS - 1) as f32;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    (0..STEPS).map(linear).collect()
});

/// From what a file holds, with 1.0 as the brightest.
pub fn light(rgba: [f32; 4]) -> Light {
    let table = &*LIGHT;
    let [r, g, b, a] = rgba;
    let linear = |c: f32| table[(c.clamp(0.0, 1.0) * (STEPS - 1) as f32 + 0.5) as usize] * a;
    [linear(r), linear(g), linear(b), a]
}

fn shown(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

/// A finished picture: RGBA with straight alpha.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Small {
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
}

pub struct Shrink {
    from: [usize; 2],
    to: [usize; 2],
    /// The row that is being filled, before it is divided.
    row: Vec<Light>,
    /// The last source row, made narrow.
    narrow: Vec<Light>,
    rows: usize,
    out: Vec<Light>,
}

impl Shrink {
    /// The longer side becomes `edge`. Smaller pictures keep their size.
    pub fn new(from: [usize; 2], edge: usize) -> Self {
        let longest = from[0].max(from[1]).max(1);
        let fit = |side: usize| match longest > edge {
            true => ((side * edge + longest / 2) / longest).clamp(1, edge),
            false => side,
        };
        let to = from.map(fit);
        Self {
            from,
            to,
            row: vec![[0.0; 4]; to[0]],
            narrow: vec![[0.0; 4]; to[0]],
            rows: 0,
            out: Vec::with_capacity(to[0] * to[1]),
        }
    }

    /// Takes the next row of the source.
    pub fn row(&mut self, pixel: impl Fn(usize) -> Light) {
        let ratio = self.from[0] as f64 / self.to[0] as f64;
        for (x, out) in self.narrow.iter_mut().enumerate() {
            let (start, end) = (x as f64 * ratio, (x + 1) as f64 * ratio);
            let mut sum = [0.0_f32; 4];
            let last = (end.ceil() as usize).min(self.from[0]);
            for at in start as usize..last {
                let part = (end.min((at + 1) as f64) - start.max(at as f64)) as f32;
                let light = pixel(at);
                for k in 0..4 {
                    sum[k] += light[k] * part;
                }
            }
            *out = sum.map(|sum| sum / ratio as f32);
        }
        // This row may be part of two.
        let ratio = self.from[1] as f64 / self.to[1] as f64;
        let (top, bottom) = (self.rows as f64, (self.rows + 1) as f64);
        self.rows += 1;
        let mut at = self.out.len() / self.to[0];
        while at < self.to[1] {
            let (start, end) = (at as f64 * ratio, (at + 1) as f64 * ratio);
            let part = (end.min(bottom) - start.max(top)) as f32;
            if part <= 0.0 {
                return;
            }
            for (sum, narrow) in self.row.iter_mut().zip(&self.narrow) {
                for k in 0..4 {
                    sum[k] += narrow[k] * part;
                }
            }
            let finished = end <= bottom + 1e-6 || self.rows == self.from[1];
            if !finished {
                return;
            }
            let scale = ratio as f32;
            self.out
                .extend(self.row.drain(..).map(|sum| sum.map(|sum| sum / scale)));
            self.row.resize(self.to[0], [0.0; 4]);
            at += 1;
        }
    }

    /// The picture. `high` ones have no brightest white, so they are exposed like a photo.
    pub fn finish(mut self, high: bool) -> Small {
        self.out.resize(self.to[0] * self.to[1], [0.0; 4]);
        if high {
            expose(&mut self.out);
        }
        let mut rgba = Vec::with_capacity(self.out.len() * 4);
        for [r, g, b, a] in self.out {
            let colour = |c: f32| {
                let straight = if a > 0.0 { c / a } else { 0.0 };
                (shown(straight.clamp(0.0, 1.0)) * 255.0 + 0.5) as u8
            };
            let alpha = (a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            rgba.extend([colour(r), colour(g), colour(b), alpha]);
        }
        Small {
            size: self.to,
            rgba,
        }
    }
}

/// Puts the middle brightness at a middle grey and rolls off what is brighter.
fn expose(pixels: &mut [Light]) {
    let brightness = |p: &Light| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    let logs = pixels.iter().map(|p| (brightness(p).max(0.0) + 1e-4).ln());
    let middle = (logs.sum::<f32>() / pixels.len().max(1) as f32).exp();
    let exposure = 0.18 / middle;
    for pixel in pixels {
        let bright = (brightness(pixel) * exposure).max(0.0);
        // White is reached at four times the middle of the range.
        let rolled = (1.0 + bright / 16.0) / (1.0 + bright);
        for c in &mut pixel[..3] {
            *c = (*c * exposure * rolled).max(0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shrunk(size: [usize; 2], edge: usize, pixel: impl Fn(usize, usize) -> [f32; 4]) -> Small {
        let mut shrink = Shrink::new(size, edge);
        for y in 0..size[1] {
            shrink.row(|x| light(pixel(x, y)));
        }
        shrink.finish(false)
    }

    #[test]
    fn sizes_keep_the_shape() {
        for (from, edge, to) in [
            ([1000, 500], 100, [100, 50]),
            ([3, 2000], 128, [1, 128]),
            ([40, 30], 128, [40, 30]),
            ([129, 128], 128, [128, 127]),
        ] {
            let small = shrunk(from, edge, |_, _| [1.0, 0.5, 0.0, 1.0]);
            assert_eq!(small.size, to, "{from:?}");
            assert_eq!(small.rgba.len(), to[0] * to[1] * 4);
            // One colour stays that colour everywhere, also at uneven sizes.
            for pixel in small.rgba.as_chunks::<4>().0 {
                assert!(
                    pixel[0] == 255
                        && pixel[1].abs_diff(128) <= 1
                        && pixel[2] == 0
                        && pixel[3] == 255,
                    "{from:?} {pixel:?}"
                );
            }
        }
    }

    #[test]
    fn colours_are_mixed_as_light() {
        // Black and white stripes look like a grey of 188, not 128.
        let grey = shrunk([256, 256], 16, |x, _| {
            let c = (x % 2) as f32;
            [c, c, c, 1.0]
        });
        assert!(
            grey.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[0].abs_diff(188) <= 1)
        );
        // What cannot be seen gives no colour.
        let red = shrunk([64, 64], 8, |x, _| match x % 2 {
            0 => [1.0, 0.0, 0.0, 1.0],
            _ => [0.0, 1.0, 0.0, 0.0],
        });
        assert!(
            red.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [255, 0, 0, 128])
        );
    }

    #[test]
    fn parts_stay_in_their_place() {
        let quarters = shrunk([300, 300], 100, |x, y| {
            [(x < 150) as u8 as f32, (y < 150) as u8 as f32, 0.0, 1.0]
        });
        let at = |x: usize, y: usize| &quarters.rgba[(y * 100 + x) * 4..][..2];
        assert_eq!(at(10, 10), [255, 255]);
        assert_eq!(at(90, 10), [0, 255]);
        assert_eq!(at(10, 90), [255, 0]);
        assert_eq!(at(49, 49), [255, 255]);
        assert_eq!(at(50, 50), [0, 0]);
    }
}
