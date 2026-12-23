//! Statement evaluator: binds AST calls to kernel operations on a candidate [`State`].

use std::collections::{BTreeMap, BTreeSet};

use crate::dsl::ast::{Arg, BinOp, Call, Expr, ExprKind, Stmt, StmtKind, UnitSuffix};
use crate::error::{ErrorCode, ModelError, Pos};
use crate::kernel::{Body, BoolKind, BrepBackend, Engine, KernelTag};
use crate::ops::{self, Anchor};
use crate::prov::{FeatGeom, FeatureRec, Prov, Recipe, Role, Xf};
use crate::select::{EDGE_WORDS, FACE_WORDS, Measure, Sel};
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
/// Most non-solid values (numbers, points, lists, profiles) a session stores across requests.
pub const MAX_VARS: usize = 256;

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
    /// Features and construction recipe.
    pub prov: Prov,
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
    /// An unevaluated selector expression (`edges=`, `face`, `ref` arguments).
    Sel(Box<Expr>),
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
            Self::Sel(_) => "selector",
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
    ("fillet", &["target", "r", "edges"]),
    ("chamfer", &["target", "d", "edges"]),
    ("bore", &["target", "d", "through", "depth", "r", "feature"]),
    ("on", &["target", "face"]),
    ("align", &["target", "axis", "mode", "ref", "to"]),
    ("mirror", &["target", "axis", "at", "keep"]),
    ("pattern_linear", &["target", "n", "dx", "dy", "dz", "by"]),
    ("pattern_radial", &["target", "n", "axis", "about", "angle"]),
];

/// Parameters whose argument is a selector expression, kept unevaluated.
const SELECTOR_PARAMS: &[&str] = &["edges", "face", "ref"];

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
    "fillet",
    "chamfer",
    "bore",
    "on",
    "align",
    "mirror",
    "pattern_linear",
    "pattern_radial",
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
    /// Parts assigned or relabelled by this request, in first-touch order.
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
        Value::Num(_) | Value::Bool(_) | Value::Shape(_) | Value::Sel(_) => (1, 0),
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
        "fillet" => "part | fillet(r=2, edges=vertical) — brep only; edges is a selector",
        "chamfer" => "part | chamfer(d=1, edges=top.outer_rim) — brep only",
        "bore" => "boss | bore(d=10, through=true | depth=h, feature=\"boss\") — along the cylinder axis",
        "on" => "part | on(base.top) — rests the part on a flat face of another part",
        "align" => "part | align(x, center, base) — anchors min|center|max to a part, face or number; to=min|center|max",
        "mirror" => "part | mirror(x, at=0, keep=true) — keep=false returns only the reflection",
        "pattern_linear" => "part | pattern_linear(4, dx=20) — n copies including the original",
        "pattern_radial" => "part | pattern_radial(6, axis=z, about=(0,0,0), angle=360)",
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
                    Value::Shape(mut shape) => {
                        shape.prov.name_unnamed(name);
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
                                prov: shape.prov,
                                uid: crate::session::next_part_uid(),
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
                    Value::Sel(_) => {
                        return Err(bad(
                            expr.pos,
                            "selectors cannot be stored",
                            "write the selector directly in edges=, on() or align()",
                        ));
                    }
                    other => {
                        if !self.state.vars.contains_key(name) && self.state.vars.len() >= MAX_VARS
                        {
                            return Err(bad(
                                stmt.pos,
                                format!("the session already stores {MAX_VARS} values"),
                                "reuse an existing name, or tx reset to start over",
                            ));
                        }
                        if self.state.parts.remove(name).is_some() {
                            self.removed.insert(name.clone());
                            self.touched.retain(|n| n != name);
                            self.origin.remove(name);
                            self.added.remove(name);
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
        if p.label.as_deref() != Some(text.as_str()) {
            p.label = Some(text);
            // A label change keeps the current geometry revision.
            if !self.touched.contains(part) {
                self.touched.push(part.clone());
            }
        }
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
                        prov: p.prov.clone(),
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
            ExprKind::Not(_) | ExprKind::Member { .. } => Err(bad(
                e.pos,
                "selector expressions are only valid as selector arguments",
                "use them in edges=..., on(part.face) or align(..., part.face)",
            )),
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
        if matches!(op, BinOp::And | BinOp::Or) {
            return Err(bad(
                pos,
                "`&` and `|` combine selectors, not values",
                "use them inside edges=..., e.g. edges=vertical | top.outer_rim",
            ));
        }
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
            BinOp::And | BinOp::Or => unreachable!("rejected above"),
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
        if matches!(param, "mode" | "to")
            && let ExprKind::Ident(n) = &e.kind
            && Anchor::parse(n).is_some()
        {
            return Ok(Value::Str(n.clone()));
        }
        if SELECTOR_PARAMS.contains(&param) {
            self.charge(&Value::Bool(false), e.pos)?;
            return Ok(Value::Sel(Box::new(e.clone())));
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
                let size = [dx, dy, dz];
                new_shape(
                    body,
                    "box",
                    Prov::primitive(
                        "box",
                        Recipe::Box { origin: at, size },
                        FeatGeom::Block {
                            origin: at,
                            axes: IDENTITY,
                            size,
                        },
                    ),
                )
            }
            "cylinder" => {
                let r = self.radius_arg(&mut b)?;
                let h = self.length_arg(&mut b, "h", true)?;
                let at = self.opt_point3(&mut b, "at")?.unwrap_or([0.0; 3]);
                let body = Body::make_cylinder(self.engine(call.pos)?, at, r, h)
                    .map_err(|e| e.at(call.pos))?;
                let z = [0.0, 0.0, 1.0];
                new_shape(
                    body,
                    "cylinder",
                    Prov::primitive(
                        "cylinder",
                        Recipe::Cyl {
                            base: at,
                            axis: z,
                            r,
                            h,
                        },
                        FeatGeom::Cyl {
                            base: at,
                            axis: z,
                            r,
                            h,
                        },
                    ),
                )
            }
            "sphere" => {
                let r = self.radius_arg(&mut b)?;
                let at = self.opt_point3(&mut b, "at")?.unwrap_or([0.0; 3]);
                let body =
                    Body::make_sphere(self.engine(call.pos)?, at, r).map_err(|e| e.at(call.pos))?;
                new_shape(
                    body,
                    "sphere",
                    Prov::primitive(
                        "sphere",
                        Recipe::Sphere { c: at, r },
                        FeatGeom::Sphere { c: at, r },
                    ),
                )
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
                let ccw = crate::kernel::mesh::ccw_profile(&profile).map_err(|e| e.at(ppos))?;
                new_shape(
                    body,
                    "extrude",
                    Prov::primitive(
                        "extrude",
                        Recipe::Prism {
                            origin: [0.0; 3],
                            normal: [0.0, 0.0, 1.0],
                            x_axis: [1.0, 0.0, 0.0],
                            profile: ccw.clone(),
                            vector: [0.0, 0.0, h],
                        },
                        FeatGeom::Prism {
                            origin: [0.0; 3],
                            u: [1.0, 0.0, 0.0],
                            v: [0.0, 1.0, 0.0],
                            n: [0.0, 0.0, 1.0],
                            profile: ccw,
                            h,
                        },
                    ),
                )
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
                let sum = body.summary().map_err(|e| e.at(call.pos))?;
                let ccw = crate::kernel::mesh::ccw_profile(&profile).map_err(|e| e.at(ppos))?;
                new_shape(
                    body,
                    "revolve",
                    Prov::primitive(
                        "revolve",
                        Recipe::Revolve {
                            origin: [0.0; 3],
                            normal: [0.0, -1.0, 0.0],
                            x_axis: [1.0, 0.0, 0.0],
                            profile: ccw,
                            axis_origin: [0.0; 3],
                            axis_dir: [0.0, 0.0, 1.0],
                            angle_rad: angle.to_radians(),
                        },
                        FeatGeom::Bounds {
                            min: sum.bbox_min,
                            max: sum.bbox_max,
                        },
                    ),
                )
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
                    let prov = Prov::boolean(&acc.prov, &other.prov, kind);
                    acc = Shape {
                        body,
                        history,
                        added,
                        prov,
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
                Value::Shape(
                    ops::transform(s, Xf::Translate(d), "move").map_err(|e| e.at(call.pos))?,
                )
            }
            "rotate" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let (av, apos) = b.require("axis")?;
                let axis = self.axis(av, apos)?;
                let (ang, angpos) = b.require("angle")?;
                let angle = self.angle(ang, angpos)?;
                let about = self.opt_point3(&mut b, "about")?.unwrap_or([0.0; 3]);
                let xf = Xf::Rotate {
                    origin: about,
                    axis,
                    rad: angle.to_radians(),
                };
                Value::Shape(ops::transform(s, xf, "rotate").map_err(|e| e.at(call.pos))?)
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
                let prov = Prov {
                    recipe: None,
                    feats: s.prov.feats.clone(),
                };
                extend_shape(s, body, "to_mesh", prov)
            }
            "fillet" | "chamfer" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let key = if name == "fillet" { "r" } else { "d" };
                let (sv, spos) = b.require(key)?;
                let size = self.positive_length(sv, spos, key)?;
                let (ev, epos) = b.require("edges")?;
                let sel = self.selector_value(ev, epos)?;
                let label = self.target_label(call, tpos);
                let at = ops::BlendPos {
                    edges: epos,
                    size: spos,
                };
                Value::Shape(ops::blend(s, &label, &sel, size, name == "chamfer", at)?)
            }
            "bore" => self.bore(&mut b)?,
            "on" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let (fv, fpos) = b.require("face")?;
                let (part, sel) = self.part_selector(fv, fpos, "on")?;
                let face = ops::axis_face(&part.1, &part.0, &sel).map_err(|e| e.at(fpos))?;
                Value::Shape(ops::on(s, face).map_err(|e| e.at(call.pos))?)
            }
            "align" => self.align(&mut b)?,
            "mirror" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let (av, apos) = b.require("axis")?;
                let k = self.world_axis(av, apos)?;
                let at = match b.take("at") {
                    Some((v, p)) => self.length(v, p)?,
                    None => 0.0,
                };
                let keep = self.opt_bool(&mut b, "keep")?.unwrap_or(true);
                Value::Shape(ops::mirror(s, k, at, keep).map_err(|e| e.at(call.pos))?)
            }
            "pattern_linear" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let n = self.count_arg(&mut b)?;
                let step = match self.opt_point3(&mut b, "by")? {
                    Some(d) => d,
                    None => {
                        let mut d = [0.0; 3];
                        for (i, k) in ["dx", "dy", "dz"].iter().enumerate() {
                            if let Some((v, p)) = b.take(k) {
                                d[i] = self.length(v, p)?;
                            }
                        }
                        d
                    }
                };
                Value::Shape(ops::pattern_linear(s, n, step).map_err(|e| e.at(call.pos))?)
            }
            "pattern_radial" => {
                let (t, tpos) = b.require("target")?;
                let s = self.shape(t, tpos)?;
                let n = self.count_arg(&mut b)?;
                let axis = match b.take("axis") {
                    Some((v, p)) => self.axis(v, p)?,
                    None => [0.0, 0.0, 1.0],
                };
                let about = self.opt_point3(&mut b, "about")?.unwrap_or([0.0; 3]);
                let angle = match b.take("angle") {
                    Some((v, p)) => self.angle(v, p)?,
                    None => 360.0,
                };
                if !(angle.abs() > 1e-9 && angle.abs() <= 360.0) {
                    return Err(bad(
                        call.pos,
                        format!("pattern_radial angle {angle} deg is outside (0, 360]"),
                        usage("pattern_radial"),
                    ));
                }
                Value::Shape(
                    ops::pattern_radial(s, n, about, axis, angle).map_err(|e| e.at(call.pos))?,
                )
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
        let mut prov = s.prov.clone();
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
            prov = Prov::boolean(
                &prov,
                &tool_prov("holes", [c[0], c[1], z0], r, h),
                BoolKind::Cut,
            );
        }
        Ok(extend_shape(s, body, "holes", prov))
    }

    fn bore(&mut self, b: &mut Bound<'_>) -> Result<Value, ModelError> {
        let call_pos = b.call.pos;
        let (t, tpos) = b.require("target")?;
        let s = self.shape(t, tpos)?;
        let r = self.radius_arg(b)?;
        let depth = match b.take("depth") {
            Some((v, p)) => Some(self.positive_length(v, p, "depth")?),
            None => None,
        };
        let through = self.opt_bool(b, "through")?.unwrap_or(depth.is_none());
        if through == depth.is_some() {
            return Err(bad(
                call_pos,
                "give either `through=true` or `depth`",
                usage("bore"),
            ));
        }
        let feature = match b.take("feature") {
            Some((Value::Str(n), _)) => Some(n),
            Some((other, p)) => {
                return Err(bad(
                    p,
                    format!(
                        "`feature` must be a name string, not a {}",
                        other.type_name()
                    ),
                    usage("bore"),
                ));
            }
            None => None,
        };
        let label = self.target_label(b.call, tpos);
        Ok(Value::Shape(
            ops::bore(s, &label, r, depth, feature.as_deref()).map_err(|e| e.at(call_pos))?,
        ))
    }

    fn align(&mut self, b: &mut Bound<'_>) -> Result<Value, ModelError> {
        let call_pos = b.call.pos;
        let (t, tpos) = b.require("target")?;
        let s = self.shape(t, tpos)?;
        let (av, apos) = b.require("axis")?;
        let k = self.world_axis(av, apos)?;
        let mode = self.anchor_arg(b, "mode")?.unwrap_or(Anchor::Center);
        let to = self.anchor_arg(b, "to")?.unwrap_or(mode);
        let (rv, rpos) = b.require("ref")?;
        let range = match rv {
            Value::Sel(e) => match &e.kind {
                ExprKind::Num { .. } | ExprKind::Neg(_) | ExprKind::Bin { .. } => {
                    let v = self.eval(&e)?;
                    let c = self.length(v, rpos)?;
                    (c, c)
                }
                ExprKind::Ident(n) if self.state.parts.contains_key(n) => {
                    let p = &self.state.parts[n];
                    (p.summary.bbox_min[k], p.summary.bbox_max[k])
                }
                ExprKind::Ident(n) if self.state.vars.contains_key(n) => {
                    let v = self.eval(&e)?;
                    let c = self.length(v, rpos).map_err(|_| {
                        bad(
                            rpos,
                            format!("`{n}` is not a part or a length"),
                            usage("align"),
                        )
                    })?;
                    (c, c)
                }
                _ => {
                    let (part, sel) = self.part_selector(Value::Sel(e), rpos, "align")?;
                    ops::face_range(&part.1, &part.0, &sel, k).map_err(|e| e.at(rpos))?
                }
            },
            other => {
                return Err(bad(
                    rpos,
                    format!(
                        "align ref must be a part, part.face or number, not a {}",
                        other.type_name()
                    ),
                    usage("align"),
                ));
            }
        };
        Ok(Value::Shape(
            ops::align(s, k, mode, range, to).map_err(|e| e.at(call_pos))?,
        ))
    }

    fn anchor_arg(&self, b: &mut Bound<'_>, k: &str) -> Result<Option<Anchor>, ModelError> {
        match b.take(k) {
            None => Ok(None),
            Some((Value::Str(s), p)) => Anchor::parse(&s).map(Some).ok_or_else(|| {
                bad(
                    p,
                    format!("`{k}` must be min, center or max"),
                    usage("align"),
                )
            }),
            Some((other, p)) => Err(bad(
                p,
                format!(
                    "`{k}` must be min, center or max, not a {}",
                    other.type_name()
                ),
                usage("align"),
            )),
        }
    }

    fn opt_bool(&self, b: &mut Bound<'_>, k: &str) -> Result<Option<bool>, ModelError> {
        match b.take(k) {
            None => Ok(None),
            Some((Value::Bool(x), _)) => Ok(Some(x)),
            Some((other, p)) => Err(bad(
                p,
                format!("`{k}` must be true or false, not a {}", other.type_name()),
                usage(&b.call.name),
            )),
        }
    }

    fn count_arg(&self, b: &mut Bound<'_>) -> Result<usize, ModelError> {
        let (v, p) = b.require("n")?;
        match v {
            Value::Num(Quantity { v, dim: Dim::Plain })
                if v.fract() == 0.0 && v >= 0.0 && v <= ops::MAX_PATTERN as f64 =>
            {
                Ok(v as usize)
            }
            other => Err(bad(
                p,
                format!(
                    "`n` must be a whole count 2..={}, got {}",
                    ops::MAX_PATTERN,
                    match other {
                        Value::Num(q) => fmt_num(q.v),
                        o => o.type_name().to_string(),
                    }
                ),
                usage(&b.call.name),
            )),
        }
    }

    /// `x`, `y` or `z` as an axis index.
    fn world_axis(&self, v: Value, pos: Pos) -> Result<usize, ModelError> {
        match v {
            Value::Str(s) if s == "x" => Ok(0),
            Value::Str(s) if s == "y" => Ok(1),
            Value::Str(s) if s == "z" => Ok(2),
            _ => Err(bad(pos, "axis must be x, y or z", "e.g. mirror(x, at=40)")),
        }
    }

    /// Name used for the operated part in selector errors.
    fn target_label(&self, call: &Call, tpos: Pos) -> String {
        let _ = tpos;
        call.args
            .iter()
            .find_map(|a| match (&a.key, &a.value.kind) {
                (Some((k, _)), ExprKind::Ident(n)) if k == "target" => Some(n.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "the piped part".to_string())
    }

    fn selector_value(&mut self, v: Value, pos: Pos) -> Result<Sel, ModelError> {
        match v {
            Value::Sel(e) => self.selector(&e),
            other => Err(bad(
                pos,
                format!("expected a selector, got a {}", other.type_name()),
                "e.g. edges=vertical or edges=top.outer_rim",
            )),
        }
    }

    /// `part.face_selector` (or a bare part name, meaning all its faces) for placement ops.
    fn part_selector(
        &mut self,
        v: Value,
        pos: Pos,
        op: &str,
    ) -> Result<((String, Shape), Sel), ModelError> {
        let sel = self.selector_value(v, pos)?;
        let (part, rest) = sel.split_part();
        let Some(part) = part else {
            return Err(bad(
                pos,
                format!("{op}() needs a face of another part"),
                format!("name the part first, e.g. {op}(base.top)"),
            ));
        };
        let p = &self.state.parts[&part];
        let shape = Shape {
            body: p.body.clone(),
            history: Vec::new(),
            added: Vec::new(),
            prov: p.prov.clone(),
        };
        let rest = rest.unwrap_or_else(|| Sel::Word("faces".into()));
        Ok(((part, shape), rest))
    }

    /// Converts a selector expression into a [`Sel`].
    pub fn selector(&mut self, e: &Expr) -> Result<Sel, ModelError> {
        if self.depth >= MAX_EVAL_DEPTH {
            return Err(bad(
                e.pos,
                "selector nested too deeply",
                "simplify the selector",
            ));
        }
        self.depth += 1;
        let r = self.selector_inner(e);
        self.depth -= 1;
        r.map_err(|err| err.at(e.pos))
    }

    fn selector_inner(&mut self, e: &Expr) -> Result<Sel, ModelError> {
        let b2 = |a: Sel, b: Sel| (Box::new(a), Box::new(b));
        match &e.kind {
            ExprKind::Ident(w) => self.selector_word(w, e.pos),
            ExprKind::Str(text) => {
                let stmts = crate::dsl::parse(&format!("sel_ = {text}")).map_err(|mut err| {
                    err.pos = Some(e.pos);
                    err
                })?;
                match stmts.as_slice() {
                    [
                        Stmt {
                            kind: StmtKind::Assign { expr, .. },
                            ..
                        },
                    ] => {
                        let inner = expr.clone();
                        self.selector(&inner)
                    }
                    _ => Err(bad(
                        e.pos,
                        "selector string must hold one selector",
                        "e.g. \"top.outer_rim\"",
                    )),
                }
            }
            ExprKind::Call(c) => self.selector_call(c),
            ExprKind::Member { lhs, call } => {
                let a = self.selector(lhs)?;
                let b = self.selector_call(call)?;
                let (a, b) = b2(a, b);
                Ok(Sel::Chain(a, b))
            }
            ExprKind::Pipe { lhs, call } => {
                let a = self.selector(lhs)?;
                let b = self.selector_call(call)?;
                let (a, b) = b2(a, b);
                Ok(Sel::Or(a, b))
            }
            ExprKind::Bin { op, lhs, rhs } => {
                let a = self.selector(lhs)?;
                let b = self.selector(rhs)?;
                let (a, b) = b2(a, b);
                match op {
                    BinOp::And => Ok(Sel::And(a, b)),
                    BinOp::Or | BinOp::Add => Ok(Sel::Or(a, b)),
                    BinOp::Sub => Ok(Sel::Minus(a, b)),
                    _ => Err(bad(
                        e.pos,
                        "`*` and `/` do not combine selectors",
                        "use & | + - !",
                    )),
                }
            }
            ExprKind::Not(inner) => Ok(Sel::Not(Box::new(self.selector(inner)?))),
            _ => Err(bad(
                e.pos,
                "expected a selector",
                "e.g. vertical, top.outer_rim, feature(\"boss\").base_junction, near(10, 0, 5)",
            )),
        }
    }

    fn selector_word(&self, w: &str, pos: Pos) -> Result<Sel, ModelError> {
        if FACE_WORDS.contains(&w) || EDGE_WORDS.contains(&w) || w == "all" {
            return Ok(Sel::Word(w.to_string()));
        }
        if self.state.parts.contains_key(w) {
            return Ok(Sel::Part(w.to_string()));
        }
        let vocab = FACE_WORDS
            .iter()
            .chain(EDGE_WORDS)
            .copied()
            .chain(self.state.parts.keys().map(String::as_str));
        let hint = match nearest(w, vocab) {
            Some(n) => format!("did you mean `{n}`? see inspect topic=selectors"),
            None => "see inspect topic=selectors for the vocabulary".to_string(),
        };
        Err(
            ModelError::new(ErrorCode::UnknownName, format!("unknown selector `{w}`"))
                .at(pos)
                .with_hint(hint),
        )
    }

    fn selector_call(&mut self, c: &Call) -> Result<Sel, ModelError> {
        let name = c.name.as_str();
        let positional: Vec<&Expr> = c
            .args
            .iter()
            .filter(|a| a.key.is_none())
            .map(|a| &a.value)
            .collect();
        let keyed = |k: &str| {
            c.args
                .iter()
                .find(|a| a.key.as_ref().is_some_and(|(n, _)| n == k))
                .map(|a| &a.value)
        };
        let unknown_key = c.args.iter().find_map(|a| {
            let (k, p) = a.key.as_ref()?;
            let ok = match name {
                "near" => k == "tol",
                "radius" | "diameter" | "area" | "length" => k == "min" || k == "max",
                _ => false,
            };
            (!ok).then(|| (k.clone(), *p))
        });
        if let Some((k, p)) = unknown_key {
            return Err(ModelError::new(
                ErrorCode::UnknownKey,
                format!("{name}() has no key `{k}`"),
            )
            .at(p)
            .with_hint("see inspect topic=selectors"));
        }
        match name {
            "feature" => match positional.as_slice() {
                [arg] => match &arg.kind {
                    ExprKind::Ident(n) | ExprKind::Str(n) => Ok(Sel::Feature(n.clone())),
                    _ => Err(bad(
                        arg.pos,
                        "feature() takes a feature name",
                        "e.g. feature(\"boss\")",
                    )),
                },
                _ => Err(bad(
                    c.pos,
                    "feature() takes one name",
                    "e.g. feature(\"boss\")",
                )),
            },
            "near" => {
                let coords: Vec<Expr> = match positional.as_slice() {
                    [one] => match &one.kind {
                        ExprKind::Tuple(items) => items.clone(),
                        _ => vec![(*one).clone()],
                    },
                    many => many.iter().map(|x| (*x).clone()).collect(),
                };
                if coords.len() != 3 {
                    return Err(bad(
                        c.pos,
                        "near() needs x, y, z",
                        "e.g. near(40, 0, 8, tol=2)",
                    ));
                }
                let mut p = [0.0; 3];
                for (o, x) in p.iter_mut().zip(&coords) {
                    let v = self.eval(x)?;
                    *o = self.length(v, x.pos)?;
                }
                let tol = match keyed("tol") {
                    Some(x) => {
                        let v = self.eval(x)?;
                        Some(self.positive_length(v, x.pos, "tol")?)
                    }
                    None => None,
                };
                Ok(Sel::Near { p, tol })
            }
            "radius" | "diameter" | "area" | "length" => {
                let m = Measure::parse(name).unwrap_or(Measure::Radius);
                let mut val = |x: &Expr| -> Result<f64, ModelError> {
                    let v = self.eval(x)?;
                    if m == Measure::Area {
                        match v {
                            Value::Num(Quantity { v, dim: Dim::Plain }) if v.is_finite() => Ok(v),
                            _ => Err(bad(
                                x.pos,
                                "area() takes plain mm^2 numbers",
                                "e.g. area(min=100)",
                            )),
                        }
                    } else {
                        self.length(v, x.pos)
                    }
                };
                let (min, max) = match (positional.as_slice(), keyed("min"), keyed("max")) {
                    ([x], None, None) => {
                        let v = val(x)?;
                        (v, v)
                    }
                    ([], lo, hi) if lo.is_some() || hi.is_some() => (
                        lo.map(&mut val).transpose()?.unwrap_or(0.0),
                        hi.map(&mut val).transpose()?.unwrap_or(f64::INFINITY),
                    ),
                    _ => {
                        return Err(bad(
                            c.pos,
                            format!("{name}() takes one value or min=/max="),
                            format!("e.g. {name}(5) or {name}(min=2, max=6)"),
                        ));
                    }
                };
                Ok(Sel::Measure { m, min, max })
            }
            "and" | "or" => {
                if positional.len() < 2 {
                    return Err(bad(
                        c.pos,
                        format!("{name}() needs two or more selectors"),
                        "e.g. and(top, planar)",
                    ));
                }
                let mut acc = self.selector(positional[0])?;
                for x in &positional[1..] {
                    let next = self.selector(x)?;
                    acc = if name == "and" {
                        Sel::And(Box::new(acc), Box::new(next))
                    } else {
                        Sel::Or(Box::new(acc), Box::new(next))
                    };
                }
                Ok(acc)
            }
            "not" => match positional.as_slice() {
                [x] => Ok(Sel::Not(Box::new(self.selector(x)?))),
                _ => Err(bad(c.pos, "not() takes one selector", "e.g. not(sharp)")),
            },
            _ if c.args.is_empty() => self.selector_word(name, c.pos),
            _ => Err(ModelError::new(
                ErrorCode::UnknownFunction,
                format!("unknown selector function `{name}`"),
            )
            .at(c.pos)
            .with_hint(
                "selector functions: feature, near, radius, diameter, area, length, and, or, not",
            )),
        }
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
                format!("give `{what}` a positive size of at least 0.0001 mm"),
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

const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn new_shape(body: Body, op: &str, prov: Prov) -> Value {
    Value::Shape(Shape {
        body,
        history: vec![op.to_string()],
        added: vec![op.to_string()],
        prov,
    })
}

fn extend_shape(s: Shape, body: Body, op: &str, prov: Prov) -> Value {
    let mut history = s.history;
    history.push(op.to_string());
    let mut added = s.added;
    added.push(op.to_string());
    Value::Shape(Shape {
        body,
        history,
        added,
        prov,
    })
}

/// Provenance of a Z-axis cylinder tool named after `op` (holes).
fn tool_prov(op: &'static str, base: [f64; 3], r: f64, h: f64) -> Prov {
    let axis = [0.0, 0.0, 1.0];
    Prov {
        recipe: Some(std::rc::Rc::new(Recipe::Cyl { base, axis, r, h })),
        feats: vec![FeatureRec {
            name: op.to_string(),
            op,
            role: Role::Add,
            geom: FeatGeom::Cyl { base, axis, r, h },
            named: true,
        }],
    }
}

/// Parses a selector string against `state` (used by `inspect what=select`).
pub fn parse_selector(state: &State, text: &str) -> Result<Sel, ModelError> {
    let stmts = crate::dsl::parse(&format!("sel_ = {text}"))?;
    let [
        Stmt {
            kind: StmtKind::Assign { expr, .. },
            ..
        },
    ] = stmts.as_slice()
    else {
        return Err(
            ModelError::new(ErrorCode::BadArgument, "selector must be one expression")
                .with_hint("e.g. selector: \"top.outer_rim\""),
        );
    };
    let mut scratch = state.clone();
    let mut ev = Evaluator::new(&mut scratch, BrepBackend::Faceted);
    ev.selector(expr)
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
    // Below 0.01 mm three decimals would hide the value; keep three significant digits.
    if v != 0.0 && v.is_finite() && v.abs() < 0.01 {
        let decimals = (2 - v.abs().log10().floor() as i32).clamp(3, 15) as usize;
        let t = format!("{v:.decimals$}");
        return t.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    let r = (v * 1000.0).round() / 1000.0;
    let r = if r == 0.0 { 0.0 } else { r };
    format!("{r}")
}
