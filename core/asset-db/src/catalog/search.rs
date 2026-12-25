//! Searching the catalogue with a short text, like `oak kind:texture width>=2048 -label:old`.
//!
//! * Words must all be in the path. `"two words"` belong together.
//! * `kind:model`, `in:folder`, `label:hero`, `ext:png`
//! * `uses:oak.png` and `usedby:level_1` follow the chain through other files.
//! * `is:unused`, `is:missing` (needs a file that is not there), `is:broken`, `is:labelled`
//! * `size>10mb`, `age<2d`, and every number a file's format reports, such as `width` or `seconds`
//! * `-` or `not` in front turns a part around, `or` is between choices, and `( )` group them.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::str::FromStr;
use std::sync::Arc;

use super::{Catalog, Entry, Fact, file_name};
use crate::AssetKind;

#[derive(Clone, Debug, PartialEq)]
enum Test {
    All(Vec<Test>),
    Any(Vec<Test>),
    Not(Box<Test>),
    Word(String),
    Kind(AssetKind),
    In(String),
    Label(String),
    Extension(String),
    Uses(String),
    UsedBy(String),
    Unused,
    Missing,
    Broken,
    Labelled,
    Compare(Number, Compare, f64),
    Text(String, String),
}

#[derive(Clone, Debug, PartialEq)]
enum Number {
    Size,
    /// Seconds since the last change.
    Age,
    Fact(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Compare {
    Less,
    AtMost,
    Equal,
    AtLeast,
    More,
}

/// A search that has been understood. Make one with `"oak kind:texture".parse()`.
#[derive(Clone, Debug, PartialEq)]
pub struct Query(Test);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// Names that start with the words first, then names that have them, then the rest.
    #[default]
    Best,
    Name,
    Path,
    Kind,
    /// Largest first.
    Size,
    /// Newest first.
    Changed,
    /// Highest first, and files without this number last.
    Fact(String),
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Open,
    Close,
    Or,
    Not,
    /// The text, and how many bytes at its start were outside quotes.
    Term(String, usize),
}

fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '(' | ')' => {
                chars.next();
                out.push(if c == '(' { Token::Open } else { Token::Close });
            }
            '-' => {
                chars.next();
                out.push(Token::Not);
            }
            _ => {
                let (mut term, mut plain, mut quoted) = (String::new(), None, false);
                while let Some(&c) = chars.peek() {
                    if c == '"' {
                        quoted = !quoted;
                        plain.get_or_insert(term.len());
                    } else if !quoted && (c.is_whitespace() || matches!(c, '(' | ')')) {
                        break;
                    } else {
                        term.push(c);
                    }
                    chars.next();
                }
                let plain = plain.unwrap_or(term.len());
                out.push(match term.as_str() {
                    "or" | "OR" | "|" if plain > 0 => Token::Or,
                    "not" | "NOT" if plain > 0 => Token::Not,
                    _ => Token::Term(term, plain),
                });
            }
        }
    }
    out
}

/// Reads choices between `or`. Half-typed text is fine: a missing `)` or word is left out.
fn choices(tokens: &mut std::iter::Peekable<std::vec::IntoIter<Token>>) -> Result<Test, String> {
    let mut any = Vec::new();
    let mut all = Vec::new();
    let mut not = false;
    while let Some(token) = tokens.next() {
        let test = match token {
            Token::Close => break,
            Token::Not => {
                not = !not;
                continue;
            }
            Token::Or => {
                not = false;
                if !all.is_empty() {
                    any.push(Test::All(std::mem::take(&mut all)));
                }
                continue;
            }
            Token::Open => choices(tokens)?,
            Token::Term(text, plain) => match term(&text, plain)? {
                Some(test) => test,
                None => {
                    not = false;
                    continue;
                }
            },
        };
        all.push(if std::mem::take(&mut not) {
            Test::Not(Box::new(test))
        } else {
            test
        });
    }
    if any.is_empty() {
        return Ok(Test::All(all));
    }
    if !all.is_empty() {
        any.push(Test::All(all));
    }
    Ok(Test::Any(any))
}

fn term(text: &str, plain: usize) -> Result<Option<Test>, String> {
    let Some(at) = text[..plain].find([':', '<', '>', '=']) else {
        let word = text.to_lowercase().replace('\\', "/");
        return Ok((!word.is_empty()).then_some(Test::Word(word)));
    };
    let (name, rest) = (text[..at].to_lowercase(), &text[at..]);
    let (compare, value) = [
        (">=", Compare::AtLeast),
        ("<=", Compare::AtMost),
        (">", Compare::More),
        ("<", Compare::Less),
        (":", Compare::Equal),
        ("=", Compare::Equal),
    ]
    .into_iter()
    .find_map(|(sign, compare)| rest.strip_prefix(sign).map(|value| (compare, value)))
    .ok_or("a comparison is not complete")?;
    let value = value.trim().to_lowercase();
    if value.is_empty() || name.is_empty() {
        return Ok(None);
    }
    let test = match name.as_str() {
        "kind" | "type" => Test::Kind(kind(&value).ok_or_else(|| {
            format!("`{value}` is not a kind. Use texture, model, material, sound, bank, animation, effect, decal, mind, menu, level, script, part or other")
        })?),
        "in" | "folder" => Test::In(value.replace('\\', "/").trim_matches('/').to_owned()),
        "label" | "tag" => Test::Label(value),
        "ext" => Test::Extension(value.trim_start_matches('.').to_owned()),
        "uses" => Test::Uses(value.replace('\\', "/")),
        "usedby" => Test::UsedBy(value.replace('\\', "/")),
        "is" => match value.as_str() {
            "unused" => Test::Unused,
            "missing" => Test::Missing,
            "broken" => Test::Broken,
            "labelled" | "labeled" | "tagged" => Test::Labelled,
            _ => {
                return Err(format!(
                    "`is:{value}` is not known. Use unused, missing, broken or labelled"
                ));
            }
        },
        _ => {
            let number = match name.as_str() {
                "size" => Number::Size,
                "age" => Number::Age,
                _ => Number::Fact(name.clone()),
            };
            match (amount(&number, &value), compare) {
                (Some(amount), _) => Test::Compare(number, compare, amount),
                (None, Compare::Equal) if matches!(number, Number::Fact(_)) => {
                    Test::Text(name, value)
                }
                _ => return Err(format!("`{value}` is not an amount for `{name}`")),
            }
        }
    };
    Ok(Some(test))
}

fn kind(value: &str) -> Option<AssetKind> {
    Some(match value {
        "image" | "picture" => AssetKind::Texture,
        "model" => AssetKind::Mesh,
        "sound" => AssetKind::Audio,
        "level" => AssetKind::Scene,
        "bank" => AssetKind::SoundBank,
        "menu" => AssetKind::Screen,
        "cutscene" => AssetKind::Sequence,
        "part" | "cad" => AssetKind::BrepPart,
        "other" => AssetKind::Generic,
        _ => AssetKind::from_str(value).ok()?,
    })
}

fn amount(number: &Number, value: &str) -> Option<f64> {
    let split = value
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(value.len());
    let (digits, unit) = value.split_at(split);
    let factor = match (number, unit.trim()) {
        (_, "") => 1.0,
        (Number::Size, "k" | "kb") => 1024.0,
        (Number::Size, "m" | "mb") => 1024.0 * 1024.0,
        (Number::Size, "g" | "gb") => 1024.0 * 1024.0 * 1024.0,
        (Number::Age, "s") => 1.0,
        (Number::Age, "m" | "min") => 60.0,
        (Number::Age, "h") => 3600.0,
        (Number::Age, "d") => 86_400.0,
        (Number::Age, "w") => 7.0 * 86_400.0,
        (Number::Fact(_), "k") => 1e3,
        (Number::Fact(_), "m") => 1e6,
        _ => return None,
    };
    digits.parse::<f64>().ok().map(|n| n * factor)
}

impl FromStr for Query {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let mut tokens = tokens(text).into_iter().peekable();
        let mut all = Vec::new();
        // A `)` too many ends a group early. What follows still counts.
        while tokens.peek().is_some() {
            all.push(choices(&mut tokens)?);
        }
        Ok(Self(match all.len() {
            1 => all.remove(0),
            _ => Test::All(all),
        }))
    }
}

impl Query {
    /// The words that rank the results.
    fn words(&self) -> Vec<&str> {
        fn collect<'a>(test: &'a Test, out: &mut Vec<&'a str>) {
            match test {
                Test::All(tests) | Test::Any(tests) => {
                    tests.iter().for_each(|test| collect(test, out));
                }
                Test::Word(word) => out.push(word),
                _ => {}
            }
        }
        let mut out = Vec::new();
        collect(&self.0, &mut out);
        out
    }
}

/// A test with everything looked up that does not depend on the single file.
enum Ready<'a> {
    All(Vec<Ready<'a>>),
    Any(Vec<Ready<'a>>),
    Not(Box<Ready<'a>>),
    Paths(HashSet<&'a str>),
    Simple(&'a Test),
}

impl Catalog {
    /// Files that match, best first. `now` is in nanoseconds since 1970, like
    /// [`Entry::modified`], and only matters for `age`.
    pub fn search(&self, query: &Query, sort: &Sort, now: u64) -> Vec<Arc<Entry>> {
        let ready = self.prepare(&query.0);
        let entries = &self.listing.entries;
        let mut found: Vec<u32> = (0..entries.len() as u32)
            .filter(|&i| self.matches(&ready, &entries[i as usize], now))
            .collect();
        let entry = |i: u32| &entries[i as usize];
        match sort {
            Sort::Best => {
                let words = query.words();
                if !words.is_empty() {
                    found.sort_by_cached_key(|&i| {
                        let name = file_name(&entry(i).lower);
                        let rank = |word: &&str| {
                            if name.starts_with(*word) {
                                0
                            } else if name.contains(*word) {
                                1
                            } else {
                                2_u32
                            }
                        };
                        // Entries are in path order already, and the sort keeps that.
                        (words.iter().map(rank).sum::<u32>(), name.len())
                    });
                }
            }
            Sort::Name => found.sort_unstable_by_key(|&i| self.listing.name_ranks[i as usize]),
            Sort::Path => found.sort_unstable_by_key(|&i| self.listing.path_ranks[i as usize]),
            Sort::Kind => found.sort_by_key(|&i| entry(i).kind),
            Sort::Size => found.sort_by_key(|&i| std::cmp::Reverse(entry(i).bytes)),
            Sort::Changed => found.sort_by_key(|&i| std::cmp::Reverse(entry(i).modified)),
            Sort::Fact(name) => {
                let value = |i: u32| match entry(i).fact(name) {
                    Some(Fact::Number(value)) => *value,
                    _ => f64::NEG_INFINITY,
                };
                found.sort_by(|&a, &b| value(b).total_cmp(&value(a)));
            }
        }
        found.into_iter().map(|i| entry(i).clone()).collect()
    }

    fn prepare<'a>(&'a self, test: &'a Test) -> Ready<'a> {
        let each = |tests: &'a [Test]| tests.iter().map(|test| self.prepare(test)).collect();
        let paths = |entries: Vec<&'a Arc<Entry>>| {
            Ready::Paths(entries.into_iter().map(|e| e.path.as_str()).collect())
        };
        match test {
            Test::All(tests) => Ready::All(each(tests)),
            Test::Any(tests) => Ready::Any(each(tests)),
            Test::Not(test) => Ready::Not(Box::new(self.prepare(test))),
            Test::Uses(text) => {
                // Also finds what needs a file that is gone.
                let used: Vec<&str> = self
                    .listing
                    .users
                    .keys()
                    .filter(|path| path.to_lowercase().contains(text))
                    .map(String::as_str)
                    .collect();
                paths(self.everything_using(&used))
            }
            Test::UsedBy(text) => {
                let users: Vec<&str> = self
                    .listing
                    .entries
                    .iter()
                    .filter(|e| !e.uses.is_empty() && e.lower.contains(text))
                    .map(|e| e.path.as_str())
                    .collect();
                paths(self.everything_used_by(&users))
            }
            Test::Label(text) => Ready::Paths(
                self.labels
                    .iter()
                    .filter(|(_, labels)| labels.iter().any(|l| l.to_lowercase() == *text))
                    .map(|(path, _)| path.as_str())
                    .collect(),
            ),
            Test::Missing => paths(
                self.listing
                    .missing
                    .iter()
                    .flat_map(|path| self.used_by(path))
                    .collect(),
            ),
            simple => Ready::Simple(simple),
        }
    }

    fn matches(&self, test: &Ready, entry: &Entry, now: u64) -> bool {
        match test {
            Ready::All(tests) => tests.iter().all(|test| self.matches(test, entry, now)),
            Ready::Any(tests) => tests.iter().any(|test| self.matches(test, entry, now)),
            Ready::Not(test) => !self.matches(test, entry, now),
            Ready::Paths(paths) => paths.contains(entry.path.as_str()),
            Ready::Simple(test) => match test {
                Test::Word(word) => entry.lower.contains(word),
                Test::Kind(kind) => entry.kind == *kind,
                Test::In(folder) => {
                    folder.is_empty()
                        || entry
                            .lower
                            .strip_prefix(folder)
                            .is_some_and(|rest| rest.starts_with('/'))
                }
                Test::Extension(extension) => entry.extension() == extension,
                Test::Unused => self.is_unused(entry),
                Test::Broken => entry.problem.is_some(),
                Test::Labelled => self.labels.contains_key(&entry.path),
                Test::Compare(number, compare, value) => {
                    let found = match number {
                        Number::Size => entry.bytes as f64,
                        Number::Age => now.saturating_sub(entry.modified) as f64 / 1e9,
                        Number::Fact(name) => match entry.fact(name) {
                            Some(Fact::Number(found)) => *found,
                            _ => return false,
                        },
                    };
                    match compare {
                        Compare::Less => found < *value,
                        Compare::AtMost => found <= *value,
                        Compare::Equal => found == *value,
                        Compare::AtLeast => found >= *value,
                        Compare::More => found > *value,
                    }
                }
                Test::Text(name, value) => {
                    matches!(entry.fact(name), Some(Fact::Text(text)) if text.to_lowercase() == *value)
                }
                // Looked up in `prepare`.
                Test::All(_)
                | Test::Any(_)
                | Test::Not(_)
                | Test::Uses(_)
                | Test::UsedBy(_)
                | Test::Missing
                | Test::Label(_) => false,
            },
        }
    }
}

/// Orders `wall2` before `wall10`, and ignores upper and lower case unless that is all that differs.
pub fn natural_order(a: &str, b: &str) -> Ordering {
    let order = if a.is_ascii() && b.is_ascii() {
        natural_bytes(a.as_bytes(), b.as_bytes())
    } else {
        natural_bytes(a.to_lowercase().as_bytes(), b.to_lowercase().as_bytes())
    };
    order.then_with(|| a.cmp(b))
}

fn natural_bytes(mut a: &[u8], mut b: &[u8]) -> Ordering {
    fn number<'a>(text: &mut &'a [u8]) -> &'a [u8] {
        let end = text.iter().position(|c| !c.is_ascii_digit());
        let (digits, rest) = text.split_at(end.unwrap_or(text.len()));
        *text = rest;
        let zeros = digits.iter().take_while(|&&c| c == b'0').count();
        &digits[zeros..]
    }
    loop {
        let order = match (a.first(), b.first()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (x, y) = (number(&mut a), number(&mut b));
                x.len().cmp(&y.len()).then_with(|| x.cmp(y))
            }
            (Some(x), Some(y)) => {
                (a, b) = (&a[1..], &b[1..]);
                x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase())
            }
            _ => return a.len().cmp(&b.len()),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}
