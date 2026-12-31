//! `geometry.mesh_ops` providers (`spatial_tree`, `robust`, `meshopt`).

use adaptive_geom::optimize::{
    analyze_acmr, build_meshlets, optimize_mesh_pipeline, simplify_qem,
};
use adaptive_geom::{ParametricSolidKind, SourceMesh};
use agent_api::{
    AgentError, CapabilityContract, CapabilityOutcome, CapabilityProvider, OutputFieldSpec,
    OutputShapeSpec, ProviderRegistry, ValidatedParams,
};
use mesh_kernel::predicates::{
    incircle, insphere, orient2d, orient3d, point_in_tetrahedron,
};
use mesh_kernel::spatial::{RayCulling, SpatialMeshQuery};
use mesh_kernel::vec3::Vec3 as MkVec3;

use super::contract_from_registry;

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(MeshQueryProvider::new()))
        .expect("register geometry.mesh_ops/spatial_tree");
    reg.register(Box::new(RobustPredicatesProvider::new()))
        .expect("register geometry.mesh_ops/robust");
    reg.register(Box::new(MeshoptProvider::new()))
        .expect("register geometry.mesh_ops/meshopt");
}

pub struct MeshQueryProvider {
    contract: CapabilityContract,
}

impl MeshQueryProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "geometry.mesh_ops",
            "spatial_tree",
            &["spatial_query"],
            vec![],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("triangle_count", "f64", "Indexed BVH triangle count"),
                    OutputFieldSpec::new("proj_distance", "f64", "Point projection distance"),
                    OutputFieldSpec::new("ray_hit", "f64", "1.0 if ray intersected mesh"),
                    OutputFieldSpec::new("ray_toi", "f64", "Ray time-of-impact or -1.0"),
                    OutputFieldSpec::new("contact_found", "f64", "1.0 if sphere contact found"),
                ],
                vec![OutputFieldSpec::new(
                    "engine",
                    "string",
                    "mesh_kernel::spatial::SpatialMeshQuery",
                )],
                false,
            ),
            &["reject_unknown_keys"],
        );
        Self { contract }
    }
}

impl Default for MeshQueryProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for MeshQueryProvider {
    fn capability_id(&self) -> &'static str {
        "geometry.mesh_ops"
    }

    fn backend_id(&self) -> &'static str {
        "spatial_tree"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, _params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let src = SourceMesh::parametric_solid(
            ParametricSolidKind::ChamferedBlock,
            [0.4, 0.3, 0.2],
            0.02,
            4,
        )
        .map_err(AgentError::ValidationFailed)?;
        let tris: Vec<[u32; 3]> = src.indices.clone();
        let query = SpatialMeshQuery::from_triangles_f32(&src.positions, &tris, false)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let proj = query.project_point(MkVec3::new(0.8, 0.0, 0.0), false);
        let ray_hit = query.cast_ray(
            MkVec3::new(2.0, 0.0, 0.0),
            MkVec3::new(-1.0, 0.0, 0.0),
            10.0,
            false,
            RayCulling::TwoSided,
        );
        let contact = query.contact_with_sphere(MkVec3::new(0.2, 0.0, 0.0), 0.12, 0.5);

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics
            .insert("triangle_count".into(), query.triangle_count() as f64);
        out.metrics.insert("proj_distance".into(), proj.distance);
        out.metrics.insert(
            "ray_hit".into(),
            if ray_hit.is_some() { 1.0 } else { 0.0 },
        );
        out.metrics
            .insert("ray_toi".into(), ray_hit.map_or(-1.0, |h| h.time_of_impact));
        out.metrics.insert(
            "contact_found".into(),
            if contact.is_some() { 1.0 } else { 0.0 },
        );
        out.details
            .insert("engine".into(), "mesh_kernel::spatial::SpatialMeshQuery".into());
        Ok(out)
    }
}

pub struct RobustPredicatesProvider {
    contract: CapabilityContract,
}

impl RobustPredicatesProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "geometry.mesh_ops",
            "robust",
            &["exact_predicates"],
            vec![],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("orient2d", "f64", "Shewchuk orient2d sign"),
                    OutputFieldSpec::new("orient3d", "f64", "Shewchuk orient3d sign"),
                    OutputFieldSpec::new("incircle", "f64", "Shewchuk incircle sign"),
                    OutputFieldSpec::new("insphere", "f64", "Shewchuk insphere sign"),
                    OutputFieldSpec::new("point_in_tet", "f64", "Exact point-in-tet sign"),
                ],
                vec![OutputFieldSpec::new("engine", "string", "robust::Shewchuk")],
                false,
            ),
            &["reject_unknown_keys"],
        );
        Self { contract }
    }
}

impl Default for RobustPredicatesProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for RobustPredicatesProvider {
    fn capability_id(&self) -> &'static str {
        "geometry.mesh_ops"
    }

    fn backend_id(&self) -> &'static str {
        "robust"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, _params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let o2 = orient2d([0.0, 0.0], [1.0, 0.0], [0.0, 1.0])
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let o3 = orient3d(
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        )
        .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let ic = incircle([0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [0.25, 0.25])
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let is = insphere(
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.1, 0.1, 0.1],
        )
        .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let pit = point_in_tetrahedron(
            [0.1, 0.1, 0.1],
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        )
        .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("orient2d".into(), f64::from(o2));
        out.metrics.insert("orient3d".into(), f64::from(o3));
        out.metrics.insert("incircle".into(), f64::from(ic));
        out.metrics.insert("insphere".into(), f64::from(is));
        out.metrics.insert("point_in_tet".into(), f64::from(pit));
        out.details.insert("engine".into(), "robust::Shewchuk".into());
        Ok(out)
    }
}

pub struct MeshoptProvider {
    contract: CapabilityContract,
}

impl MeshoptProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "geometry.mesh_ops",
            "meshopt",
            &["optimize_simplify_meshlets"],
            vec![],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("source_tris", "f64", "Input triangle count"),
                    OutputFieldSpec::new("acmr_before", "f64", "ACMR before optimization"),
                    OutputFieldSpec::new("acmr_after", "f64", "ACMR after optimization"),
                    OutputFieldSpec::new("simplified_tris", "f64", "QEM simplified triangle count"),
                    OutputFieldSpec::new("simplify_rel_err", "f64", "QEM relative error"),
                    OutputFieldSpec::new("meshlet_count", "f64", "Generated meshlet count"),
                ],
                vec![OutputFieldSpec::new("engine", "string", "meshopt 0.7.0")],
                false,
            ),
            &["reject_unknown_keys"],
        );
        Self { contract }
    }
}

impl Default for MeshoptProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for MeshoptProvider {
    fn capability_id(&self) -> &'static str {
        "geometry.mesh_ops"
    }

    fn backend_id(&self) -> &'static str {
        "meshopt"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, _params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let src = SourceMesh::parametric_solid(
            ParametricSolidKind::FilletedBracket,
            [0.24, 0.14, 0.08],
            0.012,
            8,
        )
        .map_err(AgentError::ValidationFailed)?;
        let tris: Vec<[u32; 3]> = src.indices.clone();
        let before = analyze_acmr(&tris, src.positions.len());
        let (opt_pos, _opt_norm, _opt_col, opt_tris) =
            optimize_mesh_pipeline(&src.positions, &src.normals, &src.colors, &tris);
        let after = analyze_acmr(&opt_tris, opt_pos.len());
        let target_tris = (opt_tris.len() / 2).max(4);
        let simplified = simplify_qem(&opt_pos, &opt_tris, target_tris, 0.05, true);
        let meshlets = build_meshlets(&opt_pos, &opt_tris, 64, 124, 0.5);

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("source_tris".into(), tris.len() as f64);
        out.metrics
            .insert("acmr_before".into(), f64::from(before.acmr));
        out.metrics
            .insert("acmr_after".into(), f64::from(after.acmr));
        out.metrics
            .insert("simplified_tris".into(), simplified.indices.len() as f64);
        out.metrics.insert(
            "simplify_rel_err".into(),
            f64::from(simplified.relative_error),
        );
        out.metrics
            .insert("meshlet_count".into(), meshlets.descriptors.len() as f64);
        out.details.insert("engine".into(), "meshopt 0.7.0".into());
        Ok(out)
    }
}
