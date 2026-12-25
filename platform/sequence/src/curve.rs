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

/// Keys with rising times. Before the first and after the last one the value stays.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curve(pub Vec<Key>);

impl Curve {
    pub fn constant(value: f32) -> Self {
        Self(vec![Key::new(0.0, value)])
    }

    /// Whether it jumps to another value after `from` and up to `to`.
    pub fn jumps(&self, from: f64, to: f64) -> bool {
        let pairs = self.0.windows(2);
        pairs.into_iter().any(|pair| {
            let at = f64::from(pair[1].at);
            matches!(pair[0].ease, Ease::Hold)
                && pair[0].value != pair[1].value
                && from < at
                && at <= to
        })
    }

    /// `None` without keys.
    pub fn at(&self, time: f64) -> Option<f32> {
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
        let (leave, arrive) = match key.ease {
            Ease::Hold => return Some(key.value),
            Ease::Linear => return Some((a + (b - a) * gone) as f32),
            Ease::Smooth | Ease::Free { .. } => (self.leaves(from), self.arrives(next)),
        };
        // Four points of a Bézier curve, over time and value.
        let (first, second) = (f64::from(leave.reach), f64::from(arrive.reach));
        let up = |handle: Handle, reach: f64| f64::from(handle.slope) * reach * length;
        let way = [0.0, first, 1.0 - second, 1.0];
        let u = when(way, gone);
        let value = bezier([a, a + up(leave, first), b - up(arrive, second), b], u);
        Some(value as f32)
    }

    fn leaves(&self, at: usize) -> Handle {
        match self.0[at].ease {
            Ease::Free { leave, .. } => leave,
            _ => Handle::new(self.slope(at)),
        }
    }

    fn arrives(&self, at: usize) -> Handle {
        match self.0[at].ease {
            Ease::Free { arrive, .. } => arrive,
            _ => Handle::new(self.slope(at)),
        }
    }

    /// The slope at a key so that the curve has no corner there, and does not swing further than its
    /// neighbours. The ends are flat, as is the top of a hill (Fritsch and Butland, 1984).
    pub fn slope(&self, at: usize) -> f32 {
        let around = at
            .checked_sub(1)
            .and_then(|before| Some([self.0.get(before)?, self.0.get(at)?, self.0.get(at + 1)?]));
        let Some([before, key, after]) = around else {
            return 0.0;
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
