//! Conditional breakpoint expressions: a small C-like integer language.
//!
//! [`parse`] turns source such as `frame.depth > 3 && (flags & 0x4) != 0`
//! into an [`Expr`] with a Pratt parser that follows C operator precedence.
//! [`eval`] evaluates it over 64-bit signed integers with variables taken
//! from a `BTreeMap`; [`should_break`] does both and treats non-zero as true.
//!
//! # Language
//!
//! - Literals: decimal (`42`), hex (`0x2A`), binary (`0b101010`); `_` may
//!   separate digits after the first digit (`1_000`, `0xFF_FF`).
//! - Identifiers: `[A-Za-z_][A-Za-z0-9_.]*`, so dotted names such as
//!   `self.len` are a single variable.
//! - Unary: `-` (negate), `!` (logical not), `~` (bitwise not).
//! - Binary, lowest to highest precedence, all left-associative:
//!   `||`, `&&`, `|`, `^`, `&`, `== !=`, `< <= > >=`, `<< >>`, `+ -`,
//!   `* / %`.
//!
//! # Semantics
//!
//! Comparisons and logical operators yield `0` or `1`. `&&` and `||`
//! short-circuit: the right side is not evaluated (so it cannot raise
//! [`CondError::UnknownVar`] or [`CondError::DivByZero`]) when the left side
//! decides the result. All arithmetic is checked: anything that would wrap
//! gives [`CondError::Overflow`], including `i64::MIN / -1`, `i64::MIN % -1`
//! and a `<<` that loses significant bits. Shift counts must be in `0..64`.
//! `>>` is an arithmetic shift.
//!
//! # Limits
//!
//! Sources longer than [`MAX_SOURCE_LEN`] bytes give [`CondError::TooLong`].
//! A tree deeper than [`MAX_DEPTH`] levels, or more than [`MAX_DEPTH`]
//! nested parentheses, gives [`CondError::TooDeep`]. Parsing and evaluating
//! never panic on any input.
//!
//! # Canonical form
//!
//! [`Expr::to_canonical`] prints every operator node in its own parentheses,
//! for example `((1 + (2 * 3)) == x)`. For every expression produced by
//! [`parse`], `parse(&e.to_canonical()) == Ok(e)`.
//!
//! The literal `9223372036854775808` (2^63) is accepted only directly after
//! a prefix `-`, where the pair becomes `Expr::Int(i64::MIN)`; every other
//! literal above `i64::MAX` is [`CondError::Overflow`].

use std::collections::BTreeMap;
use std::fmt;

/// Longest accepted source, in bytes.
pub const MAX_SOURCE_LEN: usize = 4096;

/// Deepest accepted expression tree (a leaf has depth 1) and the most
/// nested parentheses accepted.
pub const MAX_DEPTH: usize = 256;

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UnOp {
    /// `-x`, checked negation.
    Neg,
    /// `!x`, `1` when `x == 0`, else `0`.
    Not,
    /// `~x`, bitwise complement.
    BitNot,
}

impl UnOp {
    /// Source spelling of the operator.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Neg => "-",
            Self::Not => "!",
            Self::BitNot => "~",
        }
    }
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`, truncating toward zero.
    Div,
    /// `%`, with the sign of the dividend.
    Rem,
    /// `<<`
    Shl,
    /// `>>`, arithmetic.
    Shr,
    /// `&`
    BitAnd,
    /// `|`
    BitOr,
    /// `^`
    BitXor,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `&&`, short-circuit.
    And,
    /// `||`, short-circuit.
    Or,
}

impl BinOp {
    /// Source spelling of the operator.
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
            Self::Shl => "<<",
            Self::Shr => ">>",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "^",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::And => "&&",
            Self::Or => "||",
        }
    }

    /// C precedence level; higher binds tighter.
    fn precedence(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And => 2,
            Self::BitOr => 3,
            Self::BitXor => 4,
            Self::BitAnd => 5,
            Self::Eq | Self::Ne => 6,
            Self::Lt | Self::Le | Self::Gt | Self::Ge => 7,
            Self::Shl | Self::Shr => 8,
            Self::Add | Self::Sub => 9,
            Self::Mul | Self::Div | Self::Rem => 10,
        }
    }
}

/// A parsed condition expression.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Expr {
    /// Integer literal.
    Int(i64),
    /// Variable reference, looked up at evaluation time.
    Var(String),
    /// Unary operation.
    Unary(UnOp, Box<Expr>),
    /// Binary operation `(lhs op rhs)`.
    Binary(BinOp, Box<Expr>, Box<Expr>),
}

/// Errors from parsing or evaluating a condition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CondError {
    /// Unrecognised character or malformed literal at byte offset `pos`.
    Lex {
        /// Byte offset of the offending character.
        pos: usize,
    },
    /// Grammar error at byte offset `pos`.
    Parse {
        /// Byte offset where the problem was found.
        pos: usize,
        /// What was expected or wrong.
        msg: String,
    },
    /// A variable is not present in the variable map.
    UnknownVar(String),
    /// Division or remainder by zero.
    DivByZero,
    /// Shift count outside `0..64`.
    ShiftOutOfRange,
    /// Arithmetic result (or literal) does not fit in `i64`.
    Overflow,
    /// Expression nesting exceeds [`MAX_DEPTH`].
    TooDeep,
    /// Source exceeds [`MAX_SOURCE_LEN`] bytes.
    TooLong,
}

impl fmt::Display for CondError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lex { pos } => write!(f, "invalid token at byte {pos}"),
            Self::Parse { pos, msg } => write!(f, "parse error at byte {pos}: {msg}"),
            Self::UnknownVar(name) => write!(f, "unknown variable `{name}`"),
            Self::DivByZero => f.write_str("division by zero"),
            Self::ShiftOutOfRange => f.write_str("shift count outside 0..64"),
            Self::Overflow => f.write_str("integer overflow"),
            Self::TooDeep => write!(f, "expression nested deeper than {MAX_DEPTH}"),
            Self::TooLong => write!(f, "expression longer than {MAX_SOURCE_LEN} bytes"),
        }
    }
}

impl std::error::Error for CondError {}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    /// Unsigned literal value; range-checked by the parser.
    Int(u64),
    Ident(String),
    Bin(BinOp),
    /// `-`, which is either `BinOp::Sub` or `UnOp::Neg` by position.
    Minus,
    Not,
    Tilde,
    LParen,
    RParen,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    pos: usize,
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.'
}

fn lex(src: &str) -> Result<Vec<Token>, CondError> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        if b.is_ascii_digit() {
            let (value, end) = lex_number(bytes, i)?;
            out.push(Token {
                tok: Tok::Int(value),
                pos: start,
            });
            i = end;
            continue;
        }
        if is_ident_start(b) {
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            out.push(Token {
                tok: Tok::Ident(src[start..i].to_string()),
                pos: start,
            });
            continue;
        }
        let next = bytes.get(i + 1).copied();
        let (tok, len) = match (b, next) {
            (b'<', Some(b'<')) => (Tok::Bin(BinOp::Shl), 2),
            (b'>', Some(b'>')) => (Tok::Bin(BinOp::Shr), 2),
            (b'<', Some(b'=')) => (Tok::Bin(BinOp::Le), 2),
            (b'>', Some(b'=')) => (Tok::Bin(BinOp::Ge), 2),
            (b'=', Some(b'=')) => (Tok::Bin(BinOp::Eq), 2),
            (b'!', Some(b'=')) => (Tok::Bin(BinOp::Ne), 2),
            (b'&', Some(b'&')) => (Tok::Bin(BinOp::And), 2),
            (b'|', Some(b'|')) => (Tok::Bin(BinOp::Or), 2),
            (b'<', _) => (Tok::Bin(BinOp::Lt), 1),
            (b'>', _) => (Tok::Bin(BinOp::Gt), 1),
            (b'&', _) => (Tok::Bin(BinOp::BitAnd), 1),
            (b'|', _) => (Tok::Bin(BinOp::BitOr), 1),
            (b'^', _) => (Tok::Bin(BinOp::BitXor), 1),
            (b'+', _) => (Tok::Bin(BinOp::Add), 1),
            (b'*', _) => (Tok::Bin(BinOp::Mul), 1),
            (b'/', _) => (Tok::Bin(BinOp::Div), 1),
            (b'%', _) => (Tok::Bin(BinOp::Rem), 1),
            (b'-', _) => (Tok::Minus, 1),
            (b'!', _) => (Tok::Not, 1),
            (b'~', _) => (Tok::Tilde, 1),
            (b'(', _) => (Tok::LParen, 1),
            (b')', _) => (Tok::RParen, 1),
            _ => return Err(CondError::Lex { pos: start }),
        };
        out.push(Token { tok, pos: start });
        i += len;
    }
    out.push(Token {
        tok: Tok::Eof,
        pos: bytes.len(),
    });
    Ok(out)
}

/// Lexes a literal starting at `start` (an ASCII digit). Returns the value
/// and the offset just past it.
fn lex_number(bytes: &[u8], start: usize) -> Result<(u64, usize), CondError> {
    let prefix = bytes.get(start + 1).copied();
    let (radix, mut i) = match (bytes[start], prefix) {
        (b'0', Some(b'x' | b'X')) => (16u32, start + 2),
        (b'0', Some(b'b' | b'B')) => (2u32, start + 2),
        _ => (10u32, start),
    };
    let mut value: u64 = 0;
    let mut digits = 0usize;
    let mut overflow = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'_' && digits > 0 {
            i += 1;
            continue;
        }
        let Some(d) = (b as char).to_digit(radix) else {
            break;
        };
        digits += 1;
        match value
            .checked_mul(u64::from(radix))
            .and_then(|v| v.checked_add(u64::from(d)))
        {
            Some(v) => value = v,
            None => overflow = true,
        }
        i += 1;
    }
    if digits == 0 {
        // `0x` / `0b` with no digits: point at the first non-digit.
        return Err(CondError::Lex { pos: i });
    }
    // A literal must not run straight into a letter, digit of another radix,
    // underscore or dot (`12ab`, `0b102`, `0x1g`, `1.5`).
    if i < bytes.len() && is_ident_continue(bytes[i]) {
        return Err(CondError::Lex { pos: i });
    }
    if overflow {
        return Err(CondError::Overflow);
    }
    Ok((value, i))
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

/// 2^63, the magnitude of `i64::MIN`.
const I64_MIN_MAGNITUDE: u64 = 1 << 63;

struct Parser {
    toks: Vec<Token>,
    idx: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        // The token list always ends with `Eof`, and `idx` never moves past it.
        &self.toks[self.idx.min(self.toks.len() - 1)]
    }

    fn bump(&mut self) -> Token {
        let t = self.peek().clone();
        if self.idx + 1 < self.toks.len() {
            self.idx += 1;
        }
        t
    }

    /// Parses an expression whose binary operators all have precedence
    /// `>= min_prec`. `nest` counts tree ancestors of the result and `parens`
    /// enclosing parentheses. Returns the expression and its tree depth.
    fn parse_expr(
        &mut self,
        min_prec: u8,
        nest: usize,
        parens: usize,
    ) -> Result<(Expr, usize), CondError> {
        let (mut lhs, mut depth) = self.parse_prefix(nest, parens)?;
        loop {
            let op = match self.peek().tok {
                Tok::Bin(op) => op,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            let prec = op.precedence();
            if prec < min_prec {
                break;
            }
            self.bump();
            if nest + 1 >= MAX_DEPTH {
                return Err(CondError::TooDeep);
            }
            // Left associativity: the right operand only takes tighter operators.
            let (rhs, rdepth) = self.parse_expr(prec + 1, nest + 1, parens)?;
            depth = 1 + depth.max(rdepth);
            if depth > MAX_DEPTH {
                return Err(CondError::TooDeep);
            }
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok((lhs, depth))
    }

    fn parse_prefix(&mut self, nest: usize, parens: usize) -> Result<(Expr, usize), CondError> {
        let tok = self.bump();
        let unop = match tok.tok {
            Tok::Int(v) => {
                let v = i64::try_from(v).map_err(|_| CondError::Overflow)?;
                return Ok((Expr::Int(v), 1));
            }
            Tok::Ident(name) => return Ok((Expr::Var(name), 1)),
            Tok::LParen => {
                if parens + 1 > MAX_DEPTH {
                    return Err(CondError::TooDeep);
                }
                let inner = self.parse_expr(0, nest, parens + 1)?;
                let close = self.bump();
                if close.tok != Tok::RParen {
                    return Err(CondError::Parse {
                        pos: close.pos,
                        msg: format!("expected ')' to close '(' at byte {}", tok.pos),
                    });
                }
                return Ok(inner);
            }
            Tok::Minus => {
                // `-9223372036854775808` is the only way to spell i64::MIN.
                if self.peek().tok == Tok::Int(I64_MIN_MAGNITUDE) {
                    self.bump();
                    return Ok((Expr::Int(i64::MIN), 1));
                }
                UnOp::Neg
            }
            Tok::Not => UnOp::Not,
            Tok::Tilde => UnOp::BitNot,
            Tok::RParen => {
                return Err(CondError::Parse {
                    pos: tok.pos,
                    msg: "unexpected ')'".to_string(),
                });
            }
            Tok::Bin(op) => {
                return Err(CondError::Parse {
                    pos: tok.pos,
                    msg: format!("expected expression, found '{}'", op.symbol()),
                });
            }
            Tok::Eof => {
                return Err(CondError::Parse {
                    pos: tok.pos,
                    msg: "expected expression, found end of input".to_string(),
                });
            }
        };
        if nest + 1 >= MAX_DEPTH {
            return Err(CondError::TooDeep);
        }
        let (operand, depth) = self.parse_prefix(nest + 1, parens)?;
        let depth = depth + 1;
        if depth > MAX_DEPTH {
            return Err(CondError::TooDeep);
        }
        Ok((Expr::Unary(unop, Box::new(operand)), depth))
    }
}

/// Parses a condition expression.
///
/// Fails with [`CondError::TooLong`] for sources over [`MAX_SOURCE_LEN`]
/// bytes, [`CondError::Lex`] for bad characters or literals,
/// [`CondError::Parse`] for empty input, unbalanced parentheses, missing
/// operands or trailing tokens, [`CondError::Overflow`] for literals that do
/// not fit in `i64`, and [`CondError::TooDeep`] past [`MAX_DEPTH`].
pub fn parse(src: &str) -> Result<Expr, CondError> {
    if src.len() > MAX_SOURCE_LEN {
        return Err(CondError::TooLong);
    }
    let toks = lex(src)?;
    let mut p = Parser { toks, idx: 0 };
    let (expr, _) = p.parse_expr(0, 0, 0)?;
    let trailing = p.peek();
    match trailing.tok {
        Tok::Eof => Ok(expr),
        Tok::RParen => Err(CondError::Parse {
            pos: trailing.pos,
            msg: "unmatched ')'".to_string(),
        }),
        _ => Err(CondError::Parse {
            pos: trailing.pos,
            msg: "unexpected token after expression".to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

/// Evaluates `expr` with variables from `vars`.
///
/// Comparisons and logical operators yield `0`/`1`; `&&` and `||`
/// short-circuit. Fails with [`CondError::UnknownVar`],
/// [`CondError::DivByZero`], [`CondError::ShiftOutOfRange`],
/// [`CondError::Overflow`], or [`CondError::TooDeep`] for hand-built trees
/// deeper than [`MAX_DEPTH`].
pub fn eval(expr: &Expr, vars: &BTreeMap<String, i64>) -> Result<i64, CondError> {
    eval_at(expr, vars, 1)
}

fn eval_at(expr: &Expr, vars: &BTreeMap<String, i64>, depth: usize) -> Result<i64, CondError> {
    if depth > MAX_DEPTH {
        return Err(CondError::TooDeep);
    }
    match expr {
        Expr::Int(v) => Ok(*v),
        Expr::Var(name) => vars
            .get(name.as_str())
            .copied()
            .ok_or_else(|| CondError::UnknownVar(name.clone())),
        Expr::Unary(op, e) => {
            let v = eval_at(e, vars, depth + 1)?;
            match op {
                UnOp::Neg => v.checked_neg().ok_or(CondError::Overflow),
                UnOp::Not => Ok(i64::from(v == 0)),
                UnOp::BitNot => Ok(!v),
            }
        }
        Expr::Binary(op, l, r) => {
            let a = eval_at(l, vars, depth + 1)?;
            match op {
                BinOp::And => {
                    if a == 0 {
                        return Ok(0);
                    }
                    let b = eval_at(r, vars, depth + 1)?;
                    return Ok(i64::from(b != 0));
                }
                BinOp::Or => {
                    if a != 0 {
                        return Ok(1);
                    }
                    let b = eval_at(r, vars, depth + 1)?;
                    return Ok(i64::from(b != 0));
                }
                _ => {}
            }
            let b = eval_at(r, vars, depth + 1)?;
            apply_binary(*op, a, b)
        }
    }
}

fn apply_binary(op: BinOp, a: i64, b: i64) -> Result<i64, CondError> {
    let checked = |r: Option<i64>| r.ok_or(CondError::Overflow);
    match op {
        BinOp::Add => checked(a.checked_add(b)),
        BinOp::Sub => checked(a.checked_sub(b)),
        BinOp::Mul => checked(a.checked_mul(b)),
        BinOp::Div => {
            if b == 0 {
                return Err(CondError::DivByZero);
            }
            checked(a.checked_div(b))
        }
        BinOp::Rem => {
            if b == 0 {
                return Err(CondError::DivByZero);
            }
            checked(a.checked_rem(b))
        }
        BinOp::Shl => {
            let n = shift_count(b)?;
            let r = a << n;
            // Bits shifted out (or a sign change) mean the value did not fit.
            if r >> n != a {
                return Err(CondError::Overflow);
            }
            Ok(r)
        }
        BinOp::Shr => Ok(a >> shift_count(b)?),
        BinOp::BitAnd => Ok(a & b),
        BinOp::BitOr => Ok(a | b),
        BinOp::BitXor => Ok(a ^ b),
        BinOp::Eq => Ok(i64::from(a == b)),
        BinOp::Ne => Ok(i64::from(a != b)),
        BinOp::Lt => Ok(i64::from(a < b)),
        BinOp::Le => Ok(i64::from(a <= b)),
        BinOp::Gt => Ok(i64::from(a > b)),
        BinOp::Ge => Ok(i64::from(a >= b)),
        // Handled with short-circuiting in `eval_at`.
        BinOp::And => Ok(i64::from(a != 0 && b != 0)),
        BinOp::Or => Ok(i64::from(a != 0 || b != 0)),
    }
}

fn shift_count(b: i64) -> Result<u32, CondError> {
    if (0..64).contains(&b) {
        // In range 0..64, so the conversion cannot fail.
        u32::try_from(b).map_err(|_| CondError::ShiftOutOfRange)
    } else {
        Err(CondError::ShiftOutOfRange)
    }
}

/// Parses and evaluates `src`; returns `true` when the result is non-zero.
pub fn should_break(src: &str, vars: &BTreeMap<String, i64>) -> Result<bool, CondError> {
    let expr = parse(src)?;
    Ok(eval(&expr, vars)? != 0)
}

// ---------------------------------------------------------------------------
// Canonical printing
// ---------------------------------------------------------------------------

enum Piece<'a> {
    Node(&'a Expr),
    Text(&'static str),
}

impl Expr {
    /// Prints the expression with every operator node parenthesised, e.g.
    /// `((a & b) == c)`. Re-parsing the output of any parsed expression
    /// yields the same tree.
    ///
    /// Negative literals print as `(-N)`; only `i64::MIN` (which [`parse`]
    /// produces from `-9223372036854775808`) re-parses to an `Int`, other
    /// negative values re-parse as `Unary(Neg, Int(N))` with the same value.
    pub fn to_canonical(&self) -> String {
        let mut out = String::new();
        // Explicit stack so hand-built deep trees cannot overflow the call stack.
        let mut stack = vec![Piece::Node(self)];
        while let Some(piece) = stack.pop() {
            match piece {
                Piece::Text(s) => out.push_str(s),
                Piece::Node(Expr::Int(v)) => {
                    if *v < 0 {
                        out.push('(');
                        out.push_str(&v.to_string());
                        out.push(')');
                    } else {
                        out.push_str(&v.to_string());
                    }
                }
                Piece::Node(Expr::Var(name)) => out.push_str(name),
                Piece::Node(Expr::Unary(op, e)) => {
                    out.push('(');
                    out.push_str(op.symbol());
                    stack.push(Piece::Text(")"));
                    stack.push(Piece::Node(e));
                }
                Piece::Node(Expr::Binary(op, l, r)) => {
                    out.push('(');
                    stack.push(Piece::Text(")"));
                    stack.push(Piece::Node(r));
                    stack.push(Piece::Text(" "));
                    stack.push(Piece::Text(op.symbol()));
                    stack.push(Piece::Text(" "));
                    stack.push(Piece::Node(l));
                }
            }
        }
        out
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical())
    }
}
