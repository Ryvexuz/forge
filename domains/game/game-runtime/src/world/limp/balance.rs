//! Those who were pushed and keep their balance with their feet, or fall. See
//! [`animation_core::figure::balance`].
//!
//! Physics still moves a character, now as fast as somebody is who falls over their feet, so walls,
//! stairs and lifts do what they always do. The server decides who falls. The others step along with
//! the figure, wherever the server says that it is.

use std::collections::BTreeMap;
use std::sync::Arc;

use animation_core::figure::balance::{BALANCE, Balance, Footed};
use animation_core::figure::legs::Footwork;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_script::{EntityId, Fall, GameHost as _, LimpHost as _, Ray};

use super::super::entities::Entity;
use super::super::models::Animation;
use super::super::state::{STEP, World, is_character};
use super::{Doll, out_of_world, single, size_of, wide};

/// Somebody who runs takes so much of that along, in metres per second. Their next steps would have
/// caught them anyway.
const RUNS: f32 = 1.0;
/// The strength that whoever loses their balance has left.
const LEFT: f32 = 0.5;
/// Seconds until the feet are where the animation has them again.
const LETS_GO: f64 = 0.25;
/// Seconds in which feet follow the animation in how they stand.
const FOLLOWS: f64 = 0.25;
/// Seconds in which back and arms follow how the body leans.
const SWAYS: f64 = 0.09;
/// Seconds without ground until it is a fall.
const NO_GROUND: f64 = 0.1;
/// Seconds until somebody whom the server moves is seen to move after a push.
const ARRIVES: f64 = 0.1;
/// People stand in balance with their middle up to this far from between their feet, in metres.
const BESIDE: f32 = 0.12;
/// How fast that changes with how they stand, in metres per second.
const SHIFTS: f32 = 0.04;
/// How much higher and lower than where somebody stands a foot finds ground, in metres.
const STAIR: f32 = 0.45;

/// Everybody who is busy with it.
pub type Unsteady = BTreeMap<EntityId, Stagger>;

#[derive(Debug)]
pub struct Stagger {
    balance: Balance,
    /// The entity with the model.
    figure: EntityId,
    doll: Arc<Doll>,
    /// Where the middles of the feet are in the space of the figure when nothing pushes it.
    homes: [Vec3; 2],
    at: Vec3,
    /// From there to what is over the middle of the feet as they stand in balance, in the space of
    /// the figure. Hardly anybody has their weight right between their feet.
    middle: Vec3,
    /// How it leans over the ground, for back and arms.
    lean: Vec3,
    /// Seconds since the first push.
    since: f64,
    /// Seconds without anything to stand on.
    floats: f64,
    /// What there is to be seen since it is over.
    ends: Option<Footwork>,
}

impl Stagger {
    /// Whether it still needs its feet for this.
    pub fn is_busy(&self) -> bool {
        self.ends.is_none()
    }
}

/// Numbers before those of the [`Balance`]: five places, two times, whether it is over, and the
/// feet a step ago and now.
const OWN: usize = 5 * 3 + 3 + 2 * 10;
const NUMBERS: usize = OWN + BALANCE;

fn numbers_of(work: Footwork) -> impl Iterator<Item = f64> {
    let Footwork { soles, lean, part } = work;
    let places = soles.into_iter().chain([lean]);
    let places = places.flat_map(|v| [v.x, v.y, v.z]);
    places.chain([part])
}

fn feet_of(numbers: &[f64; 10]) -> Footwork {
    let place = |i: usize| {
        animation_core::math::Vec3::new(numbers[3 * i], numbers[3 * i + 1], numbers[3 * i + 2])
    };
    Footwork {
        soles: [place(0), place(1)],
        lean: place(2),
        part: numbers[9],
    }
}

fn level(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

/// A place in the world, in the space of a figure.
fn into_figure(figure: Transform, at: Vec3) -> Vec3 {
    single(out_of_world(figure, Transform::new(at, Quat::IDENTITY, Vec3::ONE)).1)
}

/// From somebody at a place to the middle of their feet, in the space of their figure.
fn beside(figure: Transform, own: Vec3, homes: [Vec3; 2]) -> Vec3 {
    let off = level((homes[0] + homes[1]) * 0.5 - into_figure(figure, own));
    super::at_most(off, BESIDE / figure.scale.x.max(1e-3))
}

/// Where a body is that stands in balance over its feet.
fn over_feet(figure: Transform, own: Vec3, middle: Vec3) -> Vec3 {
    own + figure.rotation.rotate_vec(middle * figure.scale)
}

fn from_figure(figure: Transform, at: Vec3) -> Vec3 {
    figure.translation + figure.rotation.rotate_vec(at * figure.scale)
}

impl World {
    /// Pushes somebody who stands so that they get faster by `gained`.
    pub(super) fn lose_balance(
        &mut self,
        id: EntityId,
        (figure, doll): (EntityId, Arc<Doll>),
        gained: Vec3,
    ) -> Result<(), String> {
        // Where a server moves it, its body is of another kind.
        if !is_character(self.known(id)?) {
            return Err("only a character keeps its balance".to_owned());
        }
        let legs = doll.legs();
        let legs = legs.ok_or("it has no two legs with knees and feet")?;
        if let Some(known) = self.bodies.unsteady.get_mut(&id).filter(|s| s.is_busy()) {
            known.balance.push(wide(gained));
            return Ok(());
        }
        let place = self.known(figure)?.world();
        let at = self.known(id)?.world().translation;
        let Some(animation) = self.animations.get(&figure) else {
            return Ok(());
        };
        let soles = legs.soles(doll.rig.figure(), &animation.pose_before_balance());
        let homes = soles.map_err(|e| e.to_string())?.map(single);
        let runs = match self.bodies.motion(id) {
            Some(motion) if self.moves_here(id) => motion.own,
            _ => self.bodies.velocity(id).unwrap_or(Vec3::ZERO),
        };
        let speed = super::at_most(level(runs), RUNS) + level(gained);
        let build = legs.build(size_of(place.scale).into());
        let feet = homes.map(|home| wide(from_figure(place, home)));
        let middle = beside(place, at, homes);
        let over = over_feet(place, at, middle);
        let balance = Balance::new(build, wide(over), wide(speed), feet);
        let one = Stagger {
            balance,
            figure,
            doll,
            homes,
            at,
            middle,
            lean: Vec3::ZERO,
            since: 0.0,
            floats: 0.0,
            ends: None,
        };
        self.walk_off(id, speed)?;
        self.bodies.unsteady.insert(id, one);
        Ok(())
    }

    /// How somebody keeps their balance, for later.
    pub(in super::super) fn kept_balance(&self, id: EntityId) -> Option<Vec<f64>> {
        let one = self.bodies.unsteady.get(&id)?;
        let feet = self
            .animations
            .get(&one.figure)?
            .footed()
            .unwrap_or_default();
        let [left, right] = one.homes;
        let places = [left, right, one.at, one.middle, one.lean].map(wide);
        let own = places.into_iter().flat_map(|v| [v.x, v.y, v.z]);
        let own = own.chain([one.since, one.floats, f64::from(u8::from(!one.is_busy()))]);
        let own = own.chain(feet.into_iter().flat_map(numbers_of));
        Some(own.chain(one.balance.numbers()).collect())
    }

    /// Lets somebody go on with that. Whoever has another model since then just stands.
    pub(in super::super) fn balance_again(
        &mut self,
        id: EntityId,
        numbers: &[f64],
    ) -> Result<(), String> {
        let numbers: Option<&[f64; NUMBERS]> = numbers.try_into().ok();
        let Some((own, balance)) = numbers.and_then(|all| all.split_first_chunk::<OWN>()) else {
            return Ok(());
        };
        let balance = balance.try_into().ok().and_then(Balance::from_numbers);
        let (Some(balance), Ok((figure, doll))) = (balance, self.doll_of(id)) else {
            return Ok(());
        };
        if doll.legs().is_none() || !own.iter().all(|v| v.is_finite()) {
            return Ok(());
        }
        let place = |i: usize| {
            let of = |axis: usize| own[3 * i + axis] as f32;
            Vec3::new(of(0), of(1), of(2))
        };
        let (_, feet) = own.split_at(OWN - 20);
        let [before, now] = [0, 10].map(|at| feet[at..].first_chunk().map(feet_of));
        let (Some(before), Some(now)) = (before, now) else {
            return Ok(());
        };
        let ends = own[17] != 0.0;
        if let Some(animation) = self.animations.get_mut(&figure) {
            animation.stand(&doll, Some(before));
            animation.stand(&doll, Some(now));
        }
        let speed = single(balance.speed());
        let one = Stagger {
            balance,
            figure,
            doll,
            homes: [place(0), place(1)],
            at: place(2),
            middle: place(3),
            lean: place(4),
            since: own[15],
            floats: own[16],
            ends: ends.then_some(now),
        };
        self.bodies.unsteady.insert(id, one);
        self.walk_off(id, if ends { Vec3::ZERO } else { speed })
    }

    /// Gives a figure the blows back that it had not got over.
    pub(in super::super) fn blows_again(&mut self, figure: EntityId, blows: &[f64]) {
        if let Ok((figure, doll)) = self.doll_of(figure) {
            let rig = doll.rig.clone();
            let animation = self.animations.entry(figure);
            let animation = animation.or_insert_with(|| Animation::still(rig));
            animation.put_back_blows(&doll, blows);
        }
    }

    /// Moves somebody as fast as they fall over their feet.
    fn walk_off(&mut self, id: EntityId, speed: Vec3) -> Result<(), String> {
        if !self.moves_here(id) {
            return Ok(());
        }
        let walks = self.bodies.physics.walk(id, speed);
        walks.map_err(|e| e.to_string())
    }

    /// Goes on by a step, after everything has moved.
    pub(in super::super) fn step_balance(&mut self) -> Result<(), String> {
        for (id, mut one) in std::mem::take(&mut self.bodies.unsteady) {
            let gone = self.is_limp(id) || self.bodies.is_lifted(id) || !self.exists(id);
            let goes_on = !gone && self.step_one(id, &mut one)?;
            if goes_on {
                self.bodies.unsteady.insert(id, one);
            } else if let Some(animation) = self.animations.get_mut(&one.figure) {
                animation.stand(&one.doll, None);
            }
        }
        Ok(())
    }

    /// Returns whether there is more to come.
    fn step_one(&mut self, id: EntityId, one: &mut Stagger) -> Result<bool, String> {
        let figure = self.entities.get(one.figure).map(Entity::world);
        let own = self.entities.get(id).map(Entity::world);
        let (Some(figure), Some(own), Some(legs)) = (figure, own, one.doll.legs()) else {
            return Ok(false);
        };
        if let Some(work) = &mut one.ends {
            work.part -= STEP / LETS_GO;
            let shown = (work.part > 0.0).then_some(*work);
            if let Some(animation) = self.animations.get_mut(&one.figure) {
                animation.stand(&one.doll, shown);
            }
            return Ok(shown.is_some());
        }
        if let Some(animation) = self.animations.get(&one.figure) {
            let soles = legs.soles(one.doll.rig.figure(), &animation.pose_before_balance());
            let soles = soles.map_err(|e| e.to_string())?;
            let part = (STEP / FOLLOWS) as f32;
            for (home, sole) in one.homes.iter_mut().zip(soles) {
                *home += (single(sole) - *home) * part;
            }
            let shifts = beside(figure, own.translation, one.homes) - one.middle;
            one.middle += super::at_most(shifts, SHIFTS * STEP as f32);
        }
        let here = self.moves_here(id);
        let went = level(own.translation - one.at);
        one.at = own.translation;
        one.since += STEP;
        let motion = self.bodies.motion(id).filter(|_| here);
        if let Some(motion) = &motion {
            // What they stand on takes the feet along.
            one.balance
                .ride(wide(went - level(motion.own) * STEP as f32));
            one.floats = if motion.grounded {
                0.0
            } else {
                one.floats + STEP
            };
        } else if one.since > ARRIVES {
            one.balance.follow(wide(went * (1.0 / STEP as f32)));
        }
        let homes = one.homes.map(|home| wide(from_figure(figure, home)));
        let (_, soles) = self.stands(one.figure);
        let holds = |at: animation_core::math::Vec3| {
            let ray = Ray {
                origin: Vec3::new(at.x as f32, soles + STAIR, at.z as f32),
                direction: Vec3::Y * -1.0,
                max_distance: 2.0 * STAIR,
                ignore: Some(id),
            };
            self.raycast(ray).is_some()
        };
        let over = over_feet(figure, own.translation, one.middle);
        let went = one.balance.step(STEP, wide(over), homes, holds);
        let falls = went == Footed::Falls || one.floats > NO_GROUND;
        if falls && here && self.party.side.server {
            let fall = Fall {
                stiff: Some(LEFT),
                protect: Some(true),
                ..Fall::default()
            };
            self.go_limp(id, fall)?;
            return Ok(false);
        }
        let back = figure.rotation.conjugate();
        one.lean += (single(one.balance.lean()) - one.lean) * (STEP / SWAYS) as f32;
        let work = Footwork {
            soles: one.balance.feet(1.0).map(|foot| {
                let over = into_figure(figure, Vec3::new(foot.x as f32, 0.0, foot.z as f32));
                let up = foot.y as f32 / figure.scale.y;
                wide(Vec3::new(over.x, up, over.z))
            }),
            lean: wide(back.rotate_vec(one.lean)),
            part: 1.0,
        };
        // Until the server says that somebody lies, they stand.
        let over = went != Footed::Unsteady || falls;
        self.walk_off(
            id,
            if over {
                Vec3::ZERO
            } else {
                single(one.balance.speed())
            },
        )?;
        one.ends = over.then_some(work);
        if let Some(animation) = self.animations.get_mut(&one.figure) {
            animation.stand(&one.doll, Some(work));
        }
        Ok(true)
    }
}
