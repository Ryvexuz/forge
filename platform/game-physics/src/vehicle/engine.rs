//! What turns the driven wheels: a plain force, or an engine with gears.
//!
//! Both follow from the force that a vehicle has from standing still and its top speed. The first
//! gear gives that force, the last one ends at that speed, and the steps between are even.

use bodies::math::{exp, ln};

use crate::types::{VehicleInput, VehicleMotion, VehicleSpec};

/// Seconds without force while it changes gear.
const SHIFT: f32 = 0.2;
/// Turns of an engine that nobody presses, as part of the most.
const IDLE: f32 = 0.13;
/// A clutch that slips keeps it at least there while there is gas.
const CLUTCH: f32 = 0.35;
/// Where it is strongest, and how much less it is one part of all turns away from there.
const STRONGEST: f32 = 0.6;
const WEAKER: f32 = 1.8;
/// What holds it back without gas, in parts of its greatest force.
const DRAGS: f32 = 0.25;
/// Below this many metres per second it changes between forwards and backwards.
const TURNS_ROUND: f32 = 1.0;
/// How much of the weight the engine is like in the last gear, which the wheels have to turn as well.
const FLYWHEEL: f32 = 0.02;

/// How much shorter the first gear is than the last.
fn spread(gears: u8) -> f32 {
    1.0 + 0.7 * f32::from(gears.max(1) - 1)
}

/// How much shorter a gear is than the last one. That for going backwards is like the first.
pub(super) fn ratio(gears: u8, gear: i8) -> f32 {
    if gear == 0 {
        return 0.0;
    }
    let last = f32::from(gears.max(2) - 1);
    let above = f32::from(gears) - f32::from(gear.max(1));
    exp(ln(spread(gears)) * (above / last).max(0.0))
}

/// The part of the greatest force at a part of the most turns.
fn pulls(turns: f32) -> f32 {
    let away = turns - STRONGEST;
    let over = ((1.03 - turns) / 0.03).clamp(0.0, 1.0);
    (1.0 - WEAKER * away * away).max(0.0) * over
}

/// Turns of the engine, as part of the most, when the driven wheels go at `rims`.
pub(super) fn turns(spec: &VehicleSpec, motion: &VehicleMotion, gas: f32, rims: f32) -> f32 {
    let wheels = rims.abs() / spec.top_speed * ratio(spec.gears, motion.gear);
    let least = IDLE + (CLUTCH - IDLE) * gas.abs().min(1.0);
    wheels.max(least)
}

/// Changes gear if it is time, and says how much of the brake is on. `speed` is that of the
/// vehicle, forwards.
pub(super) fn change(
    spec: &VehicleSpec,
    input: &VehicleInput,
    motion: &mut VehicleMotion,
    speed: f32,
    dt: f32,
) -> f32 {
    let gas = input.throttle;
    if spec.gears == 0 {
        motion.gear = 0;
        motion.shift = 0.0;
        return input.brake;
    }
    let first = motion.gear == 0;
    motion.shift = (motion.shift - dt).max(0.0);
    let most = spec.gears as i8;
    let wanted = match input.gear {
        Some(gear) => gear.clamp(-1, most),
        None if gas < 0.0 && speed < TURNS_ROUND => -1,
        None if motion.gear < 0 && (gas <= 0.0 || speed < -TURNS_ROUND) => -1,
        None => {
            let gear = motion.gear.max(1);
            let turns = |gear: i8| speed.abs() / spec.top_speed * ratio(spec.gears, gear);
            // Whoever is in a hurry stays longer in a gear.
            let up = 0.5 + 0.42 * gas.abs();
            if turns(gear) > up && gear < most {
                gear + 1
            } else if gear > 1 && turns(gear - 1) < up * 0.85 {
                gear - 1
            } else {
                gear
            }
        }
    };
    if wanted != motion.gear && (motion.shift == 0.0 || wanted.signum() != motion.gear.signum()) {
        motion.gear = wanted;
        motion.shift = if first { 0.0 } else { SHIFT };
    }
    // Gas against the way that it goes is the brake, unless the driver changes gear.
    let against = gas * f32::from(motion.gear.signum());
    if input.gear.is_none() && against < 0.0 {
        input.brake.max(-against)
    } else {
        input.brake
    }
}

/// Newtons at the rims for how fast they go now.
pub(super) fn force(
    spec: &VehicleSpec,
    input: &VehicleInput,
    motion: &VehicleMotion,
    braked: bool,
    rims: f32,
) -> f32 {
    let gas = if braked { 0.0 } else { input.throttle };
    if spec.gears == 0 {
        // Nothing of it is left at top speed, in either direction.
        let towards = (rims * gas.signum()).max(0.0);
        return gas * spec.drive_force * (1.0 - towards / spec.top_speed).max(0.0);
    }
    if motion.shift > 0.0 || motion.gear == 0 {
        return 0.0;
    }
    let short = ratio(spec.gears, motion.gear) / spread(spec.gears);
    let way = f32::from(motion.gear.signum());
    let most = spec.drive_force * short;
    let gas = if input.gear.is_some() {
        gas.max(0.0)
    } else {
        (gas * way).max(0.0)
    };
    let turns = turns(spec, motion, gas, rims);
    let back = DRAGS * (1.0 - gas) * turns * (rims / 2.0).clamp(-1.0, 1.0);
    most * (way * gas * pulls(turns) - back)
}

/// What the engine weighs for the driven wheels, in parts of the vehicle.
pub(super) fn flywheel(spec: &VehicleSpec, motion: &VehicleMotion) -> f32 {
    if spec.gears == 0 || motion.shift > 0.0 {
        return 0.0;
    }
    let short = ratio(spec.gears, motion.gear);
    FLYWHEEL * short * short
}

/// The gear, and how fast the engine turns, of a vehicle of which nothing but this is known.
pub(super) fn guess(spec: &VehicleSpec, input: &VehicleInput, speed: f32) -> (i8, f32) {
    let mut motion = VehicleMotion::default();
    for _ in 0..=spec.gears {
        let before = motion.gear;
        change(spec, input, &mut motion, speed, SHIFT);
        if motion.gear == before {
            break;
        }
    }
    (motion.gear, turns(spec, &motion, input.throttle, speed))
}
