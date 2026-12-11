//! `numerics.compute` providers (`faer`, `rustfft`, `nedo_fairing`).

use std::f64::consts::TAU;

use agent_api::{
    AgentError, CapabilityContract, CapabilityOutcome, CapabilityProvider, ContractParameter,
    OutputFieldSpec, OutputShapeSpec, ProviderRegistry, ValidatedParams,
};
use numerics::dense::{DMatrix, DVector};
use numerics::fft::{Complex as NumComplex, FftPlan};
use numerics::nedo::{MeshFairingProblem, NedoConfig, compare_fairing_solvers};
use numerics::sparse::CsrMatrix as NumCsrMatrix;

use super::contract_from_registry;

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(FaerProvider::new()))
        .expect("register numerics.compute/faer");
    reg.register(Box::new(RustfftProvider::new()))
        .expect("register numerics.compute/rustfft");
    reg.register(Box::new(NedoFairingProvider::new()))
        .expect("register numerics.compute/nedo_fairing");
}

pub struct FaerProvider {
    contract: CapabilityContract,
}

impl FaerProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "numerics.compute",
            "faer",
            &["solve_linear"],
            vec![ContractParameter::uint_clamped(
                "size",
                "SPD tridiagonal system dimension (clamped to 2..=64)",
                6,
                2,
                64,
            )],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("dim", "f64", "Matrix dimension solved"),
                    OutputFieldSpec::new(
                        "sparse_residual_l2",
                        "f64",
                        "L2 residual ||Ax - b||_2 of sparse Cholesky solution",
                    ),
                    OutputFieldSpec::new(
                        "dense_sparse_max_diff",
                        "f64",
                        "Max abs difference across dense Cholesky, LU, and sparse LL^T",
                    ),
                ],
                vec![OutputFieldSpec::new(
                    "solvers",
                    "string",
                    "faer::{cholesky,lu,sparse_llt}",
                )],
                false,
            ),
            &["reject_unknown_keys", "reject_wrong_types"],
        );
        Self { contract }
    }
}

impl Default for FaerProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for FaerProvider {
    fn capability_id(&self) -> &'static str {
        "numerics.compute"
    }

    fn backend_id(&self) -> &'static str {
        "faer"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let n = params.req_usize("size")?;
        let mut a = DMatrix::zeros(n, n);
        let mut b_vec = Vec::with_capacity(n);
        let mut triplets = Vec::new();
        for i in 0..n {
            a[(i, i)] = 4.0;
            triplets.push((i, i, 4.0));
            if i + 1 < n {
                a[(i, i + 1)] = -1.0;
                a[(i + 1, i)] = -1.0;
                triplets.push((i, i + 1, -1.0));
                triplets.push((i + 1, i, -1.0));
            }
            b_vec.push((i + 1) as f64);
        }
        let rhs = DVector::from_vec(b_vec);
        let x_chol = a
            .solve_cholesky_faer(&rhs)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let x_lu = a
            .solve_lu_faer(&rhs)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let csr = NumCsrMatrix::from_triplets(n, n, &triplets)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let x_sparse = csr
            .cholesky_solve_faer(&rhs)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let ax = csr
            .mul_vec(&x_sparse)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let mut res_sq = 0.0;
        let mut max_diff = 0.0_f64;
        for i in 0..n {
            let r = ax.data[i] - rhs.data[i];
            res_sq += r * r;
            max_diff = max_diff
                .max((x_chol.data[i] - x_sparse.data[i]).abs())
                .max((x_lu.data[i] - x_sparse.data[i]).abs());
        }

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("dim".into(), n as f64);
        out.metrics.insert("sparse_residual_l2".into(), res_sq.sqrt());
        out.metrics.insert("dense_sparse_max_diff".into(), max_diff);
        out.details
            .insert("solvers".into(), "faer::{cholesky,lu,sparse_llt}".into());
        Ok(out)
    }
}

pub struct RustfftProvider {
    contract: CapabilityContract,
}

impl RustfftProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "numerics.compute",
            "rustfft",
            &["fft_roundtrip"],
            vec![ContractParameter::uint_clamped(
                "size",
                "Complex FFT length (clamped to 2..=16384)",
                96,
                2,
                16_384,
            )],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("fft_len", "f64", "Executed FFT length"),
                    OutputFieldSpec::new(
                        "roundtrip_max_err",
                        "f64",
                        "Max forward+inverse complex roundtrip error",
                    ),
                    OutputFieldSpec::new("peak_bin", "f64", "Dominant positive frequency bin"),
                ],
                vec![OutputFieldSpec::new("plan", "string", "rustfft::FftPlan")],
                false,
            ),
            &["reject_unknown_keys", "reject_wrong_types"],
        );
        Self { contract }
    }
}

impl Default for RustfftProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for RustfftProvider {
    fn capability_id(&self) -> &'static str {
        "numerics.compute"
    }

    fn backend_id(&self) -> &'static str {
        "rustfft"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let n = params.req_usize("size")?;
        let plan = FftPlan::new(n).map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let input: Vec<NumComplex> = (0..n)
            .map(|k| {
                let t = TAU * 3.0 * (k as f64) / (n as f64);
                NumComplex::new(t.cos() + 0.5 * (2.0 * t).sin(), 0.0)
            })
            .collect();
        let spectrum = plan
            .forward(&input)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let recovered = plan
            .inverse(&spectrum)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let max_err = input
            .iter()
            .zip(&recovered)
            .map(|(a, b)| ((a.re - b.re).powi(2) + (a.im - b.im).powi(2)).sqrt())
            .fold(0.0_f64, f64::max);
        let peak_bin = spectrum
            .iter()
            .take(n / 2 + 1)
            .enumerate()
            .max_by(|(_, a), (_, b)| a.norm().total_cmp(&b.norm()))
            .map_or(0, |(idx, _)| idx);

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("fft_len".into(), n as f64);
        out.metrics.insert("roundtrip_max_err".into(), max_err);
        out.metrics.insert("peak_bin".into(), peak_bin as f64);
        out.details.insert("plan".into(), "rustfft::FftPlan".into());
        Ok(out)
    }
}

pub struct NedoFairingProvider {
    contract: CapabilityContract,
}

impl NedoFairingProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "numerics.compute",
            "nedo_fairing",
            &["mesh_fairing"],
            vec![
                ContractParameter::uint_clamped(
                    "size",
                    "Fairing grid side length (clamped to 4..=24)",
                    8,
                    4,
                    24,
                ),
                ContractParameter::uint_clamped(
                    "iters",
                    "Maximum solver iterations (clamped to 5..=300)",
                    60,
                    5,
                    300,
                ),
                ContractParameter::float_clamped(
                    "stiff_ratio",
                    "Anisotropic stiffness ratio (finite, clamped to 1.0..=1000.0)",
                    10.0,
                    1.0,
                    1000.0,
                ),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("initial_energy", "f64", "Initial fairing energy"),
                    OutputFieldSpec::new("nedo_energy", "f64", "Final NeDO fairing energy"),
                    OutputFieldSpec::new("cg_energy", "f64", "Final CG comparator energy"),
                    OutputFieldSpec::new("gd_energy", "f64", "Final GD comparator energy"),
                    OutputFieldSpec::new("nedo_grad_rms", "f64", "Final NeDO gradient RMS"),
                    OutputFieldSpec::new("cg_grad_rms", "f64", "Final CG gradient RMS"),
                ],
                vec![OutputFieldSpec::new(
                    "pilot",
                    "string",
                    "numerics::nedo::MeshFairingProblem",
                )],
                false,
            ),
            &[
                "reject_unknown_keys",
                "reject_wrong_types",
                "reject_non_finite_floats",
                "opt_in_narrow_domain_pilot",
            ],
        );
        Self { contract }
    }
}

impl Default for NedoFairingProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for NedoFairingProvider {
    fn capability_id(&self) -> &'static str {
        "numerics.compute"
    }

    fn backend_id(&self) -> &'static str {
        "nedo_fairing"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let grid = params.req_usize("size")?;
        let iters = params.req_usize("iters")?;
        let stiff_ratio = params.req_f64("stiff_ratio")? as f32;
        let prob = MeshFairingProblem::perturbed_patch(grid, grid, 1.0, 1.0, stiff_ratio)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let cmp = compare_fairing_solvers(&prob, iters, NedoConfig::default())
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics
            .insert("initial_energy".into(), f64::from(cmp.initial_energy));
        out.metrics
            .insert("nedo_energy".into(), f64::from(cmp.nedo_energy));
        out.metrics
            .insert("cg_energy".into(), f64::from(cmp.cg_energy));
        out.metrics
            .insert("gd_energy".into(), f64::from(cmp.gd_energy));
        out.metrics
            .insert("nedo_grad_rms".into(), f64::from(cmp.nedo_grad_rms));
        out.metrics
            .insert("cg_grad_rms".into(), f64::from(cmp.cg_grad_rms));
        out.details
            .insert("pilot".into(), "numerics::nedo::MeshFairingProblem".into());
        Ok(out)
    }
}
