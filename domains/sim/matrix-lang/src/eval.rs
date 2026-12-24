//! Stateful MATLAB-like expression notebook evaluator and SVG plot renderer.

use std::collections::BTreeMap;
use std::fmt;

use foundation::rng::Rng;

use crate::dsp::{conv1d_same, fft_magnitude, fft_real, fir_lowpass, ifft_real};
use crate::matrix::{ComplexMatrix, Index, Matrix, MatrixError};
use crate::plot::{Figure, MAX_LABEL};
use crate::script::{Dialect, is_command, is_transpose, split_statements, string_literal};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalError {
    Syntax(String),
    UnknownIdentifier(String),
    Matrix(MatrixError),
    /// A well-formed request this language does not carry out.
    Unsupported(String),
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(m) => write!(f, "notebook syntax error: {m}"),
            Self::UnknownIdentifier(s) => write!(f, "unknown symbol or function: {s}"),
            Self::Matrix(e) => write!(f, "{e}"),
            Self::Unsupported(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for EvalError {}

impl From<MatrixError> for EvalError {
    fn from(v: MatrixError) -> Self {
        Self::Matrix(v)
    }
}

pub(crate) const MAX_BYTES: usize = 65_536;
pub(crate) const WORK_LIMIT: usize = 64_000_000;

/// Every callable builtin. A builtin name always means the builtin, even when a
/// variable of the same name exists; any other `name(...)` indexes a variable.
pub const BUILTINS: [&str; 19] = [
    "zeros",
    "eye",
    "linspace",
    "sin",
    "cos",
    "norm",
    "mean",
    "fft_mag",
    "fir_lowpass",
    "conv",
    "solve",
    "svd_s",
    "eig_sym",
    "fft",
    "ifft_real",
    "lstsq",
    "cholesky",
    "log10",
    "abs",
];

/// Linear algebra, reduction and elementwise math builtins added after
/// [`BUILTINS`]. They follow the same rule: the name always means the builtin.
pub const EXTRA_BUILTINS: [&str; 13] = [
    "det", "inv", "trace", "diag", "cond", "rank", "pinv", "sum", "min", "max", "sqrt", "exp", "ln",
];

/// Builtins that exist only in the v2 dialect. v1 scripts may keep using these
/// names for variables.
pub const V2_BUILTINS: [&str; 6] = ["fftshift", "size", "length", "randn", "real", "imag"];

/// Whether `name` is a builtin from [`BUILTINS`] or [`EXTRA_BUILTINS`].
#[must_use]
pub fn is_builtin(name: &str) -> bool {
    BUILTINS.contains(&name) || EXTRA_BUILTINS.contains(&name)
}

pub(crate) fn is_builtin_in(dialect: Dialect, name: &str) -> bool {
    is_builtin(name) || (dialect == Dialect::V2 && V2_BUILTINS.contains(&name))
}

/// Seed of `rng('default')` and of every new notebook.
const DEFAULT_SEED: u64 = 0;

/// An expression result. Complex values come only from the v2 `fft`.
enum Value {
    Real(Matrix),
    Complex(ComplexMatrix),
}

impl Value {
    /// The real matrix, or a refusal naming the operation that needs one.
    fn real(self, operation: &str) -> Result<Matrix, EvalError> {
        match self {
            Self::Real(m) => Ok(m),
            Self::Complex(_) => Err(EvalError::Unsupported(format!(
                "{operation} does not support complex values; use abs, real or imag"
            ))),
        }
    }

    /// Stored numbers, which is what the element budget counts.
    fn elements(&self) -> usize {
        match self {
            Self::Real(m) => m.data.len(),
            Self::Complex(z) => z.re.data.len() + z.im.data.len(),
        }
    }

    fn len(&self) -> usize {
        self.shape().data.len()
    }

    /// The matrix that carries this value's rows and columns.
    fn shape(&self) -> &Matrix {
        match self {
            Self::Real(m) => m,
            Self::Complex(z) => &z.re,
        }
    }

    fn validate(&self) -> Result<(), MatrixError> {
        match self {
            Self::Real(m) => m.validate(),
            Self::Complex(z) => z.re.validate().and_then(|()| z.im.validate()),
        }
    }
}

/// What one script did.
pub(crate) struct Outcome {
    /// At least one statement ran.
    pub(crate) ran: bool,
    /// The last real value.
    last: Option<Matrix>,
}

/// Split a script into trimmed, non-empty statements. `#` starts a comment
/// and `;` separates statements, except inside `[...]` where it separates
/// matrix-literal rows. Literals cannot span lines.
pub fn statements(script: &str) -> impl Iterator<Item = &str> {
    script
        .lines()
        .flat_map(|line| split_line(line.split('#').next().expect("first segment")))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn split_line(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, b) in line.bytes().enumerate() {
        match b {
            b'[' => depth += 1,
            b']' => depth = depth.saturating_sub(1),
            b';' if depth == 0 => {
                out.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out
}
pub(crate) fn identifier(name: &str) -> bool {
    name != "pi"
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Clone)]
pub struct Notebook {
    pub max_elements: usize,
    pub vars: BTreeMap<String, Matrix>,
    dialect: Dialect,
    complex: BTreeMap<String, ComplexMatrix>,
    figure: Option<Figure>,
    rng: Rng,
}

impl Notebook {
    /// A v1 notebook.
    #[must_use]
    pub fn new(max_elements: usize) -> Self {
        Self::with_dialect(max_elements, Dialect::V1)
    }

    #[must_use]
    pub fn with_dialect(max_elements: usize, dialect: Dialect) -> Self {
        Self {
            max_elements,
            vars: BTreeMap::new(),
            dialect,
            complex: BTreeMap::new(),
            figure: None,
            rng: Rng::from_seed(DEFAULT_SEED),
        }
    }

    /// A complex variable. These are never in `vars`.
    #[must_use]
    pub fn complex(&self, name: &str) -> Option<&ComplexMatrix> {
        self.complex.get(name)
    }

    pub(crate) fn into_variables(
        self,
    ) -> (BTreeMap<String, Matrix>, BTreeMap<String, ComplexMatrix>) {
        (self.vars, self.complex)
    }

    /// The figure drawn by the last script, if it called `plot(x, y)`.
    #[must_use]
    pub fn figure(&self) -> Option<&Figure> {
        self.figure.as_ref()
    }

    /// Run a script and return its last value. A script that ends in a command
    /// or a complex value returns `None`; read those with [`Self::figure`] and
    /// [`Self::complex`].
    pub fn run_cell(&mut self, script: &str) -> Result<Option<Matrix>, EvalError> {
        let mut staged = self.clone();
        let mut work = WORK_LIMIT;
        let outcome = staged.evaluate(script, &mut work)?;
        *self = staged;
        Ok(outcome.last)
    }

    // The caller owns the candidate state. Abandon it on the first error.
    pub(crate) fn evaluate(
        &mut self,
        script: &str,
        work: &mut usize,
    ) -> Result<Outcome, EvalError> {
        if script.len() > MAX_BYTES || self.max_elements == 0 {
            return Err(MatrixError::ElementLimitExceeded.into());
        }
        self.figure = None;
        let mut outcome = Outcome {
            ran: false,
            last: None,
        };
        let complex_len = |z: &ComplexMatrix| z.re.data.len() + z.im.data.len();
        let mut used = self.vars.values().map(|v| v.data.len()).sum::<usize>()
            + self.complex.values().map(complex_len).sum::<usize>();
        for stmt in split_statements(self.dialect, script)? {
            outcome.ran = true;
            if self.dialect == Dialect::V2 && is_command(&stmt) {
                self.command(&stmt, work)?;
                outcome.last = None;
            } else if let Some((lhs, rhs)) = stmt.split_once('=') {
                let name = lhs.trim();
                if !identifier(name) {
                    return Err(EvalError::Syntax(format!("invalid variable name {name:?}")));
                }
                let val = self.eval_expr(rhs, work)?;
                if let Some(prev) = self.vars.get(name) {
                    used -= prev.data.len();
                }
                if let Some(prev) = self.complex.get(name) {
                    used -= complex_len(prev);
                }
                used += val.elements();
                if used > self.max_elements.min(crate::MAX_ELEMENTS) {
                    return Err(MatrixError::ElementLimitExceeded.into());
                }
                outcome.last = match val {
                    Value::Real(m) => {
                        self.complex.remove(name);
                        self.vars.insert(name.to_string(), m.clone());
                        Some(m)
                    }
                    Value::Complex(z) => {
                        self.vars.remove(name);
                        self.complex.insert(name.to_string(), z);
                        None
                    }
                };
            } else {
                outcome.last = match self.eval_expr(&stmt, work)? {
                    Value::Real(m) => Some(m),
                    Value::Complex(_) => None,
                };
            }
        }
        Ok(outcome)
    }

    fn eval_expr(&mut self, src: &str, work: &mut usize) -> Result<Value, EvalError> {
        let toks = tokenize(src, self.dialect)?;
        let mut p = Parser {
            toks: &toks,
            pos: 0,
            rng: self.rng.clone(),
            nb: self,
            work,
        };
        let v = p.parse_expr()?;
        let (end, rng) = (p.pos, p.rng);
        // A failed script discards the whole notebook, so only success matters.
        self.rng = rng;
        if end != toks.len() {
            return Err(EvalError::Syntax("unexpected trailing tokens".into()));
        }
        Ok(v)
    }

    /// `rng('default')`, `plot(x, y)`, `xlabel('..')` or `ylabel('..')`.
    fn command(&mut self, src: &str, work: &mut usize) -> Result<(), EvalError> {
        let toks = tokenize(src, self.dialect)?;
        let [Tok::Ident(name), Tok::LParen, args @ .., Tok::RParen] = toks.as_slice() else {
            return Err(EvalError::Syntax(format!("expected a command call: {src}")));
        };
        match (name.as_str(), args) {
            ("rng", [Tok::Str(mode)]) if mode == "default" => {
                self.rng = Rng::from_seed(DEFAULT_SEED);
            }
            ("rng", _) => {
                return Err(EvalError::Unsupported(
                    "only rng('default') is supported".into(),
                ));
            }
            ("xlabel" | "ylabel", [Tok::Str(label)]) => {
                if label.len() > MAX_LABEL || !label.bytes().all(|b| (32..=126).contains(&b)) {
                    return Err(EvalError::Unsupported(format!(
                        "{name} takes up to {MAX_LABEL} printable ASCII characters"
                    )));
                }
                let figure = self.figure.as_mut().ok_or_else(|| {
                    EvalError::Unsupported(format!(
                        "{name} needs a plot(x, y) earlier in the same cell"
                    ))
                })?;
                if name == "xlabel" {
                    figure.x_label.clone_from(label);
                } else {
                    figure.y_label.clone_from(label);
                }
            }
            ("xlabel" | "ylabel", _) => {
                return Err(EvalError::Syntax(format!("{name} takes one string")));
            }
            _ => {
                if self.figure.is_some() {
                    return Err(EvalError::Unsupported(
                        "one plot(x, y) per cell; start a new %% cell for the next figure".into(),
                    ));
                }
                // `toks` ends with the closing parenthesis of the call.
                let mut p = Parser {
                    toks: &toks[..toks.len() - 1],
                    pos: 2,
                    rng: self.rng.clone(),
                    nb: self,
                    work,
                };
                let x = p.parse_expr()?.real("plot")?;
                if !matches!(p.peek(), Some(Tok::Comma)) {
                    return Err(EvalError::Syntax("plot takes x and y".into()));
                }
                p.pos += 1;
                let y = p.parse_expr()?.real("plot")?;
                if p.pos != p.toks.len() {
                    return Err(EvalError::Syntax("plot takes x and y".into()));
                }
                let vector = |m: &Matrix| m.rows == 1 || m.cols == 1;
                if !vector(&x)
                    || !vector(&y)
                    || x.data.len() != y.data.len()
                    || !(2..=4096).contains(&x.data.len())
                {
                    return Err(EvalError::Unsupported(
                        "plot takes two vectors of the same length, 2 to 4096 samples".into(),
                    ));
                }
                p.charge(x.data.len())?;
                self.rng = p.rng;
                x.validate()?;
                y.validate()?;
                self.figure = Some(Figure {
                    x: x.data,
                    y: y.data,
                    x_label: String::new(),
                    y_label: String::new(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
    Comma,
    LBracket,
    RBracket,
    Semi,
    Colon,
    /// Postfix transpose `'` (or `.'`; identical for real matrices).
    Quote,
    DotStar,
    DotSlash,
    DotCaret,
    /// A quoted string, lexed only in v2.
    Str(String),
}

impl Tok {
    fn ends_value(&self) -> bool {
        matches!(
            self,
            Self::Num(_) | Self::Ident(_) | Self::RParen | Self::RBracket | Self::Quote
        )
    }
}

/// The end of an `e-9` suffix starting at `at`, or `at` when there is none.
fn exponent_end(b: &[u8], at: usize) -> usize {
    if !matches!(b.get(at), Some(b'e' | b'E')) {
        return at;
    }
    let mut i = at + 1 + usize::from(matches!(b.get(at + 1), Some(b'+' | b'-')));
    if !b.get(i).is_some_and(u8::is_ascii_digit) {
        return at;
    }
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    i
}

fn dot_operator(next: Option<&u8>) -> Option<Tok> {
    match next {
        Some(b'*') => Some(Tok::DotStar),
        Some(b'/') => Some(Tok::DotSlash),
        Some(b'^') => Some(Tok::DotCaret),
        Some(b'\'') => Some(Tok::Quote),
        _ => None,
    }
}

fn tokenize(src: &str, dialect: Dialect) -> Result<Vec<Tok>, EvalError> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out: Vec<Tok> = Vec::new();
    // Innermost open bracket. Inside `[...]`, whitespace between two values
    // separates columns (`[1 -2]` is two elements, `[1 - 2]` is one).
    let mut open: Vec<u8> = Vec::new();
    while i < b.len() {
        let ch = b[i] as char;
        if ch.is_ascii_whitespace() {
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if open.last() == Some(&b'[')
                && out.last().is_some_and(Tok::ends_value)
                && let Some(&next) = b.get(i)
            {
                let after = b.get(i + 1).copied();
                let starts = next.is_ascii_alphanumeric()
                    || matches!(next, b'_' | b'(' | b'[')
                    || (next == b'\'' && dialect == Dialect::V2)
                    || (next == b'.' && after.is_some_and(|c| c.is_ascii_digit()));
                let signed =
                    matches!(next, b'+' | b'-') && after.is_some_and(|c| !c.is_ascii_whitespace());
                if starts || signed {
                    out.push(Tok::Comma);
                }
            }
            continue;
        }
        match ch {
            '+' => {
                out.push(Tok::Plus);
                i += 1;
            }
            '-' => {
                out.push(Tok::Minus);
                i += 1;
            }
            '*' => {
                out.push(Tok::Star);
                i += 1;
            }
            '/' => {
                out.push(Tok::Slash);
                i += 1;
            }
            '(' => {
                out.push(Tok::LParen);
                open.push(b'(');
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                open.pop();
                i += 1;
            }
            '[' => {
                out.push(Tok::LBracket);
                open.push(b'[');
                i += 1;
            }
            ']' => {
                out.push(Tok::RBracket);
                open.pop();
                i += 1;
            }
            ';' => {
                out.push(Tok::Semi);
                i += 1;
            }
            ':' => {
                out.push(Tok::Colon);
                i += 1;
            }
            '\'' => {
                let ends_value = out.last().is_some_and(Tok::ends_value);
                let spaced = i > 0 && b[i - 1].is_ascii_whitespace();
                if dialect == Dialect::V1 || is_transpose(ends_value, spaced, open.last()) {
                    out.push(Tok::Quote);
                    i += 1;
                } else {
                    let (text, end) = string_literal(src, i)?;
                    out.push(Tok::Str(text));
                    i = end;
                }
            }
            '.' if dot_operator(b.get(i + 1)).is_some() => {
                out.push(dot_operator(b.get(i + 1)).expect("checked"));
                i += 2;
            }
            ',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            c if c.is_ascii_digit() || c == '.' => {
                let s = i;
                while i < b.len()
                    && (b[i].is_ascii_digit()
                        || (b[i] == b'.' && dot_operator(b.get(i + 1)).is_none()))
                {
                    i += 1;
                }
                if dialect == Dialect::V2 {
                    i = exponent_end(b, i);
                }
                let n: f64 = src[s..i]
                    .parse()
                    .ok()
                    .filter(|n: &f64| n.is_finite())
                    .ok_or_else(|| EvalError::Syntax("bad number".into()))?;
                out.push(Tok::Num(n));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let s = i;
                while i < b.len() && ((b[i] as char).is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                out.push(Tok::Ident(src[s..i].to_string()));
            }
            _ => return Err(EvalError::Syntax(format!("unexpected char {ch:?}"))),
        }
    }
    if out.is_empty() {
        return Err(EvalError::Syntax("empty expr".into()));
    }
    let mut depth = 0usize;
    for token in &out {
        match token {
            Tok::LParen | Tok::LBracket => {
                depth += 1;
                if depth > 24 {
                    return Err(EvalError::Syntax("expression nesting exceeds 24".into()));
                }
            }
            Tok::RParen | Tok::RBracket => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(out)
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
    nb: &'a Notebook,
    /// The notebook's generator, advanced by `randn` and handed back on success.
    rng: Rng,
    work: &'a mut usize,
}

impl Parser<'_> {
    fn charge(&mut self, units: usize) -> Result<(), EvalError> {
        *self.work = self
            .work
            .checked_sub(units)
            .ok_or_else(|| EvalError::Syntax("script work limit exceeded".into()))?;
        Ok(())
    }
    fn limit(&self) -> usize {
        self.nb.max_elements.min(crate::MAX_ELEMENTS)
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    /// A whole expression. v2 adds `a:b` and `a:step:b`, which bind more
    /// loosely than the arithmetic operators.
    fn parse_expr(&mut self) -> Result<Value, EvalError> {
        let first = self.parse_add()?;
        if self.nb.dialect == Dialect::V1 || !matches!(self.peek(), Some(Tok::Colon)) {
            return Ok(first);
        }
        self.pos += 1;
        let mut ends = vec![first, self.parse_add()?];
        if matches!(self.peek(), Some(Tok::Colon)) {
            self.pos += 1;
            ends.push(self.parse_add()?);
        }
        let mut scalars = Vec::with_capacity(ends.len());
        for end in ends {
            let m = end.real(":")?;
            if !m.is_scalar() {
                return Err(EvalError::Unsupported(
                    "':' takes scalar ends and step".into(),
                ));
            }
            scalars.push(m.data[0]);
        }
        let (start, step, stop) = match *scalars.as_slice() {
            [start, stop] => (start, 1.0, stop),
            [start, step, stop] => (start, step, stop),
            _ => return Err(EvalError::Syntax("bad range".into())),
        };
        let range = colon(start, step, stop, self.limit())?;
        self.charge(range.data.len())?;
        Ok(Value::Real(range))
    }

    fn parse_add(&mut self) -> Result<Value, EvalError> {
        let mut lhs = self.parse_mul()?;
        while let Some(t) = self.peek().cloned() {
            match t {
                Tok::Plus => {
                    self.pos += 1;
                    let a = lhs.real("+")?;
                    let rhs = self.parse_mul()?.real("+")?;
                    self.charge(a.data.len().max(rhs.data.len()))?;
                    lhs = Value::Real(a.elementwise(&rhs, |a, b| Ok(a + b))?);
                }
                Tok::Minus => {
                    self.pos += 1;
                    let a = lhs.real("-")?;
                    let rhs = self.parse_mul()?.real("-")?;
                    self.charge(a.data.len().max(rhs.data.len()))?;
                    lhs = Value::Real(a.elementwise(&rhs, |a, b| Ok(a - b))?);
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Value, EvalError> {
        let mut lhs = self.parse_unary()?;
        while let Some(t) = self.peek().cloned() {
            match t {
                Tok::Star => {
                    self.pos += 1;
                    let a = lhs.real("*")?;
                    let rhs = self.parse_unary()?.real("*")?;
                    if !a.is_scalar() && !rhs.is_scalar() {
                        let size = a
                            .rows
                            .checked_mul(rhs.cols)
                            .ok_or(MatrixError::ElementLimitExceeded)?;
                        if size > self.limit() {
                            return Err(MatrixError::ElementLimitExceeded.into());
                        }
                        self.charge(size.saturating_mul(a.cols))?;
                    }
                    self.charge(a.data.len().max(rhs.data.len()))?;
                    lhs = Value::Real(a.matmul(&rhs)?);
                }
                Tok::DotStar => {
                    self.pos += 1;
                    let a = lhs.real(".*")?;
                    let rhs = self.parse_unary()?.real(".*")?;
                    self.charge(a.data.len().max(rhs.data.len()))?;
                    lhs = Value::Real(a.elementwise(&rhs, |a, b| Ok(a * b))?);
                }
                Tok::Slash | Tok::DotSlash => {
                    self.pos += 1;
                    let a = lhs.real("/")?;
                    let rhs = self.parse_unary()?.real("/")?;
                    self.charge(a.data.len().max(rhs.data.len()))?;
                    lhs = Value::Real(a.elementwise(&rhs, |a, b| {
                        if b.abs() <= 1e-15 {
                            Err(MatrixError::InvalidValue)
                        } else {
                            Ok(a / b)
                        }
                    })?);
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    /// Leading signs. `.^` binds tighter, so `-2.^2` is `-4` as in MATLAB.
    fn signs(&mut self) -> bool {
        let mut negative = false;
        while let Some(t @ (Tok::Minus | Tok::Plus)) = self.peek() {
            negative ^= *t == Tok::Minus;
            self.pos += 1;
        }
        negative
    }

    fn parse_unary(&mut self) -> Result<Value, EvalError> {
        let negative = self.signs();
        let v = self.parse_power()?;
        v.validate()?;
        self.charge(v.len())?;
        Ok(if negative {
            Value::Real(v.real("unary -")?.map(|x| -x))
        } else {
            v
        })
    }

    /// Left-associative elementwise power; the exponent may carry its own sign.
    fn parse_power(&mut self) -> Result<Value, EvalError> {
        let mut base = self.parse_postfix()?;
        while matches!(self.peek(), Some(Tok::DotCaret)) {
            self.pos += 1;
            let negative = self.signs();
            let a = base.real(".^")?;
            let mut exp = self.parse_postfix()?.real(".^")?;
            if negative {
                exp = exp.map(|x| -x);
            }
            self.charge(a.data.len().max(exp.data.len()))?;
            base = Value::Real(a.elementwise(&exp, |a, b| Ok(a.powf(b)))?);
        }
        Ok(base)
    }

    fn parse_postfix(&mut self) -> Result<Value, EvalError> {
        let mut v = self.parse_primary()?;
        while matches!(self.peek(), Some(Tok::Quote)) {
            self.pos += 1;
            let m = v.real("transpose")?;
            self.charge(m.data.len())?;
            v = Value::Real(m.transpose());
        }
        Ok(v)
    }

    /// Body of `[...]` after the opening bracket.
    fn parse_literal(&mut self) -> Result<Matrix, EvalError> {
        let limit = self.limit();
        let mut rows: Vec<Vec<Matrix>> = vec![Vec::new()];
        let mut total = 0usize;
        loop {
            match self.peek() {
                Some(Tok::RBracket) => {
                    self.pos += 1;
                    break;
                }
                Some(Tok::Semi) => {
                    self.pos += 1;
                    if rows.last().is_some_and(|r| !r.is_empty()) {
                        rows.push(Vec::new());
                    }
                    continue;
                }
                None => return Err(EvalError::Syntax("expected ]".into())),
                _ => {}
            }
            let v = self.parse_expr()?.real("[...]")?;
            total = total.saturating_add(v.data.len());
            if total > limit {
                return Err(MatrixError::ElementLimitExceeded.into());
            }
            rows.last_mut().expect("row").push(v);
            match self.peek() {
                Some(Tok::Comma) => self.pos += 1,
                Some(Tok::Semi | Tok::RBracket) => {}
                _ => {
                    return Err(EvalError::Syntax(
                        "expected , ; or ] in matrix literal".into(),
                    ));
                }
            }
        }
        rows.retain(|r| !r.is_empty());
        if rows.is_empty() {
            return Err(EvalError::Syntax("empty matrix literal".into()));
        }
        self.charge(total)?;
        Ok(Matrix::concat(&rows, limit)?)
    }

    fn variable(&self, name: &str) -> Option<Value> {
        let nb = self.nb;
        nb.vars
            .get(name)
            .map(|m| Value::Real(m.clone()))
            .or_else(|| nb.complex.get(name).map(|z| Value::Complex(z.clone())))
    }

    fn index_var(&mut self, name: &str, args: &[Index]) -> Result<Matrix, EvalError> {
        let nb = self.nb;
        let m = nb.vars.get(name).ok_or_else(|| {
            EvalError::Unsupported("indexing does not support complex values".into())
        })?;
        let max_e = self.limit();
        match args {
            [] => {
                self.charge(m.data.len())?;
                Ok(m.clone())
            }
            [i] => {
                self.charge(i.count(m.data.len()))?;
                Ok(m.index1(i, max_e)?)
            }
            [i, j] => {
                self.charge(i.count(m.rows).saturating_mul(j.count(m.cols)))?;
                Ok(m.index2(i, j, max_e)?)
            }
            _ => Err(EvalError::Syntax("at most two indices".into())),
        }
    }

    fn parse_primary(&mut self) -> Result<Value, EvalError> {
        let t = self
            .peek()
            .cloned()
            .ok_or_else(|| EvalError::Syntax("unexpected end".into()))?;
        self.pos += 1;
        match t {
            Tok::Num(v) => Ok(Value::Real(Matrix::scalar(v))),
            Tok::LParen => {
                let v = self.parse_expr()?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    return Err(EvalError::Syntax("expected )".into()));
                }
                self.pos += 1;
                Ok(v)
            }
            Tok::LBracket => self.parse_literal().map(Value::Real),
            Tok::Str(_) => Err(EvalError::Unsupported(
                "strings are only arguments of rng, xlabel and ylabel".into(),
            )),
            Tok::Ident(name) => {
                if matches!(self.peek(), Some(Tok::LParen)) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        loop {
                            if args.len() == 3 {
                                return Err(EvalError::Syntax("too many arguments".into()));
                            }
                            let colon = matches!(self.peek(), Some(Tok::Colon))
                                && matches!(
                                    self.toks.get(self.pos + 1),
                                    Some(Tok::Comma | Tok::RParen)
                                );
                            if colon {
                                self.pos += 1;
                                args.push(None);
                            } else {
                                args.push(Some(self.parse_expr()?));
                            }
                            if matches!(self.peek(), Some(Tok::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        return Err(EvalError::Syntax("expected )".into()));
                    }
                    self.pos += 1;
                    let indexable =
                        self.nb.vars.contains_key(&name) || self.nb.complex.contains_key(&name);
                    if !is_builtin_in(self.nb.dialect, &name) && indexable {
                        if args.is_empty()
                            && let Some(value) = self.variable(&name)
                        {
                            self.charge(value.len())?;
                            return Ok(value);
                        }
                        let args = args
                            .into_iter()
                            .map(|a| match a {
                                Some(value) => value.real("an index").map(Index::At),
                                None => Ok(Index::All),
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        return self.index_var(&name, &args).map(Value::Real);
                    }
                    let args = args
                        .into_iter()
                        .map(|a| {
                            a.ok_or_else(|| {
                                EvalError::Syntax("':' is only valid as an index".into())
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    self.call(&name, args)
                } else {
                    match name.as_str() {
                        "pi" => Ok(Value::Real(Matrix::scalar(std::f64::consts::PI))),
                        _ => self
                            .variable(&name)
                            .ok_or(EvalError::UnknownIdentifier(name)),
                    }
                }
            }
            _ => Err(EvalError::Syntax("unexpected token".into())),
        }
    }

    /// Builtins that are new in v2 or take complex input there. Everything else
    /// goes to [`Self::call_builtin`] with real matrices only.
    fn call(&mut self, name: &str, args: Vec<Value>) -> Result<Value, EvalError> {
        let max_e = self.limit();
        if self.nb.dialect == Dialect::V2 {
            match (name, args.as_slice()) {
                ("abs", [Value::Complex(z)]) => {
                    self.charge(z.re.data.len())?;
                    let mut out = z.re.clone();
                    for (a, b) in out.data.iter_mut().zip(&z.im.data) {
                        *a = a.hypot(*b);
                    }
                    out.validate()?;
                    return Ok(Value::Real(out));
                }
                ("real", [Value::Real(m)]) => {
                    self.charge(m.data.len())?;
                    return Ok(Value::Real(m.clone()));
                }
                ("imag", [Value::Real(m)]) => {
                    self.charge(m.data.len())?;
                    return Ok(Value::Real(m.map(|_| 0.0)));
                }
                ("real" | "imag", [Value::Complex(z)]) => {
                    self.charge(z.re.data.len())?;
                    let part = if name == "real" { &z.re } else { &z.im };
                    return Ok(Value::Real(part.clone()));
                }
                ("fftshift", [value]) => {
                    self.charge(value.elements())?;
                    return Ok(match value {
                        Value::Real(m) => Value::Real(m.fftshift()),
                        Value::Complex(z) => Value::Complex(ComplexMatrix {
                            re: z.re.fftshift(),
                            im: z.im.fftshift(),
                        }),
                    });
                }
                ("length", [value]) => {
                    let m = value.shape();
                    let n = m.rows.max(m.cols);
                    return Ok(Value::Real(Matrix::scalar(n as f64)));
                }
                ("size", [value, rest @ ..]) if rest.len() <= 1 => {
                    let m = value.shape();
                    let (rows, cols) = (m.rows as f64, m.cols as f64);
                    let out = match rest {
                        [Value::Real(d)] if d.is_scalar() => {
                            let d = d.data[0];
                            if d < 1.0 || d.fract() != 0.0 {
                                return Err(MatrixError::InvalidValue.into());
                            }
                            Matrix::scalar(if d == 1.0 {
                                rows
                            } else if d == 2.0 {
                                cols
                            } else {
                                1.0
                            })
                        }
                        [] => Matrix::from_vec(1, 2, vec![rows, cols], max_e)?,
                        _ => return Err(MatrixError::ShapeMismatch.into()),
                    };
                    return Ok(Value::Real(out));
                }
                ("fft", [Value::Real(x)]) => {
                    if x.rows != 1 && x.cols != 1 {
                        return Err(MatrixError::ShapeMismatch.into());
                    }
                    let n = x.data.len();
                    if n.saturating_mul(2) > max_e {
                        return Err(MatrixError::ElementLimitExceeded.into());
                    }
                    self.charge(fft_cost(n))?;
                    let (re, im) = fft_real(&x.data);
                    return Ok(Value::Complex(ComplexMatrix {
                        re: Matrix::from_vec(x.rows, x.cols, re, max_e)?,
                        im: Matrix::from_vec(x.rows, x.cols, im, max_e)?,
                    }));
                }
                _ => {}
            }
        }
        let args = args
            .into_iter()
            .map(|value| value.real(name))
            .collect::<Result<Vec<_>, _>>()?;
        if self.nb.dialect == Dialect::V2 && name == "randn" {
            return self.randn(&args).map(Value::Real);
        }
        self.call_builtin(name, &args).map(Value::Real)
    }

    /// `randn()`, `randn(n)` (square), `randn([r c])` or `randn(r, c)`.
    /// Seeded Box-Muller samples: deterministic, but not MATLAB's.
    fn randn(&mut self, args: &[Matrix]) -> Result<Matrix, EvalError> {
        let dims = match args {
            [] => [1.0, 1.0],
            [n] if n.is_scalar() => [n.data[0]; 2],
            [sz] if sz.rows == 1 && sz.cols == 2 => [sz.data[0], sz.data[1]],
            [r, c] if r.is_scalar() && c.is_scalar() => [r.data[0], c.data[0]],
            _ => return Err(MatrixError::ShapeMismatch.into()),
        };
        if dims.iter().any(|&d| d < 1.0 || d.fract() != 0.0) {
            return Err(MatrixError::InvalidValue.into());
        }
        if dims[0] * dims[1] > self.limit() as f64 {
            return Err(MatrixError::ElementLimitExceeded.into());
        }
        let (rows, cols) = (dims[0] as usize, dims[1] as usize);
        self.charge(rows * cols)?;
        let rng = &mut self.rng;
        let data = (0..rows * cols)
            .map(|_| {
                // `1 - u` lies in (0, 1], so the logarithm is finite.
                let radius = (-2.0 * (1.0 - rng.next_f64_unit()).ln()).sqrt();
                radius * (std::f64::consts::TAU * rng.next_f64_unit()).cos()
            })
            .collect();
        Ok(Matrix::from_vec(rows, cols, data, self.limit())?)
    }

    fn call_builtin(&mut self, name: &str, args: &[Matrix]) -> Result<Matrix, EvalError> {
        let max_e = self.limit();
        let count = |x: f64| -> Result<usize, MatrixError> {
            if x < 1.0 || x.fract() != 0.0 {
                return Err(MatrixError::InvalidValue);
            }
            if x > max_e as f64 {
                return Err(MatrixError::ElementLimitExceeded);
            }
            Ok(x as usize)
        };
        let vector = |m: &Matrix| -> Result<(), MatrixError> {
            if m.rows != 1 && m.cols != 1 {
                return Err(MatrixError::ShapeMismatch);
            }
            Ok(())
        };
        match (name, args) {
            ("zeros", [r, c]) if r.is_scalar() && c.is_scalar() => {
                Ok(Matrix::zeros(count(r.data[0])?, count(c.data[0])?, max_e)?)
            }
            ("eye", [n]) if n.is_scalar() => Ok(Matrix::eye(count(n.data[0])?, max_e)?),
            ("linspace", [a, b, n]) if a.is_scalar() && b.is_scalar() && n.is_scalar() => Ok(
                Matrix::linspace(a.data[0], b.data[0], count(n.data[0])?, max_e)?,
            ),
            ("sin", [m]) => Ok(m.map(f64::sin)),
            ("cos", [m]) => Ok(m.map(f64::cos)),
            ("norm", [m]) => Ok(Matrix::scalar(m.norm())),
            ("mean", [m]) => Ok(Matrix::scalar(m.mean())),
            ("fft_mag", [m]) => {
                vector(m)?;
                let padded = m.data.len().next_power_of_two();
                self.charge(padded * padded.ilog2() as usize)?;
                let mag = fft_magnitude(&m.data);
                let len = mag.len();
                Ok(Matrix::from_vec(1, len, mag, max_e)?)
            }
            ("fir_lowpass", [taps, fc, fs])
                if taps.is_scalar() && fc.is_scalar() && fs.is_scalar() =>
            {
                let n = count(taps.data[0])?.max(3) | 1;
                if n > max_e {
                    return Err(MatrixError::ElementLimitExceeded.into());
                }
                if fs.data[0] <= 0.0 || !(1e-4..=0.49).contains(&(fc.data[0] / fs.data[0])) {
                    return Err(MatrixError::InvalidValue.into());
                }
                let h = fir_lowpass(n, fc.data[0], fs.data[0]);
                let len = h.len();
                Ok(Matrix::from_vec(1, len, h, max_e)?)
            }
            ("conv", [sig, kern]) => {
                vector(sig)?;
                vector(kern)?;
                self.charge(sig.data.len().saturating_mul(kern.data.len()))?;
                let y = conv1d_same(&sig.data, &kern.data);
                let len = y.len();
                Ok(Matrix::from_vec(1, len, y, max_e)?)
            }
            ("solve", [a, b]) => {
                self.charge(a.rows.saturating_pow(3))?;
                Ok(a.solve(b)?)
            }
            ("abs", [m]) => {
                self.charge(m.data.len())?;
                Ok(m.map(f64::abs))
            }
            ("log10", [m]) => {
                self.charge(m.data.len())?;
                if m.data.iter().any(|&x| x <= 0.0) {
                    return Err(MatrixError::InvalidValue.into());
                }
                Ok(m.map(f64::log10))
            }
            // Dense decompositions charge a flop-style estimate before running.
            ("svd_s", [a]) => {
                let k = a.rows.min(a.cols);
                self.charge(dense_cost(a.rows, a.cols, k))?;
                Ok(a.svd_s()?)
            }
            ("eig_sym", [a]) => {
                let n = a.rows.max(a.cols);
                self.charge(dense_cost(n, n, n))?;
                Ok(a.eig_sym()?)
            }
            ("lstsq", [a, b]) => {
                let k = a.rows.min(a.cols);
                self.charge(dense_cost(a.rows, a.cols, k).saturating_add(a.data.len()))?;
                Ok(a.lstsq(b)?)
            }
            ("cholesky", [a]) => {
                self.charge(a.rows.max(a.cols).saturating_pow(3))?;
                Ok(a.cholesky()?)
            }
            // `fft(x)` of a length-N vector is the unpadded, unnormalized DFT
            // packed as a 2 x N matrix: row 1 is the real part, row 2 imaginary.
            ("fft", [x]) => {
                vector(x)?;
                let n = x.data.len();
                if n.saturating_mul(2) > max_e {
                    return Err(MatrixError::ElementLimitExceeded.into());
                }
                self.charge(fft_cost(n))?;
                let (mut re, im) = fft_real(&x.data);
                re.extend(im);
                Ok(Matrix::from_vec(2, n, re, max_e)?)
            }
            // Inverse of `fft`: takes a 2 x N [re; im] matrix and returns the
            // real part of the 1/N-scaled inverse DFT as a 1 x N row.
            ("ifft_real", [x]) => {
                if x.rows != 2 {
                    return Err(MatrixError::ShapeMismatch.into());
                }
                let n = x.cols;
                self.charge(fft_cost(n))?;
                let y = ifft_real(&x.data[..n], &x.data[n..]);
                Ok(Matrix::from_vec(1, n, y, max_e)?)
            }
            ("det", [a]) => {
                self.charge(a.rows.saturating_pow(3))?;
                Ok(Matrix::scalar(a.det()?))
            }
            ("inv", [a]) => {
                self.charge(a.rows.saturating_pow(3))?;
                Ok(a.inv()?)
            }
            ("trace", [a]) => {
                self.charge(a.data.len())?;
                Ok(Matrix::scalar(a.trace()?))
            }
            // A vector becomes a square diagonal matrix, so charge its output.
            ("diag", [m]) => {
                let n = m.data.len();
                let out = if m.rows == 1 || m.cols == 1 {
                    n.saturating_mul(n)
                } else {
                    m.rows.min(m.cols)
                };
                self.charge(n.max(out))?;
                Ok(m.diag(max_e)?)
            }
            ("cond", [a]) => {
                self.charge(dense_cost(a.rows, a.cols, a.rows.min(a.cols)))?;
                Ok(Matrix::scalar(a.cond()?))
            }
            ("rank", [a, rest @ ..]) if rest.len() <= 1 => {
                let tol = scalar_arg(rest)?;
                self.charge(dense_cost(a.rows, a.cols, a.rows.min(a.cols)))?;
                Ok(Matrix::scalar(a.rank(tol)? as f64))
            }
            ("pinv", [a, rest @ ..]) if rest.len() <= 1 => {
                let tol = scalar_arg(rest)?;
                self.charge(dense_cost(a.rows, a.cols, a.rows.min(a.cols)))?;
                Ok(a.pinv(tol, max_e)?)
            }
            // Reductions run over every element, like `norm` and `mean`.
            ("sum", [m]) => {
                self.charge(m.data.len())?;
                Ok(Matrix::scalar(finite_value(m.data.iter().sum())?))
            }
            ("min", [m]) => {
                self.charge(m.data.len())?;
                Ok(Matrix::scalar(
                    m.data.iter().copied().fold(f64::INFINITY, f64::min),
                ))
            }
            ("max", [m]) => {
                self.charge(m.data.len())?;
                Ok(Matrix::scalar(
                    m.data.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                ))
            }
            ("sqrt", [m]) => {
                self.charge(m.data.len())?;
                if m.data.iter().any(|&x| x < 0.0) {
                    return Err(MatrixError::InvalidValue.into());
                }
                Ok(m.map(f64::sqrt))
            }
            ("exp", [m]) => {
                self.charge(m.data.len())?;
                let out = m.map(f64::exp);
                out.validate()?;
                Ok(out)
            }
            ("ln", [m]) => {
                self.charge(m.data.len())?;
                if m.data.iter().any(|&x| x <= 0.0) {
                    return Err(MatrixError::InvalidValue.into());
                }
                Ok(m.map(f64::ln))
            }
            _ => Err(EvalError::UnknownIdentifier(format!(
                "{name}/{}",
                args.len()
            ))),
        }
    }
}

/// MATLAB's `start:step:stop`, following the endpoint rules MathWorks publishes
/// as `colonop`: round the step count, keep it when the last value misses `stop`
/// only by rounding, and fill from both ends toward the middle.
fn colon(start: f64, step: f64, stop: f64, limit: usize) -> Result<Matrix, EvalError> {
    if ![start, step, stop].iter().all(|v| v.is_finite()) {
        return Err(MatrixError::InvalidValue.into());
    }
    if step == 0.0 || (step > 0.0 && start > stop) || (step < 0.0 && start < stop) {
        return Err(EvalError::Unsupported(format!(
            "range {start}:{step}:{stop} is empty; empty matrices are not supported"
        )));
    }
    let tolerance = 2.0 * f64::EPSILON * start.abs().max(stop.abs());
    let sign = step.signum();
    let mut steps = ((stop - start) / step).round();
    if sign * (start + steps * step - stop) > tolerance {
        steps -= 1.0;
    }
    // Also rejects the infinite count of a span that overflows.
    if !(0.0..limit as f64).contains(&steps) {
        return Err(MatrixError::ElementLimitExceeded.into());
    }
    let mut last = start + steps * step;
    if sign * (last - stop) > -tolerance {
        last = stop;
    }
    let n = steps as usize;
    let mut data = vec![0.0; n + 1];
    for k in 0..=n / 2 {
        data[k] = start + k as f64 * step;
        data[n - k] = last - k as f64 * step;
    }
    if n.is_multiple_of(2) {
        data[n / 2] = (start + last) / 2.0;
    }
    Ok(Matrix::from_vec(1, n + 1, data, limit)?)
}

/// Optional trailing scalar argument (e.g. the `tol` of `rank(A, tol)`).
fn scalar_arg(rest: &[Matrix]) -> Result<Option<f64>, MatrixError> {
    match rest {
        [] => Ok(None),
        [t] if t.is_scalar() => Ok(Some(t.data[0])),
        _ => Err(MatrixError::ShapeMismatch),
    }
}

fn finite_value(x: f64) -> Result<f64, MatrixError> {
    x.is_finite().then_some(x).ok_or(MatrixError::InvalidValue)
}

/// Work estimate for an `m x n` dense decomposition with `k = min(m, n)`.
fn dense_cost(m: usize, n: usize, k: usize) -> usize {
    m.saturating_mul(n).saturating_mul(k).saturating_mul(4)
}

/// Work estimate for an arbitrary-length FFT (Bluestein pads to 2N).
fn fft_cost(n: usize) -> usize {
    let m = n.saturating_mul(2).max(2).next_power_of_two();
    m.saturating_mul(m.ilog2() as usize + 1)
}

#[must_use]
pub fn render_svg_line_plot(values: &[f64], width: usize, height: usize) -> String {
    let min_v = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1e-12);
    let mut pts = String::new();
    for (i, &v) in values.iter().enumerate() {
        let x = if values.len() <= 1 {
            0.0
        } else {
            (i as f64 / (values.len() - 1) as f64) * (width as f64 - 20.0) + 10.0
        };
        let y = (height as f64 - 10.0) - ((v - min_v) / span) * (height as f64 - 20.0);
        if i > 0 {
            pts.push(' ');
        }
        pts.push_str(&format!("{x:.2},{y:.2}"));
    }
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">\n  <rect width=\"100%\" height=\"100%\" fill=\"#111822\"/>\n  <polyline fill=\"none\" stroke=\"#38bdf8\" stroke-width=\"1.5\" points=\"{pts}\"/>\n</svg>\n"
    )
}
