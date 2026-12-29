//! Searching the catalogue with a short text, like `oak kind:texture width>=2048 -label:old`.
//!
//! * Words must all be in the path. `"two words"` belong together.
//! * `kind:model`, `in:folder`, `label:hero`, `ext:png`
//! * `uses:oak.png` and `usedby:level_1` follow the chain through other files.
//! * `is:unused`, `is:missing` (needs a file that is not there), `is:broken`, `is:labelled`
//! * `size>10mb`, `age<2d`, and every number a file's format reports, such as `width` or `seconds`
//! * `-` or `not` in front turns a part around, `or` is between choices, and `( )` group them.

use std::cmp::Ordering;
use std::str::FromStr;
use std::sync::Arc;

use super::{Catalog, Entry, Fact};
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
    /// Sorted, deduplicated entry indices matching a precomputed predicate.
    Indices(Vec<u32>),
    Simple(&'a Test),
}

impl Ready<'_> {
    /// Approximate evaluation cost so `All` runs cheap, selective checks first.
    fn cost(&self) -> u8 {
        match self {
            Ready::Indices(_) => 0,
            Ready::Simple(t) => match t {
                Test::Kind(_) | Test::Broken | Test::Unused | Test::Labelled => 1,
                Test::In(_) | Test::Extension(_) => 2,
                Test::Compare(Number::Size | Number::Age, _, _) => 3,
                Test::Word(_) => 4,
                Test::Compare(Number::Fact(_), _, _) | Test::Text(_, _) => 5,
                _ => 6,
            },
            Ready::Not(inner) => inner.cost().saturating_add(1),
            Ready::Any(_) => 7,
            Ready::All(_) => 8,
        }
    }

    fn is_match_all(&self) -> bool {
        matches!(self, Ready::All(tests) if tests.is_empty())
    }
}

/// Zero-allocation case-insensitive substring check for ASCII needles/haystacks.
#[inline]
fn contains_icase(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = needle_lower.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        let first = nb[0];
        let limit = hb.len() - nb.len();
        let mut i = 0;
        while i <= limit {
            if hb[i].to_ascii_lowercase() == first {
                let mut k = 1;
                while k < nb.len() && hb[i + k].to_ascii_lowercase() == nb[k] {
                    k += 1;
                }
                if k == nb.len() {
                    return true;
                }
            }
            i += 1;
        }
        false
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

impl Catalog {
    /// Files that match, best first. `now` is in nanoseconds since 1970, like
    /// [`Entry::modified`], and only matters for `age`.
    pub fn search(&self, query: &Query, sort: &Sort, now: u64) -> Vec<Arc<Entry>> {
        let ready = self.prepare(&query.0);
        let entries = &self.listing.entries;
        let all_match = ready.is_match_all();

        // Fast path: empty query with pre-sorted listings needs no filtering or sorting.
        if all_match {
            match sort {
                Sort::Best => return entries.clone(),
                Sort::Name => {
                    return self
                        .listing
                        .by_name
                        .iter()
                        .map(|&i| entries[i as usize].clone())
                        .collect();
                }
                Sort::Path => {
                    return self
                        .listing
                        .by_path
                        .iter()
                        .map(|&i| entries[i as usize].clone())
                        .collect();
                }
                _ => {}
            }
        }

        let mut found: Vec<u32> = if all_match {
            (0..entries.len() as u32).collect()
        } else if let Ready::Indices(ids) = &ready {
            ids.clone()
        } else if let Ready::All(tests) = &ready {
            // If any conjunct is a precomputed index set, iterate only its smallest set.
            let seed = tests
                .iter()
                .enumerate()
                .filter_map(|(pos, t)| match t {
                    Ready::Indices(ids) => Some((pos, ids)),
                    _ => None,
                })
                .min_by_key(|(_, ids)| ids.len());
            if let Some((seed_pos, ids)) = seed {
                let mut out = Vec::with_capacity(ids.len());
                for &i in ids {
                    let entry = &entries[i as usize];
                    if tests
                        .iter()
                        .enumerate()
                        .all(|(pos, t)| pos == seed_pos || self.matches(t, i as usize, entry, now))
                    {
                        out.push(i);
                    }
                }
                out
            } else {
                let mut out = Vec::new();
                for (i, entry) in entries.iter().enumerate() {
                    if tests.iter().all(|t| self.matches(t, i, entry, now)) {
                        out.push(i as u32);
                    }
                }
                out
            }
        } else {
            let mut out = Vec::new();
            for (i, entry) in entries.iter().enumerate() {
                if self.matches(&ready, i, entry, now) {
                    out.push(i as u32);
                }
            }
            out
        };

        let entry = |i: u32| &entries[i as usize];
        match sort {
            Sort::Best => {
                let words = query.words();
                if !words.is_empty() && found.len() > 1 {
                    let mut keyed: Vec<(u32, u32, u32)> = found
                        .into_iter()
                        .map(|i| {
                            let name = self.listing.lower_name(i as usize);
                            let mut rank_sum = 0_u32;
                            for &word in &words {
                                let r = if word.len() == 1 {
                                    let b = word.as_bytes()[0];
                                    let nb = name.as_bytes();
                                    if nb.first() == Some(&b) {
                                        0
                                    } else if nb.contains(&b) {
                                        1
                                    } else {
                                        2
                                    }
                                } else if name.starts_with(word) {
                                    0
                                } else if name.contains(word) {
                                    1
                                } else {
                                    2
                                };
                                rank_sum += r;
                            }
                            // Entries are in path order already, and `i` preserves that on ties.
                            (rank_sum, name.len() as u32, i)
                        })
                        .collect();
                    keyed.sort_unstable();
                    return keyed
                        .into_iter()
                        .map(|(_, _, i)| entry(i).clone())
                        .collect();
                }
            }
            Sort::Name => {
                if found.len() == entries.len() {
                    return self
                        .listing
                        .by_name
                        .iter()
                        .map(|&i| entries[i as usize].clone())
                        .collect();
                }
                let ranks = &self.listing.name_ranks;
                found.sort_unstable_by_key(|&i| ranks[i as usize]);
            }
            Sort::Path => {
                if found.len() == entries.len() {
                    return self
                        .listing
                        .by_path
                        .iter()
                        .map(|&i| entries[i as usize].clone())
                        .collect();
                }
                let ranks = &self.listing.path_ranks;
                found.sort_unstable_by_key(|&i| ranks[i as usize]);
            }
            Sort::Kind => {
                let mut keyed: Vec<(AssetKind, u32)> =
                    found.into_iter().map(|i| (entry(i).kind, i)).collect();
                keyed.sort_unstable();
                return keyed.into_iter().map(|(_, i)| entry(i).clone()).collect();
            }
            Sort::Size => {
                let mut keyed: Vec<(u64, u32)> = found
                    .into_iter()
                    .map(|i| (u64::MAX - entry(i).bytes, i))
                    .collect();
                keyed.sort_unstable();
                return keyed.into_iter().map(|(_, i)| entry(i).clone()).collect();
            }
            Sort::Changed => {
                let mut keyed: Vec<(u64, u32)> = found
                    .into_iter()
                    .map(|i| (u64::MAX - entry(i).modified, i))
                    .collect();
                keyed.sort_unstable();
                return keyed.into_iter().map(|(_, i)| entry(i).clone()).collect();
            }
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
        match test {
            Test::All(tests) => {
                let mut prepared: Vec<Ready<'a>> =
                    tests.iter().map(|test| self.prepare(test)).collect();
                if prepared.len() > 1 {
                    prepared.sort_by_key(Ready::cost);
                }
                Ready::All(prepared)
            }
            Test::Any(tests) => Ready::Any(tests.iter().map(|test| self.prepare(test)).collect()),
            Test::Not(test) => Ready::Not(Box::new(self.prepare(test))),
            Test::Uses(text) => {
                // Also finds what needs a file that is gone.
                let used: Vec<&str> = self
                    .listing
                    .users
                    .keys()
                    .filter(|path| contains_icase(path, text))
                    .map(String::as_str)
                    .collect();
                Ready::Indices(self.everything_using_indices(&used))
            }
            Test::UsedBy(text) => {
                let users: Vec<&str> = self
                    .listing
                    .entries
                    .iter()
                    .filter(|e| !e.uses.is_empty() && e.lower.contains(text.as_str()))
                    .map(|e| e.path.as_str())
                    .collect();
                Ready::Indices(self.everything_used_by_indices(&users))
            }
            Test::Label(text) => {
                let mut ids = Vec::new();
                for (path, labels) in self.labels.iter() {
                    if labels.iter().any(|l| {
                        if l.is_ascii() && text.is_ascii() {
                            l.eq_ignore_ascii_case(text)
                        } else {
                            l.to_lowercase() == *text
                        }
                    }) && let Some(idx) = self.index(path)
                    {
                        ids.push(idx as u32);
                    }
                }
                ids.sort_unstable();
                Ready::Indices(ids)
            }
            Test::Missing => {
                let mut ids = Vec::new();
                for path in &self.listing.missing {
                    if let Some(list) = self.listing.users.get(path) {
                        ids.extend_from_slice(list);
                    }
                }
                ids.sort_unstable();
                ids.dedup();
                Ready::Indices(ids)
            }
            simple => Ready::Simple(simple),
        }
    }

    fn matches(&self, test: &Ready, index: usize, entry: &Entry, now: u64) -> bool {
        match test {
            Ready::All(tests) => tests
                .iter()
                .all(|test| self.matches(test, index, entry, now)),
            Ready::Any(tests) => tests
                .iter()
                .any(|test| self.matches(test, index, entry, now)),
            Ready::Not(test) => !self.matches(test, index, entry, now),
            Ready::Indices(ids) => ids.binary_search(&(index as u32)).is_ok(),
            Ready::Simple(test) => match test {
                Test::Word(word) => {
                    if word.len() == 1 {
                        entry.lower.as_bytes().contains(&word.as_bytes()[0])
                    } else {
                        entry.lower.contains(word.as_str())
                    }
                }
                Test::Kind(kind) => entry.kind == *kind,
                Test::In(folder) => {
                    folder.is_empty()
                        || (entry.lower.starts_with(folder.as_str())
                            && entry.lower.as_bytes().get(folder.len()) == Some(&b'/'))
                }
                Test::Extension(extension) => entry.extension() == extension,
                Test::Unused => self.is_unused_index(index, entry),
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
                    matches!(entry.fact(name), Some(Fact::Text(text)) if if text.is_ascii() && value.is_ascii() {
                        text.eq_ignore_ascii_case(value)
                    } else {
                        text.to_lowercase() == *value
                    })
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

/// Faster natural order for strings that are already lowercased (`Entry::lower`).
#[inline]
pub(super) fn natural_order_lower(a: &str, b: &str) -> Ordering {
    natural_bytes_lower(a.as_bytes(), b.as_bytes()).then_with(|| a.cmp(b))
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

#[inline]
fn natural_number<'a>(text: &mut &'a [u8]) -> &'a [u8] {
    let mut end = 0;
    while end < text.len() && text[end].is_ascii_digit() {
        end += 1;
    }
    let (digits, rest) = text.split_at(end);
    *text = rest;
    let mut zeros = 0;
    while zeros < digits.len() && digits[zeros] == b'0' {
        zeros += 1;
    }
    &digits[zeros..]
}

fn natural_bytes_lower(mut a: &[u8], mut b: &[u8]) -> Ordering {
    loop {
        let common = a.len().min(b.len());
        let mut i = 0;
        while i < common {
            let x = a[i];
            let y = b[i];
            if x != y || x.is_ascii_digit() {
                break;
            }
            i += 1;
        }
        a = &a[i..];
        b = &b[i..];
        let order = match (a.first(), b.first()) {
            (Some(&x), Some(&y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (nx, ny) = (natural_number(&mut a), natural_number(&mut b));
                nx.len().cmp(&ny.len()).then_with(|| nx.cmp(ny))
            }
            (Some(&x), Some(&y)) => {
                a = &a[1..];
                b = &b[1..];
                x.cmp(&y)
            }
            _ => return a.len().cmp(&b.len()),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

fn natural_bytes(mut a: &[u8], mut b: &[u8]) -> Ordering {
    loop {
        let order = match (a.first(), b.first()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (x, y) = (natural_number(&mut a), natural_number(&mut b));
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
