//! What moves by physics in more than one piece: joints, and vehicles on wheels.

use std::fmt::Write as _;

use super::text::{Line, Read, number, numbers};
use super::validate::{Checked, at_least_zero, between, finite, malformed, positive, range};
use super::{Body, Components};

/// Holds two things together. It goes with the entity it belongs to. Without `of`, that entity is
/// one of the two.
#[derive(Clone, Debug, PartialEq)]
pub struct Joint {
    pub kind: JointKind,
    /// What it holds, if that is not this entity.
    pub of: Option<u64>,
    /// What it is fastened to. `None` is the world.
    pub to: Option<u64>,
    /// Where it is, in the entity's own space.
    pub at: [f32; 3],
    /// Newtons that pull it apart.
    pub break_force: Option<f32>,
    /// Newton metres that twist it apart.
    pub break_torque: Option<f32>,
    /// Whether the two still collide with each other.
    pub touch: bool,
}

/// Directions and other ends are in the entity's own space. Angles are in degrees, and zero is how
/// things stand in the level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JointKind {
    Fixed,
    /// Turns every way, or only as far as the limits.
    Ball(Option<BallLimits>),
    /// Turns about an axis, like a door.
    Hinge(Guide),
    /// Moves along an axis, like a drawer or a lift. Limits and drive are in metres.
    Slider(Guide),
    /// Keeps `at` and `end`, which is on the other thing, within `length` metres of each other.
    /// `None` is as far as they are in the level.
    Rope {
        end: [f32; 3],
        length: Option<f32>,
    },
    /// Pulls and pushes `at` and `end` to `length` from each other.
    Spring {
        end: [f32; 3],
        length: Option<f32>,
        /// How often it swings in a second.
        hertz: f32,
        /// 0 swings for ever, 1 not at all.
        damping: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BallLimits {
    pub axis: [f32; 3],
    /// How far the axis may lean to each side.
    pub swing: f32,
    /// How far it may turn about the axis.
    pub twist: [f32; 2],
}

/// The one way that a hinge or slider leaves open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Guide {
    pub axis: [f32; 3],
    pub limits: Option<[f32; 2]>,
    pub drive: Option<Drive>,
}

impl Guide {
    pub const fn new(axis: [f32; 3]) -> Self {
        Self {
            axis,
            limits: None,
            drive: None,
        }
    }
}

/// What moves a joint by itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drive {
    /// Keeps a speed, in degrees or metres per second, with at most this force in newton metres or
    /// newtons.
    Motor { speed: f32, force: f32 },
    /// Goes to an angle or place, and holds it.
    Spring {
        target: f32,
        /// How often it swings in a second.
        hertz: f32,
        /// 0 swings for ever, 1 not at all.
        damping: f32,
        /// The most newton metres or newtons it has.
        force: Option<f32>,
    },
}

/// How something with a dynamic collider moves, as far as it differs from any other thing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Falling {
    /// How fast air or water slows it down, in parts of its speed per second.
    pub drag: f32,
    /// The same for how it turns.
    pub spin_drag: f32,
    /// Times the gravity of the level. 0 floats, below that it rises.
    pub gravity: f32,
    /// Axes of the world along which it does not move.
    pub hold: [bool; 3],
    /// Axes of the world about which it does not turn.
    pub hold_turn: [bool; 3],
    /// Where its weight is, next to its middle. Without it the shape says so.
    pub center: Option<[f32; 3]>,
}

impl Default for Falling {
    fn default() -> Self {
        Self {
            drag: 0.0,
            spin_drag: 0.0,
            gravity: 1.0,
            hold: [false; 3],
            hold_turn: [false; 3],
            center: None,
        }
    }
}

/// Drives on the wheels that hang on it. It needs a dynamic collider and faces its -Z.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vehicle {
    /// Newtons that push it from standing still.
    pub force: f32,
    /// Metres per second at which nothing of that is left.
    pub top: f32,
    /// Newtons of the brakes.
    pub brake: f32,
    /// How far the wheels turn, in degrees.
    pub steer: f32,
    /// Friction of the tyres.
    pub grip: f32,
    /// Newtons of air at one metre per second. They grow with the square of the speed.
    pub drag: f32,
    /// Newtons with which that air presses it down.
    pub down: f32,
    /// How much its axles resist to lean, in parts of what the springs do.
    pub stabilizer: f32,
    /// How firmly the two driven wheels of an axle turn together: 0 lets one spin alone, 1 not.
    pub lock: f32,
    /// How far it leans in bends and dives as it brakes, from 0 to what its height does by itself.
    pub roll: f32,
    /// Gears for going forwards. Without any the force falls evenly up to the top speed.
    pub gears: u8,
}

impl Default for Vehicle {
    /// Like a car of a bit more than a tonne.
    fn default() -> Self {
        Self {
            force: 6000.0,
            top: 40.0,
            brake: 12000.0,
            steer: 32.0,
            grip: 1.2,
            drag: 0.5,
            down: 0.0,
            stabilizer: 0.3,
            lock: 0.5,
            roll: 0.3,
            gears: 0,
        }
    }
}

/// A wheel of the vehicle right above it. The middle of the wheel is where it is while the vehicle
/// stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wheel {
    pub radius: f32,
    /// How far it can move up from there, in metres.
    pub travel: f32,
    /// How often the vehicle bounces on its springs in a second.
    pub hertz: f32,
    /// 0 bounces for ever, 1 not at all.
    pub damping: f32,
    pub steered: bool,
    pub driven: bool,
    pub braked: bool,
}

impl Default for Wheel {
    fn default() -> Self {
        Self {
            radius: 0.35,
            travel: 0.2,
            hertz: 1.6,
            damping: 0.5,
            steered: false,
            driven: false,
            braked: true,
        }
    }
}

/// A figure that can fall down without strength, as far as it differs from any other one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ragdoll {
    /// Kilograms. Without it the weight is that of the collider, or goes by the size.
    pub mass: Option<f32>,
    /// It lies there from the start.
    pub limp: bool,
}

impl Joint {
    pub const fn new(kind: JointKind) -> Self {
        Self {
            kind,
            of: None,
            to: None,
            at: [0.0; 3],
            break_force: None,
            break_torque: None,
            touch: false,
        }
    }

    /// Everything it names.
    pub fn links_mut(&mut self) -> impl Iterator<Item = &mut u64> {
        self.of.iter_mut().chain(self.to.iter_mut())
    }

    /// Everything it names.
    pub fn links(&self) -> impl Iterator<Item = u64> {
        self.of.into_iter().chain(self.to)
    }

    /// As in a level, without its first word.
    pub fn write(&self) -> String {
        let mut line = match self.kind {
            JointKind::Fixed => "fixed",
            JointKind::Ball(_) => "ball",
            JointKind::Hinge(_) => "hinge",
            JointKind::Slider(_) => "slider",
            JointKind::Rope { .. } => "rope",
            JointKind::Spring { .. } => "spring",
        }
        .to_owned();
        for (word, link) in [("of", self.of), ("to", self.to)] {
            if let Some(id) = link {
                let _ = write!(line, " {word} {id}");
            }
        }
        if self.at != [0.0; 3] {
            let _ = write!(line, " at {}", numbers(&self.at));
        }
        let _ = match self.kind {
            JointKind::Fixed | JointKind::Ball(None) => Ok(()),
            JointKind::Ball(Some(limits)) => write!(
                line,
                " axis {} swing {} twist {}",
                numbers(&limits.axis),
                number(limits.swing),
                numbers(&limits.twist)
            ),
            JointKind::Hinge(guide) | JointKind::Slider(guide) => {
                write!(line, " axis {}", numbers(&guide.axis)).and_then(|()| guide.write(&mut line))
            }
            JointKind::Rope { end, length } => {
                write!(line, " end {}", numbers(&end)).and_then(|()| far(length, &mut line))
            }
            JointKind::Spring {
                end,
                length,
                hertz,
                damping,
            } => write!(line, " end {}", numbers(&end))
                .and_then(|()| far(length, &mut line))
                .and_then(|()| {
                    let (hertz, damping) = (number(hertz), number(damping));
                    write!(line, " hertz {hertz} damping {damping}")
                }),
        };
        for (word, value) in [
            ("break", self.break_force),
            ("break-torque", self.break_torque),
        ] {
            if let Some(value) = value {
                let _ = write!(line, " {word} {}", number(value));
            }
        }
        line.push_str(if self.touch { " touch" } else { "" });
        line
    }

    /// Reads what [`Self::write`] gives.
    pub fn from_text(text: &str) -> Read<Self> {
        let mut line = Line::new(1, text)?;
        let joint = Self::read(&mut line)?;
        line.end()?;
        joint.check("the joint")?;
        Ok(joint)
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let kind = line.word("a kind of joint")?;
        let known = ["fixed", "ball", "hinge", "slider", "rope", "spring"];
        if !known.contains(&kind) {
            return Err(line.error(format!(
                "`{}` is not a kind of joint (fixed, ball, hinge, slider, rope or spring)",
                kind.escape_debug()
            )));
        }
        let mut joint = Self::new(JointKind::Fixed);
        for (word, link) in [("of", &mut joint.of), ("to", &mut joint.to)] {
            if line.take(word) {
                *link = Some(line.parse("an entity id")?);
            }
        }
        if line.take("at") {
            joint.at = line.floats("a place")?;
        }
        joint.kind = match kind {
            "ball" => JointKind::Ball(if line.take("axis") {
                let axis = line.floats("an axis")?;
                line.keyword("swing")?;
                let swing = line.parse("how far it swings")?;
                line.keyword("twist")?;
                Some(BallLimits {
                    axis,
                    swing,
                    twist: line.floats("how far it twists")?,
                })
            } else {
                None
            }),
            "hinge" => JointKind::Hinge(Guide::read(line)?),
            "slider" => JointKind::Slider(Guide::read(line)?),
            "rope" | "spring" => {
                line.keyword("end")?;
                let end = line.floats("the other end")?;
                let length = match line.take("length") {
                    true => Some(line.parse("a length")?),
                    false => None,
                };
                if kind == "rope" {
                    JointKind::Rope { end, length }
                } else {
                    line.keyword("hertz")?;
                    let hertz = line.parse("how often it swings")?;
                    line.keyword("damping")?;
                    let damping = line.parse("a damping")?;
                    JointKind::Spring {
                        end,
                        length,
                        hertz,
                        damping,
                    }
                }
            }
            _ => JointKind::Fixed,
        };
        for (word, value) in [
            ("break", &mut joint.break_force),
            ("break-torque", &mut joint.break_torque),
        ] {
            if line.take(word) {
                *value = Some(line.parse("what it bears")?);
            }
        }
        joint.touch = line.take("touch");
        Ok(joint)
    }

    /// Whether the numbers make sense. The things it names are not looked at.
    pub fn check(&self, at: &str) -> Checked {
        finite(format_args!("{at} joint place"), &self.at)?;
        let bears = [self.break_force, self.break_torque];
        for bears in bears.into_iter().flatten() {
            positive(format_args!("{at} joint strength"), &[bears])?;
        }
        if self.of.is_some() && self.of == self.to {
            return Err(malformed(format!("{at} is joined to itself")));
        }
        let axis = |axis: [f32; 3]| {
            finite(format_args!("{at} joint axis"), &axis)?;
            if axis == [0.0; 3] {
                return Err(range(format!("{at} joint axis must not be zero")));
            }
            Ok(())
        };
        let limits = |[low, high]: [f32; 2], most: f32| {
            between(format_args!("{at} joint limits"), low, -most, most)?;
            between(format_args!("{at} joint limits"), high, -most, most)?;
            if low > high {
                return Err(range(format!(
                    "{at} joint limits need the smaller one first"
                )));
            }
            Ok(())
        };
        let swings = |hertz: f32, damping: f32| {
            between(format_args!("{at} joint hertz"), hertz, 0.01, 30.0)?;
            between(format_args!("{at} joint damping"), damping, 0.0, 10.0)
        };
        let far = |end: [f32; 3], length: Option<f32>, least: f32| {
            finite(format_args!("{at} joint end"), &end)?;
            let length = length.unwrap_or(least);
            between(format_args!("{at} joint length"), length, least, 1.0e5)
        };
        match self.kind {
            JointKind::Fixed | JointKind::Ball(None) => Ok(()),
            JointKind::Ball(Some(ball)) => {
                axis(ball.axis)?;
                between(format_args!("{at} joint swing"), ball.swing, 0.0, 180.0)?;
                limits(ball.twist, 180.0)
            }
            JointKind::Hinge(guide) | JointKind::Slider(guide) => {
                axis(guide.axis)?;
                let turns = matches!(self.kind, JointKind::Hinge(_));
                let most = if turns { 180.0 } else { 1.0e5 };
                if let Some(both) = guide.limits {
                    limits(both, most)?;
                }
                match guide.drive {
                    None => Ok(()),
                    Some(Drive::Motor { speed, force }) => {
                        finite(format_args!("{at} motor speed"), &[speed])?;
                        at_least_zero(format_args!("{at} motor force"), &[force])
                    }
                    Some(Drive::Spring {
                        target,
                        hertz,
                        damping,
                        force,
                    }) => {
                        between(format_args!("{at} spring target"), target, -most, most)?;
                        at_least_zero(
                            format_args!("{at} spring force"),
                            &[force.unwrap_or_default()],
                        )?;
                        swings(hertz, damping)
                    }
                }
            }
            // A rope without a length would hold like a ball.
            JointKind::Rope { end, length } => far(end, length, 0.001),
            JointKind::Spring {
                end,
                length,
                hertz,
                damping,
            } => {
                far(end, length, 0.0)?;
                swings(hertz, damping)
            }
        }
    }
}

fn far(length: Option<f32>, line: &mut String) -> std::fmt::Result {
    match length {
        Some(length) => write!(line, " length {}", number(length)),
        None => Ok(()),
    }
}

impl Guide {
    fn write(&self, line: &mut String) -> std::fmt::Result {
        if let Some(limits) = self.limits {
            write!(line, " limits {}", numbers(&limits))?;
        }
        match self.drive {
            None => Ok(()),
            Some(Drive::Motor { speed, force }) => {
                write!(line, " motor {}", numbers(&[speed, force]))
            }
            Some(Drive::Spring {
                target,
                hertz,
                damping,
                force,
            }) => {
                write!(line, " spring {}", numbers(&[target, hertz, damping]))?;
                match force {
                    Some(force) => write!(line, " force {}", number(force)),
                    None => Ok(()),
                }
            }
        }
    }

    fn read(line: &mut Line<'_>) -> Read<Self> {
        line.keyword("axis")?;
        let mut guide = Self::new(line.floats("an axis")?);
        if line.take("limits") {
            guide.limits = Some(line.floats("two limits")?);
        }
        let drive = line.choose(["motor", "spring"]);
        if drive == Some("motor") {
            let [speed, force] = line.floats("a speed and a force")?;
            guide.drive = Some(Drive::Motor { speed, force });
        } else if drive.is_some() {
            let [target, hertz, damping] = line.floats("a target, hertz and a damping")?;
            guide.drive = Some(Drive::Spring {
                target,
                hertz,
                damping,
                force: match line.take("force") {
                    true => Some(line.parse("a force")?),
                    false => None,
                },
            });
        }
        Ok(guide)
    }
}

const AXES: [&str; 3] = ["x", "y", "z"];

impl Falling {
    pub(super) fn write(self) -> String {
        let mut line = "falling".to_owned();
        for (word, value, usual) in [
            ("drag", self.drag, 0.0),
            ("spin-drag", self.spin_drag, 0.0),
            ("gravity", self.gravity, 1.0),
        ] {
            if value != usual {
                let _ = write!(line, " {word} {}", number(value));
            }
        }
        if let Some([x, y, z]) = self.center {
            let _ = write!(line, " center {} {} {}", number(x), number(y), number(z));
        }
        for (word, held) in [("hold", self.hold), ("hold-turn", self.hold_turn)] {
            if held != [false; 3] {
                line.push(' ');
                line.push_str(word);
                let axes = AXES.into_iter().zip(held).filter(|(_, held)| *held);
                for (axis, _) in axes {
                    line.push(' ');
                    line.push_str(axis);
                }
            }
        }
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let mut falling = Self::default();
        for (word, value) in [
            ("drag", &mut falling.drag),
            ("spin-drag", &mut falling.spin_drag),
            ("gravity", &mut falling.gravity),
        ] {
            if line.take(word) {
                *value = line.parse(word)?;
            }
        }
        if line.take("center") {
            falling.center = Some(line.floats("a centre")?);
        }
        for (word, held) in [
            ("hold", &mut falling.hold),
            ("hold-turn", &mut falling.hold_turn),
        ] {
            if !line.take(word) {
                continue;
            }
            for (axis, held) in AXES.into_iter().zip(held.iter_mut()) {
                *held = line.take(axis);
            }
            if *held == [false; 3] {
                return Err(line.error(format!("`{word}` needs some of x y z, in this order")));
            }
        }
        Ok(falling)
    }

    pub(super) fn check(&self, at: &str) -> Checked {
        at_least_zero(
            format_args!("{at} falling drag and spin-drag"),
            &[self.drag, self.spin_drag],
        )?;
        let center = self.center.unwrap_or_default();
        let all = [self.gravity, center[0], center[1], center[2]];
        match all.iter().all(|value| value.is_finite()) {
            true => Ok(()),
            false => Err(malformed(format!(
                "{at} falling gravity and center must be finite"
            ))),
        }
    }
}

impl Vehicle {
    /// Every vehicle writes the first ones, and the others only if they are not what they would be.
    const ALWAYS: usize = 6;

    fn fields(&mut self) -> [(&'static str, &mut f32); 10] {
        [
            ("force", &mut self.force),
            ("top", &mut self.top),
            ("brake", &mut self.brake),
            ("steer", &mut self.steer),
            ("grip", &mut self.grip),
            ("drag", &mut self.drag),
            ("down", &mut self.down),
            ("stabilizer", &mut self.stabilizer),
            ("lock", &mut self.lock),
            ("roll", &mut self.roll),
        ]
    }

    pub(super) fn write(mut self) -> String {
        let mut line = "vehicle".to_owned();
        let mut usual = Self::default();
        for (at, ((word, value), (_, usual))) in
            self.fields().into_iter().zip(usual.fields()).enumerate()
        {
            if at < Self::ALWAYS || *value != *usual {
                let _ = write!(line, " {word} {}", number(*value));
            }
        }
        if self.gears != usual.gears {
            let _ = write!(line, " gears {}", self.gears);
        }
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let mut vehicle = Self::default();
        for (word, value) in vehicle.fields() {
            if line.take(word) {
                *value = line.parse(word)?;
            }
        }
        if line.take("gears") {
            vehicle.gears = line.parse("gears")?;
        }
        Ok(vehicle)
    }

    pub(super) fn check(&self, at: &str) -> Checked {
        positive(format_args!("{at} vehicle top speed"), &[self.top])?;
        at_least_zero(
            format_args!("{at} vehicle force, brake, grip, drag, down and stabilizer"),
            &[
                self.force,
                self.brake,
                self.grip,
                self.drag,
                self.down,
                self.stabilizer,
            ],
        )?;
        between(format_args!("{at} vehicle lock"), self.lock, 0.0, 1.0)?;
        between(format_args!("{at} vehicle roll"), self.roll, 0.0, 1.0)?;
        between(
            format_args!("{at} vehicle gears"),
            self.gears.into(),
            0.0,
            12.0,
        )?;
        between(format_args!("{at} vehicle steer"), self.steer, 0.0, 80.0)
    }
}

impl Wheel {
    fn fields(&mut self) -> [(&'static str, &mut f32); 4] {
        [
            ("radius", &mut self.radius),
            ("travel", &mut self.travel),
            ("hertz", &mut self.hertz),
            ("damping", &mut self.damping),
        ]
    }

    fn flags(&mut self) -> [(&'static str, &mut bool); 3] {
        [
            ("steered", &mut self.steered),
            ("driven", &mut self.driven),
            ("braked", &mut self.braked),
        ]
    }

    pub(super) fn write(mut self) -> String {
        let mut line = "wheel".to_owned();
        for (word, value) in self.fields() {
            let _ = write!(line, " {word} {}", number(*value));
        }
        for (word, on) in self.flags() {
            if *on {
                let _ = write!(line, " {word}");
            }
        }
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let mut wheel = Self::default();
        for (word, value) in wheel.fields() {
            if line.take(word) {
                *value = line.parse(word)?;
            }
        }
        for (word, on) in wheel.flags() {
            *on = line.take(word);
        }
        Ok(wheel)
    }

    pub(super) fn check(&self, at: &str) -> Checked {
        positive(
            format_args!("{at} wheel radius and travel"),
            &[self.radius, self.travel],
        )?;
        between(format_args!("{at} wheel hertz"), self.hertz, 0.1, 30.0)?;
        between(format_args!("{at} wheel damping"), self.damping, 0.0, 10.0)
    }
}

impl Ragdoll {
    pub(super) fn write(self) -> String {
        let mut line = "ragdoll".to_owned();
        if let Some(mass) = self.mass {
            let _ = write!(line, " mass {}", number(mass));
        }
        if self.limp {
            line.push_str(" limp");
        }
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let mass = line.take("mass").then(|| line.parse("mass")).transpose()?;
        let limp = line.take("limp");
        Ok(Self { mass, limp })
    }

    pub(super) fn check(&self, at: &str) -> Checked {
        let mass = self.mass.unwrap_or(1.0);
        positive(format_args!("{at} ragdoll mass"), &[mass])
    }
}

/// What a joint, vehicle, wheel or ragdoll needs of the entity it belongs to, which is a whole one.
pub(super) fn check_whole(at: &str, c: &Components) -> Checked {
    let body = c.collider.as_ref().map(|collider| collider.body);
    if let Some(joint) = &c.joint
        && joint.of.is_none()
        && matches!(body, None | Some(Body::Sensor))
    {
        return Err(malformed(format!(
            "{at} has a joint, which needs a collider to hold, or the entity that it is `of`"
        )));
    }
    if c.falling.is_some() && !matches!(body, Some(Body::Dynamic { .. })) {
        return Err(malformed(format!(
            "{at} says how it is falling, which needs a dynamic collider"
        )));
    }
    if c.falling.is_some() && c.breakable.is_some() {
        return Err(malformed(format!(
            "{at} breaks, so its material says how it falls: it cannot have `falling`"
        )));
    }
    if c.vehicle.is_some() && !matches!(body, Some(Body::Dynamic { .. })) {
        return Err(malformed(format!(
            "{at} is a vehicle, which needs a dynamic collider"
        )));
    }
    if c.wheel.is_some() && c.collider.is_some() {
        return Err(malformed(format!(
            "{at} is a wheel, which finds the ground by itself and must not have a collider"
        )));
    }
    if c.ragdoll.is_some() && c.breakable.is_some() {
        return Err(malformed(format!(
            "{at} has a ragdoll and is breakable; it can only be one of the two"
        )));
    }
    Ok(())
}

/// What hangs on a joint of its parent needs one. `below` says whether it has a parent.
pub(super) fn check_hanging(at: &str, c: &Components, below: bool) -> Checked {
    if c.parent_joint.is_none() {
        return Ok(());
    }
    if !below {
        return Err(malformed(format!(
            "{at} hangs on a joint of its parent, but has no parent"
        )));
    }
    if c.vehicle.is_some() || c.wheel.is_some() {
        return Err(malformed(format!(
            "{at} hangs on a joint of its parent, which vehicles and wheels cannot"
        )));
    }
    Ok(())
}

/// `above` says whether the entity right above is a vehicle.
pub(super) fn check_wheel(at: &str, c: &Components, above: Option<bool>) -> Checked {
    if c.wheel.is_none() || above == Some(true) {
        return Ok(());
    }
    Err(malformed(format!(
        "{at} is a wheel, so it has to hang right below a vehicle"
    )))
}
