//! Values that change over time, with keys that an animator sets.

/// The usual reach of a handle: a third of the way to the next key, where a curve is an ordinary
/// cubic.
const THIRD: f64 = 1.0 / 3.0;

/// Where a curve leaves a key or arrives at it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Handle {
    /// Values per second.
    pub slope: f32,
    /// How far it reaches, as a share of the time to the other key. Usually a third.
    pub reach: f32,
}

impl Handle {
    pub fn new(slope: f32) -> Self {
        Self {
            slope,
            reach: THIRD as f32,
        }
    }
}

/// How a curve goes on from a key to the next one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Ease {
    /// Without a corner, and never further than the keys around.
    #[default]
    Smooth,
    Linear,
    /// Stays until the next key.
    Hold,
    /// By hand. A curve arrives at a key by its `arrive`, also when the key before is smooth.
    Free {
        arrive: Handle,
        leave: Handle,
    },
    /// By hand up to the key, and then on like one that is linear or holds.
    Into {
        arrive: Handle,
        then: Then,
    },
}

/// What a key can do after itself without handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Linear,
    Hold,
}

impl Ease {
    /// `None` for one that bends.
    pub const fn then(self) -> Option<Then> {
        match self {
            Self::Linear => Some(Then::Linear),
            Self::Hold => Some(Then::Hold),
            Self::Into { then, .. } => Some(then),
            Self::Smooth | Self::Free { .. } => None,
        }
    }

    /// The handle by which a curve arrives, if somebody made it.
    pub const fn arrive_mut(&mut self) -> Option<&mut Handle> {
        match self {
            Self::Free { arrive, .. } | Self::Into { arrive, .. } => Some(arrive),
            Self::Smooth | Self::Linear | Self::Hold => None,
        }
    }
}

impl From<Then> for Ease {
    fn from(then: Then) -> Self {
        match then {
            Then::Linear => Self::Linear,
            Then::Hold => Self::Hold,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    /// Seconds.
    pub at: f32,
    pub value: f32,
    pub ease: Ease,
}

impl Key {
    pub fn new(at: f32, value: f32) -> Self {
        Self {
            at,
            value,
            ease: Ease::Smooth,
        }
    }
}

/// How a curve is before its first key, or after its last one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Past {
    /// The value stays.
    #[default]
    Stay,
    /// Straight on, the way it goes at that key.
    On,
    /// Its keys again and again.
    Again,
    /// Again and again, and each time from where it was.
    Further,
    /// Again and again, there and back.
    Mirror,
}

/// Keys with rising times, and how it is before and after them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curve(pub Vec<Key>, pub [Past; 2]);

impl From<Vec<Key>> for Curve {
    fn from(keys: Vec<Key>) -> Self {
        Self::new(keys)
    }
}

impl Curve {
    pub fn new(keys: Vec<Key>) -> Self {
        Self(keys, [Past::Stay; 2])
    }

    pub fn constant(value: f32) -> Self {
        Self::new(vec![Key::new(0.0, value)])
    }

    /// Whether it jumps to another value after `from` and up to `to`.
    pub fn jumps(&self, from: f64, to: f64) -> bool {
        if self.jumps_at_key(from, to) {
            return true;
        }
        let (Some(first), Some(last)) = (self.0.first(), self.0.last()) else {
            return false;
        };
        let (begin, end) = (f64::from(first.at), f64::from(last.at));
        let (length, middle) = (end - begin, (from + to) / 2.0);
        let past = if middle < begin { self.1[0] } else { self.1[1] };
        let inside = middle >= begin && middle <= end;
        if inside || length <= 0.0 || matches!(past, Past::Stay | Past::On) {
            return false;
        }
        // It repeats its keys, and with them their jumps.
        let (a, b) = ((from - begin) / length, (to - begin) / length);
        let (first_round, last_round) = (a.floor(), b.floor());
        if past == Past::Again && first_round != last_round && first.value != last.value {
            return true;
        }
        let rounds = last_round - first_round;
        if rounds > 1.0 {
            return self.jumps_at_key(begin, end);
        }
        (0..=rounds as i32).any(|round| {
            let round = first_round + f64::from(round);
            let (a, b) = ((a - round).clamp(0.0, 1.0), (b - round).clamp(0.0, 1.0));
            let back = past == Past::Mirror && round.rem_euclid(2.0) == 1.0;
            let (a, b) = if back { (1.0 - b, 1.0 - a) } else { (a, b) };
            self.jumps_at_key(begin + a * length, begin + b * length)
        })
    }

    fn jumps_at_key(&self, from: f64, to: f64) -> bool {
        let pairs = self.0.windows(2);
        pairs.into_iter().any(|pair| {
            let at = f64::from(pair[1].at);
            pair[0].ease.then() == Some(Then::Hold)
                && pair[0].value != pair[1].value
                && from < at
                && at <= to
        })
    }

    /// `None` without keys.
    pub fn at(&self, time: f64) -> Option<f32> {
        let (first, last) = (self.0.first()?, self.0.last()?);
        let (begin, end) = (f64::from(first.at), f64::from(last.at));
        let past = match time {
            time if time < begin => self.1[0],
            time if time > end => self.1[1],
            _ => Past::Stay,
        };
        let length = end - begin;
        if past == Past::Stay || length <= 0.0 {
            return self.between_keys(time);
        }
        let gone = time - begin;
        let (round, inside) = ((gone / length).floor(), gone.rem_euclid(length));
        match past {
            Past::Stay | Past::Again => self.between_keys(begin + inside),
            Past::On => {
                let after = time > end;
                let (key, from) = if after { (last, end) } else { (first, begin) };
                let slope = f64::from(self.slope_out(after));
                Some((f64::from(key.value) + slope * (time - from)) as f32)
            }
            Past::Further => {
                let higher = f64::from(last.value) - f64::from(first.value);
                let value = f64::from(self.between_keys(begin + inside)?);
                Some((value + round * higher) as f32)
            }
            Past::Mirror => {
                let back = round.rem_euclid(2.0) == 1.0;
                let inside = if back { length - inside } else { inside };
                self.between_keys(begin + inside)
            }
        }
    }

    /// The slope at the first key toward the time before it, or at the last one toward the time
    /// after it.
    fn slope_out(&self, after: bool) -> f32 {
        let last = self.0.len() - 1;
        let from = if after { last.checked_sub(1) } else { Some(0) };
        let Some([a, b]) = from.and_then(|at| Some([self.0.get(at)?, self.0.get(at + 1)?])) else {
            return 0.0;
        };
        match a.ease.then() {
            Some(Then::Hold) => 0.0,
            Some(Then::Linear) => (b.value - a.value) / (b.at - a.at),
            _ if after => self.handles(last)[0].slope,
            _ => self.handles(0)[1].slope,
        }
    }

    fn between_keys(&self, time: f64) -> Option<f32> {
        let next = self.0.partition_point(|key| f64::from(key.at) <= time);
        let Some(from) = next.checked_sub(1) else {
            return self.0.first().map(|key| key.value);
        };
        let key = self.0[from];
        let Some(to) = self.0.get(next) else {
            return Some(key.value);
        };
        let length = f64::from(to.at) - f64::from(key.at);
        let gone = (time - f64::from(key.at)) / length;
        let (a, b) = (f64::from(key.value), f64::from(to.value));
        let (leave, arrive) = match key.ease.then() {
            Some(Then::Hold) => return Some(key.value),
            Some(Then::Linear) => return Some((a + (b - a) * gone) as f32),
            None => (self.handles(from)[1], self.handles(next)[0]),
        };
        // Four points of a Bézier curve, over time and value.
        let (first, second) = (f64::from(leave.reach), f64::from(arrive.reach));
        let up = |handle: Handle, reach: f64| f64::from(handle.slope) * reach * length;
        let way = [0.0, first, 1.0 - second, 1.0];
        let u = when(way, gone);
        let value = bezier([a, a + up(leave, first), b - up(arrive, second), b], u);
        Some(value as f32)
    }

    /// How the curve arrives at a key and leaves it. What is before a key that is linear or holds
    /// takes no notice of its own handles, nor does what is after one.
    pub fn handles(&self, at: usize) -> [Handle; 2] {
        match self.0[at].ease {
            Ease::Free { arrive, leave } => [arrive, leave],
            Ease::Into { arrive, .. } => [arrive, Handle::new(self.slope(at))],
            _ => [Handle::new(self.slope(at)); 2],
        }
    }

    /// The slope at a key so that the curve has no corner there, and does not swing further than its
    /// neighbours. The top of a hill is flat (Fritsch and Butland, 1984), and so are the
    /// ends, unless the curve goes straight on there.
    pub fn slope(&self, at: usize) -> f32 {
        let around = at
            .checked_sub(1)
            .and_then(|before| Some([self.0.get(before)?, self.0.get(at)?, self.0.get(at + 1)?]));
        let Some([before, key, after]) = around else {
            let (first, after) = (at == 0, at > 0);
            let on = self.1[usize::from(after)] == Past::On;
            let near = if first { Some(0) } else { at.checked_sub(1) };
            let near = near.filter(|_| on);
            let ends = near.and_then(|at| Some([self.0.get(at)?, self.0.get(at + 1)?]));
            return ends.map_or(0.0, |[a, b]| (b.value - a.value) / (b.at - a.at));
        };
        let (h0, h1) = (
            f64::from(key.at) - f64::from(before.at),
            f64::from(after.at) - f64::from(key.at),
        );
        let s0 = (f64::from(key.value) - f64::from(before.value)) / h0;
        let s1 = (f64::from(after.value) - f64::from(key.value)) / h1;
        if s0 * s1 <= 0.0 {
            return 0.0;
        }
        let (w0, w1) = (2.0 * h1 + h0, h1 + 2.0 * h0);
        ((w0 + w1) / (w0 / s0 + w1 / s1)) as f32
    }

    /// Sets a key at this time. One that is there already keeps how it goes on.
    pub fn set(&mut self, at: f32, value: f32) {
        let place = self.0.partition_point(|key| key.at < at);
        match self.0.get_mut(place) {
            Some(key) if key.at == at => key.value = value,
            _ => self.0.insert(place, Key::new(at, value)),
        }
    }

    /// Adds a key that leaves the curve as it is, and says which one it is. What the keys around it
    /// did on their own they do by hand afterwards. `None` without any keys.
    pub fn add(&mut self, at: f32) -> Option<usize> {
        let value = self.at(at.into())?;
        let place = self.0.partition_point(|key| key.at < at);
        if self.0.get(place).is_some_and(|key| key.at == at) {
            return Some(place);
        }
        let mut new = Key::new(at, value);
        let inside = place > 0 && place < self.0.len();
        if !inside {
            self.0.insert(place, new);
            return Some(place);
        }
        let (from, to) = (self.0[place - 1], self.0[place]);
        // Smooth keys look at those beside them, which are others now.
        for near in [place - 1, place] {
            if self.0[near].ease == Ease::Smooth {
                let [arrive, leave] = self.handles(near);
                self.0[near].ease = Ease::Free { arrive, leave };
            }
        }
        match from.ease.then() {
            Some(then) => new.ease = then.into(),
            None => {
                if let Some(then) = to.ease.then() {
                    self.go_on(place, then);
                }
                let length = f64::from(to.at) - f64::from(from.at);
                let gone = (f64::from(at) - f64::from(from.at)) / length;
                let (leave, arrive) = (self.handles(place - 1)[1], self.handles(place)[0]);
                let (first, second) = (f64::from(leave.reach), f64::from(arrive.reach));
                let way = [0.0, first, 1.0 - second, 1.0];
                let u = when(way, gone);
                let up =
                    |handle: Handle| f64::from(handle.slope) * f64::from(handle.reach) * length;
                let (a, b) = (f64::from(from.value), f64::from(to.value));
                let height = [a, a + up(leave), b - up(arrive), b];
                // The points of both halves (de Casteljau).
                let halves = |p: [f64; 4]| {
                    let mix = |a: f64, b: f64| a + (b - a) * u;
                    let (p01, p12, p23) = (mix(p[0], p[1]), mix(p[1], p[2]), mix(p[2], p[3]));
                    let (p012, p123) = (mix(p01, p12), mix(p12, p23));
                    [p012, p123, mix(p012, p123)]
                };
                let ([t0, t1, t], [v0, v1, v]) = (halves(way), halves(height));
                let share = |part: f64| part.clamp(0.0, 1.0) as f32;
                let slope = |time: f64, value: f64, other: f32| match time.abs() > 1e-9 {
                    true => (value / (time * length)) as f32,
                    false => other,
                };
                let level = slope(t1 - t0, v1 - v0, 0.0);
                new.ease = Ease::Free {
                    arrive: Handle {
                        slope: slope(t - t0, v - v0, level),
                        reach: share((t - t0) / t),
                    },
                    leave: Handle {
                        slope: slope(t1 - t, v1 - v, level),
                        reach: share((t1 - t) / (1.0 - t)),
                    },
                };
                if let Ease::Free { leave, .. } = &mut self.0[place - 1].ease {
                    leave.reach = share(u * first / t);
                }
                if let Some(arrive) = self.0[place].ease.arrive_mut() {
                    arrive.reach = share((1.0 - u) * second / (1.0 - t));
                }
            }
        }
        self.0.insert(place, new);
        Some(place)
    }

    /// Lets a key go on like this. How the curve arrives at it stays the same.
    pub fn go_on(&mut self, at: usize, then: Then) {
        let before = at.checked_sub(1).and_then(|at| self.0.get(at));
        let bends = before.is_some_and(|before| before.ease.then().is_none());
        self.0[at].ease = match bends {
            true => Ease::Into {
                arrive: self.handles(at)[0],
                then,
            },
            false => then.into(),
        };
    }

    /// The last key's time.
    pub fn end(&self) -> f32 {
        self.0.last().map_or(0.0, |key| key.at)
    }
}

fn bezier(p: [f64; 4], u: f64) -> f64 {
    let v = 1.0 - u;
    v * v * v * p[0] + 3.0 * v * v * u * p[1] + 3.0 * v * u * u * p[2] + u * u * u * p[3]
}

/// The place on a curve over time where `gone` of its time is over. `way` rises, because handles
/// reach no further than to the other key.
fn when(way: [f64; 4], gone: f64) -> f64 {
    if (way[1] - THIRD).abs() < 1e-6 && (way[2] - 2.0 * THIRD).abs() < 1e-6 {
        return gone;
    }
    let (mut low, mut high) = (0.0, 1.0);
    let mut u = gone;
    for _ in 0..40 {
        let off = bezier(way, u) - gone;
        if off.abs() < 1e-9 {
            break;
        }
        match off > 0.0 {
            true => high = u,
            false => low = u,
        }
        let v = 1.0 - u;
        let slope = 3.0
            * (v * v * (way[1] - way[0])
                + 2.0 * v * u * (way[2] - way[1])
                + u * u * (way[3] - way[2]));
        let next = u - off / slope;
        u = match next > low && next < high {
            true => next,
            false => (low + high) * 0.5,
        };
    }
    u
}
