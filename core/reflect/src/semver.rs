//! Strict SemVer 2.0.0 version parsing, ordering, and Cargo-style requirement matching.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

/// Maximum accepted input length in bytes for [`Version::parse`] and [`VersionReq::parse`].
pub const MAX_INPUT_LEN: usize = 256;

/// A single dot-separated identifier in a pre-release version string.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PreIdent {
    /// An all-digit identifier with no leading zeros, parsed into `u64`.
    Numeric(u64),
    /// An identifier containing at least one ASCII letter or hyphen.
    Alpha(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PreIdent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numeric(n) => write!(f, "{n}"),
            Self::Alpha(s) => f.write_str(s),
        }
    }
}

/// A parsed SemVer 2.0.0 version.
///
/// Build metadata is preserved for [`fmt::Display`] round-tripping, and ignored by
/// [`PartialEq`], [`Eq`], [`PartialOrd`], [`Ord`], and [`Hash`] per SemVer 2.0.0 section 11.
#[derive(Clone, Debug)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreIdent>,
    pub build: Vec<String>,
}

impl Version {
    /// Creates a release version with no pre-release or build metadata.
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: Vec::new(),
            build: Vec::new(),
        }
    }

    /// Parses a strict SemVer 2.0.0 version string.
    pub fn parse(input: &str) -> Result<Self, SemverError> {
        check_len(input)?;
        if input.is_empty() {
            return Err(SemverError::new(SemverErrorKind::Empty, 0));
        }

        let mut cursor = Cursor::new(input);
        let major = cursor.parse_core_number()?;
        cursor.expect_dot()?;
        let minor = cursor.parse_core_number()?;
        cursor.expect_dot()?;
        let patch = cursor.parse_core_number()?;

        let mut pre = Vec::new();
        if cursor.eat_byte(b'-') {
            pre = cursor.parse_pre_release()?;
        }

        let mut build = Vec::new();
        if cursor.eat_byte(b'+') {
            build = cursor.parse_build_metadata()?;
        }

        if let Some(found) = cursor.peek_char() {
            return Err(SemverError::new(
                SemverErrorKind::UnexpectedChar { found },
                cursor.pos,
            ));
        }

        Ok(Self {
            major,
            minor,
            patch,
            pre,
            build,
        })
    }

    /// Returns `true` if this version has any pre-release identifiers.
    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    /// Compares two versions by SemVer 2.0.0 precedence (ignoring build metadata).
    pub fn cmp_precedence(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| cmp_pre(&self.pre, &other.pre))
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.major == other.major
            && self.minor == other.minor
            && self.patch == other.patch
            && self.pre == other.pre
    }
}

impl Eq for Version {}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_precedence(other)
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Hash for Version {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.major.hash(state);
        self.minor.hash(state);
        self.patch.hash(state);
        self.pre.hash(state);
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        write_pre(f, &self.pre)?;
        if !self.build.is_empty() {
            f.write_str("+")?;
            for (i, ident) in self.build.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                f.write_str(ident)?;
            }
        }
        Ok(())
    }
}

impl FromStr for Version {
    type Err = SemverError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Comparison operator for a [`Comparator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    Exact,
    Gt,
    Ge,
    Lt,
    Le,
    Tilde,
    Caret,
    Wildcard,
}

impl Op {
    fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Tilde => "~",
            Self::Caret => "^",
            Self::Wildcard => "",
        }
    }
}

/// A single version comparator within a [`VersionReq`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Comparator {
    pub op: Op,
    pub major: u64,
    pub minor: Option<u64>,
    pub patch: Option<u64>,
    pub pre: Vec<PreIdent>,
}

impl Comparator {
    /// Returns `true` if `version` satisfies this comparator, including the pre-release rule.
    pub fn matches(&self, version: &Version) -> bool {
        if !self.matches_raw(version) {
            return false;
        }
        if !version.pre.is_empty() && !self.matches_pre_release_rule(version) {
            return false;
        }
        true
    }

    fn matches_pre_release_rule(&self, version: &Version) -> bool {
        !self.pre.is_empty()
            && self.major == version.major
            && self.minor == Some(version.minor)
            && self.patch == Some(version.patch)
    }

    fn matches_raw(&self, version: &Version) -> bool {
        match self.op {
            Op::Exact => self.matches_exact(version),
            Op::Gt => self.matches_gt(version),
            Op::Ge => self.matches_ge(version),
            Op::Lt => self.matches_lt(version),
            Op::Le => self.matches_le(version),
            Op::Tilde => self.matches_tilde(version),
            Op::Caret => self.matches_caret(version),
            Op::Wildcard => self.matches_wildcard(version),
        }
    }

    fn matches_exact(&self, ver: &Version) -> bool {
        if ver.major != self.major {
            return false;
        }
        if let Some(minor) = self.minor
            && ver.minor != minor
        {
            return false;
        }
        if let Some(patch) = self.patch
            && ver.patch != patch
        {
            return false;
        }
        ver.pre == self.pre
    }

    fn matches_gt(&self, ver: &Version) -> bool {
        if ver.major != self.major {
            return ver.major > self.major;
        }
        let Some(minor) = self.minor else {
            return false;
        };
        if ver.minor != minor {
            return ver.minor > minor;
        }
        let Some(patch) = self.patch else {
            return false;
        };
        if ver.patch != patch {
            return ver.patch > patch;
        }
        cmp_pre(&ver.pre, &self.pre) == Ordering::Greater
    }

    fn matches_ge(&self, ver: &Version) -> bool {
        if ver.major != self.major {
            return ver.major > self.major;
        }
        let Some(minor) = self.minor else {
            return true;
        };
        if ver.minor != minor {
            return ver.minor > minor;
        }
        let Some(patch) = self.patch else {
            return true;
        };
        if ver.patch != patch {
            return ver.patch > patch;
        }
        cmp_pre(&ver.pre, &self.pre) != Ordering::Less
    }

    fn matches_lt(&self, ver: &Version) -> bool {
        if ver.major != self.major {
            return ver.major < self.major;
        }
        let Some(minor) = self.minor else {
            return false;
        };
        if ver.minor != minor {
            return ver.minor < minor;
        }
        let Some(patch) = self.patch else {
            return false;
        };
        if ver.patch != patch {
            return ver.patch < patch;
        }
        cmp_pre(&ver.pre, &self.pre) == Ordering::Less
    }

    fn matches_le(&self, ver: &Version) -> bool {
        if ver.major != self.major {
            return ver.major < self.major;
        }
        let Some(minor) = self.minor else {
            return true;
        };
        if ver.minor != minor {
            return ver.minor < minor;
        }
        let Some(patch) = self.patch else {
            return true;
        };
        if ver.patch != patch {
            return ver.patch < patch;
        }
        cmp_pre(&ver.pre, &self.pre) != Ordering::Greater
    }

    fn matches_tilde(&self, ver: &Version) -> bool {
        if ver.major != self.major {
            return false;
        }
        if let Some(minor) = self.minor
            && ver.minor != minor
        {
            return false;
        }
        if let Some(patch) = self.patch {
            if ver.patch != patch {
                return ver.patch > patch;
            }
            if cmp_pre(&ver.pre, &self.pre) == Ordering::Less {
                return false;
            }
        }
        true
    }

    fn matches_caret(&self, ver: &Version) -> bool {
        if ver.major != self.major {
            return false;
        }
        let Some(minor) = self.minor else {
            return true;
        };
        let Some(patch) = self.patch else {
            return if self.major > 0 {
                ver.minor >= minor
            } else {
                ver.minor == minor
            };
        };
        if self.major > 0 {
            return (ver.minor, ver.patch) > (minor, patch)
                || (ver.minor == minor
                    && ver.patch == patch
                    && cmp_pre(&ver.pre, &self.pre) != Ordering::Less);
        }
        if minor > 0 {
            return ver.minor == minor
                && (ver.patch > patch
                    || (ver.patch == patch && cmp_pre(&ver.pre, &self.pre) != Ordering::Less));
        }
        ver.minor == 0 && ver.patch == patch && cmp_pre(&ver.pre, &self.pre) != Ordering::Less
    }

    fn matches_wildcard(&self, ver: &Version) -> bool {
        if ver.major != self.major {
            return false;
        }
        if let Some(minor) = self.minor
            && ver.minor != minor
        {
            return false;
        }
        if let Some(patch) = self.patch
            && ver.patch != patch
        {
            return false;
        }
        true
    }
}

impl fmt::Display for Comparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.op == Op::Wildcard {
            return match (self.minor, self.patch) {
                (None, None) => write!(f, "{}.*", self.major),
                (Some(minor), None) => write!(f, "{}.{minor}.*", self.major),
                (Some(minor), Some(patch)) => write!(f, "{}.{minor}.{patch}", self.major),
                (None, Some(patch)) => write!(f, "{}.*.{patch}", self.major),
            };
        }
        write!(f, "{}{}", self.op.as_str(), self.major)?;
        if let Some(minor) = self.minor {
            write!(f, ".{minor}")?;
        }
        if let Some(patch) = self.patch {
            write!(f, ".{patch}")?;
        }
        write_pre(f, &self.pre)
    }
}

/// A conjunction (comma-separated AND) of version [`Comparator`]s.
///
/// An empty `comparators` vector represents the match-all wildcard `*` (matching all
/// release versions and no pre-release versions).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VersionReq {
    pub comparators: Vec<Comparator>,
}

impl VersionReq {
    /// Returns a requirement matching any release version (`*`).
    pub fn any() -> Self {
        Self {
            comparators: Vec::new(),
        }
    }

    /// Parses a Cargo-style semantic version requirement string.
    pub fn parse(input: &str) -> Result<Self, SemverError> {
        check_len(input)?;
        if input.is_empty() {
            return Err(SemverError::new(SemverErrorKind::Empty, 0));
        }

        let mut comparators = Vec::new();
        let mut saw_star = false;
        let mut seg_start = 0usize;
        let bytes = input.as_bytes();
        let mut i = 0usize;

        loop {
            if i == bytes.len() || bytes[i] == b',' {
                let seg_end = i;
                let (trimmed_start, trimmed_end) = trim_ascii_range(input, seg_start, seg_end);
                if trimmed_start == trimmed_end {
                    return Err(SemverError::new(SemverErrorKind::Empty, trimmed_start));
                }

                match parse_comparator(input, trimmed_start, trimmed_end)? {
                    ParsedComp::Star => {
                        if saw_star || !comparators.is_empty() {
                            return Err(SemverError::new(
                                SemverErrorKind::UnexpectedWildcard,
                                trimmed_start,
                            ));
                        }
                        saw_star = true;
                    }
                    ParsedComp::Comp(comp) => {
                        if saw_star {
                            return Err(SemverError::new(
                                SemverErrorKind::UnexpectedWildcard,
                                trimmed_start,
                            ));
                        }
                        comparators.push(comp);
                    }
                }

                if i == bytes.len() {
                    break;
                }
                seg_start = i + 1;
            }
            i += 1;
        }

        Ok(Self { comparators })
    }

    /// Returns `true` if `version` matches every comparator in this requirement.
    ///
    /// Pre-release versions only match if at least one comparator has the same
    /// `major.minor.patch` and specifies a pre-release identifier.
    pub fn matches(&self, version: &Version) -> bool {
        if !self.comparators.iter().all(|c| c.matches_raw(version)) {
            return false;
        }
        if !version.pre.is_empty() {
            return self
                .comparators
                .iter()
                .any(|c| c.matches_pre_release_rule(version));
        }
        true
    }
}

impl fmt::Display for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.comparators.is_empty() {
            return f.write_str("*");
        }
        for (i, comp) in self.comparators.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{comp}")?;
        }
        Ok(())
    }
}

impl FromStr for VersionReq {
    type Err = SemverError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Reason a version or requirement string failed to parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SemverErrorKind {
    Empty,
    TooLong { len: usize, max: usize },
    UnexpectedChar { found: char },
    UnexpectedEnd,
    LeadingZero,
    Overflow,
    EmptyIdentifier,
    InvalidIdentifierChar { found: char },
    UnexpectedWildcard,
    PreReleaseRequiresFullVersion,
}

impl fmt::Display for SemverErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty input"),
            Self::TooLong { len, max } => {
                write!(f, "input length {len} exceeds maximum {max} bytes")
            }
            Self::UnexpectedChar { found } => write!(f, "unexpected character '{found}'"),
            Self::UnexpectedEnd => f.write_str("unexpected end of input"),
            Self::LeadingZero => f.write_str("leading zero in numeric identifier"),
            Self::Overflow => f.write_str("numeric identifier overflows u64"),
            Self::EmptyIdentifier => f.write_str("empty identifier"),
            Self::InvalidIdentifierChar { found } => {
                write!(f, "invalid identifier character '{found}'")
            }
            Self::UnexpectedWildcard => f.write_str("unexpected wildcard"),
            Self::PreReleaseRequiresFullVersion => {
                f.write_str("pre-release requires major.minor.patch")
            }
        }
    }
}

/// Parse error carrying the byte offset in the input string where parsing failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemverError {
    pub kind: SemverErrorKind,
    pub offset: usize,
}

impl SemverError {
    fn new(kind: SemverErrorKind, offset: usize) -> Self {
        Self { kind, offset }
    }
}

impl fmt::Display for SemverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.kind, self.offset)
    }
}

impl std::error::Error for SemverError {}

enum ParsedComp {
    Star,
    Comp(Comparator),
}

fn check_len(input: &str) -> Result<(), SemverError> {
    if input.len() > MAX_INPUT_LEN {
        return Err(SemverError::new(
            SemverErrorKind::TooLong {
                len: input.len(),
                max: MAX_INPUT_LEN,
            },
            MAX_INPUT_LEN,
        ));
    }
    Ok(())
}

fn cmp_pre(a: &[PreIdent], b: &[PreIdent]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a.cmp(b),
    }
}

fn write_pre(f: &mut fmt::Formatter<'_>, pre: &[PreIdent]) -> fmt::Result {
    if !pre.is_empty() {
        f.write_str("-")?;
        for (i, ident) in pre.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            write!(f, "{ident}")?;
        }
    }
    Ok(())
}

fn is_wildcard_byte(b: u8) -> bool {
    matches!(b, b'*' | b'x' | b'X')
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn is_ascii_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn trim_ascii_range(s: &str, mut start: usize, mut end: usize) -> (usize, usize) {
    let bytes = s.as_bytes();
    while start < end && is_ascii_space(bytes[start]) {
        start += 1;
    }
    while end > start && is_ascii_space(bytes[end - 1]) {
        end -= 1;
    }
    (start, end)
}

fn parse_comparator(full: &str, start: usize, end: usize) -> Result<ParsedComp, SemverError> {
    let mut cursor = Cursor::slice(full, start, end);
    let (explicit_op, op) = cursor.parse_op();
    cursor.skip_spaces();

    if cursor.is_end() {
        return Err(SemverError::new(SemverErrorKind::UnexpectedEnd, cursor.pos));
    }

    if let Some(b) = cursor.peek_byte()
        && is_wildcard_byte(b)
    {
        if explicit_op {
            return Err(SemverError::new(
                SemverErrorKind::UnexpectedWildcard,
                cursor.pos,
            ));
        }
        cursor.pos += 1;
        if cursor.eat_byte(b'.') {
            cursor.expect_wildcard()?;
            if cursor.eat_byte(b'.') {
                cursor.expect_wildcard()?;
            }
        }
        if let Some(found) = cursor.peek_char() {
            return Err(SemverError::new(
                SemverErrorKind::UnexpectedChar { found },
                cursor.pos,
            ));
        }
        return Ok(ParsedComp::Star);
    }

    let major = cursor.parse_core_number()?;
    let mut minor = None;
    let mut patch = None;
    let mut is_wildcard = false;

    if cursor.eat_byte(b'.') {
        if cursor.peek_byte().is_some_and(is_wildcard_byte) {
            if explicit_op {
                return Err(SemverError::new(
                    SemverErrorKind::UnexpectedWildcard,
                    cursor.pos,
                ));
            }
            cursor.pos += 1;
            is_wildcard = true;
            if cursor.eat_byte(b'.') {
                cursor.expect_wildcard()?;
            }
        } else {
            minor = Some(cursor.parse_core_number()?);
            if cursor.eat_byte(b'.') {
                if cursor.peek_byte().is_some_and(is_wildcard_byte) {
                    if explicit_op {
                        return Err(SemverError::new(
                            SemverErrorKind::UnexpectedWildcard,
                            cursor.pos,
                        ));
                    }
                    cursor.pos += 1;
                    is_wildcard = true;
                } else {
                    patch = Some(cursor.parse_core_number()?);
                }
            }
        }
    }

    let mut pre = Vec::new();
    if cursor.peek_byte() == Some(b'-') {
        if patch.is_none() || is_wildcard {
            return Err(SemverError::new(
                SemverErrorKind::PreReleaseRequiresFullVersion,
                cursor.pos,
            ));
        }
        cursor.pos += 1;
        pre = cursor.parse_pre_release()?;
    }

    if cursor.eat_byte(b'+') {
        // Validate build metadata syntax strictly; ignored for matching and Display.
        if patch.is_none() || is_wildcard {
            return Err(SemverError::new(
                SemverErrorKind::UnexpectedChar { found: '+' },
                cursor.pos - 1,
            ));
        }
        let _build = cursor.parse_build_metadata()?;
    }

    if let Some(found) = cursor.peek_char() {
        return Err(SemverError::new(
            SemverErrorKind::UnexpectedChar { found },
            cursor.pos,
        ));
    }

    let final_op = if is_wildcard { Op::Wildcard } else { op };
    Ok(ParsedComp::Comp(Comparator {
        op: final_op,
        major,
        minor,
        patch,
        pre,
    }))
}

struct Cursor<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> Cursor<'a> {
    fn new(input: &'a str) -> Self {
        Self::slice(input, 0, input.len())
    }

    fn slice(input: &'a str, start: usize, end: usize) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: start,
            end,
        }
    }

    fn is_end(&self) -> bool {
        self.pos >= self.end
    }

    fn peek_byte(&self) -> Option<u8> {
        if self.pos < self.end {
            Some(self.bytes[self.pos])
        } else {
            None
        }
    }

    fn peek_char(&self) -> Option<char> {
        if self.pos < self.end {
            self.input[self.pos..self.end].chars().next()
        } else {
            None
        }
    }

    fn eat_byte(&mut self, expected: u8) -> bool {
        if self.peek_byte() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn skip_spaces(&mut self) {
        while let Some(b) = self.peek_byte() {
            if b == b' ' || b == b'\t' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_dot(&mut self) -> Result<(), SemverError> {
        match self.peek_char() {
            Some('.') => {
                self.pos += 1;
                Ok(())
            }
            Some(found) => Err(SemverError::new(
                SemverErrorKind::UnexpectedChar { found },
                self.pos,
            )),
            None => Err(SemverError::new(SemverErrorKind::UnexpectedEnd, self.pos)),
        }
    }

    fn expect_wildcard(&mut self) -> Result<(), SemverError> {
        match self.peek_byte() {
            Some(b) if is_wildcard_byte(b) => {
                self.pos += 1;
                Ok(())
            }
            _ => match self.peek_char() {
                Some(found) => Err(SemverError::new(
                    SemverErrorKind::UnexpectedChar { found },
                    self.pos,
                )),
                None => Err(SemverError::new(SemverErrorKind::UnexpectedEnd, self.pos)),
            },
        }
    }

    fn parse_op(&mut self) -> (bool, Op) {
        let rest = &self.bytes[self.pos..self.end];
        if rest.starts_with(b">=") {
            self.pos += 2;
            (true, Op::Ge)
        } else if rest.starts_with(b"<=") {
            self.pos += 2;
            (true, Op::Le)
        } else if rest.starts_with(b">") {
            self.pos += 1;
            (true, Op::Gt)
        } else if rest.starts_with(b"<") {
            self.pos += 1;
            (true, Op::Lt)
        } else if rest.starts_with(b"=") {
            self.pos += 1;
            (true, Op::Exact)
        } else if rest.starts_with(b"~") {
            self.pos += 1;
            (true, Op::Tilde)
        } else if rest.starts_with(b"^") {
            self.pos += 1;
            (true, Op::Caret)
        } else {
            (false, Op::Caret)
        }
    }

    fn parse_core_number(&mut self) -> Result<u64, SemverError> {
        let start = self.pos;
        while let Some(b) = self.peek_byte() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return match self.peek_char() {
                Some(found) => Err(SemverError::new(
                    SemverErrorKind::UnexpectedChar { found },
                    start,
                )),
                None => Err(SemverError::new(SemverErrorKind::UnexpectedEnd, start)),
            };
        }
        parse_strict_u64(&self.bytes[start..self.pos], start)
    }

    fn parse_pre_release(&mut self) -> Result<Vec<PreIdent>, SemverError> {
        let mut idents = Vec::new();
        loop {
            let ident_start = self.pos;
            while let Some(b) = self.peek_byte() {
                if b == b'.' || b == b'+' {
                    break;
                }
                if !is_ident_byte(b) {
                    let found = self.peek_char().unwrap_or('?');
                    return Err(SemverError::new(
                        SemverErrorKind::InvalidIdentifierChar { found },
                        self.pos,
                    ));
                }
                self.pos += 1;
            }
            let ident_bytes = &self.bytes[ident_start..self.pos];
            if ident_bytes.is_empty() {
                return Err(SemverError::new(
                    SemverErrorKind::EmptyIdentifier,
                    ident_start,
                ));
            }
            if ident_bytes.iter().all(u8::is_ascii_digit) {
                let value = parse_strict_u64(ident_bytes, ident_start)?;
                idents.push(PreIdent::Numeric(value));
            } else {
                idents.push(PreIdent::Alpha(
                    self.input[ident_start..self.pos].to_owned(),
                ));
            }
            if !self.eat_byte(b'.') {
                break;
            }
        }
        Ok(idents)
    }

    fn parse_build_metadata(&mut self) -> Result<Vec<String>, SemverError> {
        let mut idents = Vec::new();
        loop {
            let ident_start = self.pos;
            while let Some(b) = self.peek_byte() {
                if b == b'.' {
                    break;
                }
                if !is_ident_byte(b) {
                    let found = self.peek_char().unwrap_or('?');
                    return Err(SemverError::new(
                        SemverErrorKind::InvalidIdentifierChar { found },
                        self.pos,
                    ));
                }
                self.pos += 1;
            }
            let ident_bytes = &self.bytes[ident_start..self.pos];
            if ident_bytes.is_empty() {
                return Err(SemverError::new(
                    SemverErrorKind::EmptyIdentifier,
                    ident_start,
                ));
            }
            idents.push(self.input[ident_start..self.pos].to_owned());
            if !self.eat_byte(b'.') {
                break;
            }
        }
        Ok(idents)
    }
}

fn parse_strict_u64(digits: &[u8], offset: usize) -> Result<u64, SemverError> {
    if digits.len() > 1 && digits[0] == b'0' {
        return Err(SemverError::new(SemverErrorKind::LeadingZero, offset));
    }
    let mut acc = 0u64;
    for &b in digits {
        let digit = u64::from(b - b'0');
        acc = acc
            .checked_mul(10)
            .and_then(|v| v.checked_add(digit))
            .ok_or_else(|| SemverError::new(SemverErrorKind::Overflow, offset))?;
    }
    Ok(acc)
}
