//! Walking: what scripts ask of a game's navigation.

use std::rc::Rc;

use foundation::vec::Vec3;
use mlua::{AnyUserData, Error, Table, UserDataMethods, UserDataRegistry, Value, Vector};

use crate::api::{self, EntityRef, Library, Options, fail, vector};
use crate::host::EntityId;
use crate::shared::Shared;

/// How far from a point scripts look for ground unless they say otherwise, in metres.
const REACH: f32 = 4.0;
/// How far a walker stays behind what it follows unless the script says otherwise.
const FOLLOW: f32 = 2.0;
/// What a search over the surface counts as, next to a single line of a script.
const QUERY_WORK: u32 = 200;

/// Where a walker is sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WalkTarget {
    Point(Vec3),
    Entity(EntityId),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WalkOptions {
    /// Metres per second instead of the walker's own.
    pub speed: Option<f32>,
    /// This close counts as there.
    pub arrive: Option<f32>,
    /// A navigation size of the level instead of the walker's own.
    pub size: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Walking {
    #[default]
    Idle,
    /// A way is being worked out, or the ground is not built yet.
    Planning,
    Walking,
    Arrived,
    /// The walker goes as close as it can, and tries again when the ground changes.
    Unreachable,
    /// Crossing a `nav-link`.
    OnLink,
}

impl Walking {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Planning => "planning",
            Self::Walking => "walking",
            Self::Arrived => "arrived",
            Self::Unreachable => "unreachable",
            Self::OnLink => "on_link",
        }
    }
}

/// What a script of a walker hears about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WalkEvent {
    Arrived,
    Unreachable,
    /// The walker is at the start of a link. The script's `on_link` takes it across.
    Link {
        from: Vec3,
        to: Vec3,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavPath {
    pub points: Vec<Vec3>,
    /// False if the path ends short of where it was to go.
    pub complete: bool,
}

/// The navigation of a game. See [`crate::GameHost::navigation`].
///
/// `size` names a navigation size of the level; `None` is its first. A level without navigation
/// answers that there is nothing, and only a size that the level does not have is an error.
pub trait NavHost {
    /// Returns whether the walk could begin.
    fn walk_to(
        &mut self,
        entity: EntityId,
        target: WalkTarget,
        options: WalkOptions,
    ) -> Result<bool, String>;

    /// Stays within `distance` of `other` until told otherwise.
    fn follow(
        &mut self,
        entity: EntityId,
        other: EntityId,
        distance: f32,
        options: WalkOptions,
    ) -> Result<bool, String>;

    /// Sends several walkers to places around `point`.
    fn walk_group(
        &mut self,
        entities: &[EntityId],
        point: Vec3,
        options: WalkOptions,
    ) -> Result<bool, String>;

    fn stop_walking(&mut self, entity: EntityId) -> Result<(), String>;

    fn walking(&self, entity: EntityId) -> Walking;

    /// Metres of way still to go.
    fn path_left(&self, entity: EntityId) -> f32;

    fn path(&self, from: Vec3, to: Vec3, size: Option<&str>) -> Result<NavPath, String>;

    /// Asks for a way without waiting for it: it is looked for a piece in each step. Returns the
    /// number to fetch it with.
    fn request_path(&mut self, from: Vec3, to: Vec3, size: Option<&str>) -> Result<u64, String>;

    /// The way that was asked for, once it is there; then it is forgotten. An error for a number
    /// that was never given out, was fetched before or was left lying for too long.
    fn take_path(&mut self, ticket: u64) -> Result<Option<NavPath>, String>;

    /// The closest point on the ground within `reach`.
    fn nearest(&self, point: Vec3, reach: f32, size: Option<&str>) -> Result<Option<Vec3>, String>;

    /// A point that can be walked to from `around`, at most `radius` away.
    fn random_point(
        &self,
        around: Vec3,
        radius: f32,
        seed: u64,
        size: Option<&str>,
    ) -> Result<Option<Vec3>, String>;

    /// Walks straight from `from` toward `to`. Returns whether something stopped it, and where.
    fn nav_raycast(&self, from: Vec3, to: Vec3, size: Option<&str>)
    -> Result<(bool, Vec3), String>;

    /// What happened to walkers since the last call, for their hooks.
    fn take_walk_events(&mut self) -> Vec<(EntityId, WalkEvent)>;
}

fn point(what: &str, v: Vector) -> mlua::Result<Vec3> {
    api::vec3(what, v)
}

fn options(table: Option<Table>, known: &[&str]) -> mlua::Result<WalkOptions> {
    let options = Options::new(table, known)?;
    let positive = |key: &str| -> mlua::Result<Option<f32>> {
        match options.get::<f64>(key)? {
            None => Ok(None),
            Some(v) if v > 0.0 && v <= 1000.0 => Ok(Some(v as f32)),
            Some(_) => fail(format_args!("`{key}` must be above 0 and at most 1000")),
        }
    };
    Ok(WalkOptions {
        speed: positive("speed")?,
        arrive: positive("arrive")?,
        size: options.get::<String>("size")?,
    })
}

fn distance(what: &str, value: f64) -> mlua::Result<f32> {
    if (0.0..=100_000.0).contains(&value) {
        Ok(value as f32)
    } else {
        fail(format_args!("{what} must be from 0 to 100000 metres"))
    }
}

/// Runs something on the game's navigation; `otherwise` for a game without one.
fn navigate<R>(
    s: &Shared,
    otherwise: R,
    call: impl FnOnce(&mut dyn NavHost) -> R,
) -> mlua::Result<R> {
    s.host(|host| match host.navigation() {
        Some(nav) => call(nav),
        None => otherwise,
    })
}

fn result<T>(value: Result<T, String>) -> mlua::Result<T> {
    value.map_err(Error::runtime)
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method(
        "walk_to",
        move |lua, this, (target, opts): (Value, Option<Table>)| {
            s.need_control("entity:walk_to", this.0)?;
            let target = match target {
                Value::Vector(v) => WalkTarget::Point(point("walk_to", v)?),
                Value::UserData(other) => WalkTarget::Entity(api::entity_id(&other)?),
                other => {
                    return fail(format_args!(
                        "walk_to takes a point or an entity, not a {}",
                        other.type_name()
                    ));
                }
            };
            let opts = options(opts, &["speed", "arrive", "size"])?;
            s.charge(lua, QUERY_WORK)?;
            result(navigate(&s, Ok(false), |nav| {
                nav.walk_to(this.0, target, opts)
            })?)
        },
    );
    let s = shared.clone();
    r.add_method(
        "follow",
        move |lua, this, (other, away, opts): (AnyUserData, Option<f64>, Option<Table>)| {
            s.need_control("entity:follow", this.0)?;
            let other = api::entity_id(&other)?;
            let away = away.map_or(Ok(FOLLOW), |v| distance("the distance", v))?;
            let opts = options(opts, &["speed", "size"])?;
            s.charge(lua, QUERY_WORK)?;
            result(navigate(&s, Ok(false), |nav| {
                nav.follow(this.0, other, away, opts)
            })?)
        },
    );
    let s = shared.clone();
    r.add_method("stop_walking", move |_, this, ()| {
        s.need_control("entity:stop_walking", this.0)?;
        result(navigate(&s, Ok(()), |nav| nav.stop_walking(this.0))?)
    });
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    use mlua::UserDataFields;
    let s = shared.clone();
    r.add_field_method_get("walking", move |_, this| {
        navigate(&s, Walking::Idle, |nav| nav.walking(this.0)).map(Walking::as_str)
    });
    let s = shared.clone();
    r.add_field_method_get("path_left", move |_, this| {
        navigate(&s, 0.0, |nav| nav.path_left(this.0))
    });
}

/// The `nav` library.
pub(crate) fn library(lib: &Library<'_>) -> mlua::Result<()> {
    lib.add(
        "path",
        |lua, s, (from, to, opts): (Vector, Vector, Option<Table>)| {
            s.need_running("nav.path")?;
            let (from, to) = (point("from", from)?, point("to", to)?);
            let size = options(opts, &["size"])?.size;
            s.charge(lua, QUERY_WORK)?;
            let path = result(navigate(s, Ok(NavPath::default()), |nav| {
                nav.path(from, to, size.as_deref())
            })?)?;
            let points = lua.create_sequence_from(path.points.into_iter().map(vector))?;
            Ok((points, path.complete))
        },
    )?;
    // The two halves of `nav.path_async`, which the prelude keeps to itself.
    lib.add(
        "request_path",
        |lua, s, (from, to, opts): (Vector, Vector, Option<Table>)| {
            s.need_running("nav.path_async")?;
            let (from, to) = (point("from", from)?, point("to", to)?);
            let size = options(opts, &["size"])?.size;
            s.charge(lua, QUERY_WORK)?;
            let ticket = result(navigate(s, Ok(0), |nav| {
                nav.request_path(from, to, size.as_deref())
            })?)?;
            Ok(ticket as f64)
        },
    )?;
    lib.add("path_result", |lua, s, ticket: f64| {
        let path = result(navigate(s, Ok(Some(NavPath::default())), |nav| {
            nav.take_path(ticket as u64)
        })?)?;
        let Some(path) = path else {
            return Ok((None, false));
        };
        let points = lua.create_sequence_from(path.points.into_iter().map(vector))?;
        Ok((Some(points), path.complete))
    })?;
    lib.add(
        "nearest",
        |lua, s, (at, reach, opts): (Vector, Option<f64>, Option<Table>)| {
            s.need_running("nav.nearest")?;
            let at = point("the point", at)?;
            let reach = reach.map_or(Ok(REACH), |v| distance("the reach", v))?;
            let size = options(opts, &["size"])?.size;
            s.charge(lua, QUERY_WORK)?;
            let found = result(navigate(s, Ok(None), |nav| {
                nav.nearest(at, reach, size.as_deref())
            })?)?;
            Ok(found.map(vector))
        },
    )?;
    lib.add(
        "random_point",
        |lua, s, (around, radius, opts): (Vector, f64, Option<Table>)| {
            s.need_running("nav.random_point")?;
            let around = point("around", around)?;
            let radius = distance("the radius", radius)?;
            let size = options(opts, &["size"])?.size;
            s.charge(lua, QUERY_WORK)?;
            // Drawn from the entity's own stream, so that a replay gets the same place.
            let seed = s.rng.borrow_mut().next_u64();
            let found = result(navigate(s, Ok(None), |nav| {
                nav.random_point(around, radius, seed, size.as_deref())
            })?)?;
            Ok(found.map(vector))
        },
    )?;
    lib.add(
        "raycast",
        |lua, s, (from, to, opts): (Vector, Vector, Option<Table>)| {
            s.need_running("nav.raycast")?;
            let (from, to) = (point("from", from)?, point("to", to)?);
            let size = options(opts, &["size"])?.size;
            s.charge(lua, QUERY_WORK)?;
            let (hit, at) = result(navigate(s, Ok((true, from)), |nav| {
                nav.nav_raycast(from, to, size.as_deref())
            })?)?;
            Ok((hit, vector(at)))
        },
    )?;
    lib.add(
        "group",
        |lua, s, (entities, to, opts): (Vec<AnyUserData>, Vector, Option<Table>)| {
            let ids = entities
                .iter()
                .map(api::entity_id)
                .collect::<mlua::Result<Vec<_>>>()?;
            for &id in &ids {
                s.need_control("nav.group", id)?;
            }
            let to = point("the point", to)?;
            let opts = options(opts, &["speed", "arrive", "size"])?;
            s.charge(lua, QUERY_WORK.saturating_mul(ids.len() as u32))?;
            result(navigate(s, Ok(false), |nav| {
                nav.walk_group(&ids, to, opts)
            })?)
        },
    )
}
