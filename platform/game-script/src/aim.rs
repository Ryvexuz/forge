//! Joints that follow something, whatever a figure plays: heads that look at somebody and hands
//! that hold on to things. What scripts ask of them.

use std::rc::Rc;

use foundation::quat::Quat;
use foundation::vec::Vec3;
use mlua::{
    Error, FromLua, Lua, Result, Table, UserDataMethods, UserDataRef, UserDataRegistry, Value,
    Vector,
};

use crate::api::{EntityRef, Options, fail, finite, from_degrees, vec3};
use crate::host::EntityId;
use crate::shared::Shared;

/// What finding joints counts as, next to a single line of a script.
const GOAL_WORK: u32 = 60;
/// Seconds to get there unless the script says otherwise.
const SECONDS: f32 = 0.25;
/// How far a head turns unless the script says otherwise, in degrees.
const LIMIT: f64 = 75.0;
/// The way that things face.
const FRONT: Vec3 = Vec3::new(0.0, 0.0, -1.0);
/// So many joints share a turn at most.
const MOST: usize = 16;

/// What a joint follows.
#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    Place(Vec3),
    Thing {
        entity: EntityId,
        /// Of its figure.
        joint: Option<String>,
        /// Next to the entity or its joint, in metres.
        at: Vec3,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum How {
    /// The last joint points at it, and those before it help.
    Aim {
        joints: Vec<String>,
        /// How far they turn from what the figure plays, in radians.
        limit: f32,
    },
    /// The joint goes there and takes the two above it along.
    Reach {
        joint: String,
        /// How it is turned next to the entity or its joint, or else in the world.
        turn: Option<Quat>,
    },
}

/// Something that a part of a figure follows.
#[derive(Clone, Debug, PartialEq)]
pub struct Goal {
    pub how: How,
    pub mark: Mark,
    /// The way that the figure faces at rest, or what else points at the mark, in the space of the
    /// entity that has the goal.
    pub front: Vec3,
    /// To get there, and to come back in the end.
    pub seconds: f32,
}

impl How {
    /// The joint that is there in the end. A figure has one goal of each kind for a joint.
    pub fn joint(&self) -> &str {
        match self {
            Self::Aim { joints, .. } => joints.last().map_or("", String::as_str),
            Self::Reach { joint, .. } => joint,
        }
    }

    pub fn key(&self) -> String {
        let kind = match self {
            Self::Aim { .. } => "aim",
            Self::Reach { .. } => "reach",
        };
        format!("{kind} {}", self.joint())
    }
}

/// The joints of a game that follow something. See [`crate::GameHost::aiming`].
pub trait AimHost {
    /// Gives a figure a goal instead of the one with the same [`How::key`]. `everyone` is as in
    /// [`crate::SoundRequest`].
    fn set_goal(
        &mut self,
        entity: EntityId,
        goal: Goal,
        everyone: bool,
    ) -> std::result::Result<(), String>;

    /// Lets the goal of a joint go again. There may be none.
    fn end_goal(
        &mut self,
        entity: EntityId,
        key: &str,
        everyone: bool,
    ) -> std::result::Result<(), String>;
}

/// What a joint follows, and how many seconds it takes to get there. `nil` is nothing.
fn mark_of(lua: &Lua, options: &Options, target: Value) -> Result<Option<(Mark, f32)>> {
    let seconds = options.number("seconds", SECONDS)?;
    if seconds < 0.0 {
        return fail("`seconds` cannot be less than 0");
    }
    let joint: Option<String> = options.get("joint")?;
    let at = options.get::<Vector>("position")?;
    let at = at.map(|v| vec3("position", v)).transpose()?;
    match target {
        Value::Nil => Ok(None),
        Value::Vector(place) => {
            if joint.is_some() || at.is_some() {
                return fail("`joint` and `position` are next to an entity, and this is a place");
            }
            Ok(Some((Mark::Place(vec3("target", place)?), seconds)))
        }
        other => {
            let kind = other.type_name();
            let Ok(entity) = UserDataRef::<EntityRef>::from_lua(other, lua) else {
                return fail(format_args!(
                    "the target is an entity, a place or nil, not a {kind}"
                ));
            };
            let mark = Mark::Thing {
                entity: entity.0,
                joint,
                at: at.unwrap_or(Vec3::ZERO),
            };
            Ok(Some((mark, seconds)))
        }
    }
}

impl Shared {
    fn tell_goal(
        &self,
        lua: &Lua,
        entity: EntityId,
        (how, front): (How, Vec3),
        mark: Option<(Mark, f32)>,
    ) -> Result<()> {
        self.charge(lua, GOAL_WORK)?;
        if self.is_replay() {
            return Ok(());
        }
        let everyone = self.is_for_everyone();
        self.host(|host| match (host.aiming(), mark) {
            (None, _) => Ok(()),
            (Some(host), None) => host.end_goal(entity, &how.key(), everyone),
            (Some(host), Some((mark, seconds))) => {
                let goal = Goal {
                    how,
                    mark,
                    front,
                    seconds,
                };
                host.set_goal(entity, goal, everyone)
            }
        })?
        .map_err(Error::runtime)
    }
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    type Aimed = (Value, Value, Option<Table>);
    r.add_method("aim", move |lua, this, (joints, target, options): Aimed| {
        s.need_running("entity:aim")?;
        let known = ["joint", "position", "limit", "front", "seconds"];
        let options = Options::new(options, &known)?;
        let joints = match joints {
            Value::String(one) => vec![one.to_str()?.to_owned()],
            other => {
                let kind = other.type_name();
                let Ok(list) = Vec::<String>::from_lua(other, lua) else {
                    return fail(format_args!(
                        "`entity:aim` needs the name of a joint or a list of them, not a {kind}"
                    ));
                };
                list
            }
        };
        if joints.is_empty() || joints.len() > MOST {
            return fail(format_args!(
                "between 1 and {MOST} joints can aim together, not {}",
                joints.len()
            ));
        }
        let limit = options.get::<f64>("limit")?.unwrap_or(LIMIT);
        let limit = finite("limit", limit)?;
        if !(0.0..=180.0).contains(&limit) {
            return fail(format_args!(
                "`limit` goes from 0 to 180 degrees, not {limit}"
            ));
        }
        let front = options.get::<Vector>("front")?;
        let front = front.map(|v| vec3("front", v)).transpose()?;
        let how = How::Aim {
            joints,
            limit: limit.to_radians(),
        };
        let mark = mark_of(lua, &options, target)?;
        s.tell_goal(lua, this.0, (how, front.unwrap_or(FRONT)), mark)
    });
    let s = shared.clone();
    type Reached = (String, Value, Option<Table>);
    r.add_method(
        "reach",
        move |lua, this, (joint, target, options): Reached| {
            s.need_running("entity:reach")?;
            let known = ["joint", "position", "rotation", "seconds"];
            let options = Options::new(options, &known)?;
            let turn = options.get::<Vector>("rotation")?;
            let turn = turn.map(|v| vec3("rotation", v)).transpose()?;
            let how = How::Reach {
                joint,
                turn: turn.map(from_degrees),
            };
            let mark = mark_of(lua, &options, target)?;
            s.tell_goal(lua, this.0, (how, FRONT), mark)
        },
    );
}
