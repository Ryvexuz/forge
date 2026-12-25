//! Somebody who is pushed and stays on their feet, or not.

use std::f64::consts::FRAC_PI_4;

use animation_core::figure::balance::{Balance, Build, Footed};
use animation_core::math::Vec3;

const STEP: f64 = 1.0 / 60.0;

/// Somebody of 1.8 m, or as much larger.
fn build(size: f64) -> Build {
    Build {
        height: 0.97 * size,
        leg: 0.88 * size,
        foot: 0.08 * size,
    }
}

fn homes(at: Vec3, size: f64) -> [Vec3; 2] {
    [-0.12, 0.12].map(|x| at + Vec3::new(x, 0.0, 0.03) * size)
}

fn way(eighth: u32) -> Vec3 {
    let (sin, cos) = (f64::from(eighth) * FRAC_PI_4).sin_cos();
    Vec3::new(sin, 0.0, cos)
}

struct Person {
    size: f64,
    at: Vec3,
    balance: Balance,
    steps: usize,
    seconds: f64,
}

impl Person {
    fn pushed(size: f64, push: Vec3) -> Self {
        let balance = Balance::new(build(size), Vec3::ZERO, push, homes(Vec3::ZERO, size));
        Self {
            size,
            at: Vec3::ZERO,
            balance,
            steps: 0,
            seconds: 0.0,
        }
    }

    /// `blocked` puts them back where they can be.
    fn step(&mut self, blocked: impl Fn(Vec3) -> Vec3, holds: impl Fn(Vec3) -> bool) -> Footed {
        let before = self.balance.feet(1.0);
        self.at = blocked(self.at + self.balance.speed() * STEP);
        let how = (self.balance).step(STEP, self.at, homes(self.at, self.size), holds);
        let feet = self.balance.feet(1.0);
        if how != Footed::Falls {
            // What was now is what was before.
            let old = self.balance.feet(0.0);
            assert!((0..2).all(|foot| (old[foot] - before[foot]).length() < 1e-9));
        }
        for foot in 0..2 {
            let off = feet[foot] - before[foot];
            // Feet are lifted to go anywhere, and do not leap.
            assert!(off.length() < 1e-9 || feet[foot].y > 0.0 || before[foot].y > 0.0);
            assert!(off.length() < 0.16, "{off:?}");
            self.steps += usize::from(feet[foot].y > 0.0 && before[foot].y == 0.0);
            // Whoever is over a foot this far away drags its toes, and will soon lift it.
            let away = (feet[foot] - self.at).length();
            assert!(
                how == Footed::Falls || away < 1.25 * build(self.size).leg,
                "{away}"
            );
        }
        assert!(feet[0].y == 0.0 || feet[1].y == 0.0);
        assert!(feet[1].x > feet[0].x, "legs cross: {feet:?}");
        self.seconds += STEP;
        how
    }

    fn end(&mut self) -> Footed {
        for _ in 0..600 {
            let how = self.step(|at| at, |_| true);
            if how != Footed::Unsteady {
                return how;
            }
        }
        panic!("still at it: {:?}", self.balance);
    }

    /// Whether the feet are under them again, as they were.
    fn stands(&self) -> bool {
        let homes = homes(self.at, self.size);
        let off = |foot: usize| (self.balance.feet(1.0)[foot] - homes[foot]).length();
        off(0) < 0.07 * self.size && off(1) < 0.07 * self.size
    }
}

#[test]
fn small_pushes_are_leaned_on_larger_ones_stepped_after_and_the_largest_are_too_much() {
    for eighth in 0..8 {
        for speed in [0.1, 0.2, 0.4, 0.8, 1.2, 2.0, 3.0, 5.0] {
            let mut one = Person::pushed(1.0, way(eighth) * speed);
            let how = one.end();
            let (steps, far) = (one.steps, one.at.length());
            println!(
                "{eighth} {speed}: {how:?}, {steps} steps, {far:.2} m, {:.2} s",
                one.seconds
            );
            if speed < 1.5 {
                assert!(how == Footed::Firm && one.stands());
                assert!(one.seconds < 3.0 && steps < 7);
                if speed < 0.15 {
                    assert!(steps == 0 && far < 0.05);
                } else if speed > 0.7 {
                    assert!(steps >= 2 && far > 0.3);
                }
            } else {
                assert!(how == Footed::Falls && one.seconds < 0.8);
            }
        }
    }
}

#[test]
fn somebody_small_takes_less_and_is_quicker() {
    // Everything goes by the root of the size, as for pendulums.
    for eighth in 0..8 {
        let falls = |size: f64, speed: f64| {
            Person::pushed(size, way(eighth) * speed).end() == Footed::Falls
        };
        let most = |size: f64| {
            (1..60)
                .map(|n| f64::from(n) * 0.05)
                .find(|v| falls(size, *v))
        };
        let [child, grown, giant] = [0.5, 1.0, 2.0].map(|size| most(size).unwrap());
        assert!(
            child < 0.85 * grown && grown < 0.85 * giant,
            "{child} {grown} {giant}"
        );
    }
}

#[test]
fn a_wall_stops_whoever_is_pushed_against_it() {
    let mut one = Person::pushed(1.0, Vec3::Z * 1.4);
    let wall = |at: Vec3| Vec3::new(at.x, at.y, at.z.min(0.3));
    let how = (0..600)
        .map(|_| one.step(wall, |_| true))
        .find(|how| *how != Footed::Unsteady);
    assert_eq!(how, Some(Footed::Firm));
    assert!(one.stands() && one.at.z < 0.31);
}

#[test]
fn nobody_stands_on_what_is_not_there() {
    // It would be a step or two on good ground.
    let mut one = Person::pushed(1.0, Vec3::Z * 1.0);
    let edge = |to: Vec3| to.z < 0.25;
    let how = (0..600)
        .map(|_| one.step(|at| at, edge))
        .find(|how| *how != Footed::Unsteady);
    assert_eq!(how, Some(Footed::Falls));
}

#[test]
fn a_second_push_comes_on_top_of_the_first() {
    for eighth in 0..8 {
        let [first, second] = [0.9, 1.2].map(|speed| way(eighth) * speed);
        let mut one = Person::pushed(1.0, first);
        for _ in 0..8 {
            assert_eq!(one.step(|at| at, |_| true), Footed::Unsteady);
        }
        one.balance.push(second);
        // Only straight ahead is the foot that is on its way already early enough.
        let how = one.end();
        assert_eq!(how == Footed::Firm, eighth == 0, "{eighth}");
        // Later it is just another one.
        let mut one = Person::pushed(1.0, first);
        assert_eq!(one.end(), Footed::Firm);
        one.balance.push(second);
        assert_eq!(one.end(), Footed::Firm, "{eighth}");
    }
}
