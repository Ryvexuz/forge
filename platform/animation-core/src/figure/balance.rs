//! How somebody keeps their balance who was pushed: by leaning on their feet, or by steps to where
//! they can come to rest, or not at all.
//!
//! The body is the end of a pendulum that stands on the ground. With its speed there is one place
//! where it could stop if it stood there, the capture point (Pratt and others, 2006). As long as
//! that is within the feet, leaning is enough. Otherwise a foot has to get there while the body
//! goes on falling, and whoever cannot reach far or fast enough falls down.
//!
//! All of this is on level ground. Places are in the world, and their height is not used.

use crate::math::Vec3;

const GRAVITY: f64 = 9.81;
/// Seconds until somebody who is pushed begins to lift a foot.
const NOTICES: f64 = 0.09;
/// Seconds that a step takes in need, and one that only puts the feet right, for legs of a metre.
const QUICK: f64 = 0.29;
const EASY: f64 = 0.42;
/// How far from under the body a foot comes down at most, in lengths of a leg.
const REACH: f64 = 0.68;
/// How far the body can be from what it stands on, in parts of its height, before nothing helps.
const LEAN: f64 = 0.75;
/// So many steps without getting anywhere, and the legs give up.
const STEPS: u32 = 7;
/// How much of the distance between the feet stays when one passes the other.
const APART: f64 = 0.55;
/// In a step the way is settled when so much of it is over.
const SETTLED: f64 = 0.65;
/// No foot moves any faster, in metres per second.
const FASTEST: f64 = 8.5;
/// How high a foot is lifted, in lengths of a leg, for a step as long as the leg.
const LIFT: f64 = 0.16;
/// Slower than this, in metres per second, somebody stands.
const STANDS: f64 = 0.04;
/// Feet this far from where they belong stay there, in lengths of a leg.
const ASKEW: f64 = 0.05;

/// As many numbers say all about a [`Balance`].
pub const BALANCE: usize = 3 + 11 * 3 + 7;

/// The measures of somebody, in metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Build {
    /// Of the middle of the body above the ground.
    pub height: f64,
    /// The length of a leg.
    pub leg: f64,
    /// How far a foot holds around its middle.
    pub foot: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    foot: usize,
    from: Vec3,
    /// Where it is by now, over the ground.
    now: Vec3,
    to: Vec3,
    /// Seconds since it began, and that it takes.
    time: f64,
    takes: f64,
}

/// How it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Footed {
    /// They stand as before.
    Firm,
    Unsteady,
    /// Nothing keeps them up any more.
    Falls,
}

/// Somebody who is about to lose their balance.
#[derive(Clone, Debug, PartialEq)]
pub struct Balance {
    build: Build,
    at: Vec3,
    speed: Vec3,
    /// Where the middles of the feet are on the ground, or come from.
    feet: [Vec3; 2],
    /// Where they were a step of time ago and are now, with how high they are lifted for a height.
    shown: [[Vec3; 2]; 2],
    step: Option<Step>,
    steps: u32,
    /// Seconds since the last push.
    since: f64,
    /// Somebody else moves the body, so it does not go where it would have to for its feet.
    led: bool,
}

fn level(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

fn at_most(v: Vec3, most: f64) -> Vec3 {
    let length = v.length();
    if length > most {
        v * (most / length)
    } else {
        v
    }
}

/// The place in a list of one or two feet, and between them, that is closest to another.
fn nearest(feet: &[Vec3], to: Vec3) -> Vec3 {
    let first = feet[0];
    let way = feet[feet.len() - 1] - first;
    let long = way.dot(way);
    if long < 1e-12 {
        return first;
    }
    first + way * ((to - first).dot(way) / long).clamp(0.0, 1.0)
}

impl Balance {
    /// Somebody at a place with a speed, and the middles of their feet.
    pub fn new(build: Build, at: Vec3, speed: Vec3, feet: [Vec3; 2]) -> Self {
        let feet = feet.map(level);
        Self {
            build,
            at: level(at),
            speed: level(speed),
            feet,
            shown: [feet; 2],
            step: None,
            steps: 0,
            since: 0.0,
            led: false,
        }
    }

    /// All of it as numbers, for [`Self::from_numbers`].
    pub fn numbers(&self) -> [f64; BALANCE] {
        let Build { height, leg, foot } = self.build;
        let step = self.step.unwrap_or(Step {
            foot: 0,
            from: Vec3::ZERO,
            now: Vec3::ZERO,
            to: Vec3::ZERO,
            time: 0.0,
            takes: 0.0,
        });
        let [before, now] = self.shown;
        let places = [self.at, self.speed, self.feet[0], self.feet[1]];
        let places = places.into_iter().chain(before).chain(now);
        let places = places.chain([step.from, step.now, step.to]);
        let rest = [
            f64::from(u8::from(self.step.is_some())),
            step.foot as f64,
            step.time,
            step.takes,
            self.steps.into(),
            self.since,
            f64::from(u8::from(self.led)),
        ];
        let mut all = [height, leg, foot]
            .into_iter()
            .chain(places.flat_map(|v| [v.x, v.y, v.z]))
            .chain(rest);
        std::array::from_fn(|_| all.next().unwrap_or(0.0))
    }

    /// `None` if nobody could have said them.
    pub fn from_numbers(numbers: &[f64; BALANCE]) -> Option<Self> {
        let ([height, leg, foot], rest) = numbers.split_first_chunk()?;
        let place = |i: usize| Vec3::new(rest[3 * i], rest[3 * i + 1], rest[3 * i + 2]);
        let (_, [steps_on, on, time, takes, steps, since, led]) = rest.split_last_chunk()?;
        let sound = numbers.iter().all(|v| v.is_finite())
            && [height, leg, foot, takes].iter().all(|v| **v >= 0.0)
            && *height > 0.0
            && (*steps_on == 0.0 || *takes > 0.0)
            && [0.0, 1.0].contains(on);
        sound.then(|| Self {
            build: Build {
                height: *height,
                leg: *leg,
                foot: *foot,
            },
            at: place(0),
            speed: place(1),
            feet: [place(2), place(3)],
            shown: [[place(4), place(5)], [place(6), place(7)]],
            step: (*steps_on != 0.0).then(|| Step {
                foot: *on as usize,
                from: place(8),
                now: place(9),
                to: place(10),
                time: *time,
                takes: *takes,
            }),
            steps: *steps as u32,
            since: *since,
            led: *led != 0.0,
        })
    }

    /// Another push while they are at it.
    pub fn push(&mut self, speed: Vec3) {
        self.speed += level(speed);
        self.steps = 0;
        if self.step.is_none() {
            self.since = 0.0;
        }
    }

    /// Moves all of them with what they stand on.
    pub fn ride(&mut self, by: Vec3) {
        let by = level(by);
        self.at += by;
        let shown = self.shown.iter_mut().flatten();
        for at in self.feet.iter_mut().chain(shown) {
            *at += by;
        }
        if let Some(step) = &mut self.step {
            for at in [&mut step.from, &mut step.now, &mut step.to] {
                *at += by;
            }
        }
    }

    /// Goes along with a body that somebody else moves this fast.
    pub fn follow(&mut self, speed: Vec3) {
        self.speed = level(speed);
        self.led = true;
    }

    /// How fast they go over the ground now.
    pub fn speed(&self) -> Vec3 {
        self.speed
    }

    /// Where the middles of the feet are over the ground, and how high they are lifted. `part` is
    /// how far it is from the step before the last to the last.
    pub fn feet(&self, part: f64) -> [Vec3; 2] {
        let [before, now] = &self.shown;
        [0, 1].map(|foot| before[foot] + (now[foot] - before[foot]) * part)
    }

    /// How far the body leans away from what it stands on: the sine of that, along the ground.
    pub fn lean(&self) -> Vec3 {
        (self.at - nearest(self.standing(), self.at)) * (1.0 / self.build.height)
    }

    fn standing(&self) -> &[Vec3] {
        match self.step {
            Some(Step { foot, .. }) => &self.feet[1 - foot..2 - foot],
            None => &self.feet,
        }
    }

    /// How quickly the body falls over, as a power of e in a second.
    fn rate(&self) -> f64 {
        (GRAVITY / self.build.height).sqrt()
    }

    /// Where they could come to rest.
    fn capture(&self) -> Vec3 {
        self.at + self.speed * (1.0 / self.rate())
    }

    /// Where they press on the ground to get the capture point to `middle`.
    fn presses(&self, feet: &[Vec3], capture: Vec3, middle: Vec3) -> Vec3 {
        let wanted = capture + (capture - middle);
        let foot = nearest(feet, wanted);
        foot + at_most(wanted - foot, self.build.foot)
    }

    /// The body after some seconds of pressing on a place, as where it is and how fast.
    fn after(&self, pressed: Vec3, seconds: f64) -> (Vec3, Vec3) {
        let rate = self.rate();
        let (off, turn) = (self.at - pressed, rate * seconds);
        let (sinh, cosh) = (turn.sinh(), turn.cosh());
        let at = pressed + off * cosh + self.speed * (sinh / rate);
        (at, off * (rate * sinh) + self.speed * cosh)
    }

    /// Where a foot has to come down in `seconds`, and how much too short that is. `homes` is where
    /// the feet would be if they stood as they should.
    fn target(&self, foot: usize, seconds: f64, homes: [Vec3; 2]) -> (Vec3, f64) {
        let other = self.feet[1 - foot];
        let apart = homes[foot] - homes[1 - foot];
        let own = other + apart;
        let capture = self.capture();
        let pressed = self.presses(&[other], capture, other);
        let (at, speed) = self.after(pressed, seconds);
        let lands = at + speed * (1.0 / self.rate());
        // Whoever can stop between the feet as they should be puts them there.
        let foot_size = self.build.foot;
        if (lands - nearest(&[other, own], lands)).length() < foot_size {
            return (own, 0.0);
        }
        // Not right on it but a bit farther, which leaves something to press against.
        let on = (lands - other).try_normalize(1e-9).unwrap_or(Vec3::ZERO);
        let mut to = lands + on * (0.5 * foot_size);
        // Legs do not cross.
        if let Some(side) = apart.try_normalize(1e-6) {
            let off = (to - other).dot(side);
            to += side * (apart.length() * APART - off).max(0.0);
        }
        let to = at + at_most(to - at, self.build.leg * REACH);
        let short = (lands - nearest(&[other, to], lands)).length() - foot_size;
        (to, short.max(0.0))
    }

    /// Goes on by a step of time. `at` is where the body got to since the last one, which may be
    /// less far than it wanted if something was in the way. `holds` says whether there is ground
    /// for a foot at a place.
    pub fn step(
        &mut self,
        seconds: f64,
        at: Vec3,
        homes: [Vec3; 2],
        holds: impl Fn(Vec3) -> bool,
    ) -> Footed {
        let homes = homes.map(level);
        let moved = (level(at) - self.at) * (1.0 / seconds);
        if self.since > 0.0 && (moved - self.speed).length() > 0.25 * self.speed.length() + 0.05 {
            // Something was in the way.
            self.speed = at_most(moved, self.speed.length());
        }
        self.at = level(at);
        self.since += seconds;
        let slow = self.build.leg.max(0.01).sqrt();

        if let Some(step) = self.step {
            let mut step = step;
            let passed = |time: f64| {
                let part = (time / step.takes).clamp(0.0, 1.0);
                part * part * (3.0 - 2.0 * part)
            };
            let [before, now] = [step.time, step.time + seconds].map(passed);
            step.time += seconds;
            let left = step.takes - step.time;
            if step.time < SETTLED * step.takes {
                step.to = self.target(step.foot, left, homes).0;
            }
            // So much of what is left of the way, wherever that goes to by now.
            let goes = (step.to - step.now) * ((now - before) / (1.0 - before).max(1e-9));
            step.now += at_most(goes, FASTEST * seconds);
            self.step = Some(step);
            if left <= 0.0 {
                self.step = None;
                self.steps += 1;
                self.feet[step.foot] = step.now;
                if !holds(step.now) {
                    return Footed::Falls;
                }
            }
        }

        let capture = self.capture();
        let middle = (homes[0] + homes[1]) * 0.5;
        // Where the feet should be when the body does not move any more.
        let askew = |foot: usize| {
            let off = self.feet[1 - foot] + homes[foot] - homes[1 - foot] - self.feet[foot];
            off.length() > ASKEW * self.build.leg
        };
        let mut lean_to = (self.feet[0] + self.feet[1]) * 0.5 + self.at - middle;
        lean_to = nearest(&self.feet, lean_to);
        if self.step.is_none() {
            let out = (capture - nearest(&self.feet, capture)).length();
            let begin = |foot: usize, takes: f64| Step {
                foot,
                from: self.feet[foot],
                now: self.feet[foot],
                to: self.target(foot, takes, homes).0,
                time: 0.0,
                takes,
            };
            if out > self.build.foot {
                if self.since >= NOTICES {
                    let cost = |foot: usize| {
                        let (to, short) = self.target(foot, QUICK * slow, homes);
                        short + 0.15 * (to - self.feet[foot]).length()
                    };
                    let foot = usize::from(cost(1) < cost(0));
                    self.step = Some(begin(foot, QUICK * slow));
                }
            } else if askew(0) || askew(1) {
                // The foot that is farther from under the body goes, when the other one holds it.
                let far = |foot: usize| (self.feet[foot] - homes[foot]).length();
                let foot = usize::from(far(1) > far(0));
                let stays = self.feet[1 - foot];
                let over = (capture - stays).length() < 0.6 * self.build.foot;
                if over || (self.led && self.speed.length() < STANDS) {
                    self.step = Some(begin(foot, EASY * slow));
                } else {
                    lean_to = stays;
                }
            }
        }

        let standing = self.standing();
        let lean_to = if standing.len() == 1 {
            standing[0]
        } else {
            lean_to
        };
        let away = (self.at - nearest(standing, self.at)).length();
        let outside = (capture - nearest(standing, capture)).length() > self.build.foot;
        if away > LEAN * self.build.height || (self.steps >= STEPS && outside) {
            return Footed::Falls;
        }
        let pressed = self.presses(standing, capture, lean_to);
        self.speed = self.after(pressed, seconds).1;

        let [before, now] = &mut self.shown;
        *before = *now;
        *now = self.feet;
        if let Some(step) = self.step {
            let part = (step.time / step.takes).clamp(0.0, 1.0);
            let long = (step.to - step.from).length().min(self.build.leg);
            let up = LIFT * (0.3 * self.build.leg + 0.7 * long);
            now[step.foot] = step.now + Vec3::Y * (up * (std::f64::consts::PI * part).sin());
        }
        let stands = self.step.is_none()
            && !askew(0)
            && !askew(1)
            && self.speed.length() < STANDS
            && (self.led || (capture - lean_to).length() < 0.3 * self.build.foot);
        if stands {
            Footed::Firm
        } else {
            Footed::Unsteady
        }
    }
}
