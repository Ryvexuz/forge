//! `decals`: marks on things, such as bullet holes, and the tracks that wheels leave behind.

use foundation::vec::Vec3;
use mlua::{AnyUserData, Error, Table, Vector};

use crate::api::{Library, Options, entity_id, vec3};
use crate::host::EntityId;
use crate::shared::Shared;

/// A mark from a decal file.
#[derive(Clone, Debug, PartialEq)]
pub struct DecalRequest {
    /// Asset name of the decal.
    pub decal: String,
    /// What it sticks to and goes along with, and goes with when that is gone.
    pub entity: Option<EntityId>,
    /// In the level, also with an `entity`.
    pub at: Vec3,
    /// Out of the surface.
    pub normal: Vec3,
    /// Radians, against the clock for someone who looks at it.
    pub turn: f32,
    /// Times the size in the file.
    pub size: f32,
    /// Linear red, green and blue, and opacity, times what is in the file.
    pub tint: [f32; 4],
    /// Another time than in the file until it fades. 0 is for ever.
    pub seconds: Option<f32>,
    /// As in [`crate::SoundRequest`].
    pub everyone: bool,
}

/// A band along the way of a wheel or a foot, for this computer only.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackRequest {
    /// Asset name of the decal.
    pub decal: String,
    /// Metres, or as in the file.
    pub width: Option<f32>,
    /// As in [`DecalRequest`].
    pub tint: [f32; 4],
}

/// Marks and tracks. See [`crate::GameHost::decals`].
pub trait DecalHost {
    /// Returns a handle for [`Self::remove_decal`].
    fn place_decal(&mut self, request: DecalRequest) -> Result<u64, String>;

    /// Lets a mark or a track fade at once.
    fn remove_decal(&mut self, handle: u64);

    /// Returns a handle for [`Self::extend_track`]. Nothing is seen before that has a second place.
    fn start_track(&mut self, request: TrackRequest) -> Result<u64, String>;

    /// Goes on to a place. `strength` is from 0 to 1.
    fn extend_track(&mut self, handle: u64, at: Vec3, normal: Vec3, strength: f32);

    /// Nothing more follows. It stays as long as its file says.
    fn finish_track(&mut self, handle: u64);
}

fn decals<R>(
    s: &Shared,
    run: impl FnOnce(&mut dyn DecalHost) -> Result<R, String>,
) -> mlua::Result<R> {
    s.host(|host| match host.decals() {
        Some(decals) => run(decals),
        None => Err("this game has no decals".to_owned()),
    })?
    .map_err(Error::runtime)
}

fn tint(options: &Options) -> mlua::Result<[f32; 4]> {
    let color = match options.get::<Vector>("tint")? {
        Some(tint) => vec3("tint", tint)?.max(Vec3::ZERO),
        None => Vec3::ONE,
    };
    let opacity = options.number("opacity", 1.0)?.clamp(0.0, 1.0);
    Ok([color.x, color.y, color.z, opacity])
}

/// Above zero, or an error that says so.
fn above_zero(options: &Options, key: &str) -> mlua::Result<Option<f32>> {
    if options.get::<f64>(key)?.is_none() {
        return Ok(None);
    }
    match options.number(key, 1.0)? {
        value if value > 0.0 => Ok(Some(value)),
        _ => Err(Error::runtime(format!("`{key}` has to be more than 0"))),
    }
}

pub(crate) fn library(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add("place", |lua, s, (decal, options): (String, Table)| {
        s.need_running("decals.place")?;
        s.charge(lua, 10)?;
        let known = [
            "at", "normal", "on", "turn", "size", "tint", "opacity", "seconds",
        ];
        let options = Options::new(Some(options), &known)?;
        let at = (options.get("at")?).ok_or_else(|| Error::runtime("say where with `at`"))?;
        let normal = match options.get("normal")? {
            Some(normal) => vec3("normal", normal)?
                .try_normalize_scaled()
                .ok_or_else(|| Error::runtime("the normal must not be zero"))?,
            None => Vec3::Y,
        };
        let on = options.get::<AnyUserData>("on")?;
        let seconds = options.get::<f64>("seconds")?;
        let request = DecalRequest {
            decal,
            entity: on.as_ref().map(entity_id).transpose()?,
            at: vec3("at", at)?,
            normal,
            turn: options.number("turn", 0.0)?.to_radians(),
            size: above_zero(&options, "size")?.unwrap_or(1.0),
            tint: tint(&options)?,
            seconds: match seconds {
                Some(_) => Some(options.number("seconds", 0.0)?.max(0.0)),
                None => None,
            },
            everyone: s.is_for_everyone(),
        };
        if s.is_replay() {
            return Ok(0.0);
        }
        decals(s, |decals| decals.place_decal(request)).map(|handle| handle as f64)
    })?;
    lib.add("remove", |_, s, handle: f64| {
        s.need_running("decals.remove")?;
        if s.is_replay() {
            return Ok(());
        }
        decals(s, |decals| {
            decals.remove_decal(handle as u64);
            Ok(())
        })
    })?;
    lib.add(
        "track",
        |lua, s, (decal, options): (String, Option<Table>)| {
            s.need_running("decals.track")?;
            s.charge(lua, 10)?;
            let options = Options::new(options, &["width", "tint", "opacity"])?;
            let request = TrackRequest {
                decal,
                width: above_zero(&options, "width")?,
                tint: tint(&options)?,
            };
            if s.is_replay() {
                return Ok(0.0);
            }
            decals(s, |decals| decals.start_track(request)).map(|handle| handle as f64)
        },
    )?;
    lib.add(
        "extend",
        |_, s, (track, at, normal, strength): (f64, Vector, Option<Vector>, Option<f64>)| {
            s.need_running("decals.extend")?;
            let at = vec3("the place", at)?;
            let normal = match normal {
                Some(normal) => vec3("the normal", normal)?,
                None => Vec3::Y,
            };
            let strength = strength.unwrap_or(1.0).clamp(0.0, 1.0) as f32;
            if s.is_replay() || strength.is_nan() {
                return Ok(());
            }
            decals(s, |decals| {
                let normal = normal.try_normalize_scaled().unwrap_or(Vec3::Y);
                decals.extend_track(track as u64, at, normal, strength);
                Ok(())
            })
        },
    )?;
    lib.add("finish", |_, s, track: f64| {
        s.need_running("decals.finish")?;
        if s.is_replay() {
            return Ok(());
        }
        decals(s, |decals| {
            decals.finish_track(track as u64);
            Ok(())
        })
    })
}
