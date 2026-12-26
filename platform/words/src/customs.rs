//! How numbers, dates and lists are written, from `data/languages.txt`.

use std::collections::HashMap;
use std::sync::LazyLock;

/// The ways of one language.
#[derive(Debug, Default)]
pub struct Customs {
    /// Of the language in itself.
    pub name: &'static str,
    pub right_to_left: bool,
    pub decimal: &'static str,
    pub group: &'static str,
    pub minus: &'static str,
    pub plus: &'static str,
    pub percent: &'static str,
    pub zero: char,
    /// How many digits have to be before the first mark between groups.
    pub before_group: usize,
    /// Patterns for a number, a percentage and a price.
    pub patterns: [&'static str; 3],
    /// Signs of currencies whose sign is not their code.
    pub money: Vec<(&'static str, &'static str)>,
    /// As they are inside of a date, and shorter.
    pub months: [[&'static str; 12]; 2],
    /// As they are on their own.
    pub months_alone: [&'static str; 12],
    /// From Sunday on, and shorter.
    pub days: [[&'static str; 7]; 2],
    /// Before and after noon.
    pub halves: [&'static str; 2],
    /// Short, medium, long and full.
    pub dates: [&'static str; 4],
    /// Without and with seconds.
    pub times: [&'static str; 2],
    /// Patterns for two things, and for the start, the middle and the end of more.
    pub and: [&'static str; 4],
    pub or: [&'static str; 4],
}

struct All {
    /// By code. The value is the parent, which may be `und` for none.
    parents: HashMap<&'static str, &'static str>,
    customs: HashMap<&'static str, Customs>,
}

static ALL: LazyLock<All> = LazyLock::new(|| read(include_str!("../data/languages.txt")));

fn read(text: &'static str) -> All {
    let mut parents = HashMap::new();
    let mut customs = HashMap::new();
    let mut code = "";
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let mut fields = line.split('\t');
        let what = fields.next().unwrap_or_default();
        let rest: Vec<&'static str> = fields.collect();
        fn all<const N: usize>(from: &[&'static str]) -> [&'static str; N] {
            std::array::from_fn(|at| from.get(at).copied().unwrap_or_default())
        }
        match what {
            "parent" => {
                parents.extend(rest[1..].iter().map(|child| (*child, rest[0])));
                continue;
            }
            "language" => {
                code = rest[0];
                let name = rest[1];
                customs.insert(
                    code,
                    Customs {
                        name,
                        ..Customs::default()
                    },
                );
                continue;
            }
            _ => {}
        }
        let Some(of) = customs.get_mut(code) else {
            continue;
        };
        match what {
            "right-to-left" => of.right_to_left = true,
            "symbols" => {
                let [decimal, group, minus, plus, percent, zero, before] = all(&rest);
                (of.decimal, of.group, of.minus) = (decimal, group, minus);
                (of.plus, of.percent) = (plus, percent);
                of.zero = zero.chars().next().unwrap_or('0');
                of.before_group = before.parse().unwrap_or(1);
            }
            "numbers" => of.patterns = all(&rest),
            "money" => {
                of.money = rest
                    .iter()
                    .filter_map(|sign| sign.split_once('='))
                    .collect()
            }
            "months" => (of.months[0], of.months_alone) = (all(&rest), all(&rest)),
            "months-short" => of.months[1] = all(&rest),
            "months-alone" => of.months_alone = all(&rest),
            "days" => of.days[0] = all(&rest),
            "days-short" => of.days[1] = all(&rest),
            "halves" => of.halves = all(&rest),
            "dates" => of.dates = all(&rest),
            "times" => of.times = all(&rest),
            "and" => of.and = all(&rest),
            "or" => of.or = all(&rest),
            _ => debug_assert!(false, "unknown line `{what}`"),
        }
    }
    All { parents, customs }
}

/// Every language whose ways are known, with its own name for itself.
pub fn all_languages() -> impl Iterator<Item = (&'static str, &'static str)> {
    ALL.customs
        .iter()
        .map(|(code, customs)| (*code, customs.name))
}

/// The next more general language.
pub fn parent(code: &str) -> Option<&str> {
    match ALL.parents.get(code) {
        Some(&"und") => None,
        Some(parent) => Some(parent),
        None => code.rsplit_once('-').map(|(parent, _)| parent),
    }
}

/// The ways of exactly this language, if they are known.
pub fn exactly(code: &str) -> Option<&'static Customs> {
    ALL.customs.get(code)
}

/// The ways of the nearest language that is known. English for one that nobody has heard of.
pub fn of(code: &str) -> &'static Customs {
    let mut at = Some(code);
    while let Some(code) = at {
        if let Some(found) = exactly(code) {
            return found;
        }
        at = parent(code);
    }
    // Without the table there would be no languages at all.
    static NONE: LazyLock<Customs> = LazyLock::new(Customs::default);
    exactly("en").unwrap_or(&NONE)
}

impl Customs {
    /// Writes digits in the way of the language.
    pub fn digits(&self, text: &str) -> String {
        if self.zero == '0' {
            return text.to_owned();
        }
        let own = |c: char| match c.to_digit(10) {
            Some(digit) => char::from_u32(self.zero as u32 + digit).unwrap_or(c),
            None => c,
        };
        text.chars().map(own).collect()
    }

    /// Puts names together: "a, b and c".
    pub fn list(&self, items: &[String], or: bool) -> String {
        let [two, start, middle, end] = if or { &self.or } else { &self.and };
        let put = |pattern: &str, a: &str, b: &str| {
            // The names themselves may have braces in them.
            let mut out = String::with_capacity(pattern.len() + a.len() + b.len());
            let mut rest = pattern;
            while let Some(at) = rest.find('{') {
                out += &rest[..at];
                out += if rest[at..].starts_with("{0}") { a } else { b };
                rest = rest.get(at + 3..).unwrap_or_default();
            }
            out + rest
        };
        match items {
            [] => String::new(),
            [only] => only.clone(),
            [a, b] => put(two, a, b),
            [first, between @ .., last] => {
                // From the end, because each pattern has all that follows in its second place.
                let (nearly, between) = between.split_last().unwrap_or((first, &[]));
                let mut out = put(end, nearly, last);
                for item in between.iter().rev() {
                    out = put(middle, item, &out);
                }
                put(start, first, &out)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_is_complete() {
        assert_eq!(ALL.customs.len(), 69);
        for (code, of) in &ALL.customs {
            let texts = [of.name, of.decimal, of.group, of.minus, of.plus, of.percent];
            let texts = (texts.into_iter().chain(of.patterns).chain(of.halves))
                .chain(of.months.into_iter().flatten())
                .chain(of.days.into_iter().flatten())
                .chain(of.months_alone)
                .chain(of.dates.into_iter().chain(of.times));
            for text in texts {
                assert!(!text.is_empty(), "{code}");
            }
            for pattern in of.and.into_iter().chain(of.or) {
                assert!(pattern.contains("{0}") && pattern.contains("{1}"), "{code}");
            }
            assert!(of.before_group >= 1);
            // The table and the short list in `language.rs` agree.
            let language = crate::Language::new(code).unwrap();
            assert_eq!(language.is_right_to_left(), of.right_to_left, "{code}");
        }
    }

    #[test]
    fn lists() {
        let list = |code: &str, items: &[&str], or: bool| {
            let items: Vec<_> = items.iter().map(|item| (*item).to_owned()).collect();
            of(code).list(&items, or)
        };
        let five = ["a", "b", "c", "d", "e"];
        assert_eq!(list("en", &[], false), "");
        assert_eq!(list("en", &five[..1], false), "a");
        assert_eq!(list("en", &five[..2], false), "a and b");
        assert_eq!(list("en", &five[..3], false), "a, b, and c");
        assert_eq!(list("en-GB", &five, false), "a, b, c, d and e");
        assert_eq!(list("de", &five, true), "a, b, c, d oder e");
        assert_eq!(list("ja", &five[..3], false), "a、b、c");
        assert_eq!(list("de", &["{1}", "{0}"], false), "{1} und {0}");
    }
}
