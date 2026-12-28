//! Public sandboxed agent automation API & text-brief level builder (`core/agent-api`, Node 5.3).

pub mod asset_gen;
pub mod brief_exec;
pub mod capabilities;
pub mod glob_match;
pub mod headless;
pub mod json;
pub mod json_patch;
pub mod json_pointer;
pub mod level_brief;
pub mod mcp;
pub mod mcp_server;
pub mod percent_codec;
pub mod protocol;
pub mod workflow_diff;
pub mod workflow_manifest;
pub mod workflow_runner;
pub mod workflow_schedule;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use asset_db::{AssetId, AssetKind};
use live_link::{LiveDocument, MaterialSpec};

pub use brief_exec::{
    BriefExecutionReport, compile_plan_to_playable_level, decode_command_log_json,
    encode_command_log_json, execute_brief_to_playable_level,
};
pub use capabilities::{
    BackendDescriptor, BackendMaturity, BoundsPolicy, CAPABILITY_SCHEMA_VERSION, CapabilityBudget,
    CapabilityContract, CapabilityDescriptor, CapabilityDomain, CapabilityOutcome,
    CapabilityProvider, CapabilityRegistry, ContractParameter, MAX_WASM_FUEL_CEILING,
    MAX_WASM_MEMORY_BYTES, MAX_WASM_PAYLOAD_BYTES, OutputFieldSpec, OutputShapeSpec, ParamValue,
    ParameterSpec, PermissionBoundary, PermissionScope, ProviderRegistry, ValidatedParams,
    canonical_error_codes,
};
pub use headless::{CapabilityPolicy, ConfiguredLight, ConfiguredMaterial, preflight_request};
pub use json::{AgentJsonValueExt, JsonValue, parse_json, to_json_canonical, to_json_pretty};
pub use protocol::{
    AgentErrorPayload, AgentOperation, AgentRequest, AgentResponse, AssetQueryReport, AssetSummary,
    BackendExecutionReport, CandidateComparisonMetrics, ComparisonReport, ControlledComparisonSpec,
    EnhancementMetrics, FidelityMode, LightKind, RenderMetrics, ResponsePayload, ResponseStatus,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandKind {
    SpawnBox,
    PlaceSpawn,
    PlaceGoal,
    AssignMaterial,
    RemoveEntity,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentCommand {
    pub kind: CommandKind,
    pub entity_id: String,
    pub pos: [f64; 3],
    pub scale: [f64; 3],
    pub material: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyBudget {
    pub max_commands: usize,
    pub max_entities: usize,
    pub allow_destructive: bool,
    pub denied_commands: BTreeSet<String>,
}

impl Default for PolicyBudget {
    fn default() -> Self {
        Self {
            max_commands: 128,
            max_entities: 64,
            allow_destructive: false,
            denied_commands: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LevelEntity {
    pub id: String,
    pub role: String,
    pub pos: [f64; 3],
    pub scale: [f64; 3],
    pub asset_id: AssetId,
    pub material: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuiltLevel {
    pub title: String,
    pub entities: Vec<LevelEntity>,
    pub spawn_pos: [f64; 3],
    pub goal_pos: [f64; 3],
    pub asset_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    BudgetExceeded(String),
    PolicyDenied(String),
    UnknownEntity(String),
    ValidationFailed(String),
    UnsupportedSchemaVersion(String),
    UnsupportedCapability(String),
    SerializationError(String),
}

impl AgentError {
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::BudgetExceeded(_) => "budget_exceeded",
            Self::PolicyDenied(_) => "policy_denied",
            Self::UnknownEntity(_) => "unknown_entity",
            Self::ValidationFailed(_) => "validation_failed",
            Self::UnsupportedSchemaVersion(_) => "unsupported_schema_version",
            Self::UnsupportedCapability(_) => "unsupported_capability",
            Self::SerializationError(_) => "serialization_error",
        }
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BudgetExceeded(m) => write!(f, "agent budget exceeded: {m}"),
            Self::PolicyDenied(m) => write!(f, "agent policy denied: {m}"),
            Self::UnknownEntity(e) => write!(f, "unknown entity: {e}"),
            Self::ValidationFailed(m) => write!(f, "level validation failed: {m}"),
            Self::UnsupportedSchemaVersion(v) => write!(f, "unsupported schema version: {v}"),
            Self::UnsupportedCapability(c) => write!(f, "unsupported capability: {c}"),
            Self::SerializationError(m) => write!(f, "JSON serialization error: {m}"),
        }
    }
}

impl std::error::Error for AgentError {}

#[derive(Debug, Clone)]
struct HistoryEntry {
    cmd: AgentCommand,
    entities: BTreeMap<String, LevelEntity>,
    spawn_pos: Option<[f64; 3]>,
    goal_pos: Option<[f64; 3]>,
}

pub struct AgentSession {
    pub doc: LiveDocument,
    pub budget: PolicyBudget,
    pub(crate) capabilities: CapabilityRegistry,
    pub(crate) capability_policy: CapabilityPolicy,
    pub(crate) entities: BTreeMap<String, LevelEntity>,
    pub(crate) materials: BTreeMap<String, ConfiguredMaterial>,
    pub(crate) lights: BTreeMap<String, ConfiguredLight>,
    spawn_pos: Option<[f64; 3]>,
    goal_pos: Option<[f64; 3]>,
    history: Vec<HistoryEntry>,
    commands_used: usize,
}

impl AgentSession {
    pub fn new(budget: PolicyBudget) -> Self {
        Self {
            doc: LiveDocument::new(),
            budget,
            capabilities: CapabilityRegistry::v1_default(),
            capability_policy: CapabilityPolicy::default(),
            entities: BTreeMap::new(),
            materials: BTreeMap::new(),
            lights: BTreeMap::new(),
            spawn_pos: None,
            goal_pos: None,
            history: Vec::new(),
            commands_used: 0,
        }
    }

    pub fn capabilities(&self) -> &CapabilityRegistry {
        &self.capabilities
    }

    pub fn set_capability_policy(&mut self, policy: CapabilityPolicy) {
        self.capability_policy = policy;
    }

    pub fn capability_policy(&self) -> &CapabilityPolicy {
        &self.capability_policy
    }

    pub fn entities(&self) -> &BTreeMap<String, LevelEntity> {
        &self.entities
    }

    pub fn materials(&self) -> &BTreeMap<String, ConfiguredMaterial> {
        &self.materials
    }

    pub fn lights(&self) -> &BTreeMap<String, ConfiguredLight> {
        &self.lights
    }

    /// Validates protocol version, capability policy, budgets, and parameters without
    /// running Layer-3 compute backends.
    pub fn preflight_request(&self, req: &AgentRequest) -> Result<(), AgentError> {
        headless::preflight_request(self, req)
    }

    /// Execute a structured `v1` [`AgentRequest`] headlessly without GUI interaction.
    pub fn execute_request(&mut self, req: AgentRequest) -> AgentResponse {
        headless::execute_request(self, req)
    }

    /// Parse a JSON-encoded `AgentRequest`, execute it headlessly, and return deterministic JSON.
    pub fn execute_json(&mut self, request_json: &str) -> String {
        let resp = match AgentRequest::from_json(request_json) {
            Ok(req) => self.execute_request(req),
            Err(err) => AgentResponse::err("invalid_request", &err),
        };
        resp.to_json().unwrap_or_else(|e| {
            format!(
                "{{\"schema_version\":\"v1\",\"request_id\":\"invalid_request\",\"status\":\"error\",\"payload\":null,\"error\":{{\"code\":\"{}\",\"message\":\"{}\",\"retryable\":false}}}}",
                e.error_code(),
                e
            )
        })
    }

    pub fn command_log(&self) -> Vec<AgentCommand> {
        self.history.iter().map(|h| h.cmd.clone()).collect()
    }

    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    pub fn apply(&mut self, cmd: AgentCommand) -> Result<(), AgentError> {
        if self.commands_used >= self.budget.max_commands {
            return Err(AgentError::BudgetExceeded(format!(
                "max_commands ({}) reached",
                self.budget.max_commands
            )));
        }
        let kind_name = format!("{:?}", cmd.kind);
        if self.budget.denied_commands.contains(&kind_name) {
            return Err(AgentError::PolicyDenied(format!(
                "{kind_name} blocked by policy"
            )));
        }
        if cmd.kind == CommandKind::RemoveEntity && !self.budget.allow_destructive {
            return Err(AgentError::PolicyDenied(
                "destructive RemoveEntity denied by policy".into(),
            ));
        }

        let prev_entities = self.entities.clone();
        let prev_spawn = self.spawn_pos;
        let prev_goal = self.goal_pos;

        match cmd.kind {
            CommandKind::SpawnBox => {
                if !self.entities.contains_key(&cmd.entity_id)
                    && self.entities.len() >= self.budget.max_entities
                {
                    return Err(AgentError::BudgetExceeded(format!(
                        "max_entities ({}) reached",
                        self.budget.max_entities
                    )));
                }
                let mat_name = cmd
                    .material
                    .clone()
                    .unwrap_or_else(|| "ASTM-A36-Steel".to_string());
                let mat = if mat_name.contains("Al") {
                    MaterialSpec::aluminum_6061()
                } else {
                    MaterialSpec::structural_steel()
                };
                let dims = [
                    cmd.scale[0].abs().max(0.1),
                    cmd.scale[1].abs().max(0.1),
                    cmd.scale[2].abs().max(0.1),
                ];
                let rec = self
                    .doc
                    .publish_cad_part(&cmd.entity_id, dims, mat, 24, 12)
                    .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
                self.entities.insert(
                    cmd.entity_id.clone(),
                    LevelEntity {
                        id: cmd.entity_id.clone(),
                        role: "geometry".to_string(),
                        pos: cmd.pos,
                        scale: cmd.scale,
                        asset_id: rec.asset_id,
                        material: mat_name,
                    },
                );
            }
            CommandKind::PlaceSpawn => {
                let asset_id = self.doc.db.upsert(
                    format!("level://markers/{}", cmd.entity_id),
                    AssetKind::Scene,
                    b"spawn_marker".to_vec(),
                    BTreeMap::new(),
                );
                self.spawn_pos = Some(cmd.pos);
                self.entities.insert(
                    cmd.entity_id.clone(),
                    LevelEntity {
                        id: cmd.entity_id.clone(),
                        role: "spawn".to_string(),
                        pos: cmd.pos,
                        scale: [1.0, 2.0, 1.0],
                        asset_id,
                        material: "marker".to_string(),
                    },
                );
            }
            CommandKind::PlaceGoal => {
                let asset_id = self.doc.db.upsert(
                    format!("level://markers/{}", cmd.entity_id),
                    AssetKind::Scene,
                    b"goal_marker".to_vec(),
                    BTreeMap::new(),
                );
                self.goal_pos = Some(cmd.pos);
                self.entities.insert(
                    cmd.entity_id.clone(),
                    LevelEntity {
                        id: cmd.entity_id.clone(),
                        role: "goal".to_string(),
                        pos: cmd.pos,
                        scale: [1.5, 1.5, 1.5],
                        asset_id,
                        material: "marker".to_string(),
                    },
                );
            }
            CommandKind::AssignMaterial => {
                let ent = self
                    .entities
                    .get_mut(&cmd.entity_id)
                    .ok_or_else(|| AgentError::UnknownEntity(cmd.entity_id.clone()))?;
                let mat = cmd
                    .material
                    .clone()
                    .unwrap_or_else(|| "Al-6061-T6".to_string());
                ent.material = mat;
            }
            CommandKind::RemoveEntity => {
                if self.entities.remove(&cmd.entity_id).is_none() {
                    return Err(AgentError::UnknownEntity(cmd.entity_id));
                }
            }
        }

        self.commands_used += 1;
        self.history.push(HistoryEntry {
            cmd,
            entities: prev_entities,
            spawn_pos: prev_spawn,
            goal_pos: prev_goal,
        });
        Ok(())
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.history.pop() else {
            return false;
        };
        self.entities = prev.entities;
        self.spawn_pos = prev.spawn_pos;
        self.goal_pos = prev.goal_pos;
        true
    }

    pub fn replay(&mut self, commands: &[AgentCommand]) -> Result<(), AgentError> {
        for cmd in commands {
            self.apply(cmd.clone())?;
        }
        Ok(())
    }

    pub fn snapshot_level(&self, title: impl Into<String>) -> Result<BuiltLevel, AgentError> {
        let spawn = self
            .spawn_pos
            .ok_or_else(|| AgentError::ValidationFailed("missing player spawn".into()))?;
        let goal = self
            .goal_pos
            .ok_or_else(|| AgentError::ValidationFailed("missing level goal".into()))?;
        let dist_sq = (goal[0] - spawn[0]).powi(2)
            + (goal[1] - spawn[1]).powi(2)
            + (goal[2] - spawn[2]).powi(2);
        if dist_sq < 1.0 {
            return Err(AgentError::ValidationFailed(
                "goal must be separated from spawn".into(),
            ));
        }
        Ok(BuiltLevel {
            title: title.into(),
            entities: self.entities.values().cloned().collect(),
            spawn_pos: spawn,
            goal_pos: goal,
            asset_count: self.doc.db.asset_count(),
        })
    }

    /// Generates and executes a level plan from a text brief using ONLY public `apply(...)` API calls.
    pub fn build_level_from_brief(&mut self, brief: &str) -> Result<BuiltLevel, AgentError> {
        let lower = brief.to_ascii_lowercase();
        let platform_count = brief
            .split_whitespace()
            .find_map(|w| w.parse::<usize>().ok())
            .unwrap_or(3)
            .clamp(1, 16);
        let use_aluminum = lower.contains("aluminum") || lower.contains("light");
        let mat_name = if use_aluminum {
            "Al-6061-T6".to_string()
        } else {
            "ASTM-A36-Steel".to_string()
        };

        // Ground floor
        self.apply(AgentCommand {
            kind: CommandKind::SpawnBox,
            entity_id: "floor_main".to_string(),
            pos: [0.0, -0.5, 0.0],
            scale: [30.0, 1.0, 12.0],
            material: Some(mat_name.clone()),
        })?;

        // Stepping platforms parsed from brief
        for i in 0..platform_count {
            let x = -8.0 + (i as f64) * 5.0;
            let y = 1.2 + (i as f64) * 0.9;
            self.apply(AgentCommand {
                kind: CommandKind::SpawnBox,
                entity_id: format!("platform_{i}"),
                pos: [x, y, 0.0],
                scale: [3.5, 0.5, 4.0],
                material: Some(mat_name.clone()),
            })?;
        }

        // Player spawn & final goal
        self.apply(AgentCommand {
            kind: CommandKind::PlaceSpawn,
            entity_id: "player_spawn".to_string(),
            pos: [-12.0, 0.5, 0.0],
            scale: [1.0, 2.0, 1.0],
            material: None,
        })?;

        let last_x = -8.0 + ((platform_count - 1) as f64) * 5.0;
        let last_y = 1.2 + ((platform_count - 1) as f64) * 0.9 + 1.0;
        self.apply(AgentCommand {
            kind: CommandKind::PlaceGoal,
            entity_id: "level_goal".to_string(),
            pos: [last_x, last_y, 0.0],
            scale: [1.5, 1.5, 1.5],
            material: None,
        })?;

        self.snapshot_level(brief.trim())
    }

    /// Validates invariants on a [`BuiltLevel`] snapshot: finite positions, positive finite
    /// entity scales, unique non-blank entity IDs, and spawn/goal separation `>= 1.0`.
    pub fn validate_built_level(level: &BuiltLevel) -> Result<(), AgentError> {
        if !level.spawn_pos.iter().all(|v| v.is_finite()) {
            return Err(AgentError::ValidationFailed(
                "spawn_pos must be finite".into(),
            ));
        }
        if !level.goal_pos.iter().all(|v| v.is_finite()) {
            return Err(AgentError::ValidationFailed(
                "goal_pos must be finite".into(),
            ));
        }
        let dx = level.goal_pos[0] - level.spawn_pos[0];
        let dy = level.goal_pos[1] - level.spawn_pos[1];
        let dz = level.goal_pos[2] - level.spawn_pos[2];
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if !dist_sq.is_finite() && dx.abs() < 1.0 && dy.abs() < 1.0 && dz.abs() < 1.0 {
            return Err(AgentError::ValidationFailed(
                "goal/spawn separation calculation overflowed".into(),
            ));
        }
        if dist_sq < 1.0 {
            return Err(AgentError::ValidationFailed(
                "goal must be separated from spawn by at least 1.0".into(),
            ));
        }
        let mut seen_ids = BTreeSet::new();
        for entity in &level.entities {
            if entity.id.trim().is_empty() {
                return Err(AgentError::ValidationFailed(
                    "entity id must not be blank".into(),
                ));
            }
            if !seen_ids.insert(&entity.id) {
                return Err(AgentError::ValidationFailed(format!(
                    "duplicate entity id '{}'",
                    entity.id
                )));
            }
            if !entity.pos.iter().all(|v| v.is_finite()) {
                return Err(AgentError::ValidationFailed(format!(
                    "entity '{}' pos must be finite",
                    entity.id
                )));
            }
            if !entity.scale.iter().all(|v| v.is_finite() && *v > 0.0) {
                return Err(AgentError::ValidationFailed(format!(
                    "entity '{}' scale must be finite and > 0",
                    entity.id
                )));
            }
        }
        Ok(())
    }

    /// Validates and applies a batch of commands atomically inside `self.doc.stage_update(...)`.
    /// On any error, `entities`, `spawn_pos`, `goal_pos`, `history`, `commands_used`, and the
    /// underlying `LiveDocument`/`AssetDb` remain unchanged.
    pub fn apply_batch_atomic(&mut self, cmds: &[AgentCommand]) -> Result<usize, AgentError> {
        for cmd in cmds {
            brief_exec::validate_command(cmd)?;
            let kind_name = brief_exec::command_kind_as_str(&cmd.kind);
            if self.budget.denied_commands.contains(kind_name) {
                return Err(AgentError::PolicyDenied(format!(
                    "{kind_name} blocked by policy"
                )));
            }
            if cmd.kind == CommandKind::RemoveEntity && !self.budget.allow_destructive {
                return Err(AgentError::PolicyDenied(
                    "destructive RemoveEntity denied by policy".into(),
                ));
            }
        }
        let projected_commands = self
            .commands_used
            .checked_add(cmds.len())
            .ok_or_else(|| AgentError::BudgetExceeded("command count overflow".into()))?;
        if projected_commands > self.budget.max_commands {
            return Err(AgentError::BudgetExceeded(format!(
                "max_commands ({}) would be exceeded by batch of {}",
                self.budget.max_commands,
                cmds.len()
            )));
        }

        let mut staged_state = StagedSessionState {
            entities: self.entities.clone(),
            spawn_pos: self.spawn_pos,
            goal_pos: self.goal_pos,
            history: self.history.clone(),
            commands_used: self.commands_used,
        };
        let budget = &self.budget;

        self.doc.stage_update(|staged_doc| {
            for cmd in cmds {
                apply_single_staged(staged_doc, budget, &mut staged_state, cmd.clone())?;
            }
            Ok::<(), AgentError>(())
        })?;

        self.entities = staged_state.entities;
        self.spawn_pos = staged_state.spawn_pos;
        self.goal_pos = staged_state.goal_pos;
        self.history = staged_state.history;
        self.commands_used = staged_state.commands_used;
        Ok(cmds.len())
    }

    /// Exports the session's current command history as canonical `v1` JSON.
    pub fn export_command_log_json(&self) -> Result<String, AgentError> {
        let commands = self.command_log();
        brief_exec::encode_command_log_json(&commands)
    }

    /// Decodes a strict `v1` JSON command log and applies it atomically to this session.
    pub fn replay_command_log_json(&mut self, json: &str) -> Result<usize, AgentError> {
        let commands = brief_exec::decode_command_log_json(json)?;
        self.apply_batch_atomic(&commands)
    }
}

struct StagedSessionState {
    entities: BTreeMap<String, LevelEntity>,
    spawn_pos: Option<[f64; 3]>,
    goal_pos: Option<[f64; 3]>,
    history: Vec<HistoryEntry>,
    commands_used: usize,
}

fn apply_single_staged(
    doc: &mut LiveDocument,
    budget: &PolicyBudget,
    state: &mut StagedSessionState,
    cmd: AgentCommand,
) -> Result<(), AgentError> {
    if state.commands_used >= budget.max_commands {
        return Err(AgentError::BudgetExceeded(format!(
            "max_commands ({}) reached",
            budget.max_commands
        )));
    }
    let kind_name = brief_exec::command_kind_as_str(&cmd.kind);
    if budget.denied_commands.contains(kind_name) {
        return Err(AgentError::PolicyDenied(format!(
            "{kind_name} blocked by policy"
        )));
    }
    if cmd.kind == CommandKind::RemoveEntity && !budget.allow_destructive {
        return Err(AgentError::PolicyDenied(
            "destructive RemoveEntity denied by policy".into(),
        ));
    }

    let prev_entities = state.entities.clone();
    let prev_spawn = state.spawn_pos;
    let prev_goal = state.goal_pos;

    match cmd.kind {
        CommandKind::SpawnBox => {
            if !state.entities.contains_key(&cmd.entity_id)
                && state.entities.len() >= budget.max_entities
            {
                return Err(AgentError::BudgetExceeded(format!(
                    "max_entities ({}) reached",
                    budget.max_entities
                )));
            }
            let mat_name = cmd
                .material
                .clone()
                .unwrap_or_else(|| "ASTM-A36-Steel".to_string());
            let mat = if mat_name.contains("Al") {
                MaterialSpec::aluminum_6061()
            } else {
                MaterialSpec::structural_steel()
            };
            let dims = [
                cmd.scale[0].abs().max(0.1),
                cmd.scale[1].abs().max(0.1),
                cmd.scale[2].abs().max(0.1),
            ];
            let rec = doc
                .publish_cad_part(&cmd.entity_id, dims, mat, 24, 12)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            state.entities.insert(
                cmd.entity_id.clone(),
                LevelEntity {
                    id: cmd.entity_id.clone(),
                    role: "geometry".to_string(),
                    pos: cmd.pos,
                    scale: cmd.scale,
                    asset_id: rec.asset_id,
                    material: mat_name,
                },
            );
        }
        CommandKind::PlaceSpawn => {
            let asset_id = doc.db.upsert(
                format!("level://markers/{}", cmd.entity_id),
                AssetKind::Scene,
                b"spawn_marker".to_vec(),
                BTreeMap::new(),
            );
            state.spawn_pos = Some(cmd.pos);
            state.entities.insert(
                cmd.entity_id.clone(),
                LevelEntity {
                    id: cmd.entity_id.clone(),
                    role: "spawn".to_string(),
                    pos: cmd.pos,
                    scale: [1.0, 2.0, 1.0],
                    asset_id,
                    material: "marker".to_string(),
                },
            );
        }
        CommandKind::PlaceGoal => {
            let asset_id = doc.db.upsert(
                format!("level://markers/{}", cmd.entity_id),
                AssetKind::Scene,
                b"goal_marker".to_vec(),
                BTreeMap::new(),
            );
            state.goal_pos = Some(cmd.pos);
            state.entities.insert(
                cmd.entity_id.clone(),
                LevelEntity {
                    id: cmd.entity_id.clone(),
                    role: "goal".to_string(),
                    pos: cmd.pos,
                    scale: [1.5, 1.5, 1.5],
                    asset_id,
                    material: "marker".to_string(),
                },
            );
        }
        CommandKind::AssignMaterial => {
            let ent = state
                .entities
                .get_mut(&cmd.entity_id)
                .ok_or_else(|| AgentError::UnknownEntity(cmd.entity_id.clone()))?;
            let mat = cmd
                .material
                .clone()
                .unwrap_or_else(|| "Al-6061-T6".to_string());
            ent.material = mat;
        }
        CommandKind::RemoveEntity => {
            if state.entities.remove(&cmd.entity_id).is_none() {
                return Err(AgentError::UnknownEntity(cmd.entity_id));
            }
        }
    }

    state.commands_used += 1;
    state.history.push(HistoryEntry {
        cmd,
        entities: prev_entities,
        spawn_pos: prev_spawn,
        goal_pos: prev_goal,
    });
    Ok(())
}
