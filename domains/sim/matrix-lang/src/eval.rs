//! Stateful MATLAB-like expression notebook evaluator and SVG plot renderer.

use std::collections::BTreeMap;
use std::fmt;

use crate::dsp::{conv1d_same, fft_magnitude, fft_real, fir_lowpass, ifft_real};
use crate::matrix::{Index, Matrix, MatrixError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalError {
    Syntax(String),
    UnknownIdentifier(String),
    Matrix(MatrixError),
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(m) => write!(f, "notebook syntax error: {m}"),
            Self::UnknownIdentifier(s) => write!(f, "unknown symbol or function: {s}"),
            Self::Matrix(e) => write!(f, "{e}"),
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

/// Whether `name` is a builtin from [`BUILTINS`] or [`EXTRA_BUILTINS`].
#[must_use]
pub fn is_builtin(name: &str) -> bool {
    BUILTINS.contains(&name) || EXTRA_BUILTINS.contains(&name)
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
}

impl Notebook {
    #[must_use]
    pub fn new(max_elements: usize) -> Self {
        Self {
            max_elements,
            vars: BTreeMap::new(),
        }
    }

    pub fn run_cell(&mut self, script: &str) -> Result<Option<Matrix>, EvalError> {
        let mut staged = self.clone();
        let mut work = WORK_LIMIT;
        let last = staged.evaluate(script, &mut work)?;
        *self = staged;
        Ok(last)
    }

    // The caller owns the candidate state. Abandon it on the first error.
    pub(crate) fn evaluate(
        &mut self,
        script: &str,
        work: &mut usize,
    ) -> Result<Option<Matrix>, EvalError> {
        if script.len() > MAX_BYTES || self.max_elements == 0 {
            return Err(MatrixError::ElementLimitExceeded.into());
        }
        let mut last = None;
        let mut used = self.vars.values().map(|v| v.data.len()).sum::<usize>();
        for stmt in statements(script) {
            if let Some((lhs, rhs)) = stmt.split_once('=') {
                let name = lhs.trim();
                if !identifier(name) {
                    return Err(EvalError::Syntax(format!("invalid variable name {name:?}")));
                }
                let val = self.eval_expr(rhs, work)?;
                if let Some(prev) = self.vars.get(name) {
                    used -= prev.data.len();
                }
                used += val.data.len();
                if used > self.max_elements.min(crate::MAX_ELEMENTS) {
                    return Err(MatrixError::ElementLimitExceeded.into());
                }
                self.vars.insert(name.to_string(), val.clone());
                last = Some(val);
            } else {
                last = Some(self.eval_expr(stmt, work)?);
            }
        }
        Ok(last)
    }

    fn eval_expr(&self, src: &str, work: &mut usize) -> Result<Matrix, EvalError> {
        let toks = tokenize(src)?;
        let mut p = Parser {
            toks: &toks,
            pos: 0,
            nb: self,
            work,
        };
        let v = p.parse_add()?;
        if p.pos != toks.len() {
            return Err(EvalError::Syntax("unexpected trailing tokens".into()));
        }
        Ok(v)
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
}

impl Tok {
    fn ends_value(&self) -> bool {
        matches!(
            self,
            Self::Num(_) | Self::Ident(_) | Self::RParen | Self::RBracket | Self::Quote
        )
    }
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

fn tokenize(src: &str) -> Result<Vec<Tok>, EvalError> {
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
                out.push(Tok::Quote);
                i += 1;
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
                let n: f64 = src[s..i]
                    .parse()
                    .map_err(|_| EvalError::Syntax("bad number".into()))?;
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

    fn parse_add(&mut self) -> Result<Matrix, EvalError> {
        let mut lhs = self.parse_mul()?;
        while let Some(t) = self.peek().cloned() {
            match t {
                Tok::Plus => {
                    self.pos += 1;
                    let rhs = self.parse_mul()?;
                    self.charge(lhs.data.len().max(rhs.data.len()))?;
                    lhs = lhs.elementwise(&rhs, |a, b| Ok(a + b))?;
                }
                Tok::Minus => {
                    self.pos += 1;
                    let rhs = self.parse_mul()?;
                    self.charge(lhs.data.len().max(rhs.data.len()))?;
                    lhs = lhs.elementwise(&rhs, |a, b| Ok(a - b))?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Matrix, EvalError> {
        let mut lhs = self.parse_unary()?;
        while let Some(t) = self.peek().cloned() {
            match t {
                Tok::Star => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    if !lhs.is_scalar() && !rhs.is_scalar() {
                        let size = lhs
                            .rows
                            .checked_mul(rhs.cols)
                            .ok_or(MatrixError::ElementLimitExceeded)?;
                        if size > self.limit() {
                            return Err(MatrixError::ElementLimitExceeded.into());
                        }
                        self.charge(size.saturating_mul(lhs.cols))?;
                    }
                    self.charge(lhs.data.len().max(rhs.data.len()))?;
                    lhs = lhs.matmul(&rhs)?;
                }
                Tok::DotStar => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    self.charge(lhs.data.len().max(rhs.data.len()))?;
                    lhs = lhs.elementwise(&rhs, |a, b| Ok(a * b))?;
                }
                Tok::Slash | Tok::DotSlash => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    self.charge(lhs.data.len().max(rhs.data.len()))?;
                    lhs = lhs.elementwise(&rhs, |a, b| {
                        if b.abs() <= 1e-15 {
                            Err(MatrixError::InvalidValue)
                        } else {
                            Ok(a / b)
                        }
                    })?;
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

    fn parse_unary(&mut self) -> Result<Matrix, EvalError> {
        let negative = self.signs();
        let v = self.parse_power()?;
        v.validate()?;
        self.charge(v.data.len())?;
        Ok(if negative { v.map(|x| -x) } else { v })
    }

    /// Left-associative elementwise power; the exponent may carry its own sign.
    fn parse_power(&mut self) -> Result<Matrix, EvalError> {
        let mut base = self.parse_postfix()?;
        while matches!(self.peek(), Some(Tok::DotCaret)) {
            self.pos += 1;
            let negative = self.signs();
            let mut exp = self.parse_postfix()?;
            if negative {
                exp = exp.map(|x| -x);
            }
            self.charge(base.data.len().max(exp.data.len()))?;
            base = base.elementwise(&exp, |a, b| Ok(a.powf(b)))?;
        }
        Ok(base)
    }

    fn parse_postfix(&mut self) -> Result<Matrix, EvalError> {
        let mut v = self.parse_primary()?;
        while matches!(self.peek(), Some(Tok::Quote)) {
            self.pos += 1;
            self.charge(v.data.len())?;
            v = v.transpose();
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
            let v = self.parse_add()?;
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

    fn index_var(&mut self, name: &str, args: &[Index]) -> Result<Matrix, EvalError> {
        let nb = self.nb;
        let m = nb.vars.get(name).expect("caller checked the variable");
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

    fn parse_primary(&mut self) -> Result<Matrix, EvalError> {
        let t = self
            .peek()
            .cloned()
            .ok_or_else(|| EvalError::Syntax("unexpected end".into()))?;
        self.pos += 1;
        match t {
            Tok::Num(v) => Ok(Matrix::scalar(v)),
            Tok::LParen => {
                let v = self.parse_add()?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    return Err(EvalError::Syntax("expected )".into()));
                }
                self.pos += 1;
                Ok(v)
            }
            Tok::LBracket => self.parse_literal(),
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
                                args.push(Index::All);
                            } else {
                                args.push(Index::At(self.parse_add()?));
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
                    if !is_builtin(&name) && self.nb.vars.contains_key(&name) {
                        return self.index_var(&name, &args);
                    }
                    let args = args
                        .into_iter()
                        .map(|a| match a {
                            Index::At(m) => Ok(m),
                            Index::All => {
                                Err(EvalError::Syntax("':' is only valid as an index".into()))
                            }
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    self.call_builtin(&name, &args)
                } else {
                    match name.as_str() {
                        "pi" => Ok(Matrix::scalar(std::f64::consts::PI)),
                        _ => self
                            .nb
                            .vars
                            .get(&name)
                            .cloned()
                            .ok_or(EvalError::UnknownIdentifier(name)),
                    }
                }
            }
            _ => Err(EvalError::Syntax("unexpected token".into())),
        }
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
