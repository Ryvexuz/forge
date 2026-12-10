//! General-purpose LS-DYNA `.k` keyword importer, unit/coordinate normalizer,
//! mesh-quality analyzer, multi-resolution structural extractor, and provenance validator.
//!
//! Supports fixed-width (8/10/16-column) and comma-separated free-format LS-DYNA decks:
//! `*NODE`, `*ELEMENT_SHELL` (3/4-node), `*ELEMENT_BEAM`, `*ELEMENT_SOLID`, `*PART`,
//! `*SECTION_SHELL` (thickness, NLOC, NIP), `*MAT_ELASTIC`,
//! `*MAT_PIECEWISE_LINEAR_PLASTICITY` (`MAT_024` incl. Cowper-Symonds `C`, `P`),
//! `*DEFINE_CURVE`, `*CONSTRAINED_SPOTWELD`, `*ELEMENT_MASS`, `*INITIAL_VELOCITY`,
//! and `*INCLUDE` with strict path-containment and cycle guards.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Supported input unit conventions in LS-DYNA `.k` decks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitSystem {
    /// SI base units: metres, seconds, kilograms, newtons, pascals.
    SiMetersKgSec,
    /// Automotive LS-DYNA standard: millimetres, milliseconds, kilograms (kN, GPa, kg/mm^3).
    MmMsKg,
    /// Metric engineering standard: millimetres, seconds, tonnes (N, MPa, tonne/mm^3).
    MmSecTonne,
}

impl UnitSystem {
    /// Multiplicative scale factors `(length_to_m, time_to_s, mass_to_kg, force_to_n, stress_to_pa, density_to_kg_m3)`.
    pub fn scale_factors(self) -> UnitScaleFactors {
        match self {
            Self::SiMetersKgSec => UnitScaleFactors {
                length_to_m: 1.0,
                time_to_s: 1.0,
                mass_to_kg: 1.0,
                velocity_to_mps: 1.0,
                force_to_n: 1.0,
                stress_to_pa: 1.0,
                density_to_kg_m3: 1.0,
                rate_to_inv_s: 1.0,
            },
            Self::MmMsKg => UnitScaleFactors {
                length_to_m: 1.0e-3,
                time_to_s: 1.0e-3,
                mass_to_kg: 1.0,
                velocity_to_mps: 1.0,      // mm / ms == m / s
                force_to_n: 1.0e3,         // kg * mm / ms^2 == kN
                stress_to_pa: 1.0e9,       // kN / mm^2 == GPa
                density_to_kg_m3: 1.0e9,   // kg / mm^3 -> kg / m^3
                rate_to_inv_s: 1.0e3,      // 1 / ms -> 1 / s
            },
            Self::MmSecTonne => UnitScaleFactors {
                length_to_m: 1.0e-3,
                time_to_s: 1.0,
                mass_to_kg: 1.0e3,         // tonne -> kg
                velocity_to_mps: 1.0e-3,   // mm / s -> m / s
                force_to_n: 1.0,           // tonne * mm / s^2 == N
                stress_to_pa: 1.0e6,       // N / mm^2 == MPa
                density_to_kg_m3: 1.0e12,  // tonne / mm^3 -> kg / m^3
                rate_to_inv_s: 1.0,        // 1 / s -> 1 / s
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnitScaleFactors {
    pub length_to_m: f64,
    pub time_to_s: f64,
    pub mass_to_kg: f64,
    pub velocity_to_mps: f64,
    pub force_to_n: f64,
    pub stress_to_pa: f64,
    pub density_to_kg_m3: f64,
    pub rate_to_inv_s: f64,
}

/// Coordinate frame conventions supported when normalizing to crash-sim (`+X` forward, `+Y` up, `+Z` right).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxisConvention {
    /// Already in crash-sim coordinates (`+X` forward, `+Y` up, `+Z` right).
    CrashSimForwardXUpY,
    /// Standard LS-DYNA / SAE automotive coordinates (`+X` rearward, `+Y` right, `+Z` up).
    /// Maps `(x, y, z)_dyna -> (-x, z, y)_sim` (proper right-handed rotation, det = +1).
    LsDynaAutomotiveRearXUpZ,
}

impl AxisConvention {
    #[inline]
    pub fn map_vec3(self, v: [f64; 3]) -> [f64; 3] {
        match self {
            Self::CrashSimForwardXUpY => v,
            Self::LsDynaAutomotiveRearXUpZ => [-v[0], v[2], v[1]],
        }
    }
}

/// Multi-resolution extraction fidelity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FidelityLevel {
    Full,
    Medium,
    Coarse,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LsDynaError {
    Io(String),
    Parse { line: usize, file: String, reason: String },
    IncludeTraversal { file: String, include_path: String, reason: String },
    IncludeCycle { include_path: String },
    MissingReference { kind: &'static str, id: i64 },
    InvalidValue(String),
}

impl fmt::Display for LsDynaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(s) => write!(f, "I/O error: {s}"),
            Self::Parse { line, file, reason } => write!(f, "{file}:{line}: parse error: {reason}"),
            Self::IncludeTraversal { file, include_path, reason } => {
                write!(f, "{file}: unsafe *INCLUDE `{include_path}` rejected: {reason}")
            }
            Self::IncludeCycle { include_path } => {
                write!(f, "cyclic *INCLUDE detected: `{include_path}`")
            }
            Self::MissingReference { kind, id } => {
                write!(f, "missing {kind} reference id={id}")
            }
            Self::InvalidValue(s) => write!(f, "invalid LS-DYNA deck value: {s}"),
        }
    }
}

impl std::error::Error for LsDynaError {}

#[derive(Debug, Clone, PartialEq)]
pub struct LsNode {
    pub nid: i64,
    pub pos: [f64; 3],
    pub tc: u8,
    pub rc: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsShellElement {
    pub eid: i64,
    pub pid: i64,
    pub nodes: [i64; 4],
    pub is_tri: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsBeamElement {
    pub eid: i64,
    pub pid: i64,
    pub n1: i64,
    pub n2: i64,
    pub n3: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsSolidElement {
    pub eid: i64,
    pub pid: i64,
    pub nodes: [i64; 8],
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsPart {
    pub pid: i64,
    pub title: String,
    pub secid: i64,
    pub mid: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsSectionShell {
    pub secid: i64,
    pub elform: i32,
    pub shrf: f64,
    pub nip: usize,
    pub thicknesses: [f64; 4],
    pub nloc: f64,
}

impl LsSectionShell {
    pub fn mean_thickness(&self) -> f64 {
        let mut sum = 0.0;
        let mut cnt = 0usize;
        for &t in &self.thicknesses {
            if t > 0.0 {
                sum += t;
                cnt += 1;
            }
        }
        if cnt > 0 {
            sum / (cnt as f64)
        } else {
            self.thicknesses[0]
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LsMaterial {
    Elastic {
        mid: i64,
        ro: f64,
        e: f64,
        pr: f64,
    },
    PiecewiseLinearPlasticity {
        mid: i64,
        ro: f64,
        e: f64,
        pr: f64,
        sigy: f64,
        etan: f64,
        fail: f64,
        c: f64,
        p: f64,
        lcss: i64,
        /// Inline `(eff_plastic_strain, eff_stress)` points from cards 3 & 4 if `lcss == 0`.
        inline_curve: Vec<[f64; 2]>,
    },
}

impl LsMaterial {
    pub fn mid(&self) -> i64 {
        match self {
            Self::Elastic { mid, .. } | Self::PiecewiseLinearPlasticity { mid, .. } => *mid,
        }
    }
    pub fn ro(&self) -> f64 {
        match self {
            Self::Elastic { ro, .. } | Self::PiecewiseLinearPlasticity { ro, .. } => *ro,
        }
    }
    pub fn e(&self) -> f64 {
        match self {
            Self::Elastic { e, .. } | Self::PiecewiseLinearPlasticity { e, .. } => *e,
        }
    }
    pub fn pr(&self) -> f64 {
        match self {
            Self::Elastic { pr, .. } | Self::PiecewiseLinearPlasticity { pr, .. } => *pr,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsCurve {
    pub lcid: i64,
    pub sfa: f64,
    pub sfo: f64,
    pub offa: f64,
    pub offo: f64,
    pub points: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsSpotWeld {
    pub id: Option<i64>,
    pub n1: i64,
    pub n2: i64,
    pub sn: f64,
    pub ss: f64,
    pub n_exp: f64,
    pub m_exp: f64,
    pub tf: f64,
    pub ep: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsMassElement {
    pub eid: i64,
    pub nid: i64,
    pub mass: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsInitialVelocity {
    pub nsid: i64,
    pub v: [f64; 3],
    pub vr: [f64; 3],
}

/// Raw parsed LS-DYNA `.k` deck prior to unit/axis normalization.
#[derive(Debug, Clone, PartialEq)]
pub struct LsDynaDeck {
    pub title: String,
    pub nodes: Vec<LsNode>,
    pub shells: Vec<LsShellElement>,
    pub beams: Vec<LsBeamElement>,
    pub solids: Vec<LsSolidElement>,
    pub parts: Vec<LsPart>,
    pub sections_shell: Vec<LsSectionShell>,
    pub materials: Vec<LsMaterial>,
    pub curves: Vec<LsCurve>,
    pub spotwelds: Vec<LsSpotWeld>,
    pub mass_elements: Vec<LsMassElement>,
    pub initial_velocities: Vec<LsInitialVelocity>,
    pub source_files: Vec<String>,
    pub sha256_hex: String,
}

/// Mesh quality summary for normalized SI shell elements.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshQualityMetrics {
    pub shell_count: usize,
    pub tri_count: usize,
    pub quad_count: usize,
    pub beam_count: usize,
    pub solid_count: usize,
    pub min_aspect_ratio: f64,
    pub max_aspect_ratio: f64,
    pub mean_aspect_ratio: f64,
    pub min_jacobian: f64,
    pub mean_jacobian: f64,
    pub max_warping_deg: f64,
    pub mean_warping_deg: f64,
    pub min_edge_length_m: f64,
    pub max_edge_length_m: f64,
    pub critical_cfl_dt_s: f64,
    pub degenerate_elements: Vec<i64>,
}

/// Derived SI structural properties for a single `*PART`.
#[derive(Debug, Clone, PartialEq)]
pub struct PartStructuralProperties {
    pub pid: i64,
    pub title: String,
    pub secid: i64,
    pub mid: i64,
    pub thickness_m: f64,
    pub nloc: f64,
    pub nip: usize,
    pub element_count: usize,
    pub area_m2: f64,
    pub mass_kg: f64,
    pub youngs_modulus_pa: f64,
    pub density_kg_m3: f64,
    pub poissons_ratio: f64,
    pub yield_stress_pa: f64,
    pub tangent_modulus_pa: f64,
    pub failure_strain: f64,
    pub cowper_symonds_c: f64,
    pub cowper_symonds_p: f64,
    pub hardening_curve_pa: Vec<[f64; 2]>,
}

/// Spot-weld connection with resolved part IDs and SI failure thresholds.
#[derive(Debug, Clone, PartialEq)]
pub struct WeldConnection {
    pub id: i64,
    pub n1: i64,
    pub n2: i64,
    pub part1: Option<i64>,
    pub part2: Option<i64>,
    pub sn_n: f64,
    pub ss_n: f64,
    pub n_exp: f64,
    pub m_exp: f64,
    pub tf_s: f64,
    pub ep_fail: f64,
}

/// Provenance and structural audit metadata for an ingested LS-DYNA vehicle deck.
#[derive(Debug, Clone, PartialEq)]
pub struct ProvenanceMetadata {
    pub sha256_hex: String,
    pub files: Vec<String>,
    pub unit_system: UnitSystem,
    pub axis_convention: AxisConvention,
    pub fidelity: FidelityLevel,
    pub node_count: usize,
    pub shell_count: usize,
    pub beam_count: usize,
    pub solid_count: usize,
    pub part_count: usize,
    pub spotweld_count: usize,
    pub lumped_mass_count: usize,
    pub total_structural_mass_kg: f64,
    pub total_lumped_mass_kg: f64,
    pub total_mass_kg: f64,
    pub validation_warnings: Vec<String>,
}

/// Normalized SI-unit vehicle structural deck ready for FEA simulation or multi-res extraction.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedVehicleDeck {
    pub title: String,
    pub nodes: Vec<LsNode>,
    pub shells: Vec<LsShellElement>,
    pub beams: Vec<LsBeamElement>,
    pub solids: Vec<LsSolidElement>,
    pub parts: Vec<LsPart>,
    pub sections_shell: Vec<LsSectionShell>,
    pub materials: Vec<LsMaterial>,
    pub curves: Vec<LsCurve>,
    pub spotwelds: Vec<LsSpotWeld>,
    pub mass_elements: Vec<LsMassElement>,
    pub initial_velocities: Vec<LsInitialVelocity>,
    pub quality: MeshQualityMetrics,
    pub part_properties: Vec<PartStructuralProperties>,
    pub weld_connections: Vec<WeldConnection>,
    pub provenance: ProvenanceMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveKeyword {
    None,
    Title,
    Node,
    ElementShell,
    ElementBeam,
    ElementSolid,
    Part,
    SectionShell,
    MatElastic,
    Mat024,
    DefineCurve,
    ConstrainedSpotweld { with_id: bool },
    ElementMass,
    InitialVelocity { generation: bool },
    Include,
}

/// Validates and resolves an `*INCLUDE` path strictly inside `root_dir`.
/// Rejects absolute paths, Windows drive prefixes, `..` traversal, NUL bytes, and
/// canonical targets escaping `root_dir`.
pub fn validate_include_path(
    root_dir: &Path,
    current_file: &str,
    include_raw: &str,
) -> Result<PathBuf, LsDynaError> {
    let trimmed = include_raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: include_raw.to_string(),
            reason: "empty include path".to_string(),
        });
    }
    if trimmed.contains('\0') {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: include_raw.to_string(),
            reason: "NUL byte in include path".to_string(),
        });
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: trimmed.to_string(),
            reason: "leading path separator (absolute path forbidden)".to_string(),
        });
    }
    // Reject Windows drive prefixes (e.g. C:\foo or \\server\share)
    let normalized = trimmed.replace('\\', "/");
    if normalized.len() >= 2 && normalized.as_bytes()[1] == b':' {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: trimmed.to_string(),
            reason: "drive-letter path forbidden".to_string(),
        });
    }
    let rel = Path::new(&normalized);
    if rel.is_absolute() {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: trimmed.to_string(),
            reason: "absolute include path forbidden".to_string(),
        });
    }
    for comp in rel.components() {
        match comp {
            Component::ParentDir => {
                return Err(LsDynaError::IncludeTraversal {
                    file: current_file.to_string(),
                    include_path: trimmed.to_string(),
                    reason: "parent traversal (`..`) forbidden".to_string(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(LsDynaError::IncludeTraversal {
                    file: current_file.to_string(),
                    include_path: trimmed.to_string(),
                    reason: "root/prefix component forbidden".to_string(),
                });
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }

    let joined = root_dir.join(rel);
    let canon_root = fs::canonicalize(root_dir).map_err(|e| {
        LsDynaError::Io(format!("cannot canonicalize deck root {}: {e}", root_dir.display()))
    })?;
    let canon_target = fs::canonicalize(&joined).map_err(|e| {
        LsDynaError::Io(format!("cannot resolve include `{trimmed}` ({}): {e}", joined.display()))
    })?;
    if !canon_target.starts_with(&canon_root) {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: trimmed.to_string(),
            reason: "resolved path escapes deck root directory".to_string(),
        });
    }
    Ok(canon_target)
}

/// Splits an LS-DYNA data card line into string fields, supporting comma-separated free format,
/// fixed-width columns (e.g. 8/10/16 chars), and whitespace-separated free format.
fn split_card_fields<'a>(line: &'a str, widths: &[usize]) -> Vec<&'a str> {
    if line.contains(',') {
        return line.split(',').map(str::trim).collect();
    }
    // Check if fixed-width slicing cleanly separates all non-empty tokens without splitting any token.
    if !widths.is_empty() && line.is_ascii() {
        let mut fixed_ok = true;
        let mut fields = Vec::with_capacity(widths.len());
        let bytes = line.as_bytes();
        let mut pos = 0usize;
        for &w in widths {
            if pos >= bytes.len() {
                fields.push("");
                continue;
            }
            let end = (pos + w).min(bytes.len());
            // If a non-whitespace character sits right across the boundary on BOTH sides,
            // fixed-width would cut a single token in half (unless it's a jammed exponent/sign).
            if end < bytes.len()
                && !bytes[end - 1].is_ascii_whitespace()
                && !bytes[end].is_ascii_whitespace()
                && bytes[end] != b'-'
                && bytes[end] != b'+'
            {
                fixed_ok = false;
                break;
            }
            fields.push(line[pos..end].trim());
            pos = end;
        }
        if fixed_ok {
            return fields;
        }
    }
    line.split_whitespace().collect()
}

fn parse_i64_field(
    fields: &[&str],
    idx: usize,
    default: Option<i64>,
    file: &str,
    line: usize,
    name: &str,
) -> Result<i64, LsDynaError> {
    let raw = fields.get(idx).copied().unwrap_or("").trim();
    if raw.is_empty() {
        if let Some(d) = default {
            return Ok(d);
        }
        return Err(LsDynaError::Parse {
            line,
            file: file.to_string(),
            reason: format!("missing integer field `{name}`"),
        });
    }
    raw.parse::<i64>().map_err(|_| LsDynaError::Parse {
        line,
        file: file.to_string(),
        reason: format!("invalid integer `{raw}` for `{name}`"),
    })
}

fn parse_f64_field(
    fields: &[&str],
    idx: usize,
    default: Option<f64>,
    file: &str,
    line: usize,
    name: &str,
) -> Result<f64, LsDynaError> {
    let raw = fields.get(idx).copied().unwrap_or("").trim();
    if raw.is_empty() {
        if let Some(d) = default {
            return Ok(d);
        }
        return Err(LsDynaError::Parse {
            line,
            file: file.to_string(),
            reason: format!("missing float field `{name}`"),
        });
    }
    // Support FORTRAN `D`/`d` exponent notation and compact `1.23-4` LS-DYNA floats
    let normalized = normalize_dyna_float(raw);
    let val = normalized.parse::<f64>().map_err(|_| LsDynaError::Parse {
        line,
        file: file.to_string(),
        reason: format!("invalid float `{raw}` for `{name}`"),
    })?;
    if !val.is_finite() {
        return Err(LsDynaError::Parse {
            line,
            file: file.to_string(),
            reason: format!("non-finite float `{raw}` for `{name}`"),
        });
    }
    Ok(val)
}

fn normalize_dyna_float(raw: &str) -> String {
    let s = raw.trim();
    if s.contains('D') || s.contains('d') {
        return s.replace(['D', 'd'], "E");
    }
    s.to_string()
}

struct ParseAccumulator {
    title: String,
    nodes: Vec<LsNode>,
    shells: Vec<LsShellElement>,
    beams: Vec<LsBeamElement>,
    solids: Vec<LsSolidElement>,
    parts: Vec<LsPart>,
    sections_shell: Vec<LsSectionShell>,
    materials: Vec<LsMaterial>,
    curves: Vec<LsCurve>,
    spotwelds: Vec<LsSpotWeld>,
    mass_elements: Vec<LsMassElement>,
    initial_velocities: Vec<LsInitialVelocity>,
    source_files: Vec<String>,
    hasher: Sha256,
}

impl ParseAccumulator {
    fn new() -> Self {
        Self {
            title: String::new(),
            nodes: Vec::new(),
            shells: Vec::new(),
            beams: Vec::new(),
            solids: Vec::new(),
            parts: Vec::new(),
            sections_shell: Vec::new(),
            materials: Vec::new(),
            curves: Vec::new(),
            spotwelds: Vec::new(),
            mass_elements: Vec::new(),
            initial_velocities: Vec::new(),
            source_files: Vec::new(),
            hasher: Sha256::new(),
        }
    }
}

/// Parses an in-memory LS-DYNA `.k` keyword string (any `*INCLUDE` is rejected for safety
/// because there is no root directory).
pub fn parse_k_str(text: &str) -> Result<LsDynaDeck, LsDynaError> {
    let mut acc = ParseAccumulator::new();
    let mut active_stack = HashSet::new();
    parse_single_source("<memory>", text, None, &mut active_stack, 0, &mut acc)?;
    let hash = format!("{:x}", acc.hasher.finalize());
    Ok(LsDynaDeck {
        title: acc.title,
        nodes: acc.nodes,
        shells: acc.shells,
        beams: acc.beams,
        solids: acc.solids,
        parts: acc.parts,
        sections_shell: acc.sections_shell,
        materials: acc.materials,
        curves: acc.curves,
        spotwelds: acc.spotwelds,
        mass_elements: acc.mass_elements,
        initial_velocities: acc.initial_velocities,
        source_files: acc.source_files,
        sha256_hex: hash,
    })
}

/// Loads an LS-DYNA `.k` deck from disk, resolving `*INCLUDE` files strictly within the
/// main deck's parent directory.
pub fn load_k_deck(path: impl AsRef<Path>) -> Result<LsDynaDeck, LsDynaError> {
    let path = path.as_ref();
    let root_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_root = fs::canonicalize(root_dir).map_err(|e| {
        LsDynaError::Io(format!("cannot access deck directory {}: {e}", root_dir.display()))
    })?;
    let canon_main = fs::canonicalize(path)
        .map_err(|e| LsDynaError::Io(format!("cannot read {}: {e}", path.display())))?;
    let text = fs::read_to_string(&canon_main)
        .map_err(|e| LsDynaError::Io(format!("cannot read {}: {e}", canon_main.display())))?;
    let file_label = canon_main
        .strip_prefix(&canon_root)
        .unwrap_or(&canon_main)
        .to_string_lossy()
        .replace('\\', "/");

    let mut acc = ParseAccumulator::new();
    let mut active_stack = HashSet::new();
    active_stack.insert(canon_main.clone());
    parse_single_source(
        &file_label,
        &text,
        Some(&canon_root),
        &mut active_stack,
        0,
        &mut acc,
    )?;
    let hash = format!("{:x}", acc.hasher.finalize());
    Ok(LsDynaDeck {
        title: acc.title,
        nodes: acc.nodes,
        shells: acc.shells,
        beams: acc.beams,
        solids: acc.solids,
        parts: acc.parts,
        sections_shell: acc.sections_shell,
        materials: acc.materials,
        curves: acc.curves,
        spotwelds: acc.spotwelds,
        mass_elements: acc.mass_elements,
        initial_velocities: acc.initial_velocities,
        source_files: acc.source_files,
        sha256_hex: hash,
    })
}

fn parse_single_source(
    file_label: &str,
    text: &str,
    root_dir: Option<&Path>,
    active_stack: &mut HashSet<PathBuf>,
    depth: usize,
    acc: &mut ParseAccumulator,
) -> Result<(), LsDynaError> {
    if depth > 16 {
        return Err(LsDynaError::IncludeCycle {
            include_path: format!("{file_label} (depth > 16)"),
        });
    }
    acc.source_files.push(file_label.to_string());
    acc.hasher.update(file_label.as_bytes());
    acc.hasher.update(b"\n");
    acc.hasher.update(text.as_bytes());

    let mut mode = ActiveKeyword::None;
    let mut card_buf: Vec<(usize, String)> = Vec::new();
    let mut current_curve: Option<LsCurve> = None;

    let flush_curve = |current_curve: &mut Option<LsCurve>, acc: &mut ParseAccumulator| {
        if let Some(c) = current_curve.take() {
            acc.curves.push(c);
        }
    };

    for (zero_idx, raw_line) in text.lines().enumerate() {
        let line_no = zero_idx + 1;
        let line_trimmed = raw_line.trim_end_matches('\r');
        let stripped = line_trimmed.trim();
        if stripped.is_empty() || stripped.starts_with('$') {
            continue;
        }
        if let Some(kw_raw) = stripped.strip_prefix('*') {
            // Flush incomplete multi-card material/solid if transitioning keywords
            flush_pending_card(mode, &mut card_buf, file_label, acc)?;
            flush_curve(&mut current_curve, acc);

            let kw = kw_raw.trim().to_ascii_uppercase();
            mode = if kw == "KEYWORD" || kw == "END" || kw.starts_with("COMMENT") {
                ActiveKeyword::None
            } else if kw == "TITLE" {
                ActiveKeyword::Title
            } else if kw == "NODE" || kw.starts_with("NODE_") {
                ActiveKeyword::Node
            } else if kw == "ELEMENT_SHELL" || kw.starts_with("ELEMENT_SHELL_") {
                ActiveKeyword::ElementShell
            } else if kw == "ELEMENT_BEAM" || kw.starts_with("ELEMENT_BEAM_") {
                ActiveKeyword::ElementBeam
            } else if kw == "ELEMENT_SOLID" || kw.starts_with("ELEMENT_SOLID_") {
                ActiveKeyword::ElementSolid
            } else if kw == "PART" || kw.starts_with("PART_") {
                ActiveKeyword::Part
            } else if kw == "SECTION_SHELL" || kw.starts_with("SECTION_SHELL_") {
                ActiveKeyword::SectionShell
            } else if kw == "MAT_ELASTIC" || kw == "MAT_001" || kw.starts_with("MAT_ELASTIC_") {
                ActiveKeyword::MatElastic
            } else if kw == "MAT_PIECEWISE_LINEAR_PLASTICITY"
                || kw == "MAT_024"
                || kw.starts_with("MAT_PIECEWISE_LINEAR_PLASTICITY_")
            {
                ActiveKeyword::Mat024
            } else if kw == "DEFINE_CURVE" || kw.starts_with("DEFINE_CURVE_") {
                ActiveKeyword::DefineCurve
            } else if kw == "CONSTRAINED_SPOTWELD_ID" || kw == "CONSTRAINED_SPOTWELD_TITLE" {
                ActiveKeyword::ConstrainedSpotweld { with_id: true }
            } else if kw == "CONSTRAINED_SPOTWELD" {
                ActiveKeyword::ConstrainedSpotweld { with_id: false }
            } else if kw == "ELEMENT_MASS" || kw.starts_with("ELEMENT_MASS_") {
                ActiveKeyword::ElementMass
            } else if kw == "INITIAL_VELOCITY_GENERATION" {
                ActiveKeyword::InitialVelocity { generation: true }
            } else if kw == "INITIAL_VELOCITY" || kw.starts_with("INITIAL_VELOCITY_") {
                ActiveKeyword::InitialVelocity { generation: false }
            } else if kw == "INCLUDE" {
                ActiveKeyword::Include
            } else {
                ActiveKeyword::None
            };
            continue;
        }

        match mode {
            ActiveKeyword::None => {}
            ActiveKeyword::Title => {
                if acc.title.is_empty() {
                    acc.title = stripped.to_string();
                }
            }
            ActiveKeyword::Include => {
                let root = root_dir.ok_or_else(|| LsDynaError::IncludeTraversal {
                    file: file_label.to_string(),
                    include_path: stripped.to_string(),
                    reason: "*INCLUDE is forbidden for in-memory decks without a root directory"
                        .to_string(),
                })?;
                let target = validate_include_path(root, file_label, stripped)?;
                if !active_stack.insert(target.clone()) {
                    return Err(LsDynaError::IncludeCycle {
                        include_path: stripped.to_string(),
                    });
                }
                let inc_text = fs::read_to_string(&target).map_err(|e| {
                    LsDynaError::Io(format!("cannot read include `{stripped}`: {e}"))
                })?;
                let rel_label = target
                    .strip_prefix(root)
                    .unwrap_or(&target)
                    .to_string_lossy()
                    .replace('\\', "/");
                parse_single_source(
                    &rel_label,
                    &inc_text,
                    Some(root),
                    active_stack,
                    depth + 1,
                    acc,
                )?;
                active_stack.remove(&target);
            }
            ActiveKeyword::Node => {
                let fields = split_card_fields(line_trimmed, &[8, 16, 16, 16, 8, 8]);
                let nid = parse_i64_field(&fields, 0, None, file_label, line_no, "NID")?;
                let x = parse_f64_field(&fields, 1, Some(0.0), file_label, line_no, "X")?;
                let y = parse_f64_field(&fields, 2, Some(0.0), file_label, line_no, "Y")?;
                let z = parse_f64_field(&fields, 3, Some(0.0), file_label, line_no, "Z")?;
                let tc = parse_i64_field(&fields, 4, Some(0), file_label, line_no, "TC")?
                    .clamp(0, 7) as u8;
                let rc = parse_i64_field(&fields, 5, Some(0), file_label, line_no, "RC")?
                    .clamp(0, 7) as u8;
                acc.nodes.push(LsNode {
                    nid,
                    pos: [x, y, z],
                    tc,
                    rc,
                });
            }
            ActiveKeyword::ElementShell => {
                let fields = split_card_fields(line_trimmed, &[8, 8, 8, 8, 8, 8]);
                let eid = parse_i64_field(&fields, 0, None, file_label, line_no, "EID")?;
                let pid = parse_i64_field(&fields, 1, None, file_label, line_no, "PID")?;
                let n1 = parse_i64_field(&fields, 2, None, file_label, line_no, "N1")?;
                let n2 = parse_i64_field(&fields, 3, None, file_label, line_no, "N2")?;
                let n3 = parse_i64_field(&fields, 4, None, file_label, line_no, "N3")?;
                let n4_opt = parse_i64_field(&fields, 5, Some(0), file_label, line_no, "N4")?;
                let is_tri = n4_opt == 0 || n4_opt == n3;
                let n4 = if is_tri { n3 } else { n4_opt };
                acc.shells.push(LsShellElement {
                    eid,
                    pid,
                    nodes: [n1, n2, n3, n4],
                    is_tri,
                });
            }
            ActiveKeyword::ElementBeam => {
                let fields = split_card_fields(line_trimmed, &[8, 8, 8, 8, 8]);
                let eid = parse_i64_field(&fields, 0, None, file_label, line_no, "EID")?;
                let pid = parse_i64_field(&fields, 1, None, file_label, line_no, "PID")?;
                let n1 = parse_i64_field(&fields, 2, None, file_label, line_no, "N1")?;
                let n2 = parse_i64_field(&fields, 3, None, file_label, line_no, "N2")?;
                let n3_raw = parse_i64_field(&fields, 4, Some(0), file_label, line_no, "N3")?;
                acc.beams.push(LsBeamElement {
                    eid,
                    pid,
                    n1,
                    n2,
                    n3: if n3_raw > 0 { Some(n3_raw) } else { None },
                });
            }
            ActiveKeyword::ElementSolid => {
                let fields = split_card_fields(line_trimmed, &[8; 10]);
                // Support 1-line 10-field solid OR 2-line (EID, PID) + (N1..N8)
                if card_buf.is_empty() && fields.len() >= 10 {
                    let eid = parse_i64_field(&fields, 0, None, file_label, line_no, "EID")?;
                    let pid = parse_i64_field(&fields, 1, None, file_label, line_no, "PID")?;
                    let mut nodes = [0i64; 8];
                    for k in 0..8 {
                        nodes[k] = parse_i64_field(&fields, 2 + k, None, file_label, line_no, "N")?;
                    }
                    acc.solids.push(LsSolidElement { eid, pid, nodes });
                } else {
                    card_buf.push((line_no, line_trimmed.to_string()));
                    if card_buf.len() == 2 {
                        let (l1, ref s1) = card_buf[0];
                        let (l2, ref s2) = card_buf[1];
                        let f1 = split_card_fields(s1, &[8, 8]);
                        let f2 = split_card_fields(s2, &[8; 8]);
                        let eid = parse_i64_field(&f1, 0, None, file_label, l1, "EID")?;
                        let pid = parse_i64_field(&f1, 1, None, file_label, l1, "PID")?;
                        let mut nodes = [0i64; 8];
                        for k in 0..8 {
                            nodes[k] = parse_i64_field(&f2, k, None, file_label, l2, "N")?;
                        }
                        acc.solids.push(LsSolidElement { eid, pid, nodes });
                        card_buf.clear();
                    }
                }
            }
            ActiveKeyword::Part => {
                card_buf.push((line_no, line_trimmed.to_string()));
                if card_buf.len() == 2 {
                    let title = card_buf[0].1.trim().to_string();
                    let (l2, ref s2) = card_buf[1];
                    let f = split_card_fields(s2, &[10; 8]);
                    let pid = parse_i64_field(&f, 0, None, file_label, l2, "PID")?;
                    let secid = parse_i64_field(&f, 1, None, file_label, l2, "SECID")?;
                    let mid = parse_i64_field(&f, 2, None, file_label, l2, "MID")?;
                    acc.parts.push(LsPart {
                        pid,
                        title,
                        secid,
                        mid,
                    });
                    card_buf.clear();
                }
            }
            ActiveKeyword::SectionShell => {
                card_buf.push((line_no, line_trimmed.to_string()));
                if card_buf.len() == 2 {
                    let (l1, ref s1) = card_buf[0];
                    let (l2, ref s2) = card_buf[1];
                    let f1 = split_card_fields(s1, &[10; 8]);
                    let f2 = split_card_fields(s2, &[10; 8]);
                    let secid = parse_i64_field(&f1, 0, None, file_label, l1, "SECID")?;
                    let elform = parse_i64_field(&f1, 1, Some(2), file_label, l1, "ELFORM")? as i32;
                    let shrf = parse_f64_field(&f1, 2, Some(5.0 / 6.0), file_label, l1, "SHRF")?;
                    let nip = parse_i64_field(&f1, 3, Some(2), file_label, l1, "NIP")?
                        .max(1) as usize;
                    let t1 = parse_f64_field(&f2, 0, None, file_label, l2, "T1")?;
                    let t2 = parse_f64_field(&f2, 1, Some(t1), file_label, l2, "T2")?;
                    let t3 = parse_f64_field(&f2, 2, Some(t1), file_label, l2, "T3")?;
                    let t4 = parse_f64_field(&f2, 3, Some(t1), file_label, l2, "T4")?;
                    let nloc = parse_f64_field(&f2, 4, Some(0.0), file_label, l2, "NLOC")?;
                    acc.sections_shell.push(LsSectionShell {
                        secid,
                        elform,
                        shrf,
                        nip,
                        thicknesses: [
                            t1,
                            if t2 > 0.0 { t2 } else { t1 },
                            if t3 > 0.0 { t3 } else { t1 },
                            if t4 > 0.0 { t4 } else { t1 },
                        ],
                        nloc,
                    });
                    card_buf.clear();
                }
            }
            ActiveKeyword::MatElastic => {
                let f = split_card_fields(line_trimmed, &[10; 8]);
                let mid = parse_i64_field(&f, 0, None, file_label, line_no, "MID")?;
                let ro = parse_f64_field(&f, 1, None, file_label, line_no, "RO")?;
                let e = parse_f64_field(&f, 2, None, file_label, line_no, "E")?;
                let pr = parse_f64_field(&f, 3, Some(0.3), file_label, line_no, "PR")?;
                acc.materials.push(LsMaterial::Elastic { mid, ro, e, pr });
            }
            ActiveKeyword::Mat024 => {
                card_buf.push((line_no, line_trimmed.to_string()));
                if card_buf.len() == 4 {
                    flush_mat024(&card_buf, file_label, acc)?;
                    card_buf.clear();
                }
            }
            ActiveKeyword::DefineCurve => {
                if current_curve.is_none() {
                    let f = split_card_fields(line_trimmed, &[10; 8]);
                    let lcid = parse_i64_field(&f, 0, None, file_label, line_no, "LCID")?;
                    let sfa = parse_f64_field(&f, 2, Some(1.0), file_label, line_no, "SFA")?;
                    let sfo = parse_f64_field(&f, 3, Some(1.0), file_label, line_no, "SFO")?;
                    let offa = parse_f64_field(&f, 4, Some(0.0), file_label, line_no, "OFFA")?;
                    let offo = parse_f64_field(&f, 5, Some(0.0), file_label, line_no, "OFFO")?;
                    current_curve = Some(LsCurve {
                        lcid,
                        sfa: if sfa == 0.0 { 1.0 } else { sfa },
                        sfo: if sfo == 0.0 { 1.0 } else { sfo },
                        offa,
                        offo,
                        points: Vec::new(),
                    });
                } else if let Some(c) = &mut current_curve {
                    let f = split_card_fields(line_trimmed, &[20, 20]);
                    let a1 = parse_f64_field(&f, 0, None, file_label, line_no, "A1")?;
                    let o1 = parse_f64_field(&f, 1, None, file_label, line_no, "O1")?;
                    c.points.push([a1 * c.sfa + c.offa, o1 * c.sfo + c.offo]);
                }
            }
            ActiveKeyword::ConstrainedSpotweld { with_id } => {
                if with_id {
                    card_buf.push((line_no, line_trimmed.to_string()));
                    if card_buf.len() == 2 {
                        let (l1, ref s1) = card_buf[0];
                        let (l2, ref s2) = card_buf[1];
                        let f1 = split_card_fields(s1, &[10, 70]);
                        let id = parse_i64_field(&f1, 0, Some(0), file_label, l1, "ID")?;
                        let sw = parse_spotweld_card(s2, Some(id), file_label, l2)?;
                        acc.spotwelds.push(sw);
                        card_buf.clear();
                    }
                } else {
                    let sw = parse_spotweld_card(line_trimmed, None, file_label, line_no)?;
                    acc.spotwelds.push(sw);
                }
            }
            ActiveKeyword::ElementMass => {
                let f = split_card_fields(line_trimmed, &[8, 8, 16]);
                let eid = parse_i64_field(&f, 0, None, file_label, line_no, "EID")?;
                let nid = parse_i64_field(&f, 1, None, file_label, line_no, "NID")?;
                let mass = parse_f64_field(&f, 2, None, file_label, line_no, "MASS")?;
                acc.mass_elements.push(LsMassElement { eid, nid, mass });
            }
            ActiveKeyword::InitialVelocity { generation } => {
                if generation {
                    card_buf.push((line_no, line_trimmed.to_string()));
                    if card_buf.len() == 2 {
                        let (l1, ref s1) = card_buf[0];
                        let f1 = split_card_fields(s1, &[10; 8]);
                        let nsid = parse_i64_field(&f1, 0, Some(0), file_label, l1, "ID")?;
                        let vx = parse_f64_field(&f1, 3, Some(0.0), file_label, l1, "VX")?;
                        let vy = parse_f64_field(&f1, 4, Some(0.0), file_label, l1, "VY")?;
                        let vz = parse_f64_field(&f1, 5, Some(0.0), file_label, l1, "VZ")?;
                        let vxr = parse_f64_field(&f1, 6, Some(0.0), file_label, l1, "VXR")?;
                        let vyr = parse_f64_field(&f1, 7, Some(0.0), file_label, l1, "VYR")?;
                        acc.initial_velocities.push(LsInitialVelocity {
                            nsid,
                            v: [vx, vy, vz],
                            vr: [vxr, vyr, 0.0],
                        });
                        card_buf.clear();
                    }
                } else {
                    let f = split_card_fields(line_trimmed, &[10; 8]);
                    let nsid = parse_i64_field(&f, 0, Some(0), file_label, line_no, "NSID")?;
                    let vx = parse_f64_field(&f, 1, Some(0.0), file_label, line_no, "VX")?;
                    let vy = parse_f64_field(&f, 2, Some(0.0), file_label, line_no, "VY")?;
                    let vz = parse_f64_field(&f, 3, Some(0.0), file_label, line_no, "VZ")?;
                    let vxr = parse_f64_field(&f, 4, Some(0.0), file_label, line_no, "VXR")?;
                    let vyr = parse_f64_field(&f, 5, Some(0.0), file_label, line_no, "VYR")?;
                    let vzr = parse_f64_field(&f, 6, Some(0.0), file_label, line_no, "VZR")?;
                    acc.initial_velocities.push(LsInitialVelocity {
                        nsid,
                        v: [vx, vy, vz],
                        vr: [vxr, vyr, vzr],
                    });
                }
            }
        }
    }

    flush_pending_card(mode, &mut card_buf, file_label, acc)?;
    flush_curve(&mut current_curve, acc);
    Ok(())
}

fn parse_spotweld_card(
    line: &str,
    id: Option<i64>,
    file: &str,
    line_no: usize,
) -> Result<LsSpotWeld, LsDynaError> {
    let f = split_card_fields(line, &[10; 8]);
    let n1 = parse_i64_field(&f, 0, None, file, line_no, "N1")?;
    let n2 = parse_i64_field(&f, 1, None, file, line_no, "N2")?;
    let sn = parse_f64_field(&f, 2, Some(1.0e20), file, line_no, "SN")?;
    let ss = parse_f64_field(&f, 3, Some(1.0e20), file, line_no, "SS")?;
    let n_exp = parse_f64_field(&f, 4, Some(2.0), file, line_no, "N")?;
    let m_exp = parse_f64_field(&f, 5, Some(2.0), file, line_no, "M")?;
    let tf = parse_f64_field(&f, 6, Some(1.0e20), file, line_no, "TF")?;
    let ep = parse_f64_field(&f, 7, Some(1.0e20), file, line_no, "EP")?;
    Ok(LsSpotWeld {
        id,
        n1,
        n2,
        sn,
        ss,
        n_exp,
        m_exp,
        tf,
        ep,
    })
}

fn flush_pending_card(
    mode: ActiveKeyword,
    card_buf: &mut Vec<(usize, String)>,
    file_label: &str,
    acc: &mut ParseAccumulator,
) -> Result<(), LsDynaError> {
    if card_buf.is_empty() {
        return Ok(());
    }
    match mode {
        ActiveKeyword::Mat024 if card_buf.len() >= 2 => {
            flush_mat024(card_buf, file_label, acc)?;
            card_buf.clear();
        }
        ActiveKeyword::InitialVelocity { generation: true } if card_buf.len() == 1 => {
            let (l1, ref s1) = card_buf[0];
            let f1 = split_card_fields(s1, &[10; 8]);
            let nsid = parse_i64_field(&f1, 0, Some(0), file_label, l1, "ID")?;
            let vx = parse_f64_field(&f1, 3, Some(0.0), file_label, l1, "VX")?;
            let vy = parse_f64_field(&f1, 4, Some(0.0), file_label, l1, "VY")?;
            let vz = parse_f64_field(&f1, 5, Some(0.0), file_label, l1, "VZ")?;
            acc.initial_velocities.push(LsInitialVelocity {
                nsid,
                v: [vx, vy, vz],
                vr: [0.0, 0.0, 0.0],
            });
            card_buf.clear();
        }
        _ => {
            card_buf.clear();
        }
    }
    Ok(())
}

fn flush_mat024(
    cards: &[(usize, String)],
    file_label: &str,
    acc: &mut ParseAccumulator,
) -> Result<(), LsDynaError> {
    let (l1, ref s1) = cards[0];
    let (l2, ref s2) = cards[1];
    let f1 = split_card_fields(s1, &[10; 8]);
    let f2 = split_card_fields(s2, &[10; 8]);

    let mid = parse_i64_field(&f1, 0, None, file_label, l1, "MID")?;
    let ro = parse_f64_field(&f1, 1, None, file_label, l1, "RO")?;
    let e = parse_f64_field(&f1, 2, None, file_label, l1, "E")?;
    let pr = parse_f64_field(&f1, 3, Some(0.3), file_label, l1, "PR")?;
    let sigy = parse_f64_field(&f1, 4, Some(0.0), file_label, l1, "SIGY")?;
    let etan = parse_f64_field(&f1, 5, Some(0.0), file_label, l1, "ETAN")?;
    let fail = parse_f64_field(&f1, 6, Some(1.0e20), file_label, l1, "FAIL")?;

    let c = parse_f64_field(&f2, 0, Some(0.0), file_label, l2, "C")?;
    let p = parse_f64_field(&f2, 1, Some(0.0), file_label, l2, "P")?;
    let lcss = parse_i64_field(&f2, 2, Some(0), file_label, l2, "LCSS")?;

    let mut inline_curve = Vec::new();
    if cards.len() >= 4 {
        let (l3, ref s3) = cards[2];
        let (l4, ref s4) = cards[3];
        let f3 = split_card_fields(s3, &[10; 8]);
        let f4 = split_card_fields(s4, &[10; 8]);
        for k in 0..8 {
            let eps = parse_f64_field(&f3, k, Some(0.0), file_label, l3, "EPS")?;
            let sig = parse_f64_field(&f4, k, Some(0.0), file_label, l4, "ES")?;
            if sig > 0.0 {
                inline_curve.push([eps, sig]);
            }
        }
    }

    acc.materials.push(LsMaterial::PiecewiseLinearPlasticity {
        mid,
        ro,
        e,
        pr,
        sigy,
        etan,
        fail,
        c,
        p,
        lcss,
        inline_curve,
    });
    Ok(())
}

impl LsDynaDeck {
    /// Normalizes all geometry, material properties, loads, spot-welds, and initial velocities
    /// to SI units (`m, s, kg, N, Pa`) and crash-sim axes (`+X` forward, `+Y` up, `+Z` right),
    /// computes mesh quality metrics, resolves part/weld properties, and validates references.
    pub fn normalize_to_si(
        &self,
        units: UnitSystem,
        axes: AxisConvention,
    ) -> Result<NormalizedVehicleDeck, LsDynaError> {
        let scale = units.scale_factors();

        let nodes: Vec<LsNode> = self
            .nodes
            .iter()
            .map(|n| {
                let p = axes.map_vec3([
                    n.pos[0] * scale.length_to_m,
                    n.pos[1] * scale.length_to_m,
                    n.pos[2] * scale.length_to_m,
                ]);
                LsNode {
                    nid: n.nid,
                    pos: p,
                    tc: n.tc,
                    rc: n.rc,
                }
            })
            .collect();

        let mut node_map: HashMap<i64, usize> = HashMap::with_capacity(nodes.len());
        for (idx, n) in nodes.iter().enumerate() {
            node_map.insert(n.nid, idx);
        }

        let curves: Vec<LsCurve> = self.curves.clone();
        let curve_map: HashMap<i64, &LsCurve> = curves.iter().map(|c| (c.lcid, c)).collect();

        let materials: Vec<LsMaterial> = self
            .materials
            .iter()
            .map(|m| match m {
                LsMaterial::Elastic { mid, ro, e, pr } => LsMaterial::Elastic {
                    mid: *mid,
                    ro: ro * scale.density_to_kg_m3,
                    e: e * scale.stress_to_pa,
                    pr: *pr,
                },
                LsMaterial::PiecewiseLinearPlasticity {
                    mid,
                    ro,
                    e,
                    pr,
                    sigy,
                    etan,
                    fail,
                    c,
                    p,
                    lcss,
                    inline_curve,
                } => LsMaterial::PiecewiseLinearPlasticity {
                    mid: *mid,
                    ro: ro * scale.density_to_kg_m3,
                    e: e * scale.stress_to_pa,
                    pr: *pr,
                    sigy: sigy * scale.stress_to_pa,
                    etan: etan * scale.stress_to_pa,
                    fail: *fail,
                    c: c * scale.rate_to_inv_s,
                    p: *p,
                    lcss: *lcss,
                    inline_curve: inline_curve
                        .iter()
                        .map(|&[ep, sig]| [ep, sig * scale.stress_to_pa])
                        .collect(),
                },
            })
            .collect();

        let sections_shell: Vec<LsSectionShell> = self
            .sections_shell
            .iter()
            .map(|s| LsSectionShell {
                secid: s.secid,
                elform: s.elform,
                shrf: s.shrf,
                nip: s.nip,
                thicknesses: [
                    s.thicknesses[0] * scale.length_to_m,
                    s.thicknesses[1] * scale.length_to_m,
                    s.thicknesses[2] * scale.length_to_m,
                    s.thicknesses[3] * scale.length_to_m,
                ],
                nloc: s.nloc,
            })
            .collect();

        let spotwelds: Vec<LsSpotWeld> = self
            .spotwelds
            .iter()
            .map(|sw| LsSpotWeld {
                id: sw.id,
                n1: sw.n1,
                n2: sw.n2,
                sn: sw.sn * scale.force_to_n,
                ss: sw.ss * scale.force_to_n,
                n_exp: sw.n_exp,
                m_exp: sw.m_exp,
                tf: sw.tf * scale.time_to_s,
                ep: sw.ep,
            })
            .collect();

        let mass_elements: Vec<LsMassElement> = self
            .mass_elements
            .iter()
            .map(|me| LsMassElement {
                eid: me.eid,
                nid: me.nid,
                mass: me.mass * scale.mass_to_kg,
            })
            .collect();

        let initial_velocities: Vec<LsInitialVelocity> = self
            .initial_velocities
            .iter()
            .map(|iv| LsInitialVelocity {
                nsid: iv.nsid,
                v: axes.map_vec3([
                    iv.v[0] * scale.velocity_to_mps,
                    iv.v[1] * scale.velocity_to_mps,
                    iv.v[2] * scale.velocity_to_mps,
                ]),
                vr: axes.map_vec3([
                    iv.vr[0] / scale.time_to_s,
                    iv.vr[1] / scale.time_to_s,
                    iv.vr[2] / scale.time_to_s,
                ]),
            })
            .collect();

        // Validate references across shells, beams, solids, parts, mass, spotwelds
        let part_map: HashMap<i64, &LsPart> = self.parts.iter().map(|p| (p.pid, p)).collect();
        let sec_map: HashMap<i64, &LsSectionShell> =
            sections_shell.iter().map(|s| (s.secid, s)).collect();
        let mat_map: HashMap<i64, &LsMaterial> = materials.iter().map(|m| (m.mid(), m)).collect();

        for p in &self.parts {
            if !sec_map.contains_key(&p.secid) {
                return Err(LsDynaError::MissingReference {
                    kind: "SECTION_SHELL",
                    id: p.secid,
                });
            }
            if !mat_map.contains_key(&p.mid) {
                return Err(LsDynaError::MissingReference {
                    kind: "MAT",
                    id: p.mid,
                });
            }
        }
        for sh in &self.shells {
            if !part_map.contains_key(&sh.pid) {
                return Err(LsDynaError::MissingReference {
                    kind: "PART",
                    id: sh.pid,
                });
            }
            let n_cnt = if sh.is_tri { 3 } else { 4 };
            for &nid in &sh.nodes[..n_cnt] {
                if !node_map.contains_key(&nid) {
                    return Err(LsDynaError::MissingReference { kind: "NODE", id: nid });
                }
            }
        }
        for bm in &self.beams {
            if !node_map.contains_key(&bm.n1) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: bm.n1 });
            }
            if !node_map.contains_key(&bm.n2) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: bm.n2 });
            }
        }
        for so in &self.solids {
            for &nid in &so.nodes {
                if !node_map.contains_key(&nid) {
                    return Err(LsDynaError::MissingReference { kind: "NODE", id: nid });
                }
            }
        }
        for me in &mass_elements {
            if !node_map.contains_key(&me.nid) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: me.nid });
            }
        }
        for sw in &spotwelds {
            if !node_map.contains_key(&sw.n1) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: sw.n1 });
            }
            if !node_map.contains_key(&sw.n2) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: sw.n2 });
            }
        }

        let mut warnings = Vec::new();
        for m in &materials {
            if let LsMaterial::PiecewiseLinearPlasticity { lcss, .. } = m {
                if *lcss > 0 && !curve_map.contains_key(lcss) {
                    return Err(LsDynaError::MissingReference {
                        kind: "DEFINE_CURVE",
                        id: *lcss,
                    });
                }
            }
        }

        // Convert curve stress ordinates when referenced by MAT_024
        let mut normalized_curves = curves;
        let stress_lcss: BTreeSet<i64> = materials
            .iter()
            .filter_map(|m| match m {
                LsMaterial::PiecewiseLinearPlasticity { lcss, .. } if *lcss > 0 => Some(*lcss),
                _ => None,
            })
            .collect();
        for c in &mut normalized_curves {
            if stress_lcss.contains(&c.lcid) {
                for pt in &mut c.points {
                    pt[1] *= scale.stress_to_pa;
                }
            }
        }

        build_normalized_deck(
            self.title.clone(),
            nodes,
            self.shells.clone(),
            self.beams.clone(),
            self.solids.clone(),
            self.parts.clone(),
            sections_shell,
            materials,
            normalized_curves,
            spotwelds,
            mass_elements,
            initial_velocities,
            self.source_files.clone(),
            self.sha256_hex.clone(),
            units,
            axes,
            FidelityLevel::Full,
            &mut warnings,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn build_normalized_deck(
    title: String,
    nodes: Vec<LsNode>,
    shells: Vec<LsShellElement>,
    beams: Vec<LsBeamElement>,
    solids: Vec<LsSolidElement>,
    parts: Vec<LsPart>,
    sections_shell: Vec<LsSectionShell>,
    materials: Vec<LsMaterial>,
    curves: Vec<LsCurve>,
    spotwelds: Vec<LsSpotWeld>,
    mass_elements: Vec<LsMassElement>,
    initial_velocities: Vec<LsInitialVelocity>,
    source_files: Vec<String>,
    sha256_hex: String,
    units: UnitSystem,
    axes: AxisConvention,
    fidelity: FidelityLevel,
    warnings: &mut Vec<String>,
) -> Result<NormalizedVehicleDeck, LsDynaError> {
    let node_map: HashMap<i64, usize> =
        nodes.iter().enumerate().map(|(i, n)| (n.nid, i)).collect();
    let part_map: HashMap<i64, &LsPart> = parts.iter().map(|p| (p.pid, p)).collect();
    let sec_map: HashMap<i64, &LsSectionShell> =
        sections_shell.iter().map(|s| (s.secid, s)).collect();
    let mat_map: HashMap<i64, &LsMaterial> = materials.iter().map(|m| (m.mid(), m)).collect();
    let curve_map: HashMap<i64, &LsCurve> = curves.iter().map(|c| (c.lcid, c)).collect();

    // Compute mesh quality metrics and per-part areas
    let mut part_area: BTreeMap<i64, f64> = BTreeMap::new();
    let mut part_el_count: BTreeMap<i64, usize> = BTreeMap::new();
    let mut node_to_part: HashMap<i64, i64> = HashMap::new();

    let mut tri_count = 0usize;
    let mut quad_count = 0usize;
    let mut min_ar = f64::INFINITY;
    let mut max_ar = 0.0_f64;
    let mut sum_ar = 0.0_f64;
    let mut min_jac = f64::INFINITY;
    let mut sum_jac = 0.0_f64;
    let mut max_warp = 0.0_f64;
    let mut sum_warp = 0.0_f64;
    let mut min_edge = f64::INFINITY;
    let mut max_edge = 0.0_f64;
    let mut cfl_dt = f64::INFINITY;
    let mut degenerate = Vec::new();

    for sh in &shells {
        if sh.is_tri {
            tri_count += 1;
        } else {
            quad_count += 1;
        }
        *part_el_count.entry(sh.pid).or_insert(0) += 1;
        let n_cnt = if sh.is_tri { 3 } else { 4 };
        for &nid in &sh.nodes[..n_cnt] {
            node_to_part.entry(nid).or_insert(sh.pid);
        }

        let unique_nids: BTreeSet<i64> = sh.nodes[..n_cnt].iter().copied().collect();
        if unique_nids.len() < n_cnt {
            degenerate.push(sh.eid);
            continue;
        }

        let pts: Vec<[f64; 3]> = sh.nodes[..n_cnt]
            .iter()
            .map(|nid| nodes[node_map[nid]].pos)
            .collect();

        let (area, ar, jac, warp_deg, e_min, e_max) = if sh.is_tri {
            tri_quality(pts[0], pts[1], pts[2])
        } else {
            quad_quality(pts[0], pts[1], pts[2], pts[3])
        };

        if !area.is_finite() || area <= 1.0e-12 || !jac.is_finite() || jac <= 0.0 || e_min <= 1.0e-9 {
            degenerate.push(sh.eid);
        }

        *part_area.entry(sh.pid).or_insert(0.0) += area;
        min_ar = min_ar.min(ar);
        max_ar = max_ar.max(ar);
        sum_ar += ar;
        min_jac = min_jac.min(jac);
        sum_jac += jac;
        max_warp = max_warp.max(warp_deg);
        sum_warp += warp_deg;
        min_edge = min_edge.min(e_min);
        max_edge = max_edge.max(e_max);

        if let Some(part) = part_map.get(&sh.pid) {
            if let Some(mat) = mat_map.get(&part.mid) {
                let c_wave = (mat.e() / (mat.ro() * (1.0 - mat.pr() * mat.pr())).max(1.0e-9))
                    .sqrt()
                    .max(1.0);
                let l_char = (area / e_max.max(1.0e-9)).min(e_min);
                cfl_dt = cfl_dt.min(l_char / c_wave);
            }
        }
    }

    if !degenerate.is_empty() {
        warnings.push(format!(
            "{} degenerate shell element(s) detected: {:?}",
            degenerate.len(),
            &degenerate[..degenerate.len().min(8)]
        ));
    }

    let valid_n = shells.len().max(1) as f64;
    let quality = MeshQualityMetrics {
        shell_count: shells.len(),
        tri_count,
        quad_count,
        beam_count: beams.len(),
        solid_count: solids.len(),
        min_aspect_ratio: if min_ar.is_finite() { min_ar } else { 0.0 },
        max_aspect_ratio: max_ar,
        mean_aspect_ratio: if shells.is_empty() { 0.0 } else { sum_ar / valid_n },
        min_jacobian: if min_jac.is_finite() { min_jac } else { 0.0 },
        mean_jacobian: if shells.is_empty() { 0.0 } else { sum_jac / valid_n },
        max_warping_deg: max_warp,
        mean_warping_deg: if shells.is_empty() { 0.0 } else { sum_warp / valid_n },
        min_edge_length_m: if min_edge.is_finite() { min_edge } else { 0.0 },
        max_edge_length_m: max_edge,
        critical_cfl_dt_s: if cfl_dt.is_finite() { cfl_dt } else { 0.0 },
        degenerate_elements: degenerate,
    };

    let mut total_structural_mass = 0.0_f64;
    let mut part_properties = Vec::with_capacity(parts.len());
    for p in &parts {
        let sec = sec_map[&p.secid];
        let mat = mat_map[&p.mid];
        let t_m = sec.mean_thickness();
        let area = part_area.get(&p.pid).copied().unwrap_or(0.0);
        let mass = area * t_m * mat.ro();
        total_structural_mass += mass;

        let (sigy, etan, fail, c_cs, p_cs, curve_pts) = match mat {
            LsMaterial::Elastic { .. } => (f64::INFINITY, 0.0, f64::INFINITY, 0.0, 0.0, Vec::new()),
            LsMaterial::PiecewiseLinearPlasticity {
                sigy,
                etan,
                fail,
                c,
                p,
                lcss,
                inline_curve,
                ..
            } => {
                let pts = if *lcss > 0 {
                    curve_map
                        .get(lcss)
                        .map(|cv| cv.points.clone())
                        .unwrap_or_default()
                } else {
                    inline_curve.clone()
                };
                (*sigy, *etan, *fail, *c, *p, pts)
            }
        };

        part_properties.push(PartStructuralProperties {
            pid: p.pid,
            title: p.title.clone(),
            secid: p.secid,
            mid: p.mid,
            thickness_m: t_m,
            nloc: sec.nloc,
            nip: sec.nip,
            element_count: part_el_count.get(&p.pid).copied().unwrap_or(0),
            area_m2: area,
            mass_kg: mass,
            youngs_modulus_pa: mat.e(),
            density_kg_m3: mat.ro(),
            poissons_ratio: mat.pr(),
            yield_stress_pa: sigy,
            tangent_modulus_pa: etan,
            failure_strain: fail,
            cowper_symonds_c: c_cs,
            cowper_symonds_p: p_cs,
            hardening_curve_pa: curve_pts,
        });
    }

    let weld_connections: Vec<WeldConnection> = spotwelds
        .iter()
        .enumerate()
        .map(|(i, sw)| WeldConnection {
            id: sw.id.unwrap_or((i + 1) as i64),
            n1: sw.n1,
            n2: sw.n2,
            part1: node_to_part.get(&sw.n1).copied(),
            part2: node_to_part.get(&sw.n2).copied(),
            sn_n: sw.sn,
            ss_n: sw.ss,
            n_exp: sw.n_exp,
            m_exp: sw.m_exp,
            tf_s: sw.tf,
            ep_fail: sw.ep,
        })
        .collect();

    let total_lumped_mass: f64 = mass_elements.iter().map(|m| m.mass).sum();

    let provenance = ProvenanceMetadata {
        sha256_hex,
        files: source_files,
        unit_system: units,
        axis_convention: axes,
        fidelity,
        node_count: nodes.len(),
        shell_count: shells.len(),
        beam_count: beams.len(),
        solid_count: solids.len(),
        part_count: parts.len(),
        spotweld_count: spotwelds.len(),
        lumped_mass_count: mass_elements.len(),
        total_structural_mass_kg: total_structural_mass,
        total_lumped_mass_kg: total_lumped_mass,
        total_mass_kg: total_structural_mass + total_lumped_mass,
        validation_warnings: warnings.clone(),
    };

    Ok(NormalizedVehicleDeck {
        title,
        nodes,
        shells,
        beams,
        solids,
        parts,
        sections_shell,
        materials,
        curves,
        spotwelds,
        mass_elements,
        initial_velocities,
        quality,
        part_properties,
        weld_connections,
        provenance,
    })
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm3(a: [f64; 3]) -> f64 {
    dot3(a, a).sqrt()
}

fn tri_quality(p0: [f64; 3], p1: [f64; 3], p2: [f64; 3]) -> (f64, f64, f64, f64, f64, f64) {
    let e0 = sub3(p1, p0);
    let e1 = sub3(p2, p1);
    let e2 = sub3(p0, p2);
    let l0 = norm3(e0);
    let l1 = norm3(e1);
    let l2 = norm3(e2);
    let l_min = l0.min(l1).min(l2);
    let l_max = l0.max(l1).max(l2);
    let ar = if l_min > 0.0 { l_max / l_min } else { f64::INFINITY };
    let area = 0.5 * norm3(cross3(e0, sub3(p2, p0)));
    let denom = l0 * l0 + l1 * l1 + l2 * l2;
    let jac = if denom > 0.0 {
        (4.0 * 3.0_f64.sqrt() * area / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (area, ar, jac, 0.0, l_min, l_max)
}

fn quad_quality(
    p0: [f64; 3],
    p1: [f64; 3],
    p2: [f64; 3],
    p3: [f64; 3],
) -> (f64, f64, f64, f64, f64, f64) {
    let edges = [
        norm3(sub3(p1, p0)),
        norm3(sub3(p2, p1)),
        norm3(sub3(p3, p2)),
        norm3(sub3(p0, p3)),
    ];
    let l_min = edges.iter().copied().fold(f64::INFINITY, f64::min);
    let l_max = edges.iter().copied().fold(0.0_f64, f64::max);
    let ar = if l_min > 0.0 { l_max / l_min } else { f64::INFINITY };

    let d1 = sub3(p2, p0);
    let d2 = sub3(p3, p1);
    let n_vec = cross3(d1, d2);
    let n_len = norm3(n_vec);
    let area = 0.5 * n_len;
    if n_len <= 1.0e-18 {
        return (0.0, ar, 0.0, 180.0, l_min, l_max);
    }
    let n_unit = [n_vec[0] / n_len, n_vec[1] / n_len, n_vec[2] / n_len];

    // Normalized Jacobian at the 4 corners
    let corners = [(p0, p1, p3), (p1, p2, p0), (p2, p3, p1), (p3, p0, p2)];
    let mut min_j = f64::INFINITY;
    for &(pi, p_next, p_prev) in &corners {
        let a = sub3(p_next, pi);
        let b = sub3(p_prev, pi);
        let la = norm3(a);
        let lb = norm3(b);
        if la <= 1.0e-12 || lb <= 1.0e-12 {
            min_j = 0.0;
        } else {
            let j = dot3(cross3(a, b), n_unit) / (la * lb);
            min_j = min_j.min(j);
        }
    }

    // Warping angle between triangle pairs (0,1,2)-(0,2,3) and (1,2,3)-(1,3,0)
    let tri_angle = |a: [f64; 3], b: [f64; 3], c: [f64; 3], d: [f64; 3]| -> f64 {
        let na = cross3(sub3(b, a), sub3(c, a));
        let nb = cross3(sub3(c, a), sub3(d, a));
        let la = norm3(na);
        let lb = norm3(nb);
        if la <= 1.0e-18 || lb <= 1.0e-18 {
            return 180.0;
        }
        let cos_t = (dot3(na, nb) / (la * lb)).clamp(-1.0, 1.0);
        cos_t.acos().to_degrees()
    };
    let warp = tri_angle(p0, p1, p2, p3).max(tri_angle(p1, p2, p3, p0));
    (area, ar, min_j, warp, l_min, l_max)
}

impl NormalizedVehicleDeck {
    /// Extracts a coarse/medium/full multi-resolution representation while preserving all parts,
    /// material curves, spot-welds, and total structural + lumped mass.
    pub fn extract_fidelity(&self, level: FidelityLevel) -> Result<NormalizedVehicleDeck, LsDynaError> {
        if level == FidelityLevel::Full || self.nodes.is_empty() {
            return Ok(self.clone());
        }

        let cell_scale = match level {
            FidelityLevel::Full => return Ok(self.clone()),
            FidelityLevel::Medium => 2.2,
            FidelityLevel::Coarse => 4.5,
        };
        let base_h = self.quality.mean_edge_length_estimate(self).max(1.0e-3);
        let h_cell = base_h * cell_scale;

        // Protect spotweld and lumped-mass anchor nodes from merging with unrelated parts
        let mut protected: HashSet<i64> = HashSet::new();
        for sw in &self.spotwelds {
            protected.insert(sw.n1);
            protected.insert(sw.n2);
        }
        for me in &self.mass_elements {
            protected.insert(me.nid);
        }

        let mut node_primary_part: HashMap<i64, i64> = HashMap::new();
        for sh in &self.shells {
            let cnt = if sh.is_tri { 3 } else { 4 };
            for &nid in &sh.nodes[..cnt] {
                node_primary_part.entry(nid).or_insert(sh.pid);
            }
        }

        // Spatial quantization per part so adjacent unconnected parts do not weld together
        #[derive(Hash, PartialEq, Eq)]
        struct ClusterKey {
            pid: i64,
            ix: i64,
            iy: i64,
            iz: i64,
            protected_nid: i64,
        }

        let mut cluster_rep: HashMap<ClusterKey, i64> = HashMap::new();
        let mut cluster_sum: HashMap<i64, ([f64; 3], usize, u8, u8)> = HashMap::new();
        let mut old_to_new_nid: HashMap<i64, i64> = HashMap::with_capacity(self.nodes.len());

        for n in &self.nodes {
            let pid = node_primary_part.get(&n.nid).copied().unwrap_or(0);
            let key = ClusterKey {
                pid,
                ix: (n.pos[0] / h_cell).round() as i64,
                iy: (n.pos[1] / h_cell).round() as i64,
                iz: (n.pos[2] / h_cell).round() as i64,
                protected_nid: if protected.contains(&n.nid) { n.nid } else { 0 },
            };
            let rep_nid = *cluster_rep.entry(key).or_insert(n.nid);
            old_to_new_nid.insert(n.nid, rep_nid);
            let entry = cluster_sum.entry(rep_nid).or_insert(([0.0; 3], 0, 0, 0));
            entry.0[0] += n.pos[0];
            entry.0[1] += n.pos[1];
            entry.0[2] += n.pos[2];
            entry.1 += 1;
            entry.2 |= n.tc;
            entry.3 |= n.rc;
        }

        let mut new_nodes: Vec<LsNode> = Vec::with_capacity(cluster_sum.len());
        for (&nid, &(sum, cnt, tc, rc)) in &cluster_sum {
            let inv = 1.0 / (cnt as f64);
            new_nodes.push(LsNode {
                nid,
                pos: [sum[0] * inv, sum[1] * inv, sum[2] * inv],
                tc,
                rc,
            });
        }
        new_nodes.sort_by_key(|n| n.nid);

        let mut new_shells = Vec::with_capacity(self.shells.len());
        let mut seen_tris = HashSet::new();
        for sh in &self.shells {
            let n1 = old_to_new_nid[&sh.nodes[0]];
            let n2 = old_to_new_nid[&sh.nodes[1]];
            let n3 = old_to_new_nid[&sh.nodes[2]];
            let n4 = old_to_new_nid[&sh.nodes[3]];
            let mut uniq = [n1, n2, n3, n4].to_vec();
            uniq.dedup();
            // Collapse quad -> tri if one edge collapsed, or drop if < 3 distinct nodes
            let distinct: BTreeSet<i64> = [n1, n2, n3, n4].into_iter().collect();
            if distinct.len() < 3 {
                continue;
            }
            if sh.is_tri || distinct.len() == 3 {
                let mut tri = Vec::with_capacity(3);
                for &v in &[n1, n2, n3, n4] {
                    if !tri.contains(&v) {
                        tri.push(v);
                    }
                }
                if tri.len() == 3 {
                    let mut sorted = [tri[0], tri[1], tri[2]];
                    sorted.sort();
                    if seen_tris.insert((sh.pid, sorted)) {
                        new_shells.push(LsShellElement {
                            eid: sh.eid,
                            pid: sh.pid,
                            nodes: [tri[0], tri[1], tri[2], tri[2]],
                            is_tri: true,
                        });
                    }
                }
            } else {
                new_shells.push(LsShellElement {
                    eid: sh.eid,
                    pid: sh.pid,
                    nodes: [n1, n2, n3, n4],
                    is_tri: false,
                });
            }
        }

        let new_beams: Vec<LsBeamElement> = self
            .beams
            .iter()
            .filter_map(|b| {
                let n1 = old_to_new_nid[&b.n1];
                let n2 = old_to_new_nid[&b.n2];
                if n1 == n2 {
                    None
                } else {
                    Some(LsBeamElement {
                        eid: b.eid,
                        pid: b.pid,
                        n1,
                        n2,
                        n3: b.n3.map(|id| old_to_new_nid[&id]),
                    })
                }
            })
            .collect();

        let new_spotwelds: Vec<LsSpotWeld> = self
            .spotwelds
            .iter()
            .map(|sw| LsSpotWeld {
                id: sw.id,
                n1: old_to_new_nid[&sw.n1],
                n2: old_to_new_nid[&sw.n2],
                sn: sw.sn,
                ss: sw.ss,
                n_exp: sw.n_exp,
                m_exp: sw.m_exp,
                tf: sw.tf,
                ep: sw.ep,
            })
            .collect();

        let new_mass: Vec<LsMassElement> = self
            .mass_elements
            .iter()
            .map(|me| LsMassElement {
                eid: me.eid,
                nid: old_to_new_nid[&me.nid],
                mass: me.mass,
            })
            .collect();

        // Filter unused nodes cleanly
        let mut used_nids: HashSet<i64> = HashSet::new();
        for sh in &new_shells {
            let cnt = if sh.is_tri { 3 } else { 4 };
            used_nids.extend(&sh.nodes[..cnt]);
        }
        for b in &new_beams {
            used_nids.insert(b.n1);
            used_nids.insert(b.n2);
        }
        for sw in &new_spotwelds {
            used_nids.insert(sw.n1);
            used_nids.insert(sw.n2);
        }
        for me in &new_mass {
            used_nids.insert(me.nid);
        }
        new_nodes.retain(|n| used_nids.contains(&n.nid));

        let mut warnings = Vec::new();
        build_normalized_deck(
            format!("{} [{level:?}]", self.title),
            new_nodes,
            new_shells,
            new_beams,
            Vec::new(),
            self.parts.clone(),
            self.sections_shell.clone(),
            self.materials.clone(),
            self.curves.clone(),
            new_spotwelds,
            new_mass,
            self.initial_velocities.clone(),
            self.provenance.files.clone(),
            self.provenance.sha256_hex.clone(),
            self.provenance.unit_system,
            self.provenance.axis_convention,
            level,
            &mut warnings,
        )
    }
}

impl MeshQualityMetrics {
    fn mean_edge_length_estimate(&self, _deck: &NormalizedVehicleDeck) -> f64 {
        if self.min_edge_length_m > 0.0 && self.max_edge_length_m > 0.0 {
            0.5 * (self.min_edge_length_m + self.max_edge_length_m)
        } else {
            0.02
        }
    }
}
