//! Joints and vehicles: what scripts ask of things that physics moves in more than one piece.

use std::rc::Rc;

use foundation::vec::Vec3;
use live_link::level_document::{BallLimits, Drive, Guide, Joint, JointKind};
use mlua::{
    AnyUserData, Error, Lua, Table, UserDataFields, UserDataMethods, UserDataRegistry, Vector,
};

use crate::api::{
    EntityRef, Options, entity, entity_id, entity_or_nil, fail, finite, set_material, vec3, vector,
};
use crate::host::EntityId;
use crate::shared::Shared;

/// What making a joint counts as, next to a single line of a script.
const JOINT_WORK: u32 = 100;

/// How a joint is now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JointReport {
    /// Degrees of a hinge, metres of a slider, or how far the ends of a rope or spring are apart.
    pub position: f32,
    /// Newtons that it held in the last step.
    pub force: f32,
    pub drive: Option<Drive>,
}

/// A joint that gave way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JointBreak {
    /// The entity it belonged to.
    pub joint: EntityId,
    pub force: f32,
    pub torque: f32,
}

/// What `entity:drive` takes: throttle, steering, brake, hand brake and gear.
type Driving = (f64, Option<f64>, Option<f64>, Option<f64>, Option<f64>);

/// What a driver does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pedals {
    /// -1, backwards, to 1.
    pub throttle: f32,
    /// -1, left, to 1.
    pub steer: f32,
    /// 0 to 1.
    pub brake: f32,
    /// Holds the wheels that do not steer. 0 to 1.
    pub hand_brake: f32,
    /// -1 for backwards, 0 for none, or from 1. Without it the vehicle changes gear by itself, and
    /// throttle against the way it goes brakes.
    pub gear: Option<i8>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehicleReport {
    /// Metres per second the way it faces, below zero backwards.
    pub speed: f32,
    pub wheels_on_ground: u32,
    /// -1 for backwards, 0 for none, as well as for a vehicle without gears.
    pub gear: i8,
    /// How fast the engine turns, in parts of the most.
    pub engine: f32,
}

/// How a wheel of a vehicle stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelReport {
    pub wheel: EntityId,
    /// Where it touches the ground, and which way is up there. `None` in the air.
    pub contact: Option<[Vec3; 2]>,
    /// What it stands on.
    pub ground: Option<EntityId>,
    /// Newtons that press it onto the ground.
    pub load: f32,
    /// Metres per second at which the tyre slides over the ground, forwards and to the right.
    pub slides: [f32; 2],
}

/// The joints and vehicles of a game. See [`crate::GameHost::joints`].
pub trait JointHost {
    /// Gives an entity a joint in place of the one it has. Things are at rest as they stand now.
    fn join(&mut self, entity: EntityId, joint: Joint) -> Result<(), String>;

    /// Takes the joint of an entity away, if it has one.
    fn unjoin(&mut self, entity: EntityId);

    /// Changes what moves the joint of an entity.
    fn set_drive(&mut self, entity: EntityId, drive: Option<Drive>) -> Result<(), String>;

    /// `None` without a joint that holds.
    fn joint(&self, entity: EntityId) -> Option<JointReport>;

    /// What gave way since the last call, with the entity to tell, for `on_joint_break`.
    fn take_joint_breaks(&mut self) -> Vec<(EntityId, JointBreak)>;

    /// Sets the pedals and the wheel, which stay like that.
    fn drive(&mut self, entity: EntityId, pedals: Pedals) -> Result<(), String>;

    /// `None` for what is no vehicle.
    fn vehicle(&self, entity: EntityId) -> Option<VehicleReport>;

    /// How the wheels of a vehicle stand. `None` for what is no vehicle, or drives where nobody
    /// here can tell.
    fn wheels(&self, entity: EntityId) -> Option<Vec<WheelReport>>;
}

/// Runs something on the game's joints; `otherwise` for a game without them.
fn joints<R>(
    s: &Shared,
    otherwise: R,
    call: impl FnOnce(&mut dyn JointHost) -> R,
) -> mlua::Result<R> {
    s.host(|host| match host.joints() {
        Some(host) => call(host),
        None => otherwise,
    })
}

fn result<T>(value: Result<T, String>) -> mlua::Result<T> {
    value.map_err(Error::runtime)
}

fn pair(options: &Options, key: &str) -> mlua::Result<Option<[f32; 2]>> {
    let Some(pair) = options.get::<Vec<f64>>(key)? else {
        return Ok(None);
    };
    match pair[..] {
        [low, high] => Ok(Some([finite(key, low)?, finite(key, high)?])),
        _ => fail(format_args!("`{key}` takes two numbers")),
    }
}

/// A joint from the table that a script gives.
fn read(table: Table) -> mlua::Result<Joint> {
    let known = [
        "kind",
        "of",
        "to",
        "at",
        "axis",
        "limits",
        "swing",
        "twist",
        "motor",
        "spring",
        "end_at",
        "length",
        "hertz",
        "damping",
        "force",
        "break_force",
        "break_torque",
        "touch",
    ];
    let options = Options::new(Some(table), &known)?;
    let number = |key: &str| {
        let value = options.get::<f64>(key)?;
        value.map(|value| finite(key, value)).transpose()
    };
    let place = |key: &str| {
        let value = options.get::<Vector>(key)?;
        let value = value.map(|value| vec3(key, value)).transpose()?;
        Ok::<_, Error>(value.map(Vec3::to_array))
    };
    let link = |key: &str| {
        let other = options.get::<AnyUserData>(key)?;
        other.as_ref().map(entity_id).transpose()
    };
    let axis = place("axis")?;
    let guide = || {
        let Some(axis) = axis else {
            return fail("this joint needs an `axis`");
        };
        let drive = match (pair(&options, "motor")?, options.get::<f64>("spring")?) {
            (Some(_), Some(_)) => return fail("a joint has a `motor` or a `spring`, not both"),
            (Some([speed, force]), None) => Some(Drive::Motor { speed, force }),
            (None, Some(target)) => Some(Drive::Spring {
                target: finite("spring", target)?,
                hertz: number("hertz")?.unwrap_or(1.0),
                damping: number("damping")?.unwrap_or(1.0),
                force: number("force")?,
            }),
            (None, None) => None,
        };
        Ok(Guide {
            axis,
            limits: pair(&options, "limits")?,
            drive,
        })
    };
    let end = || match place("end_at")? {
        Some(end) => Ok(end),
        None => fail("this joint needs `end_at`, where it is fastened to the other thing"),
    };
    let kind = match options.get::<String>("kind")?.as_deref() {
        Some("fixed") => JointKind::Fixed,
        Some("ball") => JointKind::Ball(match axis {
            Some(axis) => Some(BallLimits {
                axis,
                swing: number("swing")?.unwrap_or(180.0),
                twist: pair(&options, "twist")?.unwrap_or([-180.0, 180.0]),
            }),
            None => None,
        }),
        Some("hinge") => JointKind::Hinge(guide()?),
        Some("slider") => JointKind::Slider(guide()?),
        Some("rope") => JointKind::Rope {
            end: end()?,
            length: number("length")?,
        },
        Some("spring") => JointKind::Spring {
            end: end()?,
            length: number("length")?,
            hertz: number("hertz")?.unwrap_or(1.0),
            damping: number("damping")?.unwrap_or(0.2),
        },
        _ => {
            return fail("`kind` must be fixed, ball, hinge, slider, rope or spring");
        }
    };
    let joint = Joint {
        of: link("of")?,
        to: link("to")?,
        at: place("at")?.unwrap_or_default(),
        break_force: number("break_force")?,
        break_torque: number("break_torque")?,
        touch: options.get::<bool>("touch")?.unwrap_or(false),
        ..Joint::new(kind)
    };
    joint.check("this").map_err(Error::runtime)?;
    Ok(joint)
}

pub(crate) fn entity_methods(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_method("join", move |lua, this, table: Table| {
        s.need_step("entity:join")?;
        s.charge(lua, JOINT_WORK)?;
        let joint = read(table)?;
        result(joints(&s, Ok(()), |host| host.join(this.0, joint))?)
    });
    let s = shared.clone();
    r.add_method("unjoin", move |_, this, ()| {
        s.need_step("entity:unjoin")?;
        joints(&s, (), |host| host.unjoin(this.0))
    });
    let s = shared.clone();
    r.add_method(
        "set_motor",
        move |_, this, (speed, force): (Option<f64>, Option<f64>)| {
            s.need_step("entity:set_motor")?;
            let speed = speed.map(|speed| finite("the speed", speed)).transpose()?;
            let force = force.map(|force| finite("the force", force)).transpose()?;
            result(joints(&s, Ok(()), |host| {
                let Some(speed) = speed else {
                    return host.set_drive(this.0, None);
                };
                let before = match host.joint(this.0).and_then(|joint| joint.drive) {
                    Some(Drive::Motor { force, .. }) => Some(force),
                    _ => None,
                };
                let force = force.or(before).ok_or("a new motor needs a force")?;
                host.set_drive(this.0, Some(Drive::Motor { speed, force }))
            })?)
        },
    );
    let s = shared.clone();
    r.add_method(
        "set_spring",
        move |_, this, (target, options): (f64, Option<Table>)| {
            s.need_step("entity:set_spring")?;
            let target = finite("the target", target)?;
            let options = Options::new(options, &["hertz", "damping", "force"])?;
            let number = |key: &str| {
                let value = options.get::<f64>(key)?;
                value.map(|value| finite(key, value)).transpose()
            };
            let (hertz, damping) = (number("hertz")?, number("damping")?);
            let force = number("force")?;
            result(joints(&s, Ok(()), |host| {
                let before = match host.joint(this.0).and_then(|joint| joint.drive) {
                    Some(Drive::Spring {
                        hertz,
                        damping,
                        force,
                        ..
                    }) => (hertz, damping, force),
                    _ => (1.0, 1.0, None),
                };
                let drive = Drive::Spring {
                    target,
                    hertz: hertz.unwrap_or(before.0),
                    damping: damping.unwrap_or(before.1),
                    force: force.or(before.2),
                };
                host.set_drive(this.0, Some(drive))
            })?)
        },
    );
    let s = shared.clone();
    r.add_method(
        "drive",
        move |_, this, (throttle, steer, brake, hand_brake, gear): Driving| {
            s.need_control("entity:drive", this.0)?;
            let part = |what, value: Option<f64>, least| {
                finite(what, value.unwrap_or(0.0)).map(|value| value.clamp(least, 1.0))
            };
            let gear = gear.map(|gear| finite("the gear", gear)).transpose()?;
            let pedals = Pedals {
                throttle: part("the throttle", Some(throttle), -1.0)?,
                steer: part("the steering", steer, -1.0)?,
                brake: part("the brake", brake, 0.0)?,
                hand_brake: part("the hand brake", hand_brake, 0.0)?,
                gear: gear.map(|gear| gear.round().clamp(-1.0, 12.0) as i8),
            };
            result(joints(&s, Ok(()), |host| host.drive(this.0, pedals))?)
        },
    );
    let s = shared.clone();
    r.add_method("wheels", move |lua, this, ()| {
        let Some(wheels) = joints(&s, None, |host| host.wheels(this.0))? else {
            return Ok(None);
        };
        let list = lua.create_table_with_capacity(wheels.len(), 0)?;
        for wheel in wheels {
            let row = lua.create_table()?;
            row.raw_set("entity", entity(lua, wheel.wheel)?)?;
            row.raw_set("on_ground", wheel.contact.is_some())?;
            if let Some([at, up]) = wheel.contact {
                row.raw_set("position", vector(at))?;
                row.raw_set("normal", vector(up))?;
                if let Some(ground) = wheel.ground {
                    set_material(lua, &s, &row, at, ground)?;
                }
            }
            row.raw_set("ground", entity_or_nil(lua, wheel.ground)?)?;
            row.raw_set("load", wheel.load)?;
            row.raw_set("slides_along", wheel.slides[0])?;
            row.raw_set("slides_across", wheel.slides[1])?;
            list.raw_push(row)?;
        }
        Ok(Some(list))
    });
}

pub(crate) fn entity_fields(r: &mut UserDataRegistry<EntityRef>, shared: &Rc<Shared>) {
    let s = shared.clone();
    r.add_field_method_get("joint_position", move |_, this| {
        let joint = joints(&s, None, |host| host.joint(this.0))?;
        Ok(joint.map(|joint| joint.position))
    });
    let s = shared.clone();
    r.add_field_method_get("joint_force", move |_, this| {
        let joint = joints(&s, None, |host| host.joint(this.0))?;
        Ok(joint.map(|joint| joint.force))
    });
    let s = shared.clone();
    r.add_field_method_get("vehicle_speed", move |_, this| {
        let vehicle = joints(&s, None, |host| host.vehicle(this.0))?;
        Ok(vehicle.map(|vehicle| vehicle.speed))
    });
    let s = shared.clone();
    r.add_field_method_get("wheels_on_ground", move |_, this| {
        let vehicle = joints(&s, None, |host| host.vehicle(this.0))?;
        Ok(vehicle.map(|vehicle| vehicle.wheels_on_ground))
    });
    let s = shared.clone();
    r.add_field_method_get("vehicle_gear", move |_, this| {
        let vehicle = joints(&s, None, |host| host.vehicle(this.0))?;
        Ok(vehicle.map(|vehicle| vehicle.gear))
    });
    let s = shared.clone();
    r.add_field_method_get("vehicle_engine", move |_, this| {
        let vehicle = joints(&s, None, |host| host.vehicle(this.0))?;
        Ok(vehicle.map(|vehicle| vehicle.engine))
    });
}

/// What `on_joint_break` gets.
pub(crate) fn event(lua: &Lua, event: &JointBreak) -> mlua::Result<Table> {
    let table = lua.create_table_with_capacity(0, 3)?;
    table.raw_set("joint", entity(lua, event.joint)?)?;
    table.raw_set("force", event.force)?;
    table.raw_set("torque", event.torque)?;
    Ok(table)
}
