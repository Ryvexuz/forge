//! Parts out of loose values, as scripts and files write them.

use std::collections::BTreeMap;

use crate::node::{Fit, Kind, Node, Span, State};
use crate::style::Prop;
use crate::value::Value;

/// Values by name.
pub type Values = BTreeMap<String, Value>;

/// Characters a text field takes if nobody says otherwise.
const FIELD_LIMIT: f32 = 200.0;

macro_rules! parts {
    ($($(#[$more:meta])* $variant:ident $word:literal [$($own:literal),*]),+ $(,)?) => {
        /// The kinds of parts, as they are written.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Part { $($(#[$more])* $variant),+ }

        impl Part {
            pub const ALL: &[(&'static str, Self)] = &[$(($word, Self::$variant)),+];

            pub const fn word(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }

            /// The values that only this kind has.
            pub const fn own(self) -> &'static [&'static str] {
                match self { $(Self::$variant => &[$($own),*]),+ }
            }
        }
    };
}

parts!(
    Row "row" [],
    #[default]
    Column "column" [],
    Stack "stack" [],
    Grid "grid" ["columns"],
    Scroll "scroll" ["across"],
    Label "label" [],
    Image "image" ["picture", "fit", "slices", "part"],
    Button "button" [],
    Toggle "toggle" ["on"],
    Slider "slider" ["value", "min", "max", "step"],
    Field "field" ["text", "hint", "limit", "secret"],
);

impl Part {
    pub fn named(word: &str) -> Option<Self> {
        let found = Self::ALL.iter().find(|(known, _)| *known == word);
        found.map(|(_, part)| *part)
    }

    /// Whether others can be in it.
    pub const fn holds(self) -> bool {
        matches!(
            self,
            Self::Row | Self::Column | Self::Stack | Self::Grid | Self::Scroll | Self::Button
        )
    }
}

/// Reads one value and says which one is wrong.
fn read<T>(
    values: &Values,
    name: &str,
    usual: T,
    as_what: impl Fn(&Value) -> Result<T, String>,
) -> Result<T, String> {
    let Some(value) = values.get(name) else {
        return Ok(usual);
    };
    as_what(value).map_err(|problem| format!("`{name}` {problem}"))
}

fn four(value: &Value) -> Result<[f32; 4], String> {
    let numbers = match value {
        Value::List(_) => value.numbers().ok(),
        _ => None,
    };
    numbers
        .and_then(|list| list.try_into().ok())
        .ok_or_else(|| "needs four numbers".to_owned())
}

impl Node {
    /// A part with the values that only its kind has. The pieces of a label and what is inside
    /// come later.
    pub fn make(part: Part, own: &Values) -> Result<Self, String> {
        let number = |name, usual| read(own, name, usual, Value::number);
        let flag = |name| read(own, name, false, Value::flag);
        let text = |name| read(own, name, String::new(), |v| v.text().map(str::to_owned));
        Ok(match part {
            Part::Row => Self::new(Kind::Row),
            Part::Column => Self::new(Kind::Column),
            Part::Stack => Self::new(Kind::Stack),
            Part::Button => Self::button(Vec::new()),
            Part::Label => Self::new(Kind::Text(Vec::new())),
            Part::Grid => {
                let columns = number("columns", 2.0)?;
                if !(1.0..=64.0).contains(&columns) {
                    return Err("`columns` has to be from 1 to 64".to_owned());
                }
                Self::new(Kind::Grid(columns as u16))
            }
            Part::Scroll => Self::new(Kind::Scroll {
                across: flag("across")?,
            }),
            Part::Image => {
                let fit = match (own.get("fit"), own.get("slices")) {
                    (Some(_), Some(_)) => {
                        return Err("it can have `fit` or `slices`, not both".to_owned());
                    }
                    (None, Some(_)) => Fit::Slices(read(own, "slices", [0.0; 4], four)?),
                    _ => match &*text("fit")? {
                        "" | "contain" => Fit::Contain,
                        "cover" => Fit::Cover,
                        "fill" => Fit::Fill,
                        _ => {
                            return Err("`fit` has to be one of contain, cover, fill".to_owned());
                        }
                    },
                };
                Self::new(Kind::Image {
                    asset: text("picture")?,
                    fit,
                    part: read(own, "part", [0.0, 0.0, 1.0, 1.0], four)?,
                })
            }
            Part::Toggle => Self::new(Kind::Toggle { on: flag("on")? }),
            Part::Slider => {
                let (min, max) = (number("min", 0.0)?, number("max", 1.0)?);
                if min >= max {
                    return Err("`min` has to be less than `max`".to_owned());
                }
                Self::new(Kind::Slider {
                    value: number("value", min)?.clamp(min, max),
                    min,
                    max,
                    step: number("step", 0.0)?.max(0.0),
                })
            }
            Part::Field => {
                let limit = number("limit", FIELD_LIMIT)?;
                if !(1.0..=10_000.0).contains(&limit) {
                    return Err("`limit` has to be from 1 to 10000".to_owned());
                }
                Self::new(Kind::Field {
                    text: text("text")?,
                    hint: text("hint")?,
                    limit: limit as usize,
                    secret: flag("secret")?,
                })
            }
        })
    }

    /// Everything that all parts can have, besides what they do.
    pub fn set(&mut self, part: Part, name: &str, value: &Value) -> Result<(), String> {
        let flag = || {
            value
                .flag()
                .map_err(|problem| format!("`{name}` {problem}"))
        };
        match name {
            "disabled" => self.disabled = flag()?,
            "focus" => self.focus = flag()?,
            _ => {
                let prop = Prop::parse(name, value).ok_or_else(|| {
                    let a = if part == Part::Image { "an" } else { "a" };
                    format!("{a} {} has no `{name}`", part.word())
                })??;
                if matches!(prop, Prop::Background(_)) {
                    // A colour of its own holds in every state that does not say otherwise.
                    self.no_state_colors();
                }
                self.props.push(prop);
            }
        }
        Ok(())
    }

    fn no_state_colors(&mut self) {
        for (_, props) in &mut self.states {
            props.retain(|prop| !matches!(prop, Prop::Background(_)));
        }
    }

    /// How it looks in a state, when it comes (`enter`) or when it goes (`leave`). `false` if
    /// there is no state of this name. Call this after [`Self::set`].
    pub fn set_state(&mut self, name: &str, props: Vec<Prop>) -> bool {
        match name {
            "enter" => self.enter = props,
            "leave" => self.leave = props,
            _ => {
                let state = State::ALL.iter().find(|(known, _)| *known == name);
                let Some((_, state)) = state else {
                    return false;
                };
                self.states.push((*state, props));
            }
        }
        true
    }
}

/// Whether `name` stands for looks in a state.
pub fn is_state(name: &str) -> bool {
    matches!(name, "enter" | "leave") || State::ALL.iter().any(|(known, _)| *known == name)
}

/// The looks of a state.
pub fn state_props(state: &str, values: &Values) -> Result<Vec<Prop>, String> {
    let props = values.iter().map(|(name, value)| {
        Prop::parse(name, value).ok_or_else(|| format!("`{state}` cannot have `{name}`"))?
    });
    props.collect()
}

impl Span {
    pub fn make(text: String, values: &Values) -> Result<Self, String> {
        let props =
            values.iter().map(
                |(name, value)| match Prop::parse(name, value).transpose()? {
                    Some(prop) if prop.is_about_text() => Ok(prop),
                    _ => Err(format!("a piece of a label has no `{name}`")),
                },
            );
        let props = props.collect::<Result<_, _>>()?;
        Ok(Self { text, props })
    }
}
