//! Minds as JSON. Every node says with `do` what it does, and has the fields of that beside its own.

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::json_form::{Fields, Form, Record, Types, read_record, write_record};
use foundation::vec::Vec3;
use foundation::{json_record, json_words};

use crate::def::{Again, Does, Goal, Join, MindDef, NodeDef, Score, Service, Shape, Turns, Value};
use crate::spots::SpotsDef;
use crate::test::Measure;

/// Value of `format` in a saved mind.
pub const MIND_FORMAT: &str = "mind";
/// Version that [`MindDef::to_json`] writes and [`MindDef::from_json`] reads.
pub const MIND_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 4 << 20;

fn point(value: &JsonValue) -> Result<Vec3, String> {
    <[f32; 3]>::read(value).map(Vec3::from_array)
}

impl Form for Value {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::Bool(value) => Ok(Self::Bool(*value)),
            JsonValue::String(value) => Ok(Self::Text(value.clone())),
            JsonValue::Array(_) => point(value).map(Self::Point),
            _ => (value
                .as_f64()
                .filter(|number| number.is_finite())
                .map(Self::Number))
            .ok_or_else(|| "needs true, false, a number, text or [x, y, z]".into()),
        }
    }
    fn write(&self) -> JsonValue {
        match self {
            Self::Bool(value) => JsonValue::Bool(*value),
            Self::Number(value) if value.fract() == 0.0 && value.abs() < 1.0e15 => {
                JsonValue::Int(*value as i64)
            }
            Self::Number(value) => JsonValue::Float(*value),
            Self::Text(value) => JsonValue::String(value.clone()),
            Self::Point(value) => value.to_array().write(),
            // `check` does not let one into a file: nobody knows its number beforehand.
            Self::Entity(_) => JsonValue::Null,
        }
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("A list is a place: { x, y, z }.", |_| {
            "boolean | number | string | { number }".to_owned()
        })
    }
}

impl Form for Goal {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::String(key) => Ok(Self::Key(key.clone())),
            JsonValue::Array(_) => point(value).map(Self::Point),
            _ => Err("needs a name or [x, y, z]".into()),
        }
    }
    fn write(&self) -> JsonValue {
        match self {
            Self::Key(key) => JsonValue::String(key.clone()),
            Self::Point(at) => at.to_array().write(),
        }
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>(
            "A name of what the mind knows, or a place: { x, y, z }.",
            |_| "string | { number }".to_owned(),
        )
    }
}

json_words!(Turns, "as it is" => Turns::AsItIs, "inverted" => Turns::Inverted,
    "success" => Turns::Success, "failure" => Turns::Failure);
json_words!(Join, "all" => Join::All, "any" => Join::Any, "main" => Join::Main);
json_words!(Shape, "straight" => Shape::Straight, "late" => Shape::Late,
    "early" => Shape::Early, "soft" => Shape::Soft);

impl Form for Again {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match (value.as_str(), value.as_u32()) {
            (Some("always"), _) => Ok(Self::Always),
            (Some("until it fails"), _) => Ok(Self::UntilItFails),
            (Some("until it succeeds"), _) => Ok(Self::UntilItSucceeds),
            (_, Some(1)) => Ok(Self::Once),
            (_, Some(times)) if times > 1 => Ok(Self::Times(times)),
            _ => Err(
                "needs a number from 1, `always`, `until it fails` or `until it succeeds`".into(),
            ),
        }
    }
    fn write(&self) -> JsonValue {
        let word = match self {
            Self::Once => return JsonValue::Int(1),
            Self::Times(times) => return JsonValue::Int(i64::from(*times)),
            Self::Always => "always",
            Self::UntilItFails => "until it fails",
            Self::UntilItSucceeds => "until it succeeds",
        };
        JsonValue::String(word.into())
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("How often, from 1.", |_| {
            "number | \"always\" | \"until it fails\" | \"until it succeeds\"".to_owned()
        })
    }
}

impl Record for Service {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("task", &mut self.task)?;
        f.field("every", &mut self.every, &0.5)
    }
}
json_record!(
    Service,
    Service {
        every: 0.5,
        task: String::new()
    }
);

impl Record for Score {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("of", &mut self.of)?;
        f.field("from", &mut self.from, &0.0)?;
        f.field("to", &mut self.to, &1.0)?;
        f.field("shape", &mut self.shape, &Shape::Straight)
    }
}
json_record!(
    Score,
    Score {
        of: Measure::Key(String::new()),
        from: 0.0,
        to: 1.0,
        shape: Shape::Straight,
    }
);

impl Record for SpotsDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let usual = Self::default();
        f.field("around", &mut self.around, &usual.around)?;
        f.field("within", &mut self.within, &usual.within)?;
        f.field("hidden_from", &mut self.hidden_from, &None)?;
        f.field("seeing", &mut self.seeing, &None)?;
        f.field("near", &mut self.near, &None)?;
        f.field("away_from", &mut self.away_from, &None)?;
        f.field("apart", &mut self.apart, &usual.apart)?;
        f.field("tries", &mut self.tries, &usual.tries)
    }
}

impl Record for NodeDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("do", &mut self.does.word().to_owned())?;
        f.field("name", &mut self.name, &String::new())?;
        f.field("when", &mut self.when, &Vec::new())?;
        f.field("keep", &mut self.keep, &false)?;
        f.field("chance", &mut self.chance, &1.0)?;
        f.field("cooldown", &mut self.cooldown, &0.0)?;
        f.field("limit", &mut self.limit, &0.0)?;
        f.field("again", &mut self.again, &Again::Once)?;
        f.field("counts", &mut self.counts, &Turns::AsItIs)?;
        f.field("during", &mut self.during, &Vec::new())?;
        match &mut self.does {
            Does::First { children } | Does::All { children } => {
                f.field("children", children, &Vec::new())
            }
            Does::Random { children, weights } => {
                f.field("weights", weights, &Vec::new())?;
                f.field("children", children, &Vec::new())
            }
            Does::Best {
                children,
                scores,
                loyal,
            } => {
                f.field("loyal", loyal, &0.1)?;
                f.field("scores", scores, &Vec::new())?;
                f.field("children", children, &Vec::new())
            }
            Does::Together { children, until } => {
                f.field("until", until, &Join::All)?;
                f.field("children", children, &Vec::new())
            }
            Does::Mind { file } => f.needed("file", file),
            Does::Wait { seconds, spread } => {
                f.field("seconds", seconds, &1.0)?;
                f.field("spread", spread, &0.0)
            }
            Does::Go {
                to,
                near,
                speed,
                away,
            } => {
                f.needed("to", to)?;
                f.field("near", near, &0.5)?;
                f.field("speed", speed, &None)?;
                f.field("away", away, &0.0)
            }
            Does::Face { to, within, speed } => {
                f.needed("to", to)?;
                f.field("within", within, &5.0)?;
                f.field("speed", speed, &360.0)
            }
            Does::Animate { name, value } => {
                f.needed("parameter", name)?;
                f.field("value", value, &None)
            }
            Does::Play { clip, blend } => {
                f.needed("clip", clip)?;
                f.field("blend", blend, &0.15)
            }
            Does::Sound { sound } => f.needed("sound", sound),
            Does::Set { key, value } => {
                f.needed("key", key)?;
                f.field("value", value, &None)
            }
            Does::Tell { event, value, to } => {
                f.needed("event", event)?;
                f.field("value", value, &None)?;
                f.field("to", to, &None)
            }
            Does::Task { task, with } => {
                f.needed("task", task)?;
                f.field("with", with, &None)
            }
            Does::Find { key, spots } => {
                f.needed("key", key)?;
                spots.fields(f)
            }
            Does::Nothing => Ok(()),
        }
    }
}

impl Form for NodeDef {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let word = value.as_object().ok_or("needs { }")?.get("do");
        let word = word.ok_or("`do` is missing")?.as_str().unwrap_or("");
        let does = Does::usual(word)
            .ok_or_else(|| format!("`do`: `{word}` is none of {}", Does::WORDS.join(" ")))?;
        read_record(value, Self::new(does))
    }
    fn write(&self) -> JsonValue {
        write_record(self)
    }
    fn describe(types: &mut Types) -> String {
        let all = Does::WORDS.into_iter();
        types.kinds(
            "do",
            all.filter_map(|word| Some((word, Self::new(Does::usual(word)?)))),
        )
    }
}

impl Record for MindDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("format", &mut String::from(MIND_FORMAT))?;
        f.needed("version", &mut { MIND_VERSION })?;
        f.needed("root", &mut self.root)
    }
}
json_record!(MindDef, MindDef::default());

impl Default for MindDef {
    fn default() -> Self {
        Self {
            root: NodeDef::new(Does::First {
                children: Vec::new(),
            }),
        }
    }
}

impl MindDef {
    /// Reads and checks a file.
    pub fn from_json(text: &str) -> Result<Self, String> {
        if text.len() > MAX_FILE_BYTES {
            return Err(format!("is larger than {MAX_FILE_BYTES} bytes"));
        }
        let value = parse_json_with_options(text, JsonOptions::default())
            .map_err(|error| error.to_string())?;
        let head = value.as_object().ok_or("needs { }")?;
        if head.get("format").and_then(JsonValue::as_str) != Some(MIND_FORMAT) {
            return Err(format!("`format`: needs \"{MIND_FORMAT}\""));
        }
        let version = head.get("version").and_then(JsonValue::as_u32);
        if version != Some(MIND_VERSION) {
            return Err(format!("`version`: needs {MIND_VERSION}"));
        }
        let mut def = Self::read(&value)?;
        def.give_ids();
        def.check()?;
        Ok(def)
    }

    /// Only fails for numbers that are none.
    pub fn to_json(&self) -> Result<String, String> {
        to_json_pretty(&self.write()).map_err(|error| error.0)
    }

    /// What such a file can say, for scripts and for people.
    pub fn describe() -> String {
        foundation::json_form::describe(Self::default())
    }
}
