//! Finds the nearest of many triangles, see [`Grid`].
use super::{NONE, V3};
use crate::quant::{cross3, dot3, sub3};

/// Triangles between 0 and 1 by the cells that they touch, to find the nearest.
pub(super) struct Grid {
    wide: usize,
    /// Where the triangles of each cell begin.
    start: Vec<u32>,
    all: Vec<u32>,
    triangles: Vec<[V3; 3]>,
}

impl Grid {
    pub(super) fn new(triangles: impl Iterator<Item = [V3; 3]>) -> Self {
        let triangles: Vec<_> = triangles.collect();
        let wide = (triangles.len().isqrt() / 6).clamp(8, 64);
        let mut start = vec![0_u32; wide * wide * wide + 1];
        for t in &triangles {
            Self::cells(wide, t, |cell| start[cell + 1] += 1);
        }
        for i in 1..start.len() {
            start[i] += start[i - 1];
        }
        let mut next = start.clone();
        let mut all = vec![0; start[start.len() - 1] as usize];
        for (i, t) in triangles.iter().enumerate() {
            Self::cells(wide, t, |cell| {
                all[next[cell] as usize] = i as u32;
                next[cell] += 1;
            });
        }
        Self {
            wide,
            start,
            all,
            triangles,
        }
    }

    /// Every cell in the box around a triangle that its plane goes through.
    fn cells(wide: usize, t: &[V3; 3], mut each: impl FnMut(usize)) {
        let [a, b, c] = t.map(|p| Self::cell(wide, p));
        let lo: [usize; 3] = std::array::from_fn(|k| a[k].min(b[k]).min(c[k]));
        let hi: [usize; 3] = std::array::from_fn(|k| a[k].max(b[k]).max(c[k]));
        let n = cross3(sub3(t[1], t[0]), sub3(t[2], t[0]));
        let size = 1.0 / wide as f32;
        // A little more, as numbers are rounded.
        let reach = 0.51 * size * (n[0].abs() + n[1].abs() + n[2].abs());
        for z in lo[2]..=hi[2] {
            for y in lo[1]..=hi[1] {
                for x in lo[0]..=hi[0] {
                    let middle = [x, y, z].map(|v| (v as f32 + 0.5) * size);
                    if lo == hi || dot3(n, sub3(middle, t[0])).abs() <= reach {
                        each((z * wide + y) * wide + x);
                    }
                }
            }
        }
    }

    fn cell(wide: usize, p: V3) -> [usize; 3] {
        p.map(|v| ((v * wide as f32) as usize).min(wide - 1))
    }

    /// The square of how far the nearest triangle with a number less than `before` is from a point, and which that is, or `within` if none is nearer
    /// than that. One that is near enough will do.
    pub(super) fn nearest(&self, p: V3, within: f32, enough: f32, before: u32) -> (f32, u32) {
        let own = Self::cell(self.wide, p);
        let size = 1.0 / self.wide as f32;
        let (mut least, mut which) = (within, NONE);
        for ring in 0..self.wide {
            // All that is further out than the cells up to here is at least this far away.
            let sure = (0..3).map(|k| {
                let low = p[k] - (own[k] + 1).saturating_sub(ring) as f32 * size;
                let high = (own[k] + ring) as f32 * size - p[k];
                let ends = (own[k] + 1 > ring, own[k] + ring < self.wide);
                let low = if ends.0 { low } else { f32::INFINITY };
                if ends.1 { low.min(high) } else { low }
            });
            let sure = sure.fold(f32::INFINITY, f32::min);
            if ring > 0 && sure > 0.0 && sure * sure > least || least <= enough {
                break;
            }
            // How far a point is from the cells with this number along one axis, squared.
            let away = |k: usize, i: usize| {
                let low = i as f32 * size - p[k];
                low.max(-low - size).max(0.0).powi(2)
            };
            let [x, y, z] = own.map(|c| c.saturating_sub(ring)..=(c + ring).min(self.wide - 1));
            for k in z {
                for j in y.clone() {
                    let row = away(2, k) + away(1, j);
                    if row >= least {
                        continue;
                    }
                    // All of the row, or only its two ends, as the rest has been looked at.
                    let whole = k.abs_diff(own[2]) == ring || j.abs_diff(own[1]) == ring;
                    let mut i = if whole || *x.start() + ring == own[0] {
                        *x.start()
                    } else {
                        own[0] + ring
                    };
                    while i <= *x.end() {
                        let cell = (k * self.wide + j) * self.wide + i;
                        let there = row + away(0, i) < least;
                        i += if whole { 1 } else { 2 * ring };
                        if !there {
                            continue;
                        }
                        let range = self.start[cell] as usize..self.start[cell + 1] as usize;
                        for t in self.all[range].iter().take_while(|t| **t < before) {
                            let corners = self.triangles[*t as usize];
                            if box_away(p, &corners) >= least {
                                continue;
                            }
                            let far = to_triangle(p, corners).0;
                            if far < least {
                                (least, which) = (far, *t);
                                if far <= enough {
                                    return (least, which);
                                }
                            }
                        }
                    }
                }
            }
        }
        (least, which)
    }
}

/// The square of how far a point is from the box around a triangle, which is never more than from the triangle.
fn box_away(p: V3, [a, b, c]: &[V3; 3]) -> f32 {
    (0..3)
        .map(|k| {
            let low = a[k].min(b[k]).min(c[k]) - p[k];
            let high = p[k] - a[k].max(b[k]).max(c[k]);
            low.max(high).max(0.0).powi(2)
        })
        .sum()
}

/// The square of how far a point is from a triangle, and how much each corner has of the nearest point (Ericson,
/// Real-Time Collision Detection, 5.1.5).
pub(super) fn to_triangle(p: V3, [a, b, c]: [V3; 3]) -> (f32, V3) {
    let (ab, ac, ap) = (sub3(b, a), sub3(c, a), sub3(p, a));
    let share = 'share: {
        let (d1, d2) = (dot3(ab, ap), dot3(ac, ap));
        if d1 <= 0.0 && d2 <= 0.0 {
            break 'share [1.0, 0.0, 0.0];
        }
        let bp = sub3(p, b);
        let (d3, d4) = (dot3(ab, bp), dot3(ac, bp));
        if d3 >= 0.0 && d4 <= d3 {
            break 'share [0.0, 1.0, 0.0];
        }
        let cp = sub3(p, c);
        let (d5, d6) = (dot3(ab, cp), dot3(ac, cp));
        if d6 >= 0.0 && d5 <= d6 {
            break 'share [0.0, 0.0, 1.0];
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            let v = d1 / (d1 - d3);
            break 'share [1.0 - v, v, 0.0];
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            let w = d2 / (d2 - d6);
            break 'share [1.0 - w, 0.0, w];
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
            let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
            break 'share [0.0, 1.0 - w, w];
        }
        let sum = 1.0 / (va + vb + vc);
        [1.0 - (vb + vc) * sum, vb * sum, vc * sum]
    };
    let at: V3 = std::array::from_fn(|k| a[k] * share[0] + b[k] * share[1] + c[k] * share[2]);
    let away = sub3(p, at);
    let squared = dot3(away, away);
    if squared.is_finite() {
        (squared, share)
    } else {
        // Without any surface its corner is as good as anything.
        (dot3(ap, ap), [1.0, 0.0, 0.0])
    }
}
