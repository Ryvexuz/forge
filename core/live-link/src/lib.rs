//! Cross-mode Live Link document preserving physical properties CAD -> FEM -> Game (Node 5.2).

pub mod audio_out;
pub mod curve;
pub mod groundwork;
pub mod jitter_buffer;
pub mod land;
pub mod level;
pub mod level_document;
pub mod profile;
pub mod relief;
pub mod round_trip;
pub mod studio_bridges;
pub mod units;
pub mod water;

pub use audio_out::WinmmAudioOut;
pub use units::{LengthUnit, OriginConvention, SpatialFrame, UpAxis};

pub use level::{
    LEVEL_HEADER, LevelBiome, LevelEntity, LevelEntityKind, LevelError, PlayableLevel,
    SculptStamp, TerrainHeightfield,
};
pub use studio_bridges::{
    EdlClipSpec, GlbImportReport, GlbMeshData, StepBrepSummary, count_step_advanced_faces,
    export_binary_stl_bytes, export_dem_contour_svg, export_edl_text, export_glb_bytes,
    export_glb_textured_bytes, export_parametric_gcode, export_parametric_step_ap214,
    export_pcb_excellon_drl, export_pcb_gerber_rs274x, generate_synthetic_dem_ascii,
    import_glb_mesh_bytes, import_glb_mesh_with_report, step_brep_summary,
};
pub use round_trip::{
    DocumentDiff, PartDiff, PartDiffKind, PartRoundTripEntry, PartRoundTripStatus,
    RoundTripReport, SAFETY_FACTOR_REL_TOL, diff_part_maps,
};
pub use profile::{
    BeamStudy, PartProfile, ProfileMassProperties, SectionProperties, cantilever_beam_fem,
};

use std::collections::BTreeMap;
use std::fmt;

use asset_db::{AssetDb, AssetId, AssetKind, AssetRecord, AssetRevision, SubscriberId};

#[derive(Debug, Clone, PartialEq)]
pub struct MaterialSpec {
    pub name: String,
    pub density_kg_m3: f64,
    pub youngs_modulus_pa: f64,
    pub poisson_ratio: f64,
    pub yield_strength_pa: f64,
    pub friction_coeff: f64,
    pub restitution_coeff: f64,
}

impl MaterialSpec {
    pub fn structural_steel() -> Self {
        Self {
            name: "ASTM-A36-Steel".to_string(),
            density_kg_m3: 7850.0,
            youngs_modulus_pa: 200e9,
            poisson_ratio: 0.30,
            yield_strength_pa: 250e6,
            friction_coeff: 0.42,
            restitution_coeff: 0.25,
        }
    }

    pub fn aluminum_6061() -> Self {
        Self {
            name: "Al-6061-T6".to_string(),
            density_kg_m3: 2700.0,
            youngs_modulus_pa: 68.9e9,
            poisson_ratio: 0.33,
            yield_strength_pa: 276e6,
            friction_coeff: 0.35,
            restitution_coeff: 0.30,
        }
    }

    pub fn validate(&self) -> Result<(), LiveLinkError> {
        if !self.density_kg_m3.is_finite() || self.density_kg_m3 <= 0.0 {
            return Err(LiveLinkError::InvalidPhysics("density must be positive finite".into()));
        }
        if !self.youngs_modulus_pa.is_finite() || self.youngs_modulus_pa <= 0.0 {
            return Err(LiveLinkError::InvalidPhysics("youngs_modulus must be positive finite".into()));
        }
        if !self.poisson_ratio.is_finite() || self.poisson_ratio <= -1.0 || self.poisson_ratio >= 0.5 {
            return Err(LiveLinkError::InvalidPhysics("poisson_ratio out of (-1, 0.5)".into()));
        }
        if !self.yield_strength_pa.is_finite() || self.yield_strength_pa <= 0.0 {
            return Err(LiveLinkError::InvalidPhysics("yield_strength must be positive".into()));
        }
        if !self.friction_coeff.is_finite() || self.friction_coeff < 0.0 {
            return Err(LiveLinkError::InvalidPhysics("friction_coeff must be >= 0".into()));
        }
        if !self.restitution_coeff.is_finite() || !(0.0..=1.0).contains(&self.restitution_coeff) {
            return Err(LiveLinkError::InvalidPhysics("restitution_coeff must be in [0, 1]".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PhysicalProperties {
    pub unit: LengthUnit,
    pub up_axis: UpAxis,
    pub mass_kg: f64,
    pub center_of_mass: [f64; 3],
    pub inertia_diag: [f64; 3],
    /// Off-diagonal products of inertia `[I_xy, I_xz, I_yz]` in `kg * m^2`.
    pub inertia_off_diag: [f64; 3],
    pub volume_m3: f64,
    pub material: MaterialSpec,
}

impl PhysicalProperties {
    /// Full symmetric 3x3 inertia tensor in `kg * m^2` about `center_of_mass`.
    pub const fn inertia_tensor(&self) -> [[f64; 3]; 3] {
        let [ixx, iyy, izz] = self.inertia_diag;
        let [ixy, ixz, iyz] = self.inertia_off_diag;
        [
            [ixx, ixy, ixz],
            [ixy, iyy, iyz],
            [ixz, iyz, izz],
        ]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FemAnalysisPayload {
    pub max_von_mises_pa: f64,
    /// Undefined at zero equivalent stress.
    pub safety_factor: Option<f64>,
    pub max_displacement_m: f64,
    /// None when no modal reference is available for this case.
    pub natural_freq_hz: Option<f64>,
}

impl FemAnalysisPayload {
    pub fn validate(&self) -> Result<(), LiveLinkError> {
        if !self.max_von_mises_pa.is_finite() || self.max_von_mises_pa < 0.0
            || self.safety_factor.is_some() != (self.max_von_mises_pa > 0.0)
            || self.safety_factor.is_some_and(|sf| !sf.is_finite() || sf <= 0.0)
            || !self.max_displacement_m.is_finite() || self.max_displacement_m < 0.0
            || self.natural_freq_hz.is_some_and(|hz| !hz.is_finite() || hz <= 0.0)
        {
            return Err(LiveLinkError::InvalidPhysics("invalid FEM payload".into()));
        }
        Ok(())
    }
}

/// Only a declared rectangular solid is supported by the box solver and bound body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartGeometry {
    RectangularBox,
    /// Legacy dimension-only previews, with no verified topology.
    BoundsProxy,
    /// Keep the CAD export, but never substitute its bounds for its shape.
    UnsupportedBrep,
    /// A validated `profile::PartProfile` extrusion (L bracket, hollow tube).
    /// Mass properties come from the section; the rigid-body collider is the
    /// axis-aligned bounds. Boxes keep `RectangularBox`.
    ExtrudedProfile,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PhysicalAssetRecord {
    pub part_id: String,
    pub revision: u64,
    /// Revision which supplied the dimensions and material for the current analysis.
    pub geometry_revision: u64,
    pub simulation_owned: bool,
    pub asset_id: AssetId,
    pub source: AssetRevision,
    pub geometry: PartGeometry,
    /// Pin the attached result as well as the CAD input. Payload bytes are shared.
    pub fem_asset: Option<AssetRecord>,
    pub mesh_vertices: usize,
    pub mesh_triangles: usize,
    pub source_frame: SpatialFrame,
    pub dimensions_m: [f64; 3],
    /// Bounds estimates only for preview and unsupported shapes.
    pub phys: PhysicalProperties,
    pub fem: Option<FemAnalysisPayload>,
}

impl PhysicalAssetRecord {
    /// Common provenance for the STEP export, analysis record and solver JSON.
    pub fn source_metadata(&self) -> BTreeMap<String, String> {
        let mut meta = self.source.metadata.clone();
        meta.insert("source_asset".into(), self.asset_id.0.to_string());
        meta.insert("source_version".into(), self.source.version.to_string());
        meta.insert("source_sha256".into(), self.source.payload_sha256.clone());
        meta.insert("source_manifest_sha256".into(), self.source.manifest_sha256.clone());
        meta
    }
}

/// A physical body with the exact source and attached analysis used to construct it.
#[derive(Debug, Clone, PartialEq)]
pub struct BoundGameBody {
    pub part: PhysicalAssetRecord,
    pub frame: SpatialFrame,
    pub desc: GameRigidBodyDesc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GameRigidBodyDesc {
    pub part_id: String,
    pub source_asset: AssetId,
    pub unit: LengthUnit,
    pub up_axis: UpAxis,
    pub mass_kg: f64,
    pub center_of_mass: [f64; 3],
    pub half_extents_m: [f64; 3],
    pub inertia_diag: [f64; 3],
    pub inertia_off_diag: [f64; 3],
    pub friction_coeff: f64,
    pub restitution_coeff: f64,
    pub yield_strength_pa: f64,
    pub fem_safety_factor: Option<f64>,
    pub mesh_triangles: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveLinkError {
    EmptyPartId,
    InvalidPhysics(String),
    NotFound(String),
    NoActiveTransaction,
}

impl fmt::Display for LiveLinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPartId => write!(f, "part_id must not be empty"),
            Self::InvalidPhysics(m) => write!(f, "invalid physical parameter: {m}"),
            Self::NotFound(p) => write!(f, "live part not found: {p}"),
            Self::NoActiveTransaction => write!(f, "no active live-link transaction"),
        }
    }
}

impl std::error::Error for LiveLinkError {}

#[derive(Default)]
pub struct LiveDocument {
    pub db: AssetDb,
    parts: BTreeMap<String, PhysicalAssetRecord>,
    staged: bool,
    tx_stack: Vec<(AssetDb, BTreeMap<String, PhysicalAssetRecord>)>,
}

impl LiveDocument {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&mut self, name: impl Into<String>, kind_filter: Option<AssetKind>) -> SubscriberId {
        self.db.subscribe(name, kind_filter)
    }

    pub fn begin_transaction(&mut self) {
        self.tx_stack.push((self.db.clone(), self.parts.clone()));
    }

    pub fn commit_transaction(&mut self) -> Result<(), LiveLinkError> {
        if self.tx_stack.pop().is_none() {
            return Err(LiveLinkError::NoActiveTransaction);
        }
        Ok(())
    }

    pub fn rollback_transaction(&mut self) -> Result<(), LiveLinkError> {
        let prev = self
            .tx_stack
            .pop()
            .ok_or(LiveLinkError::NoActiveTransaction)?;
        (self.db, self.parts) = prev;
        Ok(())
    }

    /// Stage a publication with independent queues, edges and allocation state.
    /// Asset payloads are shared. Only the successful candidate becomes visible.
    pub fn stage_update<R, E>(
        &mut self,
        update: impl FnOnce(&mut Self) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut staged = Self {
            db: self.db.clone(),
            parts: self.parts.clone(),
            staged: true,
            tx_stack: Vec::new(),
        };
        let result = update(&mut staged)?;
        (self.db, self.parts) = (staged.db, staged.parts);
        Ok(result)
    }

    pub fn in_transaction(&self) -> bool {
        self.staged || !self.tx_stack.is_empty()
    }

    /// Publishes a CAD part whose `dimensions` are already in canonical `Meters`, `YUp`, `Centered`.
    pub fn publish_cad_part(
        &mut self,
        part_id: impl Into<String>,
        dimensions_m: [f64; 3],
        material: MaterialSpec,
        mesh_vertices: usize,
        mesh_triangles: usize,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        self.publish_cad_part_in_frame(
            part_id,
            dimensions_m,
            SpatialFrame::rigid_body(),
            material,
            mesh_vertices,
            mesh_triangles,
        )
    }

    /// Publishes a CAD part with explicit `source_frame` (e.g., `SpatialFrame::cad_brep()` for
    /// `brep-kernel` `mm`, `ZUp`, `[0..L]`), converting dimensions and physical properties into
    /// canonical `Meters`, `YUp`, `Centered`.
    pub fn publish_cad_part_in_frame(
        &mut self,
        part_id: impl Into<String>,
        dimensions: [f64; 3],
        source_frame: SpatialFrame,
        material: MaterialSpec,
        mesh_vertices: usize,
        mesh_triangles: usize,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        // Dimension-only publishers declare an analytic box. More complex preview
        // meshes have no physical topology contract and are legacy proxies only.
        let geometry = if (mesh_vertices, mesh_triangles) == (8, 12) {
            PartGeometry::RectangularBox
        } else {
            PartGeometry::BoundsProxy
        };
        self.publish_part(part_id.into(), dimensions, source_frame, material,
            (mesh_vertices, mesh_triangles), geometry, None, false)
    }

    /// The B-rep producer declares the model it built. Shape is not inferred from
    /// a bounding box, part name or triangle counts.
    pub fn publish_brep(
        &mut self,
        part_id: &str,
        dims_mm: [f64; 3],
        material: MaterialSpec,
        mesh: (usize, usize),
        geometry: PartGeometry,
        step: &[u8],
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        if step.is_empty() || geometry == PartGeometry::BoundsProxy
            || geometry == PartGeometry::ExtrudedProfile
            || (geometry == PartGeometry::RectangularBox && mesh != (8, 12))
        {
            return Err(LiveLinkError::InvalidPhysics("invalid B-rep descriptor".into()));
        }
        self.publish_part(part_id.into(), dims_mm, SpatialFrame::cad_brep(), material, mesh,
            geometry, Some(asset_db::sha256_hex(step)), false)
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_part(
        &mut self,
        pid: String,
        dimensions: [f64; 3],
        source_frame: SpatialFrame,
        material: MaterialSpec,
        (mesh_vertices, mesh_triangles): (usize, usize),
        geometry: PartGeometry,
        step_sha256: Option<String>,
        simulation_owned: bool,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        if pid.trim().is_empty() {
            return Err(LiveLinkError::EmptyPartId);
        }
        material.validate()?;
        if material.name.trim().is_empty() || mesh_vertices == 0 || mesh_triangles == 0 {
            return Err(LiveLinkError::InvalidPhysics("missing physical description".into()));
        }
        let uri = format!("live://cad/{pid}");
        if let Some(old) = self.parts.get(&pid) {
            self.verified_part(&pid)?;
            if old.simulation_owned != simulation_owned {
                return Err(LiveLinkError::InvalidPhysics("CAD and simulation ownership conflict".into()));
            }
        } else if self.db.get_by_uri(&uri).is_some() {
            return Err(LiveLinkError::InvalidPhysics("CAD source URI already occupied".into()));
        }

        let dimensions_m = source_frame.convert_dimensions(SpatialFrame::rigid_body(), dimensions)?;
        let [lx, ly, lz] = dimensions_m;
        let volume_m3 = lx * ly * lz;
        let mass_kg = volume_m3 * material.density_kg_m3;
        let inertia_diag = [
            (mass_kg / 12.0) * (ly * ly + lz * lz),
            (mass_kg / 12.0) * (lx * lx + lz * lz),
            (mass_kg / 12.0) * (lx * lx + ly * ly),
        ];

        if ![volume_m3, mass_kg, inertia_diag[0], inertia_diag[1], inertia_diag[2]]
            .iter().all(|v| v.is_finite() && *v > 0.0)
        {
            return Err(LiveLinkError::InvalidPhysics("invalid box mass or inertia".into()));
        }
        let rev = self.next_geometry_revision(&pid);
        let mut meta = BTreeMap::new();
        let model = match geometry {
            PartGeometry::RectangularBox => "rectangular_box",
            PartGeometry::BoundsProxy => "bounds_proxy",
            PartGeometry::UnsupportedBrep => "unsupported_brep",
            PartGeometry::ExtrudedProfile => "extruded_profile",
        };
        meta.insert("geometry".into(), model.into());
        meta.insert("physics_model".into(), if geometry == PartGeometry::RectangularBox {
            "solid_box".into()
        } else {
            "bounds_only".into()
        });
        meta.insert("simulation_owned".into(), simulation_owned.to_string());
        meta.insert("mesh_vertices".into(), mesh_vertices.to_string());
        meta.insert("mesh_triangles".into(), mesh_triangles.to_string());
        meta.insert("origin".into(), "Centered".into());
        meta.insert("source_origin".into(), format!("{:?}", source_frame.origin));
        meta.insert("friction_coeff".into(), material.friction_coeff.to_string());
        meta.insert("restitution_coeff".into(), material.restitution_coeff.to_string());
        if let Some(hash) = step_sha256 {
            meta.insert("step_sha256".into(), hash);
        }
        meta.insert("material".into(), material.name.clone());
        meta.insert("mass_kg".into(), mass_kg.to_string());
        meta.insert("geometry_revision".into(), rev.to_string());
        meta.insert("youngs_modulus_pa".into(), material.youngs_modulus_pa.to_string());
        meta.insert("density_kg_m3".into(), material.density_kg_m3.to_string());
        meta.insert("poisson_ratio".into(), material.poisson_ratio.to_string());
        meta.insert("yield_strength_pa".into(), material.yield_strength_pa.to_string());
        meta.insert("unit".into(), LengthUnit::Meters.as_str().into());
        meta.insert("up_axis".into(), UpAxis::YUp.as_str().into());
        meta.insert("source_unit".into(), source_frame.unit.as_str().into());
        meta.insert("source_up_axis".into(), source_frame.up_axis.as_str().into());
        let payload = format!(
            "part={pid};dims_m={lx},{ly},{lz};mass={mass_kg};mat={};unit=m;up=Y;E_pa={};nu={};rho={};yield_pa={};friction={};restitution={};geometry={model};revision={rev}",
            material.name, material.youngs_modulus_pa, material.poisson_ratio,
            material.density_kg_m3, material.yield_strength_pa,
            material.friction_coeff, material.restitution_coeff
        )
        .into_bytes();
        let asset_id = self.db.upsert(uri, AssetKind::BrepPart, payload, meta);

        let rec = PhysicalAssetRecord {
            part_id: pid.clone(),
            revision: rev,
            geometry_revision: rev,
            simulation_owned,
            source: self.db.source_revision(asset_id)
                .map_err(|e| LiveLinkError::InvalidPhysics(e.to_string()))?,
            geometry,
            fem_asset: None,
            asset_id,
            mesh_vertices,
            mesh_triangles,
            source_frame,
            dimensions_m,
            phys: PhysicalProperties {
                unit: LengthUnit::Meters,
                up_axis: UpAxis::YUp,
                mass_kg,
                center_of_mass: [0.0, 0.0, 0.0],
                inertia_diag,
                inertia_off_diag: [0.0, 0.0, 0.0],
                volume_m3,
                material,
            },
            fem: None,
        };
        self.parts.insert(pid, rec.clone());
        Ok(rec)
    }

    /// Create or refresh a simulation-owned box without replacing a CAD part.
    pub fn publish_simulation_box(
        &mut self,
        part_id: &str,
        dimensions_m: [f64; 3],
        material: MaterialSpec,
        mesh_vertices: usize,
        mesh_triangles: usize,
    ) -> Result<(), LiveLinkError> {
        if self.parts.get(part_id).is_some_and(|part| !part.simulation_owned) {
            return Err(LiveLinkError::InvalidPhysics("part is owned by CAD".into()));
        }
        self.publish_part(
            part_id.into(), dimensions_m, SpatialFrame::fem_meters_yup(), material,
            (mesh_vertices, mesh_triangles), PartGeometry::RectangularBox, None, true,
        )?;
        Ok(())
    }

    pub fn attach_fem_result(
        &mut self,
        part_id: &str,
        fem: FemAnalysisPayload,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        self.attach_fem_study(part_id, fem, "unspecified", "unspecified")
    }

    pub fn attach_fem_study(
        &mut self,
        part_id: &str,
        fem: FemAnalysisPayload,
        load_case: &str,
        modal_model: &str,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        // Legacy input is unversioned, so it cannot supersede an edit or a solve.
        let part = self.verified_part(part_id)?.clone();
        if part.revision != 1 || part.geometry == PartGeometry::UnsupportedBrep {
            return Err(LiveLinkError::InvalidPhysics("expected a pinned FEM input".into()));
        }
        self.attach_verified(part, fem, load_case, modal_model)
    }

    pub fn verified_part(&self, part_id: &str) -> Result<&PhysicalAssetRecord, LiveLinkError> {
        let rec = self.parts.get(part_id)
            .ok_or_else(|| LiveLinkError::NotFound(part_id.into()))?;
        let current = self.db.source_revision(rec.asset_id)
            .map_err(|e| LiveLinkError::InvalidPhysics(e.to_string()))?;
        if current != rec.source {
            return Err(LiveLinkError::InvalidPhysics("stale CAD source".into()));
        }
        if let Some(result) = &rec.fem_asset
            && (self.db.get(result.id) != Some(result)
                || self.db.dependencies(result.id) != [rec.asset_id])
        {
            return Err(LiveLinkError::InvalidPhysics("stale FEM result".into()));
        }
        Ok(rec)
    }

    /// A delayed result must target exactly the study input, including the prior
    /// analysis revision. A later solve on the same geometry also supersedes it.
    pub fn attach_fem_study_at(
        &mut self,
        expected: &PhysicalAssetRecord,
        fem: FemAnalysisPayload,
        load_case: &str,
        modal_model: &str,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        let part = self.verified_part(&expected.part_id)?;
        if part != expected || part.geometry != PartGeometry::RectangularBox {
            return Err(LiveLinkError::InvalidPhysics("stale or unsupported FEM input".into()));
        }
        self.attach_verified(part.clone(), fem, load_case, modal_model)
    }

    fn attach_verified(
        &mut self,
        mut rec: PhysicalAssetRecord,
        fem: FemAnalysisPayload,
        load_case: &str,
        modal_model: &str,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        fem.validate()?;
        if fem.safety_factor.is_some_and(|sf| {
            let expected = rec.phys.material.yield_strength_pa / fem.max_von_mises_pa;
            !expected.is_finite() || (sf - expected).abs() > expected * 1e-10
        }) {
            return Err(LiveLinkError::InvalidPhysics("FEM safety factor disagrees with material".into()));
        }
        let part_id = &rec.part_id;
        let fem_uri = format!("live://fem/{part_id}");
        if let Some(old) = self.db.get_by_uri(&fem_uri)
            && (old.metadata.get("source_asset") != Some(&rec.asset_id.0.to_string())
                || self.db.dependencies(old.id) != [rec.asset_id])
        {
            return Err(LiveLinkError::InvalidPhysics("conflicting FEM source".into()));
        }
        rec.revision += 1;
        rec.fem = Some(fem.clone());
        let mut meta = rec.source_metadata();
        meta.insert("origin".into(), "CornerMin".into());
        let sf = fem.safety_factor.map_or_else(|| "null".into(), |v| v.to_string());
        let hz = fem.natural_freq_hz.map_or_else(|| "null".into(), |v| v.to_string());
        meta.insert("safety_factor".into(), sf.clone());
        meta.insert("geometry_revision".into(), rec.geometry_revision.to_string());
        meta.insert("part_revision".into(), rec.revision.to_string());
        meta.insert("load_case".into(), load_case.into());
        meta.insert("modal_model".into(), modal_model.into());
        let payload = format!(
            "part={part_id};vm={};sf={sf};disp={};hz={hz};geometry_revision={};part_revision={}",
            fem.max_von_mises_pa, fem.max_displacement_m, rec.geometry_revision, rec.revision
        )
        .into_bytes();
        let fem_asset = self.db.upsert(fem_uri, AssetKind::Generic, payload, meta);
        self.db.add_dependency(fem_asset, rec.asset_id)
            .map_err(|e| LiveLinkError::InvalidPhysics(e.to_string()))?;
        rec.fem_asset = Some(self.db.get(fem_asset).expect("just published").clone());
        self.parts.insert(rec.part_id.clone(), rec.clone());
        Ok(rec)
    }

    pub fn spawn_game_body(&self, part_id: &str) -> Result<GameRigidBodyDesc, LiveLinkError> {
        let rec = self.verified_part(part_id)?;
        if rec.geometry == PartGeometry::UnsupportedBrep {
            return Err(LiveLinkError::InvalidPhysics("unsupported rigid body shape".into()));
        }
        Ok(GameRigidBodyDesc {
            part_id: rec.part_id.clone(),
            source_asset: rec.asset_id,
            unit: rec.phys.unit,
            up_axis: rec.phys.up_axis,
            mass_kg: rec.phys.mass_kg,
            center_of_mass: rec.phys.center_of_mass,
            half_extents_m: [
                rec.dimensions_m[0] * 0.5,
                rec.dimensions_m[1] * 0.5,
                rec.dimensions_m[2] * 0.5,
            ],
            inertia_diag: rec.phys.inertia_diag,
            inertia_off_diag: rec.phys.inertia_off_diag,
            friction_coeff: rec.phys.material.friction_coeff,
            restitution_coeff: rec.phys.material.restitution_coeff,
            yield_strength_pa: rec.phys.material.yield_strength_pa,
            fem_safety_factor: rec.fem.as_ref().and_then(|f| f.safety_factor),
            mesh_triangles: rec.mesh_triangles,
        })
    }

    pub fn spawn_bound_game_body(&self, part_id: &str) -> Result<BoundGameBody, LiveLinkError> {
        let desc = self.spawn_game_body(part_id)?;
        let part = &self.parts[part_id];
        if !matches!(part.geometry, PartGeometry::RectangularBox | PartGeometry::ExtrudedProfile) {
            return Err(LiveLinkError::InvalidPhysics("body requires a rectangular solid".into()));
        }
        Ok(BoundGameBody { part: part.clone(), frame: SpatialFrame::rigid_body(), desc })
    }

    pub fn validate_game_body(&self, body: &BoundGameBody) -> Result<(), LiveLinkError> {
        if &self.spawn_bound_game_body(&body.part.part_id)? != body {
            return Err(LiveLinkError::InvalidPhysics("stale or mismatched game body".into()));
        }
        Ok(())
    }

    pub fn get_part(&self, part_id: &str) -> Option<&PhysicalAssetRecord> {
        self.parts.get(part_id)
    }

    /// The `geometry_revision` the next CAD publication of `part_id` will carry.
    /// Exporters stamp it into derived files before publishing, then confirm it.
    pub fn next_geometry_revision(&self, part_id: &str) -> u64 {
        self.parts.get(part_id).map_or(1, |r| r.revision + 1)
    }

    pub fn part_count(&self) -> usize {
        self.parts.len()
    }
}

/// One committed multi-profile revision: the CAD source, its FEM study and the
/// versions a later sync must name to supersede it.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileSync {
    pub part: PhysicalAssetRecord,
    pub profile: PartProfile,
    pub load_kn: f64,
    pub study: BeamStudy,
    /// `AssetDb` version of `live://cad/<part>` after this sync.
    pub source_version: u64,
    /// SHA-256 of the CAD payload, also recorded as `source_sha256` on the FEM asset.
    pub source_sha256: String,
    /// `AssetDb` version of `live://fem/<part>` after this sync.
    pub fem_version: u64,
}

impl LiveDocument {
    /// Publish a profile revision and its cantilever study as one atomic update.
    ///
    /// `expected_source_version` is the CAD source version the caller last saw:
    /// `None` creates a new part, `Some(v)` supersedes exactly version `v`. Any
    /// rejection (stale version, invalid profile, material, `load_kn` or NaN)
    /// leaves the document, its assets and the previous revision unchanged.
    ///
    /// `PartProfile::Box` publishes through the v1 `publish_cad_part` path, so
    /// its record, payload and rigid body are those of a v1 box.
    pub fn sync_part_profile(
        &mut self,
        part_id: &str,
        expected_source_version: Option<u64>,
        profile: &PartProfile,
        material: MaterialSpec,
        load_kn: f64,
    ) -> Result<ProfileSync, LiveLinkError> {
        if self.in_transaction() {
            return Err(LiveLinkError::InvalidPhysics(
                "commit open transactions before a profile sync".into(),
            ));
        }
        // Solve first: a rejected study never reaches the staged document.
        let study = profile::cantilever_beam_fem(profile, &material, load_kn)?;
        let current = self.get_part(part_id).map(|p| p.source.version);
        if current != expected_source_version {
            return Err(LiveLinkError::InvalidPhysics(format!(
                "stale profile revision: expected source version {expected_source_version:?}, found {current:?}"
            )));
        }
        let profile = *profile;
        self.stage_update(|doc| {
            let part = if let PartProfile::Box { dims_m } = profile {
                let (v, t) = profile.mesh_counts();
                doc.publish_cad_part(part_id, dims_m, material, v, t)?
            } else {
                doc.publish_profile_part(part_id, &profile, material)?
            };
            let part = doc.attach_verified(
                part,
                study.payload.clone(),
                profile::PROFILE_LOAD_CASE,
                profile::PROFILE_MODAL_MODEL,
            )?;
            let fem = part
                .fem_asset
                .as_ref()
                .ok_or_else(|| LiveLinkError::InvalidPhysics("missing FEM asset".into()))?;
            Ok(ProfileSync {
                source_version: part.source.version,
                source_sha256: part.source.payload_sha256.clone(),
                fem_version: fem.version,
                part,
                profile,
                load_kn,
                study,
            })
        })
    }

    fn publish_profile_part(
        &mut self,
        pid: &str,
        profile: &PartProfile,
        material: MaterialSpec,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        if pid.trim().is_empty() {
            return Err(LiveLinkError::EmptyPartId);
        }
        profile.validate()?;
        material.validate()?;
        if material.name.trim().is_empty() || material.name.contains([';', '\n', '\r', '\0']) {
            return Err(LiveLinkError::InvalidPhysics(
                "missing physical description".into(),
            ));
        }
        let uri = format!("live://cad/{pid}");
        if let Some(old) = self.parts.get(pid) {
            self.verified_part(pid)?;
            if old.simulation_owned {
                return Err(LiveLinkError::InvalidPhysics(
                    "CAD and simulation ownership conflict".into(),
                ));
            }
        } else if self.db.get_by_uri(&uri).is_some() {
            return Err(LiveLinkError::InvalidPhysics(
                "CAD source URI already occupied".into(),
            ));
        }
        let mp = profile.mass_properties(&material);
        if ![
            mp.volume_m3,
            mp.mass_kg,
            mp.inertia_diag[0],
            mp.inertia_diag[1],
            mp.inertia_diag[2],
        ]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
        {
            return Err(LiveLinkError::InvalidPhysics(
                "invalid profile mass or inertia".into(),
            ));
        }
        let (mesh_vertices, mesh_triangles) = profile.mesh_counts();
        let dimensions_m = profile.bounds_m();
        let rev = self.next_geometry_revision(pid);
        let frame = SpatialFrame::rigid_body();
        let mut meta = BTreeMap::new();
        for (k, v) in [
            ("geometry", "extruded_profile".to_string()),
            ("physics_model", "extruded_section".into()),
            ("profile", profile.kind_name().into()),
            ("profile_schema", "1".into()),
            ("simulation_owned", "false".into()),
            ("mesh_vertices", mesh_vertices.to_string()),
            ("mesh_triangles", mesh_triangles.to_string()),
            ("origin", "Centered".into()),
            ("source_origin", format!("{:?}", frame.origin)),
            ("friction_coeff", material.friction_coeff.to_string()),
            ("restitution_coeff", material.restitution_coeff.to_string()),
            ("material", material.name.clone()),
            ("mass_kg", mp.mass_kg.to_string()),
            ("geometry_revision", rev.to_string()),
            ("youngs_modulus_pa", material.youngs_modulus_pa.to_string()),
            ("density_kg_m3", material.density_kg_m3.to_string()),
            ("poisson_ratio", material.poisson_ratio.to_string()),
            ("yield_strength_pa", material.yield_strength_pa.to_string()),
            ("unit", LengthUnit::Meters.as_str().into()),
            ("up_axis", UpAxis::YUp.as_str().into()),
            ("source_unit", frame.unit.as_str().into()),
            ("source_up_axis", frame.up_axis.as_str().into()),
        ] {
            meta.insert(k.to_string(), v);
        }
        let [lx, ly, lz] = dimensions_m;
        let payload = format!(
            "part={pid};{};dims_m={lx},{ly},{lz};mass={};mat={};unit=m;up=Y;E_pa={};nu={};rho={};yield_pa={};friction={};restitution={};geometry=extruded_profile;revision={rev}",
            profile.canonical_text(),
            mp.mass_kg,
            material.name,
            material.youngs_modulus_pa,
            material.poisson_ratio,
            material.density_kg_m3,
            material.yield_strength_pa,
            material.friction_coeff,
            material.restitution_coeff
        )
        .into_bytes();
        let asset_id = self.db.upsert(uri, AssetKind::BrepPart, payload, meta);
        let rec = PhysicalAssetRecord {
            part_id: pid.into(),
            revision: rev,
            geometry_revision: rev,
            simulation_owned: false,
            source: self
                .db
                .source_revision(asset_id)
                .map_err(|e| LiveLinkError::InvalidPhysics(e.to_string()))?,
            geometry: PartGeometry::ExtrudedProfile,
            fem_asset: None,
            asset_id,
            mesh_vertices,
            mesh_triangles,
            source_frame: frame,
            dimensions_m,
            phys: PhysicalProperties {
                unit: LengthUnit::Meters,
                up_axis: UpAxis::YUp,
                mass_kg: mp.mass_kg,
                center_of_mass: mp.center_of_mass,
                inertia_diag: mp.inertia_diag,
                inertia_off_diag: mp.inertia_off_diag,
                volume_m3: mp.volume_m3,
                material,
            },
            fem: None,
        };
        self.parts.insert(pid.into(), rec.clone());
        Ok(rec)
    }
}
