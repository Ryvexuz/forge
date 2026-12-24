//! Linear static elastic FEM studies on user-supplied Gmsh ASCII `.msh` meshes (`W17-G`).
//!
//! # Group Preservation & Boundary Selection
//!
//! The workspace importer (`fem::msh_import`) does **not** preserve named physical groups:
//! - [`fem::read_msh_file`] / [`fem::read_msh_str_with`] (ASCII 4.1 and 2.2) return only the
//!   validated [`TetMesh`], skipping lower-dimensional elements, `$PhysicalNames` and `$Entities`.
//! - [`fem::read_msh_str_with_boundary`] (ASCII 4.1 only) preserves numeric geometric
//!   `entity_tag: i64` surface blocks, not named physical groups.
//!
//! Because named groups are not available from the importer, supports and loads are selected by
//! bounding-box side ([`BoxSide`]) or axis-aligned box ([`Region::Box`]), matching the CAD solid
//! study in `live_adapters::cad_solid`.
//!
//! # Units & Mesh Approximation
//!
//! Gmsh `.msh` files carry no unit metadata, so callers specify [`LengthUnit`] explicitly
//! (default: [`LengthUnit::Meters`], matching `fem::TetMesh::structured_box` and
//! `domains/sim/fem/tests/fixtures/l_bracket.msh`). Coordinates are scaled to metres before
//! solving. The solve, reactions, stresses, VTK output and JSON report are strictly SI
//! (`m`, `N`, `Pa`).
//!
//! Unlike the CAD voxel study, imported linear 4-node tetrahedra are solved **directly** with no
//! stair-stepped voxel approximation. However, linear (P1 / tet4) tetrahedra have constant strain
//! and stress per element, so element stresses and peak von Mises values are mesh-dependent and
//! approximate; no safety factor is derived directly from peak element stress.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetId, AssetKind};
use fem::{
    ElasticMaterial, FemConfig, MshError, MshImportOptions, TetElasticProblem, TetElasticSolution,
    TetMesh, TractionFace, Vec3, read_msh_str_with, solve_tet3d_elasticity_general, tet_det6,
};
use foundation::json::{JsonValue, to_json_pretty};
use foundation::sha256::{sha256_hex, sha256_reader};

/// Schema identifier of the JSON report written by [`run_msh_file_study`] / [`run_msh_str_study`].
pub const MSH_STUDY_SCHEMA: &str = "forge.sim.msh_study.v1";
/// URI prefix of artifacts registered in [`AssetDb`].
pub const MSH_STUDY_URI_PREFIX: &str = "sim://msh_study";
/// Longest accepted study run name, in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Longest accepted support, load or material label, in bytes.
pub const MAX_LABEL_LEN: usize = 64;
/// Largest accepted system size (degrees of freedom), matching `cad_fem_bridge` and `cad_solid`.
pub const MAX_DOFS: usize = 65_536;
/// Upper bound on `.msh` file size read from disk (64 MiB).
pub const MAX_MSH_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Whether `fem::msh_import` currently preserves named physical groups.
pub const IMPORTER_PRESERVES_NAMED_GROUPS: bool = false;
/// Keep the limitation visible even in the short Sim status field.
pub(crate) const STRESS_WARNING: &str = "Tet4 stress mesh-dependent, no safety factor";
/// Explicit caveat emitted in reports and status text for direct tet4 imported-mesh solves.
pub const MESH_APPROXIMATION_NOTE: &str = "Direct linear 4-node tetrahedral mesh (not voxelized, \
    no stair-stepped boundary); constant strain/stress per element means peak von Mises stress is \
    element-averaged and mesh-dependent, so no safety factor is derived from it.";
/// Explicit note explaining why supports and loads use geometric region selectors.
pub const BOUNDARY_SELECTION_NOTE: &str = "fem::msh_import does not keep named physical groups \
    ($PhysicalNames/$Entities), so boundary faces are selected by bounding-box side or \
    axis-aligned box region.";

/// Largest accepted relative force or moment imbalance of a solved study.
const EQUILIBRIUM_REL_TOL: f64 = 1e-6;
/// Slack when testing boundary nodes against a region, relative to the bounding-box diagonal.
const REGION_TOL_DIAG: f64 = 1e-6;

/// Host-side state held by `DesktopStudioApp` for imported-`.msh` study runs.
#[derive(Debug, Default)]
pub struct State {
    pub last_report: Option<MshStudyReport>,
    pub status: String,
    pub last_error: Option<String>,
}

impl State {
    /// Records a completed study run and clears any prior error.
    pub fn record_report(&mut self, report: MshStudyReport) {
        self.status = report.status.clone();
        self.last_error = None;
        self.last_report = Some(report);
    }

    /// Records a failed study attempt while preserving any prior successful report.
    pub fn record_error(&mut self, err: &MshStudyError) {
        let msg = err.to_string();
        self.status = format!("msh_study error: {msg}");
        self.last_error = Some(msg);
    }

    /// Clears stored study state.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Length unit of node coordinates inside the user-supplied `.msh` file.
///
/// Gmsh ASCII `.msh` files do not embed unit metadata, so the caller must choose this
/// explicitly. All solver outputs and written artifacts are SI (`m`, `N`, `Pa`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LengthUnit {
    #[default]
    Meters,
    Millimeters,
}

impl LengthUnit {
    /// Scale factor that converts a coordinate in `self` to metres.
    #[must_use]
    pub const fn scale_to_m(self) -> f64 {
        match self {
            Self::Meters => 1.0,
            Self::Millimeters => 1e-3,
        }
    }

    /// Short SI symbol for display.
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Meters => "m",
            Self::Millimeters => "mm",
        }
    }

    /// Parses a unit string (`"m"`, `"meter"`, `"meters"`, `"mm"`, `"millimeter"`, `"millimeters"`).
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "m" | "meter" | "meters" | "metre" | "metres" => Ok(Self::Meters),
            "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => {
                Ok(Self::Millimeters)
            }
            other => Err(invalid(format!(
                "unsupported length unit {other:?} (expected m or mm)"
            ))),
        }
    }
}

impl fmt::Display for LengthUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.symbol())
    }
}

/// Why an imported-`.msh` study could not be loaded, solved or published.
/// Failed publications do not update `AssetDb`. If restoration is blocked,
/// the I/O diagnostic names the retained recovery files.
#[derive(Debug, Clone, PartialEq)]
pub enum MshStudyError {
    /// The input path is empty, invalid, or points to a directory rather than a regular file.
    InvalidPath { path: PathBuf, reason: String },
    /// The input `.msh` file does not exist.
    MissingFile { path: PathBuf },
    /// The input file extension is not `.msh`.
    UnsupportedExtension { path: PathBuf, extension: String },
    /// The input `.msh` file exceeds [`MAX_MSH_FILE_BYTES`].
    FileTooLarge {
        path: PathBuf,
        bytes: u64,
        max_bytes: u64,
    },
    /// The input file is not valid UTF-8 text (e.g. a binary mesh format).
    NonUtf8 { path: PathBuf },
    /// The Gmsh ASCII parser rejected the input or mesh topology.
    Import(MshError),
    /// The imported tetrahedral mesh has multiple unconnected bodies.
    DisconnectedMesh { bodies: usize },
    /// Study name, material, units, supports or loads are invalid.
    InvalidSpec(String),
    /// A support or load region selects no boundary nodes or triangles.
    EmptyRegion {
        kind: &'static str,
        name: String,
        region: String,
    },
    /// The FEM solve failed or the solution is not in equilibrium.
    Solve(String),
    /// Encoding the report or registering artifacts failed.
    Publish(String),
    /// Reading the input file or writing output artifacts failed.
    Io { path: PathBuf, message: String },
}

impl fmt::Display for MshStudyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { path, reason } => {
                write!(f, "invalid .msh path `{}`: {reason}", path.display())
            }
            Self::MissingFile { path } => {
                write!(f, ".msh file not found: `{}`", path.display())
            }
            Self::UnsupportedExtension { path, extension } => write!(
                f,
                "unsupported mesh file `{}` (extension `.{extension}`; expected `.msh`)",
                path.display()
            ),
            Self::FileTooLarge {
                path,
                bytes,
                max_bytes,
            } => write!(
                f,
                ".msh file `{}` is {bytes} bytes, above the limit of {max_bytes} bytes",
                path.display()
            ),
            Self::NonUtf8 { path } => write!(
                f,
                ".msh file `{}` is not valid UTF-8 ASCII text (binary .msh files are unsupported; \
                 export Gmsh ASCII 4.1 or 2.2)",
                path.display()
            ),
            Self::Import(e) => match e {
                MshError::Binary => write!(
                    f,
                    "cannot import .msh: {e} (export Gmsh ASCII format 4.1 or 2.2)"
                ),
                MshError::UnsupportedVolumeElement { element_type } => write!(
                    f,
                    "cannot import .msh: unsupported volume element type {element_type} \
                     (only 4-node linear tetrahedra, Gmsh type 4, are supported)"
                ),
                MshError::Mesh(fem::MeshError::InvertedTet { .. }) => write!(
                    f,
                    "cannot import .msh: {e} (set reorient_inverted = true to fix negative \
                     element orientation automatically)"
                ),
                other => write!(f, "cannot import .msh: {other}"),
            },
            Self::DisconnectedMesh { bodies } => write!(
                f,
                "the imported .msh mesh has {bodies} unconnected bodies; analyse separate solids \
                 one at a time"
            ),
            Self::InvalidSpec(m) => write!(f, "invalid .msh study input: {m}"),
            Self::EmptyRegion { kind, name, region } => write!(
                f,
                "{kind} `{name}` selects nothing on the imported mesh boundary ({region})"
            ),
            Self::Solve(m) => write!(f, "FEM solve failed: {m}"),
            Self::Publish(m) => write!(f, "cannot publish .msh study artifacts: {m}"),
            Self::Io { path, message } => {
                write!(f, "I/O error at `{}`: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for MshStudyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Import(e) => Some(e),
            _ => None,
        }
    }
}

impl From<MshError> for MshStudyError {
    fn from(e: MshError) -> Self {
        Self::Import(e)
    }
}

type Result<T, E = MshStudyError> = std::result::Result<T, E>;

fn invalid(message: impl Into<String>) -> MshStudyError {
    MshStudyError::InvalidSpec(message.into())
}

/// A face of the imported mesh's axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSide {
    XMin,
    XMax,
    YMin,
    YMax,
    ZMin,
    ZMax,
}

impl BoxSide {
    /// Canonical lowercase name matching `live_adapters::cad_solid`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::XMin => "x_min",
            Self::XMax => "x_max",
            Self::YMin => "y_min",
            Self::YMax => "y_max",
            Self::ZMin => "z_min",
            Self::ZMax => "z_max",
        }
    }

    /// Parses a side name (`x_min`, `x_max`, `y_min`, `y_max`, `z_min`, `z_max`).
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "x_min" => Ok(Self::XMin),
            "x_max" => Ok(Self::XMax),
            "y_min" => Ok(Self::YMin),
            "y_max" => Ok(Self::YMax),
            "z_min" => Ok(Self::ZMin),
            "z_max" => Ok(Self::ZMax),
            other => Err(invalid(format!(
                "bad side {other:?} (expected x_min|x_max|y_min|y_max|z_min|z_max)"
            ))),
        }
    }
}

impl fmt::Display for BoxSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Part of the imported mesh boundary, in the study's [`LengthUnit`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Region {
    /// The boundary lying on one side of the mesh's axis-aligned bounding box.
    Side(BoxSide),
    /// The boundary inside an axis-aligned box, limits included.
    Box { min: [f64; 3], max: [f64; 3] },
}

impl Region {
    /// Formats the region with explicit unit metadata for status and JSON reports.
    #[must_use]
    pub fn format_with_unit(&self, unit: LengthUnit) -> String {
        match self {
            Self::Side(side) => format!("bounding-box side {side}"),
            Self::Box { min, max } => format!("box {min:?} to {max:?} {unit}"),
        }
    }

    fn validate(&self, what: &str) -> Result<()> {
        if let Self::Box { min, max } = self {
            let ordered = |(lo, hi): (&f64, &f64)| lo.is_finite() && hi.is_finite() && lo <= hi;
            if !min.iter().zip(max).all(ordered) {
                return Err(invalid(format!(
                    "{what} region needs finite limits with min <= max on every axis ({self})"
                )));
            }
        }
        Ok(())
    }

    /// Inclusive limits of the region in SI metres for a mesh with bounding box `[lo, hi]`.
    fn limits_m(&self, lo: [f64; 3], hi: [f64; 3], scale_to_m: f64) -> ([f64; 3], [f64; 3]) {
        let (axis, plane) = match *self {
            Self::Box { min, max } => {
                return (min.map(|c| c * scale_to_m), max.map(|c| c * scale_to_m));
            }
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

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Side(side) => write!(f, "bounding-box side {side}"),
            Self::Box { min, max } => write!(f, "box {min:?} to {max:?} (input units)"),
        }
    }
}

/// Holds boundary nodes inside `region` fixed along the selected axes.
#[derive(Debug, Clone, PartialEq)]
pub struct Support {
    pub name: String,
    pub region: Region,
    /// Which of x, y and z are held fixed (`true` = zero displacement).
    pub fixed_axes: [bool; 3],
}

impl Support {
    /// A support that fixes all three translational axes.
    #[must_use]
    pub fn clamp(name: impl Into<String>, region: Region) -> Self {
        Self {
            name: name.into(),
            region,
            fixed_axes: [true; 3],
        }
    }
}

/// A total force (in Newtons) spread uniformly over the area of boundary triangles in `region`.
#[derive(Debug, Clone, PartialEq)]
pub struct Load {
    pub name: String,
    pub region: Region,
    /// Total force vector `[fx, fy, fz]` in SI Newtons.
    pub force_n: [f64; 3],
}

/// Analysis specification for an imported `.msh` elastic FEM study.
#[derive(Debug, Clone, PartialEq)]
pub struct MshStudySpec {
    /// Path-safe run name, `[A-Za-z0-9_-]{1,64}`, used in file names and asset URIs.
    pub name: String,
    /// Unit of coordinates stored in the `.msh` file (Gmsh `.msh` carries no unit header).
    pub length_unit: LengthUnit,
    /// Automatically swap nodes of inverted tetrahedra instead of rejecting them.
    pub reorient_inverted: bool,
    pub material_name: String,
    /// Young's modulus, Pa. Finite and positive.
    pub youngs_pa: f64,
    /// Poisson's ratio, in `[-0.9, 0.499)`.
    pub poisson: f64,
    pub supports: Vec<Support>,
    pub loads: Vec<Load>,
}

impl MshStudySpec {
    /// Validates everything that does not depend on the imported geometry.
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

/// What one support holds and the total reaction force it exerts on the mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct SupportResult {
    pub name: String,
    pub node_count: usize,
    /// Reaction force exerted on the mesh, N. A node shared by multiple supports counts towards
    /// the first support holding that axis.
    pub reaction_n: [f64; 3],
}

/// What one load acts on.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadResult {
    pub name: String,
    pub face_count: usize,
    /// Total loaded area of the exterior boundary triangles, m^2.
    pub area_m2: f64,
}

/// Mesh, fields, unit metadata and equilibrium checks of a solved imported `.msh` study.
#[derive(Debug, Clone, PartialEq)]
pub struct MshStudySolution {
    pub source_label: String,
    /// Length unit assumed for the input `.msh` coordinates.
    pub input_length_unit: LengthUnit,
    /// Validated tetrahedral mesh, scaled to SI metres.
    pub mesh: TetMesh,
    pub bbox_min_m: [f64; 3],
    pub bbox_max_m: [f64; 3],
    pub volume_m3: f64,
    pub boundary_face_count: usize,
    /// Full FEM elasticity solution in SI units (`m`, `N`, `Pa`).
    pub elastic: TetElasticSolution,
    pub supports: Vec<SupportResult>,
    pub loads: Vec<LoadResult>,
    pub max_displacement_m: f64,
    pub max_displacement_at_m: [f64; 3],
    /// Largest element von Mises stress, Pa (element-averaged P1 tet4; see module docs).
    pub peak_von_mises_pa: f64,
    pub peak_von_mises_at_m: [f64; 3],
    /// Volume-weighted mean element von Mises stress, Pa.
    pub volume_weighted_mean_von_mises_pa: f64,
}

impl MshStudySolution {
    /// Human-readable summary of input and output units.
    #[must_use]
    pub fn units_statement(&self) -> String {
        format!(
            "Units: input .msh coordinates assumed in {u} (Gmsh .msh carries no unit metadata); \
             solve, reactions, stresses and output artifacts are SI (m, N, Pa).",
            u = self.input_length_unit,
        )
    }

    /// Human-readable caveat describing the mesh representation and stress accuracy.
    #[must_use]
    pub fn mesh_caveat(&self) -> String {
        MESH_APPROXIMATION_NOTE.to_owned()
    }

    /// Concise one-line status suitable for the Studio status bar or CLI replies.
    #[must_use]
    pub fn status_line(&self, study_name: &str) -> String {
        format!(
            "{STRESS_WARNING} | MSH study {study_name} | {} tets, input={} -> SI(m,N,Pa), \
             max_disp={:.6} m ({:.4} mm), peak_elem_vm={:.3} MPa [tet4 direct, no voxelization]",
            self.mesh.tets.len(),
            self.input_length_unit,
            self.max_displacement_m,
            self.max_displacement_m * 1e3,
            self.peak_von_mises_pa / 1e6,
        )
    }
}

/// A file written by a study run and its [`AssetDb`] record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MshStudyArtifact {
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub sha256: String,
}

/// Outcome of a study run whose artifacts are on disk and registered in [`AssetDb`].
#[derive(Debug, Clone, PartialEq)]
pub struct MshStudyReport {
    pub solution: MshStudySolution,
    pub status: String,
    pub report_json: String,
    /// `<name>.msh_study.json`.
    pub report: MshStudyArtifact,
    /// `<name>.msh_study.vtk`: mesh, nodal displacement (`m`) and element von Mises stress (`Pa`).
    pub result_mesh: MshStudyArtifact,
}

/// The mesh that was parsed for an editable file prompt. The user can still
/// change the assumed unit, material, loads and supports before submitting.
#[derive(Debug, Clone)]
pub(crate) struct MeshSelection {
    pub(crate) path: PathBuf,
    sha256: String,
    pub(crate) tets: usize,
    pub(crate) dofs: usize,
}

pub(crate) fn select_msh_file(path: &Path) -> Result<MeshSelection> {
    let path = std::path::absolute(path).map_err(|e| io_error(path, e))?;
    let bytes = read_mesh_bytes(&path)?;
    let mesh = parse_mesh_bytes(&path, &bytes, true)?;
    Ok(MeshSelection {
        path,
        dofs: check_dofs(&mesh)?,
        tets: mesh.tets.len(),
        sha256: sha256_hex(&bytes),
    })
}

fn check_dofs(mesh: &TetMesh) -> Result<usize> {
    let dofs = 3 * mesh.nodes.len();
    if dofs > MAX_DOFS {
        return Err(MshStudyError::Solve(format!(
            "the imported mesh needs {dofs} degrees of freedom, above the limit of {MAX_DOFS}"
        )));
    }
    Ok(dofs)
}

/// Validates and reads a user-supplied Gmsh ASCII `.msh` file (format 4.1 or 2.2).
pub fn load_msh_file(path: &Path, reorient_inverted: bool) -> Result<TetMesh> {
    parse_mesh_bytes(path, &read_mesh_bytes(path)?, reorient_inverted)
}

fn read_mesh_bytes(path: &Path) -> Result<Vec<u8>> {
    if path.as_os_str().is_empty() {
        return Err(MshStudyError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path must not be empty".to_owned(),
        });
    }
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(MshStudyError::MissingFile {
                path: path.to_path_buf(),
            });
        }
        Err(e) => return Err(io_error(path, e)),
    };
    if !meta.is_file() {
        return Err(MshStudyError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path is not a regular file".to_owned(),
        });
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if !ext.eq_ignore_ascii_case("msh") {
        return Err(MshStudyError::UnsupportedExtension {
            path: path.to_path_buf(),
            extension: ext.to_owned(),
        });
    }
    if meta.len() > MAX_MSH_FILE_BYTES {
        return Err(MshStudyError::FileTooLarge {
            path: path.to_path_buf(),
            bytes: meta.len(),
            max_bytes: MAX_MSH_FILE_BYTES,
        });
    }
    // The file may grow or be replaced after metadata was obtained.
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_MSH_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| io_error(path, e))?;
    if bytes.len() as u64 > MAX_MSH_FILE_BYTES {
        return Err(MshStudyError::FileTooLarge {
            path: path.to_path_buf(),
            bytes: bytes.len() as u64,
            max_bytes: MAX_MSH_FILE_BYTES,
        });
    }
    Ok(bytes)
}

fn parse_mesh_bytes(path: &Path, bytes: &[u8], reorient_inverted: bool) -> Result<TetMesh> {
    let src = match std::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => {
            // Gmsh binary files start with an ASCII `$MeshFormat` header whose file_type != 0.
            if looks_like_binary_gmsh_header(bytes) {
                return Err(MshStudyError::Import(MshError::Binary));
            }
            return Err(MshStudyError::NonUtf8 {
                path: path.to_path_buf(),
            });
        }
    };
    read_msh_str_with(src, MshImportOptions { reorient_inverted }).map_err(MshStudyError::Import)
}

fn looks_like_binary_gmsh_header(bytes: &[u8]) -> bool {
    let head_len = bytes.len().min(256);
    let head = String::from_utf8_lossy(&bytes[..head_len]);
    let mut lines = head.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some("$MeshFormat") = lines.next() else {
        return false;
    };
    let Some(meta_line) = lines.next() else {
        return false;
    };
    let mut parts = meta_line.split_whitespace();
    let _version = parts.next();
    matches!(parts.next(), Some(ft) if ft != "0")
}

/// Loads a user-supplied `.msh` file and solves the elastic study. Writes nothing.
pub fn solve_msh_file(path: &Path, spec: &MshStudySpec) -> Result<MshStudySolution> {
    spec.validate()?;
    let mesh = load_msh_file(path, spec.reorient_inverted)?;
    solve_tet_mesh(&path.display().to_string(), &mesh, spec)
}

/// Parses inline Gmsh ASCII `.msh` text and solves the elastic study. Writes nothing.
pub fn solve_msh_str(
    source_label: &str,
    msh_src: &str,
    spec: &MshStudySpec,
) -> Result<MshStudySolution> {
    spec.validate()?;
    let mesh = read_msh_str_with(
        msh_src,
        MshImportOptions {
            reorient_inverted: spec.reorient_inverted,
        },
    )
    .map_err(MshStudyError::Import)?;
    solve_tet_mesh(source_label, &mesh, spec)
}

/// Solves the elastic study on an already imported [`TetMesh`] in `spec.length_unit`.
/// Writes nothing.
pub fn solve_tet_mesh(
    source_label: &str,
    mesh_in_input_units: &TetMesh,
    spec: &MshStudySpec,
) -> Result<MshStudySolution> {
    solve_with_regions(source_label, mesh_in_input_units, spec).map(|(solution, _)| solution)
}

/// Actual indices in the imported, remapped mesh, in the same order as the
/// VTK points. Original Gmsh tags need not be consecutive or even sorted.
struct AppliedRegions {
    tolerance_m: f64,
    support_nodes: Vec<Vec<usize>>,
    load_faces: Vec<Vec<[usize; 3]>>,
}

fn solve_with_regions(
    source_label: &str,
    mesh_in_input_units: &TetMesh,
    spec: &MshStudySpec,
) -> Result<(MshStudySolution, AppliedRegions)> {
    spec.validate()?;
    check_dofs(mesh_in_input_units)?;
    mesh_in_input_units
        .validate()
        .map_err(|e| MshStudyError::Import(MshError::Mesh(e)))?;

    let scale = spec.length_unit.scale_to_m();
    let mesh = TetMesh {
        nodes: mesh_in_input_units
            .nodes
            .iter()
            .map(|&p| p * scale)
            .collect(),
        tets: mesh_in_input_units.tets.clone(),
    };
    mesh.validate()
        .map_err(|e| MshStudyError::Import(MshError::Mesh(e)))?;

    let volume_m3 = mesh.volume();
    if !volume_m3.is_finite() || volume_m3 <= 0.0 {
        return Err(MshStudyError::Solve(format!(
            "scaled mesh has unusable volume {volume_m3} m^3"
        )));
    }

    let bodies = connected_components(&mesh);
    if bodies != 1 {
        return Err(MshStudyError::DisconnectedMesh { bodies });
    }
    let boundary = Boundary::new(&mesh);
    let mut regions = AppliedRegions {
        tolerance_m: boundary.tol_m,
        support_nodes: Vec::with_capacity(spec.supports.len()),
        load_faces: Vec::with_capacity(spec.loads.len()),
    };
    let (dirichlet, owners, mut supports) =
        apply_supports(&boundary, &spec.supports, spec.length_unit, &mut regions)?;
    let (tractions, loads) = apply_loads(
        &boundary,
        &spec.loads,
        &dirichlet,
        spec.length_unit,
        &mut regions,
    )?;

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
            run_id: "msh-study".to_owned(),
            artifact_subdir: "msh-study".to_owned(),
        },
    )
    .map_err(|e| match e {
        fem::SolverError::SingularSystem => MshStudyError::Solve(format!(
            "{e}: supports must prevent all rigid-body translations and rotations"
        )),
        other => MshStudyError::Solve(other.to_string()),
    })?;

    // Negated so NaN fails closed.
    let balanced = elastic.relative_force_residual <= EQUILIBRIUM_REL_TOL
        && elastic.relative_moment_residual <= EQUILIBRIUM_REL_TOL;
    if !balanced {
        return Err(MshStudyError::Solve(format!(
            "reactions do not balance applied loads (relative force residual {:.3e}, \
             moment {:.3e})",
            elastic.relative_force_residual, elastic.relative_moment_residual
        )));
    }
    if let Some(idx) = elastic
        .element_von_mises_pa
        .iter()
        .position(|s| !s.is_finite())
    {
        return Err(MshStudyError::Solve(format!(
            "non-finite von Mises stress in tet {idx}"
        )));
    }

    for ((&(dof, _), &owner), &r) in dirichlet.iter().zip(&owners).zip(&elastic.reactions) {
        supports[owner].reaction_n[dof % 3] += r;
    }

    let (disp_node, max_displacement_m) =
        peak((0..mesh.nodes.len()).map(|n| elastic.displacement(n).length()));
    let (vm_tet, peak_von_mises_pa) = peak(elastic.element_von_mises_pa.iter().copied());
    let peak_centroid = mesh.tets[vm_tet]
        .iter()
        .fold(Vec3::ZERO, |sum, &n| sum + mesh.nodes[n])
        * 0.25;
    let vm_vol_sum: f64 = mesh
        .tets
        .iter()
        .zip(&elastic.element_von_mises_pa)
        .map(|(&t, &vm)| vm * (tet_det6(&mesh.nodes, t) / 6.0))
        .sum();
    let volume_weighted_mean_von_mises_pa = vm_vol_sum / volume_m3;

    let solution = MshStudySolution {
        source_label: source_label.to_owned(),
        input_length_unit: spec.length_unit,
        bbox_min_m: boundary.lo,
        bbox_max_m: boundary.hi,
        volume_m3,
        boundary_face_count: boundary.faces.len(),
        max_displacement_at_m: xyz(mesh.nodes[disp_node]),
        peak_von_mises_at_m: xyz(peak_centroid),
        mesh,
        elastic,
        supports,
        loads,
        max_displacement_m,
        peak_von_mises_pa,
        volume_weighted_mean_von_mises_pa,
    };
    Ok((solution, regions))
}

/// Loads, solves and publishes artifacts for a user-supplied `.msh` file.
///
/// On error the database stays unchanged. A failed install attempts to restore
/// both files and reports any retained backups. The pair is not crash-atomic.
pub fn run_msh_file_study(
    path: &Path,
    spec: &MshStudySpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<MshStudyReport> {
    run_selected_msh_study(path, spec, None, out_dir, db).map(|(report, _)| report)
}

struct MeshOrigin {
    label: String,
    sha256: String,
    bytes: usize,
}

pub(crate) fn run_selected_msh_study(
    path: &Path,
    spec: &MshStudySpec,
    selected: Option<&MeshSelection>,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<(MshStudyReport, String)> {
    spec.validate()?;
    validate_out_dir(out_dir)?;
    // Compare the very buffer passed to the importer. Reopening the file
    // between hashing and parsing would allow a different mesh to be solved.
    let bytes = read_mesh_bytes(path)?;
    let origin = MeshOrigin {
        label: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        sha256: sha256_hex(&bytes),
        bytes: bytes.len(),
    };
    if selected.is_some_and(|input| input.sha256 != origin.sha256) {
        return Err(invalid(
            "the selected MSH file changed. Choose the mesh again",
        ));
    }
    let mesh = parse_mesh_bytes(path, &bytes, spec.reorient_inverted)?;
    drop(bytes);
    let solved = solve_with_regions(&path.display().to_string(), &mesh, spec)?;
    let report = publish_solution(solved, &origin, spec, out_dir, db)?;
    Ok((report, origin.sha256))
}

/// Parses, solves and publishes artifacts for inline Gmsh ASCII `.msh` text.
///
/// Uses the same publication and recovery behavior as [`run_msh_file_study`].
pub fn run_msh_str_study(
    source_label: &str,
    msh_src: &str,
    spec: &MshStudySpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<MshStudyReport> {
    spec.validate()?;
    validate_out_dir(out_dir)?;
    let mesh = read_msh_str_with(
        msh_src,
        MshImportOptions {
            reorient_inverted: spec.reorient_inverted,
        },
    )?;
    let origin = MeshOrigin {
        label: source_label.to_owned(),
        sha256: sha256_hex(msh_src.as_bytes()),
        bytes: msh_src.len(),
    };
    let solved = solve_with_regions(source_label, &mesh, spec)?;
    publish_solution(solved, &origin, spec, out_dir, db)
}

fn publish_solution(
    (solution, regions): (MshStudySolution, AppliedRegions),
    origin: &MeshOrigin,
    spec: &MshStudySpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<MshStudyReport> {
    let mesh_file = format!("{}.msh_study.vtk", spec.name);
    let report_file = format!("{}.msh_study.json", spec.name);
    let uri = |file: &str| format!("{MSH_STUDY_URI_PREFIX}/{}/{file}", spec.name);
    let vtk = result_mesh_vtk(&solution, origin).into_bytes();
    let vtk_sha256 = sha256_hex(&vtk);
    let status = solution.status_line(&spec.name);
    let mut report_json = to_json_pretty(&report_value(
        spec,
        &solution,
        &regions,
        origin,
        &status,
        &uri(&mesh_file),
        &vtk_sha256,
    ))
    .map_err(|e| MshStudyError::Publish(e.to_string()))?;
    report_json.push('\n');

    let mut staged_db = db.clone();
    let mut register = |file: &str, kind, format: &str, bytes: &[u8]| {
        let sha256 = sha256_hex(bytes);
        let metadata = BTreeMap::from([
            ("source".to_owned(), origin.label.clone()),
            ("source_sha256".to_owned(), origin.sha256.clone()),
            ("source_bytes".to_owned(), origin.bytes.to_string()),
            ("topology".to_owned(), "tet4".to_owned()),
            ("format".to_owned(), format.to_owned()),
            ("sha256".to_owned(), sha256.clone()),
            (
                "input_length_unit".to_owned(),
                solution.input_length_unit.symbol().to_owned(),
            ),
            ("output_units".to_owned(), "SI (m, N, Pa)".to_owned()),
            ("mesh_caveat".to_owned(), MESH_APPROXIMATION_NOTE.to_owned()),
        ]);
        let uri = uri(file);
        MshStudyArtifact {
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
        .map_err(|e| MshStudyError::Publish(e.to_string()))?;

    write_files(
        out_dir,
        &spec.name,
        &[(&mesh_file, &vtk), (&report_file, report_json.as_bytes())],
    )?;
    *db = staged_db;

    Ok(MshStudyReport {
        solution,
        status,
        report_json,
        report,
        result_mesh,
    })
}

fn xyz(p: Vec3) -> [f64; 3] {
    [p.x, p.y, p.z]
}

fn peak(values: impl Iterator<Item = f64>) -> (usize, f64) {
    values.enumerate().fold(
        (0, 0.0),
        |best, (i, v)| {
            if v > best.1 { (i, v) } else { best }
        },
    )
}

fn connected_components(mesh: &TetMesh) -> usize {
    let n = mesh.nodes.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let mut rank = vec![0u8; n];
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let union = |parent: &mut [usize], rank: &mut [u8], a: usize, b: usize| {
        let ra = find(parent, a);
        let rb = find(parent, b);
        if ra == rb {
            return;
        }
        match rank[ra].cmp(&rank[rb]) {
            std::cmp::Ordering::Less => parent[ra] = rb,
            std::cmp::Ordering::Greater => parent[rb] = ra,
            std::cmp::Ordering::Equal => {
                parent[rb] = ra;
                rank[ra] += 1;
            }
        }
    };
    for &[a, b, c, d] in &mesh.tets {
        union(&mut parent, &mut rank, a, b);
        union(&mut parent, &mut rank, a, c);
        union(&mut parent, &mut rank, a, d);
    }
    let mut roots = BTreeSet::new();
    for i in 0..n {
        roots.insert(find(&mut parent, i));
    }
    roots.len()
}

/// Deterministic exterior boundary faces and nodes of the scaled mesh (in metres).
struct Boundary<'a> {
    nodes: &'a [Vec3],
    faces: Vec<[usize; 3]>,
    face_nodes: BTreeSet<usize>,
    lo: [f64; 3],
    hi: [f64; 3],
    tol_m: f64,
}

impl<'a> Boundary<'a> {
    fn new(mesh: &'a TetMesh) -> Self {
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
        let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for &p in &mesh.nodes {
            for (axis, c) in xyz(p).into_iter().enumerate() {
                lo[axis] = lo[axis].min(c);
                hi[axis] = hi[axis].max(c);
            }
        }
        let diag = (Vec3::new(hi[0], hi[1], hi[2]) - Vec3::new(lo[0], lo[1], lo[2])).length();
        Self {
            nodes: &mesh.nodes,
            face_nodes: faces.iter().flatten().copied().collect(),
            faces,
            lo,
            hi,
            tol_m: REGION_TOL_DIAG * diag,
        }
    }

    fn selector(&self, region: &Region, unit: LengthUnit) -> impl Fn(usize) -> bool + '_ {
        let (min, max) = region.limits_m(self.lo, self.hi, unit.scale_to_m());
        move |node| {
            xyz(self.nodes[node])
                .into_iter()
                .zip(min.into_iter().zip(max))
                .all(|(c, (lo, hi))| lo - self.tol_m <= c && c <= hi + self.tol_m)
        }
    }
}

type AppliedSupports = (Vec<(usize, f64)>, Vec<usize>, Vec<SupportResult>);

fn apply_supports(
    boundary: &Boundary<'_>,
    supports: &[Support],
    unit: LengthUnit,
    regions: &mut AppliedRegions,
) -> Result<AppliedSupports> {
    let mut held: BTreeMap<usize, usize> = BTreeMap::new();
    let mut results = Vec::with_capacity(supports.len());
    for (index, support) in supports.iter().enumerate() {
        let inside = boundary.selector(&support.region, unit);
        let mut nodes = Vec::new();
        for &node in boundary.face_nodes.iter().filter(|&&n| inside(n)) {
            nodes.push(node);
            for axis in (0..3).filter(|&a| support.fixed_axes[a]) {
                held.entry(3 * node + axis).or_insert(index);
            }
        }
        if nodes.is_empty() {
            return Err(MshStudyError::EmptyRegion {
                kind: "support",
                name: support.name.clone(),
                region: support.region.format_with_unit(unit),
            });
        }
        results.push(SupportResult {
            name: support.name.clone(),
            node_count: nodes.len(),
            reaction_n: [0.0; 3],
        });
        regions.support_nodes.push(nodes);
    }
    let (dofs, owners) = held.into_iter().map(|(dof, s)| ((dof, 0.0), s)).unzip();
    Ok((dofs, owners, results))
}

fn apply_loads(
    boundary: &Boundary<'_>,
    loads: &[Load],
    dirichlet: &[(usize, f64)],
    unit: LengthUnit,
    regions: &mut AppliedRegions,
) -> Result<(Vec<TractionFace>, Vec<LoadResult>)> {
    let held: BTreeSet<usize> = dirichlet.iter().map(|&(dof, _)| dof).collect();
    let mut tractions = Vec::new();
    let mut results = Vec::with_capacity(loads.len());
    for load in loads {
        let inside = boundary.selector(&load.region, unit);
        let faces: Vec<[usize; 3]> = boundary
            .faces
            .iter()
            .copied()
            .filter(|f| f.iter().all(|&n| inside(n)))
            .collect();
        if faces.is_empty() {
            return Err(MshStudyError::EmptyRegion {
                kind: "load",
                name: load.name.clone(),
                region: load.region.format_with_unit(unit),
            });
        }
        let moves_something = faces
            .iter()
            .flatten()
            .any(|&n| (0..3).any(|a| load.force_n[a] != 0.0 && !held.contains(&(3 * n + a))));
        if !moves_something {
            return Err(invalid(format!(
                "load `{}` acts only on supported nodes, so it cannot deform the mesh",
                load.name
            )));
        }
        let area_m2: f64 = faces
            .iter()
            .map(|f| {
                let [a, b, c] = f.map(|n| boundary.nodes[n]);
                0.5 * (b - a).cross(c - a).length()
            })
            .sum();
        if !area_m2.is_finite() || area_m2 <= 0.0 {
            return Err(invalid(format!(
                "load `{}` selected faces with unusable area {area_m2} m^2",
                load.name
            )));
        }
        let [x, y, z] = load.force_n;
        let traction_pa = Vec3::new(x, y, z) * (1.0 / area_m2);
        tractions.extend(
            faces
                .iter()
                .map(|&nodes| TractionFace { nodes, traction_pa }),
        );
        results.push(LoadResult {
            name: load.name.clone(),
            face_count: faces.len(),
            area_m2,
        });
        regions.load_faces.push(faces);
    }
    Ok((tractions, results))
}

fn object<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonValue {
    JsonValue::Object(entries.map(|(k, v)| (k.to_owned(), v)).into())
}

fn num(v: f64) -> JsonValue {
    // Adding zero maps -0.0 to +0.0 for canonical output.
    JsonValue::Float(v + 0.0)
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
    spec: &MshStudySpec,
    solution: &MshStudySolution,
    regions: &AppliedRegions,
    origin: &MeshOrigin,
    status: &str,
    mesh_uri: &str,
    mesh_sha256: &str,
) -> JsonValue {
    let e = &solution.elastic;
    let unit = solution.input_length_unit;
    let supports = spec
        .supports
        .iter()
        .zip(&solution.supports)
        .zip(&regions.support_nodes)
        .map(|((s, r), nodes)| {
            object([
                ("name", text(&s.name)),
                ("region", text(s.region.format_with_unit(unit))),
                (
                    "fixed_axes",
                    JsonValue::Array(s.fixed_axes.map(JsonValue::Bool).into()),
                ),
                ("node_count", count(r.node_count)),
                (
                    "node_indices",
                    JsonValue::Array(nodes.iter().copied().map(count).collect()),
                ),
                ("reaction_n", vec3(r.reaction_n)),
            ])
        });
    let loads = spec
        .loads
        .iter()
        .zip(&solution.loads)
        .zip(&regions.load_faces)
        .map(|((l, r), faces)| {
            object([
                ("name", text(&l.name)),
                ("region", text(l.region.format_with_unit(unit))),
                ("force_n", vec3(l.force_n)),
                ("face_count", count(r.face_count)),
                (
                    "face_node_indices",
                    JsonValue::Array(
                        faces
                            .iter()
                            .map(|face| JsonValue::Array(face.map(count).into()))
                            .collect(),
                    ),
                ),
                ("area_m2", num(r.area_m2)),
            ])
        });
    object([
        ("schema", text(MSH_STUDY_SCHEMA)),
        ("name", text(&spec.name)),
        ("source", text(&origin.label)),
        ("source_sha256", text(&origin.sha256)),
        ("source_bytes", count(origin.bytes)),
        ("status", text(status)),
        (
            "units",
            object([
                ("input_length_unit", text(unit.symbol())),
                ("input_length_scale_to_m", num(unit.scale_to_m())),
                ("solve_length_unit", text("m")),
                ("force_unit", text("N")),
                ("stress_unit", text("Pa")),
                ("statement", text(solution.units_statement())),
            ]),
        ),
        (
            "boundary_selection",
            object([
                ("mode", text("bounding_box_region")),
                (
                    "index_basis",
                    text("zero-based VTK point indices, not Gmsh tags"),
                ),
                ("tolerance_m", num(regions.tolerance_m)),
                (
                    "named_groups_preserved",
                    JsonValue::Bool(IMPORTER_PRESERVES_NAMED_GROUPS),
                ),
                ("note", text(BOUNDARY_SELECTION_NOTE)),
            ]),
        ),
        (
            "mesh_approximation",
            object([
                ("method", text("imported_linear_tet4_direct")),
                ("voxelized", JsonValue::Bool(false)),
                ("element_order", JsonValue::Int(1)),
                ("surface_stress_approximate", JsonValue::Bool(true)),
                ("note", text(MESH_APPROXIMATION_NOTE)),
            ]),
        ),
        (
            "mesh",
            object([
                ("node_count", count(solution.mesh.nodes.len())),
                ("tet_count", count(solution.mesh.tets.len())),
                ("topology", text("tet4")),
                ("reorient_inverted", JsonValue::Bool(spec.reorient_inverted)),
                ("dofs", count(3 * solution.mesh.nodes.len())),
                ("max_dofs", count(MAX_DOFS)),
                ("boundary_face_count", count(solution.boundary_face_count)),
                ("volume_m3", num(solution.volume_m3)),
                ("bbox_min_m", vec3(solution.bbox_min_m)),
                ("bbox_max_m", vec3(solution.bbox_max_m)),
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
                    "max_displacement_mm",
                    num(solution.max_displacement_m * 1e3),
                ),
                (
                    "max_displacement_at_m",
                    vec3(solution.max_displacement_at_m),
                ),
                ("element_peak_von_mises_pa", num(solution.peak_von_mises_pa)),
                (
                    "element_peak_von_mises_at_m",
                    vec3(solution.peak_von_mises_at_m),
                ),
                (
                    "volume_weighted_mean_von_mises_pa",
                    num(solution.volume_weighted_mean_von_mises_pa),
                ),
            ]),
        ),
        (
            "result_mesh",
            object([("uri", text(mesh_uri)), ("sha256", text(mesh_sha256))]),
        ),
    ])
}

/// Legacy ASCII VTK unstructured grid in SI units (`m`, `Pa`).
fn result_mesh_vtk(solution: &MshStudySolution, origin: &MeshOrigin) -> String {
    let (nodes, tets) = (&solution.mesh.nodes, &solution.mesh.tets);
    let mut out = String::new();
    // Title line is limited to 256 characters by the legacy VTK specification.
    let _ = writeln!(
        out,
        "# vtk DataFile Version 3.0\n\
         MSH FEM study (input {u}, output SI m/N/Pa). Direct linear tet4 mesh (not voxelized); \
         element stresses are constant and mesh-dependent. source_sha256={}\n\
         ASCII\nDATASET UNSTRUCTURED_GRID\nPOINTS {} double",
        origin.sha256,
        nodes.len(),
        u = solution.input_length_unit,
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

fn io_error(path: &Path, message: impl fmt::Display) -> MshStudyError {
    MshStudyError::Io {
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
        ".{name}.msh_study-{}-{}",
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
    if let Err(error) = &result {
        // Retain the staging directory unless every backup is known absent.
        let retained: Vec<_> = files
            .iter()
            .map(|(file, _)| backup_path(&staging, file))
            .filter(|path| {
                !matches!(
                    fs::symlink_metadata(path),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound
                )
            })
            .map(|path| path.display().to_string())
            .collect();
        if !retained.is_empty() {
            return Err(io_error(
                &staging,
                format!(
                    "{error}. Previous files could not be restored. Check {}",
                    retained.join(", ")
                ),
            ));
        }
    }
    let _ = fs::remove_dir_all(&staging);
    result
}

fn backup_path(staging: &Path, file: &str) -> PathBuf {
    staging.join(format!("{file}.previous"))
}

fn same_revision(old: &fs::Metadata, current: &fs::Metadata) -> bool {
    if !current.is_file()
        || current.len() != old.len()
        || !matches!((old.modified(), current.modified()), (Ok(a), Ok(b)) if a == b)
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (old.dev(), old.ino(), old.ctime(), old.ctime_nsec())
            == (
                current.dev(),
                current.ino(),
                current.ctime(),
                current.ctime_nsec(),
            )
    }
    #[cfg(not(unix))]
    {
        matches!((old.created(), current.created()), (Ok(a), Ok(b)) if a == b)
    }
}

/// Record only moves this publication actually made. A pre-existing file
/// under either name is never, by itself, authority to undo a move.
struct Placement<'a> {
    target: PathBuf,
    backup: PathBuf,
    previous: Option<fs::Metadata>,
    installed: Option<fs::Metadata>,
    expected: &'a [u8],
}

impl Placement<'_> {
    fn install(&mut self, staging: &Path, file: &str) -> Result<()> {
        if exists_as(&self.target, false)? {
            if exists_as(&self.backup, false)? {
                return Err(io_error(&self.backup, "backup already occupied"));
            }
            fs::rename(&self.target, &self.backup).map_err(|e| io_error(&self.target, e))?;
            self.previous =
                Some(fs::symlink_metadata(&self.backup).map_err(|e| io_error(&self.backup, e))?);
        }
        #[cfg(test)]
        restore_tests::before_install(staging, file, &self.target);
        if exists_as(&self.target, false)? {
            return Err(io_error(&self.target, "occupied after staging"));
        }
        fs::rename(staging.join(file), &self.target).map_err(|e| io_error(&self.target, e))?;
        self.installed =
            Some(fs::symlink_metadata(&self.target).map_err(|e| io_error(&self.target, e))?);
        Ok(())
    }

    fn undo(&self) -> Result<()> {
        if self.installed.is_none() && self.previous.is_none() {
            return Ok(());
        }
        let occupied = exists_as(&self.target, false)?;
        if occupied {
            // Even a same-size edit with a restored timestamp must survive.
            let changed = || io_error(&self.target, "occupied or changed during export");
            let installed = self.installed.as_ref().ok_or_else(changed)?;
            let size = self.expected.len() as u64;
            let (bytes, digest) = fs::File::open(&self.target)
                .and_then(|f| sha256_reader(&mut f.take(size + 1)))
                .map_err(|e| io_error(&self.target, e))?;
            let current =
                fs::symlink_metadata(&self.target).map_err(|e| io_error(&self.target, e))?;
            if bytes != size
                || digest != sha256_hex(self.expected)
                || !same_revision(installed, &current)
            {
                return Err(changed());
            }
        }
        if let Some(original) = &self.previous {
            let saved =
                fs::symlink_metadata(&self.backup).map_err(|e| io_error(&self.backup, e))?;
            if !same_revision(original, &saved) {
                return Err(io_error(&self.backup, "backup changed during export"));
            }
            fs::rename(&self.backup, &self.target).map_err(|e| io_error(&self.backup, e))?;
        } else if occupied {
            fs::remove_file(&self.target).map_err(|e| io_error(&self.target, e))?;
        }
        Ok(())
    }
}

/// Recoverable for ordinary I/O failures. Writers to one result pair must
/// still serialize: checks and path-based renames are separate operations.
/// The two moves are not atomic across a process or machine failure.
fn commit(staging: &Path, out_dir: &Path, files: &[(&str, &[u8])]) -> Result<()> {
    let mut moves = Vec::with_capacity(files.len());
    for &(file, expected) in files {
        let mut entry = Placement {
            target: out_dir.join(file),
            backup: backup_path(staging, file),
            previous: None,
            installed: None,
            expected,
        };
        let result = entry.install(staging, file);
        moves.push(entry);
        if let Err(error) = result {
            let failures: Vec<_> = moves
                .iter()
                .rev()
                .filter_map(|entry| entry.undo().err().map(|e| e.to_string()))
                .collect();
            if failures.is_empty() {
                return Err(error);
            }
            return Err(io_error(
                staging,
                format!("{error}. Rollback incomplete: {}", failures.join(". ")),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod restore_tests {
    use super::*;
    use std::cell::Cell;

    const REPORT: &str = "probe.msh_study.json";
    const MESH: &str = "probe.msh_study.vtk";
    const BRACKET: &str = include_str!("../../../domains/sim/fem/tests/fixtures/l_bracket.msh");

    #[derive(Clone, Copy)]
    enum Conflict {
        RemoveStage,
        OccupyReport,
        EditMesh,
    }
    thread_local! {
        static CONFLICT: Cell<Option<Conflict>> = const { Cell::new(None) };
    }

    // The first output is installed and the second original has moved to
    // backup. Exercise real filesystem failures on this test thread only.
    pub(super) fn before_install(staging: &Path, file: &str, target: &Path) {
        if file != REPORT {
            return;
        }
        match CONFLICT.with(Cell::take) {
            None => {}
            Some(Conflict::RemoveStage) => fs::remove_file(staging.join(file)).unwrap(),
            Some(Conflict::OccupyReport) => fs::write(target, b"new owner").unwrap(),
            Some(Conflict::EditMesh) => {
                let mesh = target.with_extension("vtk");
                let meta = fs::metadata(&mesh).unwrap();
                fs::write(&mesh, vec![b'X'; meta.len() as usize]).unwrap();
                fs::File::options()
                    .write(true)
                    .open(mesh)
                    .unwrap()
                    .set_modified(meta.modified().unwrap())
                    .unwrap();
                fs::create_dir(target).unwrap();
                fs::write(target.join("held"), b"occupied").unwrap();
            }
        }
    }

    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn failed_study(conflict: Conflict, prior_mesh: bool) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "msh-restore-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let folder = Folder(root);
        let dir = &folder.0;
        let report = dir.join(REPORT);
        let mesh = dir.join(MESH);
        fs::write(&report, b"previous report").unwrap();
        if prior_mesh {
            fs::write(&mesh, b"previous mesh").unwrap();
        }
        let spec = MshStudySpec {
            name: "probe".into(),
            length_unit: LengthUnit::Meters,
            reorient_inverted: true,
            material_name: "steel".into(),
            youngs_pa: 200e9,
            poisson: 0.3,
            supports: vec![Support::clamp("base", Region::Side(BoxSide::XMin))],
            loads: vec![Load {
                name: "tip".into(),
                region: Region::Side(BoxSide::XMax),
                force_n: [0.0, -250.0, 0.0],
            }],
        };
        let mut db = AssetDb::new();
        let sid = db.subscribe("mesh output", None);
        CONFLICT.with(|mode| mode.set(Some(conflict)));
        let result = run_msh_str_study("bracket.msh", BRACKET, &spec, dir, &mut db);
        assert!(
            CONFLICT.with(Cell::take).is_none(),
            "second install was not reached"
        );
        let Err(error) = result else {
            panic!("export replaced another writer")
        };
        assert_eq!(db.asset_count(), 0);
        assert!(db.drain_events(sid).is_empty());
        let staging: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".probe.")
            })
            .collect();
        if matches!(conflict, Conflict::EditMesh) {
            let current = fs::read(&mesh).unwrap();
            assert!(!current.is_empty() && current.iter().all(|&byte| byte == b'X'));
            assert_eq!(fs::read(report.join("held")).unwrap(), b"occupied");
        } else if prior_mesh {
            assert_eq!(fs::read(&mesh).unwrap(), b"previous mesh");
        } else {
            assert!(!mesh.try_exists().unwrap());
        }
        if matches!(conflict, Conflict::RemoveStage) {
            assert_eq!(fs::read(&report).unwrap(), b"previous report");
            assert!(staging.is_empty());
        } else {
            if matches!(conflict, Conflict::OccupyReport) {
                assert_eq!(fs::read(&report).unwrap(), b"new owner");
            }
            assert_eq!(staging.len(), 1, "{error}");
            assert!(
                error
                    .to_string()
                    .contains(&staging[0].display().to_string()),
                "{error}"
            );
            assert_eq!(
                fs::read(backup_path(&staging[0], REPORT)).unwrap(),
                b"previous report"
            );
            assert!(
                error
                    .to_string()
                    .contains(&backup_path(&staging[0], REPORT).display().to_string()),
                "{error}"
            );
            if matches!(conflict, Conflict::EditMesh) && prior_mesh {
                assert_eq!(
                    fs::read(backup_path(&staging[0], MESH)).unwrap(),
                    b"previous mesh"
                );
                assert!(
                    error
                        .to_string()
                        .contains(&backup_path(&staging[0], MESH).display().to_string()),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn missing_second_stage_restores_originals_and_undoes_a_new_install() {
        for previous in [true, false] {
            failed_study(Conflict::RemoveStage, previous);
        }
    }

    #[test]
    fn competing_report_after_backup_is_preserved() {
        failed_study(Conflict::OccupyReport, true);
    }

    #[test]
    fn failed_restore_cannot_overwrite_changes_to_the_first_file() {
        failed_study(Conflict::EditMesh, true);
    }

    #[test]
    fn failed_restore_cannot_delete_changes_to_a_new_file() {
        failed_study(Conflict::EditMesh, false);
    }
}
