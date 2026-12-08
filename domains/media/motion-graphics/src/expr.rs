//! Bounded deterministic arithmetic/motion expression parser & evaluator.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExprContext {
    pub t: f64,
    pub index: f64,
    pub duration: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprError {
    Syntax(String),
    UnknownSymbol(String),
    OpLimitExceeded,
    MathDomain(&'static str),
}

impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(m) => write!(f, "expression syntax error: {m}"),
            Self::UnknownSymbol(s) => write!(f, "unknown expression symbol: {s}"),
            Self::OpLimitExceeded => write!(f, "expression operation budget exceeded"),
            Self::MathDomain(m) => write!(f, "expression math error: {m}"),
        }
    }
}

impl std::error::Error for ExprError {}

#[derive(Debug, Clone, PartialEq)]
enum Token {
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

pub fn eval_expression(src: &str, ctx: ExprContext, max_ops: usize) -> Result<f64, ExprError> {
    if !ctx.t.is_finite() || !ctx.index.is_finite() || !ctx.duration.is_finite() {
        return Err(ExprError::MathDomain("non-finite context"));
    }
    let tokens = tokenize(src)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        ctx,
        ops: 0,
        max_ops,
    };
    let val = parser.parse_expr()?;
    if parser.pos != tokens.len() {
        return Err(ExprError::Syntax("trailing tokens".into()));
    }
    if !val.is_finite() {
        return Err(ExprError::MathDomain("non-finite result"));
    }
    Ok(val)
}

fn tokenize(src: &str) -> Result<Vec<Token>, ExprError> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '+' => { out.push(Token::Plus); i += 1; }
            '-' => { out.push(Token::Minus); i += 1; }
            '*' => { out.push(Token::Star); i += 1; }
            '/' => { out.push(Token::Slash); i += 1; }
            '(' => { out.push(Token::LParen); i += 1; }
            ')' => { out.push(Token::RParen); i += 1; }
            ',' => { out.push(Token::Comma); i += 1; }
            c if c.is_ascii_digit() || c == '.' => {
                let start = i;
                while i < bytes.len() && ((bytes[i] as char).is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                let n: f64 = src[start..i].parse().map_err(|_| ExprError::Syntax("bad number".into()))?;
                out.push(Token::Num(n));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < bytes.len() && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                out.push(Token::Ident(src[start..i].to_string()));
            }
            _ => return Err(ExprError::Syntax(format!("unexpected character {ch:?}"))),
        }
    }
    if out.is_empty() {
        return Err(ExprError::Syntax("empty expression".into()));
    }
    Ok(out)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    ctx: ExprContext,
    ops: usize,
    max_ops: usize,
}

impl Parser<'_> {
    fn tick(&mut self) -> Result<(), ExprError> {
        self.ops += 1;
        if self.ops > self.max_ops {
            Err(ExprError::OpLimitExceeded)
        } else {
            Ok(())
        }
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn parse_expr(&mut self) -> Result<f64, ExprError> {
        let mut lhs = self.parse_term()?;
        while let Some(tok) = self.peek().cloned() {
            match tok {
                Token::Plus => {
                    self.pos += 1;
                    self.tick()?;
                    lhs += self.parse_term()?;
                }
                Token::Minus => {
                    self.pos += 1;
                    self.tick()?;
                    lhs -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_term(&mut self) -> Result<f64, ExprError> {
        let mut lhs = self.parse_unary()?;
        while let Some(tok) = self.peek().cloned() {
            match tok {
                Token::Star => {
                    self.pos += 1;
                    self.tick()?;
                    lhs *= self.parse_unary()?;
                }
                Token::Slash => {
                    self.pos += 1;
                    self.tick()?;
                    let rhs = self.parse_unary()?;
                    if rhs.abs() <= 1e-15 {
                        return Err(ExprError::MathDomain("division by zero"));
                    }
                    lhs /= rhs;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<f64, ExprError> {
        if matches!(self.peek(), Some(Token::Minus)) {
            self.pos += 1;
            self.tick()?;
            return Ok(-self.parse_unary()?);
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<f64, ExprError> {
        self.tick()?;
        let tok = self.peek().cloned().ok_or_else(|| ExprError::Syntax("unexpected end".into()))?;
        self.pos += 1;
        match tok {
            Token::Num(v) => Ok(v),
            Token::LParen => {
                let v = self.parse_expr()?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return Err(ExprError::Syntax("expected )".into()));
                }
                self.pos += 1;
                Ok(v)
            }
            Token::Ident(name) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek(), Some(Token::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        return Err(ExprError::Syntax("expected ) after call".into()));
                    }
                    self.pos += 1;
                    self.eval_fn(&name, &args)
                } else {
                    match name.as_str() {
                        "t" => Ok(self.ctx.t),
                        "index" => Ok(self.ctx.index),
                        "duration" => Ok(self.ctx.duration),
                        "pi" => Ok(std::f64::consts::PI),
                        _ => Err(ExprError::UnknownSymbol(name)),
                    }
                }
            }
            _ => Err(ExprError::Syntax("unexpected token".into())),
        }
    }

    fn eval_fn(&self, name: &str, args: &[f64]) -> Result<f64, ExprError> {
        match (name, args) {
            ("sin", [x]) => Ok(x.sin()),
            ("cos", [x]) => Ok(x.cos()),
            ("clamp", [x, lo, hi]) if lo <= hi => Ok(x.clamp(*lo, *hi)),
            ("lerp", [a, b, u]) => Ok(a + (b - a) * u),
            ("smoothstep", [e0, e1, x]) if (e1 - e0).abs() > 1e-12 => {
                let u = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
                Ok(u * u * (3.0 - 2.0 * u))
            }
            _ => Err(ExprError::UnknownSymbol(format!("{name}/{}", args.len()))),
        }
    }
}
