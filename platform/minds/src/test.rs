//! Questions about what somebody knows, such as `health < 20` or `distance target < 5`.

use std::fmt;

use foundation::json::{JsonValue, parse_json, to_json_canonical};
use foundation::json_form::Form;

use crate::def::Value;

/// Something with a value of its own at every moment.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Measure {
    /// What is remembered under a name.
    Key(String),
    /// Metres to the entity or point under a name.
    Distance(String),
    /// Whether nothing is between its eyes and that.
    Sees(String),
    /// Whether a way leads there.
    Reaches(String),
    /// Seconds since the value under a name last changed.
    Age(String),
}

type Named = (&'static str, fn(String) -> Measure);

const MEASURES: [Named; 4] = [
    ("distance", Measure::Distance),
    ("sees", Measure::Sees),
    ("reaches", Measure::Reaches),
    ("age", Measure::Age),
];

impl Measure {
    pub fn key(&self) -> &str {
        match self {
            Self::Key(key)
            | Self::Distance(key)
            | Self::Sees(key)
            | Self::Reaches(key)
            | Self::Age(key) => key,
        }
    }

    /// Whether it can change although nothing under any name does.
    pub fn moves(&self) -> bool {
        !matches!(self, Self::Key(_))
    }

    fn word(&self) -> &'static str {
        match self {
            Self::Key(_) => "",
            Self::Distance(_) => "distance ",
            Self::Sees(_) => "sees ",
            Self::Reaches(_) => "reaches ",
            Self::Age(_) => "age ",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// It is there, and neither `false` nor 0.
    Is,
    IsNot,
    Same,
    Other,
    Less,
    AtMost,
    More,
    AtLeast,
}

const OPS: [(&str, Op); 6] = [
    ("=", Op::Same),
    ("!=", Op::Other),
    ("<", Op::Less),
    ("<=", Op::AtMost),
    (">", Op::More),
    (">=", Op::AtLeast),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Test {
    pub of: Measure,
    pub op: Op,
    /// What it is compared with. [`Op::Is`] and [`Op::IsNot`] have none.
    pub than: Option<Value>,
}

/// Names are of letters, digits and `_`, as in scripts.
pub(crate) fn is_name(text: &str) -> bool {
    let mut letters = text.chars();
    letters
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && letters.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Test {
    /// Something that is there and neither `false` nor 0.
    pub fn is(key: &str) -> Self {
        Self {
            of: Measure::Key(key.to_owned()),
            op: Op::Is,
            than: None,
        }
    }

    /// Reads it as people write it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let wrong = || {
            format!(
                "`{text}`: needs something like `target`, `not target`, `health < 20` or \
                 `distance target < 5`"
            )
        };
        let (not, rest) = match text.trim().strip_prefix("not ") {
            Some(rest) => (true, rest.trim()),
            None => (false, text.trim()),
        };
        let (word, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let after = after.trim_start();
        let begins = MEASURES.iter().find(|(name, _)| *name == word);
        let measured =
            begins.filter(|_| after.starts_with(|c: char| c.is_alphabetic() || c == '_'));
        let (of, rest) = match measured {
            Some((_, of)) => {
                let end = after.find(|c: char| c.is_whitespace() || "=!<>".contains(c));
                let (key, rest) = after.split_at(end.unwrap_or(after.len()));
                (of(key.to_owned()), rest)
            }
            None => {
                let end = rest.find(|c: char| c.is_whitespace() || "=!<>".contains(c));
                let (key, rest) = rest.split_at(end.unwrap_or(rest.len()));
                (Measure::Key(key.to_owned()), rest)
            }
        };
        if !is_name(of.key()) || of.key() == "not" {
            return Err(wrong());
        }
        let rest = rest.trim();
        if rest.is_empty() {
            let op = if not { Op::IsNot } else { Op::Is };
            return Ok(Self { of, op, than: None });
        }
        let end = rest.find(|c| !"=!<>".contains(c)).ok_or_else(wrong)?;
        let (sign, than) = rest.split_at(end);
        let op = OPS.iter().find(|(known, _)| *known == sign);
        let (_, op) = op.filter(|_| !not).ok_or_else(wrong)?;
        let than = parse_json(than.trim()).map_err(|_| wrong())?;
        let than = Value::read(&than).map_err(|_| wrong())?;
        let orders = !matches!(op, Op::Same | Op::Other);
        if orders && !matches!(than, Value::Number(_)) {
            return Err(format!(
                "`{text}`: only numbers are more or less than others"
            ));
        }
        Ok(Self {
            of,
            op: *op,
            than: Some(than),
        })
    }

    /// Whether it holds for a value. What is not there is nothing else than not there.
    pub fn holds(&self, value: Option<&Value>) -> bool {
        let there = match value {
            None | Some(Value::Bool(false)) => false,
            Some(Value::Number(number)) => *number != 0.0,
            Some(_) => true,
        };
        let number = |value: Option<&Value>| match value {
            Some(Value::Number(number)) => Some(*number),
            _ => None,
        };
        let order = |holds: fn(f64, f64) -> bool| {
            let pair = number(value).zip(number(self.than.as_ref()));
            pair.is_some_and(|(a, b)| holds(a, b))
        };
        match self.op {
            Op::Is => there,
            Op::IsNot => !there,
            Op::Same => value == self.than.as_ref(),
            Op::Other => value != self.than.as_ref(),
            Op::Less => order(|a, b| a < b),
            Op::AtMost => order(|a, b| a <= b),
            Op::More => order(|a, b| a > b),
            Op::AtLeast => order(|a, b| a >= b),
        }
    }
}

impl fmt::Display for Test {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (word, key) = (self.of.word(), self.of.key());
        match self.op {
            Op::Is => write!(f, "{word}{key}"),
            Op::IsNot => write!(f, "not {word}{key}"),
            op => {
                let sign = OPS.iter().find(|(_, known)| *known == op);
                let sign = sign.map_or("=", |(sign, _)| sign);
                let than = self.than.as_ref().map(Value::write);
                let than = than.map(|than| to_json_canonical(&than).unwrap_or_default());
                write!(f, "{word}{key} {sign} {}", than.unwrap_or_default())
            }
        }
    }
}

impl Form for Test {
    fn read(value: &JsonValue) -> Result<Self, String> {
        Self::parse(value.as_str().ok_or("needs text")?)
    }
    fn write(&self) -> JsonValue {
        JsonValue::String(self.to_string())
    }
}

impl Form for Measure {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let test = Test::parse(value.as_str().ok_or("needs text")?)?;
        match test.op {
            Op::Is => Ok(test.of),
            _ => Err("needs a name, or something like `distance target`".into()),
        }
    }
    fn write(&self) -> JsonValue {
        JsonValue::String(format!("{}{}", self.word(), self.key()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_are_read_and_written_alike() {
        for text in [
            "target",
            "not target",
            "health < 20",
            "health >= 0.5",
            "mode = \"angry\"",
            "mode != \"angry\"",
            "ready = true",
            "distance target < 5",
            "not sees target",
            "sees target",
            "reaches post",
            "age target > 3",
            "distance > 5",
            "sees",
        ] {
            assert_eq!(Test::parse(text).unwrap().to_string(), text);
        }
        assert_eq!(
            Test::parse("  health<20 ").unwrap().to_string(),
            "health < 20"
        );
        assert_eq!(
            Test::parse("distance target<5").unwrap().of,
            Measure::Distance("target".into())
        );
        for wrong in [
            "",
            "not",
            "health <",
            "health < \"much\"",
            "health ~ 3",
            "3 < 4",
            "not health < 3",
            "a b",
            "x = [",
        ] {
            assert!(Test::parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn what_is_not_there_is_no_number() {
        let holds =
            |text: &str, value: Option<Value>| Test::parse(text).unwrap().holds(value.as_ref());
        let number = |n| Some(Value::Number(n));
        assert!(holds("health < 20", number(19.0)));
        assert!(!holds("health < 20", number(20.0)));
        assert!(!holds("health < 20", None));
        assert!(!holds("health >= 20", None));
        assert!(holds("not health", None) && holds("not health", number(0.0)));
        assert!(holds("mode != \"calm\"", None));
        assert!(holds("mode = \"calm\"", Some(Value::Text("calm".into()))));
        assert!(holds("target", Some(Value::Entity(0))));
        assert!(!holds("ready", Some(Value::Bool(false))));
    }
}
