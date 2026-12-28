//! The moon of a sky with air. It finds its place by itself, from where the sun stands and the day of
//! the month.

use foundation::quat::Quat;
use foundation::vec::Vec3;

use super::text::{Line, Read, number, numbers};
use super::validate::{Checked, at_least_zero, between, finite, range};

/// How high the pole of the sky stands, as in the middle of Europe.
const POLE: f32 = std::f32::consts::FRAC_PI_4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moon {
    /// Days since it was new, up to [`Moon::MONTH`]. It is half after 7.4 of them, and then stands high
    /// when the sun sets, and full after 14.8, when it stands across from the sun and shines all night.
    pub day: f32,
    /// How strong its light is, 1 as it looks to eyes that are used to the dark. There is none at 0.
    pub light: f32,
    /// The way to it. Need not have length one. Without it the day says where it stands.
    pub from: Option<[f32; 3]>,
    pub color: [f32; 3],
    /// How wide it is in the sky, in degrees.
    pub size: f32,
    /// It is full wherever it stands.
    pub full: bool,
}

impl Default for Moon {
    /// A full one, so that nights are bright and days have none.
    fn default() -> Self {
        Self {
            day: Self::FULL,
            light: 1.0,
            from: None,
            color: [0.727, 0.818, 1.0],
            size: 0.53,
            full: false,
        }
    }
}

impl Moon {
    /// Days from one new moon to the next.
    pub const MONTH: f32 = 29.530_588;
    pub const FULL: f32 = Self::MONTH / 2.0;
    pub const MOST_LIGHT: f32 = 100.0;
    /// The least and the most degrees that it is wide.
    pub const SIZES: [f32; 2] = [0.1, 20.0];

    /// The way to the moon on this day of the month, with the sun in this direction. It goes around the
    /// sky once in a month, eastward from the sun. North is −Z, so the sun sets towards −X. Where it sets
    /// somewhere else only a new and a full moon stand right.
    #[must_use]
    pub fn toward(day: f32, sun: Vec3) -> Vec3 {
        let sun = sun.normalize();
        let pole = Vec3::new(0.0, POLE.sin(), -POLE.cos());
        let axis = pole - sun * pole.dot(sun);
        // The sun never stands at the pole here, but someone may put it there.
        let axis = if axis.length() > 1e-3 {
            axis.normalize()
        } else {
            Vec3::X
        };
        let turn = day / Self::MONTH * std::f32::consts::TAU;
        Quat::from_axis_angle(axis, turn).rotate_vec(sun)
    }

    /// In the line of the air, with only what is not usual.
    pub(super) fn words(&self) -> String {
        let usual = Self::default();
        let mut line = String::new();
        if self.day != usual.day {
            line += &format!(" moon {}", number(self.day));
        }
        if self.light != usual.light {
            line += &format!(" moonlight {}", number(self.light));
        }
        if let Some(from) = &self.from {
            line += &format!(" moon-from {}", numbers(from));
        }
        if self.color != usual.color {
            line += &format!(" moon-color {}", numbers(&self.color));
        }
        if self.size != usual.size {
            line += &format!(" moon-size {}", number(self.size));
        }
        if self.full {
            line += " moon-full";
        }
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let mut moon = Self::default();
        if line.take("moon") {
            moon.day = line.parse("a day of the month")?;
        }
        if line.take("moonlight") {
            moon.light = line.parse("a strength")?;
        }
        if line.take("moon-from") {
            moon.from = Some(line.floats("a direction")?);
        }
        if line.take("moon-color") {
            moon.color = line.floats("a colour")?;
        }
        if line.take("moon-size") {
            moon.size = line.parse("a number of degrees")?;
        }
        moon.full = line.take("moon-full");
        Ok(moon)
    }

    pub(super) fn check(&self) -> Checked {
        between("the day of the moon", self.day, 0.0, Self::MONTH)?;
        between("moonlight", self.light, 0.0, Self::MOST_LIGHT)?;
        between("moon size", self.size, Self::SIZES[0], Self::SIZES[1])?;
        at_least_zero("moon colour", &self.color)?;
        if let Some(from) = &self.from {
            finite("moon direction", from)?;
            if *from == [0.0; 3] {
                return Err(range("moon direction must not be zero"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_moon_goes_around_the_sky_in_a_month() {
        // The sun sets in the west in spring.
        let sunset = Vec3::new(-1.0, 0.0, 0.0);
        let near = |day: f32, sun: Vec3, to: Vec3| {
            let at = Moon::toward(day, sun);
            assert!((at - to).length() < 1e-3, "day {day}: {at:?}, not {to:?}");
        };
        near(0.0, sunset, sunset);
        near(Moon::FULL, sunset, Vec3::X);
        near(Moon::MONTH, sunset, sunset);
        // The first half moon stands in the south then, as high as the sun did at noon.
        let south = Vec3::new(0.0, 1.0, 1.0).normalize();
        near(Moon::MONTH * 0.25, sunset, south);
        // The last one stands there when the sun comes up, and is not there in the evening.
        near(Moon::MONTH * 0.75, Vec3::X, south);
        near(Moon::MONTH * 0.75, sunset, south * -1.0);
        // The thin one of the first days follows the sun down.
        let thin = Moon::toward(2.0, sunset);
        assert!(thin.x < -0.8 && thin.y > 0.2 && thin.z > 0.2, "{thin:?}");
        // Wherever the sun is, a full one stands across from it, and there is always a place.
        for sun in [
            Vec3::Y,
            Vec3::new(0.0, 1.0, -1.0),
            Vec3::new(0.0, -3.0, 3.0),
            Vec3::new(0.3, -0.2, -5.0),
        ] {
            near(Moon::FULL, sun, sun.normalize() * -1.0);
            let half = Moon::toward(7.0, sun);
            assert!((half.length() - 1.0).abs() < 1e-3);
        }
    }
}
