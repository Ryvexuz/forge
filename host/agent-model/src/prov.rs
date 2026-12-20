//! Feature provenance and construction recipes.
//!
//! Every solid value carries a [`Prov`]: the features that built it (named DSL statements with
//! their defining geometry, kept in world coordinates through every transform) and a replayable
//! [`Recipe`]. Selectors use the features to attribute faces to `feature("<name>")` and to map
//! onto `parametric_cad` semantic references; the recipe lets the OCCT backend rebuild a mirrored
//! copy (OCCT exposes no reflection, so `mirror` replays the recipe with reflected parameters).

use std::rc::Rc;

use crate::kernel::BoolKind;

pub type V3 = [f64; 3];

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn scale(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

pub fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn norm(a: V3) -> f64 {
    dot(a, a).sqrt()
}

pub fn dist(a: V3, b: V3) -> f64 {
    norm(sub(a, b))
}

/// Unit vector, or `None` for (near) zero length.
pub fn unit(a: V3) -> Option<V3> {
    let l = norm(a);
    (l > 1e-12 && l.is_finite()).then(|| scale(a, 1.0 / l))
}

/// Any unit vector perpendicular to unit `a`.
pub fn perp(a: V3) -> V3 {
    let c = if a[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    unit(cross(a, c)).unwrap_or([0.0, 0.0, 1.0])
}

/// Distance from `p` to the infinite line through `o` with unit direction `d`, and the axial
/// parameter of the foot point.
pub fn line_dist(p: V3, o: V3, d: V3) -> (f64, f64) {
    let v = sub(p, o);
    let t = dot(v, d);
    (norm(sub(v, scale(d, t))), t)
}

/// Rigid or reflecting transform applied to bodies and provenance alike.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Xf {
    Translate(V3),
    /// Rotation about the axis through `origin` with unit `axis` by `rad`.
    Rotate {
        origin: V3,
        axis: V3,
        rad: f64,
    },
    /// Reflection across the plane `coord[axis] = at`.
    Mirror {
        axis: usize,
        at: f64,
    },
}

impl Xf {
    pub fn point(&self, p: V3) -> V3 {
        match *self {
            Self::Translate(d) => add(p, d),
            Self::Rotate { origin, axis, rad } => {
                crate::kernel::mesh::rotate_point(p, origin, axis, rad)
            }
            Self::Mirror { axis, at } => {
                let mut q = p;
                q[axis] = 2.0 * at - p[axis];
                q
            }
        }
    }

    pub fn vector(&self, v: V3) -> V3 {
        match *self {
            Self::Translate(_) => v,
            Self::Rotate { axis, rad, .. } => {
                crate::kernel::mesh::rotate_point(v, [0.0; 3], axis, rad)
            }
            Self::Mirror { axis, .. } => {
                let mut q = v;
                q[axis] = -v[axis];
                q
            }
        }
    }
}

/// What a feature did to the solid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Material added (primitive, union operand, intersect operand).
    Add,
    /// Material removed (cut operand, hole, bore): its surfaces face inward.
    Cut,
    Fillet,
    Chamfer,
}

/// Defining geometry of a feature, in world coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum FeatGeom {
    /// Box with corner `origin`, orthonormal `axes` and `size` along them.
    Block {
        origin: V3,
        axes: [V3; 3],
        size: V3,
    },
    /// Cylinder from `base` along unit `axis` for `h`, radius `r`.
    Cyl {
        base: V3,
        axis: V3,
        r: f64,
        h: f64,
    },
    Sphere {
        c: V3,
        r: f64,
    },
    /// Counter-clockwise `(u, v)` profile on the plane through `origin`, extruded along `n * h`.
    Prism {
        origin: V3,
        u: V3,
        v: V3,
        n: V3,
        profile: Vec<[f64; 2]>,
        h: f64,
    },
    /// A body whose faces are not attributed (revolve); only its bounds are tracked.
    Bounds {
        min: V3,
        max: V3,
    },
    /// Fillet or chamfer: the original edge midpoints and the radius/distance.
    EdgeSet {
        mids: Vec<V3>,
        size: f64,
    },
}

impl FeatGeom {
    pub fn transform(&self, xf: &Xf) -> Self {
        match self {
            Self::Block { origin, axes, size } => Self::Block {
                origin: xf.point(*origin),
                axes: axes.map(|a| xf.vector(a)),
                size: *size,
            },
            Self::Cyl { base, axis, r, h } => Self::Cyl {
                base: xf.point(*base),
                axis: xf.vector(*axis),
                r: *r,
                h: *h,
            },
            Self::Sphere { c, r } => Self::Sphere {
                c: xf.point(*c),
                r: *r,
            },
            Self::Prism {
                origin,
                u,
                v,
                n,
                profile,
                h,
            } => Self::Prism {
                origin: xf.point(*origin),
                u: xf.vector(*u),
                v: xf.vector(*v),
                n: xf.vector(*n),
                profile: profile.clone(),
                h: *h,
            },
            Self::Bounds { min, max } => {
                let mut lo = [f64::INFINITY; 3];
                let mut hi = [f64::NEG_INFINITY; 3];
                for k in 0..8 {
                    let c = [
                        if k & 1 == 0 { min[0] } else { max[0] },
                        if k & 2 == 0 { min[1] } else { max[1] },
                        if k & 4 == 0 { min[2] } else { max[2] },
                    ];
                    let p = xf.point(c);
                    for i in 0..3 {
                        lo[i] = lo[i].min(p[i]);
                        hi[i] = hi[i].max(p[i]);
                    }
                }
                Self::Bounds { min: lo, max: hi }
            }
            Self::EdgeSet { mids, size } => Self::EdgeSet {
                mids: mids.iter().map(|m| xf.point(*m)).collect(),
                size: *size,
            },
        }
    }

    /// World bounding box.
    pub fn bounds(&self) -> (V3, V3) {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let mut grow = |p: V3| {
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        };
        match self {
            Self::Block { origin, axes, size } => {
                for k in 0..8 {
                    let mut p = *origin;
                    for (i, a) in axes.iter().enumerate() {
                        if k & (1 << i) != 0 {
                            p = add(p, scale(*a, size[i]));
                        }
                    }
                    grow(p);
                }
            }
            Self::Cyl { base, axis, r, h } => {
                for end in [*base, add(*base, scale(*axis, *h))] {
                    for i in 0..3 {
                        let ext = r * (1.0 - axis[i] * axis[i]).max(0.0).sqrt();
                        let mut a = end;
                        a[i] -= ext;
                        grow(a);
                        let mut b = end;
                        b[i] += ext;
                        grow(b);
                    }
                }
            }
            Self::Sphere { c, r } => {
                grow(sub(*c, [*r; 3]));
                grow(add(*c, [*r; 3]));
            }
            Self::Prism {
                origin,
                u,
                v,
                n,
                profile,
                h,
            } => {
                for p in profile {
                    let base = add(*origin, add(scale(*u, p[0]), scale(*v, p[1])));
                    grow(base);
                    grow(add(base, scale(*n, *h)));
                }
            }
            Self::Bounds { min, max } => {
                grow(*min);
                grow(*max);
            }
            Self::EdgeSet { mids, size } => {
                for m in mids {
                    grow(sub(*m, [*size; 3]));
                    grow(add(*m, [*size; 3]));
                }
            }
        }
        (lo, hi)
    }

    /// Unit "up" direction of the feature (extrusion or cylinder axis), if it has one.
    pub fn up(&self) -> Option<V3> {
        match self {
            Self::Block { axes, .. } => Some(axes[2]),
            Self::Cyl { axis, .. } => Some(*axis),
            Self::Prism { n, .. } => Some(*n),
            _ => None,
        }
    }
}

/// One feature created by a DSL statement.
#[derive(Debug, Clone, PartialEq)]
pub struct FeatureRec {
    /// Feature name: the variable a primitive was first bound to, or the operation name.
    pub name: String,
    /// Operation that created it (`box`, `cylinder`, `holes`, `bore`, `fillet`...).
    pub op: &'static str,
    pub role: Role,
    pub geom: FeatGeom,
    /// False until a primitive is bound to a variable (which then names it).
    pub named: bool,
}

/// Replayable construction recipe (used by the OCCT backend for `mirror`).
#[derive(Debug, Clone, PartialEq)]
pub enum Recipe {
    Box {
        origin: V3,
        size: V3,
    },
    Cyl {
        base: V3,
        axis: V3,
        r: f64,
        h: f64,
    },
    Sphere {
        c: V3,
        r: f64,
    },
    /// Profile on the plane `(origin, normal, x_axis)` (local y = normal x x_axis), swept by `vector`.
    Prism {
        origin: V3,
        normal: V3,
        x_axis: V3,
        profile: Vec<[f64; 2]>,
        vector: V3,
    },
    Revolve {
        origin: V3,
        normal: V3,
        x_axis: V3,
        profile: Vec<[f64; 2]>,
        axis_origin: V3,
        axis_dir: V3,
        angle_rad: f64,
    },
    Bool(BoolKind, Rc<Recipe>, Rc<Recipe>),
    /// Translate or rotate (reflections are pushed into the leaves by [`Recipe::mirrored`]).
    Xf(Rc<Recipe>, Xf),
    Fillet {
        base: Rc<Recipe>,
        mids: Vec<V3>,
        r: f64,
    },
    Chamfer {
        base: Rc<Recipe>,
        mids: Vec<V3>,
        d: f64,
    },
}

impl Recipe {
    /// The recipe of the reflection across `coord[axis] = at`.
    pub fn mirrored(&self, axis: usize, at: f64) -> Recipe {
        let m = Xf::Mirror { axis, at };
        let flip_v = |p: &Vec<[f64; 2]>| p.iter().map(|q| [q[0], -q[1]]).collect::<Vec<_>>();
        match self {
            Self::Box { origin, size } => {
                let mut o = *origin;
                o[axis] = 2.0 * at - (origin[axis] + size[axis]);
                Self::Box {
                    origin: o,
                    size: *size,
                }
            }
            Self::Cyl {
                base,
                axis: a,
                r,
                h,
            } => Self::Cyl {
                base: m.point(*base),
                axis: m.vector(*a),
                r: *r,
                h: *h,
            },
            Self::Sphere { c, r } => Self::Sphere {
                c: m.point(*c),
                r: *r,
            },
            // A reflected right-handed frame is left-handed: keep `normal` and `x_axis`
            // reflected and negate local v so the plane stays right-handed.
            Self::Prism {
                origin,
                normal,
                x_axis,
                profile,
                vector,
            } => Self::Prism {
                origin: m.point(*origin),
                normal: m.vector(*normal),
                x_axis: m.vector(*x_axis),
                profile: flip_v(profile),
                vector: m.vector(*vector),
            },
            Self::Revolve {
                origin,
                normal,
                x_axis,
                profile,
                axis_origin,
                axis_dir,
                angle_rad,
            } => Self::Revolve {
                origin: m.point(*origin),
                normal: m.vector(*normal),
                x_axis: m.vector(*x_axis),
                profile: flip_v(profile),
                axis_origin: m.point(*axis_origin),
                axis_dir: m.vector(*axis_dir),
                angle_rad: -angle_rad,
            },
            Self::Bool(k, a, b) => Self::Bool(
                *k,
                Rc::new(a.mirrored(axis, at)),
                Rc::new(b.mirrored(axis, at)),
            ),
            Self::Xf(inner, xf) => {
                // M T M = T' with reflected parameters (rotation sense reverses).
                let x = match *xf {
                    Xf::Translate(d) => Xf::Translate(m.vector(d)),
                    Xf::Rotate {
                        origin,
                        axis: ax,
                        rad,
                    } => Xf::Rotate {
                        origin: m.point(origin),
                        axis: m.vector(ax),
                        rad: -rad,
                    },
                    Xf::Mirror { axis: a2, at: at2 } => Xf::Mirror { axis: a2, at: at2 },
                };
                Self::Xf(Rc::new(inner.mirrored(axis, at)), x)
            }
            Self::Fillet { base, mids, r } => Self::Fillet {
                base: Rc::new(base.mirrored(axis, at)),
                mids: mids.iter().map(|p| m.point(*p)).collect(),
                r: *r,
            },
            Self::Chamfer { base, mids, d } => Self::Chamfer {
                base: Rc::new(base.mirrored(axis, at)),
                mids: mids.iter().map(|p| m.point(*p)).collect(),
                d: *d,
            },
        }
    }
}

/// Most feature records one solid keeps (oldest are dropped first).
pub const MAX_FEATURES: usize = 512;

/// Provenance of a solid value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prov {
    pub recipe: Option<Rc<Recipe>>,
    pub feats: Vec<FeatureRec>,
}

impl Prov {
    pub fn primitive(op: &'static str, recipe: Recipe, geom: FeatGeom) -> Self {
        Self {
            recipe: Some(Rc::new(recipe)),
            feats: vec![FeatureRec {
                name: op.to_string(),
                op,
                role: Role::Add,
                geom,
                named: false,
            }],
        }
    }

    fn capped(mut feats: Vec<FeatureRec>) -> Vec<FeatureRec> {
        if feats.len() > MAX_FEATURES {
            feats.drain(..feats.len() - MAX_FEATURES);
        }
        feats
    }

    /// Provenance after a translate/rotate/mirror of the whole body.
    pub fn transformed(&self, xf: &Xf) -> Self {
        let recipe = match (xf, &self.recipe) {
            (Xf::Mirror { axis, at }, Some(r)) => Some(Rc::new(r.mirrored(*axis, *at))),
            (_, Some(r)) => Some(Rc::new(Recipe::Xf(r.clone(), *xf))),
            (_, None) => None,
        };
        Self {
            recipe,
            feats: self
                .feats
                .iter()
                .map(|f| FeatureRec {
                    geom: f.geom.transform(xf),
                    ..f.clone()
                })
                .collect(),
        }
    }

    /// Provenance of `a <kind> b`. Cut operands' added material becomes removed material.
    pub fn boolean(a: &Self, b: &Self, kind: BoolKind) -> Self {
        let recipe = match (&a.recipe, &b.recipe) {
            (Some(x), Some(y)) => Some(Rc::new(Recipe::Bool(kind, x.clone(), y.clone()))),
            _ => None,
        };
        let mut feats = a.feats.clone();
        feats.extend(b.feats.iter().map(|f| {
            let mut f = f.clone();
            if kind == BoolKind::Cut {
                f.role = match f.role {
                    Role::Add => Role::Cut,
                    Role::Cut => Role::Add,
                    other => other,
                };
            }
            f
        }));
        Self {
            recipe,
            feats: Self::capped(feats),
        }
    }

    /// Appends a named feature (holes, bore, fillet...) with a new recipe.
    pub fn with_feature(&self, recipe: Option<Recipe>, rec: FeatureRec) -> Self {
        let mut feats = self.feats.clone();
        feats.push(rec);
        Self {
            recipe: recipe.map(Rc::new),
            feats: Self::capped(feats),
        }
    }

    /// Names every still-unnamed feature after the variable it is bound to.
    pub fn name_unnamed(&mut self, var: &str) {
        for f in &mut self.feats {
            if !f.named {
                f.name = var.to_string();
                f.named = true;
            }
        }
    }

    /// Distinct feature names in first-seen order.
    pub fn feature_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for f in &self.feats {
            if !out.contains(&f.name) {
                out.push(f.name.clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_recipe_reflects_leaves_and_reverses_rotations() {
        let b = Recipe::Box {
            origin: [1.0, 2.0, 3.0],
            size: [4.0, 5.0, 6.0],
        };
        let Recipe::Box { origin, .. } = b.mirrored(0, 0.0) else {
            panic!("box stays a box");
        };
        assert_eq!(origin, [-5.0, 2.0, 3.0]);
        let r = Recipe::Xf(
            Rc::new(b),
            Xf::Rotate {
                origin: [0.0; 3],
                axis: [0.0, 0.0, 1.0],
                rad: 0.5,
            },
        );
        let Recipe::Xf(_, Xf::Rotate { rad, .. }) = r.mirrored(0, 0.0) else {
            panic!("rotation stays a rotation");
        };
        assert_eq!(rad, -0.5);
    }

    #[test]
    fn cut_flips_operand_roles_and_bounds_follow_transforms() {
        let a = Prov::primitive(
            "box",
            Recipe::Box {
                origin: [0.0; 3],
                size: [1.0; 3],
            },
            FeatGeom::Block {
                origin: [0.0; 3],
                axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                size: [1.0; 3],
            },
        );
        let c = Prov::boolean(&a, &a, BoolKind::Cut);
        assert_eq!(c.feats[1].role, Role::Cut);
        let m = a.transformed(&Xf::Mirror { axis: 2, at: 0.0 });
        let (lo, hi) = m.feats[0].geom.bounds();
        assert_eq!((lo[2], hi[2]), (-1.0, 0.0));
    }
}
