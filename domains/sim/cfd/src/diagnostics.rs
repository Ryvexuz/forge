//! Obstacle aerodynamic force integration and flow-field diagnostics on the
//! [`TurbulentFlow`] MAC grid (GAP18-06).
//!
//! * [`compute_obstacle_forces`] integrates physical static pressure (`P = rho * p_kin`)
//!   and wall viscous shear stress over every exposed fluid–solid obstacle boundary face.
//!   Forces follow the standard aerodynamic convention: force exerted **by the fluid on
//!   the solid obstacle**, with `+x` = drag and `+y` = lift.
//! * [`compute_flow_diagnostics`] computes cell-centered vorticity (`dv/dx - du/dy`),
//!   cell-centered speed, unit-density kinetic energy and enstrophy per unit depth, peak
//!   vorticity magnitude, and inlet/outlet volumetric (unit-density mass) fluxes using
//!   the exact MAC ghost rules of [`TurbulentFlow`] (including top-wall `lid_speed`).

use crate::solver::CfdError;
use crate::turbulent::TurbulentFlow;
use crate::wall::{WallFunctionParams, WallPointInput};

/// Aerodynamic forces (per unit depth) and dimensionless coefficients integrated over the
/// exposed fluid–solid boundary of internal obstacles in a [`TurbulentFlow`].
///
/// Sign convention: forces are exerted **by the fluid on the solid obstacle** (`+x` = drag,
/// `+y` = lift).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObstacleForces {
    /// Total x-force per unit depth (N/m): `pressure_drag + viscous_drag`.
    pub drag_force_n_per_m: f64,
    /// Total y-force per unit depth (N/m): `pressure_lift + viscous_lift`.
    pub lift_force_n_per_m: f64,
    /// Pressure contribution to drag per unit depth (N/m).
    pub pressure_drag: f64,
    /// Viscous wall-shear contribution to drag per unit depth (N/m).
    pub viscous_drag: f64,
    /// Pressure contribution to lift per unit depth (N/m).
    pub pressure_lift: f64,
    /// Viscous wall-shear contribution to lift per unit depth (N/m).
    pub viscous_lift: f64,
    /// Drag coefficient `drag_force_n_per_m / (0.5 * rho * u_ref^2 * l_ref)`.
    pub cd: f64,
    /// Lift coefficient `lift_force_n_per_m / (0.5 * rho * u_ref^2 * l_ref)`.
    pub cl: f64,
    /// Total exposed fluid–solid obstacle boundary length (m).
    pub wetted_perimeter_m: f64,
}

/// Derived kinematic flow-field diagnostics on the `nx x ny` cell-centered grid of a
/// [`TurbulentFlow`].
#[derive(Debug, Clone, PartialEq)]
pub struct FlowFieldDiagnostics {
    /// Cell-centered z-vorticity `dv/dx - du/dy` (1/s), row-major `nx x ny` (`0.0` in solid cells).
    pub vorticity: Vec<f64>,
    /// Cell-centered flow speed `sqrt(u_c^2 + v_c^2)` (m/s), row-major `nx x ny` (`0.0` in solid cells).
    pub cell_speed: Vec<f64>,
    /// Unit-density kinetic energy per unit depth `0.5 * sum(u_c^2 + v_c^2) * dx * dy` (m^4/s^2).
    pub kinetic_energy_per_m: f64,
    /// Enstrophy per unit depth `0.5 * sum(omega^2) * dx * dy` over fluid cells (m^2/s^2).
    pub enstrophy_per_m: f64,
    /// Maximum absolute vorticity `max |omega|` over fluid cells (1/s; `0.0` if none).
    pub max_vorticity: f64,
    /// Volumetric (unit-density mass) flux `sum(u_inlet * dy)` across active left-boundary faces (m^2/s).
    pub inlet_mass_flux: f64,
    /// Volumetric (unit-density mass) flux `sum(u_outlet * dy)` across active right-boundary faces (m^2/s).
    pub outlet_mass_flux: f64,
}

#[derive(Debug, Clone, Copy)]
enum Ghost {
    Reflect,
    Copy,
}

/// Read-only view of [`TurbulentFlow`]'s MAC grid and boundary ghost rules.
struct GridView<'a> {
    flow: &'a TurbulentFlow,
    nx: usize,
    ny: usize,
    dx: f64,
    dy: f64,
    periodic: bool,
    open: bool,
    lid: f64,
}

impl<'a> GridView<'a> {
    fn new(flow: &'a TurbulentFlow) -> Self {
        Self {
            flow,
            nx: flow.nx(),
            ny: flow.ny(),
            dx: flow.dx(),
            dy: flow.dy(),
            periodic: flow.x_periodic(),
            open: flow.x_open(),
            lid: flow.lid_speed(),
        }
    }

    fn ni(&self) -> isize {
        self.nx as isize
    }

    fn nj(&self) -> isize {
        self.ny as isize
    }

    /// Walls and solid mask cells count as solid; open inflow/outflow boundaries do not.
    fn cell_solid(&self, i: isize, j: isize) -> bool {
        if j < 0 || j >= self.nj() {
            return true;
        }
        let col = if self.periodic {
            i.rem_euclid(self.ni()) as usize
        } else if i < 0 || i >= self.ni() {
            return !self.open;
        } else {
            i as usize
        };
        self.flow.is_solid(col, j as usize)
    }

    fn u_at(&self, i: isize, j: isize) -> f64 {
        let col = if self.periodic {
            i.rem_euclid(self.ni()) as usize
        } else {
            i as usize
        };
        self.flow.u()[j as usize * (self.nx + 1) + col]
    }

    fn v_at(&self, i: isize, j: isize) -> f64 {
        let col = if self.periodic {
            i.rem_euclid(self.ni()) as usize
        } else {
            i as usize
        };
        self.flow.v()[j as usize * self.nx + col]
    }

    fn cell_u(&self, i: usize, j: usize) -> f64 {
        let u = self.flow.u();
        let row = j * (self.nx + 1);
        let i_east = if self.periodic && i + 1 == self.nx {
            0
        } else {
            i + 1
        };
        0.5 * (u[row + i] + u[row + i_east])
    }

    fn cell_v(&self, i: usize, j: usize) -> f64 {
        let v = self.flow.v();
        0.5 * (v[j * self.nx + i] + v[(j + 1) * self.nx + i])
    }

    fn wall_speed(&self, j: isize) -> f64 {
        if j >= self.nj() { self.lid } else { 0.0 }
    }

    fn u_ghost(&self, i: isize, j: isize) -> bool {
        j < 0 || j >= self.nj() || (self.cell_solid(i - 1, j) && self.cell_solid(i, j))
    }

    fn v_ghost(&self, i: isize, j: isize) -> Option<Ghost> {
        if !self.periodic && (i < 0 || i >= self.ni()) {
            return Some(if self.open && i >= self.ni() {
                Ghost::Copy
            } else {
                Ghost::Reflect
            });
        }
        (self.cell_solid(i, j - 1) && self.cell_solid(i, j)).then_some(Ghost::Reflect)
    }

    fn u_nb(&self, i: isize, j: isize, mirror: f64) -> f64 {
        if self.u_ghost(i, j) {
            2.0 * self.wall_speed(j) - mirror
        } else {
            self.u_at(i, j)
        }
    }

    fn v_nb(&self, i: isize, j: isize, mirror: f64) -> f64 {
        match self.v_ghost(i, j) {
            Some(Ghost::Reflect) => -mirror,
            Some(Ghost::Copy) => mirror,
            None => self.v_at(i, j),
        }
    }

    /// `du/dy` at cell corner `(ci, cj)` (`x = ci * dx`, `y = cj * dy`).
    fn dudy(&self, ci: isize, cj: isize) -> f64 {
        let (lo, hi) = (cj - 1, cj);
        match (self.u_ghost(ci, lo), self.u_ghost(ci, hi)) {
            (false, false) => (self.u_at(ci, hi) - self.u_at(ci, lo)) / self.dy,
            (true, false) => {
                let uh = self.u_at(ci, hi);
                (uh - self.u_nb(ci, lo, uh)) / self.dy
            }
            (false, true) => {
                let ul = self.u_at(ci, lo);
                (self.u_nb(ci, hi, ul) - ul) / self.dy
            }
            (true, true) => 0.0,
        }
    }

    /// `dv/dx` at cell corner `(ci, cj)`.
    fn dvdx(&self, ci: isize, cj: isize) -> f64 {
        let (lo, hi) = (ci - 1, ci);
        match (
            self.v_ghost(lo, cj).is_some(),
            self.v_ghost(hi, cj).is_some(),
        ) {
            (false, false) => (self.v_at(hi, cj) - self.v_at(lo, cj)) / self.dx,
            (true, false) => {
                let vh = self.v_at(hi, cj);
                (vh - self.v_nb(lo, cj, vh)) / self.dx
            }
            (false, true) => {
                let vl = self.v_at(lo, cj);
                (self.v_nb(hi, cj, vl) - vl) / self.dx
            }
            (true, true) => 0.0,
        }
    }

    /// Z-vorticity `dv/dx - du/dy` at cell corner `(ci, cj)`.
    fn corner_vorticity(&self, ci: isize, cj: isize) -> f64 {
        self.dvdx(ci, cj) - self.dudy(ci, cj)
    }
}

/// Integrate aerodynamic pressure and viscous shear forces (per unit depth) over all
/// exposed fluid–solid obstacle boundary faces in `flow`.
///
/// `flow.p()` stores kinematic pressure `P / rho`, so static pressure forces are scaled by
/// `rho` (kg/m^3). Viscous wall shear uses `(nu + nu_t) * u_t / y_p` under
/// [`crate::WallTreatment::NoSlip`] (which reduces to `nu * u_t / y_p` for laminar flows)
/// and the active Launder–Spalding law under [`crate::WallTreatment::LaunderSpalding`].
///
/// Fails closed if `rho`, `u_ref`, or `l_ref` is non-positive or non-finite, if the
/// reference dynamic force `0.5 * rho * u_ref^2 * l_ref` is non-positive or non-finite, or
/// if the obstacle mask contains no wetted solid cells.
pub fn compute_obstacle_forces(
    flow: &TurbulentFlow,
    rho: f64,
    u_ref: f64,
    l_ref: f64,
) -> Result<ObstacleForces, CfdError> {
    if [rho, u_ref, l_ref]
        .iter()
        .any(|x| !x.is_finite() || *x <= 0.0)
    {
        return Err(CfdError::InvalidPhysics(
            "rho, u_ref, and l_ref must be positive finite",
        ));
    }
    let q_inf = 0.5 * rho * u_ref * u_ref * l_ref;
    if !q_inf.is_finite() || q_inf <= 0.0 {
        return Err(CfdError::InvalidPhysics(
            "reference dynamic force 0.5 * rho * u_ref^2 * l_ref must be positive finite",
        ));
    }

    let wall_law: Option<(WallFunctionParams, f64)> = match flow.wall_function_params() {
        Some(params) => Some((params, params.y_plus_crit()?)),
        None => None,
    };

    let view = GridView::new(flow);
    let nx = view.nx;
    let ny = view.ny;
    let dx = view.dx;
    let dy = view.dy;
    let nu = flow.molecular_nu();
    let p = flow.p();
    let k = flow.k();
    let nu_t = flow.nu_t();

    let wall_tau_kin = |u_rel: f64, y_p: f64, fluid_cell: usize| -> f64 {
        if let Some((params, crit)) = wall_law {
            let input = WallPointInput {
                u_rel,
                y_p,
                k: k[fluid_cell].max(0.0),
                nu,
            };
            params.evaluate_with_crit(&input, crit).tau_w
        } else {
            (nu + nu_t[fluid_cell]) * u_rel / y_p
        }
    };

    let mut has_solid = false;
    let mut pressure_drag = 0.0;
    let mut viscous_drag = 0.0;
    let mut pressure_lift = 0.0;
    let mut viscous_lift = 0.0;
    let mut wetted_perimeter_m = 0.0;

    for j in 0..ny {
        for i in 0..nx {
            if !flow.is_solid(i, j) {
                continue;
            }
            has_solid = true;

            // Left face of solid cell: outward normal from solid = (-1, 0).
            // Fluid pushes in +x (+rho * p * dy); vertical wall shear drags in +y.
            let left_i = if i > 0 {
                Some(i - 1)
            } else if view.periodic {
                Some(nx - 1)
            } else {
                None
            };
            if let Some(fi) = left_i
                && !flow.is_solid(fi, j)
            {
                let fc = j * nx + fi;
                pressure_drag += rho * p[fc] * dy;
                let v_t = view.cell_v(fi, j);
                viscous_lift += rho * wall_tau_kin(v_t, 0.5 * dx, fc) * dy;
                wetted_perimeter_m += dy;
            }

            // Right face of solid cell: outward normal from solid = (+1, 0).
            // Fluid pushes in -x (-rho * p * dy); vertical wall shear drags in +y.
            let right_i = if i + 1 < nx {
                Some(i + 1)
            } else if view.periodic {
                Some(0)
            } else {
                None
            };
            if let Some(fi) = right_i
                && !flow.is_solid(fi, j)
            {
                let fc = j * nx + fi;
                pressure_drag -= rho * p[fc] * dy;
                let v_t = view.cell_v(fi, j);
                viscous_lift += rho * wall_tau_kin(v_t, 0.5 * dx, fc) * dy;
                wetted_perimeter_m += dy;
            }

            // Bottom face of solid cell: outward normal from solid = (0, -1).
            // Fluid pushes in +y (+rho * p * dx); horizontal wall shear drags in +x.
            if j > 0 && !flow.is_solid(i, j - 1) {
                let fj = j - 1;
                let fc = fj * nx + i;
                pressure_lift += rho * p[fc] * dx;
                let u_t = view.cell_u(i, fj);
                viscous_drag += rho * wall_tau_kin(u_t, 0.5 * dy, fc) * dx;
                wetted_perimeter_m += dx;
            }

            // Top face of solid cell: outward normal from solid = (0, +1).
            // Fluid pushes in -y (-rho * p * dx); horizontal wall shear drags in +x.
            if j + 1 < ny && !flow.is_solid(i, j + 1) {
                let fj = j + 1;
                let fc = fj * nx + i;
                pressure_lift -= rho * p[fc] * dx;
                let u_t = view.cell_u(i, fj);
                viscous_drag += rho * wall_tau_kin(u_t, 0.5 * dy, fc) * dx;
                wetted_perimeter_m += dx;
            }
        }
    }

    if !has_solid || wetted_perimeter_m <= 0.0 {
        return Err(CfdError::InvalidPhysics(
            "obstacle mask contains no wetted solid cells",
        ));
    }

    let drag_force_n_per_m = pressure_drag + viscous_drag;
    let lift_force_n_per_m = pressure_lift + viscous_lift;
    let cd = drag_force_n_per_m / q_inf;
    let cl = lift_force_n_per_m / q_inf;

    if [
        drag_force_n_per_m,
        lift_force_n_per_m,
        pressure_drag,
        viscous_drag,
        pressure_lift,
        viscous_lift,
        cd,
        cl,
        wetted_perimeter_m,
    ]
    .iter()
    .any(|x| !x.is_finite())
    {
        return Err(CfdError::InvalidPhysics(
            "non-finite obstacle aerodynamic force",
        ));
    }

    Ok(ObstacleForces {
        drag_force_n_per_m,
        lift_force_n_per_m,
        pressure_drag,
        viscous_drag,
        pressure_lift,
        viscous_lift,
        cd,
        cl,
        wetted_perimeter_m,
    })
}

/// Compute cell-centered vorticity, flow speed, unit-density kinetic energy, enstrophy,
/// peak vorticity magnitude, and inlet/outlet volumetric fluxes for `flow`.
///
/// Cell-centered vorticity is averaged from the four surrounding cell corners using the
/// same MAC reflected/copied ghost rules as [`TurbulentFlow`] (including top-wall
/// `lid_speed`), so steady Couette and Poiseuille channel flows match exact analytic
/// vorticity on every cell row including wall-adjacent cells.
#[must_use]
pub fn compute_flow_diagnostics(flow: &TurbulentFlow) -> FlowFieldDiagnostics {
    let view = GridView::new(flow);
    let cells = view.nx * view.ny;
    let mut vorticity = vec![0.0; cells];
    let mut cell_speed = vec![0.0; cells];

    let cell_area = view.dx * view.dy;
    let mut ke_sum = 0.0;
    let mut enstrophy_sum = 0.0;
    let mut max_vorticity = 0.0_f64;

    for j in 0..view.ny {
        for i in 0..view.nx {
            if flow.is_solid(i, j) {
                continue;
            }
            let c = j * view.nx + i;
            let uc = view.cell_u(i, j);
            let vc = view.cell_v(i, j);
            let speed_sq = uc * uc + vc * vc;
            cell_speed[c] = speed_sq.sqrt();
            ke_sum += speed_sq;

            let (ii, jj) = (i as isize, j as isize);
            let omega = 0.25
                * (view.corner_vorticity(ii, jj)
                    + view.corner_vorticity(ii + 1, jj)
                    + view.corner_vorticity(ii, jj + 1)
                    + view.corner_vorticity(ii + 1, jj + 1));
            vorticity[c] = omega;
            enstrophy_sum += omega * omega;
            max_vorticity = max_vorticity.max(omega.abs());
        }
    }

    let kinetic_energy_per_m = 0.5 * ke_sum * cell_area;
    let enstrophy_per_m = 0.5 * enstrophy_sum * cell_area;

    let u = flow.u();
    let stride = view.nx + 1;
    let mut inlet_mass_flux = 0.0;
    let mut outlet_mass_flux = 0.0;
    for j in 0..view.ny {
        let row = j * stride;
        if !flow.u_face_blocked(0, j) {
            inlet_mass_flux += u[row] * view.dy;
        }
        if !flow.u_face_blocked(view.nx, j) {
            let right_col = if view.periodic { 0 } else { view.nx };
            outlet_mass_flux += u[row + right_col] * view.dy;
        }
    }

    FlowFieldDiagnostics {
        vorticity,
        cell_speed,
        kinetic_energy_per_m,
        enstrophy_per_m,
        max_vorticity,
        inlet_mass_flux,
        outlet_mass_flux,
    }
}
