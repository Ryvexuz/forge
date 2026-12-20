//! Phase 2 operations: selector-driven fillet/chamfer, feature-derived bore, placement
//! (`on`, `align`), `mirror` and linear/radial patterns, on both kernels.

use crate::error::{ErrorCode, ModelError, Pos};
use crate::eval::{Shape, fmt_num};
use crate::kernel::blend::{self, BlendEdge};
use crate::kernel::{Body, BoolKind, Engine};
use crate::prov::{FeatGeom, FeatureRec, Prov, Recipe, Role, V3, Xf, add, dot, scale, sub, unit};
use crate::select::parametric;
use crate::select::topo::{self, Curve, Surf, Topo};
use crate::select::{Kind, Resolver, Sel, Selection};

/// Most copies one pattern may create.
pub const MAX_PATTERN: usize = 64;

pub fn bad(msg: impl Into<String>, hint: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::BadArgument, msg).with_hint(hint)
}

/// Topology of a solid value.
pub fn topo_of(s: &Shape) -> Result<Topo, ModelError> {
    topo::build(&s.body, &s.prov.feats)
}

/// Resolves `sel` on `s` (fail-closed, canonical order).
pub fn select(
    s: &Shape,
    label: &str,
    sel: &Sel,
    want: Kind,
) -> Result<(Topo, Selection), ModelError> {
    let t = topo_of(s)?;
    let r = Resolver {
        topo: &t,
        feats: &s.prov.feats,
        part: label,
    };
    let sel = r.resolve(sel, want)?;
    Ok((t, sel))
}

fn with(s: Shape, body: Body, op: &str, prov: Prov) -> Shape {
    let mut history = s.history;
    history.push(op.to_string());
    let mut added = s.added;
    added.push(op.to_string());
    Shape {
        body,
        history,
        added,
        prov,
    }
}

/// Applies a rigid transform or reflection to a whole solid.
pub fn transform(s: Shape, xf: Xf, op: &str) -> Result<Shape, ModelError> {
    let body = match xf {
        Xf::Translate(d) => s.body.translate(d)?,
        Xf::Rotate { origin, axis, rad } => s.body.rotate(origin, axis, rad.to_degrees())?,
        Xf::Mirror { axis, at } => s.body.mirror(axis, at, s.prov.recipe.as_deref())?,
    };
    let prov = s.prov.transformed(&xf);
    Ok(with(s, body, op, prov))
}

/// Source positions of a blend call's arguments, so errors point at the right one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlendPos {
    /// The `edges=` selector: selector resolution errors.
    pub edges: Pos,
    /// The `r=` / `d=` size: room checks and kernel blend failures.
    pub size: Pos,
}

/// `fillet(r, edges=SEL)` (`chamfer = false`) or `chamfer(d, edges=SEL)`.
pub fn blend(
    s: Shape,
    label: &str,
    sel: &Sel,
    size: f64,
    chamfer: bool,
    at: BlendPos,
) -> Result<Shape, ModelError> {
    let (t, ids) = blend_targets(&s, label, sel, chamfer).map_err(|e| e.at(at.edges))?;
    blend_apply(s, &t, &ids, size, chamfer).map_err(|e| e.at(at.size))
}

/// Resolves the edges a blend acts on (selector errors).
fn blend_targets(
    s: &Shape,
    label: &str,
    sel: &Sel,
    chamfer: bool,
) -> Result<(Topo, Vec<usize>), ModelError> {
    let op = if chamfer { "chamfer" } else { "fillet" };
    if s.body.engine() == Engine::Mesh {
        return Err(ModelError::new(
            ErrorCode::RequiresBrep,
            format!("{op} requires the brep kernel"),
        )
        .with_hint("create the part under `kernel brep`; mesh parts have no exact edges"));
    }
    let t = topo_of(s)?;
    let r = Resolver {
        topo: &t,
        feats: &s.prov.feats,
        part: label,
    };
    // Parametric mapping first (re-resolves through feature dimensions), geometry as fallback.
    let ids: Vec<usize> = match parametric::edge_selector(sel, &s.prov.feats) {
        Some(es) => {
            let mut ids = parametric::resolve_edge_selector(&es, &t, &s.prov.feats);
            if ids.is_empty() {
                r.resolve(sel, Kind::Edge)?.ids
            } else {
                ids.sort_by_key(|i| {
                    let p = t.edges[*i].anchor();
                    (
                        (p[2] * 1e6).round() as i64,
                        (p[1] * 1e6).round() as i64,
                        (p[0] * 1e6).round() as i64,
                        t.edges[*i].id,
                    )
                });
                ids
            }
        }
        None => r.resolve(sel, Kind::Edge)?.ids,
    };
    Ok((t, ids))
}

/// Applies the blend of `size` to the resolved edges (size and kernel errors).
fn blend_apply(
    s: Shape,
    t: &Topo,
    ids: &[usize],
    size: f64,
    chamfer: bool,
) -> Result<Shape, ModelError> {
    let op = if chamfer { "chamfer" } else { "fillet" };
    check_room(t, ids, size, chamfer)?;
    let mids: Vec<V3> = ids.iter().map(|i| t.edges[*i].mid).collect();
    let rec = |geom: FeatGeom| FeatureRec {
        name: op.to_string(),
        op: if chamfer { "chamfer" } else { "fillet" },
        role: if chamfer { Role::Chamfer } else { Role::Fillet },
        geom,
        named: true,
    };
    match &s.body {
        Body::Occt(shape) => {
            let kernel_ids: Vec<u32> = ids.iter().map(|i| t.edges[*i].id).collect();
            let out = if chamfer {
                crate::kernel::occt::chamfer_edges(shape, &kernel_ids, size)?
            } else {
                crate::kernel::occt::fillet_edges(shape, &kernel_ids, size)?
            };
            let recipe = s.prov.recipe.clone().map(|base| {
                if chamfer {
                    Recipe::Chamfer {
                        base,
                        mids: mids.clone(),
                        d: size,
                    }
                } else {
                    Recipe::Fillet {
                        base,
                        mids: mids.clone(),
                        r: size,
                    }
                }
            });
            let prov = s
                .prov
                .with_feature(recipe, rec(FeatGeom::EdgeSet { mids, size }));
            Ok(with(s, Body::Occt(std::rc::Rc::new(out)), op, prov))
        }
        _ => {
            let mut body = s.body.clone();
            let mut prov = s.prov.clone();
            for i in ids {
                let e = blend_edge(t, *i, op)?;
                let tool = blend::tool(&e, size, !chamfer)?;
                let tb = Body::from_triangles(body.engine(), tool.mesh)?;
                let kind = if tool.add {
                    BoolKind::Union
                } else {
                    BoolKind::Cut
                };
                body = body.boolean(&tb, kind).map_err(|err| {
                    let mut err = err;
                    err.hint = Some(
                        format!(
                            "the {op} tool for the edge at ({}) could not be applied; try a smaller size",
                            fmt_point(t.edges[*i].mid)
                        )
                        .into(),
                    );
                    err
                })?;
                // A polygonal arc meets each face tangentially, so the boolean can leave an
                // intersection vertex a few picometres from the tangent point. On very small
                // blends that sliver falls under the degenerate-triangle area limit; edges that
                // short are below the faceted B-rep's own minimum length, so weld them away.
                body = body.welded(crate::kernel::faceted::MIN_EDGE_MM);
                let geom = match tool.arc {
                    Some((o, w, len)) => FeatGeom::Cyl {
                        base: o,
                        axis: w,
                        r: size,
                        h: len,
                    },
                    None => FeatGeom::EdgeSet {
                        mids: vec![t.edges[*i].mid],
                        size,
                    },
                };
                prov = prov.with_feature(None, rec(geom));
            }
            Ok(with(s, body, op, prov))
        }
    }
}

/// Rejects blends whose set-back does not fit on the flat faces next to the selected straight
/// edges, counting both blends when two selected edges bound the same face from opposite sides.
/// Runs for every backend: OCCT may build a "valid" but self-overlapping blend otherwise.
fn check_room(t: &Topo, ids: &[usize], size: f64, chamfer: bool) -> Result<(), ModelError> {
    let op = if chamfer { "chamfer" } else { "fillet" };
    // Curved or non-planar edges have no flat-face set-back to check (OCCT validates those).
    let flat: Vec<(usize, BlendEdge, f64)> = ids
        .iter()
        .filter_map(|i| {
            let e = blend_edge(t, *i, op).ok()?;
            let need = blend::setback(&e, size, !chamfer);
            Some((*i, e, need))
        })
        .collect();
    for (i, e, need) in &flat {
        for (k, f) in t.edges[*i].faces.iter().enumerate() {
            let face = &t.faces[*f];
            let mut room = crate::features::corners(face.bmin, face.bmax)
                .iter()
                .map(|c| dot(sub(*c, e.a), e.t[k]))
                .fold(0.0, f64::max);
            for (j, o, other) in &flat {
                if j == i {
                    continue;
                }
                for (m, g) in t.edges[*j].faces.iter().enumerate() {
                    // Only an opposite edge that lies ahead of this one (inside the face, not
                    // across a cutout in another lobe) and overlaps it along the edge competes.
                    let gap = dot(sub(o.a, e.a), e.t[k]);
                    if g == f && dot(e.t[k], o.t[m]) < -0.99 && gap > 0.0 && overlaps(e, o) {
                        room = room.min(gap - other);
                    }
                }
            }
            if *need > room + 1e-9 {
                return Err(bad(
                    format!(
                        "{op} size {} needs {} mm of face next to the edge at ({}) but only {} mm is free",
                        fmt_num(size),
                        fmt_num(*need),
                        fmt_point(t.edges[*i].mid),
                        fmt_num(room.max(0.0))
                    ),
                    format!("use a smaller {}", if chamfer { "d" } else { "r" }),
                ));
            }
        }
    }
    Ok(())
}

/// Whether parallel edges `e` and `o` overlap (by more than 1e-6 mm) along `e`'s direction.
fn overlaps(e: &BlendEdge, o: &BlendEdge) -> bool {
    let d = sub(e.b, e.a);
    let len = dot(d, d).sqrt();
    if len <= 1e-12 {
        return false;
    }
    let w = scale(d, 1.0 / len);
    let (p, q) = (dot(sub(o.a, e.a), w), dot(sub(o.b, e.a), w));
    p.max(q).min(len) - p.min(q).max(0.0) > 1e-6
}

fn fmt_point(p: V3) -> String {
    format!("{}, {}, {}", fmt_num(p[0]), fmt_num(p[1]), fmt_num(p[2]))
}

/// Faceted blend input for logical edge `i`.
fn blend_edge(t: &Topo, i: usize, op: &str) -> Result<BlendEdge, ModelError> {
    let e = &t.edges[i];
    let unsupported = |why: &str| {
        ModelError::new(
            ErrorCode::Unsupported,
            format!(
                "the faceted brep backend cannot {op} the edge at ({}): {why}",
                fmt_point(e.mid)
            ),
        )
        .with_hint(
            "faceted blends need straight edges between flat faces (e.g. edges=vertical); \
             with the OCCT bridge every edge works (inspect what=kernel)",
        )
    };
    let Curve::Line { a, b } = e.curve else {
        return Err(unsupported("it is curved"));
    };
    let ([fa, fb], [ta, tb]) = (
        <[usize; 2]>::try_from(e.faces.as_slice())
            .map_err(|_| unsupported("it is a boundary edge"))?,
        <[V3; 2]>::try_from(e.inward.as_slice()).map_err(|_| unsupported("no face directions"))?,
    );
    let (Surf::Plane { n: na, .. }, Surf::Plane { n: nb, .. }) =
        (t.faces[fa].surf, t.faces[fb].surf)
    else {
        return Err(unsupported("an adjacent face is curved"));
    };
    Ok(BlendEdge {
        a,
        b,
        n: [na, nb],
        t: [ta, tb],
    })
}

/// `bore(d, through=true | depth=h, feature=name)` along a cylinder feature's axis.
pub fn bore(
    s: Shape,
    label: &str,
    r: f64,
    depth: Option<f64>,
    feature: Option<&str>,
) -> Result<Shape, ModelError> {
    let cands: Vec<&FeatureRec> = s
        .prov
        .feats
        .iter()
        .rev()
        .filter(|f| f.role == Role::Add && matches!(f.geom, FeatGeom::Cyl { .. }))
        .filter(|f| feature.is_none_or(|n| f.name == n))
        .collect();
    let mut names: Vec<&str> = cands.iter().map(|f| f.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    if cands.is_empty() {
        return Err(match feature {
            Some(n) => ModelError::new(
                ErrorCode::UnknownName,
                format!("`{label}` has no cylinder feature `{n}`"),
            )
            .with_hint(cylinder_hint(&s.prov)),
            None => ModelError::new(
                ErrorCode::BadArgument,
                format!("`{label}` has no cylinder feature to bore"),
            )
            .with_hint("bore follows a cylinder's axis; use holes(...) on flat parts"),
        });
    }
    if names.len() > 1 {
        return Err(bad(
            format!(
                "`{label}` has several cylinder features: {}",
                names.join(", ")
            ),
            format!("pick one: bore(d=..., feature=\"{}\")", names[0]),
        ));
    }
    // Every cylinder of that feature (patterns repeat a name) is bored, oldest first.
    let geoms: Vec<FeatGeom> = cands.iter().rev().map(|f| f.geom.clone()).collect();
    let sum = s.body.summary()?;
    let engine = s.body.engine();
    let mut body = s.body.clone();
    let mut prov = s.prov.clone();
    for g in geoms {
        let FeatGeom::Cyl {
            base,
            axis,
            r: cyl_r,
            h,
        } = g
        else {
            unreachable!("filtered to cylinders");
        };
        if r >= cyl_r - 1e-6 {
            return Err(bad(
                format!(
                    "bore d={} is not smaller than the cylinder d={}",
                    fmt_num(2.0 * r),
                    fmt_num(2.0 * cyl_r)
                ),
                "use a smaller diameter",
            ));
        }
        let (tool_base, tool_h) = match depth {
            None => {
                // Through the whole part along the axis line.
                let mut lo = f64::INFINITY;
                let mut hi = f64::NEG_INFINITY;
                for k in 0..8 {
                    let c = [
                        if k & 1 == 0 {
                            sum.bbox_min[0]
                        } else {
                            sum.bbox_max[0]
                        },
                        if k & 2 == 0 {
                            sum.bbox_min[1]
                        } else {
                            sum.bbox_max[1]
                        },
                        if k & 4 == 0 {
                            sum.bbox_min[2]
                        } else {
                            sum.bbox_max[2]
                        },
                    ];
                    let t = dot(sub(c, base), axis);
                    lo = lo.min(t);
                    hi = hi.max(t);
                }
                (add(base, scale(axis, lo - 1.0)), hi - lo + 2.0)
            }
            Some(d) => {
                if d > h + 1e-9 {
                    return Err(bad(
                        format!(
                            "bore depth {} exceeds the cylinder height {}",
                            fmt_num(d),
                            fmt_num(h)
                        ),
                        "use through=true to bore through the part",
                    ));
                }
                (add(base, scale(axis, h - d)), d + 1.0)
            }
        };
        let tool = Body::make_cylinder_axis(engine, tool_base, axis, r, tool_h)?;
        body = body.boolean(&tool, BoolKind::Cut)?;
        let tool_prov = Prov {
            recipe: Some(std::rc::Rc::new(Recipe::Cyl {
                base: tool_base,
                axis,
                r,
                h: tool_h,
            })),
            feats: vec![FeatureRec {
                name: "bore".into(),
                op: "bore",
                role: Role::Add,
                geom: FeatGeom::Cyl {
                    base: tool_base,
                    axis,
                    r,
                    h: tool_h,
                },
                named: true,
            }],
        };
        prov = Prov::boolean(&prov, &tool_prov, BoolKind::Cut);
    }
    Ok(with(s, body, "bore", prov))
}

fn cylinder_hint(p: &Prov) -> String {
    let mut names: Vec<&str> = p
        .feats
        .iter()
        .filter(|f| f.role == Role::Add && matches!(f.geom, FeatGeom::Cyl { .. }))
        .map(|f| f.name.as_str())
        .collect();
    names.dedup();
    if names.is_empty() {
        "this part has no cylinder features".into()
    } else {
        format!("cylinder features: {}", names.join(", "))
    }
}

/// The single planar, axis-aligned face `sel` names on `reference`: `(axis, sign, coordinate)`.
pub fn axis_face(
    reference: &Shape,
    label: &str,
    sel: &Sel,
) -> Result<(usize, f64, f64), ModelError> {
    let (t, s) = select(reference, label, sel, Kind::Face)?;
    if s.ids.len() != 1 {
        return Err(bad(
            format!(
                "`{label}.{sel}` matches {} faces; placement needs exactly one",
                s.ids.len()
            ),
            "narrow it, e.g. `base.top` or `base.feature(\"boss\").top`",
        ));
    }
    let f = &t.faces[s.ids[0]];
    let Surf::Plane { n, d } = f.surf else {
        return Err(bad(
            format!(
                "`{label}.{sel}` is a {} face; placement needs a flat face",
                f.surf.kind_name()
            ),
            "pick a planar face such as top, bottom or sides",
        ));
    };
    let Some(k) = (0..3).find(|k| n[*k].abs() >= 1.0 - 1e-9) else {
        return Err(bad(
            format!("`{label}.{sel}` is not perpendicular to x, y or z"),
            "on() places against axis-aligned faces",
        ));
    };
    let sign = n[k].signum();
    Ok((k, sign, d * sign))
}

/// `on(face)`: moves the solid along the face normal so it rests on the face.
pub fn on(s: Shape, face: (usize, f64, f64)) -> Result<Shape, ModelError> {
    let (k, sign, coord) = face;
    let sum = s.body.summary()?;
    let mut d = [0.0; 3];
    d[k] = if sign > 0.0 {
        coord - sum.bbox_min[k]
    } else {
        coord - sum.bbox_max[k]
    };
    transform(s, Xf::Translate(d), "on")
}

/// Placement anchor along one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Min,
    Center,
    Max,
}

impl Anchor {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "min" => Some(Self::Min),
            "center" | "mid" => Some(Self::Center),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    pub fn pick(self, lo: f64, hi: f64) -> f64 {
        match self {
            Self::Min => lo,
            Self::Center => 0.5 * (lo + hi),
            Self::Max => hi,
        }
    }
}

/// `align(axis, anchor, ref, to=anchor)`: moves along `axis` so the solid's anchor meets the
/// reference range's `to` anchor.
pub fn align(
    s: Shape,
    k: usize,
    anchor: Anchor,
    reference: (f64, f64),
    to: Anchor,
) -> Result<Shape, ModelError> {
    let sum = s.body.summary()?;
    let mut d = [0.0; 3];
    d[k] = to.pick(reference.0, reference.1) - anchor.pick(sum.bbox_min[k], sum.bbox_max[k]);
    transform(s, Xf::Translate(d), "align")
}

/// Bounding range of the faces `sel` names on `reference` along axis `k`.
pub fn face_range(
    reference: &Shape,
    label: &str,
    sel: &Sel,
    k: usize,
) -> Result<(f64, f64), ModelError> {
    let (t, s) = select(reference, label, sel, Kind::Face)?;
    let lo = s
        .ids
        .iter()
        .map(|i| t.faces[*i].bmin[k])
        .fold(f64::INFINITY, f64::min);
    let hi = s
        .ids
        .iter()
        .map(|i| t.faces[*i].bmax[k])
        .fold(f64::NEG_INFINITY, f64::max);
    Ok((lo, hi))
}

fn union_all(base: Shape, copies: Vec<Shape>, op: &str) -> Result<Shape, ModelError> {
    let mut body = base.body.clone();
    let mut prov = base.prov.clone();
    for c in &copies {
        body = body.boolean(&c.body, BoolKind::Union)?;
        prov = Prov::boolean(&prov, &c.prov, BoolKind::Union);
    }
    Ok(with(base, body, op, prov))
}

fn copy_of(s: &Shape) -> Shape {
    Shape {
        body: s.body.clone(),
        history: Vec::new(),
        added: Vec::new(),
        prov: s.prov.clone(),
    }
}

/// `mirror(axis, at=0, keep=true)`.
pub fn mirror(s: Shape, k: usize, at: f64, keep: bool) -> Result<Shape, ModelError> {
    if !keep {
        return transform(s, Xf::Mirror { axis: k, at }, "mirror");
    }
    let copy = transform(copy_of(&s), Xf::Mirror { axis: k, at }, "mirror")?;
    union_all(s, vec![copy], "mirror")
}

fn check_count(n: usize, op: &str) -> Result<(), ModelError> {
    if !(2..=MAX_PATTERN).contains(&n) {
        return Err(bad(
            format!("{op} count {n} is outside 2..={MAX_PATTERN}"),
            "the count includes the original",
        ));
    }
    Ok(())
}

/// `pattern_linear(n, dx, dy, dz)`: `n` copies (including the original) spaced by the step.
pub fn pattern_linear(s: Shape, n: usize, step: V3) -> Result<Shape, ModelError> {
    check_count(n, "pattern_linear")?;
    if unit(step).is_none() {
        return Err(bad(
            "pattern_linear step is zero",
            "e.g. pattern_linear(4, dx=20)",
        ));
    }
    let copies = (1..n)
        .map(|i| {
            transform(
                copy_of(&s),
                Xf::Translate(scale(step, i as f64)),
                "pattern_linear",
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    union_all(s, copies, "pattern_linear")
}

/// `pattern_radial(n, axis=z, about=(0,0,0), angle=360)`: copies rotated about an axis. A full
/// turn spaces `n` copies evenly; a partial angle spans it from the first copy to the last.
pub fn pattern_radial(
    s: Shape,
    n: usize,
    origin: V3,
    axis: V3,
    angle_deg: f64,
) -> Result<Shape, ModelError> {
    check_count(n, "pattern_radial")?;
    let full = (angle_deg.abs() - 360.0).abs() < 1e-9;
    let step = if full {
        angle_deg / n as f64
    } else {
        angle_deg / (n - 1) as f64
    };
    let copies = (1..n)
        .map(|i| {
            transform(
                copy_of(&s),
                Xf::Rotate {
                    origin,
                    axis,
                    rad: (step * i as f64).to_radians(),
                },
                "pattern_radial",
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    union_all(s, copies, "pattern_radial")
}
