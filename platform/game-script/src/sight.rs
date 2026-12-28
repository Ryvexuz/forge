//! What a player has in front of them: the mouse, the devices, the picture.

use foundation::vec::Vec3;
use live_link::level_document::Finish;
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
