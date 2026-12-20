//! Exact B-rep adapter over `brep_kernel::occt_native::OcctShape`.
//!
//! The OCCT C-ABI bridge is loaded at runtime by `brep_kernel`. [`available`] probes it once per
//! process; when it is missing the session's `brep` kernel runs on the faceted backend instead.

use std::sync::OnceLock;

use brep_kernel::occt_native::{
    OcctPlane, OcctProfile2D, OcctProfileLoop2D, OcctShape, StepWriteSchema, StepWriteUnit,
    occt_version,
};
use mesh_kernel::halfedge::Mesh;

use super::mesh::BoolKind;
use crate::error::{ErrorCode, ModelError};

/// Linear tessellation deflection (mm) for STL export and B-rep -> mesh conversion.
pub const LIN_DEFLECTION_MM: f64 = 0.05;
/// Angular tessellation deflection (radians).
pub const ANG_DEFLECTION_RAD: f64 = 0.25;
const WELD_TOL_MM: f64 = 1e-7;

static PROBE: OnceLock<Result<String, String>> = OnceLock::new();

fn probe() -> &'static Result<String, String> {
    PROBE.get_or_init(|| match occt_version() {
        Ok(v) => Ok(v.full),
        Err(e) => Err(e.to_string()),
    })
}

/// True when the OCCT bridge loaded and answered a version query.
pub fn available() -> bool {
    probe().is_ok()
}

/// OCCT version string, or the load failure reason.
pub fn status() -> Result<&'static str, &'static str> {
    match probe() {
        Ok(v) => Ok(v.as_str()),
        Err(e) => Err(e.as_str()),
    }
}

fn kerr(op: &str, e: impl std::fmt::Display) -> ModelError {
    let hint = match op {
        "union" | "cut" | "intersect" => {
            "check that both operands are closed solids and overlap as intended"
        }
        "extrude" | "revolve" | "revolve profile" => {
            "profiles must be simple (non-self-intersecting) polygons"
        }
        "tessellate" | "tessellation to mesh" => "try a larger tol in to_mesh(tol=...)",
        _ => "check the dimensions passed to this operation",
    };
    ModelError::new(ErrorCode::KernelError, format!("OCCT {op}: {e}")).with_hint(hint)
}

pub fn make_box(origin: [f64; 3], size: [f64; 3]) -> Result<OcctShape, ModelError> {
    OcctShape::box_at_mm(origin, size).map_err(|e| kerr("box", e))
}

pub fn make_cylinder(base: [f64; 3], radius: f64, height: f64) -> Result<OcctShape, ModelError> {
    OcctShape::cylinder_mm(base, [0.0, 0.0, 1.0], radius, height).map_err(|e| kerr("cylinder", e))
}

pub fn make_sphere(center: [f64; 3], radius: f64) -> Result<OcctShape, ModelError> {
    OcctShape::sphere_mm(center, radius).map_err(|e| kerr("sphere", e))
}

pub fn make_prism(profile: &[[f64; 2]], z0: f64, height: f64) -> Result<OcctShape, ModelError> {
    OcctShape::prism_polygon(&OcctPlane::xy_at_z(z0), profile, height)
        .map_err(|e| kerr("extrude", e))
}

/// Revolves an `(r, z)` profile drawn on the XZ plane about the world Z axis.
pub fn make_revolve(profile_rz: &[[f64; 2]], angle_rad: f64) -> Result<OcctShape, ModelError> {
    // XZ plane: local u -> world +X (radius), local v -> world +Z (height).
    let plane = OcctPlane::new([0.0; 3], [0.0, -1.0, 0.0], [1.0, 0.0, 0.0])
        .map_err(|e| kerr("revolve plane", e))?;
    let outer = OcctProfileLoop2D::polygon(profile_rz).map_err(|e| kerr("revolve profile", e))?;
    let profile = OcctProfile2D::new(plane, outer);
    OcctShape::revol_profile(&profile, [0.0; 3], [0.0, 0.0, 1.0], angle_rad)
        .map_err(|e| kerr("revolve", e))
}

pub fn translate(s: &OcctShape, d: [f64; 3]) -> Result<OcctShape, ModelError> {
    s.translate(d).map_err(|e| kerr("move", e))
}

pub fn rotate(
    s: &OcctShape,
    origin: [f64; 3],
    axis: [f64; 3],
    angle_rad: f64,
) -> Result<OcctShape, ModelError> {
    s.rotate(origin, axis, angle_rad)
        .map_err(|e| kerr("rotate", e))
}

/// Serial (deterministic) OCCT boolean.
pub fn boolean(a: &OcctShape, b: &OcctShape, kind: BoolKind) -> Result<OcctShape, ModelError> {
    let r = match kind {
        BoolKind::Union => a.fuse(b, false),
        BoolKind::Cut => a.cut(b, false),
        BoolKind::Intersect => a.common(b, false),
    };
    r.map_err(|e| kerr(kind.name(), e))
}

pub fn step_bytes(s: &OcctShape, schema: StepWriteSchema) -> Result<Vec<u8>, ModelError> {
    s.to_step_bytes(schema, StepWriteUnit::Mm)
        .map_err(|e| kerr("STEP export", e))
}

pub fn stl_bytes(s: &OcctShape) -> Result<Vec<u8>, ModelError> {
    let t = s
        .tessellate(LIN_DEFLECTION_MM, ANG_DEFLECTION_RAD, false, WELD_TOL_MM)
        .map_err(|e| kerr("tessellate", e))?;
    Ok(t.to_binary_stl())
}

/// Serial OCCT tessellation as world-space triangles (no half-edge conversion, so open or
/// non-manifold tessellations still render).
pub fn triangle_soup(s: &OcctShape, lin_deflection: f64) -> Result<Vec<[[f64; 3]; 3]>, ModelError> {
    let t = s
        .tessellate(lin_deflection, ANG_DEFLECTION_RAD, false, WELD_TOL_MM)
        .map_err(|e| kerr("tessellate", e))?;
    let p = |i: usize| -> Option<[f64; 3]> {
        let v = t.vertices.get(i)?;
        Some([v.x, v.y, v.z])
    };
    t.triangles
        .iter()
        .map(|tri| match (p(tri[0]), p(tri[1]), p(tri[2])) {
            (Some(a), Some(b), Some(c)) => Ok([a, b, c]),
            _ => Err(kerr("tessellate", "triangle index out of range")),
        })
        .collect()
}

/// One-way B-rep -> half-edge mesh tessellation.
pub fn to_mesh(s: &OcctShape, lin_deflection: f64) -> Result<Mesh, ModelError> {
    let t = s
        .tessellate(lin_deflection, ANG_DEFLECTION_RAD, false, WELD_TOL_MM)
        .map_err(|e| kerr("tessellate", e))?;
    t.to_halfedge_mesh()
        .map_err(|e| kerr("tessellation to mesh", e))
}

/// Cylinder from `base` along unit `axis`.
pub fn make_cylinder_axis(
    base: [f64; 3],
    axis: [f64; 3],
    radius: f64,
    height: f64,
) -> Result<OcctShape, ModelError> {
    OcctShape::cylinder_mm(base, axis, radius, height).map_err(|e| kerr("cylinder", e))
}

fn blend_err(op: &str, e: impl std::fmt::Display) -> ModelError {
    ModelError::new(ErrorCode::KernelError, format!("OCCT {op}: {e}")).with_hint(format!(
        "use a smaller {} or select fewer edges (dry-run with inspect what=select)",
        if op == "fillet" { "r" } else { "d" }
    ))
}

/// Fillets edges by `inspect_edges` id.
pub fn fillet_edges(s: &OcctShape, ids: &[u32], r: f64) -> Result<OcctShape, ModelError> {
    s.fillet_edges_by_indices(ids, r)
        .map_err(|e| blend_err("fillet", e))
}

/// Chamfers edges by `inspect_edges` id.
pub fn chamfer_edges(s: &OcctShape, ids: &[u32], d: f64) -> Result<OcctShape, ModelError> {
    s.chamfer_edges_by_indices(ids, d)
        .map_err(|e| blend_err("chamfer", e))
}

/// Rebuilds a shape from its construction recipe (used to mirror OCCT bodies).
pub fn build(r: &crate::prov::Recipe) -> Result<OcctShape, ModelError> {
    use crate::prov::{Recipe, Xf};
    match r {
        Recipe::Box { origin, size } => make_box(*origin, *size),
        Recipe::Cyl { base, axis, r, h } => make_cylinder_axis(*base, *axis, *r, *h),
        Recipe::Sphere { c, r } => make_sphere(*c, *r),
        Recipe::Prism {
            origin,
            normal,
            x_axis,
            profile,
            vector,
        } => {
            let plane =
                OcctPlane::new(*origin, *normal, *x_axis).map_err(|e| kerr("extrude", e))?;
            let pts = super::mesh::ccw_profile(profile)?;
            let outer = OcctProfileLoop2D::polygon(&pts).map_err(|e| kerr("extrude", e))?;
            OcctShape::prism_profile(&OcctProfile2D::new(plane, outer), *vector)
                .map_err(|e| kerr("extrude", e))
        }
        Recipe::Revolve {
            origin,
            normal,
            x_axis,
            profile,
            axis_origin,
            axis_dir,
            angle_rad,
        } => {
            let plane =
                OcctPlane::new(*origin, *normal, *x_axis).map_err(|e| kerr("revolve", e))?;
            let pts = super::mesh::ccw_profile(profile)?;
            let outer = OcctProfileLoop2D::polygon(&pts).map_err(|e| kerr("revolve", e))?;
            OcctShape::revol_profile(
                &OcctProfile2D::new(plane, outer),
                *axis_origin,
                *axis_dir,
                *angle_rad,
            )
            .map_err(|e| kerr("revolve", e))
        }
        Recipe::Bool(kind, a, b) => boolean(&build(a)?, &build(b)?, *kind),
        Recipe::Xf(inner, xf) => {
            let s = build(inner)?;
            match *xf {
                Xf::Translate(d) => translate(&s, d),
                Xf::Rotate { origin, axis, rad } => rotate(&s, origin, axis, rad),
                Xf::Mirror { .. } => Err(ModelError::new(
                    ErrorCode::KernelError,
                    "internal: unexpanded mirror in recipe",
                )),
            }
        }
        Recipe::Fillet { base, mids, r } => build(base)?
            .fillet_edges_by_midpoints(mids, 1e-4, *r)
            .map_err(|e| blend_err("fillet", e)),
        Recipe::Chamfer { base, mids, d } => build(base)?
            .chamfer_edges_by_midpoints(mids, 1e-4, *d)
            .map_err(|e| blend_err("chamfer", e)),
    }
}
