//! Adapts the open CAD solid to tetrahedral meshing and FEM.
//!
//! [`run_open_cad_part_fem`] tessellates the live OCCT part, fills the closed surface with
//! `fem::voxel_mesh`, applies supports and loads picked by geometric region, solves linear
//! static elasticity and writes a JSON report and a VTK result mesh.
//!
//! # Accuracy
//!
//! The mesh is a **voxel approximation** of the part: its boundary is stair-stepped, its volume
//! differs from the part's, and surface stress on it is approximate. The report states the
//! volume error and carries `fem`'s stress warning; no safety factor is derived from the peak
//! stress because that value does not converge at the steps.
//!
//! # Units
//!
//! Regions and geometry are in the CAD frame in millimetres. The solve, the VTK file and all
//! fields ending in `_m`, `_n` or `_pa` are SI.
//!
//! Without a live OCCT solid the adapter refuses: it never substitutes other geometry. This
//! module only uses public workspace-crate APIs, so it can be compiled standalone.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetId, AssetKind};
use brep_kernel::occt_native::loaded_bin_dir;
use fem::voxel_mesh::{VoxelMeshError, VoxelMeshReport, VoxelResolution, voxel_tet_mesh};
use fem::{
    ElasticMaterial, FemConfig, TetElasticProblem, TetElasticSolution, TetMesh, TractionFace, Vec3,
    solve_tet3d_elasticity_general,
};
use foundation::json::{JsonValue, to_json_pretty};
use foundation::sha256::sha256_hex;
use parametric_cad::occt::{OcctPartEval, OcctPartSession};

/// Schema identifier of the JSON report.
pub const CAD_SOLID_FEM_SCHEMA: &str = "forge.cad.solid_fem.v1";
/// URI prefix of the artifacts registered in [`AssetDb`].
pub const CAD_SOLID_FEM_URI_PREFIX: &str = "cad://solid_fem";
/// Longest accepted run name, in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Longest accepted support, load or material label, in bytes.
pub const MAX_LABEL_LEN: usize = 64;
/// Largest accepted system, matching the CAD-FEM bridge's limit for the direct solver.
pub const MAX_DOFS: usize = 65_536;

/// Largest accepted relative force or moment imbalance of a solution.
const EQUILIBRIUM_REL_TOL: f64 = 1e-6;
/// Slack when testing nodes against a region, relative to the smallest cell edge.
const REGION_TOL_CELLS: f64 = 1e-6;
const M_PER_MM: f64 = 1e-3;

/// Why the open CAD solid could not be analysed. Nothing is written on error.
#[derive(Debug, Clone, PartialEq)]
pub enum CadSolidFemError {
    /// A caller stopped the study at a phase boundary before publication.
    Cancelled,
    /// The part has no live OCCT solid because the native OCCT library is missing or was
    /// missing when the part was opened.
    OcctUnavailable { part_id: String, reason: String },
    /// OCCT is present but could not tessellate the part.
    Tessellation(String),
    /// The surface is open or otherwise cannot be filled with voxels.
    Mesh(VoxelMeshError),
    /// The voxel mesh fell apart into bodies that are not connected to each other.
    DisconnectedMesh { bodies: usize },
    /// The run name, material, supports or loads are invalid.
    InvalidSpec(String),
    /// A support or load region selects nothing on the mesh boundary.
    EmptyRegion {
        kind: &'static str,
        name: String,
        region: String,
    },
    /// The FEM solve failed or its result is not in equilibrium.
    Solve(String),
    /// Encoding the report or registering the artifacts failed.
    Publish(String),
    /// The artifacts could not be written.
    Io { path: PathBuf, message: String },
}

impl fmt::Display for CadSolidFemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::OcctUnavailable { part_id, reason } => write!(
                f,
                "CAD part `{part_id}` has no live OCCT solid to mesh ({reason}); \
                 no substitute geometry is used"
            ),
            Self::Tessellation(m) => write!(f, "cannot tessellate the CAD part: {m}"),
            Self::Mesh(e) => write!(f, "cannot mesh the CAD surface: {e}"),
            Self::DisconnectedMesh { bodies } => write!(
                f,
                "the voxel mesh has {bodies} unconnected bodies: use a finer resolution, or \
                 analyse separate solids one at a time"
            ),
            Self::InvalidSpec(m) => write!(f, "invalid CAD solid FEM input: {m}"),
            Self::EmptyRegion { kind, name, region } => write!(
                f,
                "{kind} `{name}` selects nothing on the mesh boundary ({region}); \
                 the voxel boundary can lie up to a cell away from the CAD surface"
            ),
            Self::Solve(m) => write!(f, "FEM solve failed: {m}"),
            Self::Publish(m) => write!(f, "cannot publish FEM artifacts: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at `{}`: {message}", path.display()),
        }
    }
}

impl std::error::Error for CadSolidFemError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Mesh(e) => Some(e),
            _ => None,
        }
    }
}

type Result<T, E = CadSolidFemError> = std::result::Result<T, E>;

fn invalid(message: impl Into<String>) -> CadSolidFemError {
    CadSolidFemError::InvalidSpec(message.into())
}

/// The part open in CAD Studio.
#[derive(Debug, Clone, Copy)]
pub struct OpenCadPart<'a> {
    pub part_id: &'a str,
    /// The live OCCT session, or `None` for a part that was opened without OCCT.
    pub session: Option<&'a OcctPartSession>,
    pub lin_deflection_mm: f64,
    pub ang_deflection_rad: f64,
}

/// Triangle surface of a CAD part, in millimetres.
#[derive(Debug, Clone, PartialEq)]
pub struct CadSurface {
    pub part_id: String,
    pub vertices_mm: Vec<Vec3>,
    pub triangles: Vec<[usize; 3]>,
    /// Volume of the exact B-rep, when known. The tessellation's own volume is always reported.
    pub cad_volume_mm3: Option<f64>,
    /// Revision of the CAD document the surface was made from, when known.
    pub part_revision: Option<u64>,
}

pub(crate) fn no_live_solid(part_id: &str) -> CadSolidFemError {
    let reason = match loaded_bin_dir() {
        Err(e) => format!("the native OCCT library is unavailable: {e}"),
        Ok(_) => "it was opened without the native OCCT library; reopen the project".to_owned(),
    };
    CadSolidFemError::OcctUnavailable {
        part_id: part_id.to_owned(),
        reason,
    }
}

/// Tessellates the open part's live OCCT solid.
pub fn tessellate_open_part(part: &OpenCadPart<'_>) -> Result<CadSurface> {
    let session = part.session.ok_or_else(|| no_live_solid(part.part_id))?;
    tessellate_evaluation(
        part.part_id,
        session.revision(),
        session.eval(),
        part.lin_deflection_mm,
        part.ang_deflection_rad,
    )
}

/// The live and independently regenerated solids use the same surface extraction.
pub(crate) fn tessellate_evaluation(
    part_id: &str,
    revision: u64,
    eval: &OcctPartEval,
    lin_deflection_mm: f64,
    ang_deflection_rad: f64,
) -> Result<CadSurface> {
    let tess = eval
        .tessellate(lin_deflection_mm, ang_deflection_rad)
        .map_err(|e| CadSolidFemError::Tessellation(format!("`{part_id}`: {e}")))?;
    Ok(CadSurface {
        part_id: part_id.to_owned(),
        vertices_mm: tess.vertices,
        triangles: tess.triangles,
        cad_volume_mm3: eval.mass_properties().map(|m| m.volume_mm3),
        part_revision: Some(revision),
    })
}

/// A side of the part's axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSide {
    XMin,
    XMax,
    YMin,
    #[cfg_attr(test, allow(dead_code))]
    YMax,
    #[cfg_attr(test, allow(dead_code))]
    ZMin,
    ZMax,
}

/// Part of the mesh boundary, in CAD millimetres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Region {
    /// The flat boundary lying on one side of the part's bounding box. Follows the part when a
    /// dimension changes.
    Side(BoxSide),
    /// The boundary inside an axis-aligned box, limits included. The box may be flat.
    #[allow(dead_code)]
    Box { min_mm: [f64; 3], max_mm: [f64; 3] },
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Side(side) => {
                let name = match side {
                    BoxSide::XMin => "x_min",
                    BoxSide::XMax => "x_max",
                    BoxSide::YMin => "y_min",
                    BoxSide::YMax => "y_max",
                    BoxSide::ZMin => "z_min",
                    BoxSide::ZMax => "z_max",
                };
                write!(f, "bounding-box side {name}")
            }
            Self::Box { min_mm, max_mm } => write!(f, "box {min_mm:?} to {max_mm:?} mm"),
        }
    }
}

impl Region {
    fn validate(&self, what: &str) -> Result<()> {
        if let Self::Box { min_mm, max_mm } = self {
            let ordered = |(lo, hi): (&f64, &f64)| lo.is_finite() && hi.is_finite() && lo <= hi;
            if !min_mm.iter().zip(max_mm).all(ordered) {
                return Err(invalid(format!(
                    "{what} region needs finite limits with min <= max on every axis ({self})"
                )));
            }
        }
        Ok(())
    }

    /// Inclusive limits of the region for a part with the given bounding box.
    fn limits(&self, lo: [f64; 3], hi: [f64; 3]) -> ([f64; 3], [f64; 3]) {
        let (axis, plane) = match *self {
            Self::Box { min_mm, max_mm } => return (min_mm, max_mm),
            Self::Side(BoxSide::XMin) => (0, lo[0]),
            Self::Side(BoxSide::XMax) => (0, hi[0]),
            Self::Side(BoxSide::YMin) => (1, lo[1]),
            Self::Side(BoxSide::YMax) => (1, hi[1]),
            Self::Side(BoxSide::ZMin) => (2, lo[2]),
            Self::Side(BoxSide::ZMax) => (2, hi[2]),
        };
        let (mut min, mut max) = (lo, hi);
        min[axis] = plane;
        max[axis] = plane;
        (min, max)
    }
}

/// Holds the boundary nodes of a region still along the chosen axes.
#[derive(Debug, Clone, PartialEq)]
pub struct Support {
    pub name: String,
    pub region: Region,
    /// Which of x, y and z are held.
    pub fixed_axes: [bool; 3],
}

impl Support {
    /// A support that holds all three axes.
    pub fn clamp(name: impl Into<String>, region: Region) -> Self {
        Self {
            name: name.into(),
            region,
            fixed_axes: [true; 3],
        }
    }
}

/// A total force spread evenly over the area of the boundary triangles lying in a region.
#[derive(Debug, Clone, PartialEq)]
pub struct Load {
    pub name: String,
    pub region: Region,
    pub force_n: [f64; 3],
}

/// Everything about the analysis that does not come from the CAD part.
#[derive(Debug, Clone, PartialEq)]
pub struct CadSolidFemSpec {
    /// Path-safe run name, `[A-Za-z0-9_-]{1,64}`, used in file names and asset URIs.
    pub name: String,
    pub resolution: VoxelResolution,
    pub material_name: String,
    pub youngs_pa: f64,
    /// Poisson's ratio, in `[-0.9, 0.499)`.
    pub poisson: f64,
    pub supports: Vec<Support>,
    pub loads: Vec<Load>,
}

impl CadSolidFemSpec {
    /// Checks everything that does not depend on the geometry.
    pub fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        validate_label("material", &self.material_name)?;
        if !self.youngs_pa.is_finite() || self.youngs_pa <= 0.0 {
            return Err(invalid(format!(
                "Young's modulus must be finite and positive (got {} Pa)",
                self.youngs_pa
            )));
        }
        if !(-0.9..0.499).contains(&self.poisson) {
            return Err(invalid(format!(
                "Poisson's ratio must be in [-0.9, 0.499) (got {})",
                self.poisson
            )));
        }
        if self.supports.is_empty() {
            return Err(invalid("at least one support is required"));
        }
        if self.loads.is_empty() {
            return Err(invalid("at least one load is required"));
        }
        let mut names = BTreeSet::new();
        for s in &self.supports {
            validate_label("support", &s.name)?;
            s.region.validate(&format!("support `{}`", s.name))?;
            if s.fixed_axes == [false; 3] {
                return Err(invalid(format!("support `{}` holds no axis", s.name)));
            }
            if !names.insert(&s.name) {
                return Err(invalid(format!("duplicate name `{}`", s.name)));
            }
        }
        for l in &self.loads {
            validate_label("load", &l.name)?;
            l.region.validate(&format!("load `{}`", l.name))?;
            if l.force_n.iter().any(|c| !c.is_finite()) || l.force_n == [0.0; 3] {
                return Err(invalid(format!(
                    "load `{}` needs a finite, non-zero force (got {:?} N)",
                    l.name, l.force_n
                )));
            }
            if !names.insert(&l.name) {
                return Err(invalid(format!("duplicate name `{}`", l.name)));
            }
        }
        Ok(())
    }
}

fn validate_name(name: &str) -> Result<()> {
    let upper = name.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            upper.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        );
    let safe = (1..=MAX_NAME_LEN).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if safe && !reserved {
        Ok(())
    } else {
        Err(invalid(format!(
            "run name {name:?} must be 1..={MAX_NAME_LEN} bytes of [A-Za-z0-9_-] and not a \
             reserved device name"
        )))
    }
}

fn validate_label(what: &str, label: &str) -> Result<()> {
    if label.trim().is_empty() || label.len() > MAX_LABEL_LEN || label.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "{what} name {label:?} must be 1..={MAX_LABEL_LEN} bytes without control characters"
        )));
    }
    Ok(())
}

/// What one support holds and carries.
#[derive(Debug, Clone, PartialEq)]
pub struct SupportResult {
    pub name: String,
    pub node_count: usize,
    /// Force the support exerts on the part. A node shared by several supports counts towards
    /// the first one that holds the axis.
    pub reaction_n: [f64; 3],
}

/// What one load acts on.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadResult {
    pub name: String,
    pub face_count: usize,
    /// Loaded area of the voxel boundary, which on sloped or curved regions exceeds the area
    /// of the CAD surface.
    pub area_mm2: f64,
}

/// Mesh, fields and checks of a solved CAD solid.
#[derive(Debug, Clone, PartialEq)]
pub struct CadSolidFemSolution {
    /// Voxel tetrahedral mesh, in metres.
    pub mesh: TetMesh,
    /// Voxel approximation and volume error, in millimetres.
    pub voxel: VoxelMeshReport,
    /// `|voxel volume - exact B-rep volume| / exact B-rep volume`, when the latter is known.
    /// Unlike the error in `voxel`, this includes the tessellation error.
    pub relative_volume_error_vs_cad: Option<f64>,
    pub elastic: TetElasticSolution,
    pub supports: Vec<SupportResult>,
    pub loads: Vec<LoadResult>,
    pub max_displacement_m: f64,
    pub max_displacement_at_mm: [f64; 3],
    /// Largest element stress. Approximate: see the module documentation.
    pub peak_von_mises_pa: f64,
    pub peak_von_mises_at_mm: [f64; 3],
}

impl CadSolidFemSolution {
    /// One-sentence statement of the mesh approximation and its volume error.
    pub fn approximation_statement(&self) -> String {
        let v = &self.voxel;
        let mut text = format!(
            "Voxel mesh approximation: the boundary is stair-stepped with {:.4} x {:.4} x {:.4} mm \
             cells; mesh volume {:.4} mm^3 against {:.4} mm^3 enclosed by the CAD tessellation, a \
             volume error of {:.4} mm^3 ({:.4}%)",
            v.cell_size.x,
            v.cell_size.y,
            v.cell_size.z,
            v.voxel_volume,
            v.surface_volume,
            v.absolute_volume_error,
            100.0 * v.relative_volume_error,
        );
        if let Some(e) = self.relative_volume_error_vs_cad {
            let _ = write!(text, "; {:.4}% against the exact CAD volume", 100.0 * e);
        }
        text.push('.');
        text
    }
}

/// Each step starts after the preceding kernel has returned. Neither the voxel
/// mesher nor the elasticity solver has an in-call cancellation hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CadFemStage {
    Mesh,
    Supports,
    Loads,
    Solve,
    Results,
    Write,
}

/// Meshes a closed CAD surface and solves it. Writes nothing.
pub fn solve_cad_surface(
    surface: &CadSurface,
    spec: &CadSolidFemSpec,
) -> Result<CadSolidFemSolution> {
    solve_with_checkpoints(surface, spec, &|_| Ok(()))
}

fn solve_with_checkpoints(
    surface: &CadSurface,
    spec: &CadSolidFemSpec,
    checkpoint: &dyn Fn(CadFemStage) -> Result<()>,
) -> Result<CadSolidFemSolution> {
    spec.validate()?;
    if let Some(v) = surface.cad_volume_mm3
        && (!v.is_finite() || v <= 0.0)
    {
        return Err(CadSolidFemError::Tessellation(format!(
            "`{}` reports an unusable CAD volume of {v} mm^3",
            surface.part_id
        )));
    }

    checkpoint(CadFemStage::Mesh)?;
    let voxel = voxel_tet_mesh(&surface.vertices_mm, &surface.triangles, spec.resolution)
        .map_err(CadSolidFemError::Mesh)?;
    let (mesh_mm, report) = (voxel.mesh, voxel.report);
    if report.connected_components != 1 {
        return Err(CadSolidFemError::DisconnectedMesh {
            bodies: report.connected_components,
        });
    }
    let dofs = 3 * mesh_mm.nodes.len();
    if dofs > MAX_DOFS {
        return Err(CadSolidFemError::Solve(format!(
            "the voxel mesh needs {dofs} degrees of freedom, above the limit of {MAX_DOFS}: use a \
             coarser resolution"
        )));
    }

    checkpoint(CadFemStage::Supports)?;
    let boundary = Boundary::new(&mesh_mm, surface, report.cell_size);
    let (dirichlet, owners, mut supports) = apply_supports(&boundary, &spec.supports)?;
    checkpoint(CadFemStage::Loads)?;
    let (tractions, loads) = apply_loads(&boundary, &spec.loads, &dirichlet)?;

    let mesh = TetMesh {
        nodes: mesh_mm.nodes.iter().map(|&p| p * M_PER_MM).collect(),
        tets: mesh_mm.tets,
    };
    checkpoint(CadFemStage::Solve)?;
    let elastic = solve_tet3d_elasticity_general(
        &TetElasticProblem {
            mesh: &mesh,
            materials: &[ElasticMaterial {
                youngs_pa: spec.youngs_pa,
                poisson: spec.poisson,
                alpha_per_k: 0.0,
            }],
            element_material: &vec![0; mesh.tets.len()],
            dirichlet: &dirichlet,
            nodal_forces: &[],
            tractions: &tractions,
            thermal: None,
        },
        &FemConfig {
            max_config_bytes: 65_536,
            max_dofs: MAX_DOFS,
            cg_max_iters: 5_000,
            cg_tol: 1e-10,
            deflection_tol_rel: 0.01,
            modal_tol_rel: 0.02,
            run_id: "cad-solid-fem".to_owned(),
            artifact_subdir: "cad-solid-fem".to_owned(),
        },
    )
    .map_err(|e| match e {
        fem::SolverError::SingularSystem => CadSolidFemError::Solve(format!(
            "{e}: the supports must stop the part from moving and rotating in every direction"
        )),
        e => CadSolidFemError::Solve(e.to_string()),
    })?;

    checkpoint(CadFemStage::Results)?;
    // Negated so that NaN is refused too.
    let balanced = elastic.relative_force_residual <= EQUILIBRIUM_REL_TOL
        && elastic.relative_moment_residual <= EQUILIBRIUM_REL_TOL;
    if !balanced {
        return Err(CadSolidFemError::Solve(format!(
            "reactions do not balance the loads (relative force residual {:.3e}, moment {:.3e})",
            elastic.relative_force_residual, elastic.relative_moment_residual
        )));
    }
    if let Some(e) = elastic
        .element_von_mises_pa
        .iter()
        .position(|s| !s.is_finite())
    {
        return Err(CadSolidFemError::Solve(format!(
            "non-finite stress in tet {e}"
        )));
    }

    for ((&(dof, _), &owner), &r) in dirichlet.iter().zip(&owners).zip(&elastic.reactions) {
        supports[owner].reaction_n[dof % 3] += r;
    }
    let (node, max_displacement_m) =
        peak((0..mesh.nodes.len()).map(|n| elastic.displacement(n).length()));
    let (tet, peak_von_mises_pa) = peak(elastic.element_von_mises_pa.iter().copied());
    let centroid = mesh.tets[tet]
        .iter()
        .fold(Vec3::ZERO, |sum, &n| sum + mesh_mm.nodes[n])
        * 0.25;

    Ok(CadSolidFemSolution {
        relative_volume_error_vs_cad: surface
            .cad_volume_mm3
            .map(|v| (report.voxel_volume - v).abs() / v),
        max_displacement_at_mm: xyz(mesh_mm.nodes[node]),
        peak_von_mises_at_mm: xyz(centroid),
        mesh,
        voxel: report,
        elastic,
        supports,
        loads,
        max_displacement_m,
        peak_von_mises_pa,
    })
}

fn xyz(p: Vec3) -> [f64; 3] {
    [p.x, p.y, p.z]
}

/// Index and value of the first largest entry.
fn peak(values: impl Iterator<Item = f64>) -> (usize, f64) {
    values.enumerate().fold(
        (0, 0.0),
        |best, (i, v)| {
            if v > best.1 { (i, v) } else { best }
        },
    )
}

/// Outer faces and nodes of the voxel mesh, in millimetres and in a fixed order.
struct Boundary<'a> {
    nodes: &'a [Vec3],
    faces: Vec<[usize; 3]>,
    face_nodes: BTreeSet<usize>,
    lo: [f64; 3],
    hi: [f64; 3],
    tol: f64,
}

impl<'a> Boundary<'a> {
    fn new(mesh: &'a TetMesh, surface: &CadSurface, cell: Vec3) -> Self {
        let mut uses: HashMap<[usize; 3], u32> = HashMap::with_capacity(2 * mesh.tets.len());
        for &[a, b, c, d] in &mesh.tets {
            for mut face in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
                face.sort_unstable();
                *uses.entry(face).or_insert(0) += 1;
            }
        }
        let mut faces: Vec<_> = uses
            .into_iter()
            .filter(|&(_, n)| n == 1)
            .map(|(face, _)| face)
            .collect();
        faces.sort_unstable();
        // The mesher fits its grid to the vertices that triangles use.
        let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for &v in surface.triangles.iter().flatten() {
            for (axis, c) in xyz(surface.vertices_mm[v]).into_iter().enumerate() {
                lo[axis] = lo[axis].min(c);
                hi[axis] = hi[axis].max(c);
            }
        }
        Self {
            nodes: &mesh.nodes,
            face_nodes: faces.iter().flatten().copied().collect(),
            faces,
            lo,
            hi,
            tol: REGION_TOL_CELLS * cell.x.min(cell.y).min(cell.z),
        }
    }

    fn selector(&self, region: &Region) -> impl Fn(usize) -> bool + '_ {
        let (min, max) = region.limits(self.lo, self.hi);
        move |node| {
            xyz(self.nodes[node])
                .into_iter()
                .zip(min.into_iter().zip(max))
                .all(|(c, (lo, hi))| lo - self.tol <= c && c <= hi + self.tol)
        }
    }
}

/// Held degrees of freedom, the index of the support holding each, and the supports.
type AppliedSupports = (Vec<(usize, f64)>, Vec<usize>, Vec<SupportResult>);

fn apply_supports(boundary: &Boundary<'_>, supports: &[Support]) -> Result<AppliedSupports> {
    let mut held: BTreeMap<usize, usize> = BTreeMap::new();
    let mut results = Vec::with_capacity(supports.len());
    for (index, support) in supports.iter().enumerate() {
        let inside = boundary.selector(&support.region);
        let mut node_count = 0;
        for &node in boundary.face_nodes.iter().filter(|&&n| inside(n)) {
            node_count += 1;
            for axis in (0..3).filter(|&a| support.fixed_axes[a]) {
                held.entry(3 * node + axis).or_insert(index);
            }
        }
        if node_count == 0 {
            return Err(CadSolidFemError::EmptyRegion {
                kind: "support",
                name: support.name.clone(),
                region: support.region.to_string(),
            });
        }
        results.push(SupportResult {
            name: support.name.clone(),
            node_count,
            reaction_n: [0.0; 3],
        });
    }
    let (dofs, owners) = held.into_iter().map(|(dof, s)| ((dof, 0.0), s)).unzip();
    Ok((dofs, owners, results))
}

fn apply_loads(
    boundary: &Boundary<'_>,
    loads: &[Load],
    dirichlet: &[(usize, f64)],
) -> Result<(Vec<TractionFace>, Vec<LoadResult>)> {
    let held: BTreeSet<usize> = dirichlet.iter().map(|&(dof, _)| dof).collect();
    let mut tractions = Vec::new();
    let mut results = Vec::with_capacity(loads.len());
    for load in loads {
        let inside = boundary.selector(&load.region);
        let faces: Vec<[usize; 3]> = boundary
            .faces
            .iter()
            .copied()
            .filter(|f| f.iter().all(|&n| inside(n)))
            .collect();
        if faces.is_empty() {
            return Err(CadSolidFemError::EmptyRegion {
                kind: "load",
                name: load.name.clone(),
                region: load.region.to_string(),
            });
        }
        let moves_something = faces
            .iter()
            .flatten()
            .any(|&n| (0..3).any(|a| load.force_n[a] != 0.0 && !held.contains(&(3 * n + a))));
        if !moves_something {
            return Err(invalid(format!(
                "load `{}` acts only on supported nodes, so it cannot deform the part",
                load.name
            )));
        }
        let area_mm2: f64 = faces
            .iter()
            .map(|f| {
                let [a, b, c] = f.map(|n| boundary.nodes[n]);
                0.5 * (b - a).cross(c - a).length()
            })
            .sum();
        let [x, y, z] = load.force_n;
        let traction_pa = Vec3::new(x, y, z) * (1.0 / (area_mm2 * M_PER_MM * M_PER_MM));
        tractions.extend(
            faces
                .iter()
                .map(|&nodes| TractionFace { nodes, traction_pa }),
        );
        results.push(LoadResult {
            name: load.name.clone(),
            face_count: faces.len(),
            area_mm2,
        });
    }
    Ok((tractions, results))
}

/// A file written by a run and its asset record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CadSolidFemArtifact {
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub sha256: String,
}

/// Outcome of a run whose artifacts are on disk and in the [`AssetDb`].
#[derive(Debug, Clone, PartialEq)]
pub struct CadSolidFemReport {
    pub solution: CadSolidFemSolution,
    /// Contents of the JSON report.
    pub report_json: String,
    /// `<name>.cad_solid_fem.json`.
    pub report: CadSolidFemArtifact,
    /// `<name>.cad_solid_fem.vtk`: mesh, nodal displacement and element von Mises stress.
    pub result_mesh: CadSolidFemArtifact,
}

/// Tessellates, meshes and solves the open CAD part and publishes the artifacts.
#[allow(dead_code)]
pub fn run_open_cad_part_fem(
    part: &OpenCadPart<'_>,
    spec: &CadSolidFemSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<CadSolidFemReport> {
    spec.validate()?;
    run_cad_surface_fem(&tessellate_open_part(part)?, spec, out_dir, db)
}

/// Like [`run_open_cad_part_fem`] for an already tessellated part.
///
/// The same input gives the same bytes. On error, files and `db` are left as they were.
pub fn run_cad_surface_fem(
    surface: &CadSurface,
    spec: &CadSolidFemSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<CadSolidFemReport> {
    run_cad_surface_fem_with_progress(surface, spec, out_dir, db, None)
}

/// Return false from `begin` to stop before the corresponding phase. Once the
/// write begins, finish or roll back the entire file set without interruption.
pub(crate) fn run_cad_surface_fem_with_progress(
    surface: &CadSurface,
    spec: &CadSolidFemSpec,
    out_dir: &Path,
    db: &mut AssetDb,
    begin: Option<&dyn Fn(CadFemStage) -> bool>,
) -> Result<CadSolidFemReport> {
    spec.validate()?;
    validate_out_dir(out_dir)?;
    let checkpoint = |stage| {
        if begin.is_none_or(|start| start(stage)) {
            Ok(())
        } else {
            Err(CadSolidFemError::Cancelled)
        }
    };
    let solution = if begin.is_some() {
        solve_with_checkpoints(surface, spec, &checkpoint)?
    } else {
        solve_cad_surface(surface, spec)?
    };

    let mesh_file = format!("{}.cad_solid_fem.vtk", spec.name);
    let report_file = format!("{}.cad_solid_fem.json", spec.name);
    let uri = |file: &str| format!("{CAD_SOLID_FEM_URI_PREFIX}/{}/{file}", spec.name);
    let vtk = result_mesh_vtk(&solution).into_bytes();
    let vtk_sha256 = sha256_hex(&vtk);
    let mut report_json = to_json_pretty(&report_value(
        surface,
        spec,
        &solution,
        &uri(&mesh_file),
        &vtk_sha256,
    ))
    .map_err(|e| CadSolidFemError::Publish(e.to_string()))?;
    report_json.push('\n');

    let mut staged_db = db.clone();
    let mut register = |file: &str, kind, format: &str, bytes: &[u8]| {
        let sha256 = sha256_hex(bytes);
        let metadata = BTreeMap::from([
            ("part".to_owned(), surface.part_id.clone()),
            ("format".to_owned(), format.to_owned()),
            ("sha256".to_owned(), sha256.clone()),
            ("source".to_owned(), "cad_solid_fem".to_owned()),
            (
                "mesh_approximation".to_owned(),
                solution.voxel.note.to_owned(),
            ),
        ]);
        let uri = uri(file);
        CadSolidFemArtifact {
            asset_id: staged_db.upsert(uri.clone(), kind, bytes.to_vec(), metadata),
            path: out_dir.join(file),
            uri,
            sha256,
        }
    };
    let result_mesh = register(&mesh_file, AssetKind::Mesh, "model/vtk", &vtk);
    let report = register(
        &report_file,
        AssetKind::Generic,
        "application/json",
        report_json.as_bytes(),
    );
    staged_db
        .add_dependency(report.asset_id, result_mesh.asset_id)
        .map_err(|e| CadSolidFemError::Publish(e.to_string()))?;

    checkpoint(CadFemStage::Write)?;
    write_files(
        out_dir,
        &spec.name,
        &[(&mesh_file, &vtk), (&report_file, report_json.as_bytes())],
    )?;
    *db = staged_db;

    Ok(CadSolidFemReport {
        solution,
        report_json,
        report,
        result_mesh,
    })
}

fn object<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonValue {
    JsonValue::Object(entries.map(|(k, v)| (k.to_owned(), v)).into())
}

fn num(v: f64) -> JsonValue {
    // Adding zero maps -0.0 to 0.0.
    JsonValue::Float(v + 0.0)
}

fn opt_num(v: Option<f64>) -> JsonValue {
    v.map_or(JsonValue::Null, num)
}

fn count(n: usize) -> JsonValue {
    JsonValue::Int(n as i64)
}

fn text(s: impl Into<String>) -> JsonValue {
    JsonValue::String(s.into())
}

fn vec3(v: [f64; 3]) -> JsonValue {
    JsonValue::Array(v.map(num).into())
}

fn report_value(
    surface: &CadSurface,
    spec: &CadSolidFemSpec,
    solution: &CadSolidFemSolution,
    mesh_uri: &str,
    mesh_sha256: &str,
) -> JsonValue {
    let v = &solution.voxel;
    let e = &solution.elastic;
    let supports = spec.supports.iter().zip(&solution.supports).map(|(s, r)| {
        object([
            ("name", text(&s.name)),
            ("region", text(s.region.to_string())),
            (
                "fixed_axes",
                JsonValue::Array(s.fixed_axes.map(JsonValue::Bool).into()),
            ),
            ("node_count", count(r.node_count)),
            ("reaction_n", vec3(r.reaction_n)),
        ])
    });
    let loads = spec.loads.iter().zip(&solution.loads).map(|(l, r)| {
        object([
            ("name", text(&l.name)),
            ("region", text(l.region.to_string())),
            ("force_n", vec3(l.force_n)),
            ("face_count", count(r.face_count)),
            ("area_mm2", num(r.area_mm2)),
        ])
    });
    object([
        ("schema", text(CAD_SOLID_FEM_SCHEMA)),
        ("name", text(&spec.name)),
        (
            "cad",
            object([
                ("part_id", text(&surface.part_id)),
                (
                    "part_revision",
                    surface
                        .part_revision
                        .map_or(JsonValue::Null, |r| JsonValue::Int(r as i64)),
                ),
                ("surface_triangle_count", count(surface.triangles.len())),
                ("exact_volume_mm3", opt_num(surface.cad_volume_mm3)),
            ]),
        ),
        (
            "mesh_approximation",
            object([
                ("method", text("voxel_fill_five_tets_per_cell")),
                ("statement", text(solution.approximation_statement())),
                ("boundary", text("stair_stepped")),
                (
                    "surface_stress_approximate",
                    JsonValue::Bool(v.surface_stress_approximate),
                ),
                ("surface_stress_note", text(v.note)),
                ("tessellation_volume_mm3", num(v.surface_volume)),
                ("voxel_volume_mm3", num(v.voxel_volume)),
                ("absolute_volume_error_mm3", num(v.absolute_volume_error)),
                ("relative_volume_error", num(v.relative_volume_error)),
                (
                    "relative_volume_error_vs_exact_cad",
                    opt_num(solution.relative_volume_error_vs_cad),
                ),
            ]),
        ),
        (
            "mesh",
            object([
                ("node_count", count(solution.mesh.nodes.len())),
                ("tet_count", count(solution.mesh.tets.len())),
                ("voxel_count", count(v.voxel_count)),
                ("repaired_voxels", count(v.repaired_voxels)),
                ("grid", JsonValue::Array(v.grid.map(count).into())),
                ("cell_size_mm", vec3(xyz(v.cell_size))),
            ]),
        ),
        (
            "material",
            object([
                ("name", text(&spec.material_name)),
                ("youngs_pa", num(spec.youngs_pa)),
                ("poisson", num(spec.poisson)),
            ]),
        ),
        ("supports", JsonValue::Array(supports.collect())),
        ("loads", JsonValue::Array(loads.collect())),
        (
            "equilibrium",
            object([
                ("applied_force_n", vec3(xyz(e.applied_force))),
                ("reaction_force_n", vec3(xyz(e.reaction_force))),
                ("relative_force_residual", num(e.relative_force_residual)),
                ("relative_moment_residual", num(e.relative_moment_residual)),
            ]),
        ),
        (
            "results",
            object([
                ("max_displacement_m", num(solution.max_displacement_m)),
                (
                    "max_displacement_at_mm",
                    vec3(solution.max_displacement_at_mm),
                ),
                (
                    "approximate_peak_von_mises_pa",
                    num(solution.peak_von_mises_pa),
                ),
                (
                    "approximate_peak_von_mises_at_mm",
                    vec3(solution.peak_von_mises_at_mm),
                ),
            ]),
        ),
        (
            "result_mesh",
            object([("uri", text(mesh_uri)), ("sha256", text(mesh_sha256))]),
        ),
    ])
}

/// Legacy ASCII VTK unstructured grid in SI units.
fn result_mesh_vtk(solution: &CadSolidFemSolution) -> String {
    let (nodes, tets) = (&solution.mesh.nodes, &solution.mesh.tets);
    // Writing to a String cannot fail. The title is limited to one line of 256 characters.
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# vtk DataFile Version 3.0\n\
         CAD solid FEM, SI units. Voxel mesh approximation: stair-stepped boundary, volume error \
         {:.4}%, surface stress approximate\n\
         ASCII\nDATASET UNSTRUCTURED_GRID\nPOINTS {} double",
        100.0 * solution.voxel.relative_volume_error,
        nodes.len()
    );
    let vector = |out: &mut String, p: Vec3| {
        let _ = writeln!(out, "{:e} {:e} {:e}", p.x + 0.0, p.y + 0.0, p.z + 0.0);
    };
    for &p in nodes {
        vector(&mut out, p);
    }
    let _ = writeln!(out, "CELLS {} {}", tets.len(), 5 * tets.len());
    for [a, b, c, d] in tets {
        let _ = writeln!(out, "4 {a} {b} {c} {d}");
    }
    let _ = writeln!(out, "CELL_TYPES {}", tets.len());
    out.push_str(&"10\n".repeat(tets.len()));
    let _ = writeln!(
        out,
        "POINT_DATA {}\nVECTORS displacement_m double",
        nodes.len()
    );
    for n in 0..nodes.len() {
        vector(&mut out, solution.elastic.displacement(n));
    }
    let _ = writeln!(
        out,
        "CELL_DATA {}\nSCALARS von_mises_pa double 1\nLOOKUP_TABLE default",
        tets.len()
    );
    for s in &solution.elastic.element_von_mises_pa {
        let _ = writeln!(out, "{s:e}");
    }
    out
}

fn io_error(path: &Path, message: impl fmt::Display) -> CadSolidFemError {
    CadSolidFemError::Io {
        path: path.to_path_buf(),
        message: message.to_string(),
    }
}

fn validate_out_dir(out_dir: &Path) -> Result<()> {
    if out_dir.as_os_str().is_empty() {
        return Err(invalid("the output directory must not be empty"));
    }
    if out_dir.components().any(|c| c == Component::ParentDir) {
        return Err(invalid(format!(
            "the output directory `{}` must not contain `..`",
            out_dir.display()
        )));
    }
    Ok(())
}

/// Whether `path` exists; refuses symbolic links and anything that is not the expected kind.
fn exists_as(path: &Path, directory: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_symlink() => Err(io_error(path, "refusing to write through a symbolic link")),
        Ok(m) if directory && !m.is_dir() => Err(io_error(path, "is not a directory")),
        Ok(m) if !directory && !m.is_file() => Err(io_error(path, "is not a regular file")),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(path, e)),
    }
}

/// Puts all files in place, or none of them.
fn write_files(out_dir: &Path, name: &str, files: &[(&str, &[u8])]) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    if exists_as(out_dir, true)? {
        for (file, _) in files {
            exists_as(&out_dir.join(file), false)?;
        }
    } else {
        fs::create_dir_all(out_dir).map_err(|e| io_error(out_dir, e))?;
    }
    let staging = out_dir.join(format!(
        ".{name}.cad_solid_fem-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&staging).map_err(|e| io_error(&staging, e))?;

    let result = files
        .iter()
        .try_for_each(|(file, bytes)| {
            let path = staging.join(file);
            fs::File::create_new(&path)
                .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
                .map_err(|e| io_error(&path, e))
        })
        .and_then(|()| commit(&staging, out_dir, files));
    // After a failed restore the staging directory holds the only copy of a previous file.
    if result.is_err()
        && files
            .iter()
            .any(|(file, _)| backup_path(&staging, file).exists())
    {
        return result.map_err(|e| {
            io_error(
                &staging,
                format!("{e}; previous files could not be restored and are kept here"),
            )
        });
    }
    let _ = fs::remove_dir_all(&staging);
    result
}

fn backup_path(staging: &Path, file: &str) -> PathBuf {
    staging.join(format!("{file}.previous"))
}

/// Moves staged files over their targets, putting previous files back if one fails.
fn commit(staging: &Path, out_dir: &Path, files: &[(&str, &[u8])]) -> Result<()> {
    let place = |file: &str| {
        let target = out_dir.join(file);
        if exists_as(&target, false)? {
            fs::rename(&target, backup_path(staging, file)).map_err(|e| io_error(&target, e))?;
        }
        fs::rename(staging.join(file), &target).map_err(|e| io_error(&target, e))
    };
    for (index, (file, _)) in files.iter().enumerate() {
        let Err(error) = place(file) else { continue };
        for (undone, (file, _)) in files.iter().enumerate().take(index + 1) {
            let (target, backup) = (out_dir.join(file), backup_path(staging, file));
            if backup.exists() {
                let _ = fs::rename(&backup, &target);
            } else if undone < index {
                let _ = fs::remove_file(&target);
            }
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_commit_restores_previous_files_and_removes_new_ones() {
        let dir =
            std::env::temp_dir().join(format!("forge_cad_solid_commit_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let staging = dir.join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(dir.join("old"), "previous").unwrap();
        for file in ["old", "new"] {
            fs::write(staging.join(file), "staged").unwrap();
        }

        // `missing` was never staged, so moving it fails after the other two are in place.
        let files: [(&str, &[u8]); 3] = [("old", b""), ("new", b""), ("missing", b"")];
        let error = commit(&staging, &dir, &files).unwrap_err();
        let previous = fs::read(dir.join("old")).unwrap();
        let new_exists = dir.join("new").exists();
        let _ = fs::remove_dir_all(&dir);

        assert!(matches!(&error, CadSolidFemError::Io { path, .. } if path.ends_with("missing")));
        assert_eq!(previous, b"previous");
        assert!(!new_exists);
    }
}
