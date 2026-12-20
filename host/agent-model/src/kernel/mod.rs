//! Dual-kernel bodies.
//!
//! Every part carries a kernel tag: `brep` (default, exact CAD) or `mesh` (opt-in triangle mesh).
//! The `brep` kernel runs on OCCT (`OcctShape`) when the native bridge loads, otherwise on the
//! faceted backend (closed planar-faced B-rep built from `mesh_kernel` CSG, exported through
//! `brep_kernel::step`). Conversion is one-way: brep -> mesh via [`Body::to_mesh`].

pub mod blend;
pub mod csg;
pub mod faceted;
pub mod mesh;
pub mod occt;

use std::rc::Rc;

use brep_kernel::occt_native::{OcctShape, StepWriteSchema};
use mesh_kernel::halfedge::Mesh;

pub use mesh::BoolKind;

use crate::error::{ErrorCode, ModelError};

/// Kernel tag of a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum KernelTag {
    #[default]
    Brep,
    Mesh,
}

impl KernelTag {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Brep => "brep",
            Self::Mesh => "mesh",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "brep" => Some(Self::Brep),
            "mesh" => Some(Self::Mesh),
            _ => None,
        }
    }
}

/// Backend selection for the `brep` kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrepBackend {
    /// OCCT when the native bridge loads, faceted otherwise.
    #[default]
    Auto,
    /// Require OCCT; creating brep parts fails when the bridge is missing.
    Occt,
    /// Always use the faceted backend (pure Rust, no native code).
    Faceted,
}

impl BrepBackend {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "occt" => Some(Self::Occt),
            "faceted" => Some(Self::Faceted),
            _ => None,
        }
    }
}

/// Concrete evaluation engine of a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Occt,
    Faceted,
    Mesh,
}

impl Engine {
    pub fn kernel(self) -> KernelTag {
        match self {
            Self::Occt | Self::Faceted => KernelTag::Brep,
            Self::Mesh => KernelTag::Mesh,
        }
    }

    pub fn backend_name(self) -> &'static str {
        match self {
            Self::Occt => "occt",
            Self::Faceted => "faceted",
            Self::Mesh => "mesh",
        }
    }

    /// Resolves the engine for new parts of `kernel` under `backend` policy.
    pub fn resolve(kernel: KernelTag, backend: BrepBackend) -> Result<Self, ModelError> {
        match kernel {
            KernelTag::Mesh => Ok(Self::Mesh),
            KernelTag::Brep => match backend {
                BrepBackend::Faceted => Ok(Self::Faceted),
                BrepBackend::Auto => Ok(if occt::available() {
                    Self::Occt
                } else {
                    Self::Faceted
                }),
                BrepBackend::Occt => {
                    if occt::available() {
                        Ok(Self::Occt)
                    } else {
                        Err(ModelError::new(
                            ErrorCode::KernelError,
                            format!(
                                "OCCT bridge unavailable: {}",
                                occt::status().err().unwrap_or("unknown")
                            ),
                        )
                        .with_hint("stage the OCCT bridge or start with --brep-backend auto"))
                    }
                }
            },
        }
    }
}

/// An immutable, cheaply shared solid body.
#[derive(Clone)]
pub enum Body {
    Occt(Rc<OcctShape>),
    Faceted(Rc<Mesh>),
    Mesh(Rc<Mesh>),
}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Body::{}", self.engine().backend_name())
    }
}

/// Geometry facts for a body (mm, mm^2, mm^3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Summary {
    pub engine: Engine,
    pub bbox_min: [f64; 3],
    pub bbox_max: [f64; 3],
    pub volume_mm3: f64,
    pub area_mm2: f64,
    pub faces: u64,
    pub edges: u64,
    pub solids: u64,
    pub valid: bool,
    pub closed: bool,
    /// Triangle count (mesh-backed engines only).
    pub triangles: Option<u64>,
    /// Euler characteristic (mesh-backed engines only).
    pub euler: Option<i64>,
    /// Degenerate triangles (mesh-backed engines only).
    pub degenerate: u64,
}

impl Summary {
    /// Invariant-gate findings; empty when the body is a valid closed solid.
    pub fn gate_findings(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self.engine {
            Engine::Occt => {
                if !self.valid {
                    out.push("B-rep check failed (shape is not valid)".to_string());
                }
                if self.solids < 1 {
                    out.push("result has no solid".to_string());
                }
                if !self.closed {
                    out.push("not a closed solid".to_string());
                }
            }
            Engine::Faceted | Engine::Mesh => {
                if !self.valid {
                    out.push("mesh has non-finite coordinates".to_string());
                }
                if !self.closed {
                    out.push("mesh is not watertight".to_string());
                }
                if self.degenerate > 0 {
                    out.push(format!("{} degenerate triangles", self.degenerate));
                }
            }
        }
        if self.volume_mm3.is_nan() || self.volume_mm3 <= 0.0 {
            out.push(format!("non-positive volume {:.3} mm3", self.volume_mm3));
        }
        out
    }
}

/// Triangle-solid boolean: `mesh_kernel::boolean` (exact predicates) first; when it refuses a
/// coplanar or touching configuration, the BSP polygon CSG in [`csg`] handles it.
fn tri_boolean(a: &Mesh, b: &Mesh, kind: BoolKind) -> Result<Mesh, ModelError> {
    let result = match mesh::boolean_op(a, b, kind) {
        Ok(m) => Ok(m),
        Err(first) => csg::boolean(a, b, kind).map_err(|second| {
            ModelError::new(
                ErrorCode::KernelError,
                format!("{}; coplanar fallback: {}", first.message, second.message),
            )
            .with_hint(second.hint.or(first.hint).unwrap_or_default())
        }),
    };
    // Clean-up keeps the surface: weld 1e-9 mm near-duplicates, then flip zero-area caps.
    result.map(|m| mesh::remove_caps(mesh::weld_close(m, 1e-9)))
}

fn need_brep(op: &str) -> ModelError {
    ModelError::new(
        ErrorCode::RequiresBrep,
        format!("{op} requires the brep kernel"),
    )
    .with_hint("create the part under `kernel brep` (mesh -> brep conversion is not supported)")
}

impl Body {
    pub fn engine(&self) -> Engine {
        match self {
            Self::Occt(_) => Engine::Occt,
            Self::Faceted(_) => Engine::Faceted,
            Self::Mesh(_) => Engine::Mesh,
        }
    }

    pub fn kernel(&self) -> KernelTag {
        self.engine().kernel()
    }

    fn tri(engine: Engine, mesh: Mesh) -> Self {
        match engine {
            Engine::Mesh => Self::Mesh(Rc::new(mesh)),
            _ => Self::Faceted(Rc::new(mesh)),
        }
    }

    fn triangles(&self) -> Option<&Mesh> {
        match self {
            Self::Occt(_) => None,
            Self::Faceted(m) | Self::Mesh(m) => Some(m),
        }
    }

    pub fn make_box(engine: Engine, origin: [f64; 3], size: [f64; 3]) -> Result<Self, ModelError> {
        match engine {
            Engine::Occt => Ok(Self::Occt(Rc::new(occt::make_box(origin, size)?))),
            _ => Ok(Self::tri(engine, mesh::box_mesh(origin, size)?)),
        }
    }

    pub fn make_cylinder(
        engine: Engine,
        base: [f64; 3],
        radius: f64,
        height: f64,
    ) -> Result<Self, ModelError> {
        match engine {
            Engine::Occt => Ok(Self::Occt(Rc::new(occt::make_cylinder(
                base, radius, height,
            )?))),
            _ => Ok(Self::tri(
                engine,
                mesh::cylinder_mesh(base, radius, height)?,
            )),
        }
    }

    /// Cylinder from `base` along unit `axis` (any direction).
    pub fn make_cylinder_axis(
        engine: Engine,
        base: [f64; 3],
        axis: [f64; 3],
        radius: f64,
        height: f64,
    ) -> Result<Self, ModelError> {
        match engine {
            Engine::Occt => Ok(Self::Occt(Rc::new(occt::make_cylinder_axis(
                base, axis, radius, height,
            )?))),
            _ => {
                let u = crate::prov::perp(axis);
                let v = crate::prov::cross(axis, u);
                let m = mesh::cylinder_mesh([0.0; 3], radius, height)?;
                Ok(Self::tri(engine, mesh::frame_map(&m, base, u, v, axis)?))
            }
        }
    }

    /// Wraps a triangle mesh built for `engine` (faceted or mesh).
    pub fn from_triangles(engine: Engine, mesh: Mesh) -> Result<Self, ModelError> {
        match engine {
            Engine::Occt => Err(ModelError::new(
                ErrorCode::KernelError,
                "internal: triangle tool for an OCCT body",
            )),
            _ => Ok(Self::tri(engine, mesh)),
        }
    }

    /// Reflection across `coord[axis] = at`. OCCT bodies are rebuilt from their recipe.
    pub fn mirror(
        &self,
        axis: usize,
        at: f64,
        recipe: Option<&crate::prov::Recipe>,
    ) -> Result<Self, ModelError> {
        match self {
            Self::Occt(_) => {
                let r = recipe.ok_or_else(|| {
                    ModelError::new(
                        ErrorCode::Unsupported,
                        "this OCCT body has no construction recipe to mirror",
                    )
                    .with_hint("build the part with DSL operations, then mirror it")
                })?;
                Ok(Self::Occt(Rc::new(occt::build(&r.mirrored(axis, at))?)))
            }
            Self::Faceted(m) | Self::Mesh(m) => {
                Ok(Self::tri(self.engine(), mesh::reflect(m, axis, at)?))
            }
        }
    }

    pub fn make_sphere(engine: Engine, center: [f64; 3], radius: f64) -> Result<Self, ModelError> {
        match engine {
            Engine::Occt => Ok(Self::Occt(Rc::new(occt::make_sphere(center, radius)?))),
            _ => Ok(Self::tri(engine, mesh::sphere_mesh(center, radius)?)),
        }
    }

    pub fn make_prism(
        engine: Engine,
        profile: &[[f64; 2]],
        z0: f64,
        height: f64,
    ) -> Result<Self, ModelError> {
        match engine {
            Engine::Occt => {
                let pts = mesh::ccw_profile(profile)?;
                Ok(Self::Occt(Rc::new(occt::make_prism(&pts, z0, height)?)))
            }
            Engine::Faceted => Ok(Self::tri(engine, mesh::prism_mesh(profile, z0, height)?)),
            Engine::Mesh => Err(need_brep("extrude")),
        }
    }

    pub fn make_revolve(
        engine: Engine,
        profile_rz: &[[f64; 2]],
        angle_deg: f64,
    ) -> Result<Self, ModelError> {
        match engine {
            Engine::Occt => {
                if profile_rz.iter().any(|p| p[0] < 0.0) {
                    return Err(ModelError::new(
                        ErrorCode::BadArgument,
                        "revolve profile must have r >= 0 (it may touch but not cross the Z axis)",
                    ));
                }
                let pts = mesh::ccw_profile(profile_rz)?;
                Ok(Self::Occt(Rc::new(occt::make_revolve(
                    &pts,
                    angle_deg.to_radians(),
                )?)))
            }
            Engine::Faceted => Ok(Self::tri(engine, mesh::lathe_mesh(profile_rz, angle_deg)?)),
            Engine::Mesh => Err(need_brep("revolve")),
        }
    }

    pub fn translate(&self, d: [f64; 3]) -> Result<Self, ModelError> {
        match self {
            Self::Occt(s) => Ok(Self::Occt(Rc::new(occt::translate(s, d)?))),
            Self::Faceted(m) | Self::Mesh(m) => Ok(Self::tri(
                self.engine(),
                mesh::map_vertices(m, |p| [p[0] + d[0], p[1] + d[1], p[2] + d[2]])?,
            )),
        }
    }

    pub fn rotate(
        &self,
        origin: [f64; 3],
        axis: [f64; 3],
        angle_deg: f64,
    ) -> Result<Self, ModelError> {
        let rad = angle_deg.to_radians();
        match self {
            Self::Occt(s) => Ok(Self::Occt(Rc::new(occt::rotate(s, origin, axis, rad)?))),
            Self::Faceted(m) | Self::Mesh(m) => Ok(Self::tri(
                self.engine(),
                mesh::map_vertices(m, |p| mesh::rotate_point(p, origin, axis, rad))?,
            )),
        }
    }

    pub fn boolean(&self, other: &Self, kind: BoolKind) -> Result<Self, ModelError> {
        if self.engine() != other.engine() {
            let code = if self.kernel() != other.kernel() {
                ErrorCode::KernelMismatch
            } else {
                ErrorCode::KernelError
            };
            return Err(ModelError::new(
                code,
                format!(
                    "{} mixes {} and {} bodies",
                    kind.name(),
                    self.engine().backend_name(),
                    other.engine().backend_name()
                ),
            )
            .with_hint("convert the brep operand first: other = other | to_mesh()"));
        }
        match (self, other) {
            (Self::Occt(a), Self::Occt(b)) => Ok(Self::Occt(Rc::new(occt::boolean(a, b, kind)?))),
            (Self::Faceted(a), Self::Faceted(b)) | (Self::Mesh(a), Self::Mesh(b)) => {
                Ok(Self::tri(self.engine(), tri_boolean(a, b, kind)?))
            }
            _ => Err(ModelError::new(
                ErrorCode::KernelMismatch,
                "operand kernels differ",
            )),
        }
    }

    /// Welds triangle-body vertices closer than `tol` (mm) and drops the caps that collapse;
    /// unchanged when that would open the surface. OCCT bodies are returned as they are.
    pub fn welded(&self, tol: f64) -> Self {
        match self {
            Self::Occt(_) => self.clone(),
            Self::Faceted(m) | Self::Mesh(m) => Self::tri(
                self.engine(),
                mesh::remove_caps(mesh::weld_close((**m).clone(), tol)),
            ),
        }
    }

    /// One-way B-rep -> mesh conversion. Mesh bodies are returned unchanged.
    pub fn to_mesh(&self, lin_deflection: f64) -> Result<Self, ModelError> {
        match self {
            Self::Occt(s) => Ok(Self::Mesh(Rc::new(occt::to_mesh(s, lin_deflection)?))),
            Self::Faceted(m) => Ok(Self::Mesh(m.clone())),
            Self::Mesh(_) => Ok(self.clone()),
        }
    }

    pub fn summary(&self) -> Result<Summary, ModelError> {
        self.summary_inner().map_err(|e| {
            ModelError::new(
                ErrorCode::KernelError,
                format!("result is not a usable solid: {}", e.message),
            )
            .with_hint(
                "the operation produced an empty or invalid body; check that operands overlap",
            )
        })
    }

    fn summary_inner(&self) -> Result<Summary, ModelError> {
        match self {
            Self::Occt(s) => {
                let valid = s.is_valid().map_err(ModelError::from)?;
                let c = s.counts().map_err(ModelError::from)?;
                let mp = s.mass_properties().map_err(ModelError::from)?;
                Ok(Summary {
                    engine: Engine::Occt,
                    bbox_min: mp.bbox_min,
                    bbox_max: mp.bbox_max,
                    volume_mm3: mp.volume_mm3,
                    area_mm2: mp.surface_area_mm2,
                    faces: u64::from(c.faces),
                    edges: u64::from(c.edges),
                    solids: u64::from(c.solids),
                    valid,
                    closed: c.is_closed_solid,
                    triangles: None,
                    euler: None,
                    degenerate: 0,
                })
            }
            Self::Faceted(m) | Self::Mesh(m) => {
                let st = mesh::stats(m);
                let (faces, edges) = if self.engine() == Engine::Faceted {
                    let (f, e) = mesh::planar_region_counts(m);
                    (f as u64, e as u64)
                } else {
                    (st.triangles as u64, (st.triangles as u64 * 3) / 2)
                };
                Ok(Summary {
                    engine: self.engine(),
                    bbox_min: st.bbox_min,
                    bbox_max: st.bbox_max,
                    volume_mm3: st.volume_mm3,
                    area_mm2: st.area_mm2,
                    faces,
                    edges,
                    solids: u64::from(st.watertight && st.volume_mm3 > 0.0),
                    valid: st.finite,
                    closed: st.watertight,
                    triangles: Some(st.triangles as u64),
                    euler: Some(i64::try_from(st.euler).unwrap_or(i64::MIN)),
                    degenerate: st.degenerate as u64,
                })
            }
        }
    }

    /// STEP bytes (brep kernel only).
    pub fn step_bytes(&self, schema: StepWriteSchema) -> Result<Vec<u8>, ModelError> {
        match self {
            Self::Occt(s) => occt::step_bytes(s, schema),
            Self::Faceted(m) => {
                if schema != StepWriteSchema::Ap214Is {
                    return Err(ModelError::new(
                        ErrorCode::Unsupported,
                        "the faceted brep backend writes STEP AP214 only",
                    )
                    .with_hint(
                        "use step_schema ap214, or run with the OCCT bridge for ap203/ap242",
                    ));
                }
                faceted::step_bytes(m)
            }
            Self::Mesh(_) => Err(ModelError::new(
                ErrorCode::RequiresBrep,
                "STEP export requires the brep kernel",
            )
            .with_hint("export mesh parts as stl")),
        }
    }

    /// Binary STL bytes (mm).
    pub fn stl_bytes(&self) -> Result<Vec<u8>, ModelError> {
        match self {
            Self::Occt(s) => occt::stl_bytes(s),
            Self::Faceted(m) | Self::Mesh(m) => Ok(mesh::to_binary_stl(m)),
        }
    }

    /// World-space triangles of the body (mm). OCCT bodies are tessellated with
    /// `lin_deflection` (mm, serial meshing, so the result is deterministic); mesh-backed
    /// bodies return their own triangles.
    pub fn triangle_soup(&self, lin_deflection: f64) -> Result<Vec<[[f64; 3]; 3]>, ModelError> {
        match self {
            Self::Occt(s) => occt::triangle_soup(s, lin_deflection),
            Self::Faceted(m) | Self::Mesh(m) => Ok(mesh_triangles(m)),
        }
    }

    /// Underlying triangle mesh for mesh-backed engines.
    pub fn mesh(&self) -> Option<&Mesh> {
        self.triangles()
    }

    /// Underlying OCCT shape for the OCCT engine.
    pub fn occt_shape(&self) -> Option<&OcctShape> {
        match self {
            Self::Occt(s) => Some(s),
            _ => None,
        }
    }
}

/// World-space triangles of a half-edge mesh, in face order.
pub fn mesh_triangles(m: &Mesh) -> Vec<[[f64; 3]; 3]> {
    let (verts, tris) = m.to_triangles();
    let p = |i: usize| {
        let v = verts[i];
        [v.x, v.y, v.z]
    };
    tris.iter().map(|t| [p(t[0]), p(t[1]), p(t[2])]).collect()
}
