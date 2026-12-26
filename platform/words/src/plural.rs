//! Which form of a word goes with a number, by the rules of the Unicode CLDR.

use std::collections::HashMap;
use std::sync::LazyLock;

use crate::language::Language;

/// Forms that languages have for amounts. Most have only some of them, and all have the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Form {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl Form {
    pub const ALL: [(&'static str, Self); 6] = [
        ("zero", Self::Zero),
        ("one", Self::One),
        ("two", Self::Two),
        ("few", Self::Few),
        ("many", Self::Many),
        ("other", Self::Other),
    ];

    pub fn word(self) -> &'static str {
        Self::ALL[self as usize].0
    }

    pub fn named(word: &str) -> Option<Self> {
        Self::ALL.iter().find(|(w, _)| *w == word).map(|(_, f)| *f)
    }
}

/// What the rules ask about a number, as it is written. "1.50" is another thing than "1.5".
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Operands {
    /// The number without a sign.
    pub n: f64,
    /// What is before the decimal point.
    pub i: f64,
    /// How many digits are after it, with and without zeros at the end, and these digits as
    /// numbers.
    pub v: f64,
    pub w: f64,
    pub f: f64,
    pub t: f64,
}

impl Operands {
    /// From plain digits with at most one point, such as `12.50`.
    pub fn new(written: &str) -> Self {
        let (whole, after) = written.split_once('.').unwrap_or((written, ""));
        let short = after.trim_end_matches('0');
        let number = |digits: &str| digits.parse().unwrap_or(0.0);
        Self {
            n: number(written),
            i: number(whole),
            v: after.len() as f64,
            w: short.len() as f64,
            f: number(after),
            t: number(short),
        }
    }
}

/// `n % 10 = 2..4,7`
#[derive(Debug)]
struct Relation {
    operand: u8,
    modulo: Option<f64>,
    is: bool,
    ranges: Vec<(f64, f64)>,
}

impl Relation {
    fn read(text: &str) -> Option<Self> {
        let (left, is, right) = match text.split_once("!=") {
            Some((left, right)) => (left, false, right),
            None => text
                .split_once('=')
                .map(|(left, right)| (left, true, right))?,
        };
        let (operand, modulo) = match left.split_once('%') {
            Some((operand, modulo)) => (operand, Some(modulo.trim().parse().ok()?)),
            None => (left, None),
        };
        let range = |text: &str| {
            let (from, to) = text.split_once("..").unwrap_or((text, text));
            Some((from.trim().parse().ok()?, to.trim().parse().ok()?))
        };
        Some(Self {
            operand: *operand.trim().as_bytes().first()?,
            modulo,
            is,
            ranges: right.split(',').map(range).collect::<Option<_>>()?,
        })
    }

    fn holds(&self, of: &Operands) -> bool {
        let value = match self.operand {
            b'n' => of.n,
            b'i' => of.i,
            b'v' => of.v,
            b'w' => of.w,
            b'f' => of.f,
            b't' => of.t,
            // `e` and `c` are for numbers such as "1.2 million", which nothing here writes.
            _ => 0.0,
        };
        let value = self.modulo.map_or(value, |modulo| value % modulo);
        // Ranges have only the whole numbers in them.
        let within =
            |(from, to): &(f64, f64)| value.fract() == 0.0 && *from <= value && value <= *to;
        self.ranges.iter().any(within) == self.is
    }
}

#[derive(Debug, Default)]
struct Rules {
    /// Each with the groups that it is enough for one of to hold.
    forms: Vec<(Form, Vec<Vec<Relation>>)>,
}

impl Rules {
    fn form(&self, of: &Operands) -> Form {
        let holds = |any: &[Vec<Relation>]| any.iter().any(|all| all.iter().all(|r| r.holds(of)));
        let found = self.forms.iter().find(|(_, any)| holds(any));
        found.map_or(Form::Other, |(form, _)| *form)
    }

    fn all(&self) -> Vec<Form> {
        let forms = self.forms.iter().map(|(form, _)| *form);
        forms.chain([Form::Other]).collect()
    }
}

struct All {
    rules: Vec<Rules>,
    /// Places in `rules` by the code of the language, for amounts and for places in an order.
    by_code: [HashMap<&'static str, usize>; 2],
}

static ALL: LazyLock<All> = LazyLock::new(|| {
    let mut out = All {
        rules: Vec::new(),
        by_code: [HashMap::new(), HashMap::new()],
    };
    for line in include_str!("../data/plurals.txt").lines() {
        let mut fields = line.split('\t');
        let into = match fields.next() {
            Some("cardinal") => &mut out.by_code[0],
            Some("ordinal") => &mut out.by_code[1],
            _ => continue,
        };
        let languages = fields.next().unwrap_or_default();
        into.extend(languages.split(' ').map(|code| (code, out.rules.len())));
        let forms = fields.filter_map(|rule| {
            let (form, condition) = rule.split_once(": ")?;
            let all = |all: &str| all.split(" and ").map(Relation::read).collect();
            let any = condition.split(" or ").map(all).collect::<Option<_>>();
            debug_assert!(any.is_some(), "{condition}");
            Some((Form::named(form)?, any?))
        });
        out.rules.push(Rules {
            forms: forms.collect(),
        });
    }
    out
});

fn rules(language: &Language, ordinal: bool) -> &'static Rules {
    static NONE: Rules = Rules { forms: Vec::new() };
    let of = &ALL.by_code[usize::from(ordinal)];
    let mut at = Some(language.as_str());
    while let Some(code) = at {
        if let Some(&at) = of.get(code) {
            return &ALL.rules[at];
        }
        // Scripts and regions count the same unless there is something else in the table.
        at = code.rsplit_once('-').map(|(code, _)| code);
    }
    &NONE
}

/// The form for a number that is written like this.
pub fn form(language: &Language, ordinal: bool, written: &str) -> Form {
    rules(language, ordinal).form(&Operands::new(written))
}

/// The forms that a language has for amounts, such as one and other.
pub fn forms(language: &Language) -> Vec<Form> {
    rules(language, false).all()
}

/// The forms that a language has for places in an order, such as 1st, 2nd, 3rd and 4th.
pub fn ordinal_forms(language: &Language) -> Vec<Form> {
    rules(language, true).all()
}
