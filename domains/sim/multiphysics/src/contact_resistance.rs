//! One-dimensional heat conduction through a layered wall with imperfect
//! (thermal contact) interfaces.
//!
//! A [`LayeredWall`] is a stack of homogeneous [`Layer`]s. Adjacent layers are
//! joined by a thermal contact conductance `h_c` in W/(m²·K); `f64::INFINITY`
//! means perfect contact (no temperature jump). Every quantity is per unit
//! wall area: heat fluxes are W/m², resistances m²·K/W and energies J/m².
//!
//! Sign convention: positive heat flux flows from the left face (x = 0) to the
//! right face (x = Σ thickness). A [`WallBc::Flux`] value is the heat flux
//! *entering* the wall through that face, on either side.
//!
//! * [`steady`] evaluates the series resistance network
//!   R = Σ L/k + Σ 1/h_c (+ 1/h for each convective face). Steady state needs
//!   at least one face that fixes a temperature level, so two `Flux` faces are
//!   [`ContactResistanceError::IllPosed`].
//! * [`transient`] integrates the heat equation with implicit (backward Euler)
//!   finite volumes. Each contact interface is a conductance link between the
//!   two adjacent cells, and the tridiagonal system is solved with the Thomas
//!   algorithm. Two `Flux` faces are allowed here, because the initial
//!   temperature fixes the level; `Flux(0.0)` on both faces is an adiabatic
//!   wall that conserves energy.
//! * [`biot_number`] returns Bi = h·L/k.

use std::fmt;

/// One homogeneous layer of the wall.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layer {
    /// Thickness L in m.
    pub thickness: f64,
    /// Thermal conductivity k in W/(m·K).
    pub conductivity: f64,
    /// Density ρ in kg/m³.
    pub density: f64,
    /// Specific heat c_p in J/(kg·K).
    pub specific_heat: f64,
}

/// A stack of layers ordered from left (x = 0) to right.
#[derive(Debug, Clone, PartialEq)]
pub struct LayeredWall {
    /// Layers from left to right.
    pub layers: Vec<Layer>,
    /// Contact conductance between `layers[i]` and `layers[i + 1]` in
    /// W/(m²·K). Must have length `layers.len() - 1`; `f64::INFINITY` means
    /// perfect contact.
    pub contact_conductance: Vec<f64>,
}

/// Boundary condition on one face of the wall.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WallBc {
    /// Prescribed surface temperature.
    Temperature(f64),
    /// Convection to a fluid at `t_inf` with film coefficient `h` in W/(m²·K).
    Convection {
        /// Film coefficient, must be finite and > 0.
        h: f64,
        /// Fluid temperature.
        t_inf: f64,
    },
    /// Prescribed heat flux entering the wall through this face, in W/m².
    Flux(f64),
}

/// Result of [`steady`].
#[derive(Debug, Clone, PartialEq)]
pub struct SteadyReport {
    /// Heat flux from left to right in W/m².
    pub heat_flux: f64,
    /// Series resistance in m²·K/W: Σ L/k + Σ 1/h_c plus 1/h of every
    /// convective face. `Temperature` and `Flux` faces add nothing.
    pub total_resistance: f64,
    /// For each contact interface, (temperature on the left of the jump,
    /// temperature on the right of the jump).
    pub interface_temps: Vec<(f64, f64)>,
    /// (left surface temperature, right surface temperature).
    pub surface_temps: (f64, f64),
}

/// Result of [`transient`].
#[derive(Debug, Clone, PartialEq)]
pub struct TransientReport {
    /// Cell-centre positions in m, left to right.
    pub x: Vec<f64>,
    /// Cell temperatures after the last step.
    pub t: Vec<f64>,
    /// Net heat that entered the wall through both faces, in J/m².
    pub energy_in: f64,
    /// Change of stored energy Σ ρ c_p Δx (T_end − T_initial), in J/m².
    pub energy_stored_delta: f64,
}

/// Errors from the contact-resistance solvers.
#[derive(Debug, Clone, PartialEq)]
pub enum ContactResistanceError {
    /// The wall has no layers.
    Empty,
    /// `contact_conductance` does not have `layers.len() - 1` entries.
    LengthMismatch {
        /// Required number of contact conductances.
        expected: usize,
        /// Number supplied.
        got: usize,
    },
    /// A layer property is non-finite or ≤ 0.
    InvalidLayer {
        /// Index of the layer.
        index: usize,
        /// Name of the offending property.
        field: &'static str,
    },
    /// A contact conductance is NaN, ≤ 0 or −∞.
    InvalidContact {
        /// Index of the interface.
        index: usize,
    },
    /// The steady problem has no unique solution (two `Flux` faces).
    IllPosed,
    /// A boundary condition value is invalid.
    InvalidBc {
        /// Which face, `"left"` or `"right"`.
        side: &'static str,
        /// What is wrong.
        reason: &'static str,
    },
    /// A scalar parameter is invalid.
    InvalidParameter {
        /// Name of the parameter.
        name: &'static str,
    },
    /// The solver produced a non-finite value (overflow).
    NonFiniteResult,
}

impl fmt::Display for ContactResistanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "layered wall has no layers"),
            Self::LengthMismatch { expected, got } => write!(
                f,
                "contact_conductance has {got} entries, expected {expected}"
            ),
            Self::InvalidLayer { index, field } => {
                write!(f, "layer {index}: {field} must be finite and > 0")
            }
            Self::InvalidContact { index } => write!(
                f,
                "contact conductance {index} must be > 0 (or +infinity for perfect contact)"
            ),
            Self::IllPosed => write!(f, "steady problem with flux on both faces is ill-posed"),
            Self::InvalidBc { side, reason } => {
                write!(f, "invalid {side} boundary condition: {reason}")
            }
            Self::InvalidParameter { name } => write!(f, "invalid parameter: {name}"),
            Self::NonFiniteResult => write!(f, "solver produced a non-finite value"),
        }
    }
}

impl std::error::Error for ContactResistanceError {}

type Result<T> = std::result::Result<T, ContactResistanceError>;

fn positive_finite(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

fn validate_wall(wall: &LayeredWall) -> Result<()> {
    if wall.layers.is_empty() {
        return Err(ContactResistanceError::Empty);
    }
    let expected = wall.layers.len() - 1;
    if wall.contact_conductance.len() != expected {
        return Err(ContactResistanceError::LengthMismatch {
            expected,
            got: wall.contact_conductance.len(),
        });
    }
    for (index, layer) in wall.layers.iter().enumerate() {
        let fields = [
            ("thickness", layer.thickness),
            ("conductivity", layer.conductivity),
            ("density", layer.density),
            ("specific_heat", layer.specific_heat),
        ];
        for (field, value) in fields {
            if !positive_finite(value) {
                return Err(ContactResistanceError::InvalidLayer { index, field });
            }
        }
    }
    for (index, &hc) in wall.contact_conductance.iter().enumerate() {
        // NaN fails `> 0.0`; -inf fails too; +inf is perfect contact.
        if hc.is_nan() || hc <= 0.0 {
            return Err(ContactResistanceError::InvalidContact { index });
        }
    }
    Ok(())
}

fn validate_bc(bc: WallBc, side: &'static str) -> Result<()> {
    let bad = |reason| Err(ContactResistanceError::InvalidBc { side, reason });
    match bc {
        WallBc::Temperature(t) if !t.is_finite() => bad("temperature must be finite"),
        WallBc::Convection { h, .. } if !positive_finite(h) => bad("h must be finite and > 0"),
        WallBc::Convection { t_inf, .. } if !t_inf.is_finite() => bad("t_inf must be finite"),
        WallBc::Flux(q) if !q.is_finite() => bad("flux must be finite"),
        _ => Ok(()),
    }
}

/// Contact resistance 1/h_c (0 for perfect contact).
fn contact_resistance(hc: f64) -> f64 {
    if hc.is_infinite() { 0.0 } else { 1.0 / hc }
}

/// Reservoir temperature and the resistance between it and the surface,
/// or `None` for a flux face.
fn reservoir(bc: WallBc) -> Option<(f64, f64)> {
    match bc {
        WallBc::Temperature(t) => Some((t, 0.0)),
        WallBc::Convection { h, t_inf } => Some((t_inf, 1.0 / h)),
        WallBc::Flux(_) => None,
    }
}

/// Steady heat conduction through the series resistance network.
///
/// Returns [`ContactResistanceError::IllPosed`] if both faces are `Flux`
/// (unlike [`transient`], which accepts that case).
pub fn steady(wall: &LayeredWall, left: WallBc, right: WallBc) -> Result<SteadyReport> {
    validate_wall(wall)?;
    validate_bc(left, "left")?;
    validate_bc(right, "right")?;

    let r_wall: f64 = wall
        .layers
        .iter()
        .map(|l| l.thickness / l.conductivity)
        .sum::<f64>()
        + wall
            .contact_conductance
            .iter()
            .map(|&hc| contact_resistance(hc))
            .sum::<f64>();

    let (heat_flux, t_left_surface, total_resistance) =
        match (reservoir(left), reservoir(right), left, right) {
            (Some((tl, rl)), Some((tr, rr)), _, _) => {
                let total = rl + r_wall + rr;
                let q = (tl - tr) / total;
                (q, tl - q * rl, total)
            }
            (None, Some((tr, rr)), WallBc::Flux(q), _) => {
                let t_right_surface = tr + q * rr;
                (q, t_right_surface + q * r_wall, r_wall + rr)
            }
            (Some((tl, rl)), None, _, WallBc::Flux(q_in)) => {
                // Heat entering through the right face flows right-to-left.
                let q = -q_in;
                (q, tl - q * rl, rl + r_wall)
            }
            _ => return Err(ContactResistanceError::IllPosed),
        };

    let mut t = t_left_surface;
    let mut interface_temps = Vec::with_capacity(wall.contact_conductance.len());
    for (i, layer) in wall.layers.iter().enumerate() {
        t -= heat_flux * layer.thickness / layer.conductivity;
        if let Some(&hc) = wall.contact_conductance.get(i) {
            let before = t;
            t -= heat_flux * contact_resistance(hc);
            interface_temps.push((before, t));
        }
    }

    let report = SteadyReport {
        heat_flux,
        total_resistance,
        interface_temps,
        surface_temps: (t_left_surface, t),
    };
    let all_finite = report.heat_flux.is_finite()
        && report.total_resistance.is_finite()
        && report.surface_temps.0.is_finite()
        && report.surface_temps.1.is_finite()
        && report
            .interface_temps
            .iter()
            .all(|(a, b)| a.is_finite() && b.is_finite());
    if !all_finite {
        return Err(ContactResistanceError::NonFiniteResult);
    }
    Ok(report)
}

/// Boundary link of a face: (conductance to the adjacent cell centre,
/// reservoir temperature) for Dirichlet/convection, or a flux source.
enum FaceLink {
    Link { g: f64, t_ref: f64 },
    Source(f64),
}

fn face_link(bc: WallBc, half_cell_resistance: f64) -> FaceLink {
    match bc {
        WallBc::Temperature(t) => FaceLink::Link {
            g: 1.0 / half_cell_resistance,
            t_ref: t,
        },
        WallBc::Convection { h, t_inf } => FaceLink::Link {
            g: 1.0 / (half_cell_resistance + 1.0 / h),
            t_ref: t_inf,
        },
        WallBc::Flux(q) => FaceLink::Source(q),
    }
}

/// Heat entering the wall through a face given the adjacent cell temperature.
fn face_inflow(link: &FaceLink, t_cell: f64) -> f64 {
    match *link {
        FaceLink::Link { g, t_ref } => g * (t_ref - t_cell),
        FaceLink::Source(q) => q,
    }
}

/// Solve a tridiagonal system with the Thomas algorithm.
///
/// `lower[i]` multiplies `x[i-1]` (unused for i = 0), `diag[i]` multiplies
/// `x[i]`, `upper[i]` multiplies `x[i+1]` (unused for the last row).
fn thomas(lower: &[f64], diag: &[f64], upper: &[f64], rhs: &[f64]) -> Result<Vec<f64>> {
    let n = diag.len();
    let mut c_prime = vec![0.0; n];
    let mut d_prime = vec![0.0; n];
    for i in 0..n {
        let (cp_prev, dp_prev) = if i == 0 {
            (0.0, 0.0)
        } else {
            (c_prime[i - 1], d_prime[i - 1])
        };
        let a = if i == 0 { 0.0 } else { lower[i] };
        let denom = diag[i] - a * cp_prev;
        if !denom.is_finite() || denom == 0.0 {
            return Err(ContactResistanceError::NonFiniteResult);
        }
        c_prime[i] = if i + 1 < n { upper[i] / denom } else { 0.0 };
        d_prime[i] = (rhs[i] - a * dp_prev) / denom;
    }
    let mut x = vec![0.0; n];
    for i in (0..n).rev() {
        x[i] = if i + 1 < n {
            d_prime[i] - c_prime[i] * x[i + 1]
        } else {
            d_prime[i]
        };
    }
    Ok(x)
}

/// Implicit (backward Euler) finite-volume transient conduction.
///
/// Every layer is split into `cells_per_layer` equal cells. Neighbouring cells
/// inside a layer are linked by k/Δx; across contact interface i the link is
/// 1 / (Δx_a/(2k_a) + 1/h_c + Δx_b/(2k_b)). Face fluxes are evaluated at the
/// new time level, so `energy_in` equals `energy_stored_delta` up to the
/// round-off of the tridiagonal solve.
///
/// Unlike [`steady`], `Flux` on both faces is accepted: the initial
/// temperature fixes the level.
pub fn transient(
    wall: &LayeredWall,
    left: WallBc,
    right: WallBc,
    initial_temp: f64,
    cells_per_layer: usize,
    dt: f64,
    steps: usize,
) -> Result<TransientReport> {
    validate_wall(wall)?;
    validate_bc(left, "left")?;
    validate_bc(right, "right")?;
    if !initial_temp.is_finite() {
        return Err(ContactResistanceError::InvalidParameter {
            name: "initial_temp",
        });
    }
    if cells_per_layer == 0 {
        return Err(ContactResistanceError::InvalidParameter {
            name: "cells_per_layer",
        });
    }
    if !positive_finite(dt) {
        return Err(ContactResistanceError::InvalidParameter { name: "dt" });
    }
    if steps == 0 {
        return Err(ContactResistanceError::InvalidParameter { name: "steps" });
    }
    let n = wall.layers.len().checked_mul(cells_per_layer).ok_or(
        ContactResistanceError::InvalidParameter {
            name: "cells_per_layer",
        },
    )?;

    // Per-cell geometry and properties.
    let mut x = Vec::with_capacity(n);
    let mut dx = Vec::with_capacity(n);
    let mut k = Vec::with_capacity(n);
    let mut capacity = Vec::with_capacity(n); // ρ c_p Δx, J/(m²·K)
    let mut x0 = 0.0;
    for layer in &wall.layers {
        let h = layer.thickness / cells_per_layer as f64;
        for j in 0..cells_per_layer {
            x.push(x0 + (j as f64 + 0.5) * h);
            dx.push(h);
            k.push(layer.conductivity);
            capacity.push(layer.density * layer.specific_heat * h);
        }
        x0 += layer.thickness;
    }

    // Conductance of the link between cell i and cell i + 1.
    let mut g_link = Vec::with_capacity(n.saturating_sub(1));
    for i in 0..n.saturating_sub(1) {
        let r_contact = if (i + 1) % cells_per_layer == 0 {
            contact_resistance(wall.contact_conductance[i / cells_per_layer])
        } else {
            0.0
        };
        let r = dx[i] / (2.0 * k[i]) + r_contact + dx[i + 1] / (2.0 * k[i + 1]);
        g_link.push(1.0 / r);
    }

    let left_link = face_link(left, dx[0] / (2.0 * k[0]));
    let right_link = face_link(right, dx[n - 1] / (2.0 * k[n - 1]));

    // The matrix is constant, so assemble it once.
    let mut lower = vec![0.0; n];
    let mut diag = vec![0.0; n];
    let mut upper = vec![0.0; n];
    for i in 0..n {
        diag[i] = capacity[i] / dt;
        if i > 0 {
            lower[i] = -g_link[i - 1];
            diag[i] += g_link[i - 1];
        }
        if i + 1 < n {
            upper[i] = -g_link[i];
            diag[i] += g_link[i];
        }
    }
    let mut rhs_face = vec![0.0; n];
    for (link, idx) in [(&left_link, 0), (&right_link, n - 1)] {
        match *link {
            FaceLink::Link { g, t_ref } => {
                diag[idx] += g;
                rhs_face[idx] += g * t_ref;
            }
            FaceLink::Source(q) => rhs_face[idx] += q,
        }
    }

    let mut t = vec![initial_temp; n];
    let mut energy_in = 0.0;
    let mut rhs = vec![0.0; n];
    for _ in 0..steps {
        for i in 0..n {
            rhs[i] = capacity[i] / dt * t[i] + rhs_face[i];
        }
        t = thomas(&lower, &diag, &upper, &rhs)?;
        energy_in += dt * (face_inflow(&left_link, t[0]) + face_inflow(&right_link, t[n - 1]));
    }

    let energy_stored_delta: f64 = capacity
        .iter()
        .zip(&t)
        .map(|(c, ti)| c * (ti - initial_temp))
        .sum();

    if !energy_in.is_finite()
        || !energy_stored_delta.is_finite()
        || t.iter().any(|v| !v.is_finite())
    {
        return Err(ContactResistanceError::NonFiniteResult);
    }

    Ok(TransientReport {
        x,
        t,
        energy_in,
        energy_stored_delta,
    })
}

/// Biot number Bi = h·L/k. All inputs must be finite and > 0.
pub fn biot_number(h: f64, length: f64, k: f64) -> Result<f64> {
    for (name, v) in [("h", h), ("length", length), ("k", k)] {
        if !positive_finite(v) {
            return Err(ContactResistanceError::InvalidParameter { name });
        }
    }
    let bi = h * length / k;
    if !bi.is_finite() {
        return Err(ContactResistanceError::NonFiniteResult);
    }
    Ok(bi)
}
