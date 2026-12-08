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

pub struct Notebook {
    pub max_elements: usize,
    pub vars: BTreeMap<String, Matrix>,
}

impl Notebook {
    #[must_use]
    pub fn new(max_elements: usize) -> Self {
        Self { max_elements, vars: BTreeMap::new() }
    }

    pub fn run_cell(&mut self, script: &str) -> Result<Option<Matrix>, EvalError> {
        let mut last = None;
        for raw_stmt in script.split([';', '\n']) {
            let stmt = raw_stmt.split('#').next().unwrap_or("").trim();
            if stmt.is_empty() {
                continue;
            }
            if let Some((lhs, rhs)) = stmt.split_once('=')
                && !rhs.starts_with('=')
            {
                let name = lhs.trim();
                if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(EvalError::Syntax(format!("invalid variable name {name:?}")));
                }
                let val = self.eval_expr(rhs)?;
                self.vars.insert(name.to_string(), val.clone());
                last = Some(val);
            } else {
                last = Some(self.eval_expr(stmt)?);
            }
        }
        Ok(last)
    }

    fn eval_expr(&self, src: &str) -> Result<Matrix, EvalError> {
        let toks = tokenize(src)?;
        let mut p = Parser {
            toks: &toks,
            pos: 0,
            nb: self,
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
            '+' => { out.push(Tok::Plus); i += 1; }
            '-' => { out.push(Tok::Minus); i += 1; }
            '*' => { out.push(Tok::Star); i += 1; }
            '/' => { out.push(Tok::Slash); i += 1; }
            '(' => { out.push(Tok::LParen); i += 1; }
            ')' => { out.push(Tok::RParen); i += 1; }
            ',' => { out.push(Tok::Comma); i += 1; }
            c if c.is_ascii_digit() || c == '.' => {
                let s = i;
                while i < b.len() && ((b[i] as char).is_ascii_digit() || b[i] == b'.') {
                    i += 1;
                }
                let n: f64 = src[s..i].parse().map_err(|_| EvalError::Syntax("bad number".into()))?;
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
    Ok(out)
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
    nb: &'a Notebook,
}

impl Parser<'_> {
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
                    lhs = lhs.elementwise(&rhs, |a, b| Ok(a + b))?;
                }
                Tok::Minus => {
                    self.pos += 1;
                    let rhs = self.parse_mul()?;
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
                    lhs = lhs.matmul(&rhs)?;
                }
                Tok::Slash => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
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
        if matches!(self.peek(), Some(Tok::Minus)) {
            self.pos += 1;
            let v = self.parse_unary()?;
            return Ok(v.map(|x| -x));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Matrix, EvalError> {
        let t = self.peek().cloned().ok_or_else(|| EvalError::Syntax("unexpected end".into()))?;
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
                        _ => self.nb.vars.get(&name).cloned().ok_or(EvalError::UnknownIdentifier(name)),
                    }
                }
            }
            _ => Err(EvalError::Syntax("unexpected token".into())),
        }
    }

    fn call_builtin(&self, name: &str, args: &[Matrix]) -> Result<Matrix, EvalError> {
        let max_e = self.nb.max_elements;
        match (name, args) {
            ("zeros", [r, c]) if r.is_scalar() && c.is_scalar() => {
                Ok(Matrix::zeros(r.data[0].round() as usize, c.data[0].round() as usize, max_e)?)
            }
            ("eye", [n]) if n.is_scalar() => Ok(Matrix::eye(n.data[0].round() as usize, max_e)?),
            ("linspace", [a, b, n]) if a.is_scalar() && b.is_scalar() && n.is_scalar() => {
                Ok(Matrix::linspace(a.data[0], b.data[0], n.data[0].round() as usize, max_e)?)
            }
            ("sin", [m]) => Ok(m.map(f64::sin)),
            ("cos", [m]) => Ok(m.map(f64::cos)),
            ("norm", [m]) => Ok(Matrix::scalar(m.norm())),
            ("mean", [m]) => Ok(Matrix::scalar(m.mean())),
            ("fft_mag", [m]) => {
                let mag = fft_magnitude(&m.data);
                let len = mag.len();
                Ok(Matrix::from_vec(1, len, mag, max_e)?)
            }
            ("fir_lowpass", [taps, fc, fs]) if taps.is_scalar() && fc.is_scalar() && fs.is_scalar() => {
                let h = fir_lowpass(taps.data[0].round() as usize, fc.data[0], fs.data[0]);
                let len = h.len();
                Ok(Matrix::from_vec(1, len, h, max_e)?)
            }
            ("conv", [sig, kern]) => {
                let y = conv1d_same(&sig.data, &kern.data);
                let len = y.len();
                Ok(Matrix::from_vec(1, len, y, max_e)?)
            }
            ("solve", [a, b]) => Ok(a.solve(b)?),
            _ => Err(EvalError::UnknownIdentifier(format!("{name}/{}", args.len()))),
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
