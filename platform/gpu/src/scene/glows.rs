//! Lamps that stand for what glows: a hot slab, a lit window, a screen. Few rays of the probes meet something
//! that small, and the light of a probe is the same for a metre around it.
use super::bounce::Placed;
use super::light::View;
use super::{Panel, PointLight, Rows, Vec3, cross, dot, lamps, sub, unit};
use std::collections::VecDeque;

/// Something is small when one of its sides is no longer than this, in metres. What is larger the probes find.
const SMALL: f32 = 2.5;
/// What is thicker than this everywhere the probes find too, as they are not much further from each other.
const THICK: f32 = 0.9;
/// A panel is split when it is longer than this, as all of its light has to come from close to its middle for
/// shadows and for the range to be right.
const LONG: f32 = 4.0;
/// Panels for what glows in one place.
const MOST: usize = 12;
/// A place is no smaller than this, in metres: what glows in it may have to share panels.
const PLACE: f32 = 2.5;
/// Panels for one model, from which on its places stay as large as they are.
const MOST_IN_ALL: usize = 1024;
/// With more triangles than this something large is taken apart before anyone looks for panels in it.
const MANY: usize = 20_000;
/// How much of a panel has to glow, unless there are no more panels.
const FULL: f32 = 0.6;
/// What gives less light than this one metre away, in its strongest colour, is not worth a lamp.
const LEAST: f32 = 0.01;
/// A lamp this near to it, in metres, is there for the same light.
const BESIDE: f32 = 0.6;
/// A lamp ends where it gives this much.
const FAINT: f32 = 0.03;
/// The longest range, in metres.
const FAR: f32 = 16.0;
/// From this range on things in the way cast shadows.
const SHADOWS: f32 = 3.0;

/// Something that glows on all sides and fits into a ball of this radius is one.
const BALL: f32 = 0.35;

/// A flat rectangle that glows, in the space of its model, or a ball.
#[derive(Clone, Copy, Debug)]
pub(super) struct Patch {
    center: Vec3,
    /// From the middle to two edges. It shines along `across` x `along`. A ball has its radius in
    /// `across` and nothing in `along`.
    across: Vec3,
    along: Vec3,
    /// Radiance on the whole.
    light: Vec3,
    /// How far what glows reaches from the middle of a ball, against its radius.
    full: f32,
}

/// A triangle that glows.
#[derive(Clone, Copy)]
pub(super) struct Spot {
    pub corners: [Vec3; 3],
    pub light: Vec3,
    /// It shines to both sides.
    pub both: bool,
}

fn brightness(light: Vec3) -> f32 {
    dot(light, [0.2126, 0.7152, 0.0722])
}

fn strongest(light: Vec3) -> f32 {
    light.into_iter().fold(0.0, f32::max)
}

fn add(a: Vec3, b: Vec3, share: f32) -> Vec3 {
    std::array::from_fn(|k| a[k] + b[k] * share)
}

fn length(v: Vec3) -> f32 {
    dot(v, v).sqrt()
}

/// Some triangles that face about the same way, with a box around them that lies on them.
struct Group {
    all: Vec<usize>,
    /// Right, up and out of it.
    axes: [Vec3; 3],
    low: Vec3,
    high: Vec3,
    /// How much of the front of the box glows.
    full: f32,
    /// Light that it gives in all.
    power: f32,
    /// Splitting it makes nothing better.
    done: bool,
}

type Box3 = (Vec3, Vec3);
const EMPTY: Box3 = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);

fn joined(a: Box3, b: Box3) -> Box3 {
    (
        std::array::from_fn(|k| a.0[k].min(b.0[k])),
        std::array::from_fn(|k| a.1[k].max(b.1[k])),
    )
}

/// The front of a box, and what it is deep.
fn cost((low, high): Box3) -> f32 {
    let [w, h, d] = std::array::from_fn(|k| (high[k] - low[k]).max(0.0));
    w * h + d * (w + h)
}

impl Group {
    fn new(spots: &[Spot], normals: &[Vec3], all: Vec<usize>) -> Self {
        let sum = (all.iter()).fold([0.0; 3], |sum, i| {
            add(sum, normals[*i], brightness(spots[*i].light))
        });
        let out = unit(sum, [0.0, 1.0, 0.0]);
        let least = (0..3).min_by(|a, b| out[*a].abs().total_cmp(&out[*b].abs()));
        let mut aside = [0.0; 3];
        aside[least.unwrap_or(0)] = 1.0;
        let first = unit(cross(aside, out), [1.0, 0.0, 0.0]);
        let second = cross(out, first);
        // The way round in which the box is smallest.
        let turned = (0..12).map(|i| {
            let (s, c) = (i as f32 * std::f32::consts::PI / 24.0).sin_cos();
            let right = add(first.map(|v| v * c), second, s);
            let axes = [right, cross(out, right), out];
            let around = (all.iter()).fold(EMPTY, |b, i| joined(b, held(&spots[*i], &axes)));
            (axes, around)
        });
        let area = |b: &Box3| (b.1[0] - b.0[0]) * (b.1[1] - b.0[1]);
        let (axes, (low, high)) = turned
            .min_by(|(_, a), (_, b)| area(a).total_cmp(&area(b)))
            .expect("twelve");
        let shown: f32 = all.iter().map(|i| 0.5 * dot(normals[*i], out)).sum();
        let power = (all.iter())
            .map(|i| 0.5 * length(normals[*i]) * brightness(spots[*i].light))
            .sum();
        Self {
            full: shown / area(&(low, high)).max(1e-9),
            all,
            axes,
            low,
            high,
            power,
            done: false,
        }
    }

    fn sides(&self) -> [f32; 2] {
        [0, 1].map(|k| self.high[k] - self.low[k])
    }

    /// It would be better as two.
    fn loose(&self, longest: f32) -> bool {
        let [w, h] = self.sides();
        // Rays find what is this large and glows on a good part of it, such as a front with all its windows lit.
        let wall = longest.is_finite() && w.min(h) > 2.0 * SMALL && self.full > 0.5 * FULL;
        !wall && (self.full < FULL || w.max(h) > longest)
    }

    /// Cuts it in two where the boxes around both get smallest.
    fn split(&self, spots: &[Spot], longest: f32) -> Option<[Vec<usize>; 2]> {
        let boxes: Vec<(usize, Box3)> = (self.all.iter())
            .map(|i| (*i, held(&spots[*i], &self.axes)))
            .collect();
        let whole = cost((self.low, self.high));
        let [w, h] = self.sides();
        // Halves are no smaller together, but have a middle each.
        let long = w.max(h) > longest;
        let mut best = (if long { f32::INFINITY } else { 0.8 * whole }, None);
        for axis in 0..3 {
            if long && self.high[axis] - self.low[axis] < w.max(h) {
                continue;
            }
            let mut order = boxes.clone();
            let middle = |b: &Box3| b.0[axis] + b.1[axis];
            order.sort_by(|(_, a), (_, b)| middle(a).total_cmp(&middle(b)));
            let mut after = vec![EMPTY; order.len() + 1];
            for (i, (_, own)) in order.iter().enumerate().rev() {
                after[i] = joined(after[i + 1], *own);
            }
            let mut before = EMPTY;
            for i in 1..order.len() {
                before = joined(before, order[i - 1].1);
                // Two of which one is much longer than the other help little.
                let halves = (before.1[axis] - before.0[axis])
                    .max(after[i].1[axis] - after[i].0[axis])
                    .max(0.0);
                let worth = if long {
                    halves
                } else {
                    cost(before) + cost(after[i])
                };
                if worth < best.0 {
                    let (one, other) = order.split_at(i);
                    let names = |part: &[(usize, Box3)]| part.iter().map(|(i, _)| *i).collect();
                    best = (worth, Some([names(one), names(other)]));
                }
            }
        }
        best.1
    }
}

/// The box around a triangle along these axes.
fn held(spot: &Spot, axes: &[Vec3; 3]) -> Box3 {
    spot.corners.iter().fold(EMPTY, |b, p| {
        let at = axes.map(|axis| dot(*p, axis));
        joined(b, (at, at))
    })
}

/// The two sides of a place, cut in the middle or beside it where most room is between what glows. `None` when it
/// is small.
fn halved(spots: &[Spot], all: &[usize]) -> Option<[Vec<usize>; 2]> {
    const AXES: [Vec3; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let mut boxes: Vec<(usize, Box3)> = (all.iter())
        .map(|i| (*i, held(&spots[*i], &AXES)))
        .collect();
    let (low, high) = boxes.iter().fold(EMPTY, |b, (_, own)| joined(b, *own));
    let axis = (0..3).max_by(|a, b| (high[*a] - low[*a]).total_cmp(&(high[*b] - low[*b])))?;
    if high[axis] - low[axis] <= PLACE || boxes.len() < 2 {
        return None;
    }
    let middle = |b: &Box3| b.0[axis] + b.1[axis];
    boxes.sort_by(|(_, a), (_, b)| middle(a).total_cmp(&middle(b)));
    let mut before = f32::NEG_INFINITY;
    let mut best = (f32::NEG_INFINITY, 1);
    let inner = boxes.len() / 4..=boxes.len() - boxes.len() / 4;
    for (i, (_, own)) in boxes.iter().enumerate() {
        let gap = own.0[axis] - before;
        if i > 0 && inner.contains(&i) && gap > best.0 {
            best = (gap, i);
        }
        before = before.max(own.1[axis]);
    }
    let (one, other) = boxes.split_at(best.1);
    Some([one, other].map(|part| part.iter().map(|(i, _)| *i).collect()))
}

/// Finds up to twelve flat groups among some of the triangles, and whether more would be no better.
fn grouped(spots: &[Spot], normals: &[Vec3], all: &[usize], long: f32) -> (Vec<Group>, bool) {
    let mut ways: [Vec<usize>; 6] = Default::default();
    for i in all {
        let normal = normals[*i];
        let axis = (0..3).max_by(|a, b| normal[*a].abs().total_cmp(&normal[*b].abs()));
        let axis = axis.unwrap_or(0);
        ways[2 * axis + usize::from(normal[axis] < 0.0)].push(*i);
    }
    let mut groups: Vec<Group> = (ways.into_iter())
        .filter(|all| !all.is_empty())
        .map(|all| Group::new(spots, normals, all))
        .collect();
    loop {
        let waste = |g: &Group| g.power * (1.0 - g.full.min(1.0) + 1e-3);
        let next = (0..groups.len())
            .filter(|i| !groups[*i].done && groups[*i].loose(long))
            .max_by(|a, b| waste(&groups[*a]).total_cmp(&waste(&groups[*b])));
        let Some(next) = next else {
            return (groups, true);
        };
        if groups.len() >= MOST {
            return (groups, false);
        }
        let Some(two) = groups[next].split(spots, long) else {
            groups[next].done = true;
            continue;
        };
        groups.swap_remove(next);
        groups.extend(two.map(|all| Group::new(spots, normals, all)));
    }
}

/// Panels that glow as these triangles do.
#[derive(Default)]
pub(super) struct Panels {
    pub all: Vec<Patch>,
    /// Which of the triangles they stand for.
    pub covered: Vec<bool>,
}

/// With `own_size` the triangles are about as large as in the world, and what is too large or too faint for a
/// lamp gets no panel. What is small and faint counts as covered all the same: few rays would meet it, and each
/// that does would make it as bright as if it were large.
pub(super) fn patches(spots: &[Spot], own_size: bool) -> Panels {
    let long = if own_size { LONG } else { f32::INFINITY };
    let mut out = Panels {
        covered: vec![false; spots.len()],
        ..Panels::default()
    };
    // Twice as long as the triangles are large.
    let normals: Vec<Vec3> = (spots.iter())
        .map(
            |Spot {
                 corners: [a, b, c], ..
             }| cross(sub(*b, *a), sub(*c, *a)),
        )
        .collect();
    let shine = |i: &usize| brightness(spots[*i].light) > 0.0 && length(normals[*i]) > 0.0;
    let mut groups: Vec<Group> = Vec::new();
    // Twelve panels are few for a street with all of its lanterns. Where they do not do, each half of the place
    // gets as many.
    let mut open = VecDeque::from([(0..spots.len()).filter(shine).collect::<Vec<_>>()]);
    while let Some(here) = open.pop_front() {
        let halves = if own_size && groups.len() + open.len() * MOST < MOST_IN_ALL {
            halved(spots, &here)
        } else {
            None
        };
        if let (Some(halves), true) = (&halves, here.len() > MANY) {
            open.extend(halves.clone());
            continue;
        }
        let (found, enough) = grouped(spots, &normals, &here, long);
        match halves {
            Some(halves) if !enough => open.extend(halves),
            _ => groups.extend(found),
        }
    }

    for group in groups {
        let [w, h] = group.sides();
        // An edge that nobody can see from the front still has some width.
        let [w, h] = [w, h].map(|v| v.max(0.005));
        let light = (group.all.iter()).fold([0.0; 3], |sum, i| {
            let share = 0.5 * length(normals[*i]) / (w * h);
            add(sum, spots[*i].light, share)
        });
        if own_size && w.min(h) > SMALL {
            continue;
        }
        for i in &group.all {
            out.covered[*i] = true;
        }
        if own_size && strongest(light) * w * h < LEAST {
            continue;
        }
        let [right, up, way] = group.axes;
        let middle: [f32; 2] = std::array::from_fn(|k| 0.5 * (group.low[k] + group.high[k]));
        let center = add(add([0.0; 3], right, middle[0]), up, middle[1]);
        let mut both = true;
        for i in &group.all {
            both &= spots[*i].both;
        }
        let patch = Patch {
            center: add(center, way, group.high[2]),
            across: right.map(|v| 0.5 * w * v),
            along: up.map(|v| 0.5 * h * v),
            light,
            full: 1.0,
        };
        out.all.push(patch);
        if both {
            out.all.push(Patch {
                center: add(center, way, group.low[2]),
                along: patch.along.map(|v| -v),
                ..patch
            });
        }
    }
    out.all = with_balls(out.all);
    out
}

/// Puts what surrounds something small together to one ball that gives as much light.
fn with_balls(mut patches: Vec<Patch>) -> Vec<Patch> {
    let mut out = Vec::new();
    while let Some(first) = patches.pop() {
        let mut group = vec![first];
        let mut middle = first.center;
        // How far it reaches from there.
        let end = |p: &Patch, middle: Vec3| {
            length(sub(p.center, middle)) + length(add(p.across, p.along, 1.0))
        };
        loop {
            let next = (0..patches.len())
                .min_by(|a, b| end(&patches[*a], middle).total_cmp(&end(&patches[*b], middle)));
            let Some(next) = next.filter(|i| end(&patches[*i], middle) < 2.0 * BALL) else {
                break;
            };
            group.push(patches.swap_remove(next));
            let share = 1.0 / group.len() as f32;
            middle = (group.iter()).fold([0.0; 3], |sum, p| add(sum, p.center, share));
        }
        let wide = group.iter().map(|p| end(p, middle)).fold(0.0, f32::max);
        // How much of it there is, and where it faces on the whole.
        let (mut area, mut way, mut light) = (0.0, [0.0; 3], [0.0; 3]);
        for p in &group {
            let face = cross(p.across, p.along).map(|v| 4.0 * v);
            area += length(face);
            way = add(way, face, 1.0);
            light = add(light, p.light, length(face));
        }
        if group.len() < 3 || wide > 1.5 * BALL || length(way) > 0.5 * area {
            out.extend(group);
            continue;
        }
        let radius = (area / (4.0 * std::f32::consts::PI)).sqrt();
        out.push(Patch {
            center: middle,
            across: [radius, 0.0, 0.0],
            full: (wide / radius).max(1.0),
            along: [0.0; 3],
            light: light.map(|v| v / area),
        });
    }
    out
}

fn range_of(color: Vec3) -> f32 {
    let range = (color.into_iter().fold(0.0, f32::max) / FAINT).sqrt();
    // In steps, so that shadow maps stay when it flickers.
    let step = (range.max(0.1).log2() * 2.0).ceil() * 0.5;
    step.exp2().min(FAR)
}

impl Patch {
    /// The lamp for it where `rows` put it.
    fn lamp(&self, rows: &Rows, shade: Vec3) -> PointLight {
        let turned = |v: Vec3| -> Vec3 {
            std::array::from_fn(|k| dot([rows[k][0], rows[k][1], rows[k][2]], v))
        };
        let [across, mut along] = [self.across, self.along].map(turned);
        let place = [rows[0][3], rows[1][3], rows[2][3]];
        let center = add(turned(self.center), place, 1.0);
        let shone = |area: f32| std::array::from_fn(|k| self.light[k] * shade[k] * area);
        if self.along == [0.0; 3] {
            let radius = length(across);
            // It shows a disc.
            let color = shone(std::f32::consts::PI * radius * radius);
            let range = range_of(color);
            return PointLight {
                position: center,
                color,
                range,
                radius,
                shadow: range >= SHADOWS,
                // It must not stand in its own light.
                clear: 1.1 * radius * self.full,
                ..PointLight::default()
            };
        }
        let out = turned(cross(self.across, self.along));
        let mut face = cross(across, along);
        // In a mirrored copy everything goes the other way round.
        if dot(face, out) < 0.0 {
            along = along.map(|v| -v);
            face = face.map(|v| -v);
        }
        let area = 4.0 * length(face);
        let way = unit(face, [0.0, 1.0, 0.0]);
        let color = shone(area);
        let range = range_of(color);
        PointLight {
            // Away from its own surface, and from what frames it.
            position: add(center, way, 0.01),
            color,
            range,
            panel: Some(Panel { across, along }),
            shadow: range >= SHADOWS,
            ..PointLight::default()
        }
    }
}

/// Lamps for all that is small and glows, and takes the light that they give from the rest. Whatever has a lamp
/// next to it goes without: that is there for the same light.
pub(super) fn gather(things: &mut [Placed], own: &[PointLight]) -> Vec<PointLight> {
    let mut out = Vec::new();
    let known = |lamp: &PointLight| {
        let sides = (lamp.panel).map_or([[0.0; 3]; 2], |p| [p.across, p.along]);
        own.iter().any(|l| {
            // From the nearest place on it.
            let mut gap = sub(l.position, lamp.position);
            for side in sides {
                let share = dot(gap, side) / dot(side, side).max(1e-12);
                gap = add(gap, side, -share.clamp(-1.0, 1.0));
            }
            l.range > 0.0 && l.color.iter().any(|c| *c > 0.0) && dot(gap, gap) < BESIDE * BESIDE
        })
    };
    for thing in things {
        let lamps = |all: &[Patch], shade: Vec3| -> Vec<PointLight> {
            all.iter()
                .map(|p| p.lamp(thing.lamps.as_ref().unwrap_or(&thing.transform), shade))
                .collect()
        };
        if !thing.shape.glows.is_empty() {
            out.extend(lamps(&thing.shape.glows, [1.0; 3]));
        }
        if brightness(thing.glow) <= 0.0 {
            continue;
        }
        let [low, high] = thing.shape.span(&thing.transform);
        if (0..3).all(|k| high[k] - low[k] > THICK) {
            continue;
        }
        let whole = lamps(thing.shape.evenly(), thing.glow);
        let small = |l: &PointLight| {
            // Balls always are.
            let sides = l.panel.map(|p| length(p.across).min(length(p.along)));
            sides.is_none_or(|side| 2.0 * side <= SMALL)
        };
        if !whole.is_empty() && whole.iter().all(small) {
            thing.has_lamps = true;
            out.extend(whole.into_iter().filter(|l| strongest(l.color) >= LEAST));
        }
    }
    out.retain(|lamp| !known(lamp));
    out
}

/// Pictures of a channel each for the shadows of round lamps.
pub(super) const CHANNELS: usize = 4;

/// Lamps for a picture.
#[derive(Default)]
pub(super) struct Chosen {
    /// Round ones that can light each pixel for itself, with the channel that has their shadow. At each place that
    /// one of each channel does which gives the most there.
    pub sharp: Vec<(PointLight, usize)>,
    /// All others, whose light is found for one pixel in four.
    pub rest: Vec<PointLight>,
}

/// The `most` of them that matter most in the picture, up to `sharp` of which light each pixel for itself. Before one
/// goes it fades, and one that stops being sharp is among both for a while.
pub(super) fn chosen(all: &[PointLight], view: &View, [most, sharp]: [usize; 2]) -> Chosen {
    let mut seen: Vec<(f32, &PointLight)> = (all.iter())
        .filter(|l| {
            let (center, radius) = lamps::reach(l);
            view.sees(center, radius)
        })
        .map(|l| {
            let gap = sub(l.position, view.eye);
            (brightness(l.color) / (dot(gap, gap) + 1.0), l)
        })
        .collect();
    seen.sort_by(|(a, _), (b, _)| b.total_cmp(a));
    let last = seen.get(most).map_or(0.0, |(worth, _)| *worth);
    seen.truncate(most);
    let share = |worth: f32, last: f32| ((worth / last.max(1e-12) - 1.0) * 2.0).clamp(0.0, 1.0);
    let with = |lamp: &PointLight, share: f32| PointLight {
        color: lamp.color.map(|c| c * share),
        ..*lamp
    };
    let round: Vec<_> = (seen.iter().copied())
        .filter(|(_, l)| l.panel.is_none() && l.shadow)
        .collect();
    let end = round.get(sharp).map_or(0.0, |(worth, _)| *worth);
    let mut out = Chosen::default();
    let mut next = 0;
    for (worth, lamp) in seen {
        let whole = share(worth, last);
        let mut own = 0.0;
        if round.get(next).is_some_and(|(_, l)| std::ptr::eq(*l, lamp)) {
            if next < sharp {
                own = share(worth, end);
            }
            next += 1;
        }
        if own > 0.0 {
            // Where the next lamp with the same is as far away as can be.
            let gap = |channel: usize| {
                let same = out.sharp.iter().filter(|(_, theirs)| *theirs == channel);
                let gaps = same.map(|(l, _)| length(sub(l.position, lamp.position)));
                gaps.fold(f32::MAX, f32::min)
            };
            let channel = (0..CHANNELS)
                .rev()
                .max_by(|a, b| gap(*a).total_cmp(&gap(*b)))
                .unwrap_or(0);
            out.sharp.push((with(lamp, whole * own), channel));
        }
        if own < 1.0 {
            out.rest.push(with(lamp, whole * (1.0 - own)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both triangles of a rectangle.
    fn sheet(center: Vec3, across: Vec3, along: Vec3, light: Vec3) -> [Spot; 2] {
        let at = |u: f32, v: f32| add(add(center, across, u), along, v);
        let [a, b, c, d] = [at(-1.0, -1.0), at(1.0, -1.0), at(1.0, 1.0), at(-1.0, 1.0)];
        [[a, b, c], [a, c, d]].map(|corners| Spot {
            corners,
            light,
            both: false,
        })
    }

    fn power(patches: &[Patch]) -> f32 {
        (patches.iter())
            .map(|p| 4.0 * length(cross(p.across, p.along)) * brightness(p.light))
            .sum()
    }

    #[test]
    fn windows_beside_each_other_get_a_panel_each() {
        let spots: Vec<Spot> = (0..5)
            .flat_map(|i| {
                let center = [3.0 * i as f32, 2.0, 0.5];
                sheet(center, [0.5, 0.0, 0.0], [0.0, 0.8, 0.0], [2.0, 1.5, 1.0])
            })
            .collect();
        let panels = patches(&spots, true);
        assert_eq!(panels.all.len(), 5);
        assert!(panels.covered.iter().all(|c| *c));
        for panel in &panels.all {
            assert!((panel.light[0] - 2.0).abs() < 1e-3, "{panel:?}");
            let face = unit(cross(panel.across, panel.along), [0.0; 3]);
            assert!(face[2] > 0.999 && (panel.center[2] - 0.5).abs() < 1e-4);
        }
    }

    #[test]
    fn a_turned_slab_gives_its_light_to_every_side() {
        let (s, c) = 0.4_f32.sin_cos();
        let [x, y, z] = [
            [1.2 * c, 0.0, 1.2 * s],
            [0.0, 0.1, 0.0],
            [-0.3 * s, 0.0, 0.3 * c],
        ];
        let back = |v: Vec3| v.map(|v| -v);
        let light = [3.0, 1.0, 0.2];
        let sides = [
            (y, z, x),
            (back(y), x, z),
            (x, y, z),
            (back(x), z, y),
            (z, x, y),
            (back(z), y, x),
        ];
        let spots: Vec<Spot> = (sides.iter())
            .flat_map(|(at, across, along)| sheet(*at, *across, *along, light))
            .collect();
        let panels = patches(&spots, true).all;
        assert_eq!(panels.len(), 6);
        let area = 8.0 * (1.2 * 0.1 + 0.1 * 0.3 + 1.2 * 0.3);
        assert!((power(&panels) / (area * brightness(light)) - 1.0).abs() < 1e-3);
    }

    #[test]
    fn a_bulb_is_one_ball_and_two_apart_are_two() {
        let mut spots = Vec::new();
        for x in [0.0, 2.0] {
            for (axis, side) in (0..3).flat_map(|k| [1.0_f32, -1.0].map(|s| (k, s))) {
                let mut faces = [[0.0; 3]; 3];
                faces[0][axis] = 0.1 * side;
                faces[1][(axis + 1) % 3] = 0.1;
                faces[2][(axis + 2) % 3] = 0.1 * side;
                let at = add(faces[0], [x, 1.0, 0.0], 1.0);
                spots.extend(sheet(at, faces[1], faces[2], [4.0; 3]));
            }
        }
        let panels = patches(&spots, true).all;
        assert_eq!(panels.len(), 2, "{panels:?}");
        let still = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        for panel in panels {
            let lamp = panel.lamp(&still, [1.0; 3]);
            assert!(lamp.panel.is_none() && (lamp.position[1] - 1.0).abs() < 1e-4);
            // On average something convex shows a quarter of its surface.
            assert!((lamp.color[0] / 0.24 - 1.0).abs() < 1e-3, "{lamp:?}");
        }
    }

    #[test]
    fn a_street_in_one_model_has_a_lamp_for_each_lantern() {
        // Forty panes at two heights along two hundred metres.
        let spots: Vec<Spot> = (0..40)
            .flat_map(|i| {
                let center = [5.0 * i as f32, 3.0 + (i % 2) as f32, (i % 3) as f32];
                sheet(center, [0.1, 0.0, 0.0], [0.0, 0.2, 0.0], [8.0, 5.0, 2.0])
            })
            .collect();
        let panels = patches(&spots, true);
        assert_eq!(panels.all.len(), 40);
        assert!(panels.covered.iter().all(|c| *c));
        for panel in &panels.all {
            assert!((panel.light[0] - 8.0).abs() < 1e-3, "{panel:?}");
        }
        // As a whole it may have any size, and gets no more than before.
        assert!(patches(&spots, false).all.len() <= MOST);
    }

    #[test]
    fn lamps_next_to_each_other_have_channels_of_their_own_and_change_places_softly() {
        let view = View::new(
            &super::super::Camera::look_at([0.0, 2.0, 0.0], [0.0, 2.0, 1.0], 1.0),
            1.5,
        );
        let street = |step: f32| -> Vec<PointLight> {
            (0..12)
                .map(|i| PointLight {
                    position: [(i % 2) as f32 * 6.0 - 3.0, 3.0, 4.0 + 5.0 * i as f32 - step],
                    color: [9.0, 3.0, 1.0],
                    range: 9.0,
                    shadow: true,
                    ..PointLight::default()
                })
                .collect()
        };
        let mut before: Option<Vec<f32>> = None;
        let mut most = 0;
        for i in 0..200 {
            let all = street(i as f32 * 0.02);
            let Chosen { sharp, rest } = chosen(&all, &view, [32, 16]);
            most = most.max(sharp.len());
            for (i, (a, channel)) in sharp.iter().enumerate() {
                for (b, other) in &sharp[..i] {
                    let gap = sub(a.position, b.position);
                    assert!(channel != other || length(gap) > 7.0, "{gap:?}");
                }
            }
            // How much of each is sharp, and that nothing is lost.
            let part = |lamp: &PointLight, all: &mut dyn Iterator<Item = &PointLight>| -> f32 {
                all.filter(|l| l.position == lamp.position)
                    .map(|l| l.color[0] / 9.0)
                    .sum()
            };
            let shares: Vec<f32> = (all.iter())
                .map(|lamp| {
                    let own = part(lamp, &mut sharp.iter().map(|(l, _)| l));
                    let whole = own + part(lamp, &mut rest.iter());
                    assert!(whole < 1e-6 || (whole - 1.0).abs() < 1e-4, "{whole}");
                    own
                })
                .collect();
            if let Some(before) = &before {
                for (a, b) in before.iter().zip(&shares) {
                    assert!((a - b).abs() < 0.1, "{a} {b} at {i}");
                }
            }
            before = Some(shares);
        }
        assert!(most > 2 * CHANNELS, "{most}");
    }

    #[test]
    fn a_wall_of_many_parts_is_left_to_the_probes() {
        let part = |i: usize| {
            let center = [(i % 40) as f32 + 0.5, (i / 40) as f32 + 0.5, 0.0];
            sheet(center, [0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [1.0; 3])
        };
        let spots: Vec<Spot> = (0..40 * 20).flat_map(part).collect();
        let panels = patches(&spots, true);
        assert!(panels.all.is_empty() && panels.covered.iter().all(|c| !c));
    }

    #[test]
    fn a_wall_is_left_to_the_probes() {
        let spots = sheet([0.0; 3], [3.0, 0.0, 0.0], [0.0, 2.0, 0.0], [1.0; 3]);
        let panels = patches(&spots, true);
        assert!(panels.all.is_empty() && !panels.covered[0]);
    }

    #[test]
    fn a_tiny_bulb_is_never_left_to_the_probes() {
        let bulb = |blue: f32| {
            let light = [0.0, 0.0, blue];
            patches(
                &sheet([0.0; 3], [0.02, 0.0, 0.0], [0.0, 0.02, 0.0], light),
                true,
            )
        };
        // Too faint for a lamp, but so bright from close up that one ray would make a whole house blue.
        let faint = bulb(5.0);
        assert!(faint.all.is_empty() && faint.covered.iter().all(|c| *c));
        // Blue counts for little in how bright something is, and still colours what is near it.
        let bright = bulb(20.0);
        assert!(!bright.all.is_empty() && bright.covered.iter().all(|c| *c));
    }
}
