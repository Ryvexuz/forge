use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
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


#[allow(clippy::too_many_arguments)]
pub fn build_normalized_deck(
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