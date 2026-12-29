//! Shadow maps of the sun that keep what stands still. When the eye moves on, what they hold moves along,
//! and only the strips that come into them are drawn, along with places where something has changed.
use super::light::Cascade;
use super::models::{Drawn, ModelId, join};
use super::quick::Quick;
use super::{GroundId, Placed, Rows, Vec3};
use std::hash::Hash;

/// Plants sway, so what the middle map has of them is drawn again in turns, one of so many parts in each
/// frame. At its distance the wind moves them by less than a texel in that time.
const TURNS: u32 = 8;
/// What stands still in the nearest map is drawn again in turns as well while the eye moves on, as it is
/// drawn with more detail from close by.
const NEAR_TURNS: u32 = 16;
/// After a longer pause all plants are.
const PAUSE_S: f32 = 0.25;
/// How often the depth of what is kept may be scaled. Each time rounds it.
const SCALED: u32 = 8;
/// More places than this cost more than what lies between them.
const MOST: usize = 4;

/// Texels of a map: the first column and row, and those after the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rect(pub [u32; 4]);

impl Rect {
    pub(super) const fn all(size: u32) -> Self {
        Self([0, 0, size, size])
    }

    pub(super) fn area(self) -> u64 {
        let [a, b, c, d] = self.0;
        u64::from(c - a) * u64::from(d - b)
    }

    pub(super) fn with(self, other: Self) -> Self {
        let ([a, b, c, d], [e, f, g, h]) = (self.0, other.0);
        Self([a.min(e), b.min(f), c.max(g), d.max(h)])
    }

    pub(super) fn within(self, other: Self) -> Option<Self> {
        let ([a, b, c, d], [e, f, g, h]) = (self.0, other.0);
        let both = [a.max(e), b.max(f), c.min(g), d.min(h)];
        (both[0] < both[2] && both[1] < both[3]).then_some(Self(both))
    }
}

/// Covers all of them with a few. What lies far apart stays apart.
pub(super) fn gathered(all: &[Rect], size: u32) -> Vec<Rect> {
    let mut out = all.to_vec();
    if all.len() > 16 {
        // Neighbours first, so that hundreds of them take no time.
        let mut coarse: [Option<Rect>; 16] = [None; 16];
        for rect in all {
            let [a, b, c, d] = rect.0;
            let cell = |low: u32, high: u32| ((low + high) * 2 / size.max(1)).min(3) as usize;
            let place = &mut coarse[cell(a, c) + 4 * cell(b, d)];
            *place = Some(place.map_or(*rect, |known| known.with(*rect)));
        }
        out = coarse.into_iter().flatten().collect();
    }
    loop {
        let mut best: Option<(i64, usize, usize)> = None;
        for i in 0..out.len() {
            for j in 0..i {
                let apart = out[i].area() + out[j].area();
                let more = out[i].with(out[j]).area() as i64 - apart as i64;
                if best.is_none_or(|(least, ..)| more < least) {
                    best = Some((more, i, j));
                }
            }
        }
        match best {
            Some((more, i, j)) if more <= 0 || out.len() > MOST => {
                let other = out.swap_remove(i);
                out[j] = out[j].with(other);
            }
            _ => return out,
        }
    }
}

/// Everything in the maps that does not move, by names that change when it does.
#[derive(Clone, Default)]
pub(super) struct Still {
    pub models: Vec<Name>,
    pub grounds: Vec<(GroundId, u64)>,
    pub plants: Vec<Patch>,
}

/// A model, where it is, and what else its shadow depends on.
pub(super) type Name = (ModelId, Rows, u64);
/// Where something is, and how far it goes.
pub(super) type Ball = (Vec3, f32);
/// A patch of plants, and the model that casts their shadow.
pub(super) type Patch = (u64, Option<ModelId>);

/// How to bring what a map holds to where it belongs now: by whole texels, and to another range of depth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shift {
    pub texels: [i32; 2],
    pub scale: f32,
    pub offset: f32,
}

impl Shift {
    pub(super) const NONE: Self = Self {
        texels: [0; 2],
        scale: 1.0,
        offset: 0.0,
    };

    /// For the shader, with the side of the map.
    pub(super) const fn packed(&self, size: u32) -> PackedShift {
        PackedShift {
            texels: self.texels,
            scale: self.scale,
            offset: self.offset,
            size: size as i32,
            pad: [0; 3],
        }
    }
}

/// The same as in sun_kept.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct PackedShift {
    texels: [i32; 2],
    scale: f32,
    offset: f32,
    size: i32,
    pad: [i32; 3],
}

/// What to draw again.
#[derive(Default, Debug, PartialEq)]
pub(super) struct Fresh {
    pub shift: Option<Shift>,
    pub places: Vec<Rect>,
}

/// What a map draws again although nothing in it has changed place.
#[derive(Clone, Copy, Debug)]
pub(super) enum Again {
    Nothing,
    /// Plants in the wind.
    Plants,
    /// Everything, for some time after the eye was elsewhere.
    Near(Vec3),
}

#[derive(Default)]
pub(super) struct Kept {
    map: Option<(Cascade, u32)>,
    still: Still,
    /// Where each of its models and patches is.
    models: Vec<Ball>,
    plants: Vec<Ball>,
    time: f32,
    turn: u32,
    scaled: u32,
    eye: Vec3,
    /// How many turns are left until all of it has been drawn from where the eye is now.
    due: u32,
}

impl Kept {
    /// Has all of it drawn again.
    pub(super) fn forget(&mut self) {
        self.map = None;
    }

    /// Finds what is missing for this map, `size` texels wide, with the still things as they are now.
    /// `models` and `plants` say where they are and are asked only after a change. `turns`
    /// is what it draws again in any case.
    pub(super) fn plan(
        &mut self,
        (map, size): (Cascade, u32),
        still: &Still,
        models: impl FnOnce() -> Vec<Ball>,
        plants: Vec<Ball>,
        (time, turns): (f32, Again),
    ) -> Fresh {
        let mut all = self.still.grounds != still.grounds;
        let mut places = Vec::new();
        if self.still.models != still.models {
            let now = models();
            let old = self.still.models.iter().zip(&self.models);
            let old = old.map(|((id, at, more), ball)| {
                ((*id, at.map(|r| r.map(f32::to_bits)), *more), *ball)
            });
            let new = still.models.iter().zip(&now);
            let new = new.map(|((id, at, more), ball)| {
                ((*id, at.map(|r| r.map(f32::to_bits)), *more), *ball)
            });
            places.extend(changed(old, new));
            self.models = now;
        }
        if self.still.plants != still.plants {
            let old = self
                .still
                .plants
                .iter()
                .copied()
                .zip(self.plants.iter().copied());
            let new = still.plants.iter().copied().zip(plants.iter().copied());
            places.extend(changed(old, new));
        }
        self.plants = plants;
        let pause = (time - self.time).abs() > PAUSE_S;
        all |= matches!(turns, Again::Plants) && pause && !self.plants.is_empty();
        self.time = time;
        self.still = still.clone();

        let whole = Rect::all(size);
        let shift = match self.map.replace((map, size)) {
            Some((old, was)) if was == size && !all => old.shift_to(&map, size),
            _ => None,
        };
        let Some(shift) = shift else {
            (self.scaled, self.due) = (0, 0);
            if let Again::Near(eye) = turns {
                self.eye = eye;
            }
            return Fresh {
                shift: None,
                places: vec![whole],
            };
        };
        let moves = shift.scale != 1.0 || shift.offset != 0.0;
        self.scaled += u32::from(moves);
        if self.scaled > SCALED {
            (self.scaled, self.due) = (0, 0);
            if let Again::Near(eye) = turns {
                self.eye = eye;
            }
            return Fresh {
                shift: None,
                places: vec![whole],
            };
        }
        let mut rects: Vec<Rect> = (places.iter())
            .filter_map(|(center, radius)| map.texels(*center, *radius, size))
            .collect();
        let [x, y] = shift.texels;
        let strip = |by: i32| match by {
            0 => None,
            by if by > 0 => Some((size - by as u32, size)),
            by => Some((0, by.unsigned_abs())),
        };
        rects.extend(strip(x).map(|(from, to)| Rect([from, 0, to, size])));
        rects.extend(strip(y).map(|(from, to)| Rect([0, from, size, to])));
        let mut row = |turns: u32| {
            self.turn = (self.turn + 1) % turns;
            let edge = |turn: u32| size * turn / turns;
            Rect([0, edge(self.turn), size, edge(self.turn + 1)])
        };
        match turns {
            Again::Nothing => {}
            Again::Plants => {
                let part = row(TURNS);
                let grown = self.plants.iter();
                let grown = grown.filter_map(|(center, radius)| map.texels(*center, *radius, size));
                let grown = grown.reduce(Rect::with);
                rects.extend(grown.and_then(|grown| grown.within(part)));
            }
            Again::Near(eye) => {
                if eye != self.eye {
                    (self.eye, self.due) = (eye, NEAR_TURNS);
                }
                if self.due > 0 {
                    self.due -= 1;
                    rects.push(row(NEAR_TURNS));
                }
            }
        }
        Fresh {
            shift: (shift != Shift::NONE).then_some(shift),
            places: gathered(&rects, size),
        }
    }
}

/// The names of the still models of a frame. What a material made of nodes does to a shadow is in them.
pub(super) fn named(placed: &[Placed], solids: &[Drawn]) -> Vec<Name> {
    let mut stamps: Quick<u32, u64> = Quick::default();
    for part in solids.iter().filter(|part| part.still && part.stamp != 0) {
        let all = stamps.entry(part.of).or_default();
        // In whichever order they come.
        *all = all.wrapping_add(part.stamp);
    }
    let still = (0..).zip(placed).filter(|(_, p)| p.still && p.visible);
    still
        .map(|(at, p)| (p.model, p.transform, stamps.get(&at).copied().unwrap_or(0)))
        .collect()
}

/// Balls around the still models of a frame. Those of which nothing casts a shadow have none.
pub(super) fn around(placed: &[Placed], solids: &[Drawn]) -> Vec<Ball> {
    let mut found: Vec<Option<Ball>> = vec![None; placed.len()];
    for part in solids.iter().filter(|part| part.still) {
        let own = (part.center, part.radius);
        let ball = &mut found[part.of as usize];
        *ball = Some(ball.map_or(own, |ball| join(ball, own)));
    }
    let still = found.into_iter().zip(placed);
    still
        .filter(|(_, p)| p.still && p.visible)
        .map(|(ball, _)| ball.unwrap_or(([0.0; 3], -1.0)))
        .collect()
}

/// Where the things are that only one of both has.
fn changed<K: Hash + Eq>(
    old: impl Iterator<Item = (K, Ball)>,
    new: impl Iterator<Item = (K, Ball)>,
) -> Vec<Ball> {
    let mut left: Quick<K, Vec<Ball>> = Quick::default();
    for (name, ball) in old {
        left.entry(name).or_default().push(ball);
    }
    let mut out = Vec::new();
    for (name, ball) in new {
        if left.get_mut(&name).and_then(Vec::pop).is_none() {
            out.push(ball);
        }
    }
    out.extend(left.into_values().flatten());
    out
}

#[cfg(test)]
mod tests {
    use super::super::Camera;
    use super::super::light::{View, cascades};
    use super::super::model::IDENTITY;
    use super::*;

    const SIZE: u32 = 2048;

    fn covered(all: &[Rect], x: u32, y: u32) -> bool {
        let inside = |r: &Rect| (r.0[0]..r.0[2]).contains(&x) && (r.0[1]..r.0[3]).contains(&y);
        all.iter().any(inside)
    }

    #[test]
    fn a_few_places_cover_many() {
        let place = |i: u32| {
            let (x, y) = (i * 7919 % 2000, i * 104_729 % 2000);
            Rect([x, y, x + 1 + i % 48, y + 1 + i % 31])
        };
        for count in [0, 1, 2, 5, 300] {
            let all: Vec<Rect> = (0..count).map(place).collect();
            let few = gathered(&all, SIZE);
            assert!(few.len() <= MOST && few.len() >= all.len().min(1));
            for r in &all {
                let [a, b, c, d] = r.0;
                assert!(
                    [a, c - 1]
                        .iter()
                        .all(|x| [b, d - 1].iter().all(|y| covered(&few, *x, *y)))
                );
            }
        }
        // Two in opposite corners stay two.
        let far = [Rect([0, 0, 10, 10]), Rect([2000, 2000, 2048, 2048])];
        assert_eq!(gathered(&far, SIZE).len(), 2);
    }

    fn map_at(x: f32, z: f32, range: [f32; 2]) -> Cascade {
        let eye = [x, 2.0, z];
        let view = View::new(&Camera::look_at(eye, [x, 2.0, z - 9.0], 1.0), 1.7);
        cascades(&view, [([0.0, 0.8, 0.6], range); 3], 80.0, SIZE)[1]
    }

    /// Where a point lies in a map, in texels and in depth.
    fn place(map: &Cascade, p: Vec3) -> Vec3 {
        let at = |r: usize| (0..3).map(|k| map.matrix[k * 4 + r] * p[k]).sum::<f32>();
        let [x, y, z] = [0, 1, 2].map(|r| at(r) + map.matrix[12 + r]);
        [x * SIZE as f32, y * SIZE as f32, z]
    }

    #[test]
    fn what_a_map_holds_moves_to_where_it_belongs() {
        let mut kept = Kept::default();
        let mut plan = |map| {
            kept.plan(
                (map, SIZE),
                &Still::default(),
                Vec::new,
                vec![],
                (0.0, Again::Nothing),
            )
        };
        let mut before = map_at(0.0, 0.0, [-3.0, 20.0]);
        assert_eq!(plan(before).places, [Rect::all(SIZE)]);
        assert_eq!(plan(before), Fresh::default());
        let mut moves = 0;
        for i in 1..60 {
            // Something taller comes in on the way.
            let high = if i > 30 { 40.0 } else { 20.0 };
            let map = map_at(i as f32 * 0.7, i as f32 * -0.3, [-3.0, high]);
            let fresh = plan(map);
            let shift = fresh.shift.unwrap_or(Shift::NONE);
            moves += u32::from(shift.texels != [0; 2]);
            let point = [i as f32 * 0.7 + 3.0, 4.0, i as f32 * -0.3 - 14.0];
            let (old, new) = (place(&before, point), place(&map, point));
            for k in 0..2 {
                assert!((old[k] - new[k] - shift.texels[k] as f32).abs() < 0.05);
            }
            assert!((old[2] * shift.scale + shift.offset - new[2]).abs() < 1e-5);
            // Every texel was there before or is drawn.
            for (x, y) in (0..64).flat_map(|x| (0..64).map(move |y| (x * 32 + 5, y * 32 + 5))) {
                let was = [x as i32 + shift.texels[0], y as i32 + shift.texels[1]];
                let known = was.iter().all(|at| (0..SIZE as i32).contains(at));
                assert!(known || covered(&fresh.places, x, y));
            }
            let drawn: u64 = fresh.places.iter().map(|r| r.area()).sum();
            assert!(drawn < Rect::all(SIZE).area() / 8);
            before = map;
        }
        assert!(moves > 5 && moves < 40, "{moves}");
    }

    #[test]
    fn only_places_with_a_change_are_drawn_again() {
        let mut kept = Kept::default();
        let map = map_at(0.0, 0.0, [-3.0, 20.0]);
        let at = |x: f32| {
            let mut rows = IDENTITY;
            rows[0][3] = x;
            (ModelId::test(0), rows, 0)
        };
        let still = |all: &[f32]| Still {
            models: all.iter().map(|x| at(*x)).collect(),
            ..Still::default()
        };
        let balls = |all: &[f32]| all.iter().map(|x| ([*x, 0.0, -16.0], 1.0)).collect();
        let mut plan = |all: &[f32]| {
            let still = still(all);
            let when = (0.0, Again::Nothing);
            kept.plan((map, SIZE), &still, || balls(all), vec![], when)
        };
        plan(&[-5.0, 5.0]);
        assert_eq!(plan(&[-5.0, 5.0]), Fresh::default());
        for (now, spots) in [
            (&[-5.0][..], vec![5.0]),
            (&[-5.0, 0.0], vec![0.0]),
            (&[8.0], vec![-5.0, 0.0, 8.0]),
        ] {
            let places = plan(now).places;
            for spot in [-5.0, 0.0, 5.0, 8.0] {
                let [x, y, _] = place(&map, [spot, 0.0, -16.0]);
                let drawn = covered(&places, x as u32, y as u32);
                assert_eq!(drawn, spots.contains(&spot), "{spot} after {now:?}");
            }
        }
        // Plants are drawn again in turns.
        let still = Still {
            plants: vec![(1, None)],
            ..still(&[8.0])
        };
        let mut seen = [false; 64];
        for i in 0..=TURNS {
            let models = || balls(&[8.0]);
            let plants = vec![([0.0, 0.0, -20.0], 60.0)];
            let time = i as f32 / 60.0;
            let places = kept
                .plan((map, SIZE), &still, models, plants, (time, Again::Plants))
                .places;
            let rows = (0..64).filter(|y| covered(&places, 1024, y * 32 + 16));
            let rows: Vec<u32> = rows.collect();
            assert!(i == 0 || rows.len() == 8);
            if i > 0 {
                rows.iter().for_each(|y| seen[*y as usize] = true);
            }
        }
        assert!(seen.iter().all(|seen| *seen));
    }

    #[test]
    fn the_nearest_map_is_drawn_again_after_the_eye_has_moved() {
        let mut kept = Kept::default();
        let map = map_at(0.0, 0.0, [-3.0, 20.0]);
        let mut plan = |x: f32| {
            let when = (0.0, Again::Near([x, 2.0, 0.0]));
            let still = Still::default();
            kept.plan((map, SIZE), &still, Vec::new, vec![], when)
                .places
        };
        assert_eq!(plan(0.0), [Rect::all(SIZE)]);
        assert_eq!(plan(0.0), []);
        let mut seen = [false; 64];
        for _ in 0..NEAR_TURNS {
            let places = plan(0.1);
            let drawn: u64 = places.iter().map(|r| r.area()).sum();
            assert_eq!(drawn, Rect::all(SIZE).area() / u64::from(NEAR_TURNS));
            (0..64).for_each(|y| seen[y as usize] |= covered(&places, 1024, y * 32 + 16));
        }
        assert!(seen.iter().all(|seen| *seen));
        assert_eq!(plan(0.1), []);
    }
}
