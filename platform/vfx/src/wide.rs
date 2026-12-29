//! How turbulent air moves particles, several at a time.

use crate::noise::Flow;

/// Particles in one go.
pub const WIDE: usize = 8;

/// The air in one step.
pub struct Flight {
    pub wind: [f32; 3],
    /// What is added to each speed.
    pub push: [f32; 3],
    /// Share of the speed against the air that is left.
    pub keep: f32,
    pub seconds: f32,
    pub flow: Flow,
    /// Speed of the swirls.
    pub strength: f32,
    /// Swirls per metre.
    pub per: f32,
    /// How far the flow has gone up.
    pub rise: f32,
}

/// Moves particles on by one step. Every processor gets the same places: wider registers change
/// nothing in how the numbers round.
pub fn fly(at: &mut [Vec<f32>; 3], speed: &mut [Vec<f32>; 3], how: &Flight) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        // SAFETY: The processor has what `fly_wide` needs, as asked right before.
        return unsafe { fly_wide(at, speed, how) };
    }
    fly_on(at, speed, how);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn fly_wide(at: &mut [Vec<f32>; 3], speed: &mut [Vec<f32>; 3], how: &Flight) {
    fly_on(at, speed, how);
}

// Everything in here has to end up inside `fly_wide`. What stays a function of its own is made for
// any processor, which is slow. That is why nothing maps over arrays here.
#[inline(always)]
fn fly_on(at: &mut [Vec<f32>; 3], speed: &mut [Vec<f32>; 3], how: &Flight) {
    let half = 0.5 * how.seconds;
    for from in (0..at[0].len()).step_by(WIDE) {
        let mut places = [some(&at[0], from), some(&at[1], from), some(&at[2], from)];
        let mut inside = places;
        for side in &mut inside {
            for v in side {
                *v *= how.per;
            }
        }
        for y in &mut inside[1] {
            *y -= how.rise;
        }
        let flow = how.flow.at(&inside);
        for side in 0..3 {
            let mut speeds = some(&speed[side], from);
            for i in 0..WIDE {
                let to = how.wind[side] + flow[side][i] * how.strength;
                let new = to + (speeds[i] - to) * how.keep + how.push[side];
                places[side][i] += (speeds[i] + new) * half;
                speeds[i] = new;
            }
            put(&mut at[side], from, &places[side]);
            put(&mut speed[side], from, &speeds);
        }
    }
}

/// The numbers from `from` on. Those after the end are 0.
#[inline(always)]
fn some(of: &[f32], from: usize) -> [f32; WIDE] {
    let rest = &of[from..];
    match rest.first_chunk() {
        Some(all) => *all,
        None => {
            let mut some = [0.0; WIDE];
            some[..rest.len()].copy_from_slice(rest);
            some
        }
    }
}

#[inline(always)]
fn put(of: &mut [f32], from: usize, all: &[f32; WIDE]) {
    let rest = &mut of[from..];
    match rest.first_chunk_mut() {
        Some(to) => *to = *all,
        None => rest.copy_from_slice(&all[..rest.len()]),
    }
}
