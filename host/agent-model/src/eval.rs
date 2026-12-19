//! Statement evaluator: binds AST calls to kernel operations on a candidate [`State`].

use std::collections::{BTreeMap, BTreeSet};

use crate::dsl::ast::{Arg, BinOp, Call, Expr, ExprKind, Stmt, StmtKind, UnitSuffix};
use crate::error::{ErrorCode, ModelError, Pos};
use crate::kernel::{Body, BoolKind, BrepBackend, Engine, KernelTag};
use crate::session::{LengthUnit, Part, State};

/// Largest accepted length (mm) for any dimension.
pub const MAX_LENGTH_MM: f64 = 1e6;
/// Maximum number of hole centers in one `holes` call.
pub const MAX_HOLES: usize = 1024;
/// Maximum profile points.
pub const MAX_PROFILE_POINTS: usize = 4096;
const MAX_HISTORY: usize = 256;
/// Deepest evaluator recursion; a backstop behind the parser's [`crate::dsl::parser::MAX_DEPTH`].
pub const MAX_EVAL_DEPTH: usize = 2 * crate::dsl::parser::MAX_DEPTH;
/// Most value nodes (numbers, strings, list items, profile points...) one value may hold.
pub const MAX_VALUE_NODES: usize = 1 << 16;
/// Deepest nesting of tuples and lists inside one value.
pub const MAX_VALUE_NESTING: usize = 16;
/// Most value nodes one request may build or copy in total.
pub const MAX_REQUEST_NODES: usize = 1 << 20;

/// Dimension of a numeric value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dim {
    /// No unit written; lengths use the session unit, angles use degrees.
    Plain,
    /// Millimeters.
    Length,
    /// Degrees.
    Angle,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quantity {
    pub v: f64,
    pub dim: Dim,
}

/// A solid value plus the operations that produced it.
#[derive(Debug, Clone)]
pub struct Shape {
    pub body: Body,
    /// Full lineage of operation names (bounded).
    pub history: Vec<String>,
    /// Operations added by the current expression.
    pub added: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum Value {
    Num(Quantity),
    Str(String),
    Bool(bool),
    Tuple(Vec<Value>),
    List(Vec<Value>),
    /// Closed 2D polygon in mm (counter-clockwise not required).
    Profile(Vec<[f64; 2]>),
    Shape(Shape),
}

impl Value {
    fn type_name(&self) -> &'static str {
        match self {
            Self::Num(_) => "number",
            Self::Str(_) => "string",
            Self::Bool(_) => "bool",
            Self::Tuple(_) => "tuple",
            Self::List(_) => "list",
            Self::Profile(_) => "profile",
            Self::Shape(_) => "solid",
        }
    }
}

/// Built-in operations and their parameter names (positional order).
pub const BUILTINS: &[(&str, &[&str])] = &[
    ("box", &["dx", "dy", "dz", "at"]),
    ("cylinder", &["d", "h", "r", "at"]),
    ("sphere", &["d", "r", "at"]),
    ("extrude", &["profile", "h"]),
    ("revolve", &["profile", "angle"]),
    ("rect", &["w", "h", "at"]),
    ("circle", &["d", "r", "at"]),
    ("polygon", &["points"]),
    ("union", &["a", "b"]),
    ("cut", &["a", "b"]),
    ("intersect", &["a", "b"]),
    ("holes", &["target", "d", "at", "depth", "through", "r"]),
    ("move", &["target", "dx", "dy", "dz", "by"]),
    ("rotate", &["target", "axis", "angle", "about"]),
    ("to_mesh", &["target", "tol"]),
    ("name", &["target", "label"]),
];

/// Operations that take a solid as first argument (and so accept a piped value).
const PIPEABLE: &[&str] = &[
    "union",
    "cut",
    "intersect",
    "holes",
    "move",
    "rotate",
    "to_mesh",
    "name",
    "extrude",
    "revolve",
];

/// Names that cannot be assigned.
pub const RESERVED: &[&str] = &[
    "units",
    "kernel",
    "true",
    "false",
    "rev",
    "ok",
    "changed",
    "warn",
    "removed",
    "exports",
    "truncated",
    // Keys `tx` adds next to part entries in its diff.
    "op",
    "undo",
    "redo",
    "checkpoints",
];

fn signature(name: &str) -> Option<&'static [&'static str]> {
    BUILTINS.iter().find(|(n, _)| *n == name).map(|(_, p)| *p)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Closest candidate within edit distance 2, for "did you mean" hints.
pub fn nearest<'a>(word: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    candidates
        .into_iter()
        .map(|c| (edit_distance(word, c), c))
        .filter(|(d, _)| *d <= 2)
        .min()
        .map(|(_, c)| c)
}

fn bad(pos: Pos, msg: impl Into<String>, hint: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::BadArgument, msg)
        .at(pos)
        .with_hint(hint)
}

/// Evaluation context for one request.
pub struct Evaluator<'a> {
    pub state: &'a mut State,
    pub backend: BrepBackend,
    /// Parts assigned by this request, in first-assignment order.
    pub touched: Vec<String>,
    /// Statement index (1-based) and position of the last assignment per part.
    pub origin: BTreeMap<String, (usize, Pos)>,
    /// Parts removed by being reassigned to a non-solid value.
    pub removed: BTreeSet<String>,
    /// `features_added` per touched part.
    pub added: BTreeMap<String, Vec<String>>,
    /// Current [`Evaluator::eval`] recursion depth.
    depth: usize,
    /// Value nodes built or copied so far by this request.
    nodes: usize,
}

/// `(nodes, nesting)` of a value. Nesting is bounded by [`MAX_VALUE_NESTING`] at construction,
/// so the recursion here is shallow.
fn value_size(v: &Value) -> (usize, usize) {
    match v {
        Value::Tuple(items) | Value::List(items) => {
            let mut nodes = 1usize;
            let mut nesting = 0;
            for it in items {
                let (n, d) = value_size(it);
                nodes = nodes.saturating_add(n);
                nesting = nesting.max(d);
            }
            (nodes, nesting + 1)
        }
        Value::Profile(p) => (1 + p.len(), 0),
        Value::Str(s) => (1 + s.len() / 64, 0),
        Value::Num(_) | Value::Bool(_) | Value::Shape(_) => (1, 0),
    }
}

struct Bound<'c> {
    call: &'c Call,
    args: BTreeMap<&'static str, (Value, Pos)>,
    /// Extra positional solids for variadic booleans.
    rest: Vec<(Value, Pos)>,
}

impl Bound<'_> {
    fn take(&mut self, k: &str) -> Option<(Value, Pos)> {
        self.args.remove(k)
    }

    fn require(&mut self, k: &str) -> Result<(Value, Pos), ModelError> {
        self.take(k).ok_or_else(|| {
            bad(
                self.call.pos,
                format!("{}() is missing `{k}`", self.call.name),
                usage(&self.call.name),
            )
        })
    }
}

/// One-line usage string per builtin, used in hints.
pub fn usage(name: &str) -> String {
    match name {
        "box" => "box(dx, dy, dz, at=(x,y,z)) — min corner at origin by default",
        "cylinder" => "cylinder(d, h, at=(x,y,z)) — Z axis, base center at `at`",
        "sphere" => "sphere(d, at=(x,y,z))",
        "extrude" => "extrude(profile, h) — XY profile extruded along +Z",
        "revolve" => "revolve(profile, angle=360) — (r,z) profile about the Z axis",
        "rect" => "rect(w, h, at=(x,y))",
        "circle" => "circle(d, at=(x,y))",
        "polygon" => "polygon([(x,y), ...])",
        "union" | "cut" | "intersect" => "a | union(b)  or  union(a, b)",
        "holes" => {
            "part | holes(d, at=[(x,y), ...], through=true | depth=h) — drilled from the top"
        }
        "move" => "part | move(dx, dy, dz)",
        "rotate" => "part | rotate(z, 45, about=(x,y,z))",
        "to_mesh" => "part | to_mesh(tol=0.05) — one-way brep -> mesh",
        "name" => "name(part, \"label\") — sets the export label",
        _ => "see inspect topic \"dsl\"",
    }
    .to_string()
}

impl Evaluator<'_> {
    pub fn new(state: &mut State, backend: BrepBackend) -> Evaluator<'_> {
        Evaluator {
            state,
            backend,
            touched: Vec::new(),
            origin: BTreeMap::new(),
            removed: BTreeSet::new(),
            added: BTreeMap::new(),
            depth: 0,
            nodes: 0,
        }
    }

    /// Charges a built or copied value against the per-value and per-request budgets.
    fn charge(&mut self, v: &Value, pos: Pos) -> Result<(), ModelError> {
        let (n, nesting) = value_size(v);
        if nesting > MAX_VALUE_NESTING {
            return Err(bad(
                pos,
                format!("tuples and lists nest more than {MAX_VALUE_NESTING} levels"),
                "flatten the value",
            ));
        }
        if n > MAX_VALUE_NODES {
            return Err(bad(
                pos,
                format!("value has more than {MAX_VALUE_NODES} elements"),
                "build smaller lists",
            ));
        }
        self.nodes = self.nodes.saturating_add(n);
        if self.nodes > MAX_REQUEST_NODES {
            return Err(bad(
                pos,
                format!("request builds more than {MAX_REQUEST_NODES} value elements"),
                "split the work or reuse smaller values",
            ));
        }
        Ok(())
    }

    /// Executes one statement (1-based `index`) against the candidate state.
    pub fn exec(&mut self, index: usize, stmt: &Stmt) -> Result<(), ModelError> {
        self.exec_inner(index, stmt)
            .map_err(|e| e.at(stmt.pos).in_stmt(index))
    }

    fn exec_inner(&mut self, index: usize, stmt: &Stmt) -> Result<(), ModelError> {
        match &stmt.kind {
            StmtKind::Units(u, pos) => {
                self.state.units = LengthUnit::parse(u).ok_or_else(|| {
                    ModelError::new(ErrorCode::UnitError, format!("unknown units `{u}`"))
                        .at(*pos)
                        .with_hint("use `units mm`, `units cm`, `units m` or `units in`")
                })?;
                Ok(())
            }
            StmtKind::Kernel(k, pos) => {
                self.state.kernel = KernelTag::parse(k).ok_or_else(|| {
                    ModelError::new(ErrorCode::BadArgument, format!("unknown kernel `{k}`"))
                        .at(*pos)
                        .with_hint("use `kernel brep` (default) or `kernel mesh`")
                })?;
                Ok(())
            }
            StmtKind::Assign { name, expr } => {
                if RESERVED.contains(&name.as_str()) || signature(name).is_some() {
                    return Err(ModelError::new(
                        ErrorCode::BadArgument,
                        format!("`{name}` is a reserved name"),
                    )
                    .at(stmt.pos)
                    .with_hint("pick another name, e.g. `plate`"));
                }
                let value = self.eval(expr)?;
                match value {
                    Value::Shape(shape) => {
                        let summary = shape.body.summary().map_err(|e| e.at(expr.pos))?;
                        let label = self.state.parts.get(name).and_then(|p| p.label.clone());
                        let mut features = shape.history;
                        if features.len() > MAX_HISTORY {
                            features.drain(..features.len() - MAX_HISTORY);
                        }
                        self.state.vars.remove(name);
                        self.state.parts.insert(
                            name.clone(),
                            Part {
                                body: shape.body,
                                summary,
                                label,
                                features,
                            },
                        );
                        if !self.touched.contains(name) {
                            self.touched.push(name.clone());
                        }
                        self.removed.remove(name);
                        self.origin.insert(name.clone(), (index, stmt.pos));
                        let entry = self.added.entry(name.clone()).or_default();
                        for op in shape.added {
                            if !entry.contains(&op) {
                                entry.push(op);
                            }
                        }
                    }
                    other => {
                        if self.state.parts.remove(name).is_some() {
                            self.removed.insert(name.clone());
                            self.touched.retain(|n| n != name);
                        }
                        self.state.vars.insert(name.clone(), other);
                    }
                }
                Ok(())
            }
            StmtKind::Call(call) => {
                if call.name != "name" {
                    return Err(ModelError::new(
                        ErrorCode::ParseError,
                        format!("`{}(...)` result is not assigned", call.name),
                    )
                    .at(call.pos)
                    .with_hint(format!("assign it: `part = {}(...)`", call.name)));
                }
                self.name_stmt(call)
            }
        }
    }

    fn name_stmt(&mut self, call: &Call) -> Result<(), ModelError> {
        let mut target = None;
        let mut label = None;
        for (i, a) in call.args.iter().enumerate() {
            let key = a.key.as_ref().map(|(k, _)| k.as_str());
            match (key, i) {
                (Some("target"), _) | (None, 0) => target = Some(&a.value),
                (Some("label"), _) | (None, 1) => label = Some(&a.value),
                (Some(k), _) => {
                    return Err(ModelError::new(
                        ErrorCode::UnknownKey,
                        format!("name() has no key `{k}`"),
                    )
                    .at(a.key.as_ref().map_or(call.pos, |(_, p)| *p))
                    .with_hint(usage("name")));
                }
                (None, _) => {
                    return Err(bad(
                        a.value.pos,
                        "name() takes two arguments",
                        usage("name"),
                    ));
                }
            }
        }
        let (Some(target), Some(label)) = (target, label) else {
            return Err(bad(
                call.pos,
                "name() needs a part and a label",
                usage("name"),
            ));
        };
        let ExprKind::Ident(part) = &target.kind else {
            return Err(bad(target.pos, "name() needs a part name", usage("name")));
        };
        let Value::Str(text) = self.eval(label)? else {
            return Err(bad(label.pos, "label must be a string", usage("name")));
        };
        if !valid_label(&text) {
            return Err(bad(
                label.pos,
                format!("label `{text}` is not a valid file stem"),
                "use 1-64 characters from [A-Za-z0-9_-]",
            ));
        }
        let Some(p) = self.state.parts.get_mut(part) else {
            return Err(self.unknown_name(part, target.pos));
        };
        p.label = Some(text);
        Ok(())
    }

    fn unknown_name(&self, name: &str, pos: Pos) -> ModelError {
        let cands = self
            .state
            .parts
            .keys()
            .chain(self.state.vars.keys())
            .map(String::as_str);
        let hint = match nearest(name, cands) {
            Some(c) => format!("did you mean `{c}`?"),
            None if self.state.parts.is_empty() => {
                "no parts yet; create one, e.g. `part = box(10, 10, 10)`".to_string()
            }
            None => format!(
                "known parts: {}",
                self.state
                    .parts
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        ModelError::new(ErrorCode::UnknownName, format!("unknown name `{name}`"))
            .at(pos)
            .with_hint(hint)
    }

    pub fn eval(&mut self, e: &Expr) -> Result<Value, ModelError> {
        if self.depth >= MAX_EVAL_DEPTH {
            return Err(bad(
                e.pos,
                "expression nested too deeply",
                "simplify the expression",
            ));
        }
        self.depth += 1;
        let r = self.eval_inner(e);
        self.depth -= 1;
        r.map_err(|err| err.at(e.pos))
    }

    fn literal(value: f64, unit: Option<UnitSuffix>) -> Quantity {
        match unit {
            None => Quantity {
                v: value,
                dim: Dim::Plain,
            },
            Some(UnitSuffix::Mm) => Quantity {
                v: value,
                dim: Dim::Length,
            },
            Some(UnitSuffix::Cm) => Quantity {
                v: value * 10.0,
                dim: Dim::Length,
            },
            Some(UnitSuffix::M) => Quantity {
                v: value * 1000.0,
                dim: Dim::Length,
            },
            Some(UnitSuffix::In) => Quantity {
                v: value * 25.4,
                dim: Dim::Length,
            },
            Some(UnitSuffix::Deg) => Quantity {
                v: value,
                dim: Dim::Angle,
            },
            Some(UnitSuffix::Rad) => Quantity {
                v: value.to_degrees(),
                dim: Dim::Angle,
            },
        }
    }

    fn eval_inner(&mut self, e: &Expr) -> Result<Value, ModelError> {
        match &e.kind {
            ExprKind::Num { value, unit } => {
                let q = Self::literal(*value, *unit);
                if !q.v.is_finite() {
                    return Err(bad(
                        e.pos,
                        "number is out of range after unit conversion",
                        format!("keep lengths within {MAX_LENGTH_MM} mm"),
                    ));
                }
                Ok(Value::Num(q))
            }
            ExprKind::Str(s) => Ok(Value::Str(s.clone())),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::Ident(name) => {
                if let Some(p) = self.state.parts.get(name) {
                    return Ok(Value::Shape(Shape {
                        body: p.body.clone(),
                        history: p.features.clone(),
                        added: Vec::new(),
                    }));
                }
                if let Some(v) = self.state.vars.get(name) {
                    let v = v.clone();
                    self.charge(&v, e.pos)?;
                    return Ok(v);
                }
                if signature(name).is_some() {
                    return Err(ModelError::new(
                        ErrorCode::BadArgument,
                        format!("`{name}` is an operation, not a value"),
                    )
                    .at(e.pos)
                    .with_hint(usage(name)));
                }
                Err(self.unknown_name(name, e.pos))
            }
            ExprKind::Tuple(items) => {
                let v = Value::Tuple(self.eval_all(items)?);
                self.charge(&v, e.pos)?;
                Ok(v)
            }
            ExprKind::List(items) => {
                let v = Value::List(self.eval_all(items)?);
                self.charge(&v, e.pos)?;
                Ok(v)
            }
            ExprKind::Neg(inner) => match self.eval(inner)? {
                Value::Num(q) => Ok(Value::Num(Quantity {
                    v: -q.v,
                    dim: q.dim,
                })),
                other => Err(bad(
                    e.pos,
                    format!("cannot negate a {}", other.type_name()),
                    "negate numbers only",
                )),
            },
            ExprKind::Bin { op, lhs, rhs } => {
                let a = self.eval(lhs)?;
                let b = self.eval(rhs)?;
                self.arith(*op, a, b, e.pos)
            }
            ExprKind::Call(call) => self.call(call, None),
            ExprKind::Pipe { lhs, call } => {
                let v = self.eval(lhs)?;
                self.call(call, Some((v, lhs.pos)))
            }
        }
    }

    fn eval_all(&mut self, items: &[Expr]) -> Result<Vec<Value>, ModelError> {
        items.iter().map(|x| self.eval(x)).collect()
    }

    fn arith(&self, op: BinOp, a: Value, b: Value, pos: Pos) -> Result<Value, ModelError> {
        let (Value::Num(a), Value::Num(b)) = (&a, &b) else {
            return Err(bad(
                pos,
                format!(
                    "arithmetic needs numbers, got {} and {}",
                    a.type_name(),
                    b.type_name()
                ),
                "combine solids with union/cut/intersect",
            ));
        };
        let scale = self.state.units.scale_mm();
        let unit_err = |msg: &str| {
            ModelError::new(ErrorCode::UnitError, msg.to_string())
                .at(pos)
                .with_hint("lengths combine with lengths, angles with angles")
        };
        let out = match op {
            BinOp::Add | BinOp::Sub => {
                let sign = if op == BinOp::Add { 1.0 } else { -1.0 };
                match (a.dim, b.dim) {
                    (x, y) if x == y => Quantity {
                        v: a.v + sign * b.v,
                        dim: x,
                    },
                    (Dim::Length, Dim::Plain) => Quantity {
                        v: a.v + sign * b.v * scale,
                        dim: Dim::Length,
                    },
                    (Dim::Plain, Dim::Length) => Quantity {
                        v: a.v * scale + sign * b.v,
                        dim: Dim::Length,
                    },
                    (Dim::Angle, Dim::Plain) | (Dim::Plain, Dim::Angle) => Quantity {
                        v: a.v + sign * b.v,
                        dim: Dim::Angle,
                    },
                    _ => return Err(unit_err("cannot add a length and an angle")),
                }
            }
            BinOp::Mul => match (a.dim, b.dim) {
                (Dim::Plain, d) | (d, Dim::Plain) => Quantity {
                    v: a.v * b.v,
                    dim: d,
                },
                _ => return Err(unit_err("cannot multiply two dimensioned values")),
            },
            BinOp::Div => {
                if b.v == 0.0 {
                    return Err(bad(pos, "division by zero", "divide by a non-zero value"));
                }
                match (a.dim, b.dim) {
                    (d, Dim::Plain) => Quantity {
                        v: a.v / b.v,
                        dim: d,
                    },
                    (x, y) if x == y => Quantity {
                        v: a.v / b.v,
                        dim: Dim::Plain,
                    },
                    _ => return Err(unit_err("cannot divide these units")),
                }
            }
        };
        if !out.v.is_finite() {
            return Err(bad(
                pos,
                "arithmetic produced a non-finite value",
                "check the expression",
            ));
        }
        Ok(Value::Num(out))
    }

    fn bind<'c>(
        &mut self,
        call: &'c Call,
        piped: Option<(Value, Pos)>,
    ) -> Result<Bound<'c>, ModelError> {
        let Some(params) = signature(&call.name) else {
            let hint = match nearest(&call.name, BUILTINS.iter().map(|(n, _)| *n)) {
                Some(n) => format!("did you mean `{n}`?"),
                None => "see inspect topic \"dsl\" for operations".to_string(),
            };
            return Err(ModelError::new(
                ErrorCode::UnknownFunction,
                format!("unknown operation `{}`", call.name),
            )
            .at(call.pos)
            .with_hint(hint));
        };
        if piped.is_some() && !PIPEABLE.contains(&call.name.as_str()) {
            return Err(bad(
                call.pos,
                format!("{}() does not take a piped input", call.name),
                usage(&call.name),
            ));
        }
        let variadic = matches!(call.name.as_str(), "union" | "cut" | "intersect");
        let mut out = Bound {
            call,
            args: BTreeMap::new(),
            rest: Vec::new(),
        };
        let mut next_pos = 0usize;
        if let Some(p) = piped {
            out.args.insert(params[0], p);
            next_pos = 1;
        }
        let mut seen_kw = false;
        for Arg { key, value } in &call.args {
            match key {
                Some((k, kpos)) => {
                    seen_kw = true;
                    let Some(&param) = params.iter().find(|p| **p == k.as_str()) else {
                        let hint = match nearest(k, params.iter().copied()) {
                            Some(n) => format!("did you mean `{n}`? {}", usage(&call.name)),
                            None => usage(&call.name),
                        };
                        return Err(ModelError::new(
                            ErrorCode::UnknownKey,
                            format!("{}() has no key `{k}`", call.name),
                        )
                        .at(*kpos)
                        .with_hint(hint));
                    };
                    if out.args.contains_key(param) {
                        return Err(bad(*kpos, format!("`{k}` given twice"), usage(&call.name)));
                    }
                    let v = self.eval_arg(param, value)?;
                    out.args.insert(param, (v, value.pos));
                }
                None => {
                    if seen_kw {
                        return Err(bad(
                            value.pos,
                            "positional argument after a keyword argument",
                            usage(&call.name),
                        ));
                    }
                    let v = self.eval_arg(params.get(next_pos).copied().unwrap_or(""), value)?;
                    if next_pos < params.len() && !(variadic && next_pos >= 2) {
                        out.args.insert(params[next_pos], (v, value.pos));
                    } else if variadic {
                        out.rest.push((v, value.pos));
                    } else {
                        return Err(bad(
                            value.pos,
                            format!("too many arguments for {}()", call.name),
                            usage(&call.name),
                        ));
                    }
                    next_pos += 1;
                }
            }
        }
        Ok(out)
    }

    /// Evaluates an argument; a bare `x`/`y`/`z` for an `axis` parameter names a world axis.
    fn eval_arg(&mut self, param: &str, e: &Expr) -> Result<Value, ModelError> {
        if param == "axis"
            && let ExprKind::Ident(n) = &e.kind
            && matches!(n.as_str(), "x" | "y" | "z")
        {
            return Ok(Value::Str(n.clone()));
        }
        self.eval(e)
    }

    fn engine(&self, pos: Pos) -> Result<Engine, ModelError> {
        Engine::resolve(self.state.kernel, self.backend).map_err(|e| e.at(pos))
    }

    fn call(&mut self, call: &Call, piped: Option<(Value, Pos)>) -> Result<Value, ModelError> {
        let mut b = self.bind(call, piped)?;
        let name = call.name.as_str();
        let v = match name {
            "box" => {
                let dx = self.length_arg(&mut b, "dx", true)?;
                let dy = self.length_arg(&mut b, "dy", true)?;
                let dz = self.length_arg(&mut b, "dz", true)?;
                let at = self.opt_point3(&mut b, "at")?.unwrap_or([0.0; 3]);
                let body = Body::make_box(self.engine(call.pos)?, at, [dx, dy, dz])
                    .map_err(|e| e.at(call.pos))?;
                new_shape(body, "box")
            }
            "cylinder" => {
                let r = self.radius_arg(&mut b)?;
                let h = self.length_arg(&mut b, "h", true)?;
                let at = self.opt_point3(&mut b, "at")?.unwrap_or([0.0; 3]);
                let body = Body::make_cylinder(self.engine(call.pos)?, at, r, h)
                    .map_err(|e| e.at(call.pos))?;
                new_shape(body, "cylinder")
            }
            "sphere" => {
                let r = self.radius_arg(&mut b)?;
                let at = self.opt_point3(&mut b, "at")?.unwrap_or([0.0; 3]);
                let body =
                    Body::make_sphere(self.engine(call.pos)?, at, r).map_err(|e| e.at(call.pos))?;
                new_shape(body, "sphere")
            }
            "rect" => {
                let w = self.length_arg(&mut b, "w", true)?;
                let h = self.length_arg(&mut b, "h", true)?;
                let at = self.opt_point2(&mut b, "at")?.unwrap_or([0.0; 2]);
                Value::Profile(vec![
                    [at[0], at[1]],
                    [at[0] + w, at[1]],
                    [at[0] + w, at[1] + h],
                    [at[0], at[1] + h],
                ])
            }
            "circle" => {
                let r = self.radius_arg(&mut b)?;
                let at = self.opt_point2(&mut b, "at")?.unwrap_or([0.0; 2]);
                Value::Profile(crate::kernel::mesh::circle_points(at, r))
            }
            "polygon" => {
                let (v, pos) = b.require("points")?;
                Value::Profile(self.profile_value(v, pos)?)
            }
            "extrude" => {
                let (pv, ppos) = b.require("profile")?;
                let profile = self.profile_value(pv, ppos)?;
                let h = self.length_arg(&mut b, "h", true)?;
                let body = Body::make_prism(self.engine(call.pos)?, &profile, 0.0, h)
                    .map_err(|e| e.at(call.pos))?;
                new_shape(body, "extrude")
            }
            "revolve" => {
                let (pv, ppos) = b.require("profile")?;
                let profile = self.profile_value(pv, ppos)?;
                let angle = match b.take("angle") {
                    Some((v, p)) => self.angle(v, p)?,
                    None => 360.0,
                };
                if !(angle > 0.0 && angle <= 360.0) {
                    return Err(bad(
                        call.pos,
                        format!("revolve angle {angle} deg is outside (0, 360]"),
                        usage("revolve"),
                    ));
                }
                let body = Body::make_revolve(self.engine(call.pos)?, &profile, angle)
                    .map_err(|e| e.at(ppos))?;
                new_shape(body, "revolve")
            }
            "union" | "cut" | "intersect" => {
                let kind = match name {
                    "union" => BoolKind::Union,
                    "cut" => BoolKind::Cut,
                    _ => BoolKind::Intersect,
                };
                let (a, apos) = b.require("a")?;
                let (bv, bpos) = b.require("b")?;
                let mut acc = self.shape(a, apos)?;
                let mut operands = vec![(bv, bpos)];
                operands.append(&mut b.rest);
                for (ov, opos) in operands {
                    let other = self.shape(ov, opos)?;
                    let body = acc
                        .body
                        .boolean(&other.body, kind)
                        .map_err(|e| e.at(call.pos))?;
                    let mut history = acc.history;
                    history.extend(other.history);
                    history.push(name.to_string());
                    let mut added = acc.added;
                    added.extend(other.added);
                    added.push(name.to_string());
                    acc = Shape {
                        body,
                        history,
                        added,
                    };
                }
                Value::Shape(acc)
            }
            "holes" => self.holes(&mut b)?,
            "move" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let d = match self.opt_point3(&mut b, "by")? {
                    Some(d) => d,
                    None => [
                        self.length_arg(&mut b, "dx", false)?,
                        self.length_arg(&mut b, "dy", false)?,
                        self.length_arg(&mut b, "dz", false)?,
                    ],
                };
                let body = s.body.translate(d).map_err(|e| e.at(call.pos))?;
                extend_shape(s, body, "move")
            }
            "rotate" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let (av, apos) = b.require("axis")?;
                let axis = self.axis(av, apos)?;
                let (ang, angpos) = b.require("angle")?;
                let angle = self.angle(ang, angpos)?;
                let about = self.opt_point3(&mut b, "about")?.unwrap_or([0.0; 3]);
                let body = s
                    .body
                    .rotate(about, axis, angle)
                    .map_err(|e| e.at(call.pos))?;
                extend_shape(s, body, "rotate")
            }
            "to_mesh" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let tol = match b.take("tol") {
                    Some((v, p)) => self.length(v, p)?,
                    None => crate::kernel::occt::LIN_DEFLECTION_MM,
                };
                if !(1e-4..=10.0).contains(&tol) {
                    return Err(bad(
                        call.pos,
                        format!("tol {tol} mm is outside [0.0001, 10]"),
                        usage("to_mesh"),
                    ));
                }
                let body = s.body.to_mesh(tol).map_err(|e| e.at(call.pos))?;
                extend_shape(s, body, "to_mesh")
            }
            "name" => {
                return Err(bad(
                    call.pos,
                    "name() is a statement, not a value",
                    "write `name(part, \"label\")` on its own line",
                ));
            }
            _ => unreachable!("signature() accepted an unhandled builtin"),
        };
        if let Some((k, (_, pos))) = b.args.into_iter().next() {
            return Err(bad(pos, format!("`{k}` does not apply here"), usage(name)));
        }
        Ok(v)
    }

    fn holes(&mut self, b: &mut Bound<'_>) -> Result<Value, ModelError> {
        let call_pos = b.call.pos;
        let (t, tpos) = b.require("target")?;
        let s = self.shape(t, tpos)?;
        let r = self.radius_arg(b)?;
        let (atv, atpos) = b.require("at")?;
        let centers = self.points2(atv, atpos)?;
        if centers.is_empty() || centers.len() > MAX_HOLES {
            return Err(bad(
                atpos,
                format!("holes() needs 1..={MAX_HOLES} centers"),
                usage("holes"),
            ));
        }
        let depth = match b.take("depth") {
            Some((v, p)) => Some(self.positive_length(v, p, "depth")?),
            None => None,
        };
        let through = match b.take("through") {
            Some((Value::Bool(x), _)) => x,
            Some((other, p)) => {
                return Err(bad(
                    p,
                    format!(
                        "`through` must be true or false, not a {}",
                        other.type_name()
                    ),
                    usage("holes"),
                ));
            }
            None => depth.is_none(),
        };
        if through && depth.is_some() {
            return Err(bad(
                call_pos,
                "give either `through=true` or `depth`, not both",
                usage("holes"),
            ));
        }
        if !through && depth.is_none() {
            return Err(bad(call_pos, "blind holes need `depth`", usage("holes")));
        }
        let sum = s.body.summary().map_err(|e| e.at(tpos))?;
        let (zmin, zmax) = (sum.bbox_min[2], sum.bbox_max[2]);
        let (z0, h) = match depth {
            None => (zmin - 1.0, zmax - zmin + 2.0),
            Some(d) => (zmax - d, d + 1.0),
        };
        let engine = s.body.engine();
        let mut body = s.body.clone();
        for c in &centers {
            if c[0] - r < sum.bbox_min[0] - 1e-9
                || c[0] + r > sum.bbox_max[0] + 1e-9
                || c[1] - r < sum.bbox_min[1] - 1e-9
                || c[1] + r > sum.bbox_max[1] + 1e-9
            {
                return Err(bad(
                    atpos,
                    format!(
                        "hole at ({}, {}) with d={} leaves the part footprint",
                        fmt_num(c[0]),
                        fmt_num(c[1]),
                        fmt_num(2.0 * r)
                    ),
                    format!(
                        "centers must keep the hole inside x {}..{}, y {}..{}",
                        fmt_num(sum.bbox_min[0]),
                        fmt_num(sum.bbox_max[0]),
                        fmt_num(sum.bbox_min[1]),
                        fmt_num(sum.bbox_max[1])
                    ),
                ));
            }
            let tool =
                Body::make_cylinder(engine, [c[0], c[1], z0], r, h).map_err(|e| e.at(atpos))?;
            body = body
                .boolean(&tool, BoolKind::Cut)
                .map_err(|e| e.at(call_pos))?;
        }
        Ok(extend_shape(s, body, "holes"))
    }

    fn shape(&self, v: Value, pos: Pos) -> Result<Shape, ModelError> {
        match v {
            Value::Shape(s) => Ok(s),
            other => Err(bad(
                pos,
                format!("expected a solid, got a {}", other.type_name()),
                "pass a part name or a solid expression",
            )),
        }
    }

    fn length(&self, v: Value, pos: Pos) -> Result<f64, ModelError> {
        let Value::Num(q) = v else {
            return Err(bad(
                pos,
                format!("expected a length, got a {}", v.type_name()),
                "write a number such as 12 or 12mm",
            ));
        };
        let mm = match q.dim {
            Dim::Length => q.v,
            Dim::Plain => q.v * self.state.units.scale_mm(),
            Dim::Angle => {
                return Err(ModelError::new(
                    ErrorCode::UnitError,
                    "expected a length, got an angle",
                )
                .at(pos)
                .with_hint("use a length unit (mm, cm, m, in) or none"));
            }
        };
        if !mm.is_finite() || mm.abs() > MAX_LENGTH_MM {
            return Err(bad(
                pos,
                format!("length {mm} mm is out of range"),
                format!("lengths must be within ±{MAX_LENGTH_MM} mm"),
            ));
        }
        Ok(mm)
    }

    fn positive_length(&self, v: Value, pos: Pos, what: &str) -> Result<f64, ModelError> {
        let mm = self.length(v, pos)?;
        if mm < 1e-4 {
            return Err(bad(
                pos,
                format!("`{what}` must be > 0 (got {} mm)", fmt_num(mm)),
                format!("give `{what}` a positive size"),
            ));
        }
        Ok(mm)
    }

    fn length_arg(&self, b: &mut Bound<'_>, k: &str, positive: bool) -> Result<f64, ModelError> {
        let (v, pos) = b.require(k)?;
        if positive {
            self.positive_length(v, pos, k)
        } else {
            self.length(v, pos)
        }
    }

    /// `d=` (diameter) or `r=` (radius), exactly one.
    fn radius_arg(&self, b: &mut Bound<'_>) -> Result<f64, ModelError> {
        match (b.take("d"), b.take("r")) {
            (Some((v, p)), None) => Ok(self.positive_length(v, p, "d")? / 2.0),
            (None, Some((v, p))) => self.positive_length(v, p, "r"),
            (Some(_), Some((_, p))) => Err(bad(
                p,
                "give either `d` or `r`, not both",
                usage(&b.call.name),
            )),
            (None, None) => Err(bad(
                b.call.pos,
                format!("{}() is missing `d`", b.call.name),
                usage(&b.call.name),
            )),
        }
    }

    fn angle(&self, v: Value, pos: Pos) -> Result<f64, ModelError> {
        match v {
            Value::Num(Quantity {
                v,
                dim: Dim::Angle | Dim::Plain,
            }) if v.is_finite() => Ok(v),
            Value::Num(Quantity {
                dim: Dim::Angle | Dim::Plain,
                ..
            }) => Err(bad(
                pos,
                "angle is not a finite number",
                "write e.g. 45 or 45deg",
            )),
            Value::Num(_) => Err(ModelError::new(
                ErrorCode::UnitError,
                "expected an angle, got a length",
            )
            .at(pos)
            .with_hint("angles are degrees by default; use deg or rad suffixes")),
            other => Err(bad(
                pos,
                format!("expected an angle, got a {}", other.type_name()),
                "write e.g. 45 or 45deg",
            )),
        }
    }

    fn axis(&self, v: Value, pos: Pos) -> Result<[f64; 3], ModelError> {
        let a = match v {
            Value::Str(s) if s == "x" => [1.0, 0.0, 0.0],
            Value::Str(s) if s == "y" => [0.0, 1.0, 0.0],
            Value::Str(s) if s == "z" => [0.0, 0.0, 1.0],
            Value::Tuple(items) if items.len() == 3 => {
                let mut out = [0.0; 3];
                for (o, it) in out.iter_mut().zip(items) {
                    match it {
                        Value::Num(Quantity { v, dim: Dim::Plain }) => *o = v,
                        _ => {
                            return Err(bad(
                                pos,
                                "axis components must be plain numbers",
                                "write x, y, z or (ax, ay, az)",
                            ));
                        }
                    }
                }
                out
            }
            _ => {
                return Err(bad(
                    pos,
                    "axis must be x, y, z or a (ax, ay, az) direction",
                    "e.g. rotate(z, 90)",
                ));
            }
        };
        if a.iter().any(|c| !c.is_finite()) {
            return Err(bad(pos, "axis components must be finite", "e.g. (0, 0, 1)"));
        }
        // Scale by the largest component first so the squared norm cannot overflow.
        let m = a.iter().fold(0.0f64, |m, c| m.max(c.abs()));
        if !m.is_finite() || m <= 1e-12 {
            return Err(bad(pos, "axis direction has zero length", "e.g. (0, 0, 1)"));
        }
        let s = [a[0] / m, a[1] / m, a[2] / m];
        let len = (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt();
        Ok([s[0] / len, s[1] / len, s[2] / len])
    }

    fn opt_point3(&self, b: &mut Bound<'_>, k: &str) -> Result<Option<[f64; 3]>, ModelError> {
        let Some((v, pos)) = b.take(k) else {
            return Ok(None);
        };
        match v {
            Value::Tuple(items) if items.len() == 3 => {
                let mut out = [0.0; 3];
                for (o, it) in out.iter_mut().zip(items) {
                    *o = self.length(it, pos)?;
                }
                Ok(Some(out))
            }
            other => Err(bad(
                pos,
                format!(
                    "`{k}` must be an (x, y, z) tuple, got a {}",
                    other.type_name()
                ),
                "e.g. at=(10, 0, 5)",
            )),
        }
    }

    fn opt_point2(&self, b: &mut Bound<'_>, k: &str) -> Result<Option<[f64; 2]>, ModelError> {
        let Some((v, pos)) = b.take(k) else {
            return Ok(None);
        };
        Ok(Some(self.point2(v, pos)?))
    }

    fn point2(&self, v: Value, pos: Pos) -> Result<[f64; 2], ModelError> {
        match v {
            Value::Tuple(items) if items.len() == 2 => {
                let mut it = items.into_iter();
                let x = self.length(it.next().unwrap_or(Value::Bool(false)), pos)?;
                let y = self.length(it.next().unwrap_or(Value::Bool(false)), pos)?;
                Ok([x, y])
            }
            other => Err(bad(
                pos,
                format!("expected an (x, y) point, got a {}", other.type_name()),
                "e.g. (10, 20)",
            )),
        }
    }

    /// A single `(x, y)` or a list of them.
    fn points2(&self, v: Value, pos: Pos) -> Result<Vec<[f64; 2]>, ModelError> {
        match v {
            Value::List(items) => items.into_iter().map(|it| self.point2(it, pos)).collect(),
            t @ Value::Tuple(_) => Ok(vec![self.point2(t, pos)?]),
            other => Err(bad(
                pos,
                format!(
                    "expected a list of (x, y) points, got a {}",
                    other.type_name()
                ),
                "e.g. at=[(10,10), (70,10)]",
            )),
        }
    }

    fn profile_value(&self, v: Value, pos: Pos) -> Result<Vec<[f64; 2]>, ModelError> {
        let pts = match v {
            Value::Profile(p) => p,
            Value::List(_) => self.points2(v, pos)?,
            other => {
                return Err(bad(
                    pos,
                    format!("expected a profile, got a {}", other.type_name()),
                    "use rect(w, h), circle(d) or [(x,y), ...]",
                ));
            }
        };
        if pts.len() < 3 || pts.len() > MAX_PROFILE_POINTS {
            return Err(bad(
                pos,
                format!("profile needs 3..={MAX_PROFILE_POINTS} points"),
                "e.g. [(0,0), (10,0), (0,10)]",
            ));
        }
        Ok(pts)
    }
}

fn new_shape(body: Body, op: &str) -> Value {
    Value::Shape(Shape {
        body,
        history: vec![op.to_string()],
        added: vec![op.to_string()],
    })
}

fn extend_shape(s: Shape, body: Body, op: &str) -> Value {
    let mut history = s.history;
    history.push(op.to_string());
    let mut added = s.added;
    added.push(op.to_string());
    Value::Shape(Shape {
        body,
        history,
        added,
    })
}

/// Export labels double as file stems.
pub fn valid_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !s.starts_with('-')
}

/// Shortest round-trip formatting with at most 3 decimals.
pub fn fmt_num(v: f64) -> String {
    let r = (v * 1000.0).round() / 1000.0;
    let r = if r == 0.0 { 0.0 } else { r };
    format!("{r}")
}
