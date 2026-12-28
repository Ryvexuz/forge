//! One table of everything that a program can be asked to do.
//!
//! Buttons, menus, keys, scripts and agents all call the same commands, by name and with the same
//! inputs. A [`CommandDesc`] says what a command is called, what it takes and what it answers, as
//! data: menus, completion, documentation and the lists that agents ask for are made from it.
//!
//! The name of a command is a promise. A command that changes in a way that old callers would notice
//! gets the next version. Whoever writes `object.create@1` gets that version or an error, and never
//! something else.

use crate::desc::{FieldDesc, Kind, Reflect, TypeDesc};
use crate::ident_case::{Case, convert};
use crate::macros::Field;
use crate::value::Value;
use foundation::json::{JsonValue, parse_json, to_json_compact};
use std::collections::BTreeMap;
use std::fmt;

/// A value as scripts and messages have it, before anybody looked at what it should be.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Loose {
    /// Nothing, as if it had not been written at all.
    #[default]
    None,
    Bool(bool),
    Number(f64),
    Text(String),
    List(Vec<Loose>),
    Map(BTreeMap<String, Loose>),
}

impl Loose {
    fn is(&self) -> &'static str {
        match self {
            Self::None => "nothing",
            Self::Bool(_) => "true or false",
            Self::Number(_) => "a number",
            Self::Text(_) => "a text",
            Self::List(_) => "a list",
            Self::Map(_) => "a table with names",
        }
    }

    /// One line of JSON. Nothing is `null`, and so are numbers that JSON cannot hold.
    pub fn to_json(&self) -> String {
        to_json_compact(&self.json()).unwrap_or_else(|_| "null".to_owned())
    }

    pub fn json(&self) -> JsonValue {
        match self {
            Self::None => JsonValue::Null,
            Self::Bool(value) => JsonValue::Bool(*value),
            Self::Number(value) if !value.is_finite() => JsonValue::Null,
            // Without a point, as people write whole numbers.
            Self::Number(value) if value.fract() == 0.0 && value.abs() <= EXACT => {
                JsonValue::Int(*value as i64)
            }
            Self::Number(value) => JsonValue::Float(*value),
            Self::Text(text) => JsonValue::String(text.clone()),
            Self::List(items) => JsonValue::Array(items.iter().map(Self::json).collect()),
            Self::Map(map) => {
                let items = map.iter().map(|(name, item)| (name.clone(), item.json()));
                JsonValue::Object(items.collect())
            }
        }
    }

    pub fn from_json(json: &JsonValue) -> Self {
        match json {
            JsonValue::Null => Self::None,
            JsonValue::Bool(value) => Self::Bool(*value),
            JsonValue::Int(value) => Self::Number(*value as f64),
            JsonValue::Float(value) => Self::Number(*value),
            JsonValue::String(text) => Self::Text(text.clone()),
            JsonValue::Array(items) => Self::List(items.iter().map(Self::from_json).collect()),
            JsonValue::Object(map) => {
                let items = map.iter();
                Self::Map(
                    items
                        .map(|(name, item)| (name.clone(), Self::from_json(item)))
                        .collect(),
                )
            }
        }
    }

    /// The value under a name, in a table with names.
    pub fn get(&self, name: &str) -> Option<&Loose> {
        match self {
            Self::Map(map) => map.get(name),
            _ => None,
        }
    }

    pub fn number(&self) -> Option<f64> {
        match self {
            Self::Number(number) => Some(*number),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn list(&self) -> Option<&[Loose]> {
        match self {
            Self::List(list) => Some(list),
            _ => None,
        }
    }
}

/// Whether a script can write a name as it is.
fn is_word(name: &str) -> bool {
    const TAKEN: &str = "and break do else elseif end false for function if in local nil not or \
                         repeat return then true until while";
    let letters = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let first = |c: char| c.is_ascii_alphabetic() || c == '_';
    name.starts_with(first)
        && name.chars().all(letters)
        && !TAKEN.split(' ').any(|word| word == name)
}

/// As Luau writes it.
impl fmt::Display for Loose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("nil"),
            Self::Bool(value) => write!(f, "{value}"),
            Self::Number(value) => write!(f, "{value}"),
            Self::Text(text) => write!(f, "{text:?}"),
            Self::List(items) => {
                f.write_str("{")?;
                for (i, item) in items.iter().enumerate() {
                    write!(f, "{}{item}", if i > 0 { ", " } else { "" })?;
                }
                f.write_str("}")
            }
            Self::Map(map) => {
                f.write_str("{")?;
                for (i, (name, item)) in map.iter().enumerate() {
                    f.write_str(if i > 0 { ", " } else { " " })?;
                    match is_word(name) {
                        true => write!(f, "{name} = {item}")?,
                        false => write!(f, "[{name:?}] = {item}")?,
                    }
                }
                f.write_str(if map.is_empty() { "}" } else { " }" })
            }
        }
    }
}

/// One command with its inputs.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub name: String,
    pub inputs: Loose,
}

impl Call {
    pub fn new(name: &str, inputs: impl Into<Loose>) -> Self {
        Self {
            name: name.to_owned(),
            inputs: inputs.into(),
        }
    }
}

/// As a script writes it.
impl fmt::Display for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inputs {
            Loose::None => write!(f, "{}()", self.name),
            inputs => write!(f, "{}({inputs})", self.name),
        }
    }
}

impl From<bool> for Loose {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<f64> for Loose {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<&str> for Loose {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl<const N: usize> From<[f64; N]> for Loose {
    fn from(values: [f64; N]) -> Self {
        Self::List(values.map(Self::Number).into())
    }
}

/// A table with names.
impl<const N: usize> From<[(&str, Loose); N]> for Loose {
    fn from(values: [(&str, Loose); N]) -> Self {
        Self::Map(values.map(|(name, value)| (name.to_owned(), value)).into())
    }
}

/// An input or an answer that can be anything, such as a piece of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Anything(pub Loose);

impl Field for Anything {
    fn kind() -> Kind {
        Kind::Any
    }

    fn to_value(&self) -> Value {
        Value::Text(self.0.to_json())
    }

    fn from_value(value: Value) -> Option<Self> {
        match value {
            Value::Text(text) => parse_json(&text)
                .ok()
                .map(|json| Self(Loose::from_json(&json))),
            _ => None,
        }
    }
}

/// Integers above this are not exact as a [`Loose::Number`].
const EXACT: f64 = 9_007_199_254_740_992.0;

/// How scripts write a choice: `PointLight` is `point_light`.
pub fn choice_name(variant: &str) -> String {
    convert(variant, Case::Snake)
}

/// The one of `known` that was probably meant.
fn meant<'a>(wrong: &str, known: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let away = |to: &str| {
        // The number of letters to change, add and leave out.
        let to: Vec<char> = to.chars().collect();
        let mut row: Vec<usize> = (0..=to.len()).collect();
        for (i, a) in wrong.chars().enumerate() {
            let mut corner = row[0];
            row[0] = i + 1;
            for (j, b) in to.iter().enumerate() {
                let change = corner + usize::from(a != *b);
                corner = row[j + 1];
                row[j + 1] = change.min(corner + 1).min(row[j] + 1);
            }
        }
        row[to.len()]
    };
    known
        .map(|name| (away(name), name))
        .filter(|(far, name)| *far <= 1 + name.len() / 4)
        .min()
        .map(|(_, name)| name)
}

fn hint(wrong: &str, known: &[String]) -> String {
    match meant(wrong, known.iter().map(String::as_str)) {
        Some(name) => format!(". Did you mean `{name}`?"),
        None if known.is_empty() => String::new(),
        None => format!(". There is {}", listed(known, "and")),
    }
}

fn listed(names: &[String], word: &str) -> String {
    let all: Vec<_> = names.iter().map(|name| format!("`{name}`")).collect();
    match all.split_last() {
        Some((last, before)) if !before.is_empty() => {
            format!("{} {word} {last}", before.join(", "))
        }
        _ => all.concat(),
    }
}

/// Reads the inputs of a command. What is not named has its usual value; without one it has to be
/// there. `at` is where the value is, for the error.
pub fn read(desc: &TypeDesc, given: &Loose) -> Result<Value, String> {
    read_struct(desc, given, "")
}

fn within(at: &str, name: &str) -> String {
    if at.is_empty() {
        name.to_owned()
    } else {
        format!("{at}.{name}")
    }
}

fn read_struct(desc: &TypeDesc, given: &Loose, at: &str) -> Result<Value, String> {
    let none = BTreeMap::new();
    let map = match given {
        Loose::None => &none,
        Loose::Map(map) => map,
        // An empty table is a list and a table with names at once.
        Loose::List(list) if list.is_empty() => &none,
        other => {
            let what = if at.is_empty() { "the inputs" } else { at };
            return Err(format!(
                "{what} should be a table with names and not {}",
                other.is()
            ));
        }
    };
    let called = |field: &FieldDesc, name: &str| {
        field.name == name || field.renamed_from.as_deref() == Some(name)
    };
    for name in map.keys() {
        if !desc.fields().iter().any(|field| called(field, name)) {
            let known: Vec<_> = desc
                .fields()
                .iter()
                .map(|field| field.name.clone())
                .collect();
            let place = if at.is_empty() {
                String::new()
            } else {
                format!(" in `{at}`")
            };
            return Err(format!("there is no `{name}`{place}{}", hint(name, &known)));
        }
    }
    let mut values = Vec::with_capacity(desc.fields().len());
    for field in desc.fields() {
        let old = field.renamed_from.as_ref().and_then(|old| map.get(old));
        let value = match map.get(&field.name).or(old) {
            Some(Loose::None) | None => match (&field.default, &field.kind) {
                (Some(usual), _) => usual.clone(),
                (None, Kind::Option(_)) => Value::Option(None),
                _ => return Err(format!("`{}` is missing", within(at, &field.name))),
            },
            Some(given) => read_kind(&field.kind, given, field, &within(at, &field.name))?,
        };
        values.push(value);
    }
    Ok(Value::Struct(values))
}

fn read_kind(kind: &Kind, given: &Loose, field: &FieldDesc, at: &str) -> Result<Value, String> {
    let wrong = |what: &str| Err(format!("`{at}` should be {what} and not {}", given.is()));
    match kind {
        Kind::Bool => match given {
            Loose::Bool(value) => Ok(Value::Bool(*value)),
            _ => wrong("true or false"),
        },
        Kind::I64 | Kind::U64 | Kind::F64 => {
            let Loose::Number(value) = given else {
                return wrong("a number");
            };
            let value = *value;
            if !value.is_finite() {
                return Err(format!("`{at}` is not a number that can be used"));
            }
            let (least, most) = (field.min.unwrap_or(f64::MIN), field.max.unwrap_or(f64::MAX));
            if value < least || value > most {
                return Err(match (field.min, field.max) {
                    (Some(least), Some(most)) => {
                        format!("`{at}` is {value}, but goes from {least} to {most}")
                    }
                    (Some(least), None) => format!("`{at}` is {value}, but is at least {least}"),
                    _ => format!("`{at}` is {value}, but is at most {most}"),
                });
            }
            if matches!(kind, Kind::F64) {
                return Ok(Value::F64(value));
            }
            if value.fract() != 0.0 || value.abs() > EXACT {
                return Err(format!("`{at}` is {value}, but should be a whole number"));
            }
            if matches!(kind, Kind::I64) {
                return Ok(Value::I64(value as i64));
            }
            if value < 0.0 {
                return Err(format!("`{at}` is {value}, but is at least 0"));
            }
            Ok(Value::U64(value as u64))
        }
        Kind::Text => match given {
            Loose::Text(text) => Ok(Value::Text(text.clone())),
            _ => wrong("a text"),
        },
        Kind::Enum { variants, .. } => {
            let Loose::Text(text) = given else {
                return wrong("a text");
            };
            let known: Vec<_> = variants
                .iter()
                .map(|variant| choice_name(variant))
                .collect();
            match known.iter().position(|name| name == text) {
                Some(index) => Ok(Value::Enum(variants[index].clone())),
                None => Err(format!(
                    "`{at}` is not `{text}`; it can be {}",
                    listed(&known, "or")
                )),
            }
        }
        // `false` takes away what can be there or not. See `CommandDesc::inputs`.
        Kind::Option(inner) => match (given, inner.as_ref()) {
            (Loose::Bool(false), Kind::Option(_)) => {
                Ok(Value::Option(Some(Box::new(Value::Option(None)))))
            }
            // `true` is one with all the usual values.
            (Loose::Bool(true), Kind::Option(inside)) => match inside.as_ref() {
                Kind::Struct(desc) => {
                    let new = read_struct(desc, &Loose::None, at)?;
                    let new = Value::Option(Some(Box::new(new)));
                    Ok(Value::Option(Some(Box::new(new))))
                }
                _ => Ok(Value::Option(Some(Box::new(read_kind(
                    inner, given, field, at,
                )?)))),
            },
            _ => Ok(Value::Option(Some(Box::new(read_kind(
                inner, given, field, at,
            )?)))),
        },
        Kind::List(inner) | Kind::Array(inner, _) => {
            let list = match given {
                Loose::List(list) => list.as_slice(),
                Loose::Map(map) if map.is_empty() => &[],
                _ => return wrong("a list"),
            };
            if let Kind::Array(_, count) = kind
                && *count != list.len()
            {
                return Err(format!(
                    "`{at}` has {} values, but should have {count}",
                    list.len()
                ));
            }
            let each = list.iter().enumerate();
            let values =
                each.map(|(i, given)| read_kind(inner, given, field, &format!("{at}[{}]", i + 1)));
            Ok(Value::List(values.collect::<Result<_, _>>()?))
        }
        Kind::Struct(desc) => read_struct(desc, given, at),
        Kind::Any => Ok(Anything(given.clone()).to_value()),
    }
}

/// The opposite of [`read`]. What is not there is left out.
pub fn write(kind: &Kind, value: &Value) -> Loose {
    match (kind, value) {
        (Kind::Any, value) => Anything::from_value(value.clone()).unwrap_or_default().0,
        (_, Value::Bool(value)) => Loose::Bool(*value),
        (_, Value::I64(value)) => Loose::Number(*value as f64),
        (_, Value::U64(value)) => Loose::Number(*value as f64),
        (_, Value::F64(value)) => Loose::Number(*value),
        (_, Value::Text(text)) => Loose::Text(text.clone()),
        (_, Value::Enum(variant)) => Loose::Text(choice_name(variant)),
        (Kind::Option(inner), Value::Option(Some(value))) => match (inner.as_ref(), &**value) {
            (Kind::Option(_), Value::Option(None)) => Loose::Bool(false),
            _ => write(inner, value),
        },
        (Kind::List(inner) | Kind::Array(inner, _), Value::List(values)) => {
            Loose::List(values.iter().map(|value| write(inner, value)).collect())
        }
        (Kind::Struct(desc), Value::Struct(values)) => {
            let fields = desc.fields().iter().zip(values);
            let named =
                fields.map(|(field, value)| (field.name.clone(), write(&field.kind, value)));
            Loose::Map(named.filter(|(_, value)| *value != Loose::None).collect())
        }
        _ => Loose::None,
    }
}

/// What a command does to the world around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing. It only answers.
    Looks,
    /// It changes what is chosen or shown, which is no step to undo.
    Shows,
    /// It changes the document, as one step to undo.
    Changes,
    /// It writes files of the project, or it goes back and forth in the steps.
    Files,
    /// It asks the person at the screen something. Scripts and agents cannot use it.
    Asks,
}

impl Effect {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Looks => "looks",
            Self::Shows => "shows",
            Self::Changes => "changes",
            Self::Files => "files",
            Self::Asks => "asks",
        }
    }
}

/// What anybody has to know to call a command.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandDesc {
    /// Small words with a dot between them, such as `object.create`.
    pub name: String,
    /// Counts up when old callers would notice a change.
    pub version: u32,
    /// For menus and lists.
    pub title: String,
    /// What it does, in a sentence or two.
    pub help: String,
    pub effect: Effect,
    /// A field that can be left out has a default or is an option. An option of an option is for
    /// changes: left out it stays as it is, and `false` takes it away.
    pub inputs: TypeDesc,
    pub answer: TypeDesc,
}

impl CommandDesc {
    /// The name with the version, as scripts can write it to be safe from changes.
    pub fn full_name(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }

    /// The first word of the name.
    pub fn area(&self) -> &str {
        self.name.split('.').next().unwrap_or(&self.name)
    }
}

/// Why a command did nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// There is no such command, or not in this version.
    Unknown(String),
    /// The inputs are not what it takes.
    Inputs(String),
    /// It cannot be used now.
    NotNow(String),
    /// It was tried, and nothing has changed.
    Failed(String),
}

impl Refusal {
    /// A word for programs that look at the kind.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Unknown(_) => "unknown",
            Self::Inputs(_) => "inputs",
            Self::NotNow(_) => "not_now",
            Self::Failed(_) => "failed",
        }
    }

    pub fn why(&self) -> &str {
        match self {
            Self::Unknown(why) | Self::Inputs(why) | Self::NotNow(why) | Self::Failed(why) => why,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.why())
    }
}

impl std::error::Error for Refusal {}

/// Inputs or an answer: any struct made with [`crate::reflect!`].
pub trait Record: Reflect + Field {}

impl<T: Reflect + Field> Record for T {}

crate::reflect! {
    #[reflect(version = 1)]
    pub struct Nothing {}
}

type Run<C> = Box<dyn Fn(&mut C, Value) -> Result<Value, Refusal> + Send + Sync>;
type Ready<C> = Box<dyn Fn(&C) -> Result<(), String> + Send + Sync>;

/// A command and what it does to a `C`.
pub struct Command<C> {
    desc: CommandDesc,
    ready: Option<Ready<C>>,
    run: Run<C>,
}

impl<C> Command<C> {
    /// `name` can end with a version, as in `object.create@2`. Without one it is the first.
    ///
    /// # Panics
    ///
    /// If the name is not small words with dots between them, or a text is empty.
    pub fn new<I: Record, A: Record>(
        name: &str,
        title: &str,
        help: &str,
        effect: Effect,
        run: impl Fn(&mut C, I) -> Result<A, String> + Send + Sync + 'static,
    ) -> Self {
        let (name, version) = split(name).unwrap_or_else(|why| panic!("{why}"));
        let word = |word: &str| {
            word.starts_with(|c: char| c.is_ascii_lowercase())
                && word
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        };
        assert!(
            name.contains('.') && name.split('.').all(word),
            "`{name}` is not a name for a command"
        );
        assert!(
            !title.is_empty() && !help.is_empty(),
            "`{name}` says nothing about itself"
        );
        Self {
            desc: CommandDesc {
                name: name.to_owned(),
                version: version.unwrap_or(1),
                title: title.to_owned(),
                help: help.to_owned(),
                effect,
                inputs: I::desc(),
                answer: A::desc(),
            },
            ready: None,
            run: Box::new(move |context, inputs| {
                let inputs = I::from_value(inputs)
                    .ok_or_else(|| Refusal::Inputs("the inputs have another shape".to_owned()))?;
                let answer = run(context, inputs).map_err(Refusal::Failed)?;
                Ok(answer.to_value())
            }),
        }
    }

    /// When it can be used. The error says why not.
    #[must_use]
    pub fn when(
        mut self,
        ready: impl Fn(&C) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.ready = Some(Box::new(ready));
        self
    }

    pub fn desc(&self) -> &CommandDesc {
        &self.desc
    }

    /// Whether it can be used now, and otherwise why not.
    pub fn ready(&self, context: &C) -> Result<(), String> {
        self.ready.as_ref().map_or(Ok(()), |ready| ready(context))
    }

    /// Checks the inputs and does it.
    pub fn run(&self, context: &mut C, inputs: &Loose) -> Result<Loose, Refusal> {
        let inputs = read(&self.desc.inputs, inputs)
            .map_err(|why| Refusal::Inputs(format!("{}: {why}", self.desc.name)))?;
        self.ready(context).map_err(Refusal::NotNow)?;
        let answer = (self.run)(context, inputs)?;
        Ok(write(
            &Kind::Struct(Box::new(self.desc.answer.clone())),
            &answer,
        ))
    }
}

/// `object.create@2` as its two parts.
fn split(name: &str) -> Result<(&str, Option<u32>), String> {
    match name.split_once('@') {
        None => Ok((name, None)),
        Some((name, version)) => match version.parse() {
            Ok(version) if version > 0 => Ok((name, Some(version))),
            _ => Err(format!("`{version}` is not a version of `{name}`")),
        },
    }
}

/// All commands of a program, by name.
pub struct Commands<C> {
    /// Old versions that are still there have their number in the key.
    by_name: BTreeMap<(String, u32), Command<C>>,
}

impl<C> Default for Commands<C> {
    fn default() -> Self {
        Self {
            by_name: BTreeMap::new(),
        }
    }
}

impl<C> Commands<C> {
    /// # Panics
    ///
    /// If there is a command of this name and version already, or if a script could not write the
    /// name, as with `do` in it.
    pub fn add(&mut self, command: Command<C>) {
        let key = (command.desc.name.clone(), command.desc.version);
        let full = command.desc.full_name();
        assert!(
            command.desc.name.split('.').all(is_word),
            "a script cannot write the name `{full}`"
        );
        assert!(
            self.by_name.insert(key, command).is_none(),
            "two commands are called `{full}`"
        );
    }

    /// Every command in its newest version, in the order of names.
    pub fn iter(&self) -> impl Iterator<Item = &Command<C>> {
        self.by_name
            .iter()
            .filter_map(|((name, version), command)| {
                let next = self.newest(name).map(|newest| newest.desc.version);
                (next == Some(*version)).then_some(command)
            })
    }

    fn newest(&self, name: &str) -> Option<&Command<C>> {
        let all = (name.to_owned(), 0)..=(name.to_owned(), u32::MAX);
        self.by_name
            .range(all)
            .next_back()
            .map(|(_, command)| command)
    }

    /// The command of this name, which can end with a version.
    pub fn get(&self, name: &str) -> Result<&Command<C>, Refusal> {
        let (name, version) = split(name).map_err(Refusal::Unknown)?;
        let Some(newest) = self.newest(name) else {
            let known: Vec<_> = self
                .iter()
                .map(|command| command.desc.name.as_str())
                .collect();
            let hint = match meant(name, known.into_iter()) {
                Some(meant) => format!(". Did you mean `{meant}`?"),
                None => String::new(),
            };
            return Err(Refusal::Unknown(format!(
                "there is no command `{name}`{hint}"
            )));
        };
        let Some(version) = version else {
            return Ok(newest);
        };
        self.by_name
            .get(&(name.to_owned(), version))
            .ok_or_else(|| {
                let has = newest.desc.version;
                Refusal::Unknown(format!(
                    "`{name}` is not there in version {version}; the newest is {has}"
                ))
            })
    }

    pub fn run(&self, context: &mut C, name: &str, inputs: &Loose) -> Result<Loose, Refusal> {
        self.get(name)?.run(context, inputs)
    }
}
