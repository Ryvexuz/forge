//! What a player has in front of them: the mouse, the devices, the picture.

use foundation::vec::Vec3;
use live_link::level_document::{Finish, Moon};
use mlua::{Error, Table, Vector};

use crate::api::{Library, Options, fail, finite, vec3, vector};
use crate::shared::{Phase, Shared};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    /// And the mouse, which goes with it.
    #[default]
    Keyboard,
    Gamepad,
}

impl Device {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keyboard => "keyboard",
            Self::Gamepad => "gamepad",
        }
    }
}

/// A key, button or stick behind an action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlName {
    /// For the player to read, such as `Left mouse button`, or `Cross` on a gamepad for PlayStations.
    pub label: String,
    /// As in `input.toml`, such as `mouse:left`, to choose a picture by.
    pub control: String,
}

/// The sun, the sky and the air, so that a day can go by. The colours of a sky with air, and the light
/// of the sun, follow from where it stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Daylight {
    /// The way to the sun. Need not have length one.
    pub from: Vec3,
    pub color: Vec3,
    pub strength: f32,
    /// Strength of the light that the sky itself gives.
    pub sky: f32,
    /// How much of the sky is behind clouds, and how bright its stars are.
    pub clouds: f32,
    pub stars: f32,
    /// Share of light lost per metre at the floor of the mist.
    pub mist: f32,
    /// How strong the moon shines, and its day of the month, both as in [`Moon`].
    pub moonlight: f32,
    pub moon: f32,
    /// The way to the moon, if it is not the one that follows from its day. Need not have length one.
    pub moon_from: Option<Vec3>,
    /// How much of the sky has thin clouds of ice.
    pub ice: f32,
}

impl Default for Daylight {
    fn default() -> Self {
        Self {
            from: Vec3::Y,
            color: Vec3::ONE,
            strength: 0.0,
            sky: 0.0,
            clouds: 0.0,
            stars: 0.0,
            mist: 0.0,
            moonlight: Moon::default().light,
            moon: Moon::default().day,
            moon_from: None,
            ice: 0.0,
        }
    }
}

impl Daylight {
    /// By their names for scripts, with the most that each can be.
    pub fn numbers(&mut self) -> [(&'static str, &mut f32, f32); 8] {
        [
            ("strength", &mut self.strength, 100.0),
            ("sky", &mut self.sky, 100.0),
            ("clouds", &mut self.clouds, 1.0),
            ("stars", &mut self.stars, 100.0),
            ("mist", &mut self.mist, 1.0),
            ("moonlight", &mut self.moonlight, Moon::MOST_LIGHT),
            ("moon", &mut self.moon, Moon::MONTH),
            ("ice", &mut self.ice, 1.0),
        ]
    }

    /// The way to the moon, of length one.
    #[must_use]
    pub fn to_moon(&self) -> Vec3 {
        match self.moon_from {
            Some(from) => from.normalize(),
            None => Moon::toward(self.moon, self.from),
        }
    }

    /// This part of the way to another one. The sun goes along the shortest arc, and so does a moon that
    /// has a place of its own. Its days go by forwards or backwards, whichever is shorter.
    #[must_use]
    pub fn mixed(mut self, mut to: Self, part: f32) -> Self {
        if self.moon_from.is_some() || to.moon_from.is_some() {
            self.moon_from = Some(along(self.to_moon(), to.to_moon(), part));
        }
        self.from = along(self.from, to.from, part);
        if (to.moon - self.moon).abs() > Moon::FULL {
            to.moon += Moon::MONTH.copysign(self.moon - to.moon);
        }
        self.color = self.color + (to.color - self.color) * part;
        for ((_, a, _), (_, b, _)) in self.numbers().into_iter().zip(to.numbers()) {
            *a += (*b - *a) * part;
        }
        self.moon = self.moon.rem_euclid(Moon::MONTH);
        self
    }
}

/// This part of the shortest arc between two directions in the sky.
fn along(a: Vec3, b: Vec3, part: f32) -> Vec3 {
    let (a, b) = (a.normalize(), b.normalize());
    let angle = a.dot(b).clamp(-1.0, 1.0).acos();
    if angle < 1e-3 {
        return b;
    }
    // To the opposite side it goes past the top.
    let side = b - a * a.dot(b);
    let side = if side.length() > 1e-3 {
        side
    } else {
        Vec3::Y - a * a.dot(Vec3::Y)
    };
    let side = if side.length() > 1e-3 { side } else { Vec3::X };
    a * (angle * part).cos() + side.normalize() * (angle * part).sin()
}

/// The screen and the devices of the player here. See [`crate::GameHost::sight`].
///
/// Places on the screen are shares of its width and height from the top left corner.
pub trait SightHost {
    /// Where the pointer is, unless the game holds the mouse or it is outside of the window.
    fn mouse(&self) -> Option<[f32; 2]>;
    /// Where a line begins that goes from the camera through a place on the screen, and its way.
    fn screen_ray(&self, at: [f32; 2]) -> (Vec3, Vec3);
    /// Where a point of the world is on the screen, unless it is behind the camera.
    fn on_screen(&self, point: Vec3) -> Option<[f32; 2]>;
    /// What the player used last.
    fn device(&self) -> Device;
    /// What drives an action on a device, the most important first.
    fn controls(&self, action: &str, device: Device) -> Result<Vec<ControlName>, String>;
    /// Who made the gamepad that is in use: `xbox`, `playstation`, `nintendo` or `other`.
    fn gamepad(&self) -> Option<&'static str>;
    /// How the level has its pictures finished.
    fn usual_finish(&self) -> Finish;
    /// Changes the picture within some seconds.
    fn finish(&mut self, finish: Finish, seconds: f32);
    /// The sun and the sky as the level has them.
    fn usual_daylight(&self) -> Daylight;
    /// Changes them within some seconds.
    fn daylight(&mut self, light: Daylight, seconds: f32);
}

/// For what concerns only one computer and whoever plays there, in steps and frames alike. The
/// server knows neither screens nor devices of its players, and `control` runs there too.
pub(crate) fn need_screen(s: &Shared, what: &str) -> mlua::Result<()> {
    s.need_running(what)?;
    if s.phase.get() == Phase::Control {
        return fail(format_args!(
            "`{what}` is about this computer only, and `control` runs on the server as well; use `frame_update`"
        ));
    }
    if !s.side.get().shows {
        return fail(format_args!(
            "`{what}` is for players, and nobody plays at this computer"
        ));
    }
    Ok(())
}

fn sight<R>(
    s: &Shared,
    what: &str,
    run: impl FnOnce(&mut dyn SightHost) -> R,
) -> mlua::Result<Option<R>> {
    need_screen(s, what)?;
    s.host(|host| host.sight().map(run))
}

/// Adds to the `input` library.
pub(crate) fn input(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("mouse", |_, s, ()| {
        let at = sight(s, "input.mouse", |sight| sight.mouse())?.flatten();
        Ok((at.map(|at| at[0]), at.map(|at| at[1])))
    })?;
    lib.add("device", |_, s, ()| {
        let device = sight(s, "input.device", |sight| sight.device())?;
        Ok(device.unwrap_or_default().as_str())
    })?;
    lib.add("gamepad", |_, s, ()| {
        let made_by = sight(s, "input.gamepad", |sight| sight.gamepad())?;
        Ok(made_by.flatten())
    })?;
    lib.add(
        "controls",
        |lua, s, (action, device): (String, Option<String>)| {
            let device = match device.as_deref() {
                None => None,
                Some("keyboard") => Some(Device::Keyboard),
                Some("gamepad") => Some(Device::Gamepad),
                Some(other) => {
                    return fail(format_args!(
                        "a device is \"keyboard\" or \"gamepad\", not \"{other}\""
                    ));
                }
            };
            let found = sight(s, "input.controls", |sight| {
                let device = device.unwrap_or_else(|| sight.device());
                sight.controls(&action, device)
            })?;
            let found = found.unwrap_or(Ok(Vec::new())).map_err(Error::runtime)?;
            let list = lua.create_table_with_capacity(found.len(), 0)?;
            for control in found {
                let table = lua.create_table_with_capacity(0, 2)?;
                table.raw_set("label", control.label)?;
                table.raw_set("control", control.control)?;
                list.raw_push(table)?;
            }
            Ok(list)
        },
    )
}

/// Adds to the `world` library.
pub(crate) fn world(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("screen_ray", |_, s, (x, y): (f64, f64)| {
        let at = [finite("x", x)?, finite("y", y)?];
        let ray = sight(s, "world.screen_ray", |sight| sight.screen_ray(at))?;
        let (from, way) = ray.unwrap_or((Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0)));
        Ok((vector(from), vector(way)))
    })?;
    lib.add("on_screen", |_, s, point: Vector| {
        let point = vec3("the point", point)?;
        let at = sight(s, "world.on_screen", |sight| sight.on_screen(point))?.flatten();
        Ok((at.map(|at| at[0]), at.map(|at| at[1])))
    })?;
    lib.add(
        "daylight",
        |_, s, (light, seconds): (Option<Table>, Option<f64>)| {
            let what = "world.daylight";
            let seconds = finite("the time", seconds.unwrap_or(0.0))?.max(0.0);
            let mut to = sight(s, what, |sight| sight.usual_daylight())?.unwrap_or_default();
            if let Some(table) = light {
                let numbers = to.numbers().map(|(name, ..)| name);
                let known: Vec<_> = (numbers.into_iter())
                    .chain(["from", "color", "moon_from"])
                    .collect();
                let options = Options::new(Some(table), &known)?;
                for (key, slot, most) in to.numbers() {
                    match options.get::<f64>(key)? {
                        None => {}
                        Some(value) if (0.0..=most.into()).contains(&value) => *slot = value as f32,
                        Some(_) => {
                            return fail(format_args!("option `{key}` must be from 0 to {most}"));
                        }
                    }
                }
                let way = |key: &str, what: &str| -> mlua::Result<Option<Vec3>> {
                    let Some(from) = options.get::<Vector>(key)? else {
                        return Ok(None);
                    };
                    let from = vec3(key, from)?;
                    if from.length() < 1e-6 {
                        return fail(format_args!(
                            "option `{key}` is the way to the {what}, which needs a length"
                        ));
                    }
                    Ok(Some(from))
                };
                if let Some(from) = way("from", "sun")? {
                    to.from = from;
                }
                if let Some(from) = way("moon_from", "moon")? {
                    to.moon_from = Some(from);
                } else if options.get::<f64>("moon")?.is_some() {
                    // The day says where it stands, also in a level that has a place for it.
                    to.moon_from = None;
                }
                if let Some(color) = options.get::<Vector>("color")? {
                    to.color = vec3("color", color)?.max(Vec3::ZERO);
                }
            }
            sight(s, what, |sight| sight.daylight(to, seconds))?;
            Ok(())
        },
    )?;
    lib.add(
        "picture",
        |_, s, (finish, seconds): (Option<Table>, Option<f64>)| {
            let seconds = finite("the time", seconds.unwrap_or(0.0))?.max(0.0);
            let mut to =
                sight(s, "world.picture", |sight| sight.usual_finish())?.unwrap_or_default();
            if let Some(table) = finish {
                let numbers = to.numbers().map(|(name, ..)| name);
                let known: Vec<_> = numbers
                    .into_iter()
                    .chain(to.colors().map(|c| c.0))
                    .collect();
                let options = Options::new(Some(table), &known)?;
                for (key, slot, [least, most]) in to.numbers() {
                    match options.get::<f64>(key)? {
                        None => {}
                        Some(value) if (least.into()..=most.into()).contains(&value) => {
                            *slot = value as f32
                        }
                        Some(_) => {
                            return fail(format_args!(
                                "option `{key}` must be from {least} to {most}"
                            ));
                        }
                    }
                }
                for (key, slot) in to.colors() {
                    if let Some(value) = options.get::<Vector>(key)? {
                        let color = vec3(key, value)?;
                        *slot = color
                            .max(Vec3::ZERO)
                            .min(Vec3::splat(Finish::MOST_COLOR))
                            .to_array();
                    }
                }
            }
            sight(s, "world.picture", |sight| sight.finish(to, seconds))?;
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moon_changes_the_short_way() {
        let light = |moon, moon_from| Daylight {
            from: Vec3::new(-1.0, 0.0, 0.0),
            moon,
            moon_from,
            ..Daylight::default()
        };
        let near = |a: Vec3, b: Vec3| (a - b).length() < 1e-3;
        // Over the new moon, not back over the full one.
        for (from, to) in [(28.0, 3.0), (3.0, 28.0)] {
            let half = light(from, None).mixed(light(to, None), 0.5);
            assert!((half.moon - 0.735).abs() < 0.01, "{}", half.moon);
            assert_eq!(half.moon_from, None);
        }
        let half = light(5.0, None).mixed(light(15.0, None), 0.5);
        assert_eq!(half.moon, 10.0);
        // From where the full one stands to a place of its own.
        let above = light(Moon::FULL, Some(Vec3::Y * 3.0));
        let full = light(Moon::FULL, None);
        let middle = Vec3::new(1.0, 1.0, 0.0).normalize();
        assert!(near(full.mixed(above, 0.5).to_moon(), middle));
        assert!(near(above.mixed(full, 0.5).to_moon(), middle));
        assert!(near(above.mixed(full, 1.0).to_moon(), Vec3::X));
    }
}
