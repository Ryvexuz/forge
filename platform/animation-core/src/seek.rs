//! Looks through hours of recorded movement for the moment that fits best to how somebody stands
//! and where they want to go. This is known as motion matching.
//!
//! Every moment of the clips is a point: where the figure gets to within the next second, how it is
//! turned then, where its feet are and how fast they go. What is wanted is such a point as well, and
//! the nearest moment of the clips is played. The points are kept in boxes of 16 and of 64 moments,
//! and a box that is farther away than the best so far is skipped.

use crate::AnimError;
use crate::math::{Transform, Vec3};
use crate::motion::{BoundClip, RootMotion, rotate_yaw};
use crate::skeleton::Skeleton;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Moments of a clip in a second.
pub(crate) const RATE: f64 = 30.0;
/// Seconds ahead at which the way is compared.
const AHEAD: [f64; 3] = [1.0 / 3.0, 2.0 / 3.0, 1.0];
/// Numbers of the way: a place and a direction for each.
pub(crate) const WAY: usize = AHEAD.len() * 4;
/// Numbers of each joint: its place and its speed.
const PER_JOINT: usize = 6;
/// A clip that ends is not entered in its last seconds.
const TAIL: f64 = 0.3;
/// Speeds are measured over so many seconds.
const MOMENT: f64 = 1.0 / 60.0;
/// Moments this close to the one that plays are not worth a jump.
const NEAR: usize = 6;
const SMALL: usize = 16;
const LARGE: usize = 64;

/// How much each sort of number counts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Weights {
    /// The way ahead, next to the pose.
    pub way: f64,
}

const PLACE_AHEAD: f64 = 1.0;
const TURN_AHEAD: f64 = 1.5;
const JOINT_PLACE: f64 = 0.75;
const JOINT_SPEED: f64 = 1.0;
const OWN_SPEED: f64 = 1.0;

#[derive(Debug, Clone, Copy)]
struct Span {
    /// Its place in the list of clips of the graph.
    clip: usize,
    first: usize,
    count: usize,
    /// So many from the first can be entered.
    open: usize,
}

/// Moments that follow each other in one clip.
#[derive(Debug)]
struct Run {
    first: usize,
    count: usize,
}

/// The moments of some clips.
#[derive(Debug)]
pub(crate) struct Moments {
    joints: Vec<usize>,
    parents: Vec<Option<usize>>,
    width: usize,
    spans: Vec<Span>,
    /// `width` numbers for each moment, scaled so that all sorts count as they should.
    points: Vec<f32>,
    scale: Vec<f64>,
    /// The first small box in each large one, and how many it has.
    large: Vec<(usize, usize)>,
    small: Vec<Run>,
    /// The lowest and highest corner of each box, one after the other.
    large_ends: Vec<f32>,
    small_ends: Vec<f32>,
}

/// Where somebody wants to go, in their own space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Wish {
    /// Metres per second.
    pub velocity: Vec3,
    /// How far they want to turn from where they look, in radians about `+Y`.
    pub turn: f64,
    /// Within so many seconds they are half way there.
    pub half: f64,
}

/// A pose and the one before it.
pub(crate) struct Going<'a> {
    pub now: &'a [Transform],
    pub before: &'a [Transform],
    /// What the character did in between, in the frame of the one before.
    pub root: RootMotion,
    pub seconds: f64,
}

/// What somebody does who looks for another moment.
pub(crate) enum Now<'a> {
    /// They play a moment of a clip.
    Moment(usize, f64),
    Pose(Going<'a>),
    /// Nobody has seen them yet.
    Nothing,
}

/// Room to look in, so that looking takes no new memory.
#[derive(Debug, Default)]
pub(crate) struct Room {
    /// What is wanted, as [`Moments::wanted`] has it.
    pub wanted: Vec<f32>,
    /// Large boxes, the nearest first.
    order: BinaryHeap<Reverse<(u32, u32)>>,
}

/// A moment that was found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Found {
    /// The place of the clip in the list that the moments were made of.
    pub clip: usize,
    pub time: f64,
    pub cost: f32,
}

impl Wish {
    /// Where somebody gets who moves with these speeds now and has their way.
    fn ahead(&self, velocity: Vec3, spin: f64) -> [RootMotion; AHEAD.len()] {
        let y = 2.0 * std::f64::consts::LN_2 / self.half.max(1e-3);
        AHEAD.map(|t| {
            let fades = (-y * t).exp();
            // A critically damped spring for the speed, added up.
            let off = velocity - self.velocity;
            let push = off * y;
            let way = push * (1.0 / (y * y)) + off * (1.0 / y) + self.velocity * t
                - (push * (1.0 / (y * y)) + (off + push * t) * (1.0 / y)) * fades;
            let turn = self.turn + fades * (-self.turn + (spin - self.turn * y) * t);
            RootMotion {
                translation: Vec3::new(way.x, 0.0, way.z),
                yaw: turn,
            }
        })
    }

    /// The way, as [`Moments`] has it.
    pub fn way(&self, velocity: Vec3, spin: f64) -> [f64; WAY] {
        numbers(self.ahead(velocity, spin))
    }
}

fn numbers(way: [RootMotion; AHEAD.len()]) -> [f64; WAY] {
    let mut out = [0.0; WAY];
    for (out, at) in out.as_chunks_mut::<4>().0.iter_mut().zip(way) {
        let front = rotate_yaw(at.yaw, Vec3::Z);
        *out = [at.translation.x, at.translation.z, front.x, front.z];
    }
    out
}

fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

const LANES: usize = 8;

/// Adds up squares eight at a time, which compilers turn into vector instructions. `off` gets the
/// numbers of a column from each list.
#[inline(always)]
fn squares<const N: usize>(lists: [&[f32]; N], off: impl Fn([f32; N]) -> f32) -> f32 {
    let mut sums = [0.0_f32; LANES];
    let blocks = lists.map(|list| list.as_chunks::<LANES>());
    for block in 0..blocks[0].0.len() {
        let lists = blocks.map(|(blocks, _)| &blocks[block]);
        for (lane, sum) in sums.iter_mut().enumerate() {
            let off = off(lists.map(|list| list[lane]));
            *sum += off * off;
        }
    }
    let rests = blocks.map(|(_, rest)| rest);
    for (lane, sum) in sums.iter_mut().enumerate().take(rests[0].len()) {
        let off = off(rests.map(|rest| rest[lane]));
        *sum += off * off;
    }
    sums.iter().sum()
}

fn far(point: &[f32], from: &[f32]) -> f32 {
    squares([&point[..from.len()], from], |[a, b]| a - b)
}

/// How far a point is from a box at least. The box has its lowest corner first and then its
/// highest, both with all columns.
fn far_from_box(ends: &[f32], from: &[f32]) -> f32 {
    let (low, high) = ends.split_at(ends.len() / 2);
    let more = |a: f32, b: f32| if a > b { a } else { b };
    let lists = [&low[..from.len()], &high[..from.len()], from];
    squares(lists, |[low, high, at]| {
        more(more(low - at, at - high), 0.0)
    })
}

impl Moments {
    /// `clips` are places in `all`.
    pub fn new(
        skeleton: &Skeleton,
        all: &[BoundClip],
        clips: &[usize],
        joints: Vec<usize>,
        weights: Weights,
    ) -> Result<Self, AnimError> {
        let width = WAY + 2 + joints.len() * PER_JOINT;
        let mut out = Self {
            joints,
            parents: skeleton.joints.iter().map(|joint| joint.parent).collect(),
            width,
            spans: Vec::with_capacity(clips.len()),
            points: Vec::new(),
            scale: vec![1.0; width],
            large: Vec::new(),
            small: Vec::new(),
            large_ends: Vec::new(),
            small_ends: Vec::new(),
        };
        let mut points: Vec<f64> = Vec::new();
        let mut now = skeleton.rest_pose().locals;
        let mut next = now.clone();
        for &clip in clips {
            let bound = &all[clip];
            let (long, looping) = (bound.map.duration, bound.map.looping);
            let first = points.len() / width;
            let count = if looping {
                (long * RATE - 1e-6).ceil() as usize
            } else {
                (long * RATE + 1e-6).floor() as usize + 1
            };
            for i in 0..count {
                let time = i as f64 / RATE;
                points.extend(numbers(
                    AHEAD.map(|ahead| bound.root_delta(time, time + ahead)),
                ));
                // At the end there is only what was before.
                let from = if looping {
                    time
                } else {
                    time.min(long - MOMENT).max(0.0)
                };
                bound.sample(from, None, &mut now);
                bound.sample(from + MOMENT, None, &mut next);
                let going = Going {
                    now: &next,
                    before: &now,
                    root: bound.root_delta(from, from + MOMENT),
                    seconds: MOMENT,
                };
                let (mut speeds, mut still) = (Vec::new(), Vec::new());
                out.pose(&going, |v| speeds.push(v));
                bound.sample(time, None, &mut now);
                let stands = Going {
                    now: &now,
                    before: &now,
                    root: RootMotion::ZERO,
                    seconds: MOMENT,
                };
                out.pose(&stands, |v| still.push(v));
                points.extend(&speeds[..2]);
                for (place, speed) in (still[2..].as_chunks::<PER_JOINT>().0.iter())
                    .zip(speeds[2..].as_chunks::<PER_JOINT>().0)
                {
                    points.extend(&place[..3]);
                    points.extend(&speed[3..]);
                }
            }
            let open = if looping {
                count
            } else {
                // One that is very short is entered at its beginning.
                (((long - TAIL) * RATE).floor().max(0.0) as usize + 1).min(count)
            };
            out.spans.push(Span {
                clip,
                first,
                count,
                open,
            });
        }
        if let Some(bad) = points.iter().position(|v| !v.is_finite()) {
            return Err(AnimError::NonFinite(format!("moment {}", bad / width)));
        }
        out.weigh(&points, weights);
        out.points = (points.chunks(width))
            .flat_map(|point| point.iter().zip(&out.scale).map(|(v, s)| (v * s) as f32))
            .collect();
        out.pack();
        Ok(out)
    }

    /// Makes numbers of one sort spread as widely as those of another, times how much they count.
    fn weigh(&mut self, points: &[f64], weights: Weights) {
        let count = (points.len() / self.width) as f64;
        let mut sorts: Vec<(Vec<usize>, f64)> = Vec::new();
        for i in 0..AHEAD.len() {
            sorts.push((vec![4 * i, 4 * i + 1], PLACE_AHEAD * weights.way));
            sorts.push((vec![4 * i + 2, 4 * i + 3], TURN_AHEAD * weights.way));
        }
        sorts.push((vec![WAY, WAY + 1], OWN_SPEED));
        for i in 0..self.joints.len() {
            let first = WAY + 2 + i * PER_JOINT;
            sorts.push(((first..first + 3).collect(), JOINT_PLACE));
            sorts.push(((first + 3..first + 6).collect(), JOINT_SPEED));
        }
        for (sort, weight) in sorts {
            let spread = |column: usize| {
                let all = points.iter().skip(column).step_by(self.width);
                let mean = all.clone().sum::<f64>() / count;
                (all.map(|v| (v - mean) * (v - mean)).sum::<f64>() / count).sqrt()
            };
            let mean = sort.iter().map(|c| spread(*c)).sum::<f64>() / sort.len() as f64;
            // What is the same everywhere cannot tell moments apart, and still counts in metres.
            let scale = weight / mean.max(0.05);
            for column in sort {
                self.scale[column] = scale;
            }
        }
    }

    fn pack(&mut self) {
        let mut large = Vec::new();
        for (size, boxes, ends) in [
            (SMALL, &mut self.small, &mut self.small_ends),
            (LARGE, &mut large, &mut self.large_ends),
        ] {
            for span in &self.spans {
                for first in (span.first..span.first + span.open).step_by(LARGE) {
                    let last = (first + LARGE).min(span.first + span.open);
                    for first in (first..last).step_by(size) {
                        let count = size.min(last - first);
                        boxes.push(Run { first, count });
                        let inside = &self.points[first * self.width..(first + count) * self.width];
                        for (pick, from) in [
                            (f32::min as fn(f32, f32) -> f32, f32::INFINITY),
                            (f32::max, f32::NEG_INFINITY),
                        ] {
                            ends.extend((0..self.width).map(|column| {
                                let all = inside.iter().skip(column).step_by(self.width);
                                all.copied().fold(from, pick)
                            }));
                        }
                    }
                }
            }
        }
        let mut first = 0;
        for run in large {
            let count = run.count.div_ceil(SMALL);
            self.large.push((first, count));
            first += count;
        }
    }

    /// Where a joint is in the space of the character.
    fn place(&self, joint: usize, pose: &[Transform]) -> Vec3 {
        let mut at = pose[joint].translation;
        let mut above = self.parents[joint];
        while let Some(joint) = above {
            let local = pose[joint];
            at = local.translation + local.rotation.rotate_vec3(at * local.scale);
            above = self.parents[joint];
        }
        at
    }

    /// Gives the numbers of a pose one after the other, not scaled: how fast the character goes, and
    /// its joints.
    fn pose(&self, going: &Going, mut put: impl FnMut(f64)) {
        let per = 1.0 / going.seconds;
        // From the space of the pose before to that of the one now.
        let back = |v: Vec3| rotate_yaw(-going.root.yaw, v) * per;
        let own = back(flat(going.root.translation));
        put(own.x);
        put(own.z);
        for &joint in &self.joints {
            let now = self.place(joint, going.now);
            let there = going.root.translation + rotate_yaw(going.root.yaw, now);
            let speed = back(there - self.place(joint, going.before));
            now.to_array()
                .into_iter()
                .chain(speed.to_array())
                .for_each(&mut put);
        }
    }

    fn span_of(&self, clip: usize) -> &Span {
        &self.spans[clip]
    }

    /// The nearest moment of a clip.
    fn moment(&self, clip: usize, time: f64) -> usize {
        let span = self.span_of(clip);
        let at = (time * RATE).round().max(0.0) as usize;
        // The end of a loop is its beginning.
        span.first + if at < span.count { at } else { span.count - 1 }
    }

    /// The clip of the graph at a place in the list of these.
    pub fn clip(&self, clip: usize) -> usize {
        self.spans[clip].clip
    }

    /// Everything that can be compared about somebody who goes this way. What they do now is a moment
    /// of a clip or any pose. Without that only the way counts.
    pub fn wanted(&self, way: [f64; WAY], now: &Now, out: &mut Vec<f32>) {
        out.clear();
        let scaled = |(v, scale): (f64, &f64)| (v * scale) as f32;
        out.extend(way.into_iter().zip(&self.scale).map(scaled));
        match now {
            Now::Moment(clip, time) => {
                let first = self.moment(*clip, *time) * self.width;
                out.extend(&self.points[first + WAY..first + self.width]);
            }
            Now::Pose(going) => {
                self.pose(going, |v| out.push((v * self.scale[out.len()]) as f32));
            }
            Now::Nothing => {}
        }
    }

    /// How badly a moment fits.
    pub fn cost(&self, wanted: &[f32], (clip, time): (usize, f64)) -> f32 {
        let first = self.moment(clip, time) * self.width;
        far(&self.points[first..], wanted)
    }

    /// The moment that fits best to what is wanted, and better than `most`. `near` leaves out what is near to a moment
    /// that plays already.
    pub fn find(&self, room: &mut Room, most: f32, near: Option<(usize, f64)>) -> Option<Found> {
        let wanted = &room.wanted[..];
        let near = near.map(|(clip, time)| (self.span_of(clip), self.moment(clip, time)));
        let is_near = |at: usize| {
            near.is_some_and(|(span, now)| {
                let off = at.abs_diff(now);
                // The end of a loop is next to its beginning.
                let off = if span.open == span.count {
                    off.min(span.count - off.min(span.count))
                } else {
                    off
                };
                (span.first..span.first + span.count).contains(&at) && off <= NEAR
            })
        };
        let (mut best, mut cost) = (None, most);
        let ends = |all: &[f32], i: usize| {
            far_from_box(&all[2 * i * self.width..2 * (i + 1) * self.width], wanted)
        };
        // The boxes that may have the best come first, and soon no other can have it.
        let mut order = std::mem::take(&mut room.order).into_vec();
        order.clear();
        for i in 0..self.large.len() {
            let off = ends(&self.large_ends, i);
            if off < cost {
                // Numbers that are not negative are in the same order as their bits.
                order.push(Reverse((off.to_bits(), i as u32)));
            }
        }
        let mut heap = BinaryHeap::from(order);
        while let Some(Reverse((off, large))) = heap.pop() {
            if f32::from_bits(off) >= cost {
                break;
            }
            let (first, count) = self.large[large as usize];
            for i in first..first + count {
                if ends(&self.small_ends, i) >= cost {
                    continue;
                }
                let part = &self.small[i];
                for at in part.first..part.first + part.count {
                    let off = far(&self.points[at * self.width..], wanted);
                    if off < cost && !is_near(at) {
                        (best, cost) = (Some(at), off);
                    }
                }
            }
        }
        room.order = heap;
        let at = best?;
        let clip = self.spans.partition_point(|span| span.first <= at) - 1;
        Some(Found {
            clip,
            time: (at - self.spans[clip].first) as f64 / RATE,
            cost,
        })
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.points.len() / self.width
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::{SampledClip, SampledJointTrack, TrackKeys};
    use crate::math::{Mat4, Quat};
    use crate::motion::{Keys, RootMotionDef, Use};
    use crate::skeleton::Joint;

    /// Numbers that look random, from 0 to 1.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self) -> f64 {
            self.0 = (self.0.wrapping_mul(6_364_136_223_846_793_005)).wrapping_add(1_442_695_040);
            (self.0 >> 33) as f64 / f64::from(1_u32 << 31)
        }
    }

    fn skeleton() -> Skeleton {
        let joint = |name: &str, parent, at| Joint {
            name: name.to_owned(),
            parent,
            rest: Transform {
                translation: at,
                ..Transform::IDENTITY
            },
            inverse_bind: Mat4::IDENTITY,
        };
        Skeleton::new(vec![
            joint("root", None, Vec3::ZERO),
            joint("knee", Some(0), Vec3::new(0.1, 0.5, 0.0)),
            joint("foot", Some(1), Vec3::new(0.0, -0.5, 0.0)),
        ])
        .unwrap()
    }

    /// Somebody who wanders about and swings a leg.
    fn wander(name: &str, seconds: f64, dice: &mut Dice) -> SampledClip {
        let count = (seconds * 10.0) as usize;
        let (mut at, mut yaw, mut speed) = (Vec3::ZERO, 0.0, 1.0);
        let (mut places, mut turns, mut knee) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..=count {
            let time = i as f64 * 0.1;
            places.push((time, at));
            turns.push((time, Quat::from_axis_angle(Vec3::Y, yaw)));
            let swing = (time * 5.0).sin() * 0.5 * speed;
            knee.push((time, Quat::from_axis_angle(Vec3::X, swing)));
            speed = (speed + dice.roll() - 0.5).clamp(0.0, 3.0);
            yaw += dice.roll() * 0.4 - 0.2;
            at += rotate_yaw(yaw, Vec3::Z) * (speed * 0.1);
        }
        let track = |joint: &str, places, turns| SampledJointTrack {
            joint_name: joint.to_owned(),
            translation: places,
            rotation: Some(TrackKeys::Linear(turns)),
            scale: None,
        };
        SampledClip {
            name: name.to_owned(),
            duration: count as f64 * 0.1,
            tracks: vec![
                track("root", Some(TrackKeys::Linear(places)), turns),
                track("knee", None, knee),
            ],
            recording: None,
        }
    }

    fn moments(dice: &mut Dice) -> Moments {
        let skeleton = skeleton();
        let root = RootMotionDef {
            joint: "root".to_owned(),
            vertical: false,
            rotation: true,
        };
        let clips: Vec<BoundClip> = [("a", 61.3, false), ("b", 0.2, false), ("c", 33.0, true)]
            .map(|(name, seconds, looping)| {
                let clip = wander(name, seconds, dice);
                let keys = Keys::new(&clip, &skeleton, Some(&root)).unwrap();
                let usage = Use {
                    name,
                    duration: clip.duration,
                    looping,
                    markers: &[],
                    root: Some(&root),
                    mirror: None,
                };
                BoundClip::new(&keys, &skeleton, &usage).unwrap()
            })
            .into();
        Moments::new(&skeleton, &clips, &[2, 0, 1], vec![2], Weights { way: 1.0 }).unwrap()
    }

    #[test]
    fn the_boxes_leave_out_nothing_that_fits() {
        let mut dice = Dice(7);
        let moments = moments(&mut dice);
        assert_eq!(moments.len(), 990 + 1840 + 7);
        let mut room = Room::default();
        for round in 0..300 {
            let wish = Wish {
                velocity: Vec3::new(dice.roll() * 2.0 - 1.0, 0.0, dice.roll() * 4.0 - 1.0),
                turn: dice.roll() * 4.0 - 2.0,
                half: 0.2,
            };
            let way = wish.way(Vec3::new(0.0, 0.0, dice.roll() * 3.0), dice.roll() - 0.5);
            let clip = (dice.roll() * 3.0) as usize;
            let time = dice.roll() * [32.0, 61.0, 0.2][clip];
            let now = match round % 3 {
                0 => Now::Nothing,
                _ => Now::Moment(clip, time),
            };
            moments.wanted(way, &now, &mut room.wanted);
            let near = (round % 3 == 2).then_some((clip, time));
            let found = moments.find(&mut room, f32::INFINITY, near).unwrap();
            // The same without boxes.
            let mut best = (f32::INFINITY, 0, 0);
            for (i, span) in moments.spans.iter().enumerate() {
                for at in 0..span.open {
                    let same = near.filter(|(clip, _)| *clip == i);
                    let off = same.map_or(usize::MAX, |(clip, time)| {
                        let now = moments.moment(clip, time) - moments.spans[clip].first;
                        let off = now.abs_diff(at);
                        if clip == 0 { off.min(990 - off) } else { off }
                    });
                    let cost = moments.cost(&room.wanted, (i, at as f64 / RATE));
                    if cost < best.0 && off > NEAR {
                        best = (cost, i, at);
                    }
                }
            }
            assert_eq!((found.cost, found.clip), (best.0, best.1), "round {round}");
            assert!((found.time * RATE - best.2 as f64).abs() < 1e-6);
            assert!(moments.find(&mut room, best.0, near).is_none());
        }
    }

    #[test]
    fn a_moment_finds_itself() {
        let mut dice = Dice(3);
        let moments = moments(&mut dice);
        let mut room = Room::default();
        for clip in 0..2 {
            for i in 0..200 {
                let at = (moments.spans[clip].first + i) * moments.width;
                room.wanted.clear();
                room.wanted.extend(&moments.points[at..at + moments.width]);
                let found = moments.find(&mut room, f32::INFINITY, None).unwrap();
                assert!(found.cost < 1e-9 && found.clip == clip);
                assert!((found.time - i as f64 / RATE).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn the_way_ahead_gets_to_what_is_wanted() {
        let wish = Wish {
            velocity: Vec3::new(1.0, 0.0, -2.0),
            turn: 0.8,
            half: 0.1,
        };
        let speed = Vec3::new(-0.5, 0.0, 3.0);
        let [_, a, b] = wish.ahead(speed, 0.4);
        let gone = (b.translation - a.translation) * 3.0;
        assert!((gone - wish.velocity).length() < 0.02, "{gone:?}");
        assert!((b.yaw - wish.turn).abs() < 1e-3, "{}", b.yaw);
        // The same in small steps of the spring that this adds up.
        let y = 2.0 * std::f64::consts::LN_2 / wish.half;
        let (mut at, mut v, mut push) = (Vec3::ZERO, speed, Vec3::ZERO);
        let step = 1e-5;
        for _ in 0..(1.0 / 3.0 / step) as usize {
            let force = (wish.velocity - v) * (y * y) - push * (2.0 * y);
            push += force * step;
            v += push * step;
            at += v * step;
        }
        let first = wish.ahead(speed, 0.4)[0].translation;
        assert!((at - first).length() < 1e-3, "{at:?} {first:?}");
    }
}
