//! Sequences as JSON. What has its usual value is left out.

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::json_form::{Fields, Form, Record, Types, read_record, write_record};
use foundation::{json_record, json_words};
use words::Words;

use crate::curve::{Curve, Ease, Handle, Key, Past, Then};
use crate::def::*;

/// Value of `format` in a saved sequence.
pub const SEQUENCE_FORMAT: &str = "sequence";
/// Version that [`SequenceDef::to_json`] writes and [`SequenceDef::from_json`] reads.
pub const SEQUENCE_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 16 << 20;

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

json_words!(RoleTrack, "all" => RoleTrack::All, "position" => RoleTrack::Position,
    "turn" => RoleTrack::Turn, "size" => RoleTrack::Size, "holds" => RoleTrack::Holds,
    "clips" => RoleTrack::Clips);
json_words!(Track, "cuts" => Track::Cuts, "shots" => Track::Shots, "sounds" => Track::Sounds,
    "marks" => Track::Marks, "lines" => Track::Lines, "fade" => Track::Fade,
    "bars" => Track::Bars);
json_words!(Past, "stay" => Past::Stay, "on" => Past::On, "again" => Past::Again,
    "further" => Past::Further, "mirror" => Past::Mirror);
json_words!(Fill, "nothing" => Fill::Nothing, "stay" => Fill::Stay, "on" => Fill::On);
json_words!(Blend, "soft" => Blend::Soft, "even" => Blend::Even, "early" => Blend::Early,
    "late" => Blend::Late);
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
            Some(word @ JsonValue::String(_)) => then(word)?.into(),
            Some(JsonValue::Array(parts)) if parts.len() == 3 => Ease::Into {
                arrive: Handle {
                    slope: f32::read(&parts[0])?,
                    reach: f32::read(&parts[1])?,
                },
                then: then(&parts[2])?,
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
            Ease::Linear => Some(JsonValue::String(word(Then::Linear).into())),
            Ease::Hold => Some(JsonValue::String(word(Then::Hold).into())),
            Ease::Into { arrive, then } => Some(JsonValue::Array(vec![
                arrive.slope.write(),
                arrive.reach.write(),
                JsonValue::String(word(then).into()),
            ])),
            Ease::Free { arrive, leave } => {
                Some([arrive.slope, arrive.reach, leave.slope, leave.reach].write())
            }
        };
        let own = [self.at.write(), self.value.write()];
        JsonValue::Array(own.into_iter().chain(ease).collect())
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("{ seconds, value }, and after them \"linear\", \"hold\" or { slope, reach, slope, reach } of the \
             handles before and after it if it does not go on smoothly.", |_| "{ any }".to_owned())
    }
}

fn then(value: &JsonValue) -> Result<Then, String> {
    let mut all = [Then::Linear, Then::Hold].into_iter();
    all.find(|then| matches!(value, JsonValue::String(text) if text == word(*then)))
        .ok_or_else(|| "goes on as linear, hold or with four numbers".to_owned())
}

const fn word(then: Then) -> &'static str {
    match then {
        Then::Linear => "linear",
        Then::Hold => "hold",
    }
}

/// Keys that do not end where they end.
#[derive(Clone, Default, PartialEq)]
struct Longer {
    keys: Vec<Key>,
    before: Past,
    after: Past,
}
record!(Longer, needs { keys }, may { before after });

/// Keys, one number for all the time, or `null` for no keys. With what is before and after the keys
/// if that is not the usual.
impl Form for Curve {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::Null => Ok(Self::default()),
            JsonValue::Array(_) => Vec::<Key>::read(value).map(Self::new),
            JsonValue::Object(_) => Longer::read(value).map(|l| Self(l.keys, [l.before, l.after])),
            _ => f32::read(value).map(Self::constant),
        }
    }

    fn write(&self) -> JsonValue {
        if self.1 != [Past::Stay; 2] {
            let [before, after] = self.1;
            let keys = self.0.clone();
            return Longer {
                keys,
                before,
                after,
            }
            .write();
        }
        match &*self.0 {
            [] => JsonValue::Null,
            [only] if *only == Key::new(0.0, only.value) => only.value.write(),
            keys => JsonValue::Array(keys.iter().map(Key::write).collect()),
        }
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("Keys, or one number for all the time.", |types| {
            format!(
                "number | {{ {0} }} | {1}",
                Key::describe(types),
                Longer::describe(types)
            )
        })
    }
}

record!(HoldDef, needs { at to }, may { length joint });
record!(ClipDef, needs { at length clip }, may { file start speed looping blend_in blend_out
    blend before after });
record!(ValueDef, needs { of parts }, may { off locked });
record!(CutDef, needs { at }, may { camera blend });
record!(SoundDef, needs { at sound }, may { event from start volume length fade });
record!(MarkDef, needs { at name }, may { to always });
record!(NoteDef, needs { at text }, may { color });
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
        f.field("values", &mut self.values, &usual.values)?;
        f.field("off", &mut self.off, &usual.off)?;
        f.field("locked", &mut self.locked, &usual.locked)?;
        f.field("folder", &mut self.folder, &usual.folder)?;
        f.field("color", &mut self.color, &usual.color)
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
        fields!(frames ends roles cuts sounds marks lines shots fade fade_color bars);
        fields!(off locked notes);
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

    /// What such a file can say, for scripts and for people.
    pub fn describe() -> String {
        foundation::json_form::describe(Self::default())
    }
}
