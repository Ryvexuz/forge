//! Restricted deterministic per-face attribute script evaluator with fuel limits and zero I/O.

use std::fmt;

use crate::config::ProceduralConfig;
use crate::mesh::IndexedMesh;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptError {
    OversizedScript,
    EmptyScript,
    ForbiddenCapability(String),
    SyntaxError(String),
    DivisionByZero,
    FuelExceeded,
    NonFiniteResult,
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OversizedScript => write!(f, "attribute script exceeds max_script_bytes"),
            Self::EmptyScript => write!(f, "attribute script is empty"),
            Self::ForbiddenCapability(k) => write!(f, "forbidden capability or identifier `{k}` in script"),
            Self::SyntaxError(m) => write!(f, "script syntax error: {m}"),
            Self::DivisionByZero => write!(f, "script division by zero"),
            Self::FuelExceeded => write!(f, "script exceeded instruction fuel cap"),
            Self::NonFiniteResult => write!(f, "script produced non-finite value"),
        }
    }
}

impl std::error::Error for ScriptError {}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Str(String),
    Plus,
    Minus,
    Star,
    Slash,
    EqEq,
    Lt,
    Gt,
    LParen,
    RParen,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Num(f64),
    Str(String),
    Var(String),
    Bin { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr> },
    Cond { pred: Box<Expr>, then_e: Box<Expr>, else_e: Box<Expr> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    Lt,
    Gt,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Num(f64),
    Str(String),
}

const ALLOWED_VARS: [&str; 6] = ["floor", "width", "floors", "face_idx", "material", "loop_step"];
const FORBIDDEN_SUBSTRINGS: [&str; 6] = ["std::fs", "std::process", "std::net", "Command", "while", "loop"];

fn tokenize(src: &str, cfg: &ProceduralConfig) -> Result<Vec<Tok>, ScriptError> {
    if src.trim().is_empty() {
        return Err(ScriptError::EmptyScript);
    }
    if src.len() > cfg.max_script_bytes {
        return Err(ScriptError::OversizedScript);
    }
    for bad in FORBIDDEN_SUBSTRINGS {
        if src.contains(bad) {
            return Err(ScriptError::ForbiddenCapability(bad.to_string()));
        }
    }
    let bytes = src.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => { toks.push(Tok::Plus); i += 1; }
            b'-' => { toks.push(Tok::Minus); i += 1; }
            b'*' => { toks.push(Tok::Star); i += 1; }
            b'/' => { toks.push(Tok::Slash); i += 1; }
            b'(' => { toks.push(Tok::LParen); i += 1; }
            b')' => { toks.push(Tok::RParen); i += 1; }
            b'<' => { toks.push(Tok::Lt); i += 1; }
            b'>' => { toks.push(Tok::Gt); i += 1; }
            b'=' if bytes.get(i + 1) == Some(&b'=') => {
                toks.push(Tok::EqEq);
                i += 2;
            }
            b'"' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(ScriptError::SyntaxError("unclosed string".into()));
                }
                toks.push(Tok::Str(src[start..i].to_string()));
                i += 1;
            }
            b'0'..=b'9' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                let n: f64 = src[start..i]
                    .parse()
                    .map_err(|_| ScriptError::SyntaxError("bad number".into()))?;
                toks.push(Tok::Num(n));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let ident = &src[start..i];
                if ident != "if" && ident != "then" && ident != "else" && !ALLOWED_VARS.contains(&ident) {
                    return Err(ScriptError::ForbiddenCapability(ident.to_string()));
                }
                toks.push(Tok::Ident(ident.to_string()));
            }
            _ => return Err(ScriptError::SyntaxError(format!("unexpected byte `{}`", b as char))),
        }
    }
    Ok(toks)
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a Tok> {
        let t = self.toks.get(self.pos);
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn parse_expr(&mut self, depth: usize) -> Result<Expr, ScriptError> {
        if depth > 32 {
            return Err(ScriptError::SyntaxError("nesting depth exceeded".into()));
        }
        if matches!(self.peek(), Some(Tok::Ident(s)) if s == "if") {
            self.next();
            let pred = self.parse_cmp(depth + 1)?;
            if !matches!(self.next(), Some(Tok::Ident(s)) if s == "then") {
                return Err(ScriptError::SyntaxError("expected `then`".into()));
            }
            let then_e = self.parse_expr(depth + 1)?;
            if !matches!(self.next(), Some(Tok::Ident(s)) if s == "else") {
                return Err(ScriptError::SyntaxError("expected `else`".into()));
            }
            let else_e = self.parse_expr(depth + 1)?;
            return Ok(Expr::Cond {
                pred: Box::new(pred),
                then_e: Box::new(then_e),
                else_e: Box::new(else_e),
            });
        }
        self.parse_cmp(depth + 1)
    }

    fn parse_cmp(&mut self, depth: usize) -> Result<Expr, ScriptError> {
        let mut lhs = self.parse_add(depth)?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Tok::EqEq => BinOp::Eq,
                Tok::Lt => BinOp::Lt,
                Tok::Gt => BinOp::Gt,
                _ => break,
            };
            self.next();
            let rhs = self.parse_add(depth)?;
            lhs = Expr::Bin {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_add(&mut self, depth: usize) -> Result<Expr, ScriptError> {
        let mut lhs = self.parse_mul(depth)?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul(depth)?;
            lhs = Expr::Bin {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self, depth: usize) -> Result<Expr, ScriptError> {
        let mut lhs = self.parse_atom(depth)?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                _ => break,
            };
            self.next();
            let rhs = self.parse_atom(depth)?;
            lhs = Expr::Bin {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_atom(&mut self, depth: usize) -> Result<Expr, ScriptError> {
        match self.next() {
            Some(Tok::Num(n)) => Ok(Expr::Num(*n)),
            Some(Tok::Str(s)) => Ok(Expr::Str(s.clone())),
            Some(Tok::Ident(id)) => Ok(Expr::Var(id.clone())),
            Some(Tok::LParen) => {
                let inner = self.parse_expr(depth + 1)?;
                if !matches!(self.next(), Some(Tok::RParen)) {
                    return Err(ScriptError::SyntaxError("missing `)`".into()));
                }
                Ok(inner)
            }
            _ => Err(ScriptError::SyntaxError("unexpected token".into())),
        }
    }
}

pub fn compile_script(src: &str, cfg: &ProceduralConfig) -> Result<Expr, ScriptError> {
    let toks = tokenize(src, cfg)?;
    let mut p = Parser { toks: &toks, pos: 0 };
    let expr = p.parse_expr(0)?;
    if p.pos != toks.len() {
        return Err(ScriptError::SyntaxError("trailing tokens".into()));
    }
    Ok(expr)
}

fn eval_expr(
    expr: &Expr,
    floor: i64,
    width: f64,
    floors: usize,
    face_idx: usize,
    mat: &str,
    fuel: &mut usize,
) -> Result<Val, ScriptError> {
    if *fuel == 0 {
        return Err(ScriptError::FuelExceeded);
    }
    *fuel -= 1;
    match expr {
        Expr::Num(n) => Ok(Val::Num(*n)),
        Expr::Str(s) => Ok(Val::Str(s.clone())),
        Expr::Var(v) => match v.as_str() {
            "floor" => Ok(Val::Num(floor as f64)),
            "width" => Ok(Val::Num(width)),
            "floors" => Ok(Val::Num(floors as f64)),
            "face_idx" => Ok(Val::Num(face_idx as f64)),
            "material" => Ok(Val::Str(mat.to_string())),
            _ => Err(ScriptError::ForbiddenCapability(v.clone())),
        },
        Expr::Cond { pred, then_e, else_e } => {
            let cond = match eval_expr(pred, floor, width, floors, face_idx, mat, fuel)? {
                Val::Num(n) => n != 0.0,
                Val::Str(s) => !s.is_empty(),
            };
            if cond {
                eval_expr(then_e, floor, width, floors, face_idx, mat, fuel)
            } else {
                eval_expr(else_e, floor, width, floors, face_idx, mat, fuel)
            }
        }
        Expr::Bin { op, lhs, rhs } => {
            let l = eval_expr(lhs, floor, width, floors, face_idx, mat, fuel)?;
            let r = eval_expr(rhs, floor, width, floors, face_idx, mat, fuel)?;
            match (l, r) {
                (Val::Num(a), Val::Num(b)) => {
                    let out = match op {
                        BinOp::Add => a + b,
                        BinOp::Sub => a - b,
                        BinOp::Mul => a * b,
                        BinOp::Div => {
                            if b == 0.0 {
                                return Err(ScriptError::DivisionByZero);
                            }
                            a / b
                        }
                        BinOp::Eq => if (a - b).abs() < 1e-12 { 1.0 } else { 0.0 },
                        BinOp::Lt => if a < b { 1.0 } else { 0.0 },
                        BinOp::Gt => if a > b { 1.0 } else { 0.0 },
                    };
                    if !out.is_finite() {
                        return Err(ScriptError::NonFiniteResult);
                    }
                    Ok(Val::Num(out))
                }
                (Val::Str(a), Val::Str(b)) if *op == BinOp::Eq => {
                    Ok(Val::Num(if a == b { 1.0 } else { 0.0 }))
                }
                _ => Err(ScriptError::SyntaxError("type mismatch in binary expression".into())),
            }
        }
    }
}

/// Applies compiled per-face script cleanly with bounded total fuel (`cfg.max_script_fuel`).
pub fn apply_face_attribute_script(
    mesh: &IndexedMesh,
    script: &str,
    width: f64,
    floors: usize,
    cfg: &ProceduralConfig,
) -> Result<IndexedMesh, ScriptError> {
    if mesh.faces.len() > cfg.max_attributes {
        return Err(ScriptError::FuelExceeded);
    }
    let expr = compile_script(script, cfg)?;
    let mut fuel = cfg.max_script_fuel;
    let mut tags = Vec::with_capacity(mesh.faces.len());
    for idx in 0..mesh.faces.len() {
        let val = eval_expr(
            &expr,
            mesh.face_floors[idx],
            width,
            floors,
            idx,
            &mesh.face_materials[idx],
            &mut fuel,
        )?;
        let tag = match val {
            Val::Str(s) => s,
            Val::Num(n) => format!("{n:.3}"),
        };
        tags.push(tag);
    }
    let mut out = mesh.clone();
    out.face_tags = tags;
    Ok(out)
}
