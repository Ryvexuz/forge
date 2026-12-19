//! Read-only inspection: part summaries, DSL history, kernel status and on-demand topic docs.

use agent_api::JsonValue;
use agent_api::mcp::json_obj;

use crate::diff;
use crate::error::{ErrorCode, ModelError};
use crate::kernel::occt;
use crate::session::{ModelSession, str_list};

/// On-demand documentation topics (zero base cost in `tools/list`).
pub const TOPICS: &[(&str, &str)] = &[
    (
        "dsl",
        "One statement per line; `#` comments; `;` also separates. `name = expr` binds a part (solid) \
or a value (number, point, list, profile). `a | op(args)` passes `a` as op's first argument; a line \
starting with `|` continues the previous statement. Arithmetic: + - * / with units. \
Statements: `units mm|cm|m|in`, `kernel brep|mesh`, `name(part, \"label\")`. \
Solids: box(dx,dy,dz,at=(x,y,z)) min corner at origin; cylinder(d,h,at=(x,y,z)) Z axis, base center; \
sphere(d,at=); extrude(profile,h) XY profile along +Z; revolve(profile,angle=360) (r,z) profile about Z. \
Profiles: rect(w,h,at=(x,y)), circle(d,at=(x,y)), polygon([(x,y),...]) or a [(x,y),...] list. \
Ops: union/cut/intersect(a,b,...), holes(d,at=[(x,y),...],through=true|depth=h) drilled down from the top, \
move(dx,dy,dz)|move(by=(x,y,z)), rotate(x|y|z|(ax,ay,az), deg, about=(x,y,z)), to_mesh(tol=0.05). \
`d=` may be replaced by `r=` everywhere.",
    ),
    (
        "units",
        "Bare lengths use the session unit (`units mm` default; cm, m, in). Suffixes override: 10mm 2cm 0.1m 1in. \
Angles are degrees; suffix 45deg or 0.5rad. Lengths add to lengths, angles to angles; length*number ok. \
Diffs always report mm, mm^3.",
    ),
    (
        "brep_ops",
        "brep (default) is exact CAD: OCCT when its native bridge loads (exact booleans, analytic cylinders/spheres, \
STEP AP203/214/242). Without the bridge the session uses the faceted backend: the same operations on closed \
planar-faced solids (round faces are polygonal, chord tol 0.02 mm), STEP (AP214) via Forge's own writer. inspect what=kernel \
shows which backend is active.",
    ),
    (
        "mesh_ops",
        "`kernel mesh` makes new primitives triangle meshes (box, cylinder, sphere; booleans via mesh_kernel). \
extrude/revolve need brep. `part | to_mesh(tol)` converts brep -> mesh one way; there is no mesh -> brep. \
Booleans use mesh_kernel (exact predicates) and fall back to a BSP polygon CSG for flush/coplanar faces; \
operands touching only along an edge or at a point are rejected as non-manifold. Mesh parts export as stl only.",
    ),
    (
        "errors",
        "Errors: {ok:false, rolled_back:true, code, message, stmt, line, col, hint, gate}. Codes: parse_error, \
unknown_name, unknown_function, unknown_key, bad_argument, unit_error, kernel_mismatch, requires_brep, \
requires_mesh, kernel_error, gate_failed, unsupported, tx_error, export_error, path_rejected. strict=true (default) \
leaves the session untouched on any error; strict=false commits statements before the failure and lists findings in warn.",
    ),
    (
        "export",
        "export {part, format: step|stl, name?, step_schema: ap214|ap203|ap242}. Files are written as <name>.<ext> \
directly under the server's --out root; name is [A-Za-z0-9_-]{1,64} and defaults to the part label or name. \
Returns {path, bytes, format, sha256}. eval accepts out:[{part, format, name?}] to export after a successful commit.",
    ),
    (
        "tx",
        "tx op: checkpoint(name?) | rollback(name?: last checkpoint) | undo | redo | reset | status. Every committed \
eval is one undo step. Mutating ops return the diff of what changed plus {op, undo, redo, checkpoints}. \
Pass expected_rev to refuse stale edits.",
    ),
];

/// Topic names.
pub fn topic_names() -> Vec<String> {
    TOPICS.iter().map(|(n, _)| (*n).to_string()).collect()
}

/// Inspection request.
#[derive(Debug, Clone, Default)]
pub struct InspectRequest {
    pub what: Option<String>,
    pub part: Option<String>,
    pub topic: Option<String>,
    pub full: bool,
}

fn unknown_part(session: &ModelSession, name: &str) -> ModelError {
    let hint = match crate::eval::nearest(name, session.state().parts.keys().map(String::as_str)) {
        Some(n) => format!("did you mean `{n}`?"),
        None => format!("parts: {}", session.part_names().join(", ")),
    };
    ModelError::new(ErrorCode::UnknownName, format!("unknown part `{name}`")).with_hint(hint)
}

pub fn inspect(session: &ModelSession, req: &InspectRequest) -> Result<JsonValue, ModelError> {
    let what = match (&req.what, &req.topic) {
        (Some(w), _) => w.as_str(),
        (None, Some(_)) => "topics",
        (None, None) => "part",
    };
    match what {
        "part" => match &req.part {
            Some(name) => {
                let p = session
                    .part(name)
                    .ok_or_else(|| unknown_part(session, name))?;
                let mut e = diff::part_entry(p, None, None, true);
                if let JsonValue::Object(m) = &mut e {
                    m.insert("rev".into(), JsonValue::Int(session.rev() as i64));
                    m.insert("name".into(), JsonValue::String(name.clone()));
                }
                Ok(e)
            }
            None => {
                let mut m = std::collections::BTreeMap::new();
                for (name, p) in &session.state().parts {
                    m.insert(name.clone(), diff::part_entry(p, None, None, req.full));
                }
                Ok(json_obj(vec![
                    ("rev", JsonValue::Int(session.rev() as i64)),
                    ("parts", JsonValue::Object(m)),
                ]))
            }
        },
        "history" => {
            let log = &session.state().log;
            let start = log.len().saturating_sub(32);
            let entries = log[start..]
                .iter()
                .map(|e| {
                    json_obj(vec![
                        ("rev", JsonValue::Int(e.rev as i64)),
                        ("code", JsonValue::String(e.source.clone())),
                    ])
                })
                .collect();
            let mut out = vec![
                ("rev", JsonValue::Int(session.rev() as i64)),
                ("log", JsonValue::Array(entries)),
            ];
            if let Some(name) = &req.part {
                let p = session
                    .part(name)
                    .ok_or_else(|| unknown_part(session, name))?;
                out.push(("features", str_list(&p.features)));
            }
            Ok(json_obj(out))
        }
        "kernel" => {
            let (occt_ok, detail) = match occt::status() {
                Ok(v) => (true, v.to_string()),
                Err(e) => (false, e.to_string()),
            };
            let brep = crate::kernel::Engine::resolve(
                crate::kernel::KernelTag::Brep,
                session.config().brep_backend,
            )
            .map(|e| e.backend_name().to_string())
            .unwrap_or_else(|e| format!("unavailable: {}", e.message));
            Ok(json_obj(vec![
                ("brep_backend", JsonValue::String(brep)),
                ("occt", JsonValue::Bool(occt_ok)),
                ("occt_detail", JsonValue::String(detail)),
                (
                    "default_kernel",
                    JsonValue::String(session.state().kernel.as_str().into()),
                ),
                (
                    "units",
                    JsonValue::String(session.state().units.as_str().into()),
                ),
            ]))
        }
        "topics" => match &req.topic {
            None => Ok(json_obj(vec![("topics", str_list(&topic_names()))])),
            Some(t) => TOPICS
                .iter()
                .find(|(n, _)| n == t)
                .map(|(n, doc)| {
                    json_obj(vec![
                        ("topic", JsonValue::String((*n).into())),
                        ("doc", JsonValue::String((*doc).into())),
                    ])
                })
                .ok_or_else(|| {
                    ModelError::new(ErrorCode::BadArgument, format!("unknown topic `{t}`"))
                        .with_hint(format!("topics: {}", topic_names().join(", ")))
                }),
        },
        "features" | "lint" | "select" | "contacts" => Err(ModelError::new(
            ErrorCode::Unsupported,
            format!("inspect `{what}` is not available in this build"),
        )
        .with_hint("available: part, history, kernel, topics")),
        other => Err(ModelError::new(
            ErrorCode::BadArgument,
            format!("unknown inspect target `{other}`"),
        )
        .with_hint("what: part | history | kernel | topics")),
    }
}
