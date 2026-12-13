//! Stateful MATLAB-like expression notebook evaluator and SVG plot renderer.

use std::collections::BTreeMap;
use std::fmt;

use crate::dsp::{conv1d_same, fft_magnitude, fir_lowpass};
use crate::matrix::{Matrix, MatrixError};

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
        for stmt in script
            .lines()
            .flat_map(|line| line.split('#').next().expect("first segment").split(';'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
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
}

fn tokenize(src: &str) -> Result<Vec<Tok>, EvalError> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let ch = b[i] as char;
        if ch.is_ascii_whitespace() {
            i += 1;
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
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            ',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            c if c.is_ascii_digit() || c == '.' => {
                let s = i;
                while i < b.len() && ((b[i] as char).is_ascii_digit() || b[i] == b'.') {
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
            Tok::LParen => {
                depth += 1;
                if depth > 24 {
                    return Err(EvalError::Syntax("expression nesting exceeds 24".into()));
                }
            }
            Tok::RParen => depth = depth.saturating_sub(1),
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
                Tok::Slash => {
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

    fn parse_unary(&mut self) -> Result<Matrix, EvalError> {
        let mut negative = false;
        while matches!(self.peek(), Some(Tok::Minus)) {
            self.pos += 1;
            negative = !negative;
        }
        let v = self.parse_primary()?;
        v.validate()?;
        self.charge(v.data.len())?;
        Ok(if negative { v.map(|x| -x) } else { v })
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
            Tok::Ident(name) => {
                if matches!(self.peek(), Some(Tok::LParen)) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        loop {
                            if args.len() == 3 {
                                return Err(EvalError::Syntax("too many arguments".into()));
                            }
                            args.push(self.parse_add()?);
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
            _ => Err(EvalError::UnknownIdentifier(format!(
                "{name}/{}",
                args.len()
            ))),
        }
    }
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
