//! Values that change over a life: straight lines between a few points.

/// Steps in a prepared table.
pub const STEPS: usize = 64;

/// Points of `(when, value)` with `when` from 0 to 1, rising. Before the first and after the
/// last point the value stays.
#[derive(Clone, Debug, PartialEq)]
pub struct Curve(pub Vec<(f32, f32)>);

impl Curve {
    pub fn constant(value: f32) -> Self {
        Self(vec![(0.0, value)])
    }

    pub fn at(&self, when: f32) -> f32 {
        between(&self.0, when, |a, b, t| a + (b - a) * t)
    }

    pub(crate) fn most(&self) -> f32 {
        self.0.iter().map(|p| p.1).fold(0.0, f32::max)
    }
}

/// Points of `(when, [red, green, blue, opacity])`.
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient(pub Vec<(f32, [f32; 4])>);

impl Gradient {
    pub fn constant(color: [f32; 4]) -> Self {
        Self(vec![(0.0, color)])
    }

    pub fn at(&self, when: f32) -> [f32; 4] {
        between(&self.0, when, mix)
    }
}

pub fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn between<T: Copy>(points: &[(f32, T)], when: f32, mix: impl Fn(T, T, f32) -> T) -> T {
    let next = points.partition_point(|p| p.0 <= when);
    if next == 0 {
        return points[0].1;
    }
    let (from, a) = points[next - 1];
    match points.get(next) {
        Some(&(to, b)) => mix(a, b, (when - from) / (to - from)),
        None => a,
    }
}

/// A curve as a table, which is quicker to read than its points.
#[derive(Clone, Debug)]
pub struct Table<T>([T; STEPS + 1]);

impl Table<f32> {
    pub fn new(curve: &Curve) -> Self {
        Self(std::array::from_fn(|i| curve.at(i as f32 / STEPS as f32)))
    }

    /// `when` has to be from 0 to 1.
    #[inline]
    pub fn at(&self, when: f32) -> f32 {
        let (i, t) = place(when);
        self.0[i] + (self.0[i + 1] - self.0[i]) * t
    }
}

impl Table<[f32; 4]> {
    pub fn new(gradient: &Gradient) -> Self {
        Self(std::array::from_fn(|i| {
            gradient.at(i as f32 / STEPS as f32)
        }))
    }

    /// `when` has to be from 0 to 1.
    #[inline]
    pub fn at(&self, when: f32) -> [f32; 4] {
        let (i, t) = place(when);
        mix(self.0[i], self.0[i + 1], t)
    }
}

#[inline]
fn place(when: f32) -> (usize, f32) {
    let at = when * STEPS as f32;
    let i = (at as usize).min(STEPS - 1);
    (i, at - i as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_says_the_same_as_its_curve() {
        let curve = Curve(vec![(0.25, 0.0), (0.5, 2.0), (1.0, 1.0)]);
        let table = Table::<f32>::new(&curve);
        for (when, value) in [
            (0.0, 0.0),
            (0.25, 0.0),
            (0.375, 1.0),
            (0.5, 2.0),
            (0.75, 1.5),
            (1.0, 1.0),
        ] {
            assert!((curve.at(when) - value).abs() < 1e-6, "{when}");
            assert!((table.at(when) - value).abs() < 1e-5, "{when}");
        }
        assert_eq!(Curve::constant(3.0).at(0.7), 3.0);
    }
}
