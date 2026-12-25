//! How everything is at some time, and what happens on the way there.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::curve::Curve;
use crate::def::{
    Blend, ClipDef, Ends, Fill, HoldDef, LineDef, MarkDef, RoleDef, SequenceDef, SoundDef,
};

/// How deep sequences can be inside each other.
const DEEPEST: usize = 8;

/// A sequence that was checked, with the shots in it.
#[derive(Debug)]
pub struct Sequence {
    def: SequenceDef,
    shots: Vec<Arc<Sequence>>,
    /// Of this one and its shots.
    roles: Vec<String>,
    depth: usize,
}

/// How a role is at some time. What is `None` or empty is not up to the sequence.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PartNow<'a> {
    pub position: [Option<f32>; 3],
    /// Degrees.
    pub turn: [Option<f32>; 3],
    pub size: [Option<f32>; 3],
    pub held: Option<Held<'a>>,
    pub clips: Vec<ClipNow<'a>>,
    /// By name, with as many numbers as it has.
    pub values: Vec<(&'a str, Vec<f32>)>,
}

/// What a role moves along with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held<'a> {
    pub to: &'a str,
    pub joint: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipNow<'a> {
    pub file: Option<&'a str>,
    pub clip: &'a str,
    /// Seconds into the clip. For one that loops this goes on over its end.
    pub time: f64,
    pub looping: bool,
    /// From 0 to 1. What is left to 1 belongs to what the figure does otherwise.
    pub weight: f32,
}

/// Whose camera the picture is from. `None` is the camera of the game.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct View<'a> {
    pub camera: Option<&'a str>,
    /// The one before while the view goes over, and how much of the way is gone.
    pub from: Option<(Option<&'a str>, f32)>,
}

/// A sound that has begun.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundNow<'a> {
    /// Its place among the sounds, after those of the shots that it is in.
    pub which: Vec<usize>,
    /// When it began.
    pub began: f64,
    pub sound: &'a SoundDef,
}

/// Something that begins or happens at one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Happening<'a> {
    Sound(&'a SoundDef),
    Mark(&'a MarkDef),
}

/// From 0 to 1 without a corner at the ends. Two of them that cross add up to 1.
/// What a time may lose that is a sum of many steps, in seconds. Thirty steps of a sixtieth are a
/// little less than half a second, and what begins there does so in that step and not in the next.
const LOST: f64 = 1e-6;

fn over(at: f32, length: f32, time: f64) -> bool {
    let (at, time) = (f64::from(at), time + LOST);
    time >= at && time < at + f64::from(length)
}

/// From when to when a clip has a say, with what it fills before and after itself.
fn reach(clips: &[ClipDef], at: usize) -> (f64, f64) {
    let clip = &clips[at];
    let (mut from, mut to) = (f64::from(clip.at), f64::from(clip.end()));
    if clip.before != Fill::Nothing {
        from = match at.checked_sub(1).map(|at| &clips[at]) {
            None => 0.0,
            // That one fills the time between them itself.
            Some(other) if other.after != Fill::Nothing => from,
            Some(other) => from.min((other.end() - other.blend_out.min(other.length)).into()),
        };
    }
    if clip.after != Fill::Nothing {
        to = clips.get(at + 1).map_or(f64::INFINITY, |next| {
            to.max((next.at + next.blend_in.min(next.length)).into())
        });
    }
    (from, to)
}

/// The clips of a role at this time.
fn clips_at<'a>(clips: &'a [ClipDef], time: f64) -> impl Iterator<Item = ClipNow<'a>> {
    let playing = move |(i, clip): (usize, &'a ClipDef)| {
        let (from, to) = reach(clips, i);
        let last = i + 1 == clips.len();
        // The last pose stays to the very end, also of the sequence.
        let stays = last && clip.blend_out == 0.0 && time == to;
        if !(from..to).contains(&(time + LOST)) && !stays {
            return None;
        }
        // Where two overlap, one goes over into the other.
        let before = i.checked_sub(1).map_or(0.0, |i| reach(clips, i).1 - from);
        let after = match last {
            true => 0.0,
            false => to - reach(clips, i + 1).0,
        };
        let own = |seconds: f32, fill: Fill| match fill {
            Fill::Nothing => f64::from(seconds),
            _ => 0.0,
        };
        let ramp = |gone: f64, seconds: f64, how: Blend| match seconds > 0.0 {
            true => how.at(gone / seconds.min(to - from)),
            false => 1.0,
        };
        let comes = ramp(
            time - from,
            before.max(own(clip.blend_in, clip.before)),
            clip.blend,
        );
        let (goes, how) = match after > 0.0 {
            true => (
                after.max(own(clip.blend_out, clip.after)),
                clips[i + 1].blend,
            ),
            false => (own(clip.blend_out, clip.after), clip.blend),
        };
        let goes = match goes > 0.0 {
            true => 1.0 - how.at(1.0 - (to - time) / goes.min(to - from)),
            false => 1.0,
        };
        let mut gone = time - f64::from(clip.at);
        if clip.before == Fill::Stay {
            gone = gone.max(0.0);
        }
        if clip.after == Fill::Stay {
            gone = gone.min(clip.length.into());
        }
        Some(ClipNow {
            file: clip.file.as_deref(),
            clip: &clip.clip,
            time: f64::from(clip.start) + gone * f64::from(clip.speed),
            looping: clip.looping,
            weight: comes.min(goes) as f32,
        })
    };
    clips.iter().enumerate().filter_map(playing)
}

fn hold_at(holds: &[HoldDef], time: f64) -> Option<Held<'_>> {
    let holds_now = |hold: &&HoldDef| over(hold.at, hold.length.unwrap_or(f32::INFINITY), time);
    let hold = holds.iter().rev().find(holds_now)?;
    Some(Held {
        to: &hold.to,
        joint: hold.joint.as_deref(),
    })
}

impl RoleDef {
    fn at(&self, time: f64) -> PartNow<'_> {
        let axes = |curves: &[Curve; 3]| std::array::from_fn(|axis| curves[axis].at(time));
        let values = self.values.iter().filter_map(|value| {
            let parts: Option<Vec<f32>> = value.parts.iter().map(|curve| curve.at(time)).collect();
            Some((value.of.as_str(), parts?))
        });
        PartNow {
            position: axes(&self.moves.position),
            turn: axes(&self.moves.turn),
            size: axes(&self.moves.size),
            held: hold_at(&self.holds, time),
            clips: clips_at(&self.clips, time).collect(),
            values: values.collect(),
        }
    }
}

impl<'a> PartNow<'a> {
    /// What this one says nothing about is as `other` says.
    fn or(mut self, other: Self) -> Self {
        let both = |own: &mut [Option<f32>; 3], other: [Option<f32>; 3]| {
            for (own, other) in own.iter_mut().zip(other) {
                *own = own.or(other);
            }
        };
        both(&mut self.position, other.position);
        both(&mut self.turn, other.turn);
        both(&mut self.size, other.size);
        self.held = self.held.or(other.held);
        if self.clips.is_empty() {
            self.clips = other.clips;
        }
        for (name, value) in other.values {
            if self.values.iter().all(|(known, _)| *known != name) {
                self.values.push((name, value));
            }
        }
        self
    }
}

impl Sequence {
    /// Checks a sequence. `other` hands out those that it names as shots.
    pub fn new(
        def: SequenceDef,
        mut other: impl FnMut(&str) -> Result<Arc<Self>, String>,
    ) -> Result<Self, String> {
        def.check()?;
        let shots = def.shots.iter().map(|shot| {
            other(&shot.sequence).map_err(|e| format!("the shot `{}`: {e}", shot.sequence))
        });
        let shots = shots.collect::<Result<Vec<_>, _>>()?;
        let depth = shots.iter().map(|shot| shot.depth + 1).max().unwrap_or(0);
        if depth > DEEPEST {
            return Err(format!(
                "sequences are more than {DEEPEST} deep in each other"
            ));
        }
        let mut roles: Vec<String> = def.roles.iter().map(|role| role.name.clone()).collect();
        let mut known: BTreeSet<String> = roles.iter().cloned().collect();
        for role in shots.iter().flat_map(|shot| &shot.roles) {
            if known.insert(role.clone()) {
                roles.push(role.clone());
            }
        }
        let holds = def.roles.iter().flat_map(|role| &role.holds);
        let mut named = (def.cuts.iter().filter_map(|cut| cut.camera.as_ref()))
            .chain(def.sounds.iter().filter_map(|sound| sound.from.as_ref()))
            .chain(def.marks.iter().filter_map(|mark| mark.to.as_ref()))
            .chain(holds.map(|hold| &hold.to));
        if let Some(name) = named.find(|name| !known.contains(*name)) {
            return Err(format!("there is no role `{name}`, here or in a shot"));
        }
        let def = def.heard();
        let shots = if def.shots.is_empty() {
            Vec::new()
        } else {
            shots
        };
        Ok(Self {
            def,
            shots,
            roles,
            depth,
        })
    }

    /// Without what is turned off.
    pub fn def(&self) -> &SequenceDef {
        &self.def
    }

    pub fn length(&self) -> f64 {
        self.def.length.into()
    }

    /// The names of all roles, also of those that only shots have.
    pub fn roles(&self) -> &[String] {
        &self.roles
    }

    /// The prefab to make for a role that nothing in the game plays.
    pub fn spawns(&self, role: &str) -> Option<&str> {
        let own = self.def.role(role).and_then(|role| role.spawn.as_deref());
        own.or_else(|| self.shots.iter().find_map(|shot| shot.spawns(role)))
    }

    /// The shot at this time, and what time it is there.
    fn shot(&self, time: f64) -> Option<(&Self, f64)> {
        let shot = self.shot_number(time)?;
        Some((&self.shots[shot], self.inside(shot, time)))
    }

    /// The time in a shot.
    fn inside(&self, shot: usize, time: f64) -> f64 {
        let shot = &self.def.shots[shot];
        f64::from(shot.start) + (time - f64::from(shot.at)) * f64::from(shot.speed)
    }

    fn shot_number(&self, time: f64) -> Option<usize> {
        let shots = self.def.shots.iter().enumerate();
        // At the very end the last one still shows.
        let last = self.def.shots.len().checked_sub(1);
        let plays = |&(i, shot): &(usize, &crate::ShotDef)| {
            let end = f64::from(shot.at) + f64::from(shot.length);
            over(shot.at, shot.length, time) || Some(i) == last && time == end
        };
        shots.rev().find(plays).map(|(i, _)| i)
    }

    /// How a role is at some time.
    pub fn part(&self, role: &str, time: f64) -> PartNow<'_> {
        let own = self.def.role(role).map(|role| role.at(time));
        let own = own.unwrap_or_default();
        match self.shot(time) {
            Some((shot, inside)) => own.or(shot.part(role, inside)),
            None => own,
        }
    }

    /// Whether a role is suddenly somewhere else after `from` and up to `to`, so that there is no
    /// way between the two places.
    pub fn jumps(&self, role: &str, from: f64, to: f64) -> bool {
        let (from, to) = (from.min(to), from.max(to));
        let own = self.def.role(role);
        if own.is_some_and(|role| role.moves.curves().any(|curve| curve.jumps(from, to))) {
            return true;
        }
        match (self.shot_number(from), self.shot_number(to)) {
            (None, None) => false,
            (Some(a), Some(b)) if a == b => {
                let there = |time| self.inside(a, time);
                self.shots[a].jumps(role, there(from), there(to))
            }
            // Another shot has other places for it.
            (a, b) => {
                let has = |shot: usize| self.shots[shot].roles.iter().any(|name| name == role);
                a.is_some_and(has) || b.is_some_and(has)
            }
        }
    }

    /// When a role last took hold of something else, or let go, up to `time`. `None` if it has
    /// moved along with the same thing from the beginning, without being held.
    pub fn tied_since(&self, role: &str, time: f64) -> Option<f64> {
        /// Less than any frame, and more than what times lose on their way through shots.
        const JUST: f64 = 1e-5;
        let mut edges = Vec::new();
        self.tie_edges(role, &mut |edge| edges.push(edge));
        edges.retain(|edge| (0.0..=time + LOST).contains(edge));
        edges.sort_by(f64::total_cmp);
        edges.into_iter().rev().find(|&edge| {
            let held = |time: f64| self.part(role, time).held;
            let before = (edge > JUST).then(|| held(edge - JUST)).flatten();
            // At the very end nothing comes after it.
            before != held((edge + JUST).min(self.length()))
        })
    }

    /// The times at which a role may begin or stop to be held.
    fn tie_edges(&self, role: &str, found: &mut dyn FnMut(f64)) {
        for hold in self.def.role(role).iter().flat_map(|role| &role.holds) {
            found(hold.at.into());
            if let Some(length) = hold.length {
                found(f64::from(hold.at) + f64::from(length));
            }
        }
        for (shot, inside) in self.def.shots.iter().zip(&self.shots) {
            let begin = f64::from(shot.at);
            let end = begin + f64::from(shot.length);
            found(begin);
            found(end);
            inside.tie_edges(role, &mut |edge| {
                let edge = begin + (edge - f64::from(shot.start)) / f64::from(shot.speed);
                if edge > begin && edge < end {
                    found(edge);
                }
            });
        }
    }

    /// Every clip of a role, with the file that it is in, also of its shots.
    pub fn clips(&self, role: &str) -> Vec<(Option<&str>, &str)> {
        let own = self.def.role(role).into_iter().flat_map(|r| &r.clips);
        let below = self.shots.iter().flat_map(|shot| shot.clips(role));
        own.map(|clip| (clip.file.as_deref(), clip.clip.as_str()))
            .chain(below)
            .collect()
    }

    /// Whether it says anywhere what the picture shows: by a camera, a fade, bars or lines.
    pub fn shows(&self) -> bool {
        let def = &self.def;
        !(def.cuts.is_empty() && def.lines.is_empty())
            || !(def.fade.0.is_empty() && def.bars.0.is_empty())
            || self.shots.iter().any(|shot| shot.shows())
    }

    /// Whose camera the picture is from. `None` if the sequence does not say.
    pub fn view(&self, time: f64) -> Option<View<'_>> {
        let next = (self.def.cuts).partition_point(|cut| f64::from(cut.at) <= time + LOST);
        let Some(now) = next.checked_sub(1) else {
            let (shot, inside) = self.shot(time)?;
            return shot.view(inside);
        };
        let cut = &self.def.cuts[now];
        let camera = |cut: usize| self.def.cuts[cut].camera.as_deref();
        let gone = (time - f64::from(cut.at)) / f64::from(cut.blend);
        let from = (cut.blend > 0.0 && gone < 1.0).then(|| {
            let before = now.checked_sub(1).and_then(camera);
            (before, Blend::Soft.at(gone) as f32)
        });
        Some(View {
            camera: camera(now),
            from,
        })
    }

    /// How much of the picture is covered, and by which colour.
    pub fn fade(&self, time: f64) -> (f32, [f32; 3]) {
        match (self.def.fade.at(time), self.shot(time)) {
            (Some(share), _) => (share.clamp(0.0, 1.0), self.def.fade_color),
            (None, Some((shot, inside))) => shot.fade(inside),
            (None, None) => (0.0, self.def.fade_color),
        }
    }

    /// How much of the picture's height the black bars take.
    pub fn bars(&self, time: f64) -> f32 {
        match (self.def.bars.at(time), self.shot(time)) {
            (Some(share), _) => share.clamp(0.0, 1.0),
            (None, Some((shot, inside))) => shot.bars(inside),
            (None, None) => 0.0,
        }
    }

    /// What is being said.
    pub fn lines(&self, time: f64) -> Vec<&LineDef> {
        let own = self.def.lines.iter();
        let mut lines: Vec<&LineDef> = own
            .filter(|line| over(line.at, line.length, time))
            .collect();
        if let Some((shot, inside)) = self.shot(time) {
            lines.extend(shot.lines(inside));
        }
        lines
    }

    /// What happens after `from`, up to and with `to`, in its order and with its time. With `first`
    /// also what happens right at `from`. Nothing if `to` is before `from`: a sound does not
    /// play backwards.
    pub fn between(&self, from: f64, to: f64, first: bool) -> Vec<(f64, Happening<'_>)> {
        let mut found = Vec::new();
        self.gather(from, to, first, &mut |time, what| found.push((time, what)));
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        found
    }

    fn gather<'a>(
        &'a self,
        from: f64,
        to: f64,
        first: bool,
        found: &mut dyn FnMut(f64, Happening<'a>),
    ) {
        let now = |at: f32| {
            let at = f64::from(at);
            (at > from + LOST || first && at >= from) && at <= to + LOST
        };
        for sound in self.def.sounds.iter().filter(|sound| now(sound.at)) {
            found(sound.at.into(), Happening::Sound(sound));
        }
        for mark in self.def.marks.iter().filter(|mark| now(mark.at)) {
            found(mark.at.into(), Happening::Mark(mark));
        }
        for (shot, inside) in self.def.shots.iter().zip(&self.shots) {
            let (begin, end) = (
                f64::from(shot.at),
                f64::from(shot.at) + f64::from(shot.length),
            );
            if to + LOST < begin || from + LOST >= end {
                continue;
            }
            let there = |time: f64| f64::from(shot.start) + (time - begin) * f64::from(shot.speed);
            let back = |time: f64| begin + (time - f64::from(shot.start)) / f64::from(shot.speed);
            let enters = from + LOST < begin || first && from == begin;
            // The end belongs to what comes next.
            let last = there(to.min(end));
            inside.gather(there(from.max(begin)), last, enters, &mut |time, what| {
                let time = back(time);
                if time < end || to >= end && end == self.length() {
                    found(time, what);
                }
            });
        }
    }

    /// The sounds that may be heard at a time: they began up to then, and are not to end before.
    /// Those without an own length may be over all the same.
    pub fn heard_at(&self, time: f64) -> Vec<SoundNow<'_>> {
        let mut heard = self.began_by(time);
        heard.retain(|now| {
            let length = now.sound.length.map_or(f64::INFINITY, f64::from);
            time < now.began + length
        });
        heard
    }

    /// The sounds that somebody who comes in at a time has missed the beginning of, and still hears.
    /// What [`Self::between`] says from there on, with the same `first`, is not among them.
    pub fn under_way(&self, time: f64, first: bool) -> Vec<SoundNow<'_>> {
        let mut heard = self.heard_at(time + LOST);
        heard.retain(|now| now.began < time || !first);
        heard
    }

    /// Every sound that began up to a time, also those that are over.
    fn began_by(&self, time: f64) -> Vec<SoundNow<'_>> {
        let own = self
            .def
            .sounds
            .iter()
            .enumerate()
            .map(|(at, sound)| SoundNow {
                which: vec![at],
                began: sound.at.into(),
                sound,
            });
        let mut all: Vec<_> = own.collect();
        for (number, (shot, inside)) in self.def.shots.iter().zip(&self.shots).enumerate() {
            let begin = f64::from(shot.at);
            let end = begin + f64::from(shot.length);
            if time < begin {
                continue;
            }
            let last = f64::from(shot.start) + (time.min(end) - begin) * f64::from(shot.speed);
            all.extend(inside.began_by(last).into_iter().filter_map(|mut now| {
                now.which.insert(0, number);
                now.began = begin + (now.began - f64::from(shot.start)) / f64::from(shot.speed);
                (now.began >= begin && now.began < end).then_some(now)
            }));
        }
        all.retain(|now| now.began <= time);
        all
    }

    /// Every sound that it can play, with those of its shots.
    pub fn sounds(&self) -> Vec<&SoundDef> {
        let below = self.shots.iter().flat_map(|shot| shot.sounds());
        self.def.sounds.iter().chain(below).collect()
    }
}

/// Where a sequence is that plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Playhead {
    pub time: f64,
    /// Backwards if it is less than 0.
    pub speed: f64,
    /// Whether what is right at `time` has not happened yet.
    pub fresh: bool,
}

impl Playhead {
    pub fn new(time: f64, speed: f64) -> Self {
        Self {
            time,
            speed,
            fresh: true,
        }
    }

    /// Goes on by `seconds` and says which ways it went, each with whether its beginning belongs
    /// to it, and whether it is over.
    pub fn step(&mut self, seconds: f64, length: f64, ends: Ends) -> (Vec<(f64, f64, bool)>, bool) {
        let mut ways = Vec::new();
        let mut left = seconds * self.speed;
        loop {
            let to = self.time + left;
            let end = if left < 0.0 { 0.0 } else { length };
            let over = if left < 0.0 { to <= end } else { to >= end };
            let stop = if over { end } else { to };
            ways.push((self.time, stop, self.fresh));
            left -= stop - self.time;
            (self.time, self.fresh) = (stop, false);
            if !over {
                return (ways, false);
            }
            // Whoever is faster than a whole round in a step gets no more than a few.
            if ends != Ends::Again || ways.len() > 8 {
                return (ways, ends != Ends::Again);
            }
            self.time = length - end;
            self.fresh = true;
            if left == 0.0 {
                return (ways, false);
            }
        }
    }
}
