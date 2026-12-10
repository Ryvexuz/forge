//! Cross-mode Live Link document preserving physical properties CAD -> FEM -> Game (Node 5.2).

pub mod audio_out;
pub mod level;
pub mod studio_bridges;
pub mod units;

pub use audio_out::WinmmAudioOut;
pub use units::{LengthUnit, OriginConvention, SpatialFrame, UpAxis};

pub use level::{
    LEVEL_HEADER, LevelBiome, LevelEntity, LevelEntityKind, LevelError, PlayableLevel,
    SculptStamp, TerrainHeightfield,
};
pub use studio_bridges::{
    EdlClipSpec, GlbMeshData, StepBrepSummary, count_step_advanced_faces,
    encode_pcm16_stereo_wav_bytes, encode_pcm16_wav_bytes, export_binary_stl_bytes,
    export_dem_contour_svg, export_edl_text, export_glb_bytes, export_glb_textured_bytes,
    export_parametric_gcode, export_parametric_step_ap214, export_pcb_excellon_drl,
    export_pcb_gerber_rs274x, export_rgba_png_bytes, generate_synthetic_dem_ascii,
    import_glb_mesh_bytes, step_brep_summary,
};

use std::collections::BTreeMap;
use std::fmt;

use asset_db::{AssetDb, AssetId, AssetKind, SubscriberId};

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
    pub safety_factor: f64,
    pub max_displacement_m: f64,
    pub natural_freq_hz: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PhysicalAssetRecord {
    pub part_id: String,
    pub revision: u64,
    pub asset_id: AssetId,
    pub mesh_vertices: usize,
    pub mesh_triangles: usize,
    pub source_frame: SpatialFrame,
    pub dimensions_m: [f64; 3],
    pub phys: PhysicalProperties,
    pub fem: Option<FemAnalysisPayload>,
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
    tx_stack: Vec<BTreeMap<String, PhysicalAssetRecord>>,
}

impl LiveDocument {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&mut self, name: impl Into<String>, kind_filter: Option<AssetKind>) -> SubscriberId {
        self.db.subscribe(name, kind_filter)
    }

    pub fn begin_transaction(&mut self) {
        self.tx_stack.push(self.parts.clone());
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
        self.parts = prev;
        Ok(())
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
        let pid = part_id.into();
        if pid.trim().is_empty() {
            return Err(LiveLinkError::EmptyPartId);
        }
        material.validate()?;

        let dimensions_m = source_frame.convert_dimensions(SpatialFrame::rigid_body(), dimensions)?;
        let [lx, ly, lz] = dimensions_m;
        let volume_m3 = lx * ly * lz;
        let mass_kg = volume_m3 * material.density_kg_m3;
        let inertia_diag = [
            (mass_kg / 12.0) * (ly * ly + lz * lz),
            (mass_kg / 12.0) * (lx * lx + lz * lz),
            (mass_kg / 12.0) * (lx * lx + ly * ly),
        ];

        let uri = format!("live://cad/{pid}");
        let mut meta = BTreeMap::new();
        meta.insert("material".into(), material.name.clone());
        meta.insert("mass_kg".into(), format!("{mass_kg:.9}"));
        meta.insert("unit".into(), LengthUnit::Meters.as_str().into());
        meta.insert("up_axis".into(), UpAxis::YUp.as_str().into());
        meta.insert("source_unit".into(), source_frame.unit.as_str().into());
        meta.insert("source_up_axis".into(), source_frame.up_axis.as_str().into());
        let payload = format!(
            "part={pid};dims_m={lx:.6},{ly:.6},{lz:.6};mass={mass_kg:.9};mat={};unit=m;up=Y",
            material.name
        )
        .into_bytes();
        let asset_id = self.db.upsert(uri, AssetKind::BrepPart, payload, meta);

        let rev = self.parts.get(&pid).map_or(1, |r| r.revision + 1);
        let rec = PhysicalAssetRecord {
            part_id: pid.clone(),
            revision: rev,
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

    pub fn attach_fem_result(
        &mut self,
        part_id: &str,
        fem: FemAnalysisPayload,
    ) -> Result<PhysicalAssetRecord, LiveLinkError> {
        if !fem.max_von_mises_pa.is_finite()
            || !fem.safety_factor.is_finite()
            || fem.safety_factor <= 0.0
            || !fem.max_displacement_m.is_finite()
            || fem.max_displacement_m < 0.0
            || !fem.natural_freq_hz.is_finite()
            || fem.natural_freq_hz <= 0.0
        {
            return Err(LiveLinkError::InvalidPhysics(
                "invalid non-finite or non-positive FEM payload".into(),
            ));
        }

        let rec = self
            .parts
            .get_mut(part_id)
            .ok_or_else(|| LiveLinkError::NotFound(part_id.to_string()))?;
        rec.revision += 1;
        rec.fem = Some(fem.clone());

        let fem_uri = format!("live://fem/{part_id}");
        let mut meta = BTreeMap::new();
        meta.insert("safety_factor".into(), format!("{:.6}", fem.safety_factor));
        let payload = format!(
            "part={part_id};vm={:.3};sf={:.6};disp={:.9};hz={:.3}",
            fem.max_von_mises_pa, fem.safety_factor, fem.max_displacement_m, fem.natural_freq_hz
        )
        .into_bytes();
        let fem_asset = self.db.upsert(fem_uri, AssetKind::Generic, payload, meta);
        let _ = self.db.add_dependency(fem_asset, rec.asset_id);

        Ok(rec.clone())
    }

    pub fn spawn_game_body(&self, part_id: &str) -> Result<GameRigidBodyDesc, LiveLinkError> {
        let rec = self
            .parts
            .get(part_id)
            .ok_or_else(|| LiveLinkError::NotFound(part_id.to_string()))?;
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
            fem_safety_factor: rec.fem.as_ref().map(|f| f.safety_factor),
            mesh_triangles: rec.mesh_triangles,
        })
    }

    pub fn get_part(&self, part_id: &str) -> Option<&PhysicalAssetRecord> {
        self.parts.get(part_id)
    }

    pub fn part_count(&self) -> usize {
        self.parts.len()
    }
}
