//! Pausing, the speed of time, and ending the program.

use crate::api::{Library, fail, finite};
use crate::shared::Shared;
use crate::sight::need_screen;

/// Slower than this is a pause, and faster takes too many steps for each picture.
const SPEEDS: std::ops::RangeInclusive<f32> = 0.05..=4.0;

/// The time of a game. See [`crate::GameHost::clock`].
///
/// It belongs to a player who is alone. With others in the game, time always goes on as usual.
pub trait ClockHost {
    /// Stops time or lets it go on. Returns whether it stands still now.
    fn pause(&mut self, on: bool) -> bool;
    fn is_paused(&self) -> bool;
    /// How much faster than usual time goes from now on. Returns whether that works now.
    fn set_speed(&mut self, speed: f32) -> bool;
    /// How fast time really goes.
    fn speed(&self) -> f32;
    /// Ends the program after this frame.
    fn quit(&mut self);
}

fn clock<R>(
    s: &Shared,
    otherwise: R,
    run: impl FnOnce(&mut dyn ClockHost) -> R,
) -> mlua::Result<R> {
    s.host(|host| match host.clock() {
        Some(clock) => run(clock),
        None => otherwise,
    })
}

/// Adds to the `game` library.
pub(crate) fn library(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("pause", |_, s, on: Option<bool>| {
        need_screen(s, "game.pause")?;
        clock(s, false, |clock| clock.pause(on.unwrap_or(true)))
    })?;
    lib.add("is_paused", |_, s, ()| {
        clock(s, false, |clock| clock.is_paused())
    })?;
    lib.add("set_speed", |_, s, speed: f64| {
        need_screen(s, "game.set_speed")?;
        let speed = finite("the speed", speed)?;
        if !SPEEDS.contains(&speed) {
            return fail(format_args!(
                "the speed must be from {} to {}; use game.pause to stop time",
                SPEEDS.start(),
                SPEEDS.end()
            ));
        }
        clock(s, false, |clock| clock.set_speed(speed))
    })?;
    lib.add("speed", |_, s, ()| clock(s, 1.0, |clock| clock.speed()))?;
    lib.add("quit", |_, s, ()| {
        need_screen(s, "game.quit")?;
        clock(s, (), |clock| clock.quit())
    })
}
