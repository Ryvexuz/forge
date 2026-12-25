//! Where to cut. Every pattern is a set of convex cells, each the space within
//! a few planes.

use crate::clip::Plane;
use crate::convex::{clip_soup_halfspace, make_box_soup};
use foundation::rng::SplitMix64;
use foundation::vec::{DVec3, Vec3};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    fn index(self) -> usize {
        self as usize
    }

    fn unit(index: usize) -> DVec3 {
        [DVec3::X, DVec3::Y, DVec3::Z][index]
    }
}

/// How to break one piece into smaller ones.
#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    /// Chunks of about the same size, as concrete or stone breaks.
    Voronoi { pieces: usize, seed: u64 },
    /// Small near `centre`, larger away from it, as glass breaks.
    Clustered {
        pieces: usize,
        centre: Vec3,
        radius: f32,
        seed: u64,
    },
    /// Parallel cuts across `axis`. `jitter` from 0, even, to 1 moves them.
    Slices {
        axis: Axis,
        pieces: usize,
        jitter: f32,
        seed: u64,
    },
    /// Boards running `along`, `width` wide `across`, broken into lengths of
    /// about `length`.
    Planks {
        along: Axis,
        across: Axis,
        width: f32,
        length: f32,
        seed: u64,
    },
    /// Courses stacked `up`, every second one offset by half a brick. `size`
    /// is a brick's length, height and depth.
    Bricks { along: Axis, up: Axis, size: Vec3 },
}

#[derive(Debug, Clone)]
pub(crate) struct Cell {
    /// Each with the number of its cut, shared with the cell across it.
    pub planes: Vec<(Plane, u32)>,
    /// A box around the part of the cell within the solid's bounds.
    pub low: DVec3,
    pub high: DVec3,
}

/// More cells than this from one pattern is taken for a mistake.
pub(crate) const MAX_CELLS: usize = 200_000;

pub(crate) struct Cells<'a> {
    pub low: DVec3,
    pub high: DVec3,
    /// Whether a point is inside the solid.
    pub inside: &'a dyn Fn(DVec3) -> bool,
    /// A point just under the surface, for solids too thin to hit at random.
    pub near_surface: &'a dyn Fn(f64, f64, f64) -> DVec3,
    pub next_cut: &'a mut u32,
}

impl Cells<'_> {
    fn cut(&mut self) -> u32 {
        *self.next_cut += 1;
        *self.next_cut - 1
    }

    /// `None` if the pattern's numbers make no sense.
    pub(crate) fn of(mut self, pattern: &Pattern) -> Option<Vec<Cell>> {
        match *pattern {
            Pattern::Voronoi { pieces, seed } => {
                let mut rng = SplitMix64::new(seed);
                let seeds = self.seeds(&mut rng, pieces, None)?;
                Some(self.voronoi(&seeds))
            }
            Pattern::Clustered {
                pieces,
                centre,
                radius,
                seed,
            } => {
                let centre = DVec3::new(centre.x.into(), centre.y.into(), centre.z.into());
                let radius = f64::from(radius);
                if !(centre.is_finite() && radius.is_finite() && radius > 0.0) {
                    return None;
                }
                let mut rng = SplitMix64::new(seed);
                let near = pieces - pieces / 3;
                let mut seeds = self.seeds(&mut rng, near, Some((centre, radius)))?;
                if pieces > near {
                    seeds.extend(self.seeds(&mut rng, pieces - near, None)?);
                }
                Some(self.voronoi(&seeds))
            }
            Pattern::Slices {
                axis,
                pieces,
                jitter,
                seed,
            } => {
                if pieces == 0 || pieces > MAX_CELLS || !(0.0..=1.0).contains(&jitter) {
                    return None;
                }
                let mut rng = SplitMix64::new(seed);
                let k = axis.index();
                let (from, to) = (self.low.to_array()[k], self.high.to_array()[k]);
                let width = (to - from) / pieces as f64;
                let cuts = (1..pieces)
                    .map(|i| {
                        let moved = (rng.next_f64_unit() - 0.5) * 0.9 * f64::from(jitter);
                        from + (i as f64 + moved) * width
                    })
                    .collect::<Vec<_>>();
                let slabs = self.slabs(k, &cuts);
                Some(self.boxes(slabs.into_iter().map(|slab| vec![slab]).collect()))
            }
            Pattern::Planks {
                along,
                across,
                width,
                length,
                seed,
            } => {
                let (width, length) = (f64::from(width), f64::from(length));
                if along == across || !(width > 0.0 && length > 0.0) {
                    return None;
                }
                let (a, c) = (along.index(), across.index());
                let cuts = self.every(c, width, 0.0)?;
                let boards = self.slabs(c, &cuts);
                let mut rng = SplitMix64::new(seed);
                let mut all = Vec::new();
                for board in boards {
                    let mut cuts = Vec::new();
                    let mut x = self.low.to_array()[a] + length * rng.next_f64_unit();
                    while x < self.high.to_array()[a] && all.len() + cuts.len() < MAX_CELLS {
                        cuts.push(x);
                        x += length * rng.range_f64(0.6, 1.4);
                    }
                    for piece in self.slabs(a, &cuts) {
                        all.push(vec![board, piece]);
                    }
                }
                (all.len() <= MAX_CELLS).then(|| self.boxes(all))
            }
            Pattern::Bricks { along, up, size } => {
                if along == up || !(size.x > 0.0 && size.y > 0.0 && size.z > 0.0) {
                    return None;
                }
                let (a, u) = (along.index(), up.index());
                let d = 3 - a - u;
                let (length, height, depth) =
                    (f64::from(size.x), f64::from(size.y), f64::from(size.z));
                let cuts = self.every(u, height, 0.0)?;
                let courses = self.slabs(u, &cuts);
                let cuts = self.every(d, depth, 0.0)?;
                let layers = self.slabs(d, &cuts);
                let mut all = Vec::new();
                for (i, &course) in courses.iter().enumerate() {
                    let cuts = self.every(a, length, if i % 2 == 0 { 0.0 } else { 0.5 })?;
                    let bricks = self.slabs(a, &cuts);
                    for &layer in &layers {
                        for &brick in &bricks {
                            all.push(vec![course, layer, brick]);
                        }
                    }
                    if all.len() > MAX_CELLS {
                        return None;
                    }
                }
                Some(self.boxes(all))
            }
        }
    }

    /// Cut positions every `step` along axis `k`, shifted by `phase` steps,
    /// leaving no slice under a hundredth of a step at either end.
    fn every(&self, k: usize, step: f64, phase: f64) -> Option<Vec<f64>> {
        let (from, to) = (self.low.to_array()[k], self.high.to_array()[k]);
        if (to - from) / step > MAX_CELLS as f64 {
            return None;
        }
        let first = if phase > 0.0 { phase } else { 1.0 };
        Some(
            (0..)
                .map(|i| from + (first + f64::from(i)) * step)
                .take_while(|&x| x < to - step / 100.0)
                .collect(),
        )
    }

    /// The slabs between cuts across axis `k`.
    fn slabs(&mut self, k: usize, cuts: &[f64]) -> Vec<Slab> {
        let mut slabs = Vec::with_capacity(cuts.len() + 1);
        let mut from: Option<(f64, u32)> = None;
        for &at in cuts {
            let id = self.cut();
            slabs.push(Slab {
                k,
                from,
                to: Some((at, id)),
            });
            from = Some((at, id));
        }
        slabs.push(Slab { k, from, to: None });
        slabs
    }

    /// Cells that are each where a few slabs cross.
    fn boxes(&self, all: Vec<Vec<Slab>>) -> Vec<Cell> {
        all.into_iter()
            .map(|slabs| {
                let (mut low, mut high) = (self.low.to_array(), self.high.to_array());
                let mut planes = Vec::new();
                for slab in slabs {
                    let axis = Axis::unit(slab.k);
                    if let Some((at, id)) = slab.from {
                        low[slab.k] = at;
                        let plane = Plane {
                            normal: -axis,
                            offset: -at,
                        };
                        planes.push((plane, id));
                    }
                    if let Some((at, id)) = slab.to {
                        high[slab.k] = at;
                        let plane = Plane {
                            normal: axis,
                            offset: at,
                        };
                        planes.push((plane, id));
                    }
                }
                Cell {
                    planes,
                    low: DVec3::from_array(low),
                    high: DVec3::from_array(high),
                }
            })
            .collect()
    }

    /// `count` points inside the solid, all over or gathered about a centre.
    fn seeds(
        &self,
        rng: &mut SplitMix64,
        count: usize,
        about: Option<(DVec3, f64)>,
    ) -> Option<Vec<DVec3>> {
        if count == 0 || count > MAX_CELLS / 20 {
            return None;
        }
        let size = self.high - self.low;
        let mut seeds = Vec::with_capacity(count);
        let mut tries = 0;
        while seeds.len() < count {
            tries += 1;
            let p = match about {
                Some((centre, radius)) => {
                    let way = DVec3::new(
                        rng.range_f64(-1.0, 1.0),
                        rng.range_f64(-1.0, 1.0),
                        rng.range_f64(-1.0, 1.0),
                    );
                    let Some(way) = way.try_normalize(1e-6) else {
                        continue;
                    };
                    let u = rng.next_f64_unit();
                    centre + way * (radius * u * u)
                }
                None => {
                    self.low
                        + DVec3::new(
                            size.x * rng.next_f64_unit(),
                            size.y * rng.next_f64_unit(),
                            size.z * rng.next_f64_unit(),
                        )
                }
            };
            if (self.inside)(p) {
                seeds.push(p);
            } else if tries > 30 * count {
                let (a, b, c) = (
                    rng.next_f64_unit(),
                    rng.next_f64_unit(),
                    rng.next_f64_unit(),
                );
                seeds.push((self.near_surface)(a, b, c));
            }
        }
        Some(seeds)
    }

    /// The cells of points nearer to one seed than to any other.
    fn voronoi(&mut self, seeds: &[DVec3]) -> Vec<Cell> {
        let margin = DVec3::splat((self.high - self.low).length() * 1e-3);
        let (low, high) = (self.low - margin, self.high + margin);
        let mut cuts: HashMap<(usize, usize), u32> = HashMap::new();
        let mut cells = Vec::with_capacity(seeds.len());
        for (i, &seed) in seeds.iter().enumerate() {
            let mut others: Vec<(f64, usize)> = seeds
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != i)
                .map(|(j, &s)| ((s - seed).length_sq(), j))
                .collect();
            others.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let mut soup = make_box_soup(low, high);
            let reach = |faces: &[Vec<DVec3>]| {
                faces
                    .iter()
                    .flatten()
                    .map(|&v| (v - seed).length_sq())
                    .fold(0.0, f64::max)
            };
            let mut radius = reach(&soup.faces);
            let mut planes = Vec::new();
            let mut empty = false;
            for (distance, j) in others {
                // A seed twice as far off as the cell reaches cannot cut it.
                if distance > 4.0 * radius {
                    break;
                }
                let Some(way) = (seeds[j] - seed).try_normalize(1e-9) else {
                    // Two seeds in one place: the later one gets nothing.
                    empty = j < i;
                    if empty {
                        break;
                    }
                    continue;
                };
                let middle = (seed + seeds[j]) * 0.5;
                if !soup
                    .faces
                    .iter()
                    .flatten()
                    .any(|&v| (v - middle).dot(way) > 1e-9)
                {
                    continue;
                }
                let next = *self.next_cut;
                let id = *cuts.entry((i.min(j), i.max(j))).or_insert(next);
                if id == next {
                    *self.next_cut += 1;
                }
                let plane = Plane {
                    normal: way,
                    offset: way.dot(middle),
                };
                planes.push((plane, id));
                let Some(cut) = clip_soup_halfspace(&soup, middle, way) else {
                    empty = true;
                    break;
                };
                soup = cut;
                radius = reach(&soup.faces);
            }
            if empty {
                continue;
            }
            let (mut from, mut to) = (high, low);
            for &v in soup.faces.iter().flatten() {
                from = from.min(v);
                to = to.max(v);
            }
            cells.push(Cell {
                planes,
                low: from,
                high: to,
            });
        }
        cells
    }
}

#[derive(Debug, Clone, Copy)]
struct Slab {
    k: usize,
    from: Option<(f64, u32)>,
    to: Option<(f64, u32)>,
}
