//! Line-oriented script engine with full UI create/edit/query parity over `StudioWorkspace` (Node 0.8).

use std::collections::BTreeMap;
use std::fmt;

use asset_db::AssetKind;
use live_link::{FemAnalysisPayload, MaterialSpec};

use super::interactive::AudioMasterFx;
use super::shell::{StudioMode, StudioTheme, StudioWorkspace};
use super::studios::{StudioId, execute_studio_preset};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptError {
    LineError { line: usize, message: String },
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineError { line, message } => write!(f, "script line {line}: {message}"),
        }
    }
}

impl std::error::Error for ScriptError {}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScriptOutput {
    pub queries: Vec<(String, String)>,
    pub executed_commands: usize,
}

fn err(line: usize, msg: impl Into<String>) -> ScriptError {
    ScriptError::LineError {
        line,
        message: msg.into(),
    }
}

fn parse_mode(s: &str, line: usize) -> Result<StudioMode, ScriptError> {
    match s.to_ascii_lowercase().as_str() {
        "model" => Ok(StudioMode::Model),
        "paint" => Ok(StudioMode::Paint),
        "engine" => Ok(StudioMode::Engine),
        "edit" => Ok(StudioMode::Edit),
        "cad" => Ok(StudioMode::Cad),
        "media" => Ok(StudioMode::Media),
        "audio" => Ok(StudioMode::Audio),
        "sim" => Ok(StudioMode::Sim),
        "dev" => Ok(StudioMode::Dev),
        "eda" => Ok(StudioMode::Eda),
        "geo" => Ok(StudioMode::Geo),
        _ => Err(err(line, format!("unknown mode '{s}'"))),
    }
}

fn mode_name(m: StudioMode) -> &'static str {
    match m {
        StudioMode::Model => "model",
        StudioMode::Paint => "paint",
        StudioMode::Engine => "engine",
        StudioMode::Edit => "edit",
        StudioMode::Cad => "cad",
        StudioMode::Media => "media",
        StudioMode::Audio => "audio",
        StudioMode::Sim => "sim",
        StudioMode::Dev => "dev",
        StudioMode::Eda => "eda",
        StudioMode::Geo => "geo",
    }
}

fn parse_theme(s: &str, line: usize) -> Result<StudioTheme, ScriptError> {
    match s.to_ascii_lowercase().as_str() {
        "dark" | "dark_forge" => Ok(StudioTheme::DarkForge),
        "daylight" | "daylight_cad" => Ok(StudioTheme::DaylightCad),
        "high_contrast" => Ok(StudioTheme::HighContrast),
        _ => Err(err(line, format!("unknown theme '{s}'"))),
    }
}

fn theme_name(t: StudioTheme) -> &'static str {
    match t {
        StudioTheme::DarkForge => "dark",
        StudioTheme::DaylightCad => "daylight",
        StudioTheme::HighContrast => "high_contrast",
    }
}

fn parse_kind(s: &str, line: usize) -> Result<AssetKind, ScriptError> {
    match s.to_ascii_lowercase().as_str() {
        "texture" => Ok(AssetKind::Texture),
        "mesh" => Ok(AssetKind::Mesh),
        "material" => Ok(AssetKind::Material),
        "brep" | "breppart" => Ok(AssetKind::BrepPart),
        "scene" => Ok(AssetKind::Scene),
        "script" => Ok(AssetKind::Script),
        "audio" => Ok(AssetKind::Audio),
        "generic" => Ok(AssetKind::Generic),
        _ => Err(err(line, format!("unknown asset kind '{s}'"))),
    }
}

fn parse_studio(s: &str, line: usize) -> Result<StudioId, ScriptError> {
    match s.to_ascii_lowercase().as_str() {
        "dcc" => Ok(StudioId::Dcc),
        "image" | "image_texture" => Ok(StudioId::ImageTexture),
        "cad" => Ok(StudioId::Cad),
        "media" => Ok(StudioId::Media),
        "audio" => Ok(StudioId::Audio),
        "sim" | "sim_analysis" => Ok(StudioId::SimAnalysis),
        "dev" | "dev_selfhost" => Ok(StudioId::DevSelfHost),
        "eda" => Ok(StudioId::Eda),
        "geo" => Ok(StudioId::Geo),
        _ => Err(err(line, format!("unknown studio '{s}'"))),
    }
}

fn parse_f64(s: &str, field: &str, line: usize) -> Result<f64, ScriptError> {
    let v: f64 = s
        .parse()
        .map_err(|_| err(line, format!("invalid number for {field}: '{s}'")))?;
    if !v.is_finite() {
        return Err(err(line, format!("non-finite number for {field}: '{s}'")));
    }
    Ok(v)
}

/// Executes a multi-line script against `StudioWorkspace`, returning recorded query outputs.
pub fn exec_script(ws: &mut StudioWorkspace, script: &str) -> Result<ScriptOutput, ScriptError> {
    let mut output = ScriptOutput::default();

    for (idx, raw_line) in script.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let op = tokens[0];

        match op {
            "switch_mode" => {
                if tokens.len() != 2 {
                    return Err(err(line_no, "usage: switch_mode <mode>"));
                }
                ws.switch_mode(parse_mode(tokens[1], line_no)?);
            }
            "set_theme" => {
                if tokens.len() != 2 {
                    return Err(err(line_no, "usage: set_theme <theme>"));
                }
                ws.set_theme(parse_theme(tokens[1], line_no)?);
            }
            "rebind_key" => {
                if tokens.len() != 3 {
                    return Err(err(line_no, "usage: rebind_key <key> <action>"));
                }
                if let Some(refused) = ws.rebind_key(tokens[1], tokens[2]) {
                    return Err(err(line_no, refused.to_string()));
                }
            }
            "focus_asset" => {
                if tokens.len() != 5 {
                    return Err(err(line_no, "usage: focus_asset <uri> <x> <y> <z>"));
                }
                let x = parse_f64(tokens[2], "x", line_no)?;
                let y = parse_f64(tokens[3], "y", line_no)?;
                let z = parse_f64(tokens[4], "z", line_no)?;
                ws.focus_asset(tokens[1], [x, y, z]);
            }
            "create_asset" => {
                if tokens.len() < 4 {
                    return Err(err(
                        line_no,
                        "usage: create_asset <uri> <kind> <payload...>",
                    ));
                }
                let kind = parse_kind(tokens[2], line_no)?;
                let payload = tokens[3..].join(" ").into_bytes();
                ws.context
                    .doc
                    .db
                    .upsert(tokens[1], kind, payload, BTreeMap::new());
            }
            "publish_cad" => {
                if tokens.len() != 6 {
                    return Err(err(
                        line_no,
                        "usage: publish_cad <part_id> <lx> <ly> <lz> <steel|aluminum>",
                    ));
                }
                let lx = parse_f64(tokens[2], "lx", line_no)?;
                let ly = parse_f64(tokens[3], "ly", line_no)?;
                let lz = parse_f64(tokens[4], "lz", line_no)?;
                let mat = match tokens[5].to_ascii_lowercase().as_str() {
                    "steel" => MaterialSpec::structural_steel(),
                    "aluminum" | "al" => MaterialSpec::aluminum_6061(),
                    other => return Err(err(line_no, format!("unknown material '{other}'"))),
                };
                ws.context
                    .doc
                    .publish_cad_part(tokens[1], [lx, ly, lz], mat, 64, 120)
                    .map_err(|e| err(line_no, e.to_string()))?;
            }
            "attach_fem" => {
                if tokens.len() != 6 {
                    return Err(err(
                        line_no,
                        "usage: attach_fem <part_id> <von_mises_pa> <sf> <disp_m> <freq_hz>",
                    ));
                }
                let vm = parse_f64(tokens[2], "von_mises_pa", line_no)?;
                let sf = parse_f64(tokens[3], "safety_factor", line_no)?;
                let disp = parse_f64(tokens[4], "max_displacement_m", line_no)?;
                let hz = parse_f64(tokens[5], "natural_freq_hz", line_no)?;
                ws.context
                    .doc
                    .attach_fem_result(
                        tokens[1],
                        FemAnalysisPayload {
                            max_von_mises_pa: vm,
                            safety_factor: Some(sf),
                            max_displacement_m: disp,
                            natural_freq_hz: Some(hz),
                        },
                    )
                    .map_err(|e| err(line_no, e.to_string()))?;
            }
            "run_studio" => {
                if tokens.len() != 2 {
                    return Err(err(line_no, "usage: run_studio <studio>"));
                }
                let studio = parse_studio(tokens[1], line_no)?;
                execute_studio_preset(ws, studio).map_err(|e| err(line_no, e))?;
            }
            "set_audio_fx" => {
                if tokens.len() != 2 {
                    return Err(err(line_no, "usage: set_audio_fx <clean|warm|lowpass>"));
                }
                let fx = AudioMasterFx::parse(tokens[1]).map_err(|e| err(line_no, e))?;
                ws.interactive.audio.master_fx = fx;
            }
            "build_level" => {
                if tokens.len() < 2 {
                    return Err(err(line_no, "usage: build_level <brief...>"));
                }
                let brief = tokens[1..].join(" ");
                let built = ws
                    .build_level_with_agent(&brief)
                    .map_err(|e| err(line_no, e))?;
                let payload = format!(
                    "title={};entities={};assets={}",
                    built.title,
                    built.entities.len(),
                    built.asset_count
                )
                .into_bytes();
                ws.context.doc.db.upsert(
                    "level://scripted/latest",
                    AssetKind::Scene,
                    payload,
                    BTreeMap::new(),
                );
            }
            "query" => {
                if tokens.len() < 2 {
                    return Err(err(line_no, "usage: query <subject> [arg]"));
                }
                let (key, val) = eval_query(ws, &tokens[1..], line_no)?;
                output.queries.push((key, val));
            }
            _ => return Err(err(line_no, format!("unknown command '{op}'"))),
        }

        output.executed_commands += 1;
    }

    Ok(output)
}

fn eval_query(
    ws: &StudioWorkspace,
    args: &[&str],
    line_no: usize,
) -> Result<(String, String), ScriptError> {
    let key = args.join(" ");
    let val = match args[0] {
        "mode" => mode_name(ws.active_mode).to_string(),
        "theme" => theme_name(ws.theme).to_string(),
        "audio_fx" => ws.interactive.audio.master_fx.as_str().to_string(),
        "core_copies" => ws.context.core_copies.to_string(),
        "asset_count" => ws.context.doc.db.asset_count().to_string(),
        "camera" => {
            let [x, y, z] = ws.context.camera_pos;
            format!("{x:.3},{y:.3},{z:.3}")
        }
        "selected" => ws
            .context
            .selected_uri
            .clone()
            .ok_or_else(|| err(line_no, "no asset currently selected"))?,
        "key" => {
            if args.len() != 2 {
                return Err(err(line_no, "usage: query key <binding>"));
            }
            ws.resolve_key(args[1])
                .map_err(|e| err(line_no, e.to_string()))?
                .map(str::to_string)
                .ok_or_else(|| err(line_no, format!("unbound key '{}'", args[1])))?
        }
        "asset_version" => {
            if args.len() != 2 {
                return Err(err(line_no, "usage: query asset_version <uri>"));
            }
            let rec = ws
                .context
                .doc
                .db
                .get_by_uri(args[1])
                .ok_or_else(|| err(line_no, format!("missing asset '{}'", args[1])))?;
            rec.version.to_string()
        }
        "part_mass" => {
            if args.len() != 2 {
                return Err(err(line_no, "usage: query part_mass <part_id>"));
            }
            let part = ws
                .context
                .doc
                .get_part(args[1])
                .ok_or_else(|| err(line_no, format!("missing part '{}'", args[1])))?;
            format!("{:.6}", part.phys.mass_kg)
        }
        "part_sf" => {
            if args.len() != 2 {
                return Err(err(line_no, "usage: query part_sf <part_id>"));
            }
            let part = ws
                .context
                .doc
                .get_part(args[1])
                .ok_or_else(|| err(line_no, format!("missing part '{}'", args[1])))?;
            let fem = part
                .fem
                .as_ref()
                .ok_or_else(|| err(line_no, format!("part '{}' has no FEM result", args[1])))?;
            fem.safety_factor
                .map_or_else(|| "null".into(), |sf| format!("{sf:.4}"))
        }
        other => return Err(err(line_no, format!("unknown query '{other}'"))),
    };
    Ok((key, val))
}
