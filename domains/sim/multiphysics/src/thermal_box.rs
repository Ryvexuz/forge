//! One-way, small-strain expansion of a homogeneous solid box in SI units.
//! The two x faces have prescribed temperatures. Other faces are insulated.
use crate::MultiPhysicsConfig;
use fem::{
    FemConfig, SolverError, Tet10Mesh, Tet10Solution, TetMesh, Vec3,
    thermal::solve_tet3d_thermal_with_reactions,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxialRestraint {
    /// Pin x at the origin only. The box may expand and warp.
    Free,
    /// Prevent x motion at both ends. No tangential end constraints.
    BothEnds,
}

/// The planes y=0 and z=0 have symmetry supports in their normal directions.
#[derive(Debug, Clone, Copy)]
pub struct ThermalBox {
    pub size_m: [f64; 3],
    pub cells: [usize; 3],
    pub conductivity_w_m_k: f64,
    pub heat_source_w_m3: f64,
    pub end_k: [f64; 2],
    pub reference_k: f64,
    pub young_pa: f64,
    pub poisson: f64,
    pub alpha_per_k: f64,
    pub restraint: AxialRestraint,
}

pub struct ThermalStudy {
    pub nodes_m: Vec<Vec3>,
    /// Linear vertices in the prefix of nodes_m. Edge temperatures interpolate.
    pub temperatures_k: Vec<f64>,
    pub mechanics: Tet10Solution,
    /// Same order as mechanics.reactions_n, using 3*node + axis.
    pub support_dofs: Vec<usize>,
    /// Heat supplied through x=0 and x=L. Positive is into the box.
    pub heat_in_w: [f64; 2],
    pub generated_w: f64,
    /// Total x support force on each end.
    pub axial_reactions_n: [f64; 2],
    pub net_force_n: Vec3,
    /// About the origin.
    pub net_moment_nm: Vec3,
}

impl ThermalBox {
    /// Allow free expansion away from the two lateral symmetry planes.
    pub fn solve(
        &self,
        fem: &FemConfig,
        limits: &MultiPhysicsConfig,
    ) -> Result<ThermalStudy, SolverError> {
        self.solve_supported(fem, limits, false)
    }

    /// Add rigid, frictionless guides on y=width and z=height. All four
    /// insulated side faces have zero normal displacement and may slide.
    /// The constraints are bilateral even during cooling (no gap/contact
    /// model). The axial restraint still selects the end conditions.
    pub fn solve_in_sleeve(
        &self,
        fem: &FemConfig,
        limits: &MultiPhysicsConfig,
    ) -> Result<ThermalStudy, SolverError> {
        self.solve_supported(fem, limits, true)
    }

    fn solve_supported(
        &self,
        fem: &FemConfig,
        limits: &MultiPhysicsConfig,
        sleeve: bool,
    ) -> Result<ThermalStudy, SolverError> {
        let [length, width, height] = self.size_m;
        let [nx, ny, nz] = self.cells;
        if self.cells.contains(&0)
            || self
                .size_m
                .iter()
                .chain(&self.end_k)
                .chain([&self.reference_k, &self.conductivity_w_m_k, &self.young_pa])
                .any(|&v| !v.is_finite() || v <= 0.)
            || !self.alpha_per_k.is_finite()
            || !self.heat_source_w_m3.is_finite()
            || !(-0.9..0.499).contains(&self.poisson)
        {
            return Err(SolverError::InvalidInput("invalid SI box parameters"));
        }
        let elements = self.cells.iter().try_fold(5usize, |n, &m| n.checked_mul(m));
        if !matches!(elements, Some(n) if n <= limits.max_elems.min(8192)) {
            return Err(SolverError::InvalidInput("thermal box element limit"));
        }
        // Check before the unchecked structured-grid allocations. The five-tet
        // split has shared edge and face midpoints but no cell-center node.
        let nodes = (2 * nx + 1) * (2 * ny + 1) * (2 * nz + 1) - nx * ny * nz;
        if nodes > fem.max_dofs / 3 {
            return Err(SolverError::DofLimitExceeded);
        }
        let linear = TetMesh::structured_box(length, width, height, nx, ny, nz);
        let solid = Tet10Mesh::from_linear(&linear, fem)?;
        let mut ends = Vec::new();
        for (i, p) in linear.nodes.iter().enumerate() {
            if p.x == 0. {
                ends.push((i, self.end_k[0]));
            } else if p.x == length {
                ends.push((i, self.end_k[1]));
            }
        }
        let (temperatures_k, heat) = solve_tet3d_thermal_with_reactions(
            &linear,
            self.conductivity_w_m_k,
            self.heat_source_w_m3,
            &ends,
            fem,
        )?;
        let mut heat_in_w = [0.; 2];
        for (&(node, _), flow) in ends.iter().zip(heat) {
            heat_in_w[usize::from(linear.nodes[node].x == length)] += flow;
        }
        let generated_w = self.heat_source_w_m3 * length * width * height;
        let heat_scale = heat_in_w[0]
            .abs()
            .max(heat_in_w[1].abs())
            .max(generated_w.abs())
            .max(1.);
        if !heat_scale.is_finite()
            || (heat_in_w[0] + heat_in_w[1] + generated_w).abs() > 1e-7 * heat_scale
        {
            return Err(SolverError::InvalidInput("thermal imbalance"));
        }

        let loads = solid.thermal_loads(
            self.young_pa,
            self.poisson,
            self.alpha_per_k,
            self.reference_k,
            &temperatures_k,
        )?;
        let mut fixed = Vec::new();
        for (i, p) in solid.nodes().iter().enumerate() {
            if i == 0
                || (self.restraint == AxialRestraint::BothEnds && (p.x == 0. || p.x == length))
            {
                fixed.push((3 * i, 0.));
            }
            if p.y == 0. || (sleeve && p.y == width) {
                fixed.push((3 * i + 1, 0.));
            }
            if p.z == 0. || (sleeve && p.z == height) {
                fixed.push((3 * i + 2, 0.));
            }
        }
        let mechanics = solid.solve(self.young_pa, self.poisson, &fixed, &loads, fem)?;
        let mut axial_reactions_n = [0.; 2];
        let (mut net_force_n, mut net_moment_nm) = (Vec3::ZERO, Vec3::ZERO);
        for (&(dof, _), &value) in fixed.iter().zip(&mechanics.reactions_n) {
            let p = solid.nodes()[dof / 3];
            let reaction = match dof % 3 {
                0 => {
                    axial_reactions_n[usize::from(p.x == length)] += value;
                    Vec3::new(value, 0., 0.)
                }
                1 => Vec3::new(0., value, 0.),
                _ => Vec3::new(0., 0., value),
            };
            net_force_n += reaction;
            net_moment_nm += p.cross(reaction);
        }
        // Thermal eigenstrain is internal. Supports alone must balance.
        let scale = loads
            .iter()
            .map(|(_, f)| f.x.abs() + f.y.abs() + f.z.abs())
            .sum::<f64>()
            .max(1.);
        let max = |v: Vec3| v.x.abs().max(v.y.abs()).max(v.z.abs());
        if !scale.is_finite()
            || !net_force_n.is_finite()
            || !net_moment_nm.is_finite()
            || max(net_force_n) > 1e-7 * scale
            || max(net_moment_nm) > 1e-7 * scale * length.max(width).max(height)
        {
            return Err(SolverError::InvalidInput("thermoelastic imbalance"));
        }
        Ok(ThermalStudy {
            nodes_m: solid.nodes().to_vec(),
            temperatures_k,
            mechanics,
            support_dofs: fixed.into_iter().map(|(i, _)| i).collect(),
            heat_in_w,
            generated_w,
            axial_reactions_n,
            net_force_n,
            net_moment_nm,
        })
    }
}
