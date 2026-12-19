//! Standalone velocity-field diagnostics.
//!
//! This module computes divergence, vorticity and summary statistics for a
//! collocated (cell-centred) 3D velocity field. It has no dependency on the
//! solvers and uses its own error type, so it can be pointed at any velocity
//! data: a solver snapshot, a fixture or an analytic field.
//!
//! Storage is x-fastest: the value for cell `(x, y, z)` lives at index
//! `x + nx * (y + ny * z)`.
//!
//! Derivatives use second-order central differences at interior cells and
//! first-order one-sided differences at the boundary cells. A dimension that
//! is one cell thick has no neighbours along that axis, so every derivative
//! along it is zero. Both stencils are exact for fields that are linear in
//! position.

use std::fmt;

/// Largest number of cells a [`CollocatedField`] may hold (2^26).
pub const MAX_CELLS: usize = 1 << 26;

/// Errors reported by the diagnostics module.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DiagnosticsError {
    /// One of `nx`, `ny` or `nz` is zero.
    ZeroDim,
    /// A component slice does not hold `nx * ny * nz` values.
    LengthMismatch { expected: usize, got: usize },
    /// The grid spacing is not finite and strictly positive.
    BadSpacing(f64),
    /// A velocity value is NaN or infinite. `component` is `'u'`, `'v'` or
    /// `'w'` and `index` is the flat cell index.
    NonFinite { component: char, index: usize },
    /// The cell count overflows `usize` or exceeds [`MAX_CELLS`].
    TooLarge,
    /// The density passed to [`field_stats`] is not finite and strictly
    /// positive.
    BadDensity(f64),
    /// The time step passed to [`field_stats`] is not finite and strictly
    /// positive.
    BadTimeStep(f64),
}

impl fmt::Display for DiagnosticsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDim => write!(f, "field has a zero-sized dimension"),
            Self::LengthMismatch { expected, got } => write!(
                f,
                "component length mismatch: expected {expected} values, got {got}"
            ),
            Self::BadSpacing(h) => {
                write!(f, "grid spacing must be finite and positive, got {h}")
            }
            Self::NonFinite { component, index } => {
                write!(
                    f,
                    "non-finite value in component {component} at index {index}"
                )
            }
            Self::TooLarge => write!(f, "field exceeds the maximum of {MAX_CELLS} cells"),
            Self::BadDensity(rho) => {
                write!(f, "density must be finite and positive, got {rho}")
            }
            Self::BadTimeStep(dt) => {
                write!(f, "time step must be finite and positive, got {dt}")
            }
        }
    }
}

impl std::error::Error for DiagnosticsError {}

/// A borrowed, cell-centred 3D velocity field.
#[derive(Debug, Clone, Copy)]
pub struct CollocatedField<'a> {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    /// Uniform cell size, shared by all three axes.
    pub spacing: f64,
    pub u: &'a [f64],
    pub v: &'a [f64],
    pub w: &'a [f64],
}

/// Summary statistics of a velocity field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldStats {
    /// Largest cell speed `|u|`.
    pub max_speed: f64,
    /// `½ ρ Σ |u|² dx³`.
    pub kinetic_energy: f64,
    /// Largest `|∇·u|` over all cells.
    pub max_abs_divergence: f64,
    /// `sqrt(mean((∇·u)²))` over all cells.
    pub rms_divergence: f64,
    /// Largest `|∇×u|` over all cells.
    pub max_vorticity: f64,
    /// `½ Σ |∇×u|² dx³`.
    pub enstrophy: f64,
    /// `max_speed · dt / dx`.
    pub cfl: f64,
}

/// Which axis a derivative is taken along.
#[derive(Clone, Copy)]
enum Axis {
    X,
    Y,
    Z,
}

impl CollocatedField<'_> {
    /// Checks dimensions, spacing, slice lengths and finiteness.
    ///
    /// Returns the cell count on success. Checks run in this order: zero
    /// dimension, cell-count overflow or cap, spacing, `u`/`v`/`w` lengths,
    /// then finiteness of `u`, `v` and `w`, reporting the first offending
    /// index.
    pub fn validate(&self) -> Result<usize, DiagnosticsError> {
        if self.nx == 0 || self.ny == 0 || self.nz == 0 {
            return Err(DiagnosticsError::ZeroDim);
        }
        let cells = self
            .nx
            .checked_mul(self.ny)
            .and_then(|n| n.checked_mul(self.nz))
            .ok_or(DiagnosticsError::TooLarge)?;
        if cells > MAX_CELLS {
            return Err(DiagnosticsError::TooLarge);
        }
        if !(self.spacing.is_finite() && self.spacing > 0.0) {
            return Err(DiagnosticsError::BadSpacing(self.spacing));
        }
        for component in [self.u, self.v, self.w] {
            if component.len() != cells {
                return Err(DiagnosticsError::LengthMismatch {
                    expected: cells,
                    got: component.len(),
                });
            }
        }
        for (name, component) in [('u', self.u), ('v', self.v), ('w', self.w)] {
            if let Some(index) = component.iter().position(|value| !value.is_finite()) {
                return Err(DiagnosticsError::NonFinite {
                    component: name,
                    index,
                });
            }
        }
        Ok(cells)
    }

    /// Per-cell divergence `∂u/∂x + ∂v/∂y + ∂w/∂z`.
    pub fn divergence(&self) -> Result<Vec<f64>, DiagnosticsError> {
        let cells = self.validate()?;
        let mut out = Vec::with_capacity(cells);
        for z in 0..self.nz {
            for y in 0..self.ny {
                for x in 0..self.nx {
                    out.push(
                        self.derivative(self.u, Axis::X, x, y, z)
                            + self.derivative(self.v, Axis::Y, x, y, z)
                            + self.derivative(self.w, Axis::Z, x, y, z),
                    );
                }
            }
        }
        Ok(out)
    }

    /// Per-cell vorticity `∇×u = (∂w/∂y − ∂v/∂z, ∂u/∂z − ∂w/∂x, ∂v/∂x − ∂u/∂y)`.
    pub fn vorticity(&self) -> Result<Vec<[f64; 3]>, DiagnosticsError> {
        let cells = self.validate()?;
        let mut out = Vec::with_capacity(cells);
        for z in 0..self.nz {
            for y in 0..self.ny {
                for x in 0..self.nx {
                    let dw_dy = self.derivative(self.w, Axis::Y, x, y, z);
                    let dv_dz = self.derivative(self.v, Axis::Z, x, y, z);
                    let du_dz = self.derivative(self.u, Axis::Z, x, y, z);
                    let dw_dx = self.derivative(self.w, Axis::X, x, y, z);
                    let dv_dx = self.derivative(self.v, Axis::X, x, y, z);
                    let du_dy = self.derivative(self.u, Axis::Y, x, y, z);
                    out.push([dw_dy - dv_dz, du_dz - dw_dx, dv_dx - du_dy]);
                }
            }
        }
        Ok(out)
    }

    fn index(&self, x: usize, y: usize, z: usize) -> usize {
        x + self.nx * (y + self.ny * z)
    }

    /// Finite-difference derivative of `data` along `axis` at `(x, y, z)`.
    /// The field must already be validated.
    fn derivative(&self, data: &[f64], axis: Axis, x: usize, y: usize, z: usize) -> f64 {
        let (pos, len) = match axis {
            Axis::X => (x, self.nx),
            Axis::Y => (y, self.ny),
            Axis::Z => (z, self.nz),
        };
        if len < 2 {
            return 0.0;
        }
        let at = |p: usize| match axis {
            Axis::X => data[self.index(p, y, z)],
            Axis::Y => data[self.index(x, p, z)],
            Axis::Z => data[self.index(x, y, p)],
        };
        let h = self.spacing;
        if pos == 0 {
            (at(1) - at(0)) / h
        } else if pos == len - 1 {
            (at(pos) - at(pos - 1)) / h
        } else {
            (at(pos + 1) - at(pos - 1)) / (2.0 * h)
        }
    }
}

/// Computes [`FieldStats`] for `field` with fluid `density` and time step `dt`.
///
/// `density` and `dt` must be finite and strictly positive. Statistics are
/// accumulated in `f64`; extreme but finite inputs can still overflow to
/// infinity in squared sums.
pub fn field_stats(
    field: &CollocatedField,
    density: f64,
    dt: f64,
) -> Result<FieldStats, DiagnosticsError> {
    let cells = field.validate()?;
    if !(density.is_finite() && density > 0.0) {
        return Err(DiagnosticsError::BadDensity(density));
    }
    if !(dt.is_finite() && dt > 0.0) {
        return Err(DiagnosticsError::BadTimeStep(dt));
    }
    let divergence = field.divergence()?;
    let vorticity = field.vorticity()?;
    let cell_volume = field.spacing * field.spacing * field.spacing;

    let mut max_speed_sq = 0.0_f64;
    let mut speed_sq_sum = 0.0_f64;
    for i in 0..cells {
        let speed_sq = field.u[i] * field.u[i] + field.v[i] * field.v[i] + field.w[i] * field.w[i];
        max_speed_sq = max_speed_sq.max(speed_sq);
        speed_sq_sum += speed_sq;
    }

    let mut max_abs_divergence = 0.0_f64;
    let mut divergence_sq_sum = 0.0_f64;
    for d in &divergence {
        max_abs_divergence = max_abs_divergence.max(d.abs());
        divergence_sq_sum += d * d;
    }

    let mut max_vorticity_sq = 0.0_f64;
    let mut vorticity_sq_sum = 0.0_f64;
    for [a, b, c] in &vorticity {
        let mag_sq = a * a + b * b + c * c;
        max_vorticity_sq = max_vorticity_sq.max(mag_sq);
        vorticity_sq_sum += mag_sq;
    }

    let max_speed = max_speed_sq.sqrt();
    Ok(FieldStats {
        max_speed,
        kinetic_energy: 0.5 * density * speed_sq_sum * cell_volume,
        max_abs_divergence,
        rms_divergence: (divergence_sq_sum / cells as f64).sqrt(),
        max_vorticity: max_vorticity_sq.sqrt(),
        enstrophy: 0.5 * vorticity_sq_sum * cell_volume,
        cfl: max_speed * dt / field.spacing,
    })
}
