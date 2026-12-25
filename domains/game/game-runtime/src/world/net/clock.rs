//! Keeps the clocks of a player's computer in step with the server.
//!
//! The own player has to be ahead, so that commands arrive just before they are needed. The others
//! have to be behind, so that the next snapshot has arrived before it is shown. Both distances
//! follow the line: they grow at once when it gets worse and shrink slowly. The clocks run a little
//! faster or slower for that, which nobody notices, and jump only when they are far off.

use std::collections::VecDeque;

use super::state::Step;

/// Measurements of this many seconds count.
const MEMORY: f64 = 4.0;
/// The clocks run at most this much faster or slower.
const HURRY: f64 = 0.05;
/// Coming closer to the server again takes longer, because the line may get worse again.
const RELAX: f64 = 0.01;
/// Further off than this many steps, a clock jumps.
const JUMP: f64 = 15.0;
/// Commands should be there this many steps before they are needed. If one packet gets lost, the
/// next one brings its commands along, one step later.
const SPARE: f64 = 1.0;

/// The largest of what was measured in the last moments.
#[derive(Debug, Default)]
struct Worst(VecDeque<(f64, f64)>);

impl Worst {
    fn add(&mut self, now: f64, value: f64) {
        while self.0.back().is_some_and(|(_, last)| *last <= value) {
            self.0.pop_back();
        }
        self.0.push_back((now, value));
    }

    fn get(&mut self, now: f64) -> Option<f64> {
        while self.0.len() > 1
            && self
                .0
                .front()
                .is_some_and(|(at, _)| now - at > MEMORY * 60.0)
        {
            self.0.pop_front();
        }
        self.0.front().map(|(_, value)| *value)
    }
}

/// Times are in steps of the server and count from the start of the program.
#[derive(Debug, Default)]
pub struct Clock {
    /// Steps between two snapshots.
    interval: f64,
    /// How far `step` has to be ahead of the local time for a command that just arrives in time.
    lead: Worst,
    /// How late snapshots come.
    late: Worst,
    /// The step that the own player is in.
    pub step: Step,
    /// The moment that the others are shown in.
    pub view: f64,
    running: bool,
}

/// What to do in a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pace {
    /// The time that passes for the own player, for each second.
    pub speed: f64,
    /// Steps to make up for at once, or to leave out if it is negative.
    pub jump: f64,
}

impl Clock {
    pub fn new(interval: u32) -> Self {
        Self {
            interval: f64::from(interval),
            ..Self::default()
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// A snapshot of `step` has arrived. `round_trip` is in steps.
    pub fn snapshot(&mut self, now: f64, step: Step, round_trip: f64) {
        self.late.add(now, now - f64::from(step));
        if !self.running {
            self.running = true;
            let ahead = round_trip + SPARE + 2.0;
            self.step = step + ahead.ceil().clamp(1.0, 120.0) as Step;
            self.view = (f64::from(step) - 2.0 * self.interval).max(0.0);
        }
    }

    /// The server says how long before its time the command of a step came. `sent` is when it left
    /// here.
    pub fn margin(&mut self, now: f64, sent: f64, command: Step, margin: i32) {
        self.lead
            .add(now, f64::from(command) - sent - f64::from(margin) + SPARE);
    }

    /// `rest` is the part of the current step that has passed already.
    pub fn pace(&mut self, now: f64, rest: f64) -> Pace {
        let steady = Pace {
            speed: 1.0,
            jump: 0.0,
        };
        let Some(lead) = self.lead.get(now).filter(|_| self.running) else {
            return steady;
        };
        let off = now + lead - (f64::from(self.step) + rest);
        if off.abs() > JUMP {
            return Pace {
                speed: 1.0,
                jump: off.round(),
            };
        }
        // A bit too early is fine.
        let off = if (-1.0..0.0).contains(&off) { 0.0 } else { off };
        Pace {
            speed: 1.0 + (off * 0.03).clamp(-RELAX, HURRY),
            jump: 0.0,
        }
    }

    /// Moves the view on by one step of the own player, which lasts `passed`. `now` is when the step
    /// was due, so that late frames do not make the others stumble.
    pub fn advance_view(&mut self, now: f64, passed: f64) {
        // Two snapshots behind, one of them may get lost.
        let late = self.late.get(now).unwrap_or(0.0);
        let goal = now - late - 2.0 * self.interval;
        let off = goal - (self.view + passed);
        self.view += passed;
        if off.abs() > JUMP {
            self.view = goal;
        } else {
            self.view += (off * 0.03).clamp(-HURRY, RELAX) * passed;
        }
        self.view = self.view.max(0.0);
    }
}

#[cfg(test)]
mod tests {
    use foundation::rng::Rng;

    use super::*;

    /// Plays for a while over a line with this delay and jitter and returns how early commands came
    /// and how old snapshots were when they were shown, each at least, on average and at most.
    fn line(delay: f64, jitter: f64, seconds: usize) -> ([f64; 3], [f64; 3]) {
        let mut rng = Rng::from_seed(5);
        let mut wait = || delay + jitter * (2.0 * f64::from(rng.next_f32_unit()) - 1.0);
        let mut clock = Clock::new(2);
        type Margin = (Step, i32, f64);
        let mut down: Vec<(f64, Step, Option<Margin>)> = Vec::new();
        let mut up: Vec<(f64, Step, f64)> = Vec::new();
        let mut rest = 0.0;
        let mut newest = None;
        let (mut early, mut shown) = (Vec::new(), Vec::new());
        let mut latest = 0;
        for tick in 0..seconds * 60 {
            let now = tick as f64;
            // The server is 100 steps older than the client.
            let server = tick as Step + 100;
            up.retain(|(at, command, sent)| {
                if *at <= now {
                    let margin = *command as i32 - server as i32 - 1;
                    newest = Some((*command, margin, *sent));
                    if tick > 600 {
                        early.push(f64::from(margin));
                    }
                }
                *at > now
            });
            if server.is_multiple_of(2) {
                down.push((now + wait(), server, newest));
            }
            down.retain(|(at, step, margin)| {
                if *at <= now {
                    latest = latest.max(*step);
                    clock.snapshot(now, *step, 2.0 * delay);
                    if let Some((command, margin, sent)) = margin {
                        clock.margin(now, *sent, *command, *margin);
                    }
                }
                *at > now
            });
            let pace = clock.pace(now, rest);
            rest += pace.speed + pace.jump;
            while rest >= 1.0 && clock.is_running() {
                rest -= 1.0;
                clock.step += 1;
                clock.advance_view(now - rest, 1.0 / pace.speed);
                up.push((now + wait(), clock.step, now));
            }
            if tick > 600 {
                shown.push(f64::from(latest) - clock.view);
            }
        }
        let summary = |all: &[f64]| {
            let least = all.iter().copied().fold(f64::MAX, f64::min);
            let most = all.iter().copied().fold(f64::MIN, f64::max);
            [least, all.iter().sum::<f64>() / all.len() as f64, most]
        };
        (summary(&early), summary(&shown))
    }

    #[test]
    fn commands_come_in_time_and_the_next_snapshot_is_there() {
        for (delay, jitter) in [(0.0, 0.0), (3.0, 0.5), (6.0, 1.2), (18.0, 3.0)] {
            let (early, shown) = line(delay, jitter, 60);
            assert!(early[0] >= 0.0, "{delay}: {early:?}");
            assert!(early[1] < 3.0 + 2.0 * jitter, "{delay}: {early:?}");
            // Between the last two snapshots, with one to spare.
            assert!(shown[0] >= 2.0, "{delay}: {shown:?}");
            assert!(shown[1] < 6.0 + 2.0 * jitter, "{delay}: {shown:?}");
        }
    }

    #[test]
    fn a_clock_that_is_far_off_jumps() {
        let mut clock = Clock::new(2);
        clock.snapshot(0.0, 1000, 6.0);
        assert_eq!(clock.step, 1009);
        clock.margin(0.0, 0.0, 1009, -40);
        assert_eq!(clock.pace(0.0, 0.0).jump, 41.0);
        let mut clock = Clock::new(2);
        clock.snapshot(0.0, 1000, 6.0);
        clock.margin(0.0, 0.0, 1009, 60);
        assert_eq!(clock.pace(0.0, 0.0).jump, -59.0);
    }
}
