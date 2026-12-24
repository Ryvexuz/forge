//! Lid-driven cavity compared with Tables I and II of Ghia, Ghia and Shin,
//! *High-Re solutions for incompressible flow using the Navier-Stokes
//! equations and a multigrid method*, J. Comput. Phys. 48 (1982) 387-411.
//! See `docs/CONTRACT.md` for how the numbers were checked.
use crate::{
    CfdError, FlowBoundary, MacCavity, TurbulenceModel, TurbulentFlow, TurbulentFlowConfig,
};

/// Heights at which Table I gives `u` on the line x = 0.5.
pub const GHIA_Y: [f64; 17] = [
    0.0, 0.0547, 0.0625, 0.0703, 0.1016, 0.1719, 0.2813, 0.4531, 0.5, 0.6172, 0.7344, 0.8516,
    0.9531, 0.9609, 0.9688, 0.9766, 1.0,
];
/// Positions at which Table II gives `v` on the line y = 0.5.
pub const GHIA_X: [f64; 17] = [
    0.0, 0.0625, 0.0703, 0.0781, 0.0938, 0.1563, 0.2266, 0.2344, 0.5, 0.8047, 0.8594, 0.9063,
    0.9453, 0.9531, 0.9609, 0.9688, 1.0,
];

/// Published centreline velocities at one Reynolds number.
#[derive(Debug)]
pub struct GhiaCase {
    pub re: f64,
    pub u: [f64; 17],
    /// `None` where we have no independent copy of the column.
    pub v: Option<[f64; 17]>,
}

pub const GHIA_CASES: [GhiaCase; 3] = [
    GhiaCase {
        re: 100.0,
        u: [
            0.0, -0.03717, -0.04192, -0.04775, -0.06434, -0.10150, -0.15662, -0.21090, -0.20581,
            -0.13641, 0.00332, 0.23151, 0.68717, 0.73722, 0.78871, 0.84123, 1.0,
        ],
        v: Some([
            0.0, 0.09233, 0.10091, 0.10890, 0.12317, 0.16077, 0.17507, 0.17527, 0.05454, -0.24533,
            -0.22445, -0.16914, -0.10313, -0.08864, -0.07391, -0.05906, 0.0,
        ]),
    },
    GhiaCase {
        re: 400.0,
        u: [
            0.0, -0.08186, -0.09266, -0.10338, -0.14612, -0.24299, -0.32726, -0.17119, -0.11477,
            0.02135, 0.16256, 0.29093, 0.55892, 0.61756, 0.68439, 0.75837, 1.0,
        ],
        v: None,
    },
    GhiaCase {
        re: 1000.0,
        u: [
            0.0, -0.18109, -0.20196, -0.22220, -0.29730, -0.38289, -0.27805, -0.10648, -0.06080,
            0.05702, 0.18719, 0.33304, 0.46604, 0.51117, 0.57492, 0.65928, 1.0,
        ],
        v: Some([
            0.0, 0.27485, 0.29012, 0.30353, 0.32627, 0.37095, 0.33075, 0.32235, 0.02526, -0.31966,
            -0.42665, -0.51550, -0.39188, -0.33714, -0.27669, -0.21388, 0.0,
        ]),
    },
];

/// Largest and root-mean-square difference from one published column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnError {
    pub max: f64,
    pub rms: f64,
}

impl ColumnError {
    fn between(computed: &[f64; 17], published: &[f64; 17]) -> Self {
        let (mut max, mut sum) = (0.0_f64, 0.0);
        for (a, b) in computed.iter().zip(published) {
            max = max.max((a - b).abs());
            sum += (a - b) * (a - b);
        }
        Self {
            max,
            rms: (sum / computed.len() as f64).sqrt(),
        }
    }
}

#[derive(Debug)]
pub struct GhiaReport {
    pub re: f64,
    pub n: usize,
    pub time: f64,
    /// Fastest remaining velocity change per unit time. The flow is steady
    /// once this is below the requested rate.
    pub rate: f64,
    pub max_div: f64,
    pub u: [f64; 17],
    pub v: [f64; 17],
    pub u_error: ColumnError,
    pub v_error: Option<ColumnError>,
}

/// Run a unit cavity from rest on `n x n` cells to a steady state and compare
/// both centrelines with the published columns.
///
/// `upwind` is the share passed to [`TurbulentFlow::with_upwind`]. An error is
/// returned if the flow still changes faster than `steady_rate` after
/// `max_time` cavity crossings.
pub fn compare_with_ghia(
    case: &GhiaCase,
    n: usize,
    upwind: f64,
    steady_rate: f64,
    max_time: f64,
) -> Result<GhiaReport, CfdError> {
    let nu = case.re.recip();
    let mut flow = TurbulentFlow::new(
        TurbulentFlowConfig {
            nx: n,
            ny: n,
            lx: 1.0,
            ly: 1.0,
            nu,
            boundary: FlowBoundary::cavity(1.0),
            turbulence: TurbulenceModel::Laminar,
            body_force: [0.0, 0.0],
        },
        vec![false; n * n],
    )?
    .with_upwind(upwind)?;
    let (mut time, mut max_div) = (0.0, 0.0_f64);
    let rate = loop {
        // Central differences with an explicit step need dt < 2 nu / |u|^2.
        // No speed in the cavity exceeds the lid's.
        let dt = (0.9 * flow.max_stable_dt()).min(1.6 * nu);
        let before = (flow.u().to_vec(), flow.v().to_vec());
        max_div = max_div.max(flow.step(dt)?);
        time += dt;
        let rate = before
            .0
            .iter()
            .chain(&before.1)
            .zip(flow.u().iter().chain(flow.v()))
            .fold(0.0_f64, |m, (a, b)| m.max((a - b).abs()))
            / dt;
        if rate <= steady_rate {
            break rate;
        }
        if time >= max_time {
            return Err(CfdError::InvalidPhysics("cavity did not become steady"));
        }
    };
    let mut probe = MacCavity::new(n, n, 1.0, 1.0, case.re, 1.0, n)?;
    probe.u = flow.u().to_vec();
    probe.v = flow.v().to_vec();
    let u = GHIA_Y.map(|y| probe.sample_u_vertical_centerline(y));
    let v = GHIA_X.map(|x| probe.sample_v_horizontal_centerline(x));
    Ok(GhiaReport {
        re: case.re,
        n,
        time,
        rate,
        max_div,
        u,
        v,
        u_error: ColumnError::between(&u, &case.u),
        v_error: case
            .v
            .as_ref()
            .map(|published| ColumnError::between(&v, published)),
    })
}
