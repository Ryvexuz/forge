//! Versioned reusable building asset format (`pg_asset_v1`), strict parser, atomic save, and isolated instances.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::config::ProceduralConfig;
use crate::graph::{NodeId, NodeOp, PortKind, ProceduralGraph};
use crate::mesh::{IndexedMesh, validate_watertight};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamType {
    Float,
    Int,
    Tag,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamDecl {
    pub param_id: String,
    pub node_id: NodeId,
    pub kind: ParamType,
    pub default_value: String,
    pub min_num: Option<f64>,
    pub max_num: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProceduralAsset {
    pub schema: String,
    pub asset_id: String,
    pub output_node: NodeId,
    pub floor_height: f64,
    pub params: Vec<ParamDecl>,
    pub script: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetError {
    Io(String),
    EmptyOrOversized,
    UnknownSchema(String),
    DuplicateField(String),
    MissingField(&'static str),
    InvalidParameter(String),
    Graph(String),
    Mesh(String),
}

impl fmt::Display for AssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "asset I/O error: {e}"),
            Self::EmptyOrOversized => write!(f, "asset empty or exceeds max_asset_bytes"),
            Self::UnknownSchema(s) => write!(f, "unknown asset schema `{s}`"),
            Self::DuplicateField(k) => write!(f, "duplicate asset field or param `{k}`"),
            Self::MissingField(k) => write!(f, "missing asset field `{k}`"),
            Self::InvalidParameter(m) => write!(f, "invalid asset parameter: {m}"),
            Self::Graph(m) => write!(f, "asset graph error: {m}"),
            Self::Mesh(m) => write!(f, "asset mesh error: {m}"),
        }
    }
}

impl std::error::Error for AssetError {}

/// Canonical parameterized stacked-box building asset + graph builder (`schema = pg_asset_v1`).
pub fn build_default_building_asset(cfg: &ProceduralConfig) -> Result<ProceduralAsset, AssetError> {
    let asset = ProceduralAsset {
        schema: "pg_asset_v1".into(),
        asset_id: "stacked_building".into(),
        output_node: 7,
        floor_height: 3.0,
        params: vec![
            ParamDecl {
                param_id: "width".into(),
                node_id: 1,
                kind: ParamType::Float,
                default_value: "4.0".into(),
                min_num: Some(cfg.dim_min),
                max_num: Some(cfg.dim_max),
            },
            ParamDecl {
                param_id: "floors".into(),
                node_id: 2,
                kind: ParamType::Int,
                default_value: "3".into(),
                min_num: Some(cfg.floors_min as f64),
                max_num: Some(cfg.floors_max as f64),
            },
            ParamDecl {
                param_id: "material_tag".into(),
                node_id: 3,
                kind: ParamType::Tag,
                default_value: "concrete".into(),
                min_num: None,
                max_num: None,
            },
        ],
        script: "if floor == 0 then \"lobby\" else \"office\"".into(),
    };
    let _ = asset.instantiate(cfg)?;
    Ok(asset)
}

impl ProceduralAsset {
    #[must_use]
    pub fn serialize(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = writeln!(&mut out, "schema={}", self.schema);
        let _ = writeln!(&mut out, "asset_id={}", self.asset_id);
        let _ = writeln!(&mut out, "output_node={}", self.output_node);
        let _ = writeln!(&mut out, "floor_height={}", self.floor_height);
        let _ = writeln!(&mut out, "script={}", self.script);
        let _ = writeln!(&mut out, "param_count={}", self.params.len());
        for (idx, p) in self.params.iter().enumerate() {
            let kind = match p.kind {
                ParamType::Float => "float",
                ParamType::Int => "int",
                ParamType::Tag => "tag",
            };
            let _ = writeln!(
                &mut out,
                "param_{idx}={}|{}|{}|{}|{}|{}",
                p.param_id,
                p.node_id,
                kind,
                p.default_value,
                p.min_num.map_or_else(|| "none".into(), |v| v.to_string()),
                p.max_num.map_or_else(|| "none".into(), |v| v.to_string()),
            );
        }
        out
    }

    pub fn deserialize(raw: &[u8], cfg: &ProceduralConfig) -> Result<Self, AssetError> {
        if raw.is_empty() || raw.len() > cfg.max_asset_bytes {
            return Err(AssetError::EmptyOrOversized);
        }
        let text = std::str::from_utf8(raw).map_err(|_| AssetError::UnknownSchema("utf8".into()))?;
        let mut map = BTreeMap::new();
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else {
                return Err(AssetError::UnknownSchema(t.into()));
            };
            let key = k.trim().to_string();
            if map.contains_key(&key) {
                return Err(AssetError::DuplicateField(key));
            }
            map.insert(key, v.trim().to_string());
        }
        let schema = map.get("schema").ok_or(AssetError::MissingField("schema"))?;
        if schema != "pg_asset_v1" {
            return Err(AssetError::UnknownSchema(schema.clone()));
        }
        let asset_id = map.get("asset_id").ok_or(AssetError::MissingField("asset_id"))?.clone();
        let output_node: NodeId = map
            .get("output_node")
            .ok_or(AssetError::MissingField("output_node"))?
            .parse()
            .map_err(|_| AssetError::InvalidParameter("output_node".into()))?;
        let floor_height: f64 = map
            .get("floor_height")
            .ok_or(AssetError::MissingField("floor_height"))?
            .parse()
            .map_err(|_| AssetError::InvalidParameter("floor_height".into()))?;
        if !floor_height.is_finite() || floor_height < cfg.dim_min || floor_height > cfg.dim_max {
            return Err(AssetError::InvalidParameter("floor_height out of band".into()));
        }
        let script = map.get("script").ok_or(AssetError::MissingField("script"))?.clone();
        let count: usize = map
            .get("param_count")
            .ok_or(AssetError::MissingField("param_count"))?
            .parse()
            .map_err(|_| AssetError::InvalidParameter("param_count".into()))?;
        if count == 0 || count > cfg.max_param_count {
            return Err(AssetError::InvalidParameter("param_count out of band".into()));
        }
        let mut seen_ids = BTreeSet::new();
        let mut params = Vec::with_capacity(count);
        for idx in 0..count {
            let key = format!("param_{idx}");
            let row = map.get(&key).ok_or(AssetError::MissingField("param_row"))?;
            let parts: Vec<&str> = row.split('|').collect();
            if parts.len() != 6 {
                return Err(AssetError::InvalidParameter(key));
            }
            if !seen_ids.insert(parts[0].to_string()) {
                return Err(AssetError::DuplicateField(parts[0].to_string()));
            }
            let node_id: NodeId = parts[1].parse().map_err(|_| AssetError::InvalidParameter("node_id".into()))?;
            let kind = match parts[2] {
                "float" => ParamType::Float,
                "int" => ParamType::Int,
                "tag" => ParamType::Tag,
                _ => return Err(AssetError::InvalidParameter("param kind".into())),
            };
            let min_num = if parts[4] == "none" {
                None
            } else {
                let v: f64 = parts[4].parse().map_err(|_| AssetError::InvalidParameter("min".into()))?;
                if !v.is_finite() {
                    return Err(AssetError::InvalidParameter("min non-finite".into()));
                }
                Some(v)
            };
            let max_num = if parts[5] == "none" {
                None
            } else {
                let v: f64 = parts[5].parse().map_err(|_| AssetError::InvalidParameter("max".into()))?;
                if !v.is_finite() {
                    return Err(AssetError::InvalidParameter("max non-finite".into()));
                }
                Some(v)
            };
            if let (Some(mn), Some(mx)) = (min_num, max_num)
                && mn > mx
            {
                return Err(AssetError::InvalidParameter("min > max".into()));
            }
            params.push(ParamDecl {
                param_id: parts[0].to_string(),
                node_id,
                kind,
                default_value: parts[3].to_string(),
                min_num,
                max_num,
            });
        }

        let required = ["width", "floors", "material_tag"];
        for r in required {
            if !seen_ids.contains(r) {
                return Err(AssetError::MissingField("required building parameter"));
            }
        }
        let asset = Self {
            schema: schema.clone(),
            asset_id,
            output_node,
            floor_height,
            params,
            script,
        };
        let _ = asset.instantiate(cfg)?;
        Ok(asset)
    }

    pub fn save_atomic(&self, path: &Path, cfg: &ProceduralConfig) -> Result<(), AssetError> {
        let text = self.serialize();
        if text.len() > cfg.max_asset_bytes {
            return Err(AssetError::EmptyOrOversized);
        }
        let _ = Self::deserialize(text.as_bytes(), cfg)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| AssetError::Io(e.to_string()))?;
        }
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)
                .map_err(|e| AssetError::Io(e.to_string()))?;
            f.write_all(text.as_bytes()).map_err(|e| AssetError::Io(e.to_string()))?;
            f.flush().map_err(|e| AssetError::Io(e.to_string()))?;
        }
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            AssetError::Io(e.to_string())
        })?;
        Ok(())
    }

    pub fn load_file(path: &Path, cfg: &ProceduralConfig) -> Result<Self, AssetError> {
        let meta = fs::metadata(path).map_err(|e| AssetError::Io(e.to_string()))?;
        if meta.len() as usize > cfg.max_asset_bytes {
            return Err(AssetError::EmptyOrOversized);
        }
        let bytes = fs::read(path).map_err(|e| AssetError::Io(e.to_string()))?;
        Self::deserialize(&bytes, cfg)
    }

    /// Instantiates a fresh isolated graph instance from this reusable asset without touching any source scene.
    pub fn instantiate(&self, cfg: &ProceduralConfig) -> Result<AssetInstance, AssetError> {
        let mut graph = ProceduralGraph::new();
        let w_decl = self.param("width").ok_or(AssetError::MissingField("width"))?;
        let f_decl = self.param("floors").ok_or(AssetError::MissingField("floors"))?;
        let m_decl = self.param("material_tag").ok_or(AssetError::MissingField("material_tag"))?;

        let width_val: f64 = w_decl
            .default_value
            .parse()
            .map_err(|_| AssetError::InvalidParameter("width".into()))?;
        let floors_val: usize = f_decl
            .default_value
            .parse()
            .map_err(|_| AssetError::InvalidParameter("floors".into()))?;
        if !width_val.is_finite() || width_val < cfg.dim_min || width_val > cfg.dim_max {
            return Err(AssetError::InvalidParameter("width out of band".into()));
        }
        if floors_val < cfg.floors_min || floors_val > cfg.floors_max {
            return Err(AssetError::InvalidParameter("floors out of band".into()));
        }

        let n_w = graph.add_node(NodeOp::ParamFloat { name: "width".into(), value: width_val }, cfg)
            .map_err(|e| AssetError::Graph(e.to_string()))?;
        let n_f = graph.add_node(NodeOp::ParamInt { name: "floors".into(), value: floors_val }, cfg)
            .map_err(|e| AssetError::Graph(e.to_string()))?;
        let n_m = graph.add_node(NodeOp::ParamTag { name: "material_tag".into(), value: m_decl.default_value.clone() }, cfg)
            .map_err(|e| AssetError::Graph(e.to_string()))?;
        let n_box = graph.add_node(NodeOp::BoxPrimitive { floor_height: self.floor_height }, cfg)
            .map_err(|e| AssetError::Graph(e.to_string()))?;
        let n_rep = graph.add_node(NodeOp::RepeatY { step_y: self.floor_height }, cfg)
            .map_err(|e| AssetError::Graph(e.to_string()))?;
        let n_attr = graph.add_node(NodeOp::FaceAttrScript { script: self.script.clone() }, cfg)
            .map_err(|e| AssetError::Graph(e.to_string()))?;

        graph.connect(n_w, n_box, "width", PortKind::Float, cfg).map_err(|e| AssetError::Graph(e.to_string()))?;
        graph.connect(n_m, n_box, "material", PortKind::Tag, cfg).map_err(|e| AssetError::Graph(e.to_string()))?;
        graph.connect(n_box, n_rep, "mesh", PortKind::Mesh, cfg).map_err(|e| AssetError::Graph(e.to_string()))?;
        graph.connect(n_f, n_rep, "floors", PortKind::Int, cfg).map_err(|e| AssetError::Graph(e.to_string()))?;
        graph.connect(n_rep, n_attr, "mesh", PortKind::Mesh, cfg).map_err(|e| AssetError::Graph(e.to_string()))?;
        graph.connect(n_w, n_attr, "width", PortKind::Float, cfg).map_err(|e| AssetError::Graph(e.to_string()))?;
        graph.connect(n_f, n_attr, "floors", PortKind::Int, cfg).map_err(|e| AssetError::Graph(e.to_string()))?;

        Ok(AssetInstance {
            asset_id: self.asset_id.clone(),
            width_node: n_w,
            floors_node: n_f,
            material_node: n_m,
            output_node: n_attr,
            graph,
        })
    }

    #[must_use]
    pub fn param(&self, id: &str) -> Option<&ParamDecl> {
        self.params.iter().find(|p| p.param_id == id)
    }
}

#[derive(Debug, Clone)]
pub struct AssetInstance {
    pub asset_id: String,
    pub width_node: NodeId,
    pub floors_node: NodeId,
    pub material_node: NodeId,
    pub output_node: NodeId,
    pub graph: ProceduralGraph,
}

impl AssetInstance {
    pub fn set_width(&mut self, w: f64, cfg: &ProceduralConfig) -> Result<(), AssetError> {
        self.graph.set_float(self.width_node, w, cfg).map_err(|e| AssetError::Graph(e.to_string()))
    }

    pub fn set_floors(&mut self, floors: usize, cfg: &ProceduralConfig) -> Result<(), AssetError> {
        self.graph.set_int(self.floors_node, floors, cfg).map_err(|e| AssetError::Graph(e.to_string()))
    }

    pub fn set_material_tag(&mut self, tag: &str) -> Result<(), AssetError> {
        self.graph.set_tag(self.material_node, tag.to_string()).map_err(|e| AssetError::Graph(e.to_string()))
    }

    pub fn evaluate_mesh(&mut self, cfg: &ProceduralConfig) -> Result<(IndexedMesh, Vec<NodeId>), AssetError> {
        let (val, eval_ids) = self.graph.evaluate(self.output_node, cfg).map_err(|e| AssetError::Graph(e.to_string()))?;
        let crate::graph::GraphValue::Mesh(mesh) = val else {
            return Err(AssetError::Mesh("output is not a mesh".into()));
        };
        let _boxes = validate_watertight(&mesh).map_err(|e| AssetError::Mesh(e.to_string()))?;
        Ok((mesh, eval_ids))
    }
}
