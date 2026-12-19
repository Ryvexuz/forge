use std::collections::{BTreeMap, BTreeSet};

use crate::history::{Command, get_dimension_value};
use crate::model::{FeatureId, PartDocument, validate_identifier};
use crate::settings::ParametricError;
use crate::transaction::PartSession;

/// Maximum accepted byte length for an expression string or parameter table text.
pub const MAX_INPUT_BYTES: usize = 4096;

/// Maximum accepted expression nesting depth (parentheses, calls, unary `-`, right-assoc `^`).
pub const MAX_EXPR_DEPTH: usize = 64;

/// Maximum number of parameters allowed in a [`ParameterTable`].
pub const MAX_PARAMETERS: usize = 512;

/// Tolerance matching `history::set_dimension_value` for treating a bound dimension as unchanged.
const UNCHANGED_TOL_MM: f64 = 1e-12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    Min,
    Max,
    Abs,
    Sqrt,
    Sin,
    Cos,
    Tan,
    Pi,
}

impl Func {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            "abs" => Some(Self::Abs),
            "sqrt" => Some(Self::Sqrt),
            "sin" => Some(Self::Sin),
            "cos" => Some(Self::Cos),
            "tan" => Some(Self::Tan),
            "pi" => Some(Self::Pi),
            _ => None,
        }
    }

    fn arity(self) -> usize {
        match self {
            Self::Pi => 0,
            Self::Abs | Self::Sqrt | Self::Sin | Self::Cos | Self::Tan => 1,
            Self::Min | Self::Max => 2,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Min => "min",
            Self::Max => "max",
            Self::Abs => "abs",
            Self::Sqrt => "sqrt",
            Self::Sin => "sin",
            Self::Cos => "cos",
            Self::Tan => "tan",
            Self::Pi => "pi",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Number(f64),
    Ident(String),
    Neg(Box<Expr>),
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        func: Func,
        args: Vec<Expr>,
    },
}

impl Expr {
    pub fn parse(input: &str) -> Result<Self, ParametricError> {
        parse_expr(input)
    }

    /// Collects all identifier names referenced by this expression.
    pub fn referenced_idents(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.collect_idents(&mut out);
        out
    }

    fn collect_idents(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Number(_) => {}
            Self::Ident(name) => {
                out.insert(name.clone());
            }
            Self::Neg(inner) => inner.collect_idents(out),
            Self::Binary { left, right, .. } => {
                left.collect_idents(out);
                right.collect_idents(out);
            }
            Self::Call { args, .. } => {
                for arg in args {
                    arg.collect_idents(out);
                }
            }
        }
    }

    /// Evaluates this expression against a map of already-evaluated parameter values.
    ///
    /// Bare `pi` resolves to a parameter named `"pi"` if present in `env`, otherwise
    /// `std::f64::consts::PI`. `pi()` always returns `std::f64::consts::PI`.
    pub fn evaluate(&self, env: &BTreeMap<String, f64>) -> Result<f64, ParametricError> {
        eval_expr(self, env)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamDef {
    pub expr: Expr,
    pub source: String,
}

impl ParamDef {
    pub fn parse(source: &str) -> Result<Self, ParametricError> {
        if source.len() > MAX_INPUT_BYTES {
            return Err(ParametricError::resource_limit(format!(
                "parameter expression length {} exceeds MAX_INPUT_BYTES={MAX_INPUT_BYTES}",
                source.len()
            )));
        }
        let trimmed = source.trim();
        let expr = parse_expr(trimmed)?;
        Ok(Self {
            expr,
            source: trimmed.to_string(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParameterTable {
    pub params: BTreeMap<String, ParamDef>,
}

impl ParameterTable {
    pub fn new() -> Self {
        Self {
            params: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.params.len()
    }

    pub fn is_empty(&self) -> bool {
        self.params.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&ParamDef> {
        self.params.get(name)
    }

    /// Inserts or updates a parameter definition, validating its name, count limit, and expression.
    pub fn set(&mut self, name: impl Into<String>, source: &str) -> Result<(), ParametricError> {
        let name = name.into();
        validate_identifier(&name, "parameter.name")?;
        if !self.params.contains_key(&name) && self.params.len() >= MAX_PARAMETERS {
            return Err(ParametricError::resource_limit(format!(
                "parameter count exceeds MAX_PARAMETERS={MAX_PARAMETERS}"
            )));
        }
        let def = ParamDef::parse(source)?;
        self.params.insert(name, def);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> Option<ParamDef> {
        self.params.remove(name)
    }

    /// Parses a parameter table from `name = expr` lines with `#` comments.
    pub fn parse(input: &str) -> Result<Self, ParametricError> {
        if input.len() > MAX_INPUT_BYTES {
            return Err(ParametricError::resource_limit(format!(
                "parameter table length {} exceeds MAX_INPUT_BYTES={MAX_INPUT_BYTES}",
                input.len()
            )));
        }
        if input.contains('\0') {
            return Err(ParametricError::invalid_input(
                "parameter.table",
                "NUL byte is not allowed in parameter table",
            ));
        }

        let mut table = Self::new();
        for (idx, raw_line) in input.lines().enumerate() {
            let line_no = idx + 1;
            let without_comment = match raw_line.split_once('#') {
                Some((before, _)) => before,
                None => raw_line,
            };
            let trimmed = without_comment.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some((lhs, rhs)) = trimmed.split_once('=') else {
                return Err(ParametricError::invalid_input(
                    "parameter.table",
                    format!("line {line_no}: expected `name = expr`"),
                ));
            };
            let name = lhs.trim();
            validate_identifier(name, "parameter.name")?;
            if table.params.contains_key(name) {
                return Err(ParametricError::duplicate_id("parameter", name));
            }
            if table.params.len() >= MAX_PARAMETERS {
                return Err(ParametricError::resource_limit(format!(
                    "parameter count exceeds MAX_PARAMETERS={MAX_PARAMETERS}"
                )));
            }
            let def = ParamDef::parse(rhs).map_err(|err| match err {
                ParametricError::InvalidInput { context, detail } => {
                    ParametricError::invalid_input(context, format!("line {line_no}: {detail}"))
                }
                other => other,
            })?;
            table.params.insert(name.to_string(), def);
        }

        Ok(table)
    }

    /// Serializes the parameter table in deterministic sorted `name = expr\n` form.
    ///
    /// Round-tripping through [`ParameterTable::parse`] and [`ParameterTable::to_text`] is
    /// byte-stable.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (name, def) in &self.params {
            out.push_str(name);
            out.push_str(" = ");
            out.push_str(def.source.trim());
            out.push('\n');
        }
        out
    }

    /// Evaluates every parameter in deterministic topological order.
    ///
    /// Rejects tables exceeding [`MAX_PARAMETERS`], invalid parameter names, unknown
    /// identifiers, dependency cycles (naming the cycle path), and non-finite results.
    pub fn evaluate(&self) -> Result<BTreeMap<String, f64>, ParametricError> {
        if self.params.len() > MAX_PARAMETERS {
            return Err(ParametricError::resource_limit(format!(
                "parameter count {} exceeds MAX_PARAMETERS={MAX_PARAMETERS}",
                self.params.len()
            )));
        }

        for name in self.params.keys() {
            validate_identifier(name, "parameter.name")?;
        }

        // Build dependency adjacency map and validate all referenced identifiers first.
        let mut deps: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (name, def) in &self.params {
            let mut param_deps = Vec::new();
            for ident in def.expr.referenced_idents() {
                if let Some((target_key, _)) = self.params.get_key_value(ident.as_str()) {
                    param_deps.push(target_key.as_str());
                } else if ident == "pi" {
                    // Built-in constant when no user parameter named `pi` exists.
                } else {
                    return Err(ParametricError::invalid_input(
                        "parameter.reference",
                        format!("parameter `{name}` references unknown parameter `{ident}`"),
                    ));
                }
            }
            deps.insert(name.as_str(), param_deps);
        }

        let order = topological_order(&deps)?;

        let mut values: BTreeMap<String, f64> = BTreeMap::new();
        for name in order {
            let def = &self.params[name];
            let val = eval_expr(&def.expr, &values).map_err(|err| match err {
                ParametricError::NonFinite { context } => {
                    ParametricError::non_finite(format!("parameter `{name}`: {context}"))
                }
                other => other,
            })?;
            if !val.is_finite() {
                return Err(ParametricError::non_finite(format!(
                    "parameter `{name}` evaluated to non-finite value"
                )));
            }
            values.insert(name.to_string(), val);
        }

        Ok(values)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParameterBinding {
    pub feature_id: FeatureId,
    pub dim_name: String,
    pub param: String,
}

impl ParameterBinding {
    pub fn new(
        feature_id: FeatureId,
        dim_name: impl Into<String>,
        param: impl Into<String>,
    ) -> Self {
        Self {
            feature_id,
            dim_name: dim_name.into(),
            param: param.into(),
        }
    }
}

/// Compiles parameter bindings against `doc` into a single `Command::Group` labeled `"parameters"`.
///
/// - Evaluates `table` once.
/// - Rejects duplicate `(feature_id, dim_name)` bindings, invalid identifiers, unknown parameters,
///   and missing features or dimensions.
/// - Skips bindings whose evaluated value matches the current dimension value within `1e-12` mm.
/// - If no bindings changed, returns `Command::Group { label: "parameters", commands: vec![] }`.
pub fn compile_bindings(
    doc: &PartDocument,
    table: &ParameterTable,
    bindings: &[ParameterBinding],
) -> Result<Command, ParametricError> {
    let values = table.evaluate()?;

    let mut seen: BTreeSet<(FeatureId, &str)> = BTreeSet::new();
    let mut commands: Vec<Command> = Vec::new();

    for binding in bindings {
        validate_identifier(&binding.dim_name, "parameter_binding.dim_name")?;
        validate_identifier(&binding.param, "parameter_binding.param")?;

        if !seen.insert((binding.feature_id, binding.dim_name.as_str())) {
            return Err(ParametricError::duplicate_id(
                "parameter_binding",
                format!("{}:{}", binding.feature_id.0, binding.dim_name),
            ));
        }

        let &new_value_mm = values.get(&binding.param).ok_or_else(|| {
            ParametricError::invalid_input(
                "parameter_binding.param",
                format!("unknown parameter `{}`", binding.param),
            )
        })?;

        let old_value_mm = get_dimension_value(doc, binding.feature_id, &binding.dim_name)?;

        if (new_value_mm - old_value_mm).abs() <= UNCHANGED_TOL_MM {
            continue;
        }

        commands.push(Command::EditDimension {
            feature_id: binding.feature_id,
            dim_name: binding.dim_name.clone(),
            old_value_mm,
            new_value_mm,
        });
    }

    Ok(Command::Group {
        label: "parameters".to_string(),
        commands,
    })
}

/// Evaluates `table`, compiles `bindings`, and atomically applies all changed dimensions to
/// `session` as a single undoable `Command::Group`.
///
/// Returns the number of dimensions updated. If 0 bindings changed, no command is pushed to
/// history and `Ok(0)` is returned.
pub fn apply_parameters(
    session: &mut PartSession,
    table: &ParameterTable,
    bindings: &[ParameterBinding],
) -> Result<usize, ParametricError> {
    let cmd = compile_bindings(session.document(), table, bindings)?;
    let changed = match &cmd {
        Command::Group { commands, .. } => commands.len(),
        _ => 1,
    };
    if changed == 0 {
        return Ok(0);
    }
    session.apply_command(cmd)?;
    Ok(changed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Unvisited,
    Visiting,
    Visited,
}

fn topological_order<'a>(
    deps: &BTreeMap<&'a str, Vec<&'a str>>,
) -> Result<Vec<&'a str>, ParametricError> {
    let mut state: BTreeMap<&'a str, VisitState> =
        deps.keys().map(|&k| (k, VisitState::Unvisited)).collect();
    let mut order = Vec::with_capacity(deps.len());

    // Iterative post-order DFS in sorted key order for determinism and stack safety.
    for &root in deps.keys() {
        if state[root] != VisitState::Unvisited {
            continue;
        }
        let mut frames: Vec<(&'a str, usize)> = vec![(root, 0)];
        let mut path: Vec<&'a str> = vec![root];
        state.insert(root, VisitState::Visiting);

        while let Some((node, next_idx)) = frames.last_mut() {
            let node = *node;
            let neighbors = &deps[node];
            if *next_idx < neighbors.len() {
                let dep = neighbors[*next_idx];
                *next_idx += 1;
                match state[dep] {
                    VisitState::Unvisited => {
                        state.insert(dep, VisitState::Visiting);
                        path.push(dep);
                        frames.push((dep, 0));
                    }
                    VisitState::Visiting => {
                        let start = path.iter().position(|&n| n == dep).unwrap_or(0);
                        let mut cycle: Vec<&str> = path[start..].to_vec();
                        cycle.push(dep);
                        return Err(ParametricError::invalid_input(
                            "parameter.cycle",
                            format!("parameter dependency cycle: {}", cycle.join(" -> ")),
                        ));
                    }
                    VisitState::Visited => {}
                }
            } else {
                frames.pop();
                path.pop();
                state.insert(node, VisitState::Visited);
                order.push(node);
            }
        }
    }

    Ok(order)
}

// ---------------------------------------------------------------------------
// Lexer & Recursive-Descent Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    LParen,
    RParen,
    Comma,
}

fn tokenize(input: &str) -> Result<Vec<Token>, ParametricError> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' => {
                i += 1;
            }
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            b'^' => {
                tokens.push(Token::Caret);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                let mut has_digits = false;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    has_digits = true;
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'.' {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        has_digits = true;
                        i += 1;
                    }
                }
                if !has_digits {
                    return Err(ParametricError::invalid_input(
                        "parameter.expr",
                        format!("unexpected `.` at byte {start}"),
                    ));
                }
                if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    let exp_start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == exp_start {
                        return Err(ParametricError::invalid_input(
                            "parameter.expr",
                            format!("malformed exponent in number starting at byte {start}"),
                        ));
                    }
                }
                let slice = &input[start..i];
                let val: f64 = slice.parse().map_err(|_| {
                    ParametricError::invalid_input(
                        "parameter.expr",
                        format!("invalid number literal `{slice}`"),
                    )
                })?;
                if !val.is_finite() {
                    return Err(ParametricError::non_finite(format!(
                        "number literal `{slice}` overflows f64"
                    )));
                }
                tokens.push(Token::Number(val));
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(Token::Ident(input[start..i].to_string()));
            }
            _ => {
                let ch = input[i..].chars().next().unwrap_or('?');
                return Err(ParametricError::invalid_input(
                    "parameter.expr",
                    format!("unexpected character `{ch}` at byte {i}"),
                ));
            }
        }
    }

    Ok(tokens)
}

/// Parses an arithmetic parameter expression with a recursive-descent parser.
///
/// Precedence (lowest to highest):
/// 1. `+`, `-` (left-associative)
/// 2. `*`, `/` (left-associative)
/// 3. Unary `-` (prefix; `-2^2 == -(2^2) == -4`, while `2^-3 == 2^(-3) == 0.125`)
/// 4. `^` (right-associative; `2^3^2 == 2^(3^2) == 512`)
/// 5. Primary: numbers, identifiers, function calls, parenthesized expressions
pub fn parse_expr(input: &str) -> Result<Expr, ParametricError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(ParametricError::resource_limit(format!(
            "expression length {} exceeds MAX_INPUT_BYTES={MAX_INPUT_BYTES}",
            input.len()
        )));
    }
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err(ParametricError::invalid_input(
            "parameter.expr",
            "empty expression",
        ));
    }
    let mut parser = Parser { tokens, pos: 0 };
    let expr = parser.parse_add(0)?;
    if let Some(tok) = parser.peek() {
        return Err(ParametricError::invalid_input(
            "parameter.expr",
            format!("unexpected trailing token `{tok:?}`"),
        ));
    }
    Ok(expr)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_next(&self) -> Option<&Token> {
        self.tokens.get(self.pos + 1)
    }

    fn bump(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn enter_depth(depth: usize) -> Result<usize, ParametricError> {
        let next = depth + 1;
        if next > MAX_EXPR_DEPTH {
            return Err(ParametricError::resource_limit(format!(
                "expression nesting depth exceeds MAX_EXPR_DEPTH={MAX_EXPR_DEPTH}"
            )));
        }
        Ok(next)
    }

    fn parse_add(&mut self, depth: usize) -> Result<Expr, ParametricError> {
        let mut left = self.parse_mul(depth)?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => BinaryOp::Add,
                Some(Token::Minus) => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let right = self.parse_mul(depth)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_mul(&mut self, depth: usize) -> Result<Expr, ParametricError> {
        let mut left = self.parse_unary(depth)?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => BinaryOp::Mul,
                Some(Token::Slash) => BinaryOp::Div,
                _ => break,
            };
            self.bump();
            let right = self.parse_unary(depth)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self, depth: usize) -> Result<Expr, ParametricError> {
        if matches!(self.peek(), Some(Token::Minus)) {
            let next_depth = Self::enter_depth(depth)?;
            self.bump();
            let inner = self.parse_unary(next_depth)?;
            Ok(Expr::Neg(Box::new(inner)))
        } else {
            self.parse_power(depth)
        }
    }

    fn parse_power(&mut self, depth: usize) -> Result<Expr, ParametricError> {
        let base = self.parse_primary(depth)?;
        if matches!(self.peek(), Some(Token::Caret)) {
            let next_depth = Self::enter_depth(depth)?;
            self.bump();
            let exponent = self.parse_unary(next_depth)?;
            Ok(Expr::Binary {
                op: BinaryOp::Pow,
                left: Box::new(base),
                right: Box::new(exponent),
            })
        } else {
            Ok(base)
        }
    }

    fn parse_primary(&mut self, depth: usize) -> Result<Expr, ParametricError> {
        match self.peek() {
            Some(Token::Number(val)) => {
                let v = *val;
                self.bump();
                Ok(Expr::Number(v))
            }
            Some(Token::Ident(_)) => {
                if matches!(self.peek_next(), Some(Token::LParen)) {
                    let next_depth = Self::enter_depth(depth)?;
                    let Some(Token::Ident(name)) = self.bump() else {
                        unreachable!();
                    };
                    self.bump(); // consume '('
                    let func = Func::from_name(&name).ok_or_else(|| {
                        ParametricError::invalid_input(
                            "parameter.expr",
                            format!("unknown function `{name}`"),
                        )
                    })?;

                    let mut args = Vec::new();
                    if matches!(self.peek(), Some(Token::RParen)) {
                        self.bump();
                    } else {
                        loop {
                            let arg = self.parse_add(next_depth)?;
                            args.push(arg);
                            match self.peek() {
                                Some(Token::Comma) => {
                                    self.bump();
                                }
                                Some(Token::RParen) => {
                                    self.bump();
                                    break;
                                }
                                Some(other) => {
                                    return Err(ParametricError::invalid_input(
                                        "parameter.expr",
                                        format!(
                                            "expected `,` or `)` in call to `{name}`, found `{other:?}`"
                                        ),
                                    ));
                                }
                                None => {
                                    return Err(ParametricError::invalid_input(
                                        "parameter.expr",
                                        format!("unclosed `(` in call to `{name}`"),
                                    ));
                                }
                            }
                        }
                    }

                    let expected = func.arity();
                    if args.len() != expected {
                        return Err(ParametricError::invalid_input(
                            "parameter.expr",
                            format!(
                                "function `{}` expects {expected} argument(s), got {}",
                                func.name(),
                                args.len()
                            ),
                        ));
                    }

                    Ok(Expr::Call { func, args })
                } else {
                    let Some(Token::Ident(name)) = self.bump() else {
                        unreachable!();
                    };
                    Ok(Expr::Ident(name))
                }
            }
            Some(Token::LParen) => {
                let next_depth = Self::enter_depth(depth)?;
                self.bump();
                let inner = self.parse_add(next_depth)?;
                match self.bump() {
                    Some(Token::RParen) => Ok(inner),
                    Some(other) => Err(ParametricError::invalid_input(
                        "parameter.expr",
                        format!("expected `)`, found `{other:?}`"),
                    )),
                    None => Err(ParametricError::invalid_input(
                        "parameter.expr",
                        "unclosed `(`",
                    )),
                }
            }
            Some(other) => Err(ParametricError::invalid_input(
                "parameter.expr",
                format!("unexpected token `{other:?}`"),
            )),
            None => Err(ParametricError::invalid_input(
                "parameter.expr",
                "unexpected end of expression",
            )),
        }
    }
}

fn eval_expr(expr: &Expr, env: &BTreeMap<String, f64>) -> Result<f64, ParametricError> {
    let val = match expr {
        Expr::Number(v) => {
            if !v.is_finite() {
                return Err(ParametricError::non_finite("non-finite numeric literal"));
            }
            *v
        }
        Expr::Ident(name) => {
            if let Some(&v) = env.get(name) {
                v
            } else if name == "pi" {
                std::f64::consts::PI
            } else {
                return Err(ParametricError::invalid_input(
                    "parameter.reference",
                    format!("unknown parameter `{name}`"),
                ));
            }
        }
        Expr::Neg(inner) => -eval_expr(inner, env)?,
        Expr::Binary { op, left, right } => {
            let lhs = eval_expr(left, env)?;
            let rhs = eval_expr(right, env)?;
            match op {
                BinaryOp::Add => lhs + rhs,
                BinaryOp::Sub => lhs - rhs,
                BinaryOp::Mul => lhs * rhs,
                BinaryOp::Div => {
                    if rhs == 0.0 {
                        return Err(ParametricError::non_finite("division by zero"));
                    }
                    lhs / rhs
                }
                BinaryOp::Pow => lhs.powf(rhs),
            }
        }
        Expr::Call { func, args } => {
            let expected = func.arity();
            if args.len() != expected {
                return Err(ParametricError::invalid_input(
                    "parameter.expr",
                    format!(
                        "function `{}` expects {expected} argument(s), got {}",
                        func.name(),
                        args.len()
                    ),
                ));
            }
            match func {
                Func::Pi => std::f64::consts::PI,
                Func::Abs => eval_expr(&args[0], env)?.abs(),
                Func::Sqrt => {
                    let x = eval_expr(&args[0], env)?;
                    if x < 0.0 {
                        return Err(ParametricError::non_finite("sqrt of negative value"));
                    }
                    x.sqrt()
                }
                Func::Sin => eval_expr(&args[0], env)?.to_radians().sin(),
                Func::Cos => eval_expr(&args[0], env)?.to_radians().cos(),
                Func::Tan => {
                    let deg = eval_expr(&args[0], env)?;
                    if deg.rem_euclid(180.0) == 90.0 {
                        return Err(ParametricError::non_finite(format!(
                            "tan({deg} deg) is undefined"
                        )));
                    }
                    deg.to_radians().tan()
                }
                Func::Min => {
                    let a = eval_expr(&args[0], env)?;
                    let b = eval_expr(&args[1], env)?;
                    a.min(b)
                }
                Func::Max => {
                    let a = eval_expr(&args[0], env)?;
                    let b = eval_expr(&args[1], env)?;
                    a.max(b)
                }
            }
        }
    };

    if !val.is_finite() {
        return Err(ParametricError::non_finite(
            "expression produced non-finite value",
        ));
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_single(src: &str) -> Result<f64, ParametricError> {
        let expr = parse_expr(src)?;
        expr.evaluate(&BTreeMap::new())
    }

    #[test]
    fn precedence_associativity_and_unary() {
        assert_eq!(eval_single("1 + 2 * 3").unwrap(), 7.0);
        assert_eq!(eval_single("(1 + 2) * 3").unwrap(), 9.0);
        assert_eq!(eval_single("10 - 3 - 2").unwrap(), 5.0);
        assert_eq!(eval_single("24 / 6 / 2").unwrap(), 2.0);
        assert_eq!(eval_single("2^3^2").unwrap(), 512.0);
        assert_eq!(eval_single("-2^2").unwrap(), -4.0);
        assert_eq!(eval_single("(-2)^2").unwrap(), 4.0);
        assert_eq!(eval_single("2^-3").unwrap(), 0.125);
        assert_eq!(eval_single("-2^-3").unwrap(), -0.125);
        assert_eq!(eval_single("--5").unwrap(), 5.0);
        assert_eq!(eval_single("3 * -2").unwrap(), -6.0);
    }

    #[test]
    fn functions_and_degrees() {
        assert!((eval_single("sin(30)").unwrap() - 0.5).abs() < 1e-12);
        assert!((eval_single("cos(60)").unwrap() - 0.5).abs() < 1e-12);
        assert!((eval_single("tan(45)").unwrap() - 1.0).abs() < 1e-12);
        assert!(eval_single("tan(90)").is_err());
        assert_eq!(eval_single("min(7, 3)").unwrap(), 3.0);
        assert_eq!(eval_single("max(7, 3)").unwrap(), 7.0);
        assert_eq!(eval_single("abs(-12.5)").unwrap(), 12.5);
        assert_eq!(eval_single("sqrt(81)").unwrap(), 9.0);
        assert_eq!(eval_single("pi()").unwrap(), std::f64::consts::PI);
        assert_eq!(eval_single("pi").unwrap(), std::f64::consts::PI);
    }

    #[test]
    fn cycle_names_exact_cycle() {
        let table = ParameterTable::parse("u = x + 1\nx = y + 1\ny = z + 1\nz = x + 1\n").unwrap();
        let err = table.evaluate().unwrap_err().to_string();
        assert!(err.contains("x -> y -> z -> x"), "unexpected error: {err}");
        assert!(!err.contains("u ->"), "non-cycle prefix leaked: {err}");
    }

    #[test]
    fn limits_enforced() {
        let ok_depth = format!(
            "{}1{}",
            "(".repeat(MAX_EXPR_DEPTH),
            ")".repeat(MAX_EXPR_DEPTH)
        );
        assert_eq!(eval_single(&ok_depth).unwrap(), 1.0);

        let too_deep = format!(
            "{}1{}",
            "(".repeat(MAX_EXPR_DEPTH + 1),
            ")".repeat(MAX_EXPR_DEPTH + 1)
        );
        assert!(matches!(
            parse_expr(&too_deep),
            Err(ParametricError::ResourceLimit { .. })
        ));

        let too_long = "1".repeat(MAX_INPUT_BYTES + 1);
        assert!(matches!(
            parse_expr(&too_long),
            Err(ParametricError::ResourceLimit { .. })
        ));
    }

    #[test]
    fn text_roundtrip_byte_stable() {
        let raw = "# base dims\nw = 20 # width\nh = w * 2\n\nr = min(w, h) / 4\n";
        let t1 = ParameterTable::parse(raw).unwrap();
        let s1 = t1.to_text();
        let t2 = ParameterTable::parse(&s1).unwrap();
        let s2 = t2.to_text();
        assert_eq!(t1, t2);
        assert_eq!(s1, s2);
    }
}
