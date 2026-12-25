//! Sequences as JSON. What has its usual value is left out.

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::json_form::{Fields, Form, Record, read_record, write_record};
use foundation::{json_record, json_words};
use words::Words;

use crate::curve::{Curve, Ease, Handle, Key};
use crate::def::*;

/// Value of `format` in a saved sequence.
pub const SEQUENCE_FORMAT: &str = "sequence";
/// Version that [`SequenceDef::to_json`] writes and [`SequenceDef::from_json`] reads.
pub const SEQUENCE_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 16 << 20;

json_words!(Ends, "back" => Ends::Back, "stay" => Ends::Stay, "again" => Ends::Again);

/// `[seconds, value]`, and how it goes on from there if that is not smooth: `"linear"`, `"hold"`,
/// or slope and reach of the handles before and after it.
impl Form for Key {
    fn read(value: &JsonValue) -> Result<Self, String> {
        const NEEDS: &str = "needs [seconds, value], and maybe how it goes on";
        let parts = value.as_array().ok_or(NEEDS)?;
        let (at, value, ease) = match parts {
            [at, value] => (at, value, None),
            [at, value, ease] => (at, value, Some(ease)),
            _ => return Err(NEEDS.into()),
        };
        let ease = match ease {
            None => Ease::Smooth,
            Some(JsonValue::String(word)) => match word.as_str() {
                "linear" => Ease::Linear,
                "hold" => Ease::Hold,
                _ => return Err("goes on as linear, hold or with four numbers".into()),
            },
            Some(numbers) => {
                let [a, b, c, d] = <[f32; 4]>::read(numbers)?;
                Ease::Free {
                    arrive: Handle { slope: a, reach: b },
                    leave: Handle { slope: c, reach: d },
                }
            }
        };
        Ok(Self {
            at: f32::read(at)?,
            value: f32::read(value)?,
            ease,
        })
    }

    fn write(&self) -> JsonValue {
        let ease = match self.ease {
            Ease::Smooth => None,
            Ease::Linear => Some(JsonValue::String("linear".into())),
            Ease::Hold => Some(JsonValue::String("hold".into())),
            Ease::Free { arrive, leave } => {
                Some([arrive.slope, arrive.reach, leave.slope, leave.reach].write())
            }
        };
        let own = [self.at.write(), self.value.write()];
        JsonValue::Array(own.into_iter().chain(ease).collect())
    }
}

/// Keys, one number for all the time, or `null` for no keys.
impl Form for Curve {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::Null => Ok(Self::default()),
            JsonValue::Array(_) => Vec::<Key>::read(value).map(Self),
            _ => f32::read(value).map(Self::constant),
        }
    }

    fn write(&self) -> JsonValue {
        match &*self.0 {
            [] => JsonValue::Null,
            [only] if *only == Key::new(0.0, only.value) => only.value.write(),
            keys => JsonValue::Array(keys.iter().map(Key::write).collect()),
        }
    }
}

/// The usual values are those of `Default`.
macro_rules! record {
    ($type:ident, needs { $($needed:ident)* }, may { $($key:ident)* }) => {
        impl Record for $type {
            fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
                $(f.needed(stringify!($needed), &mut self.$needed)?;)*
                $(f.field(stringify!($key), &mut self.$key, &Self::default().$key)?;)*
                Ok(())
            }
        }
        json_record!($type, $type::default());
    };
}

record!(HoldDef, needs { at to }, may { length joint });
record!(ClipDef, needs { at length clip }, may { file start speed looping blend_in blend_out });
record!(ValueDef, needs { of parts }, may {});
record!(CutDef, needs { at }, may { camera blend });
record!(SoundDef, needs { at sound }, may { event from volume length fade });
record!(MarkDef, needs { at name }, may { to always });
record!(ShotDef, needs { at length sequence }, may { start speed });

/// What is said and who says it can also be `{ "key": … }`, a text of the game's languages.
impl Record for LineDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("at", &mut self.at)?;
        f.needed("length", &mut self.length)?;
        let mut text = Words(std::mem::take(&mut self.text));
        let mut who = self.who.take().map(Words);
        f.needed("text", &mut text)?;
        f.field("who", &mut who, &None)?;
        self.text = text.0;
        self.who = who.map(|who| who.0);
        Ok(())
    }
}
json_record!(LineDef, LineDef::default());

impl Record for RoleDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let usual = Self::default();
        f.needed("name", &mut self.name)?;
        f.field("spawn", &mut self.spawn, &usual.spawn)?;
        let moves = &mut self.moves;
        f.field("position", &mut moves.position, &usual.moves.position)?;
        f.field("turn", &mut moves.turn, &usual.moves.turn)?;
        f.field("size", &mut moves.size, &usual.moves.size)?;
        f.field("holds", &mut self.holds, &usual.holds)?;
        f.field("clips", &mut self.clips, &usual.clips)?;
        f.field("values", &mut self.values, &usual.values)
    }
}
json_record!(RoleDef, RoleDef::default());

impl Record for SequenceDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let (mut format, mut version) = (SEQUENCE_FORMAT.to_owned(), SEQUENCE_VERSION);
        f.needed("format", &mut format)?;
        if format != SEQUENCE_FORMAT {
            return Err(format!("this is `{format}`, not a sequence"));
        }
        f.needed("version", &mut version)?;
        if version != SEQUENCE_VERSION {
            return Err(format!(
                "this sequence has version {version}, but only {SEQUENCE_VERSION} is known here"
            ));
        }
        let usual = Self::default();
        f.needed("length", &mut self.length)?;
        macro_rules! fields {
            ($($key:ident)+) => {
                $(f.field(stringify!($key), &mut self.$key, &usual.$key)?;)+
            };
        }
        fields!(ends roles cuts sounds marks lines shots fade fade_color bars);
        Ok(())
    }
}

impl SequenceDef {
    /// Reads and checks a sequence. Its shots are files of their own.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let options = JsonOptions::strict(MAX_FILE_BYTES, 16);
        let value = parse_json_with_options(text, options).map_err(|e| e.0)?;
        let sequence = read_record(&value, Self::default())?;
        sequence.check()?;
        Ok(sequence)
    }

    pub fn to_json(&self) -> Result<String, String> {
        self.check()?;
        to_json_pretty(&write_record(self)).map_err(|e| e.0)
    }
}
