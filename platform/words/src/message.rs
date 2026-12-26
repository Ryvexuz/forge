//! What a text of a table says when it is taken apart: words, values, and choices between them.
//!
//! The way of writing it is the MessageFormat of the ICU, which translators and their programs
//! know: `{count, plural, one {# key} other {# keys}}`.

use std::collections::{BTreeMap, BTreeSet};

use crate::customs;
use crate::date::{Length, write_date, write_duration, write_time};
use crate::language::Language;
use crate::live::Value;
use crate::number::Style;
use crate::plural::{Form, form};

/// Choices inside of choices.
const MAX_DEPTH: usize = 8;
/// Longest text that values can make, in bytes. Texts from other players can have values that have
/// values, and each can be in a message several times.
const MAX_SHOWN: usize = 64 * 1024;

/// The third of July 2026 at 14:05, for trying texts with a date.
const EXAMPLE_TIME: f64 = 1_783_087_500.0;

/// A text of a table, ready to be filled in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message(pub(crate) Vec<Part>);

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    Words(String),
    Value(String, How),
    /// The number of the choice around it.
    Count,
    Plural(Plural),
    Select(String, Vec<(String, Message)>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Plural {
    pub name: String,
    pub ordinal: bool,
    /// What is taken off before the form is chosen, as in "Ann and 3 others".
    pub offset: f64,
    pub exact: Vec<(f64, Message)>,
    pub forms: Vec<(Form, Message)>,
}

/// How a value is written.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum How {
    Plain,
    Number(Style),
    Date(Length),
    Time(Length),
    /// Digits after the second.
    Duration(u8),
    /// Whether it is "or" and not "and".
    List(bool),
    /// Korean particles after a consonant and after a vowel.
    Particle(String, String),
}

/// What a message takes from outside to be shown.
pub(crate) struct Show<'a> {
    /// Whose rules it goes by.
    pub language: &'a Language,
    /// How numbers and dates look, such as those of a region.
    pub customs: &'a Language,
    /// Makes finished words of a value that may be live.
    pub words: &'a dyn Fn(&str) -> String,
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

type Read<T> = Result<T, String>;

impl Reader<'_> {
    fn next(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn take(&mut self) -> Option<char> {
        let next = self.next()?;
        self.at += next.len_utf8();
        Some(next)
    }

    fn space(&mut self) {
        while self.next().is_some_and(char::is_whitespace) {
            self.take();
        }
    }

    fn wrong<T>(&self, what: impl std::fmt::Display) -> Read<T> {
        let place = self.text[..self.at].chars().count() + 1;
        Err(format!("{what} (at letter {place})"))
    }

    fn need(&mut self, wanted: char, why: &str) -> Read<()> {
        self.space();
        if self.next() == Some(wanted) {
            self.take();
            return Ok(());
        }
        self.wrong(format_args!("`{wanted}` is missing {why}"))
    }

    /// A word up to a space or a character that means something.
    fn word(&mut self) -> &str {
        self.space();
        let rest = &self.text[self.at..];
        let ends = |c: char| c.is_whitespace() || matches!(c, '{' | '}' | ',');
        let start = self.at;
        self.at += rest.find(ends).unwrap_or(rest.len());
        &self.text[start..self.at]
    }

    fn message(&mut self, depth: usize, in_plural: bool) -> Read<Message> {
        if depth > MAX_DEPTH {
            return self.wrong("there are too many choices inside of each other");
        }
        let mut parts = Vec::new();
        let mut words = String::new();
        loop {
            match self.next() {
                None if depth > 0 => return self.wrong("`}` is missing at the end of a choice"),
                Some('}') if depth == 0 => {
                    return self.wrong("there is a `}` without its `{`; write '}' to show it");
                }
                None | Some('}') => break,
                Some('{') => {
                    if !words.is_empty() {
                        parts.push(Part::Words(std::mem::take(&mut words)));
                    }
                    self.take();
                    parts.push(self.value(depth)?);
                }
                Some('#') if in_plural => {
                    if !words.is_empty() {
                        parts.push(Part::Words(std::mem::take(&mut words)));
                    }
                    self.take();
                    parts.push(Part::Count);
                }
                Some('\'') => {
                    self.take();
                    match self.next() {
                        Some('\'') => {
                            self.take();
                            words.push('\'');
                        }
                        // Only in front of these does it mean something, so that "it's" works.
                        Some(c) if matches!(c, '{' | '}') || (c == '#' && in_plural) => loop {
                            match self.take() {
                                None => break,
                                Some('\'') if self.next() == Some('\'') => {
                                    self.take();
                                    words.push('\'');
                                }
                                Some('\'') => break,
                                Some(c) => words.push(c),
                            }
                        },
                        _ => words.push('\''),
                    }
                }
                Some(c) => {
                    self.take();
                    words.push(c);
                }
            }
        }
        if !words.is_empty() {
            parts.push(Part::Words(words));
        }
        Ok(Message(parts))
    }

    /// What is in braces, after the first one.
    fn value(&mut self, depth: usize) -> Read<Part> {
        let start = self.at;
        let name = self.word().to_owned();
        let plain = |c: char| c.is_alphanumeric() || c == '_';
        if name.is_empty() || !name.chars().all(plain) {
            self.at = start;
            return self.wrong("a value needs a name of letters, digits and `_`");
        }
        self.space();
        match self.take() {
            Some('}') => return Ok(Part::Value(name, How::Plain)),
            Some(',') => {}
            _ => return self.wrong(format_args!("`{{{name}` has no end")),
        }
        let kind = self.word().to_owned();
        match &*kind {
            "plural" | "selectordinal" => {
                self.need(',', "after the kind")?;
                return self.plural(name, kind == "selectordinal", depth);
            }
            "select" => {
                self.need(',', "after the kind")?;
                return self.select(name, depth);
            }
            _ => {}
        }
        self.space();
        let mut style = "";
        if self.next() == Some(',') {
            self.take();
            let rest = &self.text[self.at..];
            let end = rest.find(['{', '}']).unwrap_or(rest.len());
            style = rest[..end].trim();
            self.at += end;
        }
        let digits = |style: &str| {
            let zeros = style.strip_prefix('.').unwrap_or("x");
            let right = zeros.bytes().all(|b| b == b'0') && zeros.len() <= 6;
            right.then_some(zeros.len() as u8)
        };
        let how = match &*kind {
            "number" => Style::read(style).map(How::Number),
            "date" => Length::read(style, Length::Full).map(How::Date),
            "time" => Length::read(style, Length::Medium).map(How::Time),
            "duration" if style.is_empty() => Ok(How::Duration(0)),
            "duration" => match digits(style) {
                Some(digits) => Ok(How::Duration(digits)),
                None => Err(format!(
                    "`{style}` is not known for a duration: use .0 to .000000"
                )),
            },
            "list" => match style {
                "" | "and" => Ok(How::List(false)),
                "or" => Ok(How::List(true)),
                _ => Err(format!("a list goes with `and` or `or`, not `{style}`")),
            },
            "particle" => match style.split_once('/') {
                Some((a, b)) => Ok(How::Particle(a.trim().into(), b.trim().into())),
                None => Err("a particle needs two forms such as 은/는".to_owned()),
            },
            _ => Err(format!(
                "there is no kind `{kind}`, only plural, selectordinal, select, number, date, time, duration, list and particle"
            )),
        };
        match how {
            Ok(how) => {
                self.need('}', "at the end of a value")?;
                Ok(Part::Value(name, how))
            }
            Err(error) => self.wrong(error),
        }
    }

    fn plural(&mut self, name: String, ordinal: bool, depth: usize) -> Read<Part> {
        let mut out = Plural {
            name,
            ordinal,
            offset: 0.0,
            exact: Vec::new(),
            forms: Vec::new(),
        };
        loop {
            self.space();
            if self.next() == Some('}') {
                self.take();
                break;
            }
            let word = self.word().to_owned();
            if let Some(offset) = word.strip_prefix("offset:") {
                out.offset = match offset.parse::<f64>() {
                    Ok(offset) if offset.is_finite() => offset,
                    _ => return self.wrong("`offset:` needs a number right after it"),
                };
                continue;
            }
            let exact = word.strip_prefix('=').map(str::parse::<f64>);
            let form = Form::named(&word);
            if !matches!(exact, Some(Ok(_))) && form.is_none() {
                return self.wrong(format_args!(
                    "`{word}` is no form: use zero, one, two, few, many, other or a number such as =0"
                ));
            }
            self.need('{', "after a form")?;
            let message = self.message(depth + 1, true)?;
            self.need('}', "after a form")?;
            let twice = match (exact, form) {
                (Some(Ok(number)), _) => {
                    out.exact.push((number, message));
                    out.exact[..out.exact.len() - 1]
                        .iter()
                        .any(|(n, _)| *n == number)
                }
                (_, Some(form)) => {
                    out.forms.push((form, message));
                    out.forms[..out.forms.len() - 1]
                        .iter()
                        .any(|(f, _)| *f == form)
                }
                _ => false,
            };
            if twice {
                return self.wrong(format_args!("the form `{word}` is there twice"));
            }
        }
        if !out.forms.iter().any(|(form, _)| *form == Form::Other) {
            return self.wrong(format_args!("`{}` needs the form `other`", out.name));
        }
        Ok(Part::Plural(out))
    }

    fn select(&mut self, name: String, depth: usize) -> Read<Part> {
        let mut out: Vec<(String, Message)> = Vec::new();
        loop {
            self.space();
            if self.next() == Some('}') {
                self.take();
                break;
            }
            let word = self.word().to_owned();
            if word.is_empty() {
                return self.wrong("a choice needs a word in front of it");
            }
            if out.iter().any(|(known, _)| *known == word) {
                return self.wrong(format_args!("the choice `{word}` is there twice"));
            }
            self.need('{', "after a choice")?;
            // `#` belongs to numbers only.
            let message = self.message(depth + 1, false)?;
            self.need('}', "after a choice")?;
            out.push((word, message));
        }
        if !out.iter().any(|(word, _)| word == "other") {
            return self.wrong(format_args!("`{name}` needs the choice `other`"));
        }
        Ok(Part::Select(name, out))
    }
}

/// What a message does with a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Needs {
    Anything,
    Number,
    Text,
    List,
}

impl Message {
    /// Reads a text of a table. The error says what is wrong and where.
    pub fn read(text: &str) -> Result<Self, String> {
        Reader { text, at: 0 }.message(0, false)
    }

    /// Words that stand for themselves.
    pub(crate) fn words(text: &str) -> Self {
        Self(vec![Part::Words(text.to_owned())])
    }

    /// The names of the values in it.
    pub fn values(&self) -> BTreeSet<&str> {
        self.needs().into_keys().collect()
    }

    /// Values to try it with: each form that a language has and each choice shows once, up to
    /// `most` of them. The first value that is chosen by changes, and the others stay.
    pub fn examples(&self, language: &Language, most: usize) -> Vec<BTreeMap<String, Value>> {
        let mut usual = BTreeMap::new();
        for (name, needs) in self.needs() {
            let value = match needs {
                Needs::Number => Value::Number(5.0),
                Needs::List => Value::List(vec!["A".into(), "B".into(), "C".into()]),
                Needs::Anything | Needs::Text => Value::Text(name.to_owned()),
            };
            usual.insert(name.to_owned(), value);
        }
        // Words where a date or a time is come from a number of seconds.
        self.walk(&mut |part| {
            if let Part::Value(name, How::Date(_) | How::Time(_) | How::Duration(_)) = part {
                usual.insert(name.clone(), Value::Number(EXAMPLE_TIME));
            }
        });
        let mut choice = None;
        self.walk(&mut |part| match part {
            Part::Plural(plural) if choice.is_none() => {
                let exact = plural.exact.iter().map(|(number, _)| *number);
                let mut values: Vec<f64> = exact.collect();
                let mut seen = BTreeSet::new();
                // Nothing at all is a poor example for a form that other numbers have, too.
                for number in (1..=200).chain([0]) {
                    let number = f64::from(number);
                    let written = Style::default().digits(number - plural.offset);
                    let form = form(language, plural.ordinal, &written);
                    if number >= plural.offset && !values.contains(&number) && seen.insert(form) {
                        values.push(number);
                    }
                }
                values.sort_by(f64::total_cmp);
                let values = values.into_iter().map(Value::Number).collect();
                choice = Some((plural.name.clone(), values));
            }
            Part::Select(name, choices) if choice.is_none() => {
                let words = choices.iter().map(|(word, _)| Value::Text(word.clone()));
                choice = Some((name.clone(), words.collect::<Vec<_>>()));
            }
            _ => {}
        });
        let Some((name, values)) = choice else {
            return vec![usual];
        };
        let with = |value| {
            let mut all = usual.clone();
            all.insert(name.clone(), value);
            all
        };
        values.into_iter().take(most).map(with).collect()
    }

    /// What each value has to be. A name that is used in several ways has the strictest.
    pub(crate) fn needs(&self) -> BTreeMap<&str, Needs> {
        let mut out = BTreeMap::new();
        self.walk(&mut |part| {
            let (name, needs) = match part {
                Part::Value(name, how) => {
                    let needs = match how {
                        How::Plain => Needs::Anything,
                        How::Number(_) | How::Date(_) | How::Time(_) | How::Duration(_) => {
                            Needs::Number
                        }
                        How::List(_) => Needs::List,
                        How::Particle(..) => Needs::Text,
                    };
                    (name, needs)
                }
                Part::Plural(plural) => (&plural.name, Needs::Number),
                Part::Select(name, _) => (name, Needs::Text),
                Part::Words(_) | Part::Count => return,
            };
            let known = out.entry(name.as_str()).or_insert(needs);
            *known = needs.max(*known);
        });
        out
    }

    /// Calls `with` for every part, also those inside of choices.
    pub(crate) fn walk<'a>(&'a self, with: &mut dyn FnMut(&'a Part)) {
        for part in &self.0 {
            with(part);
            match part {
                Part::Plural(plural) => {
                    let exact = plural.exact.iter().map(|(_, message)| message);
                    let forms = plural.forms.iter().map(|(_, message)| message);
                    exact.chain(forms).for_each(|message| message.walk(with));
                }
                Part::Select(_, choices) => {
                    choices.iter().for_each(|(_, message)| message.walk(with));
                }
                _ => {}
            }
        }
    }

    /// Fills in the values. One that is missing is shown by its name in braces.
    pub(crate) fn show(&self, values: &BTreeMap<String, Value>, show: &Show<'_>) -> String {
        let mut out = String::new();
        self.put(values, show, None, &mut out);
        out
    }

    fn put(
        &self,
        values: &BTreeMap<String, Value>,
        show: &Show<'_>,
        count: Option<f64>,
        out: &mut String,
    ) {
        for part in &self.0 {
            if out.len() > MAX_SHOWN {
                return;
            }
            match part {
                Part::Words(words) => *out += words,
                Part::Count => {
                    let count = count.unwrap_or_default();
                    *out += &Style::default().write(count, show.customs);
                }
                Part::Value(name, how) => match values.get(name) {
                    Some(value) => {
                        let written = write(value, how, show, out);
                        *out += &written;
                    }
                    None => *out += &format!("{{{name}}}"),
                },
                Part::Plural(plural) => {
                    let Some(number) = values.get(&plural.name).and_then(number) else {
                        *out += &format!("{{{}}}", plural.name);
                        continue;
                    };
                    let rest = number - plural.offset;
                    let exact = plural.exact.iter().find(|(exact, _)| *exact == number);
                    let of = |wanted: Form| plural.forms.iter().find(|(form, _)| *form == wanted);
                    let message = exact.map(|(_, message)| message).or_else(|| {
                        let written = Style::default().digits(rest);
                        let form = form(show.language, plural.ordinal, &written);
                        of(form)
                            .or_else(|| of(Form::Other))
                            .map(|(_, message)| message)
                    });
                    if let Some(message) = message {
                        message.put(values, show, Some(rest), out);
                    }
                }
                Part::Select(name, choices) => {
                    let word = match values.get(name) {
                        Some(Value::Number(number)) => number.to_string(),
                        Some(Value::Text(text)) => (show.words)(text),
                        _ => String::new(),
                    };
                    let of = |wanted: &str| choices.iter().find(|(word, _)| word == wanted);
                    if let Some((_, message)) = of(&word).or_else(|| of("other")) {
                        message.put(values, show, count, out);
                    }
                }
            }
        }
    }
}

/// Texts that are numbers count as such, because fields and names of files give texts.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => Some(*number),
        Value::Text(text) => text.trim().parse().ok(),
        // How many there are.
        Value::List(items) => Some(items.len() as f64),
    }
}

/// `before` is the text in front of the value.
fn write(value: &Value, how: &How, show: &Show<'_>, before: &str) -> String {
    let plain = |value: &Value| match value {
        Value::Number(number) => Style::default().write(*number, show.customs),
        Value::Text(text) => apart((show.words)(text), show.language),
        Value::List(_) => String::new(),
    };
    let in_numbers =
        |write: &dyn Fn(f64) -> String| number(value).map_or_else(|| plain(value), write);
    match how {
        How::Number(style) => in_numbers(&|number| style.write(number, show.customs)),
        How::Date(length) => in_numbers(&|number| write_date(number, *length, show.customs)),
        How::Time(length) => in_numbers(&|number| write_time(number, *length, show.customs)),
        How::Duration(digits) => {
            in_numbers(&|number| write_duration(number, *digits, show.customs))
        }
        How::Particle(consonant, vowel) => {
            let word = match value {
                Value::List(_) => before.to_owned(),
                value => plain(value),
            };
            particle(&word, consonant, vowel).to_owned()
        }
        How::Plain | How::List(_) => match value {
            Value::List(items) => {
                let items: Vec<String> = items.iter().map(plain).collect();
                let or = matches!(how, How::List(true));
                customs::of(show.customs.as_str()).list(&items, or)
            }
            value => plain(value),
        },
    }
}

/// Keeps a name that is written in the other direction from mixing with the words around it.
fn apart(text: String, language: &Language) -> String {
    let other = |c: char| {
        let right =
            matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}');
        right != language.is_right_to_left() && (right || c.is_alphabetic())
    };
    if text.contains(other) {
        return format!("\u{2068}{text}\u{2069}");
    }
    text
}

/// The Korean particle that goes with the sound that a word ends with.
fn particle<'a>(word: &str, consonant: &'a str, vowel: &'a str) -> &'a str {
    let ends = |c: char| match c {
        // Syllables are in the order of their last sound, and the first of 28 has none. 으로 and 로
        // go by whether there is one other than ㄹ, which is the eighth.
        '가'..='힣' => {
            let last = (c as u32 - '가' as u32) % 28;
            Some(last != 0 && !(last == 8 && vowel == "로"))
        }
        // As they are read: 영 일 이 삼 사 오 육 칠 팔 구.
        '0' | '3' | '6' => Some(true),
        '1' | '7' | '8' => Some(vowel != "로"),
        '2' | '4' | '5' | '9' => Some(false),
        // As the names of the letters: 엘 엠 엔 아르.
        'l' | 'L' => Some(vowel != "로"),
        'm' | 'M' | 'n' | 'N' => Some(true),
        c if c.is_alphabetic() => Some(false),
        _ => None,
    };
    match word.chars().rev().find_map(ends) {
        Some(true) => consonant,
        _ => vowel,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(text: &str, language: &str, values: &[(&str, Value)]) -> String {
        let language = Language::new(language).unwrap();
        let values = values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()));
        let show = Show {
            language: &language,
            customs: &language,
            words: &|text| text.to_owned(),
        };
        let message = Message::read(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        message
            .show(&values.collect(), &show)
            .replace('\u{a0}', " ")
    }

    fn count(text: &str, language: &str, count: f64) -> String {
        show(text, language, &[("n", count.into())])
    }

    #[test]
    fn words_go_with_the_number() {
        let en = "{n, plural, =0 {no keys} one {# key} other {# keys}}";
        assert_eq!(count(en, "en", 0.0), "no keys");
        assert_eq!(count(en, "en", 1.0), "1 key");
        assert_eq!(count(en, "en", 1234.0), "1,234 keys");
        assert_eq!(count(en, "en", 1.5), "1.5 keys");
        let ru = "{n, plural, one {# ключ} few {# ключа} many {# ключей} other {# ключа}}";
        for (number, is) in [
            (1.0, "1 ключ"),
            (3.0, "3 ключа"),
            (11.0, "11 ключей"),
            (21.0, "21 ключ"),
            (1.5, "1,5 ключа"),
        ] {
            assert_eq!(count(ru, "ru", number), is);
        }
        // French has one for nought, and a form of its own for whole millions.
        let fr = "{n, plural, one {# clé} many {# de clés} other {# clés}}";
        assert_eq!(count(fr, "fr", 0.0), "0 clé");
        assert_eq!(
            count(fr, "fr", 1_000_000.0).replace('\u{202f}', " "),
            "1 000 000 de clés"
        );
        let place = "{n, selectordinal, one {#st} two {#nd} few {#rd} other {#th}}";
        let places: Vec<_> = [1.0, 2.0, 3.0, 4.0, 11.0, 22.0]
            .map(|n| count(place, "en", n))
            .into();
        assert_eq!(places, ["1st", "2nd", "3rd", "4th", "11th", "22nd"]);
        // A form that the text does not have is `other`.
        assert_eq!(count("{n, plural, other {# ключ.}}", "ru", 1.0), "1 ключ.");
    }

    #[test]
    fn choices_can_be_inside_of_choices() {
        let text = "{who, select, female {Sie hat} male {Er hat} other {Hat}} \
                    {n, plural, offset:1 =1 {nur {thing}} one {{thing} und # Ding} other {{thing} und # Dinge}}";
        let shown = |who: &str, n: f64| {
            show(
                text,
                "de",
                &[
                    ("who", who.into()),
                    ("n", n.into()),
                    ("thing", "Gold".into()),
                ],
            )
        };
        assert_eq!(shown("female", 1.0), "Sie hat nur Gold");
        assert_eq!(shown("male", 2.0), "Er hat Gold und 1 Ding");
        assert_eq!(shown("", 5.0), "Hat Gold und 4 Dinge");
        // The number of the plural around it, not of the choice.
        let text = "{n, plural, other {{on, select, true {{n}!} other {#}}}}";
        assert_eq!(
            show(text, "en", &[("n", 2.0.into()), ("on", true.into())]),
            "2!"
        );
    }

    #[test]
    fn values_in_the_way_of_the_language() {
        let values = [
            ("part", Value::from(0.256)),
            ("time", 83.456.into()),
            ("day", 895_849_445.0.into()),
            (
                "names",
                Value::List(vec!["Ann".into(), "Bo".into(), 3.0.into()]),
            ),
        ];
        let text = "{part, number, percent} {time, duration, .00} {day, date, long} {day, time, short} {names} {names, list, or}";
        assert_eq!(
            show(text, "de", &values),
            "26 % 1:23,45 22. Mai 1998 15:04 Ann, Bo und 3 Ann, Bo oder 3"
        );
        assert_eq!(
            show("{names, plural, one {one} other {#}}", "en", &values),
            "3"
        );
        // What is missing or of another kind can be seen.
        assert_eq!(
            show("a {b} {c, number}", "en", &[("c", "x".into())]),
            "a {b} x"
        );
        assert_eq!(show("{b, plural, other {x}}", "en", &[]), "{b}");
        assert_eq!(
            show("{b, plural, one {x} other {y}}", "en", &[("b", "1".into())]),
            "x"
        );
    }

    #[test]
    fn apostrophes_work_as_in_the_icu() {
        assert_eq!(show("it's '{'here'}' ''x''", "en", &[]), "it's {here} 'x'");
        assert_eq!(show("'{a} it''s' b", "en", &[]), "{a} it's b");
        assert_eq!(show("# '#'", "en", &[]), "# '#'");
        assert_eq!(count("{n, plural, other {'#'#}}", "en", 1.0), "#1");
    }

    #[test]
    fn korean_particles() {
        let shown = |word: &str| show("{w}{w, particle, 은/는}", "ko", &[("w", word.into())]);
        assert_eq!(
            shown("사람").replace(['\u{2068}', '\u{2069}'], ""),
            "사람은"
        );
        assert_eq!(
            shown("사자").replace(['\u{2068}', '\u{2069}'], ""),
            "사자는"
        );
        let to = |word: &str| particle(word, "으로", "로").to_owned();
        assert_eq!([to("집"), to("서울"), to("학교")], ["으로", "로", "로"]);
        assert_eq!(
            show("{n}{n, particle, 이/가}", "ko", &[("n", 3.0.into())]),
            "3이"
        );
    }

    #[test]
    fn names_keep_their_direction() {
        let shown = |text, language, name: &str| show(text, language, &[("name", name.into())]);
        assert_eq!(shown("{name}!", "en", "Ann"), "Ann!");
        assert_eq!(shown("{name}!", "en", "דנה"), "\u{2068}דנה\u{2069}!");
        assert_eq!(shown("{name}!", "he", "Ann"), "\u{2068}Ann\u{2069}!");
        assert_eq!(shown("{name}!", "he", "דנה"), "דנה!");
        assert_eq!(shown("{name}!", "he", "12"), "12!");
    }

    #[test]
    fn mistakes_have_a_place() {
        for (text, part) in [
            (
                "a } b",
                "without its `{`; write '}' to show it (at letter 3)",
            ),
            ("{", "needs a name"),
            ("{a", "`{a` has no end"),
            ("{a b}", "`{a` has no end"),
            ("{a, plurals, other {x}}", "no kind `plurals`"),
            ("{a, plural, one {x}}", "needs the form `other`"),
            (
                "{a, plural, one {x} one {y} other {z}}",
                "`one` is there twice",
            ),
            ("{a, plural, some {x}}", "`some` is no form"),
            ("{a, plural, other {x}", "is no form"),
            ("{a, plural, other {x", "`}` is missing"),
            ("{a, select, male {x}}", "needs the choice `other`"),
            ("{a, select, {x}}", "needs a word"),
            ("{a, number, half}", "no style for a number"),
            ("{a, date, tiny}", "not one of short, medium, long, full"),
            ("{a, time, long}", "not one of short, medium"),
            ("{a, duration, 2}", "not known for a duration"),
            ("{a, list, nor}", "`and` or `or`"),
            ("{a, particle, 은}", "two forms"),
            ("{a-b}", "needs a name"),
        ] {
            let error = Message::read(text).unwrap_err();
            assert!(error.contains(part), "{text}: {error}");
        }
        let deep = "{a, select, other {".repeat(20) + &"}}".repeat(20);
        assert!(Message::read(&deep).unwrap_err().contains("too many"));
    }
}
