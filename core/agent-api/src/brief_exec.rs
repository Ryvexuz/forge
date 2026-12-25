//! Deterministic bridge compiling [`LevelPlan`] briefs into validated `BSLEVEL 1`
//! [`PlayableLevel`] assets, plus versioned (`v1`) JSON command-log codecs.

use std::collections::BTreeMap;

use live_link::{LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp};

use crate::capabilities::CAPABILITY_SCHEMA_VERSION;
use crate::json::{
    AgentJsonValueExt, JsonValue, f64_slice_json, obj_opt_str, obj_req, obj_req_f64_3, obj_req_str,
    to_json_canonical,
};
use crate::level_brief::{self, Edit, LevelPlan, Object};
use crate::{AgentCommand, AgentError, CommandKind, PermissionScope, PolicyBudget};

/// Result of executing a text brief into a validated [`PlayableLevel`] and `BSLEVEL 1` payload.
#[derive(Debug, Clone, PartialEq)]
pub struct BriefExecutionReport {
    pub plan: LevelPlan,
    pub level: PlayableLevel,
    pub command_cost: usize,
    pub bslevel_text: String,
}

fn validate_safe_name(name: &str) -> Result<(), AgentError> {
    if name.is_empty() || name.len() > 128 {
        return Err(AgentError::ValidationFailed(
            "name must be 1..=128 characters".into(),
        ));
    }
    if name.contains([',', '\n', '\r', '\0']) {
        return Err(AgentError::ValidationFailed(format!(
            "forbidden character in name '{name}'"
        )));
    }
    Ok(())
}

fn f64_to_finite_f32(value: f64, field: &str) -> Result<f32, AgentError> {
    if !value.is_finite() {
        return Err(AgentError::ValidationFailed(format!(
            "{field} must be finite"
        )));
    }
    let out = value as f32;
    if !out.is_finite() {
        return Err(AgentError::ValidationFailed(format!(
            "{field} overflows f32"
        )));
    }
    Ok(out)
}

fn project_ground_pos(pos: [f64; 2], world_size: f32, label: &str) -> Result<[f32; 2], AgentError> {
    let x32 = f64_to_finite_f32(pos[0], &format!("{label}.x"))?;
    let z32 = f64_to_finite_f32(pos[1], &format!("{label}.z"))?;
    let half = (world_size as f64) * 0.5;
    if pos[0] < -half || pos[0] > half || pos[1] < -half || pos[1] > half {
        return Err(AgentError::ValidationFailed(format!(
            "{label} position [{}, {}] out of bounds [{}, {}]",
            pos[0], pos[1], -half, half
        )));
    }
    Ok([x32, z32])
}

/// Compile a [`LevelPlan`] into a validated [`PlayableLevel`] with zero partial output on error.
pub fn compile_plan_to_playable_level(
    plan: &LevelPlan,
    biome: LevelBiome,
    world_size: f32,
    height_scale: f32,
) -> Result<PlayableLevel, AgentError> {
    validate_safe_name(&plan.title)?;
    if !world_size.is_finite() || world_size <= 0.0 {
        return Err(AgentError::ValidationFailed(
            "world_size must be finite and > 0".into(),
        ));
    }
    if !height_scale.is_finite() || height_scale < 0.0 {
        return Err(AgentError::ValidationFailed(
            "height_scale must be finite and >= 0".into(),
        ));
    }

    let mut level = PlayableLevel {
        version: 1,
        name: plan.title.clone(),
        biome,
        terrain_world_size: world_size,
        terrain_world_size_z: None,
        terrain_height_scale: height_scale,
        player_spawn: [0.0, 0.0, 0.0],
        entities: Vec::new(),
        sculpt_stamps: Vec::new(),
        heightfield: None,
    };

    let mut by_name: BTreeMap<String, usize> = BTreeMap::new();
    let mut has_spawn = false;
    let mut next_id: u64 = 1;

    for edit in &plan.edits {
        match edit {
            Edit::Place(object, name, pos) => {
                validate_safe_name(name)?;
                if by_name.contains_key(name) {
                    return Err(AgentError::ValidationFailed(format!(
                        "duplicate entity name '{name}'"
                    )));
                }
                let [x, z] = project_ground_pos(*pos, world_size, name)?;
                let kind = match object {
                    Object::Spawn => {
                        if has_spawn {
                            return Err(AgentError::ValidationFailed(
                                "duplicate player spawn".into(),
                            ));
                        }
                        has_spawn = true;
                        level.player_spawn = [x, 0.0, z];
                        LevelEntityKind::PlayerSpawn
                    }
                    Object::Crystal => LevelEntityKind::Crystal,
                    Object::Prop => LevelEntityKind::Prop,
                };
                let id = next_id;
                next_id += 1;
                let idx = level.entities.len();
                level.entities.push(LevelEntity {
                    id,
                    name: name.clone(),
                    kind,
                    pos: [x, 0.0, z],
                    yaw: 0.0,
                    speed: 0.0,
                });
                by_name.insert(name.clone(), idx);
            }
            Edit::Move(name, pos) => {
                let &idx = by_name
                    .get(name)
                    .ok_or_else(|| AgentError::UnknownEntity(name.clone()))?;
                let [x, z] = project_ground_pos(*pos, world_size, name)?;
                let ent = &mut level.entities[idx];
                ent.pos = [x, 0.0, z];
                if ent.kind == LevelEntityKind::PlayerSpawn {
                    level.player_spawn = [x, 0.0, z];
                }
            }
            Edit::Hill(pos, radius, height) => {
                let [x, z] = project_ground_pos(*pos, world_size, "hill")?;
                if !radius.is_finite() || *radius <= 0.0 {
                    return Err(AgentError::ValidationFailed(
                        "hill radius must be finite and > 0".into(),
                    ));
                }
                if !height.is_finite() || *height <= 0.0 {
                    return Err(AgentError::ValidationFailed(
                        "hill height must be finite and > 0".into(),
                    ));
                }
                level.sculpt_stamps.push(SculptStamp {
                    center: [x, 0.0, z],
                    radius: *radius,
                    delta_y: *height,
                });
            }
        }
    }

    if !has_spawn {
        return Err(AgentError::ValidationFailed("missing player spawn".into()));
    }

    level
        .validate()
        .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
    Ok(level)
}

/// Plan, compile, validate, and serialize a text level brief into `BSLEVEL 1` text.
pub fn execute_brief_to_playable_level(
    brief: &str,
    scope: PermissionScope,
    budget: &PolicyBudget,
    biome: LevelBiome,
    world_size: f32,
    height_scale: f32,
) -> Result<BriefExecutionReport, AgentError> {
    let (plan, command_cost) = level_brief::plan_with_cost(brief, scope, budget).map_err(|msg| {
        if scope != PermissionScope::SceneMutate || msg.contains("operation denied by policy") {
            AgentError::PolicyDenied(msg)
        } else if msg.contains("budget exhausted") {
            AgentError::BudgetExceeded(msg)
        } else {
            AgentError::ValidationFailed(msg)
        }
    })?;
    let level = compile_plan_to_playable_level(&plan, biome, world_size, height_scale)?;
    let bslevel_text = level
        .to_text()
        .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
    Ok(BriefExecutionReport {
        plan,
        level,
        command_cost,
        bslevel_text,
    })
}

pub(crate) fn command_kind_as_str(kind: &CommandKind) -> &'static str {
    match kind {
        CommandKind::SpawnBox => "SpawnBox",
        CommandKind::PlaceSpawn => "PlaceSpawn",
        CommandKind::PlaceGoal => "PlaceGoal",
        CommandKind::AssignMaterial => "AssignMaterial",
        CommandKind::RemoveEntity => "RemoveEntity",
    }
}

fn parse_command_kind(raw: &str) -> Result<CommandKind, AgentError> {
    match raw {
        "SpawnBox" => Ok(CommandKind::SpawnBox),
        "PlaceSpawn" => Ok(CommandKind::PlaceSpawn),
        "PlaceGoal" => Ok(CommandKind::PlaceGoal),
        "AssignMaterial" => Ok(CommandKind::AssignMaterial),
        "RemoveEntity" => Ok(CommandKind::RemoveEntity),
        other => Err(AgentError::ValidationFailed(format!(
            "unknown command kind '{other}'"
        ))),
    }
}

pub(crate) fn validate_command(cmd: &AgentCommand) -> Result<(), AgentError> {
    if cmd.entity_id.trim().is_empty() {
        return Err(AgentError::ValidationFailed(
            "entity_id must not be blank".into(),
        ));
    }
    if !cmd.pos.iter().all(|v| v.is_finite()) {
        return Err(AgentError::ValidationFailed(format!(
            "command '{}' pos must be finite",
            cmd.entity_id
        )));
    }
    if !cmd.scale.iter().all(|v| v.is_finite()) {
        return Err(AgentError::ValidationFailed(format!(
            "command '{}' scale must be finite",
            cmd.entity_id
        )));
    }
    if cmd.kind == CommandKind::SpawnBox && !cmd.scale.iter().all(|v| *v > 0.0) {
        return Err(AgentError::ValidationFailed(format!(
            "SpawnBox '{}' scale must be positive finite",
            cmd.entity_id
        )));
    }
    Ok(())
}

fn check_keys(map: &BTreeMap<String, JsonValue>, allowed: &[&str]) -> Result<(), AgentError> {
    if let Some(key) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(AgentError::ValidationFailed(format!(
            "unknown field '{key}'"
        )));
    }
    Ok(())
}

fn parse_json_strict(input: &str) -> Result<JsonValue, AgentError> {
    let options = foundation::json::JsonOptions {
        reject_duplicate_keys: true,
        ..Default::default()
    };
    foundation::json::parse_json_with_options(input, options)
        .map_err(|e| AgentError::SerializationError(e.0))
}

/// Encode a slice of [`AgentCommand`] entries into canonical `v1` JSON.
pub fn encode_command_log_json(commands: &[AgentCommand]) -> Result<String, AgentError> {
    let mut entries = Vec::with_capacity(commands.len());
    for cmd in commands {
        validate_command(cmd)?;
        let mut entry = BTreeMap::new();
        entry.insert(
            "kind".to_string(),
            JsonValue::String(command_kind_as_str(&cmd.kind).to_string()),
        );
        entry.insert(
            "entity_id".to_string(),
            JsonValue::String(cmd.entity_id.clone()),
        );
        entry.insert("pos".to_string(), f64_slice_json(&cmd.pos));
        entry.insert("scale".to_string(), f64_slice_json(&cmd.scale));
        entry.insert(
            "material".to_string(),
            match &cmd.material {
                Some(m) => JsonValue::String(m.clone()),
                None => JsonValue::Null,
            },
        );
        entries.push(JsonValue::Object(entry));
    }

    let mut root = BTreeMap::new();
    root.insert(
        "schema_version".to_string(),
        JsonValue::String(CAPABILITY_SCHEMA_VERSION.to_string()),
    );
    root.insert("commands".to_string(), JsonValue::Array(entries));
    to_json_canonical(&JsonValue::Object(root))
}

/// Decode and strictly validate a `v1` JSON command log.
pub fn decode_command_log_json(json: &str) -> Result<Vec<AgentCommand>, AgentError> {
    let value = parse_json_strict(json)?;
    let root = value.req_object()?;
    check_keys(root, &["schema_version", "commands"])?;

    let schema_version = obj_req_str(root, "schema_version")?;
    if schema_version != CAPABILITY_SCHEMA_VERSION {
        return Err(AgentError::UnsupportedSchemaVersion(
            schema_version.to_string(),
        ));
    }

    let entries = obj_req(root, "commands")?.req_array()?;
    let mut out = Vec::with_capacity(entries.len());
    for entry_val in entries {
        let entry = entry_val.req_object()?;
        check_keys(entry, &["kind", "entity_id", "pos", "scale", "material"])?;
        let kind = parse_command_kind(obj_req_str(entry, "kind")?)?;
        let entity_id = obj_req_str(entry, "entity_id")?.to_string();
        let pos = obj_req_f64_3(entry, "pos")?;
        let scale = obj_req_f64_3(entry, "scale")?;
        let material = obj_opt_str(entry, "material")?;
        let cmd = AgentCommand {
            kind,
            entity_id,
            pos,
            scale,
            material,
        };
        validate_command(&cmd)?;
        out.push(cmd);
    }
    Ok(out)
}
