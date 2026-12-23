//! Strict parser for the flat TOML subset used by hand-written config files.
//!
//! Accepted: `key = value` lines, single-level `[section]` headers, `#` comments, and values that
//! are basic `"strings"`, decimal or `0x` integers, floats, booleans, or arrays of those (arrays
//! may span lines and end with a trailing comma). Line endings may be LF or CRLF.
//!
//! Everything else is an error carrying a 1-based line number, never a silent fallback. That
//! includes TOML features outside the subset: dotted or quoted keys, `[a.b]`, `[[array]]` tables,
//! inline tables, nested arrays, literal `'strings'`, multi-line strings, dates, `nan` and `inf`.
//!
//! [`crate::native::parse_flat_toml`] is the separate, more lenient reader for `forge.toml`.

use std::collections::BTreeMap;
use std::fmt;

/// Default for [`FlatTomlOptions::max_bytes`], matching the `max_config_bytes` used by crate configs.
pub const DEFAULT_MAX_BYTES: usize = 65_536;

/// Which `[section]` headers a document may contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionPolicy<'a> {
    /// Accept any well-formed section name.
    Any,
    /// Accept only these names. An empty slice rejects every section header.
    Only(&'a [&'a str]),
}

/// Parser limits and strictness settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlatTomlOptions<'a> {
    /// Largest accepted document in bytes (inclusive).
    pub max_bytes: usize,
    pub sections: SectionPolicy<'a>,
    /// Accept unquoted words such as `mode = fast` as strings. This is not valid TOML, so it is off
    /// by default. Words start with an ASCII letter or `_` and continue with ASCII letters, digits
    /// or `_ - . / :`. `nan`, `inf` and miscased booleans such as `True` stay errors.
    pub allow_bare_strings: bool,
}

impl Default for FlatTomlOptions<'_> {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_BYTES,
            sections: SectionPolicy::Any,
            allow_bare_strings: false,
        }
    }
}

/// A parse error and the 1-based line it occurred on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatTomlError {
    pub line: usize,
    pub kind: FlatTomlErrorKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlatTomlErrorKind {
    /// The document exceeds `max_bytes`. The line is the one that crosses the limit.
    TooLarge {
        len: usize,
        max: usize,
    },
    /// A control character other than tab, or a carriage return not followed by a line feed.
    ControlCharacter(char),
    InvalidKey(String),
    InvalidSection(String),
    ExpectedEquals {
        key: String,
    },
    MissingValue {
        key: String,
    },
    DuplicateKey {
        key: String,
        first_line: usize,
    },
    /// A section is opened twice, or shares its name with a root key.
    DuplicateSection {
        section: String,
        first_line: usize,
    },
    UnknownSection(String),
    /// Reported by [`FlatTomlSection::reject_unknown_keys`].
    UnknownKey(String),
    UnterminatedString,
    /// The line is the one holding the opening bracket.
    UnterminatedArray,
    InvalidEscape(String),
    /// An unquoted value that is not a boolean, a number, or a permitted bare string.
    InvalidValue(String),
    InvalidNumber(String),
    NonFiniteNumber(String),
    /// An integer outside `i64`, or a float that overflows, or underflows to zero.
    NumberOutOfRange(String),
    /// Array elements not separated by a comma, or a comma without an element.
    MalformedArray(String),
    TrailingContent(String),
    /// Valid TOML that is outside the supported subset.
    Unsupported(&'static str),
}

impl fmt::Display for FlatTomlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use FlatTomlErrorKind as K;
        write!(f, "line {}: ", self.line)?;
        match &self.kind {
            K::TooLarge { len, max } => {
                write!(f, "document is {len} bytes, limit is {max}")
            }
            K::ControlCharacter(c) => write!(f, "control character {c:?} is not allowed"),
            K::InvalidKey(text) => write!(f, "invalid key at {text:?}"),
            K::InvalidSection(text) => write!(f, "invalid section header {text:?}"),
            K::ExpectedEquals { key } => write!(f, "expected `=` after key `{key}`"),
            K::MissingValue { key } => write!(f, "missing value for key `{key}`"),
            K::DuplicateKey { key, first_line } => {
                write!(
                    f,
                    "duplicate key `{key}`, first defined on line {first_line}"
                )
            }
            K::DuplicateSection {
                section,
                first_line,
            } => {
                write!(
                    f,
                    "duplicate section `{section}`, first defined on line {first_line}"
                )
            }
            K::UnknownSection(name) => write!(f, "unknown section `{name}`"),
            K::UnknownKey(key) => write!(f, "unknown key `{key}`"),
            K::UnterminatedString => f.write_str("unterminated string"),
            K::UnterminatedArray => f.write_str("unterminated array"),
            K::InvalidEscape(seq) => write!(f, "invalid escape sequence {seq:?}"),
            K::InvalidValue(text) => write!(f, "invalid value {text:?}"),
            K::InvalidNumber(text) => write!(f, "invalid number {text:?}"),
            K::NonFiniteNumber(text) => write!(f, "non-finite number {text:?}"),
            K::NumberOutOfRange(text) => write!(f, "number {text:?} is out of range"),
            K::MalformedArray(text) => write!(f, "malformed array at {text:?}"),
            K::TrailingContent(text) => write!(f, "unexpected content {text:?}"),
            K::Unsupported(what) => write!(f, "{what} not supported"),
        }
    }
}

impl std::error::Error for FlatTomlError {}

#[derive(Debug, Clone, PartialEq)]
pub enum FlatTomlValue {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Array(Vec<FlatTomlValue>),
}

/// Accessors return `None` on any type mismatch; an integer is not converted to a float.
impl FlatTomlValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[FlatTomlValue]> {
        match self {
            Self::Array(v) => Some(v),
            _ => None,
        }
    }
}

/// A value and the 1-based line of its key, so callers can report range errors precisely.
#[derive(Debug, Clone, PartialEq)]
pub struct FlatTomlEntry {
    pub line: usize,
    pub value: FlatTomlValue,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlatTomlSection {
    /// Line of the `[section]` header, or 1 for the root section.
    pub line: usize,
    pub entries: BTreeMap<String, FlatTomlEntry>,
}

impl FlatTomlSection {
    fn new(line: usize) -> Self {
        Self {
            line,
            entries: BTreeMap::new(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&FlatTomlValue> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// Fail on the first key, in document order, that is not in `allowed`.
    pub fn reject_unknown_keys(&self, allowed: &[&str]) -> Result<(), FlatTomlError> {
        let unknown = self
            .entries
            .iter()
            .filter(|(key, _)| !allowed.contains(&key.as_str()))
            .min_by_key(|(_, entry)| entry.line);
        match unknown {
            Some((key, entry)) => Err(FlatTomlError {
                line: entry.line,
                kind: FlatTomlErrorKind::UnknownKey(key.clone()),
            }),
            None => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlatToml {
    /// Keys that appear before any section header.
    pub root: FlatTomlSection,
    pub sections: BTreeMap<String, FlatTomlSection>,
}

impl FlatToml {
    /// Look up a key in a named section.
    pub fn get(&self, section: &str, key: &str) -> Option<&FlatTomlValue> {
        self.sections.get(section)?.get(key)
    }
}

/// Parse a flat TOML document. An empty document is valid and has no entries.
pub fn parse(text: &str, options: &FlatTomlOptions<'_>) -> Result<FlatToml, FlatTomlError> {
    check_text(text, options.max_bytes)?;

    let mut parser = Parser {
        rest: text,
        line: 1,
        allow_bare_strings: options.allow_bare_strings,
    };
    let mut doc = FlatToml {
        root: FlatTomlSection::new(1),
        sections: BTreeMap::new(),
    };
    let mut current: Option<String> = None;

    loop {
        parser.skip_blank_lines();
        if parser.rest.is_empty() {
            return Ok(doc);
        }
        let line = parser.line;
        if parser.rest.starts_with('[') {
            let name = parser.section_header()?;
            if let SectionPolicy::Only(allowed) = options.sections
                && !allowed.contains(&name.as_str())
            {
                return Err(parser.error(FlatTomlErrorKind::UnknownSection(name)));
            }
            let first_line = doc
                .sections
                .get(&name)
                .map(|section| section.line)
                .or_else(|| doc.root.entries.get(&name).map(|entry| entry.line));
            if let Some(first_line) = first_line {
                return Err(parser.error(FlatTomlErrorKind::DuplicateSection {
                    section: name,
                    first_line,
                }));
            }
            doc.sections
                .insert(name.clone(), FlatTomlSection::new(line));
            current = Some(name);
        } else {
            let key = parser.key()?;
            let section = match &current {
                Some(name) => doc
                    .sections
                    .get_mut(name)
                    .expect("current section was inserted when its header was parsed"),
                None => &mut doc.root,
            };
            if let Some(first) = section.entries.get(&key) {
                return Err(parser.error(FlatTomlErrorKind::DuplicateKey {
                    key,
                    first_line: first.line,
                }));
            }
            let value = parser.entry_value(&key)?;
            section.entries.insert(key, FlatTomlEntry { line, value });
        }
        parser.end_of_line()?;
    }
}

/// Enforce the size limit and reject control characters anywhere, including inside comments.
fn check_text(text: &str, max_bytes: usize) -> Result<(), FlatTomlError> {
    if text.len() > max_bytes {
        let accepted = &text.as_bytes()[..max_bytes];
        return Err(FlatTomlError {
            line: 1 + accepted.iter().filter(|&&b| b == b'\n').count(),
            kind: FlatTomlErrorKind::TooLarge {
                len: text.len(),
                max: max_bytes,
            },
        });
    }
    let mut line = 1;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => line += 1,
            '\t' => {}
            '\r' if chars.peek() == Some(&'\n') => {}
            c if c.is_control() => {
                return Err(FlatTomlError {
                    line,
                    kind: FlatTomlErrorKind::ControlCharacter(c),
                });
            }
            _ => {}
        }
    }
    Ok(())
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Cursor over text already vetted by [`check_text`], so every `\r` starts a CRLF pair.
struct Parser<'a> {
    rest: &'a str,
    line: usize,
    allow_bare_strings: bool,
}

impl<'a> Parser<'a> {
    fn error(&self, kind: FlatTomlErrorKind) -> FlatTomlError {
        FlatTomlError {
            line: self.line,
            kind,
        }
    }

    /// Remaining text on the current line, shortened for use in messages.
    fn snippet(&self) -> String {
        let line = self.rest.lines().next().unwrap_or("").trim_end();
        line.chars().take(40).collect()
    }

    fn eat(&mut self, prefix: &str) -> bool {
        match self.rest.strip_prefix(prefix) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn take_while(&mut self, accept: impl Fn(char) -> bool) -> &'a str {
        let end = self.rest.find(|c| !accept(c)).unwrap_or(self.rest.len());
        let (taken, rest) = self.rest.split_at(end);
        self.rest = rest;
        taken
    }

    fn skip_spaces(&mut self) {
        self.take_while(|c| c == ' ' || c == '\t');
    }

    /// Skip spaces and a comment, stopping at the line break or the end of input.
    fn skip_spaces_and_comment(&mut self) {
        self.skip_spaces();
        if self.rest.starts_with('#') {
            self.take_while(|c| c != '\r' && c != '\n');
        }
    }

    fn eat_newline(&mut self) -> bool {
        let found = self.eat("\n") || self.eat("\r\n");
        self.line += usize::from(found);
        found
    }

    fn at_line_end(&self) -> bool {
        self.rest.is_empty() || self.rest.starts_with(['\r', '\n'])
    }

    fn skip_blank_lines(&mut self) {
        loop {
            self.skip_spaces_and_comment();
            if !self.eat_newline() {
                return;
            }
        }
    }

    fn end_of_line(&mut self) -> Result<(), FlatTomlError> {
        self.skip_spaces_and_comment();
        if self.eat_newline() || self.rest.is_empty() {
            Ok(())
        } else {
            Err(self.error(FlatTomlErrorKind::TrailingContent(self.snippet())))
        }
    }

    fn section_header(&mut self) -> Result<String, FlatTomlError> {
        let header = self.snippet();
        if self.rest.starts_with("[[") {
            return Err(self.error(FlatTomlErrorKind::Unsupported("arrays of tables are")));
        }
        self.eat("[");
        self.skip_spaces();
        let name = self.take_while(is_key_char);
        self.skip_spaces();
        if !name.is_empty() && self.rest.starts_with('.') {
            return Err(self.error(FlatTomlErrorKind::Unsupported("dotted section names are")));
        }
        if name.is_empty() || !self.eat("]") {
            return Err(self.error(FlatTomlErrorKind::InvalidSection(header)));
        }
        Ok(name.to_string())
    }

    fn key(&mut self) -> Result<String, FlatTomlError> {
        if self.rest.starts_with(['"', '\'']) {
            return Err(self.error(FlatTomlErrorKind::Unsupported("quoted keys are")));
        }
        let start = self.snippet();
        let key = self.take_while(is_key_char);
        if key.is_empty() {
            return Err(self.error(FlatTomlErrorKind::InvalidKey(start)));
        }
        if self.rest.starts_with('.') {
            return Err(self.error(FlatTomlErrorKind::Unsupported("dotted keys are")));
        }
        // A symbol glued to the key (`a$b = 1`) is a bad key, not a missing `=`.
        if !self.at_line_end() && !self.rest.starts_with([' ', '\t', '=', '#']) {
            return Err(self.error(FlatTomlErrorKind::InvalidKey(start)));
        }
        Ok(key.to_string())
    }

    fn entry_value(&mut self, key: &str) -> Result<FlatTomlValue, FlatTomlError> {
        self.skip_spaces();
        if !self.eat("=") {
            return Err(self.error(FlatTomlErrorKind::ExpectedEquals {
                key: key.to_string(),
            }));
        }
        self.skip_spaces();
        if self.at_line_end() || self.rest.starts_with('#') {
            return Err(self.error(FlatTomlErrorKind::MissingValue {
                key: key.to_string(),
            }));
        }
        if self.eat("[") {
            self.array()
        } else {
            self.scalar()
        }
    }

    /// Parse array elements after the opening bracket.
    fn array(&mut self) -> Result<FlatTomlValue, FlatTomlError> {
        let unterminated = self.error(FlatTomlErrorKind::UnterminatedArray);
        let mut items = Vec::new();
        loop {
            self.skip_blank_lines();
            if self.rest.is_empty() {
                return Err(unterminated);
            }
            if self.eat("]") {
                return Ok(FlatTomlValue::Array(items));
            }
            if self.rest.starts_with('[') {
                return Err(self.error(FlatTomlErrorKind::Unsupported("nested arrays are")));
            }
            if self.rest.starts_with(',') {
                return Err(self.error(FlatTomlErrorKind::MalformedArray(self.snippet())));
            }
            items.push(self.scalar()?);
            self.skip_blank_lines();
            if self.rest.is_empty() {
                return Err(unterminated);
            }
            if !self.eat(",") && !self.rest.starts_with(']') {
                return Err(self.error(FlatTomlErrorKind::MalformedArray(self.snippet())));
            }
        }
    }

    fn scalar(&mut self) -> Result<FlatTomlValue, FlatTomlError> {
        if self.rest.starts_with("\"\"\"") || self.rest.starts_with("'''") {
            return Err(self.error(FlatTomlErrorKind::Unsupported("multi-line strings are")));
        }
        if self.rest.starts_with('\'') {
            return Err(self.error(FlatTomlErrorKind::Unsupported("literal strings are")));
        }
        if self.rest.starts_with('{') {
            return Err(self.error(FlatTomlErrorKind::Unsupported("inline tables are")));
        }
        if self.eat("\"") {
            return self.string().map(FlatTomlValue::String);
        }
        let start = self.snippet();
        let token = self.take_while(|c| !matches!(c, ' ' | '\t' | '\r' | '\n' | ',' | ']' | '#'));
        if token.is_empty() {
            return Err(self.error(FlatTomlErrorKind::InvalidValue(start)));
        }
        parse_token(token, self.allow_bare_strings).map_err(|kind| self.error(kind))
    }

    /// Parse a basic string after the opening quote.
    fn string(&mut self) -> Result<String, FlatTomlError> {
        let mut out = String::new();
        loop {
            out.push_str(self.take_while(|c| !matches!(c, '"' | '\\' | '\r' | '\n')));
            if self.eat("\"") {
                return Ok(out);
            }
            if !self.eat("\\") || self.at_line_end() {
                return Err(self.error(FlatTomlErrorKind::UnterminatedString));
            }
            out.push(self.escape()?);
        }
    }

    /// Parse an escape sequence after the backslash.
    fn escape(&mut self) -> Result<char, FlatTomlError> {
        let mut chars = self.rest.chars();
        let code = chars.next().unwrap_or('\\');
        self.rest = chars.as_str();
        let digits = match code {
            'b' => return Ok('\u{8}'),
            't' => return Ok('\t'),
            'n' => return Ok('\n'),
            'f' => return Ok('\u{c}'),
            'r' => return Ok('\r'),
            '"' => return Ok('"'),
            '\\' => return Ok('\\'),
            'u' => 4,
            'U' => 8,
            other => {
                return Err(self.error(FlatTomlErrorKind::InvalidEscape(format!("\\{other}"))));
            }
        };
        let available = self
            .rest
            .bytes()
            .take(digits)
            .take_while(u8::is_ascii_hexdigit)
            .count();
        let (hex, rest) = self.rest.split_at(available);
        let decoded = if available == digits {
            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
        } else {
            None
        };
        match decoded {
            Some(c) => {
                self.rest = rest;
                Ok(c)
            }
            None => Err(self.error(FlatTomlErrorKind::InvalidEscape(format!("\\{code}{hex}")))),
        }
    }
}

/// Interpret an unquoted, non-empty value token.
fn parse_token(token: &str, allow_bare_strings: bool) -> Result<FlatTomlValue, FlatTomlErrorKind> {
    match token {
        "true" => return Ok(FlatTomlValue::Bool(true)),
        "false" => return Ok(FlatTomlValue::Bool(false)),
        _ => {}
    }
    let unsigned = token.strip_prefix(['+', '-']).unwrap_or(token);
    if ["nan", "inf", "infinity"]
        .iter()
        .any(|word| unsigned.eq_ignore_ascii_case(word))
    {
        return Err(FlatTomlErrorKind::NonFiniteNumber(token.to_string()));
    }
    if token.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.')) {
        return parse_number(token);
    }
    let is_bare_string = token.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && token
            .chars()
            .all(|c| is_key_char(c) || matches!(c, '.' | '/' | ':'))
        && !token.eq_ignore_ascii_case("true")
        && !token.eq_ignore_ascii_case("false");
    if allow_bare_strings && is_bare_string {
        return Ok(FlatTomlValue::String(token.to_string()));
    }
    Err(FlatTomlErrorKind::InvalidValue(token.to_string()))
}

fn parse_number(token: &str) -> Result<FlatTomlValue, FlatTomlErrorKind> {
    let invalid = || FlatTomlErrorKind::InvalidNumber(token.to_string());
    let out_of_range = || FlatTomlErrorKind::NumberOutOfRange(token.to_string());

    // Underscores are allowed only between digits.
    let is_digits = |text: &str, radix: u32| {
        text.split('_')
            .all(|group| !group.is_empty() && group.chars().all(|c| c.is_digit(radix)))
    };

    if let Some(hex) = token.strip_prefix("0x") {
        if !is_digits(hex, 16) {
            return Err(invalid());
        }
        return i64::from_str_radix(&hex.replace('_', ""), 16)
            .map(FlatTomlValue::Int)
            .map_err(|_| out_of_range());
    }

    let unsigned = token.strip_prefix(['+', '-']).unwrap_or(token);
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (unsigned, None),
    };
    let (integer, fraction) = match mantissa.split_once('.') {
        Some((integer, fraction)) => (integer, Some(fraction)),
        None => (mantissa, None),
    };
    let valid = is_digits(integer, 10)
        && (integer == "0" || !integer.starts_with('0'))
        && fraction.is_none_or(|digits| is_digits(digits, 10))
        && exponent
            .is_none_or(|digits| is_digits(digits.strip_prefix(['+', '-']).unwrap_or(digits), 10));
    if !valid {
        return Err(invalid());
    }

    let plain = token.replace('_', "");
    if fraction.is_none() && exponent.is_none() {
        return plain
            .parse()
            .map(FlatTomlValue::Int)
            .map_err(|_| out_of_range());
    }
    let value: f64 = plain.parse().map_err(|_| invalid())?;
    let underflowed = value == 0.0 && mantissa.contains(|c| matches!(c, '1'..='9'));
    if value.is_infinite() || underflowed {
        return Err(out_of_range());
    }
    Ok(FlatTomlValue::Float(value))
}
