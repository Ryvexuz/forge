//! One description for each part of a level, for everything that commands do with it.
//!
//! A part is described once, by a function that visits its fields in order. The same function then
//! says what fields there are, with their ranges and usual values, reads them, compares two of them
//! and changes them. So what a command takes and what a level has cannot come apart.
//!
//! A change names only what is different. What is left out stays as it is, and `false` takes away
//! what can be there or not.

use std::collections::BTreeMap;

use live_link::level_document::AssetKind;
use reflect::desc::{FieldDesc, Kind, TypeDesc};
use reflect::value::Value;

/// Files are called by their paths in the project here, and by names of the asset table in a level.
pub trait Files {
    /// The path of a name, or the name itself if it is none of the table.
    fn path(&self, asset: &str) -> String;
    /// The name for a path. A file that is new to the level comes into its table.
    fn asset(&mut self, kind: Option<AssetKind>, path: &str) -> Result<String, String>;
    /// The middle and the sides of a model, by its name in the table, if it has been read.
    fn bounds(&self, model: &str) -> Option<[[f32; 3]; 2]>;
}

/// What people have to know about a field.
#[derive(Clone, Copy)]
pub struct Of {
    name: &'static str,
    help: &'static str,
    unit: Option<&'static str>,
    min: Option<f64>,
    max: Option<f64>,
    must: bool,
}

pub const fn of(name: &'static str, help: &'static str) -> Of {
    Of {
        name,
        help,
        unit: None,
        min: None,
        max: None,
        must: false,
    }
}

/// The least of what has to be above zero.
pub const SMALL: f64 = 1e-6;

impl Of {
    pub const fn unit(self, unit: &'static str) -> Self {
        Self {
            unit: Some(unit),
            ..self
        }
    }

    pub const fn least(self, min: f64) -> Self {
        Self {
            min: Some(min),
            ..self
        }
    }

    pub const fn range(self, min: f64, max: f64) -> Self {
        Self {
            min: Some(min),
            max: Some(max),
            ..self
        }
    }

    /// A new one cannot do without.
    pub const fn must(self) -> Self {
        Self { must: true, ..self }
    }

    fn desc(self, kind: Kind) -> FieldDesc {
        let mut desc = FieldDesc::new(self.name, kind);
        desc.help = (!self.help.is_empty()).then(|| self.help.to_owned());
        desc.unit = self.unit.map(str::to_owned);
        desc.min = self.min;
        desc.max = self.max;
        desc
    }
}

type Values = std::vec::IntoIter<Value>;

enum Mode<'a> {
    Describe(Vec<FieldDesc>),
    Read {
        values: Vec<Value>,
        /// Only what is different from these is read.
        before: Option<Values>,
        files: &'a dyn Files,
    },
    Write {
        values: Values,
        /// It was not there before.
        new: bool,
        files: &'a mut dyn Files,
    },
}

pub struct Fields<'a> {
    mode: Mode<'a>,
    /// One of a list, which is always given as a whole.
    item: bool,
    /// Whether the next field is there at all, as things are.
    applies: bool,
    at: String,
    fault: Option<String>,
}

fn some(value: Value) -> Value {
    Value::Option(Some(Box::new(value)))
}

const NONE: Value = Value::Option(None);

fn option(kind: Kind) -> Kind {
    Kind::Option(Box::new(kind))
}

/// The shortest number that is the same `f32`: 0.1 and not 0.10000000149.
fn tidy(value: f32) -> f64 {
    value.to_string().parse().unwrap_or_else(|_| value.into())
}

fn struct_kind(name: &str, fields: Vec<FieldDesc>) -> Kind {
    let desc = TypeDesc::new(name, 1, fields);
    Kind::Struct(Box::new(desc.unwrap_or_else(|e| panic!("{name}: {e}"))))
}

/// What there is to know about a `T`. `usual` is a new one.
pub fn describe<T>(name: &str, mut usual: T, visit: impl Fn(&mut Fields<'_>, &mut T)) -> Kind {
    let mut fields = Fields::new(Mode::Describe(Vec::new()), false, String::new());
    visit(&mut fields, &mut usual);
    fields.described(name)
}

/// All of it.
pub fn read<T: Clone>(
    now: &T,
    files: &dyn Files,
    visit: impl Fn(&mut Fields<'_>, &mut T),
) -> Value {
    Value::Struct(read_with(now, None, files, false, &visit))
}

/// The change that makes `after` of `before`.
pub fn compare<T: Clone>(
    before: &T,
    after: &T,
    files: &dyn Files,
    visit: impl Fn(&mut Fields<'_>, &mut T),
) -> Value {
    let before = read_with(before, None, files, false, &visit);
    let before = Some(before.into_iter());
    Value::Struct(read_with(after, before, files, false, &visit))
}

/// Makes a change. On an error `now` is half changed and of no use.
pub fn write<T>(
    now: &mut T,
    change: Value,
    files: &mut dyn Files,
    visit: impl Fn(&mut Fields<'_>, &mut T),
) -> Result<(), String> {
    let Value::Struct(values) = change else {
        return Err("the change has another shape".to_owned());
    };
    let values = values.into_iter();
    let new = false;
    let mode = Mode::Write { values, new, files };
    let mut fields = Fields::new(mode, false, String::new());
    visit(&mut fields, now);
    fields.fault.map_or(Ok(()), Err)
}

fn read_with<T: Clone>(
    now: &T,
    before: Option<Values>,
    files: &dyn Files,
    item: bool,
    visit: &impl Fn(&mut Fields<'_>, &mut T),
) -> Vec<Value> {
    let values = Vec::new();
    let mode = Mode::Read {
        values,
        before,
        files,
    };
    let mut fields = Fields::new(mode, item, String::new());
    visit(&mut fields, &mut now.clone());
    match fields.mode {
        Mode::Read { values, .. } => values,
        _ => Vec::new(),
    }
}

/// The values of a struct that is there, below any number of options.
fn inside(value: Value) -> Option<Vec<Value>> {
    match value {
        Value::Struct(values) => Some(values),
        Value::Option(Some(value)) => inside(*value),
        _ => None,
    }
}

impl<'a> Fields<'a> {
    fn new(mode: Mode<'a>, item: bool, at: String) -> Self {
        Self {
            mode,
            item,
            applies: true,
            at,
            fault: None,
        }
    }

    fn described(self, name: &str) -> Kind {
        match self.mode {
            Mode::Describe(fields) => struct_kind(name, fields),
            _ => struct_kind(name, Vec::new()),
        }
    }

    /// Whether the next field is there, as things are: a lamp in a room has no angle.
    pub fn only(&mut self, applies: bool) -> &mut Self {
        self.applies = applies;
        self
    }

    pub fn writes(&self) -> bool {
        matches!(self.mode, Mode::Write { .. })
    }

    /// Something is wrong with the change. The first counts.
    pub fn fail(&mut self, why: impl Into<String>) {
        self.fault.get_or_insert(why.into());
    }

    fn place(&self, of: Of) -> String {
        match self.at.as_str() {
            "" => of.name.to_owned(),
            at => format!("{at}.{}", of.name),
        }
    }

    /// The next field: `now` is what it has, and the result what it gets.
    fn next(&mut self, of: Of, kind: Kind, now: Value) -> Option<Value> {
        let applies = std::mem::replace(&mut self.applies, true);
        let bare = self.item && of.must;
        let place = self.writes().then(|| self.place(of));
        match &mut self.mode {
            Mode::Describe(fields) => {
                let mut desc = of.desc(if bare { kind } else { option(kind) });
                // A text that is not there says nothing.
                let now = match now {
                    Value::Option(Some(value)) => *value,
                    now => now,
                };
                let says = !matches!(&now, Value::Text(text) if text.is_empty()) && now != NONE;
                desc.usual = (!of.must && says).then_some(now);
                fields.push(desc);
                None
            }
            Mode::Read { values, before, .. } => {
                let now = match bare {
                    true => now,
                    false if applies => some(now),
                    false => NONE,
                };
                let before = before.as_mut().and_then(Iterator::next);
                let same = before.as_ref() == Some(&now);
                values.push(if same { NONE } else { now });
                None
            }
            Mode::Write { values, new, .. } => {
                let place = place.unwrap_or_default();
                match values.next() {
                    Some(Value::Option(Some(value))) if applies => return Some(*value),
                    Some(Value::Option(Some(_))) => {
                        self.fail(format!("`{place}` does not go with the rest"));
                    }
                    Some(Value::Option(None)) | None => {
                        if *new && of.must && applies {
                            self.fail(format!("`{place}` is missing"));
                        }
                    }
                    Some(value) => return Some(value),
                }
                None
            }
        }
    }

    /// As [`Self::next`], for what can be there or not.
    fn next_maybe(&mut self, of: Of, kind: Kind, now: Option<Value>) -> Option<Option<Value>> {
        if self.item {
            // One of a list is given as a whole, so what is left out is not there.
            if let Mode::Describe(fields) = &mut self.mode {
                fields.push(of.desc(option(kind)));
                return None;
            }
            self.applies &= now.is_some() || self.writes();
            return self.next(of, kind, now.unwrap_or(NONE)).map(Some);
        }
        let value = self.next(of, option(kind), now.map_or(NONE, some))?;
        match value {
            Value::Option(value) => Some(value.map(|value| *value)),
            _ => None,
        }
    }

    pub fn number(&mut self, of: Of, slot: &mut f32) {
        if let Some(Value::F64(value)) = self.next(of, Kind::F64, Value::F64(tidy(*slot))) {
            *slot = value as f32;
        }
    }

    pub fn whole<T: Copy + TryFrom<i64> + Into<i64>>(&mut self, of: Of, slot: &mut T) {
        if let Some(Value::I64(value)) = self.next(of, Kind::I64, Value::I64((*slot).into())) {
            match T::try_from(value) {
                Ok(value) => *slot = value,
                Err(_) => self.fail(format!("`{}` is out of range", of.name)),
            }
        }
    }

    pub fn flag(&mut self, of: Of, slot: &mut bool) {
        if let Some(Value::Bool(value)) = self.next(of, Kind::Bool, Value::Bool(*slot)) {
            *slot = value;
        }
    }

    pub fn flags<const N: usize>(&mut self, of: Of, slot: &mut [bool; N]) {
        let kind = Kind::Array(Box::new(Kind::Bool), N);
        let now = Value::List(slot.map(Value::Bool).into());
        if let Some(Value::List(values)) = self.next(of, kind, now) {
            for (slot, value) in slot.iter_mut().zip(values) {
                *slot = value == Value::Bool(true);
            }
        }
    }

    pub fn numbers<const N: usize>(&mut self, of: Of, slot: &mut [f32; N]) {
        let kind = Kind::Array(Box::new(Kind::F64), N);
        if let Some(value) = self.next(of, kind, from_numbers(*slot)) {
            *slot = to_numbers(&value);
        }
    }

    pub fn maybe_number(&mut self, of: Of, slot: &mut Option<f32>) {
        let now = slot.map(|value| Value::F64(tidy(value)));
        if let Some(value) = self.next_maybe(of, Kind::F64, now) {
            *slot = match value {
                Some(Value::F64(value)) => Some(value as f32),
                _ => None,
            };
        }
    }

    pub fn maybe_numbers<const N: usize>(&mut self, of: Of, slot: &mut Option<[f32; N]>) {
        let kind = Kind::Array(Box::new(Kind::F64), N);
        if let Some(value) = self.next_maybe(of, kind, slot.map(from_numbers)) {
            *slot = value.as_ref().map(to_numbers);
        }
    }

    pub fn text(&mut self, of: Of, slot: &mut String) {
        if let Some(Value::Text(text)) = self.next(of, Kind::Text, Value::Text(slot.clone())) {
            *slot = text;
        }
    }

    pub fn maybe_text(&mut self, of: Of, slot: &mut Option<String>) {
        let now = slot.clone().map(Value::Text);
        if let Some(value) = self.next_maybe(of, Kind::Text, now) {
            *slot = match value {
                Some(Value::Text(text)) => Some(text),
                _ => None,
            };
        }
    }

    pub fn texts(&mut self, of: Of, slot: &mut Vec<String>) {
        let kind = Kind::List(Box::new(Kind::Text));
        let now = Value::List(slot.iter().cloned().map(Value::Text).collect());
        if let Some(Value::List(values)) = self.next(of, kind, now) {
            let texts = values.into_iter().filter_map(|value| match value {
                Value::Text(text) => Some(text),
                _ => None,
            });
            *slot = texts.collect();
        }
    }

    /// Another object, by its id.
    pub fn object(&mut self, of: Of, slot: &mut u64) {
        let of = of.unit("object");
        if let Some(Value::U64(id)) = self.next(of, Kind::U64, Value::U64(*slot)) {
            *slot = id;
        }
    }

    pub fn maybe_object(&mut self, of: Of, slot: &mut Option<u64>) {
        let of = of.unit("object");
        if let Some(value) = self.next_maybe(of, Kind::U64, slot.map(Value::U64)) {
            *slot = match value {
                Some(Value::U64(id)) => Some(id),
                _ => None,
            };
        }
    }

    /// One of a few words. `slot` is the word of now.
    pub fn choice(&mut self, of: Of, name: &str, words: &[&'static str], slot: &mut &'static str) {
        let kind = Kind::Enum {
            name: name.to_owned(),
            variants: words.iter().map(|word| (*word).to_owned()).collect(),
        };
        if let Some(Value::Enum(word)) = self.next(of, kind, Value::Enum((*slot).to_owned())) {
            *slot = words.iter().find(|known| **known == word).unwrap_or(slot);
        }
    }

    /// A file of the project, by its path.
    pub fn file(&mut self, of: Of, kind: AssetKind, slot: &mut String) {
        let of = of.unit(file_unit(kind));
        let now = Value::Text(self.path(slot));
        if let Some(Value::Text(path)) = self.next(of, Kind::Text, now)
            && let Some(asset) = self.asset(of, Some(kind), &path)
        {
            *slot = asset;
        }
    }

    pub fn maybe_file(&mut self, of: Of, kind: AssetKind, slot: &mut Option<String>) {
        let of = of.unit(file_unit(kind));
        let now = slot.as_deref().map(|asset| Value::Text(self.path(asset)));
        match self.next_maybe(of, Kind::Text, now) {
            Some(Some(Value::Text(path))) => {
                if let Some(asset) = self.asset(of, Some(kind), &path) {
                    *slot = Some(asset);
                }
            }
            Some(_) => *slot = None,
            None => {}
        }
    }

    pub fn bounds(&self, model: &str) -> Option<[[f32; 3]; 2]> {
        match &self.mode {
            Mode::Write { files, .. } => files.bounds(model),
            _ => None,
        }
    }

    fn path(&self, asset: &str) -> String {
        match &self.mode {
            Mode::Read { files, .. } => files.path(asset),
            _ => asset.to_owned(),
        }
    }

    fn asset(&mut self, of: Of, kind: Option<AssetKind>, path: &str) -> Option<String> {
        let place = self.place(of);
        let Mode::Write { files, .. } = &mut self.mode else {
            return None;
        };
        match files.asset(kind, path) {
            Ok(asset) => Some(asset),
            Err(why) => {
                self.fail(format!("`{place}`: {why}"));
                None
            }
        }
    }

    /// Something with fields of its own that can be there or not. `usual` is a new one.
    pub fn part<T: Clone>(
        &mut self,
        of: Of,
        name: &str,
        slot: &mut Option<T>,
        usual: impl Fn() -> T,
        visit: impl Fn(&mut Fields<'_>, &mut T),
    ) {
        self.nested(of, name, slot, true, &usual, &visit);
    }

    /// Something with fields of its own that is always there.
    pub fn group<T: Clone>(
        &mut self,
        of: Of,
        name: &str,
        slot: &mut T,
        visit: impl Fn(&mut Fields<'_>, &mut T),
    ) {
        let mut now = Some(slot.clone());
        let usual = || slot.clone();
        self.nested(of, name, &mut now, false, &usual, &visit);
        if let Some(now) = now {
            *slot = now;
        }
    }

    fn nested<T: Clone>(
        &mut self,
        of: Of,
        name: &str,
        slot: &mut Option<T>,
        can_go: bool,
        usual: &impl Fn() -> T,
        visit: &impl Fn(&mut Fields<'_>, &mut T),
    ) {
        let applies = std::mem::replace(&mut self.applies, true);
        let place = self.place(of);
        let wrap = |value: Value| {
            if can_go {
                some(some(value))
            } else {
                some(value)
            }
        };
        match &mut self.mode {
            Mode::Describe(fields) => {
                let kind = describe(name, slot.clone().unwrap_or_else(usual), visit);
                let kind = if can_go {
                    option(option(kind))
                } else {
                    option(kind)
                };
                fields.push(of.desc(kind));
            }
            Mode::Read {
                values,
                before,
                files,
            } => {
                let compares = before.is_some();
                let before = before.as_mut().and_then(Iterator::next);
                let was_away = before == Some(some(NONE));
                let before = before.and_then(inside).map(Vec::into_iter);
                let was_there = before.is_some();
                values.push(match slot {
                    _ if !applies => NONE,
                    None if compares && was_away => NONE,
                    None => some(NONE),
                    Some(now) => {
                        let changes = read_with(now, before, *files, false, visit);
                        let same = was_there && changes.iter().all(|change| *change == NONE);
                        if same {
                            NONE
                        } else {
                            wrap(Value::Struct(changes))
                        }
                    }
                });
            }
            Mode::Write { values, files, .. } => {
                let Some(Value::Option(Some(change))) = values.next() else {
                    return;
                };
                if !applies {
                    self.fail(format!("`{place}` does not go with the rest"));
                    return;
                }
                let Some(change) = inside(*change) else {
                    *slot = None;
                    return;
                };
                let new = slot.is_none();
                let mut now = slot.take().unwrap_or_else(usual);
                let values = change.into_iter();
                let files: &mut dyn Files = &mut **files;
                let mode = Mode::Write { values, new, files };
                let mut inner = Fields::new(mode, false, place);
                visit(&mut inner, &mut now);
                *slot = Some(now);
                if let Some(fault) = inner.fault {
                    self.fail(fault);
                }
            }
        }
    }

    /// A list that is always given as a whole.
    pub fn list<T: Clone>(
        &mut self,
        of: Of,
        name: &str,
        slot: &mut Vec<T>,
        usual: impl Fn() -> T,
        visit: impl Fn(&mut Fields<'_>, &mut T),
    ) {
        let (kind, now) = match &self.mode {
            Mode::Describe(_) => {
                let mut fields = Fields::new(Mode::Describe(Vec::new()), true, String::new());
                visit(&mut fields, &mut usual());
                (fields.described(name), Vec::new())
            }
            Mode::Read { files, .. } => {
                let each = slot.iter();
                let each =
                    each.map(|now| Value::Struct(read_with(now, None, *files, true, &visit)));
                (Kind::Bool, each.collect())
            }
            Mode::Write { .. } => (Kind::Bool, Vec::new()),
        };
        let place = self.place(of);
        let new = self.next(of, Kind::List(Box::new(kind)), Value::List(now));
        let (Some(Value::List(items)), Mode::Write { files, .. }) = (new, &mut self.mode) else {
            return;
        };
        let mut all = Vec::with_capacity(items.len());
        let mut fault = None;
        for (i, item) in items.into_iter().enumerate() {
            let mut one = usual();
            let values = inside(item).unwrap_or_default().into_iter();
            let files: &mut dyn Files = &mut **files;
            let new = true;
            let mode = Mode::Write { values, new, files };
            let mut inner = Fields::new(mode, true, format!("{place}[{}]", i + 1));
            visit(&mut inner, &mut one);
            fault = fault.or(inner.fault);
            all.push(one);
        }
        *slot = all;
        if let Some(fault) = fault {
            self.fail(fault);
        }
    }

    /// Things with a name. A change says only which are different: an entry that is new is added, and
    /// one that has nothing but its name is taken away.
    pub fn map<T: Clone>(
        &mut self,
        of: Of,
        name: &str,
        key: Of,
        slot: &mut BTreeMap<String, T>,
        usual: impl Fn() -> T,
        visit: impl Fn(&mut Fields<'_>, &mut T),
    ) {
        let place = self.place(of);
        match &mut self.mode {
            Mode::Describe(fields) => {
                let Kind::Struct(entry) = describe(name, usual(), &visit) else {
                    return;
                };
                let mut all = vec![key.desc(Kind::Text)];
                all.extend(entry.fields().iter().cloned());
                let mut desc = of.desc(option(Kind::List(Box::new(struct_kind(name, all)))));
                let how = "An entry with nothing but its name is taken away.";
                desc.help = Some(format!("{} {how}", of.help).trim().to_owned());
                fields.push(desc);
            }
            Mode::Read {
                values,
                before,
                files,
            } => {
                let compares = before.is_some();
                let mut old: BTreeMap<String, Vec<Value>> = BTreeMap::new();
                if let Some(Value::Option(Some(list))) = before.as_mut().and_then(Iterator::next)
                    && let Value::List(entries) = *list
                {
                    for mut entry in entries.into_iter().filter_map(inside) {
                        if let Value::Text(key) = entry.remove(0) {
                            old.insert(key, entry);
                        }
                    }
                }
                let mut entries = Vec::new();
                for (key, now) in slot.iter() {
                    let before = old.remove(key).map(Vec::into_iter);
                    let known = before.is_some();
                    let mut entry = read_with(now, before, *files, false, &visit);
                    if !known || entry.iter().any(|change| *change != NONE) {
                        entry.insert(0, Value::Text(key.clone()));
                        entries.push(Value::Struct(entry));
                    }
                }
                for (key, mut gone) in old {
                    gone.fill(NONE);
                    gone.insert(0, Value::Text(key));
                    entries.push(Value::Struct(gone));
                }
                let nothing = compares && entries.is_empty();
                values.push(if nothing {
                    NONE
                } else {
                    some(Value::List(entries))
                });
            }
            Mode::Write { values, files, .. } => {
                let Some(Value::Option(Some(list))) = values.next() else {
                    return;
                };
                let Value::List(entries) = *list else {
                    return;
                };
                let mut fault = None;
                for mut entry in entries.into_iter().filter_map(inside) {
                    let Value::Text(key) = entry.remove(0) else {
                        continue;
                    };
                    if entry.iter().all(|change| *change == NONE) {
                        if slot.remove(&key).is_none() {
                            fault = fault.or(Some(format!("`{place}` has no `{key}`")));
                        }
                        continue;
                    }
                    let new = !slot.contains_key(&key);
                    let mut now = slot.remove(&key).unwrap_or_else(&usual);
                    let values = entry.into_iter();
                    let files: &mut dyn Files = &mut **files;
                    let mode = Mode::Write { values, new, files };
                    let mut inner = Fields::new(mode, false, format!("{place}.{key}"));
                    visit(&mut inner, &mut now);
                    fault = fault.or(inner.fault);
                    slot.insert(key, now);
                }
                if let Some(fault) = fault {
                    self.fail(fault);
                }
            }
        }
    }

    /// A value of a script or a property, which can be any of a few kinds.
    pub fn any(&mut self, slot: &mut live_link::level_document::Value) {
        use live_link::level_document::Value as Any;
        let before = slot.clone();
        let mut given = 0;
        let mut take = |fields: &mut Self, of: Of, kind: Kind, now: Option<Value>| {
            // While writing every one of them can be given.
            fields.applies = now.is_some() || fields.writes();
            let new = match fields.mode {
                Mode::Describe(_) => fields.next(of, kind, NONE),
                _ => fields.next(of, kind, now.unwrap_or(NONE)),
            };
            given += usize::from(new.is_some());
            new
        };
        let now = match &before {
            Any::Number(number) => Some(Value::F64(*number)),
            _ => None,
        };
        if let Some(Value::F64(number)) = take(self, of("number", ""), Kind::F64, now) {
            *slot = Any::Number(number);
        }
        let now = match &before {
            Any::Bool(on) => Some(Value::Bool(*on)),
            _ => None,
        };
        if let Some(Value::Bool(on)) = take(self, of("flag", "True or false."), Kind::Bool, now) {
            *slot = Any::Bool(on);
        }
        let now = match &before {
            Any::Text(text) => Some(Value::Text(text.clone())),
            _ => None,
        };
        if let Some(Value::Text(text)) = take(self, of("text", ""), Kind::Text, now) {
            *slot = Any::Text(text);
        }
        let now = match &before {
            Any::Vec3(vector) => Some(from_numbers(*vector)),
            _ => None,
        };
        let kind = Kind::Array(Box::new(Kind::F64), 3);
        if let Some(vector) = take(self, of("vector", "Three numbers."), kind, now) {
            *slot = Any::Vec3(to_numbers(&vector));
        }
        let now = match &before {
            Any::Entity(id) => Some(Value::U64(*id)),
            _ => None,
        };
        let object = of("object", "").unit("object");
        if let Some(Value::U64(id)) = take(self, object, Kind::U64, now) {
            *slot = Any::Entity(id);
        }
        let now = match &before {
            Any::Asset(asset) => Some(Value::Text(self.path(asset))),
            _ => None,
        };
        let file = of("file", "").unit("file");
        if let Some(Value::Text(path)) = take(self, file, Kind::Text, now)
            && let Some(asset) = self.asset(file, None, &path)
        {
            *slot = Any::Asset(asset);
        }
        if given > 1 {
            self.fail(format!("`{}` has more than one value", self.at));
        }
    }
}

fn from_numbers<const N: usize>(values: [f32; N]) -> Value {
    Value::List(values.map(|value| Value::F64(tidy(value))).into())
}

fn to_numbers<const N: usize>(value: &Value) -> [f32; N] {
    let mut numbers = [0.0; N];
    if let Value::List(values) = value {
        for (number, value) in numbers.iter_mut().zip(values) {
            if let Value::F64(value) = value {
                *number = *value as f32;
            }
        }
    }
    numbers
}

const fn file_unit(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Model => "model file",
        AssetKind::Texture => "picture file",
        AssetKind::ColorTable => "color table file",
        AssetKind::Sound => "sound file, or event of a bank",
        AssetKind::SoundBank => "sound bank file",
        AssetKind::Script => "script file",
        AssetKind::Animation => "animation graph file",
        AssetKind::Effect => "effect file",
        AssetKind::Decal => "decal file",
        AssetKind::Material => "material file",
        AssetKind::Mind => "mind file",
        AssetKind::Sequence => "cutscene file",
        AssetKind::Screen => "screen file",
        AssetKind::Font => "font file",
        AssetKind::Ground => "ground file",
        AssetKind::Data => "file",
    }
}
