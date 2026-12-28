//! Effects as JSON. What has its usual value is left out.

use std::collections::BTreeSet;

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::json_form::{Fields, Form, Record, Types, list, read_record, write_record};
use foundation::{json_kinds, json_record, json_words};

use crate::curve::{Curve, Gradient};
use crate::def::*;

/// Value of `format` in a saved effect.
pub const EFFECT_FORMAT: &str = "particle-effect";
/// Version that [`EffectDef::to_json`] writes and [`EffectDef::from_json`] reads.
pub const EFFECT_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 1 << 20;

/// One number, or the lowest and the highest.
impl Form for Span {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::Array(_) => <[f32; 2]>::read(value).map(|[a, b]| Self(a, b)),
            _ => f32::read(value).map(Self::just),
        }
    }
    fn write(&self) -> JsonValue {
        match self.0 == self.1 {
            true => self.0.write(),
            false => [self.0, self.1].write(),
        }
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("One number, or the least and the most.", |_| {
            "number | { number }".to_owned()
        })
    }
}

/// One number, or points of `[when, value]`.
impl Form for Curve {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::Array(_) => {
                let points = Vec::<[f32; 2]>::read(value)?;
                Ok(Self(points.into_iter().map(|[at, v]| (at, v)).collect()))
            }
            _ => f32::read(value).map(Self::constant),
        }
    }
    fn write(&self) -> JsonValue {
        match &*self.0 {
            [(0.0, only)] => only.write(),
            points => JsonValue::Array(points.iter().map(|&(at, v)| [at, v].write()).collect()),
        }
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>(
            "One number, or points of { when, value } with `when` from 0 to 1.",
            |_| "number | { { number } }".to_owned(),
        )
    }
}

/// Points of `[when, red, green, blue, opacity]`.
impl Form for Gradient {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let points = Vec::<[f32; 5]>::read(value)?;
        let points = points
            .into_iter()
            .map(|[at, r, g, b, a]| (at, [r, g, b, a]));
        Ok(Self(points.collect()))
    }
    fn write(&self) -> JsonValue {
        let points = self
            .0
            .iter()
            .map(|&(at, [r, g, b, a])| [at, r, g, b, a].write());
        JsonValue::Array(points.collect())
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>(
            "Points of { when, red, green, blue, opacity } with `when` from 0 to 1.",
            |_| "{ { number } }".to_owned(),
        )
    }
}

/// One colour, or two to mix.
#[derive(Clone, Copy, PartialEq)]
struct Colors([[f32; 4]; 2]);

impl Form for Colors {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match list(value)?.first() {
            Some(JsonValue::Array(_)) => <[[f32; 4]; 2]>::read(value).map(Self),
            _ => <[f32; 4]>::read(value).map(|color| Self([color; 2])),
        }
    }
    fn write(&self) -> JsonValue {
        match self.0[0] == self.0[1] {
            true => self.0[0].write(),
            false => self.0.write(),
        }
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>(
            "{ red, green, blue, opacity }, or two of these to mix.",
            |_| "{ number } | { { number } }".to_owned(),
        )
    }
}

json_words!(Blend, "alpha" => Blend::Alpha, "add" => Blend::Add, "premultiplied" => Blend::Premultiplied);
json_words!(When, "ended" => When::Ended, "hit" => When::Hit);

/// `"life"`, `"any"` or images per second.
impl Form for Frames {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::String(word) if word == "life" => Ok(Self::Life),
            JsonValue::String(word) if word == "any" => Ok(Self::Any),
            JsonValue::String(_) => Err("needs life, any or images per second".into()),
            _ => f32::read(value).map(Self::Rate),
        }
    }
    fn write(&self) -> JsonValue {
        match self {
            Self::Life => JsonValue::String("life".into()),
            Self::Any => JsonValue::String("any".into()),
            Self::Rate(rate) => rate.write(),
        }
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>(
            "Once in its life, any one of them, or pictures per second.",
            |_| "\"life\" | \"any\" | number".to_owned(),
        )
    }
}

json_kinds!(Shape,
    "cone" => Cone { angle: 15.0, radius: 0.0 },
    "sphere" => Sphere { radius: 0.0, shell: false },
    "box" => Box { size: [1.0; 3] },
    "ring" => Ring { radius: 1.0, width: 0.0 });
json_kinds!(Facing,
    "camera" => Camera {},
    "upright" => Upright { foot: 0.5 },
    "velocity" => Velocity { stretch: 0.0 },
    "flat" => Flat {});

impl Record for After {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("emitter", &mut self.emitter)?;
        f.needed("when", &mut self.when)?;
        f.field("count", &mut self.count, &Span::just(1.0))?;
        f.field("inherit", &mut self.inherit, &0.0)
    }
}
json_record!(
    After,
    After {
        emitter: String::new(),
        when: When::Ended,
        count: Span::just(1.0),
        inherit: 0.0,
    }
);

impl Record for Burst {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.field("at", &mut self.at, &0.0)?;
        f.needed("count", &mut self.count)
    }
}
json_record!(
    Burst,
    Burst {
        at: 0.0,
        count: Span::default()
    }
);

impl Record for Turbulence {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("speed", &mut self.speed)?;
        f.field("size", &mut self.size, &1.0)?;
        f.field("drift", &mut self.drift, &0.0)
    }
}
json_record!(
    Turbulence,
    Turbulence {
        speed: 0.0,
        size: 1.0,
        drift: 0.0
    }
);

impl Record for Swirl {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.field("around", &mut self.around, &0.0)?;
        f.field("inwards", &mut self.inwards, &0.0)
    }
}
json_record!(
    Swirl,
    Swirl {
        around: 0.0,
        inwards: 0.0
    }
);

const HITS: Hits = Hits {
    bounce: 0.3,
    friction: 0.2,
    wear: 0.0,
    radius: 0.5,
};

impl Record for Hits {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.field("bounce", &mut self.bounce, &HITS.bounce)?;
        f.field("friction", &mut self.friction, &HITS.friction)?;
        f.field("wear", &mut self.wear, &HITS.wear)?;
        f.field("radius", &mut self.radius, &HITS.radius)
    }
}
json_record!(Hits, HITS);

impl Record for Look {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let usual = Look::default();
        f.field("picture", &mut self.picture, &usual.picture)?;
        f.field("grid", &mut self.grid, &usual.grid)?;
        f.field("frames", &mut self.frames, &usual.frames)?;
        f.field("blend", &mut self.blend, &usual.blend)?;
        f.field("facing", &mut self.facing, &usual.facing)?;
        f.field("lit", &mut self.lit, &usual.lit)?;
        f.field("soft", &mut self.soft, &usual.soft)?;
        f.field("shadows", &mut self.shadows, &usual.shadows)
    }
}
json_record!(Look, Look::default());

fn trail() -> Trail {
    Trail {
        seconds: 0.5,
        points: 12,
        width_over: Curve(vec![(0.0, 1.0), (1.0, 0.0)]),
        color_over: Gradient(vec![(0.0, [1.0; 4]), (1.0, [1.0, 1.0, 1.0, 0.0])]),
        look: Look::default(),
        alone: false,
    }
}

impl Record for Trail {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let usual = trail();
        f.field("seconds", &mut self.seconds, &usual.seconds)?;
        f.field("points", &mut self.points, &usual.points)?;
        f.field("width_over", &mut self.width_over, &usual.width_over)?;
        f.field("color_over", &mut self.color_over, &usual.color_over)?;
        f.field("look", &mut self.look, &usual.look)?;
        f.field("alone", &mut self.alone, &usual.alone)
    }
}
json_record!(Trail, trail());

const LAMP: Lamp = Lamp {
    intensity: 1.0,
    range: 3.0,
    most: 4,
};

impl Record for Lamp {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.field("intensity", &mut self.intensity, &LAMP.intensity)?;
        f.field("range", &mut self.range, &LAMP.range)?;
        f.field("most", &mut self.most, &LAMP.most)
    }
}
json_record!(Lamp, LAMP);

impl Record for EmitterDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let usual = Self::new("");
        macro_rules! fields {
            ($($key:ident)+) => {
                $(f.field(stringify!($key), &mut self.$key, &usual.$key)?;)+
            };
        }
        f.needed("name", &mut self.name)?;
        fields!(after delay seconds looping rate rate_over per_metre bursts most
            shape local life speed velocity inherit
            gravity drag wind turbulence swirl hits
            size size_over aspect angle spin);
        let mut color = Colors(self.color);
        f.field("color", &mut color, &Colors(usual.color))?;
        self.color = color.0;
        fields!(color_over glow look trail lamp);
        Ok(())
    }
}
json_record!(EmitterDef, EmitterDef::new(""));

impl Record for EffectDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let (mut format, mut version) = (EFFECT_FORMAT.to_owned(), EFFECT_VERSION);
        f.needed("format", &mut format)?;
        if format != EFFECT_FORMAT {
            return Err(format!("this is `{format}`, not an effect"));
        }
        f.needed("version", &mut version)?;
        if version != EFFECT_VERSION {
            return Err(format!(
                "this effect has version {version}, but only {EFFECT_VERSION} is known here"
            ));
        }
        f.field("warm_up", &mut self.warm_up, &0.0)?;
        f.needed("emitters", &mut self.emitters)
    }
}

impl EffectDef {
    /// Reads and checks an effect.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let options = JsonOptions::strict(MAX_FILE_BYTES, 16);
        let value = parse_json_with_options(text, options).map_err(|e| e.0)?;
        let effect = read_record(&value, Self::default())?;
        effect.check()?;
        Ok(effect)
    }

    pub fn to_json(&self) -> Result<String, String> {
        self.check()?;
        to_json_pretty(&write_record(self)).map_err(|e| e.0)
    }

    /// The pictures it needs.
    pub fn pictures(&self) -> BTreeSet<&str> {
        self.looks()
            .filter_map(|look| look.picture.as_deref())
            .collect()
    }

    pub fn looks(&self) -> impl Iterator<Item = &Look> {
        (self.emitters.iter())
            .flat_map(|e| [Some(&e.look), e.trail.as_ref().map(|t| &t.look)])
            .flatten()
    }

    /// What such a file can say, for scripts and for people.
    pub fn describe() -> String {
        foundation::json_form::describe(Self::default())
    }
}
