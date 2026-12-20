//! Abstract syntax tree of the `.fmodel` language.

use crate::error::Pos;

/// Unit suffix written directly after a number literal (`10mm`, `2in`, `45deg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitSuffix {
    Mm,
    Cm,
    M,
    In,
    Deg,
    Rad,
}

impl UnitSuffix {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mm" => Some(Self::Mm),
            "cm" => Some(Self::Cm),
            "m" => Some(Self::M),
            "in" => Some(Self::In),
            "deg" => Some(Self::Deg),
            "rad" => Some(Self::Rad),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    /// `a & b` (selector intersection).
    And,
    /// `a | b` where `b` is not an operation call (selector union).
    Or,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Num {
        value: f64,
        unit: Option<UnitSuffix>,
    },
    Str(String),
    Bool(bool),
    Ident(String),
    Call(Call),
    /// `lhs | call` — the left value becomes the call's first positional argument.
    Pipe {
        lhs: Box<Expr>,
        call: Call,
    },
    Tuple(Vec<Expr>),
    List(Vec<Expr>),
    Neg(Box<Expr>),
    /// `!a` (selector complement).
    Not(Box<Expr>),
    /// `a.name` or `a.name(args)` (selector refinement, e.g. `base.top`, `top.outer_rim`).
    Member {
        lhs: Box<Expr>,
        call: Call,
    },
    Bin {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: String,
    pub pos: Pos,
    pub args: Vec<Arg>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    /// Keyword name and position for `key=value` arguments.
    pub key: Option<(String, Pos)>,
    pub value: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// `units mm|cm|m|in`
    Units(String, Pos),
    /// `kernel brep|mesh`
    Kernel(String, Pos),
    /// `name = expr`
    Assign { name: String, expr: Expr },
    /// A bare call statement such as `name(part, "label")`.
    Call(Call),
}
