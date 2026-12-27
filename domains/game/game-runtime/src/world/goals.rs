//! Joints that follow something whatever their figure plays: heads that look at somebody, and hands
//! that hold on to a handle. See `entity:aim` and `entity:reach`.
//!
//! In each step a figure finds out where its goals are in its own space. Pictures lie between two
//! steps like everything else. A goal that is new, or jumps to another place, is not there at once:
//! what is left of the way fades out.

use std::collections::BTreeMap;
use std::f64::consts::PI;

use animation_core::AnimError;
use animation_core::aim::{Aim, Reach, Way};
use animation_core::figure::Figure;
use animation_core::math::{Mat4, Quat, Vec3};
use animation_core::skeleton::Pose;
use foundation::transform::Transform;
use game_script::space::{place, unplace};
use game_script::{AimHost, EntityId, GameHost as _, Goal, How, Mark, ScriptValue};

use super::models::{Animation, Rig};
use super::state::{STEP, World};

/// A place that moves further than this in a step has jumped, in metres and in radians.
const JUMP: f64 = 0.15;
const JUMP_WAY: f64 = 10.0 * PI / 180.0;

/// What a limb does not reach by more than this, in metres, for so many steps, is out of its reach.
const LACKS: f64 = 0.02;
const LACKS_STEPS: u32 = 30;

/// Something that comes and goes, after the step before and now, from 0 to 1.
#[derive(Clone, Copy, Debug, Default)]
struct Share([f64; 2]);

impl Share {
    fn step(&mut self, on: bool, seconds: f32) {
        let most = if seconds > 0.0 {
            STEP / f64::from(seconds)
        } else {
            1.0
        };
        let to = if on { 1.0 } else { 0.0 };
        self.0[0] = self.0[1];
        self.0[1] += (to - self.0[1]).clamp(-most, most);
    }

    fn at(self, part: f64) -> f64 {
        let at = self.0[0] + (self.0[1] - self.0[0]) * part;
        at * at * (3.0 - 2.0 * at)
    }

    fn is_gone(self) -> bool {
        self.0 == [0.0; 2]
    }
}

#[derive(Clone, Debug)]
struct Aiming {
    aim: Aim,
    limit: f64,
    /// Which way the last joint points, after the step before and now.
    ways: [Way; 2],
    /// Without what is left of the jump.
    wanted: Way,
    /// The jump, and the seconds since then.
    left: (Way, f64),
}

#[derive(Clone, Debug)]
struct Reaching {
    reach: Reach,
    /// How it is turned next to what it holds on to.
    turn: Option<foundation::quat::Quat>,
    turned: Share,
    /// Where it is after the step before and now.
    spots: [(Vec3, Quat); 2],
    /// Without what is left of the jump.
    wanted: (Vec3, Quat),
    /// The jump, and the seconds since then.
    left: ((Vec3, Quat), f64),
    /// For so many steps it has been too far away.
    lacks: u32,
}

#[derive(Clone, Debug)]
enum Kind {
    Aim(Aiming),
    Reach(Reaching),
}

#[derive(Clone, Debug)]
struct Follower {
    kind: Kind,
    /// The joint that is there in the end.
    joint: usize,
    mark: Mark,
    seconds: f32,
    share: Share,
    /// It has not been anywhere yet.
    fresh: bool,
    /// It has a new goal, which it goes to from where it is.
    turns: bool,
    ends: bool,
}

/// What the joints of one figure follow.
#[derive(Clone, Debug, Default)]
pub struct Followers(BTreeMap<String, Follower>);

fn wide(v: foundation::vec::Vec3) -> Vec3 {
    let [x, y, z] = v.to_array().map(f64::from);
    Vec3::new(x, y, z)
}

fn turn_of(q: foundation::quat::Quat) -> Quat {
    Quat(foundation::quat::DQuat::from_xyzw(
        q.to_xyzw().map(f64::from),
    ))
    .normalized()
}

fn at_place(place: foundation::vec::Vec3) -> Transform {
    Transform::new(
        place,
        foundation::quat::Quat::IDENTITY,
        foundation::vec::Vec3::ONE,
    )
}

/// How much of a jump is left after some of the seconds that it takes.
fn left_after(since: f64, seconds: f32) -> f64 {
    let part = since / f64::from(seconds).max(1e-9);
    if part >= 1.0 {
        return 0.0;
    }
    1.0 - part * part * (3.0 - 2.0 * part)
}

impl Aiming {
    /// `mark` is in the space of the figure.
    fn step(
        &mut self,
        (figure, above): (&Figure, Mat4),
        pose: &Pose,
        mark: Vec3,
        (new, jumps, seconds): (bool, bool, f32),
    ) -> Result<(), AnimError> {
        let skeleton = &figure.skeleton;
        let (_, played) = self.aim.points(skeleton, above, pose)?;
        if new {
            self.ways = [played; 2];
        }
        let was = self.ways[1];
        let mut wanted = self.wanted;
        // Where the last joint is depends on how the others are turned. The last step knows that
        // well enough.
        let mut way = was;
        for _ in 0..if new { 3 } else { 1 } {
            let mut turned = pose.clone();
            self.aim.turn(skeleton, above, &mut turned, way, 1.0)?;
            let (from, _) = self.aim.points(skeleton, above, &turned)?;
            let to = Way::to(mark - from, played.left).unwrap_or(played);
            let turn = to.since(played).within(self.limit);
            wanted = played.and(turn, 1.0);
            way = wanted;
        }
        let moved = wanted.since(self.wanted);
        let jumps = jumps || moved.left.abs().max(moved.up.abs()) > JUMP_WAY;
        self.left.1 += STEP;
        if new {
            self.left.0 = Way::default();
        } else if jumps {
            // Not by the back, where no head can go.
            let (was, now) = (was.since(played), wanted.since(played));
            let turn = Way {
                left: was.left - now.left,
                up: was.up - now.up,
            };
            self.left = (turn, STEP);
        }
        self.wanted = wanted;
        self.ways = [
            was,
            wanted.and(self.left.0, left_after(self.left.1, seconds)),
        ];
        if new {
            self.ways[0] = self.ways[1];
        }
        Ok(())
    }

    fn at(&self, part: f64) -> Way {
        let [before, now] = self.ways;
        before.and(now.since(before), part)
    }
}

impl Reaching {
    /// `mark` is in the space of the figure.
    fn step(&mut self, mark: (Vec3, Quat), (new, jumps, seconds): (bool, bool, f32)) {
        let was = self.spots[1];
        let moved = (mark.0 - self.wanted.0).length();
        self.left.1 += STEP;
        if new {
            self.left.0 = (Vec3::ZERO, Quat::IDENTITY);
        } else if jumps || moved > JUMP {
            self.left = ((was.0 - mark.0, was.1 * mark.1.conjugate()), STEP);
        }
        let part = left_after(self.left.1, seconds);
        let (way, turn) = self.left.0;
        let turn = Quat::slerp(Quat::IDENTITY, turn, part);
        self.wanted = mark;
        let now = (mark.0 + way * part, (turn * mark.1).normalized());
        self.spots = [if new { now } else { was }, now];
        self.turned
            .step(self.turn.is_some(), if new { 0.0 } else { seconds });
        if new {
            self.turned.0[0] = self.turned.0[1];
        }
    }

    fn at(&self, part: f64) -> (Vec3, Quat) {
        let [before, now] = self.spots;
        (
            before.0 + (now.0 - before.0) * part,
            Quat::slerp(before.1, now.1, part),
        )
    }
}

impl Follower {
    /// The front of the goal is in the space of the figure.
    fn new(rig: &Rig, goal: &Goal) -> Result<Self, String> {
        let (how, front) = (&goal.how, wide(goal.front));
        let skeleton = &rig.figure().skeleton;
        let joint = rig.joint(how.joint())?;
        let above = rig.figure().above(joint);
        let kind = match how {
            How::Aim { joints, limit } => {
                let joints = joints.iter().map(|joint| rig.joint(joint));
                let joints = joints.collect::<Result<Vec<_>, _>>()?;
                let aim = Aim::new(skeleton, above, &joints, front);
                Kind::Aim(Aiming {
                    aim: aim.map_err(|e| e.to_string())?,
                    limit: f64::from(*limit),
                    ways: [Way::default(); 2],
                    wanted: Way::default(),
                    left: (Way::default(), 0.0),
                })
            }
            How::Reach { turn, .. } => {
                let nowhere = (Vec3::ZERO, Quat::IDENTITY);
                Kind::Reach(Reaching {
                    reach: Reach::new(skeleton, joint, front * -1.0).map_err(|e| e.to_string())?,
                    turn: *turn,
                    turned: Share::default(),
                    spots: [nowhere; 2],
                    wanted: nowhere,
                    left: (nowhere, 0.0),
                    lacks: 0,
                })
            }
        };
        Ok(Self {
            kind,
            joint,
            mark: goal.mark.clone(),
            seconds: goal.seconds,
            share: Share::default(),
            fresh: true,
            turns: false,
            ends: false,
        })
    }

    /// Takes over from what the joint followed before.
    fn after(mut self, old: &Self) -> Self {
        (self.share, self.fresh) = (old.share, old.fresh);
        // A place that a script moves in each step is one thing that moves.
        let moves = matches!((&self.mark, &old.mark), (Mark::Place(_), Mark::Place(_)));
        self.turns = old.turns || !moves;
        match (&mut self.kind, &old.kind) {
            (Kind::Aim(new), Kind::Aim(old)) => {
                (new.ways, new.wanted, new.left) = (old.ways, old.wanted, old.left);
            }
            (Kind::Reach(new), Kind::Reach(old)) => {
                (new.spots, new.wanted, new.left) = (old.spots, old.wanted, old.left);
                new.turned = old.turned;
            }
            _ => {}
        }
        self
    }

    /// `at` is where its mark is in the space of the figure, if that is there at all.
    fn step(&mut self, rig: &Rig, pose: &Pose, at: Option<Transform>) -> Result<(), AnimError> {
        let there = at.filter(|_| !self.ends);
        self.share.step(there.is_some(), self.seconds);
        let Some(at) = there else {
            self.fresh |= self.share.is_gone();
            // It goes from where it was.
            match &mut self.kind {
                Kind::Aim(aiming) => aiming.ways[0] = aiming.ways[1],
                Kind::Reach(reaching) => {
                    reaching.spots[0] = reaching.spots[1];
                    reaching.turned.0[0] = reaching.turned.0[1];
                }
            }
            return Ok(());
        };
        let (spot, turn) = (wide(at.translation), turn_of(at.rotation));
        let new = std::mem::take(&mut self.fresh);
        let news = (new, std::mem::take(&mut self.turns), self.seconds);
        let figure = rig.figure();
        match &mut self.kind {
            Kind::Aim(aiming) => {
                aiming.step((figure, figure.above(self.joint)), pose, spot, news)?;
            }
            Kind::Reach(reaching) => {
                let own = reaching.turn.map_or(Quat::IDENTITY, turn_of);
                reaching.step((spot, (turn * own).normalized()), news);
                let above = figure.above(self.joint);
                let lacks = reaching.reach.lacks(&figure.skeleton, above, pose, spot)?;
                let arrived = self.share.0[1] >= 1.0;
                reaching.lacks = match arrived && lacks > LACKS {
                    true => reaching.lacks.saturating_add(1),
                    false => 0,
                };
            }
        }
        Ok(())
    }

    fn apply(&self, rig: &Rig, pose: &mut Pose, part: f64) -> Result<(), AnimError> {
        let share = self.share.at(part);
        if share <= 0.0 {
            return Ok(());
        }
        let figure = rig.figure();
        let (skeleton, above) = (&figure.skeleton, figure.above(self.joint));
        match &self.kind {
            Kind::Aim(aiming) => {
                let way = aiming.at(part);
                aiming.aim.turn(skeleton, above, pose, way, share)
            }
            Kind::Reach(reaching) => {
                let (spot, turn) = reaching.at(part);
                let turned = reaching.turned.at(part) * share;
                let turn = (turned > 0.0).then_some((turn, turned));
                let to = (spot, turn);
                reaching.reach.place(skeleton, above, pose, to, share)
            }
        }
    }

    const fn aims(&self) -> bool {
        matches!(self.kind, Kind::Aim(_))
    }
}

impl Followers {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether any of them reaches for something.
    pub fn reach(&self) -> bool {
        self.0.values().any(|follower| !follower.aims())
    }

    /// Gives a figure a goal, whose front is in its own space. With `there` it has been at it for a while.
    pub fn set(&mut self, rig: &Rig, goal: &Goal, there: bool) -> Result<(), String> {
        let mut next = Follower::new(rig, goal)?;
        let key = goal.how.key();
        if let Some(old) = self.0.get(&key) {
            next = next.after(old);
        }
        if there {
            next.share = Share([1.0; 2]);
            next.fresh = true;
        }
        self.0.insert(key, next);
        Ok(())
    }

    pub fn end(&mut self, key: &str) {
        if let Some(follower) = self.0.get_mut(key) {
            follower.ends = true;
        }
    }

    /// Lets go of everything at once. It begins anew when the figure stands again.
    pub fn rest(&mut self) {
        self.0.retain(|_, follower| !follower.ends);
        for follower in self.0.values_mut() {
            follower.share = Share::default();
            follower.fresh = true;
        }
    }

    /// Those that aim, the ones nearest to the trunk first, or those that reach.
    fn of_kind(&self, aims: bool) -> Vec<&Follower> {
        let some = self.0.values().filter(|follower| follower.aims() == aims);
        let mut some: Vec<_> = some.collect();
        some.sort_by_key(|follower| follower.joint);
        some
    }

    /// The keys and marks of what has just turned out to be out of reach.
    pub fn out_of_reach(&self) -> Vec<(String, Mark)> {
        let some = self.0.iter().filter(
            |(_, one)| matches!(&one.kind, Kind::Reach(reaching) if reaching.lacks == LACKS_STEPS),
        );
        some.map(|(key, one)| (key.clone(), one.mark.clone()))
            .collect()
    }

    /// What those of one kind follow.
    pub fn marks(&self, aims: bool) -> Vec<(String, Mark)> {
        let some = self.0.iter().filter(|(_, one)| one.aims() == aims);
        some.map(|(key, one)| (key.clone(), one.mark.clone()))
            .collect()
    }

    /// Lets those of one kind follow their marks for a step. `pose` is without any of that.
    pub fn step(
        &mut self,
        rig: &Rig,
        mut pose: Pose,
        aims: bool,
        marks: &BTreeMap<String, Transform>,
    ) -> Result<(), AnimError> {
        if !aims {
            // Hands do not help each other.
            for (key, follower) in &mut self.0 {
                if !follower.aims() {
                    follower.step(rig, &pose, marks.get(key).copied())?;
                }
            }
        } else {
            let mut some: Vec<_> = self.0.iter_mut().filter(|(_, one)| one.aims()).collect();
            some.sort_by_key(|(_, follower)| follower.joint);
            for (key, follower) in some {
                follower.step(rig, &pose, marks.get(key).copied())?;
                follower.apply(rig, &mut pose, 1.0)?;
            }
        }
        self.0
            .retain(|_, follower| !(follower.ends && follower.share.is_gone()));
        Ok(())
    }

    /// Changes a pose for what aims, or for what reaches.
    pub fn apply(&self, rig: &Rig, pose: &mut Pose, aims: bool, part: f32) {
        for follower in self.of_kind(aims) {
            // The joints were counted when it began.
            let _ = follower.apply(rig, pose, part.into());
        }
    }
}

impl World {
    /// Where a mark is in the world, if it is there.
    fn find_mark(&self, mark: &Mark) -> Result<Option<Transform>, String> {
        let (entity, joint, at) = match mark {
            Mark::Place(place) => {
                return Ok(Some(at_place(*place)));
            }
            Mark::Thing { entity, joint, at } => (*entity, joint, *at),
        };
        let Some(known) = self.entities.get(entity) else {
            return Ok(None);
        };
        let base = match joint {
            Some(joint) => {
                let (figure, place_of_joint) = self.place_of_joint(entity, joint)?;
                let figure = self.entities.get(figure).unwrap_or(known);
                place(figure.world(), place_of_joint)
            }
            None => known.world(),
        };
        Ok(Some(place(base, at_place(at))))
    }

    /// Lets heads and hands follow what they were told to, after everything has moved.
    pub(super) fn follow_goals(&mut self) -> Result<(), String> {
        let some = self.animations.iter();
        let ids: Vec<EntityId> = some
            .filter(|(_, animation)| animation.has_goals())
            .map(|(id, _)| *id)
            .collect();
        for &id in &ids {
            self.follow(id, true)?;
            if self.animation(id).is_some_and(Animation::reaches) {
                // A hand may hold on to something in the other hand of the same figure.
                self.carry_with(Some(id))?;
                self.follow(id, false)?;
            }
            self.carry_with(Some(id))?;
        }
        Ok(())
    }

    fn follow(&mut self, id: EntityId, aims: bool) -> Result<(), String> {
        let (Some(entity), Some(animation)) = (self.entities.get(id), self.animations.get(&id))
        else {
            return Ok(());
        };
        let own = entity.world();
        let mut marks = BTreeMap::new();
        let mut wrong = Vec::new();
        for (key, mark) in animation.followers().marks(aims) {
            match self.find_mark(&mark) {
                Ok(Some(at)) => {
                    marks.insert(key, unplace(own, at));
                }
                Ok(None) => {}
                Err(why) => wrong.push((key, why)),
            }
        }
        for (key, why) in wrong {
            // The model of what it follows may be another one since. The game goes on.
            self.complain(&format!("`{key}` of entity {id} ends: {why}"));
            self.forget_goal(id, &key);
        }
        if let Some(animation) = self.animations.get_mut(&id) {
            animation.follow(aims, &marks)?;
            if !aims {
                self.tell_far_grips(id);
            }
        }
        Ok(())
    }

    fn forget_goal(&mut self, id: EntityId, key: &str) {
        if let Some(animation) = self.animations.get_mut(&id) {
            animation.end_goal(key);
        }
        if let Some(goals) = self.party.goals.get_mut(&id)
            && goals.remove(key).is_some()
        {
            if goals.is_empty() {
                self.party.goals.remove(&id);
            }
            self.note(id);
        }
    }

    /// Gives a figure a goal that a server or a saved game knows about.
    pub(super) fn goal_as_told(&mut self, id: EntityId, goal: Goal, there: bool, everyone: bool) {
        if let Err(why) = self.give_goal(id, goal, there, everyone) {
            // The model may be another one since. The game goes on.
            self.complain(&format!(
                "entity {id} has a goal that it cannot have: {why}"
            ));
        }
    }

    /// The same for one that it lets go.
    pub(super) fn end_goal_as_told(&mut self, id: EntityId, key: &str) {
        self.forget_goal(id, key);
    }

    fn give_goal(
        &mut self,
        id: EntityId,
        goal: Goal,
        there: bool,
        everyone: bool,
    ) -> Result<(), String> {
        let (figure, _, rig) = self.find_joint(id, goal.how.joint())?;
        if let Mark::Thing {
            entity,
            joint: Some(joint),
            ..
        } = &goal.mark
            && self.exists(*entity)
        {
            self.find_joint(*entity, joint)?;
        }
        let animation = self.animations.entry(figure);
        let animation = animation.or_insert_with(|| Animation::still(rig));
        animation.set_goal(&goal, there)?;
        if self.party.side.server && everyone {
            let steered = self.party.steering;
            let goals = self.party.goals.entry(figure).or_default();
            let key = goal.how.key();
            let next = (goal, steered);
            if goals.get(&key) != Some(&next) {
                goals.insert(key, next);
                self.note(figure);
            }
        }
        Ok(())
    }
}

impl AimHost for World {
    fn set_goal(&mut self, entity: EntityId, goal: Goal, everyone: bool) -> Result<(), String> {
        self.known(entity)?;
        if let Mark::Thing { entity: to, .. } = &goal.mark {
            self.known(*to)?;
        }
        let (figure, ..) = self.find_joint(entity, goal.how.joint())?;
        let figure = self.known(figure)?.world().rotation.conjugate();
        let front = self.known(entity)?.world().rotation.rotate_vec(goal.front);
        let front = figure.rotate_vec(front);
        self.give_goal(entity, Goal { front, ..goal }, false, everyone)
    }

    fn end_goal(&mut self, entity: EntityId, key: &str, _everyone: bool) -> Result<(), String> {
        let joint = key.split_once(' ').map_or("", |(_, joint)| joint);
        let (figure, ..) = self.find_joint(entity, joint)?;
        self.forget_goal(figure, key);
        Ok(())
    }
}

fn text(value: &str) -> ScriptValue {
    ScriptValue::Text(value.to_owned())
}

fn number(value: f32) -> ScriptValue {
    ScriptValue::Number(f64::from(value))
}

/// What a goal is besides a place in the world, which may change all the time.
pub fn to_value(goal: &Goal) -> ScriptValue {
    let mut out = BTreeMap::from([("seconds".to_owned(), number(goal.seconds))]);
    let mut say = |key: &str, value: ScriptValue| {
        out.insert(key.to_owned(), value);
    };
    match &goal.how {
        How::Aim { joints, limit } => {
            let joints = joints.iter().map(|joint| text(joint)).collect();
            say("aim", ScriptValue::List(joints));
            say("limit", number(*limit));
        }
        How::Reach { joint, turn } => {
            say("reach", text(joint));
            if let Some(turn) = turn {
                let turn = turn.to_xyzw().map(number);
                say("turn", ScriptValue::List(turn.to_vec()));
            }
        }
    }
    say("front", ScriptValue::Vec3(goal.front.to_array()));
    if let Mark::Thing { entity, joint, at } = &goal.mark {
        say("to", ScriptValue::Entity(*entity));
        say("at", ScriptValue::Vec3(at.to_array()));
        if let Some(joint) = joint {
            say("joint", text(joint));
        }
    }
    ScriptValue::Map(out)
}

/// The place in the world that a goal is at.
pub fn place_of(goal: &Goal) -> Option<ScriptValue> {
    match &goal.mark {
        Mark::Place(place) => Some(ScriptValue::Vec3(place.to_array())),
        Mark::Thing { .. } => None,
    }
}

/// Reads what [`to_value`] and [`place_of`] made. `None` if it is something else.
pub fn from_value(value: &ScriptValue, place: Option<&ScriptValue>) -> Option<Goal> {
    let ScriptValue::Map(fields) = value else {
        return None;
    };
    let word = |value: &ScriptValue| match value {
        ScriptValue::Text(text) => Some(text.clone()),
        _ => None,
    };
    let number = |value: &ScriptValue| match value {
        ScriptValue::Number(number) if number.is_finite() => Some(*number as f32),
        _ => None,
    };
    let vector = |value: &ScriptValue| match value {
        ScriptValue::Vec3(v) if v.iter().all(|x| x.is_finite()) => {
            Some(foundation::vec::Vec3::from_array(*v))
        }
        _ => None,
    };
    let list = |value: &ScriptValue| match value {
        ScriptValue::List(list) => Some(list.clone()),
        _ => None,
    };
    let how = if let Some(joints) = fields.get("aim") {
        How::Aim {
            joints: list(joints)?.iter().map(word).collect::<Option<_>>()?,
            limit: number(fields.get("limit")?)?,
        }
    } else {
        let turn = match fields.get("turn") {
            Some(turn) => {
                let parts: Vec<f32> = list(turn)?.iter().map(number).collect::<Option<_>>()?;
                let turn = foundation::quat::Quat::from_xyzw(parts.try_into().ok()?);
                Some(turn.normalize_or_identity(1e-6))
            }
            None => None,
        };
        How::Reach {
            joint: word(fields.get("reach")?)?,
            turn,
        }
    };
    let mark = match (fields.get("to"), place) {
        (Some(ScriptValue::Entity(entity)), None) => Mark::Thing {
            entity: *entity,
            joint: match fields.get("joint") {
                Some(joint) => Some(word(joint)?),
                None => None,
            },
            at: vector(fields.get("at")?)?,
        },
        (None, Some(place)) => Mark::Place(vector(place)?),
        _ => return None,
    };
    let seconds = number(fields.get("seconds")?)?.max(0.0);
    let front = vector(fields.get("front")?)?;
    Some(Goal {
        how,
        mark,
        front,
        seconds,
    })
}
