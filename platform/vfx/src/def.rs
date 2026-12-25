//! The plain data of an effect.

use std::collections::BTreeSet;

use crate::curve::{Curve, Gradient};

pub const MAX_EMITTERS: usize = 32;
/// Particles that one emitter can have at a time.
pub const MAX_PARTICLES: u32 = 200_000;
const MAX_POINTS: usize = 64;
const MAX_BURSTS: usize = 64;

/// Any value from the first to the second number, different for each particle.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Span(pub f32, pub f32);

impl Span {
    pub const fn just(value: f32) -> Self {
        Self(value, value)
    }

    pub(crate) fn pick(self, random: f32) -> f32 {
        self.0 + (self.1 - self.0) * random
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct EffectDef {
    /// How many seconds it has already been going when it is first seen.
    pub warm_up: f32,
    pub emitters: Vec<EmitterDef>,
}

/// One kind of particle, and where and how it appears.
///
/// Lengths are in metres, times in seconds and angles in degrees. The emitter's own up is the
/// way things fly unless its shape says otherwise.
#[derive(Clone, Debug, PartialEq)]
pub struct EmitterDef {
    /// Unique in the effect.
    pub name: String,
    /// Appears where a particle of another emitter ended or hit something, instead of by
    /// `rate`, `per_metre` and `bursts`.
    pub after: Option<After>,

    /// Wait before the first round.
    pub delay: f32,
    /// Length of a round.
    pub seconds: f32,
    /// Rounds follow each other until the effect is stopped.
    pub looping: bool,
    /// Particles per second.
    pub rate: f32,
    /// Multiplies `rate` over a round.
    pub rate_over: Curve,
    /// Particles for each metre the emitter moves.
    pub per_metre: f32,
    pub bursts: Vec<Burst>,
    /// No new ones appear while there are this many.
    pub most: u32,

    pub shape: Shape,
    /// Particles move along with the emitter.
    pub local: bool,
    pub life: Span,
    /// Away from the shape.
    pub speed: Span,
    /// On top of `speed`, along the emitter's x, y and z.
    pub velocity: [Span; 3],
    /// Share of the emitter's own velocity.
    pub inherit: f32,

    /// Share of the level's gravity. Below zero rises.
    pub gravity: f32,
    /// How quickly the air takes a particle along, per second. Without it neither wind nor
    /// turbulence matter.
    pub drag: f32,
    /// Share of the level's wind.
    pub wind: f32,
    pub turbulence: Option<Turbulence>,
    pub swirl: Option<Swirl>,
    pub hits: Option<Hits>,

    /// Width.
    pub size: Span,
    pub size_over: Curve,
    /// Height for a width of 1.
    pub aspect: f32,
    pub angle: Span,
    /// Degrees per second.
    pub spin: Span,
    /// Red, green, blue and opacity, any mixture of the two. Linear, and may be above 1.
    pub color: [[f32; 4]; 2],
    /// Multiplies `color` over the life.
    pub color_over: Gradient,
    /// Multiplies red, green and blue.
    pub glow: f32,
    pub look: Look,
    pub trail: Option<Trail>,
    pub lamp: Option<Lamp>,
}

impl EmitterDef {
    /// Soft white puffs that rise.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            after: None,
            delay: 0.0,
            seconds: 1.0,
            looping: true,
            rate: 10.0,
            rate_over: Curve::constant(1.0),
            per_metre: 0.0,
            bursts: Vec::new(),
            most: 1000,
            shape: Shape::Cone {
                angle: 15.0,
                radius: 0.0,
            },
            local: false,
            life: Span::just(1.0),
            speed: Span::just(1.0),
            velocity: [Span::default(); 3],
            inherit: 0.0,
            gravity: 0.0,
            drag: 0.0,
            wind: 1.0,
            turbulence: None,
            swirl: None,
            hits: None,
            size: Span::just(0.1),
            size_over: Curve::constant(1.0),
            aspect: 1.0,
            angle: Span::default(),
            spin: Span::default(),
            color: [[1.0; 4]; 2],
            color_over: Gradient(vec![(0.0, [1.0; 4]), (1.0, [1.0, 1.0, 1.0, 0.0])]),
            glow: 1.0,
            look: Look::default(),
            trail: None,
            lamp: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct After {
    pub emitter: String,
    pub when: When,
    pub count: Span,
    /// Share of the other particle's velocity.
    pub inherit: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Ended,
    Hit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Burst {
    /// Seconds from the start of a round.
    pub at: f32,
    pub count: Span,
}

/// Where particles appear, and which way `speed` sends them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// Up, up to `angle` off, from a disc.
    Cone { angle: f32, radius: f32 },
    /// Outwards.
    Sphere { radius: f32, shell: bool },
    /// Up, from anywhere in a box.
    Box { size: [f32; 3] },
    /// Outwards along the ground from a ring.
    Ring { radius: f32, width: f32 },
}

/// Air that swirls. Particles follow it as much as their `drag` makes them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turbulence {
    /// Metres per second.
    pub speed: f32,
    /// Size of a swirl.
    pub size: f32,
    /// How quickly the swirls themselves pass by, in metres per second upwards.
    pub drift: f32,
}

/// Turns particles around the emitter's up axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Swirl {
    /// Metres per second squared around the axis.
    pub around: f32,
    /// Metres per second squared towards the axis.
    pub inwards: f32,
}

/// Particles that stop at the ground and at bodies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hits {
    /// Speed kept along the way back.
    pub bounce: f32,
    /// Speed lost along the surface.
    pub friction: f32,
    /// Share of the life that ends with each hit. 1 ends it there.
    pub wear: f32,
    /// Distance at which it touches, for a size of 1.
    pub radius: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// A picture, by its path from the folder of the effect. `None` is a soft round dot.
    pub picture: Option<String>,
    /// The picture has this many columns and rows of images.
    pub grid: [u8; 2],
    pub frames: Frames,
    pub blend: Blend,
    pub facing: Facing,
    /// 0 shows the colour as it is, 1 lights it like a puff of smoke.
    pub lit: f32,
    /// Fades over this distance where it meets a surface.
    pub soft: f32,
    pub shadows: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            picture: None,
            grid: [1, 1],
            frames: Frames::Life,
            blend: Blend::Alpha,
            facing: Facing::Camera,
            lit: 0.0,
            soft: 0.0,
            shadows: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Frames {
    /// Once through all images over the life.
    Life,
    /// Images per second, from any of them.
    Rate(f32),
    /// One of them for the whole life.
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    Alpha,
    Add,
    Premultiplied,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Facing {
    Camera,
    /// Turns to the camera about the vertical only. `foot` is the share of its height below its
    /// place: a flame with 0 stands on the ground where it appeared, one with 0.5 hovers around it.
    Upright {
        foot: f32,
    },
    /// Along its way. `stretch` is how much longer it gets for each metre per second.
    Velocity {
        stretch: f32,
    },
    /// Lies on the ground.
    Flat,
}

/// A ribbon behind each particle.
#[derive(Clone, Debug, PartialEq)]
pub struct Trail {
    /// How long ago its end is.
    pub seconds: f32,
    pub points: u8,
    /// Share of the particle's size, from the particle to the end.
    pub width_over: Curve,
    /// Multiplies the particle's colour, from the particle to the end.
    pub color_over: Gradient,
    pub look: Look,
    /// Shows the ribbon only.
    pub alone: bool,
}

/// Particles that light their surroundings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lamp {
    /// Times the particle's colour and opacity.
    pub intensity: f32,
    pub range: f32,
    /// At most this many of the emitter's particles do.
    pub most: u8,
}

type Checked = Result<(), String>;

fn within(what: &str, value: f32, low: f32, high: f32) -> Checked {
    if (low..=high).contains(&value) {
        return Ok(());
    }
    Err(format!(
        "{what} is {value}, but has to be from {low} to {high}"
    ))
}

fn span(what: &str, value: Span, low: f32, high: f32) -> Checked {
    within(what, value.0, low, high)?;
    within(what, value.1, low, high)
}

fn points<T>(what: &str, points: &[(f32, T)], good: impl Fn(&T) -> bool) -> Checked {
    if points.is_empty() || points.len() > MAX_POINTS {
        return Err(format!("{what} needs 1 to {MAX_POINTS} points"));
    }
    if !points
        .iter()
        .all(|p| (0.0..=1.0).contains(&p.0) && good(&p.1))
    {
        return Err(format!(
            "{what} has a point outside 0 to 1 or with an impossible value"
        ));
    }
    if points.windows(2).any(|p| p[0].0 >= p[1].0) {
        return Err(format!("the points of {what} have to be in order"));
    }
    Ok(())
}

fn color(color: &[f32; 4]) -> bool {
    color[..3].iter().all(|v| (0.0..=1.0e4).contains(v)) && (0.0..=1.0).contains(&color[3])
}

impl EffectDef {
    /// Says what is wrong with it, if anything.
    pub fn check(&self) -> Checked {
        if self.emitters.is_empty() || self.emitters.len() > MAX_EMITTERS {
            return Err(format!("an effect needs 1 to {MAX_EMITTERS} emitters"));
        }
        within("warm_up", self.warm_up, 0.0, 30.0)?;
        let mut names = BTreeSet::new();
        for (index, emitter) in self.emitters.iter().enumerate() {
            let name = &emitter.name;
            if name.is_empty() {
                return Err(format!("emitter {} has no name", index + 1));
            }
            if !names.insert(name.as_str()) {
                return Err(format!("there are two emitters called `{name}`"));
            }
            emitter
                .check()
                .map_err(|e| format!("emitter `{name}`: {e}"))?;
        }
        for emitter in &self.emitters {
            // A chain that comes back to where it began would never end.
            let mut at = emitter;
            for _ in 0..=self.emitters.len() {
                let Some(after) = &at.after else { break };
                at = (self.emitters.iter().find(|e| e.name == after.emitter)).ok_or_else(|| {
                    format!("emitter `{}`: there is no `{}`", at.name, after.emitter)
                })?;
                if at.name == emitter.name {
                    return Err(format!("emitter `{}` comes after itself", emitter.name));
                }
                if after.when == When::Hit && at.hits.is_none() {
                    return Err(format!("emitter `{}` never hits anything", at.name));
                }
            }
        }
        Ok(())
    }
}

impl EmitterDef {
    fn check(&self) -> Checked {
        within("delay", self.delay, 0.0, 3600.0)?;
        within("seconds", self.seconds, 0.01, 3600.0)?;
        within("rate", self.rate, 0.0, 1.0e6)?;
        points("rate_over", &self.rate_over.0, |v| {
            (0.0..=1.0e3).contains(v)
        })?;
        within("per_metre", self.per_metre, 0.0, 1.0e4)?;
        if self.bursts.len() > MAX_BURSTS {
            return Err(format!("there are more than {MAX_BURSTS} bursts"));
        }
        for burst in &self.bursts {
            within("the time of a burst", burst.at, 0.0, self.seconds)?;
            span(
                "the count of a burst",
                burst.count,
                0.0,
                MAX_PARTICLES as f32,
            )?;
        }
        if !(1..=MAX_PARTICLES).contains(&self.most) {
            return Err(format!("most has to be from 1 to {MAX_PARTICLES}"));
        }
        match self.shape {
            Shape::Cone { angle, radius } => {
                within("the angle of the cone", angle, 0.0, 180.0)?;
                within("the radius of the cone", radius, 0.0, 1.0e4)?;
            }
            Shape::Sphere { radius, .. } => {
                within("the radius of the sphere", radius, 0.0, 1.0e4)?;
            }
            Shape::Box { size } => {
                for side in size {
                    within("the size of the box", side, 0.0, 1.0e4)?;
                }
            }
            Shape::Ring { radius, width } => {
                within("the radius of the ring", radius, 0.0, 1.0e4)?;
                within("the width of the ring", width, 0.0, 1.0e4)?;
            }
        }
        span("life", self.life, 0.001, 3600.0)?;
        span("speed", self.speed, -1.0e4, 1.0e4)?;
        for part in self.velocity {
            span("velocity", part, -1.0e4, 1.0e4)?;
        }
        within("inherit", self.inherit, -10.0, 10.0)?;
        within("gravity", self.gravity, -100.0, 100.0)?;
        within("drag", self.drag, 0.0, 1.0e3)?;
        within("wind", self.wind, -10.0, 10.0)?;
        if let Some(t) = self.turbulence {
            within("the speed of the turbulence", t.speed, 0.0, 1.0e3)?;
            within("the size of the turbulence", t.size, 0.01, 1.0e3)?;
            within("the drift of the turbulence", t.drift, -1.0e3, 1.0e3)?;
            if self.drag == 0.0 {
                return Err("turbulence does nothing without drag".into());
            }
        }
        if let Some(swirl) = self.swirl {
            within("the swirl", swirl.around, -1.0e3, 1.0e3)?;
            within("the pull of the swirl", swirl.inwards, -1.0e3, 1.0e3)?;
        }
        if let Some(hits) = self.hits {
            within("bounce", hits.bounce, 0.0, 1.0)?;
            within("friction", hits.friction, 0.0, 1.0)?;
            within("wear", hits.wear, 0.0, 1.0)?;
            within("the radius of a hit", hits.radius, 0.0, 10.0)?;
            if self.local {
                return Err("particles that move with their emitter cannot hit anything".into());
            }
        }
        span("size", self.size, 0.0, 1.0e3)?;
        points("size_over", &self.size_over.0, |v| {
            (0.0..=1.0e3).contains(v)
        })?;
        within("aspect", self.aspect, 0.001, 1.0e3)?;
        span("angle", self.angle, -3600.0, 3600.0)?;
        span("spin", self.spin, -3.6e4, 3.6e4)?;
        if !self.color.iter().all(color) {
            return Err("color has to be 0 or more, and its opacity at most 1".into());
        }
        points("color_over", &self.color_over.0, color)?;
        within("glow", self.glow, 0.0, 1.0e5)?;
        self.look.check()?;
        if let Some(after) = &self.after {
            span("the count of after", after.count, 0.0, 1000.0)?;
            within("the inherit of after", after.inherit, -10.0, 10.0)?;
        }
        if let Some(trail) = &self.trail {
            within("the length of the trail", trail.seconds, 0.01, 60.0)?;
            within(
                "the points of the trail",
                f32::from(trail.points),
                2.0,
                64.0,
            )?;
            points("the width of the trail", &trail.width_over.0, |v| {
                (0.0..=1.0e3).contains(v)
            })?;
            points("the colour of the trail", &trail.color_over.0, color)?;
            trail.look.check()?;
        }
        if let Some(lamp) = self.lamp {
            within("the intensity of the lamp", lamp.intensity, 0.0, 1.0e6)?;
            within("the range of the lamp", lamp.range, 0.01, 1.0e3)?;
        }
        Ok(())
    }
}

impl Look {
    fn check(&self) -> Checked {
        if self.grid.contains(&0) {
            return Err("the grid needs at least one column and one row".into());
        }
        if self.picture.is_none() && self.grid != [1, 1] {
            return Err("a grid needs a picture".into());
        }
        if let Frames::Rate(rate) = self.frames {
            within("frames", rate, 0.0, 1.0e3)?;
        }
        if let Facing::Velocity { stretch } = self.facing {
            within("stretch", stretch, 0.0, 100.0)?;
        }
        within("lit", self.lit, 0.0, 1.0)?;
        within("soft", self.soft, 0.0, 100.0)
    }
}
