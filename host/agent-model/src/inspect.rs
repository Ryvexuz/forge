//! Read-only inspection: part summaries, DSL history, kernel status, geometry features, lint,
//! selector dry runs, contacts, 3D-printability checks, UV unwraps and on-demand topic docs.

use agent_api::JsonValue;
use agent_api::mcp::json_obj;

use crate::diff;
use crate::error::{ErrorCode, ModelError};
use crate::kernel::occt;
use crate::select::{Resolver, Sel};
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
Phase 2: fillet(r, edges=SEL), chamfer(d, edges=SEL), bore(d, through=true|depth=h, feature=\"name\"), \
on(part.face), align(x|y|z, min|center|max, ref, to=), mirror(x|y|z, at=0, keep=true), \
pattern_linear(n, dx,dy,dz|by=), pattern_radial(n, axis=z, about=(x,y,z), angle=360). \
`d=` may be replaced by `r=` everywhere. Topics: selectors, placement, brep_ops, mesh_ops, lint_rules.",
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
shows which backend is active. fillet(r, edges=SEL) / chamfer(d, edges=SEL) blend the selected edges in one step \
(OCCT: any edges; faceted: straight edges between flat faces, polygonal arcs, mitred corners). Selectors with a \
parametric equivalent (vertical on one prism, feature(c).base_junction, near, all) resolve through feature \
dimensions, so they follow dimension edits. bore(d, through=true|depth=h) drills along a cylinder feature's axis \
from its top end (feature=\"name\" picks one). mirror rebuilds OCCT parts from their recipe. Failures roll back.",
    ),
    (
        "mesh_ops",
        "`kernel mesh` makes new primitives triangle meshes (box, cylinder, sphere; booleans via mesh_kernel). \
extrude/revolve need brep. `part | to_mesh(tol)` converts brep -> mesh one way; there is no mesh -> brep. \
bore, on, align, mirror and patterns work on mesh parts; fillet and chamfer need brep. Mesh selectors group \
coplanar triangles into faces; cylinders/spheres are recognised from recorded features. \
Booleans use mesh_kernel (exact predicates) and fall back to a BSP polygon CSG for flush/coplanar faces; \
operands touching only along an edge or at a point are rejected as non-manifold. Mesh parts export as stl, 3mf, obj, usda and usdz.",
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
        "export {part, format: step|stl|dxf|png|3mf|obj|usda|usdz, name?, step_schema: ap214|ap203|ap242, views?}. Files are written as \
<name>.<ext> directly under the server's --out root; name is [A-Za-z0-9_-]{1,64} and defaults to the part label or name. \
dxf: R12 blueprint, one orthographic view per entry of views (front, top, right, iso; default all), hidden lines \
dashed; OCCT parts get exact arcs/circles, faceted and mesh parts straight/crease edges. png: CPU-rendered 512x512 \
sheet of the same views (2x2), flat shaded with silhouette lines, deterministic bytes. \
3mf: 3MF Core package (mm, ZIP stored, deterministic bytes); part \"*\" writes every part as one \
assembly (default name assembly). obj: Wavefront OBJ (mm) with LSCM UVs (v, vt, f v/vt; seam vertices get one vt \
per chart), optional seam_angle_deg and margin as in topic uv; part \"*\" packs every part into one atlas. usda: OpenUSD layer (mm: metersPerUnit 0.001, upAxis Z), /Assembly Xform with one component Xform + Mesh per part (faceVarying normals, primvars:st from the LSCM unwrap when it succeeds, UsdPreviewSurface material in /Assembly/Looks); prim names are labels reduced to [A-Za-z0-9_] (collisions get _2, _3). usdz: the same layer as <name>.usda in a stored, 64-byte aligned ZIP. part \"*\" exports every part (default name assembly). Returns {path, bytes, format, sha256}. eval accepts out:[{part, format, name?, views?}] to export after a successful \
commit, and preview:true to write every part as preview.png (returns preview_path).",
    ),
    (
        "selectors",
        "Selectors name faces/edges by meaning. Faces: top bottom front back left right (flat faces at the extreme), \
sides, planar, cylindrical, conical, spherical, toroidal, curved, bore|holes (internal cylinders), boss (external \
cylinders off the silhouette), fillet_faces, chamfer_faces, outer, inner, faces. Edges: vertical, horizontal (flat \
in z), sharp, smooth, straight, circular, edges, rim, outer_rim, inner_rim, top_rim, bottom_rim, junction, \
base_junction. Functions: feature(\"name\") (faces made by the statement or variable `name`), near(x,y,z, tol=1), \
radius(v)|radius(min=,max=), diameter(..), area(..) mm^2, length(..), all, and(a,b), or(a,b), not(a). \
Refine with dots: top.outer_rim, feature(\"boss\").base_junction, sides.vertical, base.top (part face for on/align). \
Combine: a & b, a | b (or a + b), a - b, !a. A face selection used for edges means its rim. Results are ordered \
by z, y, x then size; an empty result is an error listing selectors that match. Dry run: inspect what=select \
part=p selector=\"...\" -> {count, items:[{id, type, at, len|area, r, ref}]}; ref names the feature face \
(boss/cap_end) and stays stable after dimension edits.",
    ),
    (
        "placement",
        "on(base.top) moves a part along the face normal so it rests on that flat axis-aligned face (one face). \
align(axis, min|center|max, ref, to=same) moves along x|y|z so the part's anchor meets ref's anchor; ref is a part, \
part.face or a coordinate; to=max with mode=min puts the part just past ref. mirror(x|y|z, at=0, keep=true) adds the \
reflection across coord=at (keep=false: reflection only). pattern_linear(n, dx,dy,dz | by=(x,y,z)) and \
pattern_radial(n, axis=z, about=(x,y,z), angle=360) union n copies including the original (n 2..64; a partial \
angle spans first to last).",
    ),
    (
        "lint_rules",
        "inspect what=lint [part] -> {clean:true} or {clean:false, findings:[{rule, severity, part, where, value, \
limit, hint}]}. Rules: invalid_shape, not_closed|not_watertight, non_positive_volume, degenerate_triangles, \
non_manifold (errors); tiny_face <0.01 mm^2, tiny_edge <0.01 mm, sliver_face 4piA/P^2 <0.01, thin_wall <0.8 mm \
(sampled inward rays), hole_near_edge and holes_too_close (ligament < max(1 mm, hole radius); edge distance to the \
part bbox; parallel holes whose axial spans do not overlap are measured in 3D), fillet_too_large (r > the local wall: \
distance from an adjacent flat face to the nearest opposite face behind it) (warn); small_feature <1e-4 of the area (info).",
    ),
    (
        "contacts",
        "inspect what=contacts [near_gap=1] -> {pairs:[{a, b, kind, gap_mm|volume_mm3, method}], counts}. Every \
unordered part pair (sorted by name) is INTERFERING (overlap deeper than 0.01 mm; OCCT pairs: exact common volume, \
others: triangle test, volume when the boolean succeeds), CONTACT (closest distance <= 0.01 mm), NEAR_GAP \
(<= near_gap mm) or DISJOINT. eval check_interference:true makes an interfering pair with a changed part a gate \
failure (strict: rolled back; non-strict: warn).",
    ),
    (
        "print",
        "inspect what=print [part] [overhang_deg=45] [min_wall_mm=0.8] [build_volume_mm=[256,256,256]] -> \
{printable, watertight, manifold, overhang_area_mm2, overhang_triangles, worst_overhang_deg, min_wall_mm, \
bed_contact_area_mm2, bounds_mm, build_volume_mm, component_count, floating_components, findings:[{rule, \
severity, part, where, value, limit, hint}]}. Without part every part is checked as one assembly on a shared \
bed at the lowest z. printable is true iff no error. Rules (error): degenerate_triangles, not_watertight \
(boundary edges), non_manifold (edge on >2 faces), inconsistent_winding, inverted_shell (negative volume), \
bad_euler (odd V-E+F), exceeds_build_volume, floating_component (above the bed with nothing below). (warn): \
overhang (downward faces off the bed steeper than overhang_deg from vertical; 90 = flat ceiling), thin_wall \
(ray from each face into the material meets an opposing face closer than min_wall_mm), no_bed_contact, \
low_bed_contact (< 5% of the footprint, or height > 10x sqrt(contact)). OCCT parts are tessellated like a 3mf export.",
    ),
    (
        "uv",
        "inspect what=uv [part] [seam_angle_deg=30] [margin=0.01] [detail=full] -> {chart_count, seam_edge_count, \
triangle_count, uv_vertex_count, total_uv_area, coverage, packing_efficiency, texel_density (uv per mm), \
flipped_triangles, overlap, overlap_count, fallback_charts, conformal_distortion{mean,max}, \
area_distortion{min,max,mean}, stretch_l2, stretch_linf, per_part, charts:[{id, part, triangles, area_mm2, \
uv_area, bbox}]}; detail=full adds uv:[{name, vt, f}]. Without part every part shares one atlas. Seams: \
boundary, non-manifold or inconsistently wound edges and dihedral angles above seam_angle_deg (0..180). Charts \
grow from the largest triangle while normals stay within 60 deg of the seed, then a spanning-tree cut makes \
each a disk. Each chart is solved by LSCM (two farthest boundary pins, conjugate gradients; seed-plane \
projection if that fails: fallback_charts), scaled to its 3D area, rotated (never mirrored) and shelf-packed \
into [0,1]^2 with margin (0..0.25) around islands. Deterministic. export format=obj writes the same UVs.",
    ),
    (
        "tx",
        "tx op: checkpoint(name?) | rollback(name?: last checkpoint) | undo | redo | reset | status. Every committed \
eval is one undo step. Mutating ops return the diff of what changed plus {op, undo, redo, checkpoints}. \
Pass expected_rev to refuse stale edits.",
    ),
    (
        "asset_gen",
        "Compact multiplexed MCP tool `asset_gen` with `op`: generate_image | edit_image | image_to_3d | \
remove_bg | job_status | cancel_job | health. Direct `tools/call` aliases are also accepted: \
asset_generate_image, asset_edit_image, asset_image_to_3d, asset_remove_bg, asset_job_status, \
asset_cancel_job, asset_provider_health. Permission scopes: read_only allows `health` and `job_status`; \
scene_mutate is required for `generate_image`, `edit_image`, `image_to_3d`, `remove_bg`, and `cancel_job` \
(`--deny` blocks either `asset_gen` or individual alias names). Artifacts and inputs: `save_rel_path` and \
`source_path` require `--out DIR` and stay sandboxed beneath it (relative POSIX paths only; no `..`, absolute \
paths, backslashes, or symlinks; atomic temp+rename writes; extra artifacts append numeric suffixes; responses \
return `saved_path`, `saved_rel_path`, `byte_len`, `sha256_hex` and omit raw bytes; `source_path` is capped at \
16 MiB). Provider config: `forge-model serve --mcp --asset-gen-config PATH` or env `FORGE_ASSET_GEN_CONFIG` \
(precedence: CLI flag > env > offline default); optional env `FORGE_ASSET_GEN_PROVIDER` overrides the active \
provider ID. Config file must be a regular non-symlink UTF-8 JSON file <= 256 KiB (schema: 1, optional \
`active` and `fallback`: strict|fallback_to_offline|fallback_to_first_healthy, `providers` array with unique \
non-empty `id`, `kind`: offline|mock|diffusers_http|diffusers_subprocess|onnx_trt_cli|onnx_trt_http|comfyui, \
optional `display_name`, `endpoint`, `program`, `args`, `work_dir`, `timeout_ms`, `workflow_templates`). \
Unknown fields and secret/api_key/token fields are rejected and exit with code 2 before starting the server.",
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
    pub selector: Option<String>,
    pub full: bool,
    /// `contacts`: largest clearance reported as `NEAR_GAP` (mm).
    pub near_gap: Option<f64>,
    /// `print`: largest overhang from vertical (degrees, default 45).
    pub overhang_deg: Option<f64>,
    /// `print`: thinnest acceptable wall (mm, default 0.8).
    pub min_wall_mm: Option<f64>,
    /// `print`: printer build volume `[x, y, z]` (mm, default 256 cubed).
    pub build_volume_mm: Option<[f64; 3]>,
    /// `uv`: dihedral seam angle (degrees, default 30).
    pub seam_angle_deg: Option<f64>,
    /// `uv`: island gutter (UV units, default 0.01).
    pub margin: Option<f64>,
}

impl InspectRequest {
    /// The `print` options: defaults overridden by the request's fields.
    pub fn print_options(&self) -> crate::print_check::PrintCheckOptions {
        let d = crate::print_check::PrintCheckOptions::default();
        crate::print_check::PrintCheckOptions {
            overhang_deg: self.overhang_deg.unwrap_or(d.overhang_deg),
            min_wall_mm: self.min_wall_mm.unwrap_or(d.min_wall_mm),
            build_volume_mm: self.build_volume_mm.unwrap_or(d.build_volume_mm),
        }
    }

    /// The `uv` options: defaults overridden by the request's fields.
    pub fn uv_options(&self) -> crate::uv::UvOptions {
        let d = crate::uv::UvOptions::default();
        crate::uv::UvOptions {
            seam_angle_deg: self.seam_angle_deg.unwrap_or(d.seam_angle_deg),
            margin: self.margin.unwrap_or(d.margin),
        }
    }
}

fn unknown_part(session: &ModelSession, name: &str) -> ModelError {
    let hint = match crate::eval::nearest(name, session.state().parts.keys().map(String::as_str)) {
        Some(n) => format!("did you mean `{n}`?"),
        None => format!("parts: {}", session.part_names().join(", ")),
    };
    ModelError::new(ErrorCode::UnknownName, format!("unknown part `{name}`")).with_hint(hint)
}

/// The requested part, or the only part when none is named.
fn one_part(session: &ModelSession, part: Option<&str>, what: &str) -> Result<String, ModelError> {
    match part {
        Some(p) => Ok(p.to_string()),
        None => match session.part_names().as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(
                ModelError::new(ErrorCode::UnknownName, "the session has no parts")
                    .with_hint("create one with eval first"),
            ),
            many => Err(ModelError::new(
                ErrorCode::BadArgument,
                format!("inspect {what} needs `part`"),
            )
            .with_hint(format!("parts: {}", many.join(", ")))),
        },
    }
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
        "features" => {
            let name = one_part(session, req.part.as_deref(), "features")?;
            let p = session
                .part(&name)
                .ok_or_else(|| unknown_part(session, &name))?;
            let (mut v, cached) = session.cached_features(p.uid, || {
                let t = crate::select::topo::build(&p.body, &p.prov.feats)?;
                let wall = crate::features::wall_thickness(&p.body)?;
                Ok(crate::features::report(&name, p, &t, wall))
            })?;
            if let JsonValue::Object(m) = &mut v {
                m.insert("rev".into(), JsonValue::Int(session.rev() as i64));
                if cached {
                    m.insert("cached".into(), JsonValue::Bool(true));
                }
            }
            Ok(v)
        }
        "lint" => {
            let names = match &req.part {
                Some(n) => {
                    session.part(n).ok_or_else(|| unknown_part(session, n))?;
                    vec![n.clone()]
                }
                None => session.part_names(),
            };
            let mut findings = Vec::new();
            for name in names {
                let Some(p) = session.part(&name) else {
                    continue;
                };
                let t = crate::select::topo::build(&p.body, &p.prov.feats)?;
                let wall = crate::features::wall_thickness(&p.body)?;
                findings.extend(crate::lint::lint_part(&name, p, &t, wall));
            }
            Ok(crate::lint::render(findings))
        }
        "select" => {
            let text = req.selector.as_deref().ok_or_else(|| {
                ModelError::new(ErrorCode::BadArgument, "inspect select needs `selector`")
                    .with_hint("e.g. {what:\"select\", part:\"plate\", selector:\"top.outer_rim\"}")
            })?;
            let sel = crate::eval::parse_selector(session.state(), text)?;
            let (root, rest) = sel.split_part();
            let rest = rest.unwrap_or_else(|| Sel::Word("faces".into()));
            let name = match (root, &req.part) {
                (Some(r), Some(p)) if &r != p => {
                    return Err(ModelError::new(
                        ErrorCode::BadArgument,
                        format!("selector names part `{r}` but part is `{p}`"),
                    )
                    .with_hint("drop one of them"));
                }
                (Some(r), _) => r,
                (None, p) => one_part(session, p.as_deref(), "select")?,
            };
            let p = session
                .part(&name)
                .ok_or_else(|| unknown_part(session, &name))?;
            let t = crate::select::topo::build(&p.body, &p.prov.feats)?;
            let r = Resolver {
                topo: &t,
                feats: &p.prov.feats,
                part: &name,
            };
            let kind = r.natural_kind(&rest)?;
            let mut v = r.dry_run(&rest, kind)?;
            if let JsonValue::Object(m) = &mut v {
                m.insert("rev".into(), JsonValue::Int(session.rev() as i64));
            }
            Ok(v)
        }
        "contacts" => {
            if let Some(n) = &req.part {
                session.part(n).ok_or_else(|| unknown_part(session, n))?;
            }
            let opts = crate::contacts::ContactOptions {
                near_gap_mm: req.near_gap.unwrap_or(crate::contacts::NEAR_GAP_MM),
                ..crate::contacts::ContactOptions::default()
            };
            crate::contacts::report(session, req.part.as_deref(), &opts)
        }
        "print" => {
            if let Some(n) = &req.part {
                session.part(n).ok_or_else(|| unknown_part(session, n))?;
            }
            crate::print_check::check_session(session, req.part.as_deref(), &req.print_options())
        }
        "uv" => {
            if let Some(n) = &req.part {
                session.part(n).ok_or_else(|| unknown_part(session, n))?;
            }
            crate::uv::report(session, req.part.as_deref(), &req.uv_options(), req.full)
        }
        other => Err(ModelError::new(
            ErrorCode::BadArgument,
            format!("unknown inspect target `{other}`"),
        )
        .with_hint(
            "what: part | history | kernel | features | lint | select | contacts | print | uv | topics",
        )),
    }
}
