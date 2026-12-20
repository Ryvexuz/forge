//! Recursive-descent parser.
//!
//! ```text
//! program := { stmt (NEWLINE | ';') }
//! stmt    := 'units' IDENT | 'kernel' IDENT | IDENT '=' expr | call
//! expr    := conj { '|' conj }        # a line starting with `|` continues the statement;
//!                                     # `| call` / `| IDENT` pipes, any other right side is a
//!                                     # selector union (`top | bottom.outer_rim`)
//! conj    := sum { '&' sum }
//! sum     := product { ('+' | '-') product }
//! product := unary { ('*' | '/') unary }
//! unary   := '-' unary | '!' unary | postfix
//! postfix := primary { '.' (IDENT | call) }
//! primary := NUMBER[unit] | STRING | 'true' | 'false' | IDENT | call
//!          | '(' expr ')' | '(' expr ',' expr {',' expr} ')' | '[' [expr {',' expr}] ']'
//! call    := IDENT '(' [arg {',' arg}] ')'
//! arg     := IDENT '=' expr | expr
//! ```

use super::ast::{Arg, BinOp, Call, Expr, ExprKind, Stmt, StmtKind};
use super::lexer::{Tok, Token, tokenize};
use crate::error::{ErrorCode, ModelError, Pos};

/// Maximum depth of the expression tree. Parentheses, calls, list items, negation and every
/// link of a `|`, `+ -` or `* /` chain each count one level, so no parsed tree is deeper than
/// this and recursive evaluation and drop stay bounded.
pub const MAX_DEPTH: usize = 128;
/// Maximum statements in one request.
pub const MAX_STATEMENTS: usize = 1024;

pub fn parse(src: &str) -> Result<Vec<Stmt>, ModelError> {
    let tokens = tokenize(src)?;
    let mut p = Parser {
        toks: tokens,
        i: 0,
        depth: 0,
    };
    p.program()
}

struct Parser {
    toks: Vec<Token>,
    i: usize,
    depth: usize,
}

fn perr(pos: Pos, msg: impl Into<String>, hint: &str) -> ModelError {
    ModelError::new(ErrorCode::ParseError, msg)
        .at(pos)
        .with_hint(hint)
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.i.min(self.toks.len() - 1)]
    }

    fn peek_at(&self, k: usize) -> &Tok {
        &self.toks[(self.i + k).min(self.toks.len() - 1)].tok
    }

    fn bump(&mut self) -> Token {
        let t = self.peek().clone();
        if self.i < self.toks.len() - 1 {
            self.i += 1;
        }
        t
    }

    fn expect(&mut self, want: &Tok, hint: &str) -> Result<Token, ModelError> {
        let t = self.peek().clone();
        if &t.tok == want {
            Ok(self.bump())
        } else {
            Err(perr(
                t.pos,
                format!(
                    "expected {} but found {}",
                    want.describe(),
                    t.tok.describe()
                ),
                hint,
            ))
        }
    }

    fn program(&mut self) -> Result<Vec<Stmt>, ModelError> {
        let mut out = Vec::new();
        loop {
            while matches!(self.peek().tok, Tok::Newline | Tok::Semi) {
                self.bump();
            }
            if self.peek().tok == Tok::Eof {
                break;
            }
            if out.len() >= MAX_STATEMENTS {
                return Err(perr(
                    self.peek().pos,
                    format!("more than {MAX_STATEMENTS} statements"),
                    "split the model into several eval calls",
                ));
            }
            out.push(self.stmt()?);
            let t = self.peek().clone();
            match t.tok {
                Tok::Newline | Tok::Semi | Tok::Eof => {}
                other => {
                    return Err(perr(
                        t.pos,
                        format!("unexpected {} after statement", other.describe()),
                        "put one statement per line (or separate with `;`)",
                    ));
                }
            }
        }
        Ok(out)
    }

    fn stmt(&mut self) -> Result<Stmt, ModelError> {
        let t = self.peek().clone();
        let Tok::Ident(name) = &t.tok else {
            return Err(perr(
                t.pos,
                format!("expected a statement but found {}", t.tok.describe()),
                "statements look like `name = box(10, 10, 10)`",
            ));
        };
        match (name.as_str(), self.peek_at(1)) {
            ("units" | "kernel", Tok::Ident(_)) => {
                self.bump();
                let arg = self.bump();
                let Tok::Ident(value) = arg.tok else {
                    unreachable!("peeked an identifier");
                };
                let kind = if name == "units" {
                    StmtKind::Units(value, arg.pos)
                } else {
                    StmtKind::Kernel(value, arg.pos)
                };
                Ok(Stmt { kind, pos: t.pos })
            }
            ("units" | "kernel", _) => Err(perr(
                t.pos,
                format!("`{name}` needs a value"),
                if name == "units" {
                    "write `units mm` (mm, cm, m or in)"
                } else {
                    "write `kernel brep` or `kernel mesh`"
                },
            )),
            (_, Tok::Eq) => {
                let name = name.clone();
                self.bump();
                self.bump();
                let expr = self.expr()?;
                Ok(Stmt {
                    kind: StmtKind::Assign { name, expr },
                    pos: t.pos,
                })
            }
            (_, Tok::LParen) => {
                let call = self.call()?;
                Ok(Stmt {
                    kind: StmtKind::Call(call),
                    pos: t.pos,
                })
            }
            _ => Err(perr(
                self.toks[self.i + 1].pos,
                format!("expected `=` after `{name}`"),
                "statements look like `name = box(10, 10, 10)`",
            )),
        }
    }

    fn enter(&mut self, pos: Pos) -> Result<(), ModelError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(perr(
                pos,
                "expression nested too deeply",
                "simplify the expression",
            ));
        }
        Ok(())
    }

    fn expr(&mut self) -> Result<Expr, ModelError> {
        let pos = self.peek().pos;
        self.enter(pos)?;
        let mut lhs = self.conj()?;
        let mut links = 0;
        loop {
            // A newline followed by `|` continues the pipe chain.
            let mut k = 0;
            while *self.peek_at(k) == Tok::Newline {
                k += 1;
            }
            if *self.peek_at(k) != Tok::Pipe {
                break;
            }
            for _ in 0..k {
                self.bump();
            }
            let pipe_pos = self.bump().pos;
            self.enter(pipe_pos)?;
            links += 1;
            // Allow a line break right after `|`.
            while self.peek().tok == Tok::Newline {
                self.bump();
            }
            let t = self.peek().clone();
            let rhs = self.conj()?;
            lhs = match rhs.kind {
                ExprKind::Call(call) => Expr {
                    pos: lhs.pos,
                    kind: ExprKind::Pipe {
                        lhs: Box::new(lhs),
                        call,
                    },
                },
                ExprKind::Ident(name) if name != "true" && name != "false" => Expr {
                    pos: lhs.pos,
                    kind: ExprKind::Pipe {
                        lhs: Box::new(lhs),
                        call: Call {
                            name,
                            pos: rhs.pos,
                            args: Vec::new(),
                        },
                    },
                },
                kind @ (ExprKind::Member { .. }
                | ExprKind::Not(_)
                | ExprKind::Bin {
                    op: BinOp::And | BinOp::Or,
                    ..
                }) => Expr {
                    pos: pipe_pos,
                    kind: ExprKind::Bin {
                        op: BinOp::Or,
                        lhs: Box::new(lhs),
                        rhs: Box::new(Expr { kind, pos: rhs.pos }),
                    },
                },
                _ => {
                    return Err(perr(
                        t.pos,
                        format!(
                            "expected an operation after `|` but found {}",
                            t.tok.describe()
                        ),
                        "pipe into an operation, e.g. `| holes(d=5, at=[(10,10)])`",
                    ));
                }
            };
        }
        self.depth -= 1 + links;
        Ok(lhs)
    }

    fn conj(&mut self) -> Result<Expr, ModelError> {
        let mut lhs = self.sum()?;
        let mut links = 0;
        while self.peek().tok == Tok::Amp {
            let pos = self.bump().pos;
            self.enter(pos)?;
            links += 1;
            let rhs = self.sum()?;
            lhs = Expr {
                pos,
                kind: ExprKind::Bin {
                    op: BinOp::And,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        self.depth -= links;
        Ok(lhs)
    }

    fn sum(&mut self) -> Result<Expr, ModelError> {
        let mut lhs = self.product()?;
        let mut links = 0;
        loop {
            let op = match self.peek().tok {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            let pos = self.bump().pos;
            self.enter(pos)?;
            links += 1;
            let rhs = self.product()?;
            lhs = Expr {
                pos,
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        self.depth -= links;
        Ok(lhs)
    }

    fn product(&mut self) -> Result<Expr, ModelError> {
        let mut lhs = self.unary()?;
        let mut links = 0;
        loop {
            let op = match self.peek().tok {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                _ => break,
            };
            let pos = self.bump().pos;
            self.enter(pos)?;
            links += 1;
            let rhs = self.unary()?;
            lhs = Expr {
                pos,
                kind: ExprKind::Bin {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
            };
        }
        self.depth -= links;
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Expr, ModelError> {
        if self.peek().tok == Tok::Minus {
            let pos = self.bump().pos;
            self.enter(pos)?;
            let inner = self.unary()?;
            self.depth -= 1;
            return Ok(Expr {
                pos,
                kind: ExprKind::Neg(Box::new(inner)),
            });
        }
        if self.peek().tok == Tok::Bang {
            let pos = self.bump().pos;
            self.enter(pos)?;
            let inner = self.unary()?;
            self.depth -= 1;
            return Ok(Expr {
                pos,
                kind: ExprKind::Not(Box::new(inner)),
            });
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Expr, ModelError> {
        let mut lhs = self.primary()?;
        let mut links = 0;
        while self.peek().tok == Tok::Dot {
            let pos = self.bump().pos;
            self.enter(pos)?;
            links += 1;
            let t = self.peek().clone();
            let call = match (&t.tok, self.peek_at(1)) {
                (Tok::Ident(_), Tok::LParen) => self.call()?,
                (Tok::Ident(name), _) => {
                    self.bump();
                    Call {
                        name: name.clone(),
                        pos: t.pos,
                        args: Vec::new(),
                    }
                }
                _ => {
                    return Err(perr(
                        t.pos,
                        format!("expected a name after `.` but found {}", t.tok.describe()),
                        "refine selectors like `top.outer_rim` or `base.top`",
                    ));
                }
            };
            lhs = Expr {
                pos: lhs.pos,
                kind: ExprKind::Member {
                    lhs: Box::new(lhs),
                    call,
                },
            };
        }
        self.depth -= links;
        Ok(lhs)
    }

    fn primary(&mut self) -> Result<Expr, ModelError> {
        let t = self.peek().clone();
        match &t.tok {
            Tok::Num(v, u) => {
                self.bump();
                Ok(Expr {
                    pos: t.pos,
                    kind: ExprKind::Num {
                        value: *v,
                        unit: *u,
                    },
                })
            }
            Tok::Str(s) => {
                self.bump();
                Ok(Expr {
                    pos: t.pos,
                    kind: ExprKind::Str(s.clone()),
                })
            }
            Tok::Ident(name) => {
                if *self.peek_at(1) == Tok::LParen {
                    let call = self.call()?;
                    return Ok(Expr {
                        pos: t.pos,
                        kind: ExprKind::Call(call),
                    });
                }
                self.bump();
                let kind = match name.as_str() {
                    "true" => ExprKind::Bool(true),
                    "false" => ExprKind::Bool(false),
                    _ => ExprKind::Ident(name.clone()),
                };
                Ok(Expr { pos: t.pos, kind })
            }
            Tok::LParen => {
                self.bump();
                let first = self.expr()?;
                if self.peek().tok == Tok::RParen {
                    self.bump();
                    return Ok(first);
                }
                let mut items = vec![first];
                while self.peek().tok == Tok::Comma {
                    self.bump();
                    items.push(self.expr()?);
                }
                self.expect(&Tok::RParen, "close the tuple with `)`")?;
                Ok(Expr {
                    pos: t.pos,
                    kind: ExprKind::Tuple(items),
                })
            }
            Tok::LBracket => {
                self.bump();
                let mut items = Vec::new();
                if self.peek().tok != Tok::RBracket {
                    items.push(self.expr()?);
                    while self.peek().tok == Tok::Comma {
                        self.bump();
                        if self.peek().tok == Tok::RBracket {
                            break;
                        }
                        items.push(self.expr()?);
                    }
                }
                self.expect(&Tok::RBracket, "close the list with `]`")?;
                Ok(Expr {
                    pos: t.pos,
                    kind: ExprKind::List(items),
                })
            }
            other => Err(perr(
                t.pos,
                format!("expected a value but found {}", other.describe()),
                "values are numbers, names, calls, (tuples) or [lists]",
            )),
        }
    }

    fn call(&mut self) -> Result<Call, ModelError> {
        let t = self.bump();
        let Tok::Ident(name) = t.tok else {
            return Err(perr(
                t.pos,
                "expected an operation name",
                "e.g. box(10, 10, 10)",
            ));
        };
        self.expect(&Tok::LParen, "calls look like `name(args)`")?;
        let mut args = Vec::new();
        if self.peek().tok != Tok::RParen {
            loop {
                let a = self.peek().clone();
                let arg = match (&a.tok, self.peek_at(1)) {
                    (Tok::Ident(key), Tok::Eq) => {
                        let key = key.clone();
                        self.bump();
                        self.bump();
                        Arg {
                            key: Some((key, a.pos)),
                            value: self.expr()?,
                        }
                    }
                    _ => Arg {
                        key: None,
                        value: self.expr()?,
                    },
                };
                args.push(arg);
                if self.peek().tok == Tok::Comma {
                    self.bump();
                    if self.peek().tok == Tok::RParen {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        self.expect(
            &Tok::RParen,
            "separate arguments with `,` and close the call with `)`",
        )?;
        Ok(Call {
            name,
            pos: t.pos,
            args,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pipes_units_and_continuations() {
        let src = "units mm\nbase = box(80, 50, 8mm)\n  | holes(d=6.6, at=[(10,10), (70,40)], through=true)\nname(base, \"plate\")";
        let stmts = parse(src).unwrap();
        assert_eq!(stmts.len(), 3);
        let StmtKind::Assign { expr, .. } = &stmts[1].kind else {
            panic!("expected assignment");
        };
        assert!(matches!(expr.kind, ExprKind::Pipe { .. }));
    }

    #[test]
    fn reports_line_and_column() {
        let e = parse("a = box(1, 2, 3)\nb = box(1, 2 3)").unwrap_err();
        assert_eq!(e.code, ErrorCode::ParseError);
        assert_eq!(e.pos, Some(Pos { line: 2, col: 14 }));
        let e = parse("a = 3furlongs").unwrap_err();
        assert_eq!(e.pos, Some(Pos { line: 1, col: 6 }));
        let e = parse("Box = 1").unwrap_err();
        assert!(e.message.contains("uppercase"));
    }

    #[test]
    fn parses_selector_expressions() {
        let stmts = parse(
            "p = p | fillet(r=1, edges=top.outer_rim | feature(\"boss\").base_junction & !sharp)",
        )
        .unwrap();
        let StmtKind::Assign { expr, .. } = &stmts[0].kind else {
            panic!("expected assignment");
        };
        let ExprKind::Pipe { call, .. } = &expr.kind else {
            panic!("expected a pipe");
        };
        let edges = &call.args[1].value;
        // `|` binds loosest: (top.outer_rim) | ((feature.base_junction) & !sharp)
        let ExprKind::Bin {
            op: BinOp::Or,
            lhs,
            rhs,
        } = &edges.kind
        else {
            panic!("expected a selector union: {edges:?}");
        };
        assert!(matches!(lhs.kind, ExprKind::Member { .. }));
        assert!(matches!(rhs.kind, ExprKind::Bin { op: BinOp::And, .. }));
        // A plain pipe into an identifier stays a pipe.
        let stmts = parse("m = p | to_mesh\ns = 0.5 + .25").unwrap();
        let StmtKind::Assign { expr, .. } = &stmts[0].kind else {
            panic!("expected assignment");
        };
        assert!(matches!(expr.kind, ExprKind::Pipe { .. }));
        assert!(parse("a = b | 5").is_err());
        assert!(parse("a = b.").is_err());
    }
}
