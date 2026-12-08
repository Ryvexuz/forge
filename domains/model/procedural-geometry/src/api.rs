//! Public automation command API sharing the exact common validation boundary (Node 3.6 parity).

use std::fmt;
use std::path::Path;

use crate::asset::{AssetError, AssetInstance, ProceduralAsset, build_default_building_asset};
use crate::config::ProceduralConfig;
use crate::graph::NodeId;
use crate::mesh::IndexedMesh;

#[derive(Debug, Clone, PartialEq)]
pub enum AutomationCmd {
    CreateDefaultBuilding,
    SetWidth(f64),
    SetFloors(usize),
    SetMaterialTag(String),
    Evaluate,
    SaveAsset { path: String },
    LoadAsset { path: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum AutomationReply {
    Created { asset_id: String },
    Updated,
    Evaluated { mesh: IndexedMesh, evaluated_nodes: Vec<NodeId> },
    Saved,
    Loaded { asset_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    MissingInstance,
    Asset(AssetError),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingInstance => write!(f, "no active building instance in session"),
            Self::Asset(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ApiError {}

impl From<AssetError> for ApiError {
    fn from(v: AssetError) -> Self {
        Self::Asset(v)
    }
}

#[derive(Debug, Clone, Default)]
pub struct AutomationSession {
    pub asset: Option<ProceduralAsset>,
    pub instance: Option<AssetInstance>,
}

impl AutomationSession {
    pub fn execute(&mut self, cmd: AutomationCmd, cfg: &ProceduralConfig) -> Result<AutomationReply, ApiError> {
        match cmd {
            AutomationCmd::CreateDefaultBuilding => {
                let asset = build_default_building_asset(cfg)?;
                let inst = asset.instantiate(cfg)?;
                let id = asset.asset_id.clone();
                self.asset = Some(asset);
                self.instance = Some(inst);
                Ok(AutomationReply::Created { asset_id: id })
            }
            AutomationCmd::SetWidth(w) => {
                let inst = self.instance.as_mut().ok_or(ApiError::MissingInstance)?;
                inst.set_width(w, cfg)?;
                Ok(AutomationReply::Updated)
            }
            AutomationCmd::SetFloors(floors) => {
                let inst = self.instance.as_mut().ok_or(ApiError::MissingInstance)?;
                inst.set_floors(floors, cfg)?;
                Ok(AutomationReply::Updated)
            }
            AutomationCmd::SetMaterialTag(tag) => {
                let inst = self.instance.as_mut().ok_or(ApiError::MissingInstance)?;
                inst.set_material_tag(&tag)?;
                Ok(AutomationReply::Updated)
            }
            AutomationCmd::Evaluate => {
                let inst = self.instance.as_mut().ok_or(ApiError::MissingInstance)?;
                let (mesh, evaluated_nodes) = inst.evaluate_mesh(cfg)?;
                Ok(AutomationReply::Evaluated { mesh, evaluated_nodes })
            }
            AutomationCmd::SaveAsset { path } => {
                let asset = self.asset.as_ref().ok_or(ApiError::MissingInstance)?;
                asset.save_atomic(Path::new(&path), cfg)?;
                Ok(AutomationReply::Saved)
            }
            AutomationCmd::LoadAsset { path } => {
                let asset = ProceduralAsset::load_file(Path::new(&path), cfg)?;
                let inst = asset.instantiate(cfg)?;
                let id = asset.asset_id.clone();
                self.asset = Some(asset);
                self.instance = Some(inst);
                Ok(AutomationReply::Loaded { asset_id: id })
            }
        }
    }
}
