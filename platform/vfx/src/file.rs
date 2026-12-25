//! Effects as JSON. One description of the fields both reads and writes them, so the two cannot
//! differ. What has its usual value is left out.

use std::collections::{BTreeMap, BTreeSet};

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};

use crate::curve::{Curve, Gradient};
use crate::def::*;

/// Value of `format` in a saved effect.
pub const EFFECT_FORMAT: &str = "particle-effect";
/// Version that [`EffectDef::to_json`] writes and [`EffectDef::from_json`] reads.
pub const EFFECT_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 1 << 20;

/// A value of a field.
trait Form: Sized + PartialEq {
    fn read(value: &JsonValue) -> Result<Self, String>;
    fn write(&self) -> JsonValue;
}

/// Something with fields.
trait Record {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String>;
}

enum Fields<'a> {
    Reading {
        from: &'a BTreeMap<String, JsonValue>,
        known: BTreeSet<&'static str>,
    },
    Writing(BTreeMap<String, JsonValue>),
}

impl Fields<'_> {
    /// A field that is left out when it has the value it already has in a new record.
    fn field<T: Form>(
        &mut self,
        key: &'static str,
        value: &mut T,
        usual: &T,
    ) -> Result<(), String> {
        match self {
            Self::Reading { from, known } => {
                known.insert(key);
                if let Some(json) = from.get(key) {
                    *value = T::read(json).map_err(|e| below(key, &e))?;
                }
            }
            Self::Writing(into) => {
                if value != usual {
                    into.insert(key.into(), value.write());
                }
            }
        }
        Ok(())
    }

    fn needed<T: Form>(&mut self, key: &'static str, value: &mut T) -> Result<(), String> {
        match self {
            Self::Reading { from, known } => {
                known.insert(key);
                let json = (from.get(key)).ok_or_else(|| format!("`{key}` is missing"))?;
                *value = T::read(json).map_err(|e| below(key, &e))?;
            }
            Self::Writing(into) => {
                into.insert(key.into(), value.write());
            }
        }
        Ok(())
    }
}

/// `a: b: what is wrong` reads worse than `a.b: what is wrong`.
fn below(key: &str, error: &str) -> String {
    match error.starts_with('`') {
        true => format!("`{key}.{}", &error[1..]),
        false => format!("`{key}`: {error}"),
    }
}

fn read_record<T: Record>(value: &JsonValue, mut new: T) -> Result<T, String> {
    let from = value.as_object().ok_or("needs { }")?;
    let mut fields = Fields::Reading {
        from,
        known: BTreeSet::new(),
    };
    new.fields(&mut fields)?;
    if let Fields::Reading { known, .. } = fields
        && let Some(key) = from.keys().find(|key| !known.contains(key.as_str()))
    {
        return Err(format!("there is no field called `{key}`"));
    }
    Ok(new)
}

fn write_record<T: Record + Clone>(record: &T) -> JsonValue {
    let mut fields = Fields::Writing(BTreeMap::new());
    let written = record.clone().fields(&mut fields);
    debug_assert!(written.is_ok(), "writing does not fail");
    match fields {
        Fields::Writing(map) => JsonValue::Object(map),
        Fields::Reading { .. } => JsonValue::Null,
    }
}

macro_rules! record {
    ($type:ty, $new:expr) => {
        impl Form for $type {
            fn read(value: &JsonValue) -> Result<Self, String> {
                read_record(value, $new)
            }
            fn write(&self) -> JsonValue {
                write_record(self)
            }
        }
    };
}

impl Form for f32 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let number = value.as_f64().ok_or("needs a number")? as f32;
        if number.is_finite() {
            return Ok(number);
        }
        Err("the number is too large".into())
    }
    fn write(&self) -> JsonValue {
        if self.fract() == 0.0 && self.abs() < 1.0e6 {
            return JsonValue::Int(*self as i64);
        }
        // The shortest text for the number, not all the digits of its nearest f64.
        JsonValue::Float(self.to_string().parse().unwrap_or(f64::from(*self)))
    }
}

impl Form for bool {
    fn read(value: &JsonValue) -> Result<Self, String> {
        value.as_bool().ok_or_else(|| "needs true or false".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Bool(*self)
    }
}

impl Form for u32 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        value.as_u32().ok_or_else(|| "needs a whole number".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Int(i64::from(*self))
    }
}

impl Form for u8 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        (value.as_u32().and_then(|v| v.try_into().ok()))
            .ok_or_else(|| "needs a whole number up to 255".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Int(i64::from(*self))
    }
}

impl Form for String {
    fn read(value: &JsonValue) -> Result<Self, String> {
        (value.as_str().map(str::to_owned)).ok_or_else(|| "needs text".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::String(self.clone())
    }
}

impl<T: Form> Form for Option<T> {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::Null => Ok(None),
            value => T::read(value).map(Some),
        }
    }
    fn write(&self) -> JsonValue {
        self.as_ref().map_or(JsonValue::Null, T::write)
    }
}

fn list(value: &JsonValue) -> Result<&[JsonValue], String> {
    value.as_array().ok_or_else(|| "needs [ ]".into())
}

impl<T: Form> Form for Vec<T> {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let items = list(value)?.iter().enumerate();
        items
            .map(|(at, item)| T::read(item).map_err(|e| format!("number {}: {e}", at + 1)))
            .collect()
    }
    fn write(&self) -> JsonValue {
        JsonValue::Array(self.iter().map(T::write).collect())
    }
}

impl<T: Form, const N: usize> Form for [T; N] {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let items = Vec::<T>::read(value)?;
        let count = items.len();
        (items.try_into()).map_err(|_| format!("needs {N} values, but has {count}"))
    }
    fn write(&self) -> JsonValue {
        JsonValue::Array(self.iter().map(T::write).collect())
    }
}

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
}

macro_rules! words {
    ($type:ty, $($word:literal => $value:path),+) => {
        impl Form for $type {
            fn read(value: &JsonValue) -> Result<Self, String> {
                match value.as_str() {
                    $(Some($word) => Ok($value),)+
                    _ => Err(concat!("needs one of", $(" ", $word),+).into()),
                }
            }
            fn write(&self) -> JsonValue {
                JsonValue::String(match self { $($value => $word,)+ }.into())
            }
        }
    };
}

words!(Blend, "alpha" => Blend::Alpha, "add" => Blend::Add, "premultiplied" => Blend::Premultiplied);
words!(When, "ended" => When::Ended, "hit" => When::Hit);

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
}

/// A record whose first field says which of several it is.
fn kind(value: &JsonValue) -> Result<&str, String> {
    let kind = value.as_object().ok_or("needs { }")?.get("kind");
    (kind.ok_or("`kind` is missing")?.as_str()).ok_or_else(|| "`kind`: needs text".into())
}

macro_rules! kinds {
    ($type:ident, $($word:literal => $variant:ident {
        $($key:ident: $usual:expr),*
    }),+) => {
        impl Record for $type {
            fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
                match self {
                    $($type::$variant { $($key),* } => {
                        f.needed("kind", &mut String::from($word))?;
                        $(f.field(stringify!($key), $key, &$usual)?;)*
                    })+
                }
                Ok(())
            }
        }
        impl Form for $type {
            fn read(value: &JsonValue) -> Result<Self, String> {
                match kind(value)? {
                    $($word => read_record(value, $type::$variant { $($key: $usual),* }),)+
                    _ => Err(concat!("`kind`: needs one of", $(" ", $word),+).into()),
                }
            }
            fn write(&self) -> JsonValue {
                write_record(self)
            }
        }
    };
}

kinds!(Shape,
    "cone" => Cone { angle: 15.0, radius: 0.0 },
    "sphere" => Sphere { radius: 0.0, shell: false },
    "box" => Box { size: [1.0; 3] },
    "ring" => Ring { radius: 1.0, width: 0.0 });
kinds!(Facing,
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
record!(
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
record!(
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
record!(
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
record!(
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
record!(Hits, HITS);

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
record!(Look, Look::default());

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
record!(Trail, trail());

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
record!(Lamp, LAMP);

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
record!(EmitterDef, EmitterDef::new(""));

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
}
