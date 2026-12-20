//! Semantic selectors: name faces and edges by meaning, never by raw index.
//!
//! A selector is an expression over a vocabulary of words (`top`, `vertical`, `outer_rim`...),
//! functions (`feature("boss")`, `near(x,y,z)`, `radius(5)`, `area(min=10)`...), dotted
//! refinement (`top.outer_rim`, `feature("boss").base_junction`, `base.top`) and combinators
//! (`a & b`, `a | b`, `a + b`, `a - b`, `!a`, or `and(a,b)`, `or(a,b)`, `not(a)`).
//!
//! Resolution is deterministic (results are sorted by rounded centroid z, y, x, then size, then
//! kernel id) and fails closed: an empty result is an error that names the selector and lists
//! the selectors that do match something on the part.

pub mod parametric;
pub mod topo;

use std::collections::BTreeSet;
use std::fmt;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use brep_kernel::brep::TopoRole;

use crate::diff::num;
use crate::error::{ErrorCode, ModelError};
use crate::prov::{FeatureRec, V3, dist, dot, sub};
use topo::{Curve, Surf, TFace, Topo};

/// Face words.
pub const FACE_WORDS: &[&str] = &[
    "top",
    "bottom",
    "front",
    "back",
    "left",
    "right",
    "sides",
    "planar",
    "cylindrical",
    "conical",
    "spherical",
    "toroidal",
    "curved",
    "bore",
    "holes",
    "boss",
    "fillet_faces",
    "chamfer_faces",
    "outer",
    "inner",
    "faces",
];

/// Edge words.
pub const EDGE_WORDS: &[&str] = &[
    "vertical",
    "horizontal",
    "sharp",
    "smooth",
    "straight",
    "circular",
    "edges",
    "rim",
    "outer_rim",
    "inner_rim",
    "top_rim",
    "bottom_rim",
    "junction",
    "base_junction",
];

/// Selector functions.
pub const SELECTOR_FUNCS: &[&str] = &[
    "all", "feature", "near", "radius", "diameter", "area", "length", "and", "or", "not",
];

/// Default `near(...)` search radius (mm).
pub const NEAR_TOL_MM: f64 = 1.0;

/// `near(...)` semantics shared by selection and blending: the elements of `base` closest to the
/// point (ties within 1e-6 mm), provided the closest one lies within `tol`.
pub fn nearest_within(
    base: impl IntoIterator<Item = usize>,
    d: impl Fn(usize) -> f64,
    tol: f64,
) -> BTreeSet<usize> {
    let scored: Vec<(usize, f64)> = base.into_iter().map(|i| (i, d(i))).collect();
    let best = scored.iter().map(|x| x.1).fold(f64::INFINITY, f64::min);
    if best <= tol {
        scored
            .into_iter()
            .filter(|x| x.1 <= best + 1e-6)
            .map(|x| x.0)
            .collect()
    } else {
        BTreeSet::new()
    }
}
/// Most items a dry run lists.
pub const MAX_LISTED: usize = 24;

/// Face or edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Face,
    Edge,
}

impl Kind {
    pub fn plural(self) -> &'static str {
        match self {
            Self::Face => "faces",
            Self::Edge => "edges",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    Radius,
    Diameter,
    Area,
    Length,
}

impl Measure {
    pub fn name(self) -> &'static str {
        match self {
            Self::Radius => "radius",
            Self::Diameter => "diameter",
            Self::Area => "area",
            Self::Length => "length",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "radius" => Some(Self::Radius),
            "diameter" => Some(Self::Diameter),
            "area" => Some(Self::Area),
            "length" => Some(Self::Length),
            _ => None,
        }
    }
}

/// Selector expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Sel {
    Word(String),
    /// A part name at the root of a chain (`base.top`); only placement ops accept it.
    Part(String),
    Feature(String),
    Near {
        p: V3,
        tol: Option<f64>,
    },
    Measure {
        m: Measure,
        min: f64,
        max: f64,
    },
    Chain(Box<Sel>, Box<Sel>),
    And(Box<Sel>, Box<Sel>),
    Or(Box<Sel>, Box<Sel>),
    Minus(Box<Sel>, Box<Sel>),
    Not(Box<Sel>),
}

fn fnum(v: f64) -> String {
    crate::eval::fmt_num(v)
}

impl fmt::Display for Sel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Word(w) | Self::Part(w) => write!(f, "{w}"),
            Self::Feature(n) => write!(f, "feature(\"{n}\")"),
            Self::Near { p, tol } => {
                write!(f, "near({}, {}, {}", fnum(p[0]), fnum(p[1]), fnum(p[2]))?;
                if let Some(t) = tol {
                    write!(f, ", tol={}", fnum(*t))?;
                }
                write!(f, ")")
            }
            Self::Measure { m, min, max } => {
                if min == max {
                    write!(f, "{}({})", m.name(), fnum(*min))
                } else if max.is_infinite() {
                    write!(f, "{}(min={})", m.name(), fnum(*min))
                } else if *min <= 0.0 {
                    write!(f, "{}(max={})", m.name(), fnum(*max))
                } else {
                    write!(f, "{}(min={}, max={})", m.name(), fnum(*min), fnum(*max))
                }
            }
            Self::Chain(a, b) => write!(f, "{a}.{b}"),
            Self::And(a, b) => write!(f, "({a} & {b})"),
            Self::Or(a, b) => write!(f, "({a} | {b})"),
            Self::Minus(a, b) => write!(f, "({a} - {b})"),
            Self::Not(a) => write!(f, "!{a}"),
        }
    }
}

impl Sel {
    /// Splits a leading part reference: `base.top.outer_rim` -> (`base`, `top.outer_rim`).
    pub fn split_part(&self) -> (Option<String>, Option<Sel>) {
        match self {
            Self::Part(p) => (Some(p.clone()), None),
            Self::Chain(a, b) => match a.split_part() {
                (Some(p), None) => (Some(p), Some((**b).clone())),
                (Some(p), Some(rest)) => (Some(p), Some(Self::Chain(Box::new(rest), b.clone()))),
                _ => (None, Some(self.clone())),
            },
            _ => (None, Some(self.clone())),
        }
    }

    fn contains_part(&self) -> bool {
        match self {
            Self::Part(_) => true,
            Self::Chain(a, b) | Self::And(a, b) | Self::Or(a, b) | Self::Minus(a, b) => {
                a.contains_part() || b.contains_part()
            }
            Self::Not(a) => a.contains_part(),
            _ => false,
        }
    }
}

/// A resolved, canonically ordered selection (indices into [`Topo::faces`] or [`Topo::edges`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub kind: Kind,
    pub ids: Vec<usize>,
}

#[derive(Debug, Clone)]
enum Set {
    Faces(BTreeSet<usize>),
    Edges(BTreeSet<usize>),
}

impl Set {
    fn kind(&self) -> Kind {
        match self {
            Self::Faces(_) => Kind::Face,
            Self::Edges(_) => Kind::Edge,
        }
    }

    fn ids(&self) -> &BTreeSet<usize> {
        match self {
            Self::Faces(s) | Self::Edges(s) => s,
        }
    }
}

#[derive(Debug, Clone)]
struct Scoped {
    set: Set,
    /// Reference "up" direction for `base_junction` (feature axis or +Z).
    up: V3,
}

const Z: V3 = [0.0, 0.0, 1.0];

fn serr(msg: impl Into<String>, hint: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::BadArgument, msg).with_hint(hint)
}

/// Faces that look like fillets: tori, partial cylinders, or fillet-attributed faces.
pub fn is_fillet(f: &TFace) -> bool {
    matches!(f.surf, Surf::Torus { .. })
        || (matches!(f.surf, Surf::Cyl { .. }) && f.partial)
        || matches!(f.attr, Some(a) if matches!(a.role, TopoRole::FilletCyl(_)))
}

/// Oblique planar faces or chamfer-attributed faces.
pub fn is_chamfer(f: &TFace) -> bool {
    let oblique = match f.surf {
        Surf::Plane { n, .. } => n.iter().filter(|c| c.abs() > 1e-6).count() > 1,
        _ => false,
    };
    oblique || matches!(f.attr, Some(a) if matches!(a.role, TopoRole::ChamferBevel(_)))
}

/// Internal full cylinders (holes and bores).
pub fn is_bore(f: &TFace) -> bool {
    matches!(f.surf, Surf::Cyl { internal: true, .. }) && !is_fillet(f)
}

/// External cylinders that do not form the part's outer silhouette.
pub fn is_boss(t: &Topo, f: &TFace) -> bool {
    let Surf::Cyl {
        axis,
        internal: false,
        ..
    } = f.surf
    else {
        return false;
    };
    if is_fillet(f) {
        return false;
    }
    let tol = t.tol() * 10.0;
    // On the silhouette when it reaches both bbox sides on every axis across the cylinder.
    let silhouette = (0..3)
        .filter(|k| axis[*k].abs() < 0.5)
        .all(|k| (f.bmin[k] - t.bmin[k]).abs() <= tol && (f.bmax[k] - t.bmax[k]).abs() <= tol);
    !silhouette
}

fn q(v: f64) -> i64 {
    (v * 1e6).round() as i64
}

/// Canonical sort key: rounded centroid z, y, x, then size, then kernel id.
fn face_key(f: &TFace) -> (i64, i64, i64, i64, u32) {
    (
        q(f.center[2]),
        q(f.center[1]),
        q(f.center[0]),
        q(f.area),
        f.id,
    )
}

fn edge_key(e: &topo::TEdge) -> (i64, i64, i64, i64, u32) {
    let p = e.anchor();
    (q(p[2]), q(p[1]), q(p[0]), q(e.len), e.id)
}

/// Resolves selectors against one body's topology.
pub struct Resolver<'a> {
    pub topo: &'a Topo,
    pub feats: &'a [FeatureRec],
    pub part: &'a str,
}

fn dir_of(word: &str) -> Option<(usize, f64)> {
    match word {
        "top" => Some((2, 1.0)),
        "bottom" => Some((2, -1.0)),
        "front" => Some((1, -1.0)),
        "back" => Some((1, 1.0)),
        "left" => Some((0, -1.0)),
        "right" => Some((0, 1.0)),
        _ => None,
    }
}

impl Resolver<'_> {
    fn all(&self, kind: Kind) -> BTreeSet<usize> {
        match kind {
            Kind::Face => (0..self.topo.faces.len()).collect(),
            Kind::Edge => (0..self.topo.edges.len()).collect(),
        }
    }

    fn tol(&self) -> f64 {
        self.topo.tol() * 10.0
    }

    /// Edges adjacent to any face of `faces`.
    fn edges_of(&self, faces: &BTreeSet<usize>) -> BTreeSet<usize> {
        self.topo
            .edges
            .iter()
            .enumerate()
            .filter(|(_, e)| e.faces.iter().any(|f| faces.contains(f)))
            .map(|(i, _)| i)
            .collect()
    }

    /// Boundary of a face set: edges with exactly one adjacent face inside it.
    fn rim(&self, faces: &BTreeSet<usize>) -> BTreeSet<usize> {
        self.topo
            .edges
            .iter()
            .enumerate()
            .filter(|(_, e)| e.faces.iter().filter(|f| faces.contains(f)).count() == 1)
            .map(|(i, _)| i)
            .collect()
    }

    /// Rim edges on the outer boundary loop of their (planar) face.
    fn outer_rim(&self, faces: &BTreeSet<usize>) -> BTreeSet<usize> {
        let rim = self.rim(faces);
        let mut out = BTreeSet::new();
        for &f in faces {
            let fe: Vec<usize> = self.topo.face_edges(f);
            if !matches!(self.topo.faces[f].surf, Surf::Plane { .. }) {
                out.extend(fe.iter().filter(|e| rim.contains(e)));
                continue;
            }
            let loops = self.loops(&fe);
            // The outer loop has the largest bounding box.
            let outer = loops.iter().max_by(|a, b| {
                let da = self.loop_extent(a);
                let db = self.loop_extent(b);
                da.total_cmp(&db).then_with(|| b.cmp(a))
            });
            if let Some(l) = outer {
                out.extend(l.iter().filter(|e| rim.contains(e)));
            }
        }
        out
    }

    fn loop_extent(&self, edges: &[usize]) -> f64 {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for &e in edges {
            for p in &self.topo.edges[e].pts {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
        dist(lo, hi)
    }

    /// Connected components of `edges` by shared endpoints.
    fn loops(&self, edges: &[usize]) -> Vec<Vec<usize>> {
        let key = |p: V3| (q(p[0] * 1e-2), q(p[1] * 1e-2), q(p[2] * 1e-2));
        let mut parent: Vec<usize> = (0..edges.len()).collect();
        fn find(p: &mut [usize], i: usize) -> usize {
            let mut r = i;
            while p[r] != r {
                r = p[r];
            }
            let mut c = i;
            while p[c] != r {
                let n = p[c];
                p[c] = r;
                c = n;
            }
            r
        }
        let mut owner: std::collections::BTreeMap<(i64, i64, i64), usize> =
            std::collections::BTreeMap::new();
        for (i, &e) in edges.iter().enumerate() {
            let pts = &self.topo.edges[e].pts;
            let (Some(&first), Some(&last)) = (pts.first(), pts.last()) else {
                continue;
            };
            let ends = [first, last];
            for p in ends {
                match owner.get(&key(p)) {
                    Some(&j) => {
                        let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                        if a != b {
                            parent[a.max(b)] = a.min(b);
                        }
                    }
                    None => {
                        owner.insert(key(p), i);
                    }
                }
            }
        }
        let mut groups: std::collections::BTreeMap<usize, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (i, &e) in edges.iter().enumerate() {
            let r = find(&mut parent, i);
            groups.entry(r).or_default().push(e);
        }
        groups.into_values().collect()
    }

    fn word(&self, w: &str, ctx: Option<&Scoped>, want: Kind) -> Result<Scoped, ModelError> {
        let up = ctx.map_or(Z, |c| c.up);
        let ctx_faces = |name: &str| -> Result<BTreeSet<usize>, ModelError> {
            match ctx.map(|c| &c.set) {
                None => Ok(self.all(Kind::Face)),
                Some(Set::Faces(f)) => Ok(f.clone()),
                Some(Set::Edges(_)) => Err(serr(
                    format!("`{name}` selects faces and cannot refine an edge selection"),
                    "put face selectors first, e.g. `top.outer_rim`",
                )),
            }
        };
        let ctx_edges = || -> BTreeSet<usize> {
            match ctx.map(|c| &c.set) {
                None => self.all(Kind::Edge),
                Some(Set::Faces(f)) => self.edges_of(f),
                Some(Set::Edges(e)) => e.clone(),
            }
        };
        let need_faces = |name: &str| -> Result<BTreeSet<usize>, ModelError> {
            match ctx.map(|c| &c.set) {
                Some(Set::Faces(f)) => Ok(f.clone()),
                _ => Err(serr(
                    format!("`{name}` needs a face selection before it"),
                    format!("e.g. `top.{name}` or `feature(\"boss\").{name}`"),
                )),
            }
        };
        let faces = |pred: &dyn Fn(&TFace) -> bool, base: BTreeSet<usize>| -> Scoped {
            Scoped {
                set: Set::Faces(
                    base.into_iter()
                        .filter(|i| pred(&self.topo.faces[*i]))
                        .collect(),
                ),
                up,
            }
        };
        let edges = |pred: &dyn Fn(&topo::TEdge) -> bool, base: BTreeSet<usize>| -> Scoped {
            Scoped {
                set: Set::Edges(
                    base.into_iter()
                        .filter(|i| pred(&self.topo.edges[*i]))
                        .collect(),
                ),
                up,
            }
        };
        if let Some((k, s)) = dir_of(w) {
            let base = ctx_faces(w)?;
            let extreme = base
                .iter()
                .map(|i| {
                    let f = &self.topo.faces[*i];
                    if s > 0.0 { f.bmax[k] } else { -f.bmin[k] }
                })
                .fold(f64::NEG_INFINITY, f64::max);
            let tol = self.tol();
            return Ok(faces(
                &|f| match f.surf {
                    Surf::Plane { n, d } => n[k] * s >= 1.0 - 1e-6 && (d - extreme).abs() <= tol,
                    _ => false,
                },
                base,
            ));
        }
        let t = self.topo;
        Ok(match w {
            "sides" => faces(
                &|f| match f.surf {
                    Surf::Plane { n, .. } => n[2].abs() <= 1e-6,
                    Surf::Cyl { axis, internal, .. } | Surf::Cone { axis, internal, .. } => {
                        !internal && axis[2].abs() >= 1.0 - 1e-6 && !is_fillet(f)
                    }
                    _ => false,
                },
                ctx_faces(w)?,
            ),
            "planar" => faces(&|f| matches!(f.surf, Surf::Plane { .. }), ctx_faces(w)?),
            "cylindrical" => faces(&|f| matches!(f.surf, Surf::Cyl { .. }), ctx_faces(w)?),
            "conical" => faces(&|f| matches!(f.surf, Surf::Cone { .. }), ctx_faces(w)?),
            "spherical" => faces(&|f| matches!(f.surf, Surf::Sphere { .. }), ctx_faces(w)?),
            "toroidal" => faces(&|f| matches!(f.surf, Surf::Torus { .. }), ctx_faces(w)?),
            "curved" => faces(&|f| !matches!(f.surf, Surf::Plane { .. }), ctx_faces(w)?),
            "bore" | "holes" => faces(&is_bore, ctx_faces(w)?),
            "boss" => faces(&|f| is_boss(t, f), ctx_faces(w)?),
            "fillet_faces" => faces(&is_fillet, ctx_faces(w)?),
            "chamfer_faces" => faces(&is_chamfer, ctx_faces(w)?),
            "outer" => faces(&|f| !f.surf.internal(), ctx_faces(w)?),
            "inner" => faces(&|f| f.surf.internal(), ctx_faces(w)?),
            "faces" => match ctx.map(|c| &c.set) {
                Some(Set::Edges(e)) => Scoped {
                    set: Set::Faces(
                        e.iter()
                            .flat_map(|i| t.edges[*i].faces.iter().copied())
                            .collect(),
                    ),
                    up,
                },
                _ => faces(&|_| true, ctx_faces(w)?),
            },
            "all" => match ctx.map(|c| &c.set) {
                Some(s) => Scoped { set: s.clone(), up },
                None => Scoped {
                    set: match want {
                        Kind::Face => Set::Faces(self.all(Kind::Face)),
                        Kind::Edge => Set::Edges(self.all(Kind::Edge)),
                    },
                    up,
                },
            },
            "vertical" => edges(
                &|e| match e.curve {
                    Curve::Line { a, b } => {
                        crate::prov::unit(sub(b, a)).is_some_and(|d| d[2].abs() >= 1.0 - 1e-9)
                    }
                    _ => false,
                },
                ctx_edges(),
            ),
            "horizontal" => edges(
                &|e| {
                    e.pts
                        .first()
                        .is_some_and(|p0| e.pts.iter().all(|p| (p[2] - p0[2]).abs() <= 1e-6))
                },
                ctx_edges(),
            ),
            "sharp" => edges(
                &|e| e.bend().is_some_and(|b| b > 1f64.to_radians()),
                ctx_edges(),
            ),
            "smooth" => edges(
                &|e| e.bend().is_some_and(|b| b <= 1f64.to_radians()),
                ctx_edges(),
            ),
            "straight" => edges(&|e| matches!(e.curve, Curve::Line { .. }), ctx_edges()),
            "circular" => edges(&|e| matches!(e.curve, Curve::Circle { .. }), ctx_edges()),
            "edges" => Scoped {
                set: Set::Edges(ctx_edges()),
                up,
            },
            "rim" | "junction" => Scoped {
                set: Set::Edges(self.rim(&need_faces(w)?)),
                up,
            },
            "outer_rim" => Scoped {
                set: Set::Edges(self.outer_rim(&need_faces(w)?)),
                up,
            },
            "inner_rim" => {
                let f = need_faces(w)?;
                let outer = self.outer_rim(&f);
                Scoped {
                    set: Set::Edges(self.rim(&f).difference(&outer).copied().collect()),
                    up,
                }
            }
            "top_rim" | "bottom_rim" => {
                let side = self.word(&w[..w.len() - 4], ctx, Kind::Face)?;
                let Set::Faces(f) = side.set else {
                    unreachable!("top/bottom select faces")
                };
                Scoped {
                    set: Set::Edges(self.rim(&f)),
                    up,
                }
            }
            "base_junction" => {
                let rim = self.rim(&need_faces(w)?);
                let level = |e: usize| {
                    t.edges[e]
                        .pts
                        .iter()
                        .map(|p| dot(*p, up))
                        .fold(f64::INFINITY, f64::min)
                };
                let low = rim.iter().map(|e| level(*e)).fold(f64::INFINITY, f64::min);
                let tol = self.tol();
                Scoped {
                    set: Set::Edges(
                        rim.into_iter()
                            .filter(|e| {
                                t.edges[*e]
                                    .pts
                                    .iter()
                                    .all(|p| (dot(*p, up) - low).abs() <= tol)
                            })
                            .collect(),
                    ),
                    up,
                }
            }
            other => return Err(self.unknown_word(other)),
        })
    }

    fn unknown_word(&self, w: &str) -> ModelError {
        let mut vocab: Vec<&str> = FACE_WORDS
            .iter()
            .chain(EDGE_WORDS)
            .chain(SELECTOR_FUNCS)
            .copied()
            .collect();
        vocab.sort_unstable();
        let hint = match crate::eval::nearest(w, vocab.iter().copied()) {
            Some(n) => format!("did you mean `{n}`? see inspect topic=selectors"),
            None => "see inspect topic=selectors for the vocabulary".to_string(),
        };
        ModelError::new(ErrorCode::UnknownName, format!("unknown selector `{w}`")).with_hint(hint)
    }

    fn feature_faces(&self, name: &str) -> Result<Scoped, ModelError> {
        let idx: Vec<usize> = self
            .feats
            .iter()
            .enumerate()
            .filter(|(_, f)| f.name == name)
            .map(|(i, _)| i)
            .collect();
        if idx.is_empty() {
            let names = feature_names(self.feats);
            let hint = match crate::eval::nearest(name, names.iter().map(String::as_str)) {
                Some(n) => format!("did you mean feature(\"{n}\")?"),
                None if names.is_empty() => "this part has no named features".to_string(),
                None => format!("features of `{}`: {}", self.part, names.join(", ")),
            };
            return Err(ModelError::new(
                ErrorCode::UnknownName,
                format!("`{}` has no feature `{name}`", self.part),
            )
            .with_hint(hint));
        }
        let up = idx
            .iter()
            .rev()
            .find_map(|i| self.feats[*i].geom.up())
            .unwrap_or(Z);
        let set = self
            .topo
            .faces
            .iter()
            .enumerate()
            .filter(|(_, f)| f.attr.is_some_and(|a| idx.contains(&a.feat)))
            .map(|(i, _)| i)
            .collect();
        Ok(Scoped {
            set: Set::Faces(set),
            up,
        })
    }

    fn eval(&self, s: &Sel, ctx: Option<&Scoped>, want: Kind) -> Result<Scoped, ModelError> {
        let up = ctx.map_or(Z, |c| c.up);
        match s {
            Sel::Word(w) => self.word(w, ctx, want),
            Sel::Part(p) => Err(serr(
                format!("`{p}` names a part; selectors here apply to the operated part"),
                "drop the part name, e.g. `edges=top.outer_rim` (part names belong in on()/align())",
            )),
            Sel::Feature(n) => {
                let f = self.feature_faces(n)?;
                match ctx.map(|c| &c.set) {
                    Some(Set::Faces(c)) => Ok(Scoped {
                        set: Set::Faces(f.set.ids().intersection(c).copied().collect()),
                        up: f.up,
                    }),
                    Some(Set::Edges(_)) => Err(serr(
                        "feature(...) selects faces and cannot refine an edge selection",
                        "start with the feature: feature(\"boss\").base_junction",
                    )),
                    None => Ok(f),
                }
            }
            Sel::Near { p, tol } => {
                let tol = tol.unwrap_or(NEAR_TOL_MM);
                let kind = ctx.map_or(want, |c| c.set.kind());
                let base = ctx.map_or_else(|| self.all(kind), |c| c.set.ids().clone());
                let d = |i: usize| match kind {
                    Kind::Edge => self.topo.edges[i].distance_to(*p),
                    Kind::Face => face_distance(&self.topo.faces[i], *p),
                };
                let ids = nearest_within(base, d, tol);
                Ok(Scoped {
                    set: match kind {
                        Kind::Face => Set::Faces(ids),
                        Kind::Edge => Set::Edges(ids),
                    },
                    up,
                })
            }
            Sel::Measure { m, min, max } => {
                let kind = match (m, ctx.map(|c| c.set.kind())) {
                    (Measure::Area, Some(Kind::Edge)) | (Measure::Length, Some(Kind::Face)) => {
                        return Err(serr(
                            format!("{}() does not apply to this selection", m.name()),
                            "area() filters faces, length() filters edges",
                        ));
                    }
                    (Measure::Area, _) => Kind::Face,
                    (Measure::Length, _) => Kind::Edge,
                    (_, Some(k)) => k,
                    (_, None) => want,
                };
                let base = ctx.map_or_else(|| self.all(kind), |c| c.set.ids().clone());
                let in_range = |v: f64| {
                    let slack = 1e-6_f64.max(v.abs() * 1e-6);
                    v >= min - slack && v <= max + slack
                };
                let value = |i: usize| -> Option<f64> {
                    let raw = match kind {
                        Kind::Face => {
                            let f = &self.topo.faces[i];
                            match m {
                                Measure::Area => Some(f.area),
                                _ => f.surf.radius(),
                            }
                        }
                        Kind::Edge => {
                            let e = &self.topo.edges[i];
                            match (m, e.curve) {
                                (Measure::Length, _) => Some(e.len),
                                (_, Curve::Circle { r, .. }) => Some(r),
                                _ => None,
                            }
                        }
                    };
                    raw.map(|r| if *m == Measure::Diameter { 2.0 * r } else { r })
                };
                let ids = base
                    .into_iter()
                    .filter(|i| value(*i).is_some_and(in_range))
                    .collect();
                Ok(Scoped {
                    set: match kind {
                        Kind::Face => Set::Faces(ids),
                        Kind::Edge => Set::Edges(ids),
                    },
                    up,
                })
            }
            Sel::Chain(a, b) => {
                let first = self.eval(a, ctx, want)?;
                self.eval(b, Some(&first), want)
            }
            Sel::And(a, b) | Sel::Or(a, b) | Sel::Minus(a, b) => {
                let l = self.eval(a, ctx, want)?;
                let r = self.eval(b, ctx, want)?;
                let (l, r) = self.unify(l, r)?;
                let (x, y) = (l.set.ids(), r.set.ids());
                let ids: BTreeSet<usize> = match s {
                    Sel::And(..) => x.intersection(y).copied().collect(),
                    Sel::Or(..) => x.union(y).copied().collect(),
                    _ => x.difference(y).copied().collect(),
                };
                Ok(Scoped {
                    set: match l.set.kind() {
                        Kind::Face => Set::Faces(ids),
                        Kind::Edge => Set::Edges(ids),
                    },
                    up: l.up,
                })
            }
            Sel::Not(a) => {
                let inner = self.eval(a, ctx, want)?;
                let kind = inner.set.kind();
                let universe = match ctx.map(|c| &c.set) {
                    None => self.all(kind),
                    Some(c) => self.coerce(c.clone(), kind)?.ids().clone(),
                };
                let ids = universe.difference(inner.set.ids()).copied().collect();
                Ok(Scoped {
                    set: match kind {
                        Kind::Face => Set::Faces(ids),
                        Kind::Edge => Set::Edges(ids),
                    },
                    up,
                })
            }
        }
    }

    fn coerce(&self, set: Set, want: Kind) -> Result<Set, ModelError> {
        match (set, want) {
            (Set::Faces(f), Kind::Edge) => Ok(Set::Edges(self.rim(&f))),
            (Set::Edges(_), Kind::Face) => Err(serr(
                "selector picks edges but faces are needed here",
                "use a face selector such as top, sides or feature(\"boss\").top",
            )),
            (s, _) => Ok(s),
        }
    }

    fn unify(&self, l: Scoped, r: Scoped) -> Result<(Scoped, Scoped), ModelError> {
        match (l.set.kind(), r.set.kind()) {
            (a, b) if a == b => Ok((l, r)),
            _ => Ok((
                Scoped {
                    set: self.coerce(l.set, Kind::Edge)?,
                    up: l.up,
                },
                Scoped {
                    set: self.coerce(r.set, Kind::Edge)?,
                    up: r.up,
                },
            )),
        }
    }

    /// The kind `sel` naturally selects (edges for kind-neutral selectors such as `all`).
    pub fn natural_kind(&self, sel: &Sel) -> Result<Kind, ModelError> {
        if sel.contains_part() {
            return Ok(Kind::Face);
        }
        Ok(self.eval(sel, None, Kind::Edge)?.set.kind())
    }

    /// Resolves `sel` to a canonically ordered, non-empty selection of `want`.
    pub fn resolve(&self, sel: &Sel, want: Kind) -> Result<Selection, ModelError> {
        if sel.contains_part() {
            return Err(serr(
                format!("`{sel}` refers to a part; selectors here apply to the operated part"),
                "drop the part name, e.g. `edges=top.outer_rim` (part names belong in on()/align())",
            ));
        }
        let scoped = self.eval(sel, None, want)?;
        let set = self.coerce(scoped.set, want)?;
        let mut ids: Vec<usize> = set.ids().iter().copied().collect();
        if ids.is_empty() {
            return Err(self.empty(sel, want));
        }
        match want {
            Kind::Face => ids.sort_by_key(|i| face_key(&self.topo.faces[*i])),
            Kind::Edge => ids.sort_by_key(|i| edge_key(&self.topo.edges[*i])),
        }
        Ok(Selection { kind: want, ids })
    }

    /// Fail-closed error with the selectors that do match something.
    fn empty(&self, sel: &Sel, want: Kind) -> ModelError {
        let words: &[&str] = match want {
            Kind::Face => FACE_WORDS,
            Kind::Edge => EDGE_WORDS,
        };
        let mut found = Vec::new();
        for w in words {
            let probe = match *w {
                "rim" | "outer_rim" | "inner_rim" | "junction" | "base_junction" => Sel::Chain(
                    Box::new(Sel::Word("top".into())),
                    Box::new(Sel::Word((*w).into())),
                ),
                _ => Sel::Word((*w).into()),
            };
            if let Ok(s) = self.eval(&probe, None, want)
                && let Ok(set) = self.coerce(s.set, want)
                && !set.ids().is_empty()
            {
                found.push(format!("{probe}({})", set.ids().len()));
            }
            if found.len() >= 8 {
                break;
            }
        }
        let names = feature_names(self.feats);
        let mut hint = if found.is_empty() {
            format!("`{}` has no {}", self.part, want.plural())
        } else {
            format!("matching here: {}", found.join(", "))
        };
        if !names.is_empty() {
            hint.push_str(&format!("; features: {}", names.join(", ")));
        }
        hint.push_str("; dry-run with inspect what=select");
        ModelError::new(
            ErrorCode::BadArgument,
            format!(
                "selector `{sel}` matched no {} on `{}`",
                want.plural(),
                self.part
            ),
        )
        .with_hint(hint)
    }

    /// Compact JSON summary of one selected entity.
    pub fn item_json(&self, kind: Kind, i: usize) -> JsonValue {
        let tri = |v: V3| JsonValue::Array(v.iter().map(|c| num(*c, 3)).collect());
        let mut m = Vec::new();
        match kind {
            Kind::Face => {
                let f = &self.topo.faces[i];
                m.push(("id", JsonValue::String(format!("f{}", f.id))));
                m.push(("type", JsonValue::String(f.surf.kind_name().into())));
                m.push(("at", tri(f.center)));
                m.push(("area", num(f.area, 2)));
                match f.surf {
                    Surf::Plane { n, .. } => m.push(("n", tri(n))),
                    s => {
                        if let Some(r) = s.radius() {
                            m.push(("r", num(r, 3)));
                        }
                    }
                }
                if let Some(r) = parametric::face_ref_text(self.feats, f) {
                    m.push(("ref", JsonValue::String(r)));
                }
            }
            Kind::Edge => {
                let e = &self.topo.edges[i];
                m.push(("id", JsonValue::String(format!("e{}", e.id))));
                m.push(("type", JsonValue::String(e.curve.kind_name().into())));
                m.push(("at", tri(e.anchor())));
                m.push(("len", num(e.len, 3)));
                if let Curve::Circle { r, .. } = e.curve {
                    m.push(("r", num(r, 3)));
                }
                if let Some(r) = parametric::edge_ref_text(self.topo, self.feats, e) {
                    m.push(("ref", JsonValue::String(r)));
                }
            }
        }
        json_obj(m)
    }

    /// Dry-run payload: `{part, selector, kind, count, items, more?, param?}`.
    pub fn dry_run(&self, sel: &Sel, want: Kind) -> Result<JsonValue, ModelError> {
        let s = self.resolve(sel, want)?;
        let items = s
            .ids
            .iter()
            .take(MAX_LISTED)
            .map(|i| self.item_json(s.kind, *i))
            .collect();
        let mut out = vec![
            ("part", JsonValue::String(self.part.to_string())),
            ("selector", JsonValue::String(sel.to_string())),
            ("kind", JsonValue::String(s.kind.plural().into())),
            ("count", JsonValue::Int(s.ids.len() as i64)),
            ("items", JsonValue::Array(items)),
        ];
        if s.ids.len() > MAX_LISTED {
            out.push(("more", JsonValue::Int((s.ids.len() - MAX_LISTED) as i64)));
        }
        if want == Kind::Edge
            && let Some(es) = parametric::edge_selector(sel, self.feats)
        {
            out.push(("param", JsonValue::String(parametric::describe(&es))));
        }
        Ok(json_obj(out))
    }
}

/// Distinct feature names in first-seen order.
pub fn feature_names(feats: &[FeatureRec]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in feats {
        if !out.contains(&f.name) {
            out.push(f.name.clone());
        }
    }
    out
}

fn face_distance(f: &TFace, p: V3) -> f64 {
    let mut d2 = 0.0;
    for k in 0..3 {
        let o = (f.bmin[k] - p[k]).max(p[k] - f.bmax[k]).max(0.0);
        d2 += o * o;
    }
    let mut d = d2.sqrt();
    if let Surf::Plane { n, d: off } = f.surf {
        d = d.max((dot(n, p) - off).abs());
    }
    d
}
