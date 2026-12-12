//! Load a scenario from inline `.bsn` text, a path, a small JSON spec, or the builtin cube.

use super::{
    finish_params, json_f64, object, read_text, sha256_hex, take_bool, take_string, AgentError,
    MAX_BSN_BYTES, MAX_CSV_INLINE, MAX_SPEC_BEAMS, MAX_SPEC_NODES,
};
use crash_sim::format::{self, Body};
use crash_sim::{Config, Sim};
use super::json_compat::{json, Map, Value};
use std::path::Path;

pub(crate) enum Loaded {
    Cube,
    /// A parsed body, the source label, and the exact text that was parsed.
    /// `Body` is boxed: the struct is hundreds of bytes and the cube variant is not.
    Body {
        body: Box<Body>,
        source: &'static str,
        text: String,
    },
}

pub(crate) fn describe(params: &Value, root: &Path) -> Result<Value, AgentError> {
    let mut map = object(params)?;
    let loaded = take_scenario(&mut map, root)?;
    let include_text = take_bool(&mut map, "include_text")?.unwrap_or(false);
    finish_params(&map)?;
    match loaded {
        Loaded::Cube => {
            if include_text {
                return Err(AgentError::params(
                    "include_text does not apply to the builtin cube; it has no .bsn text",
                ));
            }
            cube_summary()
        }
        Loaded::Body { body, source, text } => body_summary(&body, source, &text, include_text),
    }
}

pub(crate) fn take_scenario(
    map: &mut Map<String, Value>,
    root: &Path,
) -> Result<Loaded, AgentError> {
    let keys = ["bsn", "path", "spec", "builtin"];
    let present: Vec<&str> = keys
        .iter()
        .copied()
        .filter(|key| map.contains_key(*key))
        .collect();
    if present.len() != 1 {
        return Err(AgentError::params(
            "give exactly one of bsn, path, spec or builtin",
        ));
    }
    match present[0] {
        "builtin" => {
            let name = take_string(map, "builtin")?.unwrap_or_default();
            if name != "cube" {
                return Err(AgentError::params(
                    "builtin must be \"cube\" (the default node-beam cube)",
                ));
            }
            Ok(Loaded::Cube)
        }
        "bsn" => {
            let text = take_string(map, "bsn")?.unwrap_or_default();
            parse_body("bsn", text)
        }
        "path" => {
            let rel = take_string(map, "path")?.unwrap_or_default();
            // Reject escape and secret names before the suffix check, so `.env` is not
            // reported as a mere wrong extension.
            super::resolve(root, &rel)?;
            if !rel.ends_with(".bsn") {
                return Err(AgentError::params("path must end in .bsn"));
            }
            let text = read_text(root, &rel, MAX_BSN_BYTES)?;
            parse_body("path", text)
        }
        "spec" => {
            let spec = map.remove("spec").unwrap_or(Value::Null);
            let text = spec_to_bsn(&spec)?;
            parse_body("spec", text)
        }
        _ => unreachable!("present is one of the four keys"),
    }
}

fn parse_body(source: &'static str, text: String) -> Result<Loaded, AgentError> {
    if text.len() > MAX_BSN_BYTES {
        return Err(AgentError::params(format!(
            "scenario text is {} bytes; the limit is {MAX_BSN_BYTES}",
            text.len()
        )));
    }
    let body = format::parse(&text).map_err(|e| AgentError::params(format!("scenario: {e}")))?;
    Ok(Loaded::Body {
        body: Box::new(body),
        source,
        text,
    })
}

fn cube_summary() -> Result<Value, AgentError> {
    let sim = Sim::new(Config::default());
    let mass = sim.mass.iter().sum::<f64>();
    Ok(json!({
        "source": "cube",
        "nodes": sim.pos.len(),
        "beams": sim.beams.len(),
        "mass_kg": json_f64(mass)?,
        "wheel_mass_kg": json_f64(0.0)?,
        "materials": [],
        "groups": [],
        "planes": 0,
        "wheels": 0,
        "welds": 0,
        "cuts": 0,
        "solids": 0,
        "tets": 0,
        "note": "the builtin cube is Config::default (8 nodes, 28 beams). The ground plane is added by the solver. Drop height and tilt are run settings, not part of this description."
    }))
}

fn body_summary(
    body: &Body,
    source: &str,
    text: &str,
    include_text: bool,
) -> Result<Value, AgentError> {
    let canonical = format::write(body);
    let header = canonical.lines().next().unwrap_or("").to_string();
    let mass = body.nodes.iter().map(|n| n.mass).sum::<f64>();
    let wheel_mass = body.wheels.iter().map(|w| w.mass).sum::<f64>();
    let mut out = json!({
        "source": source,
        "nodes": body.nodes.len(),
        "beams": body.beams.len(),
        "mass_kg": json_f64(mass)?,
        "wheel_mass_kg": json_f64(wheel_mass)?,
        "materials": body.materials.iter().map(|m| m.name.clone()).collect::<Vec<_>>(),
        "groups": body.groups.iter().map(|g| g.name.clone()).collect::<Vec<_>>(),
        "planes": body.planes.len(),
        "wheels": body.wheels.len(),
        "welds": body.welds.len(),
        "cuts": body.cuts.len(),
        "solids": body.solids.len(),
        "tets": body.tets.len(),
        "header": header,
        "input_sha256": sha256_hex(text.as_bytes()),
        "canonical_sha256": sha256_hex(canonical.as_bytes()),
        "canonical_bytes": canonical.len(),
    });
    if include_text {
        if canonical.len() <= MAX_CSV_INLINE {
            super::json_compat::set(&mut out, "canonical_bsn", Value::String(canonical));
        } else {
            super::json_compat::set(&mut out, "canonical_omitted", Value::Bool(true));
        }
    }
    Ok(out)
}

fn spec_to_bsn(spec: &Value) -> Result<String, AgentError> {
    let map = spec
        .as_object()
        .ok_or_else(|| AgentError::params("spec must be an object"))?;
    let allowed = [
        "materials",
        "nodes",
        "beams",
        "groups",
        "velocities",
        "planes",
    ];
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(AgentError::params(format!(
                "spec.{key} is not part of a node-beam scenario; pass a .bsn file for cars, welds, cuts or tets"
            )));
        }
    }
    let mut text = String::from("bsn 1\n");
    if let Some(materials) = map.get("materials") {
        for (i, item) in array(materials, "spec.materials")?.iter().enumerate() {
            text.push_str(&material_line(item, i)?);
        }
    }
    let nodes_value = map
        .get("nodes")
        .ok_or_else(|| AgentError::params("spec.nodes is required"))?;
    let nodes = array(nodes_value, "spec.nodes")?;
    if nodes.is_empty() {
        return Err(AgentError::params("spec.nodes must list at least one node"));
    }
    if nodes.len() > MAX_SPEC_NODES {
        return Err(AgentError::params(format!(
            "spec.nodes has {} entries; the limit is {MAX_SPEC_NODES}",
            nodes.len()
        )));
    }
    for (i, item) in nodes.iter().enumerate() {
        text.push_str(&node_line(item, i)?);
    }
    let beams = optional_array(map.get("beams"), "spec.beams")?;
    if beams.len() > MAX_SPEC_BEAMS {
        return Err(AgentError::params(format!(
            "spec.beams has {} entries; the limit is {MAX_SPEC_BEAMS}",
            beams.len()
        )));
    }
    for (i, item) in beams.iter().enumerate() {
        text.push_str(&beam_line(item, i)?);
    }
    for (i, item) in optional_array(map.get("groups"), "spec.groups")?
        .iter()
        .enumerate()
    {
        text.push_str(&group_line(item, i)?);
    }
    for (i, item) in optional_array(map.get("velocities"), "spec.velocities")?
        .iter()
        .enumerate()
    {
        text.push_str(&velocity_line(item, i)?);
    }
    for (i, item) in optional_array(map.get("planes"), "spec.planes")?
        .iter()
        .enumerate()
    {
        text.push_str(&plane_line(item, i)?);
    }
    Ok(text)
}

fn array<'a>(value: &'a Value, what: &str) -> Result<&'a [Value], AgentError> {
    value
        .as_array()
        .ok_or_else(|| AgentError::params(format!("{what} must be an array")))
}

fn optional_array<'a>(value: Option<&'a Value>, what: &str) -> Result<&'a [Value], AgentError> {
    match value {
        None => Ok(&[]),
        Some(v) => array(v, what),
    }
}

fn item_object<'a>(
    value: &'a Value,
    what: &str,
    index: usize,
) -> Result<&'a Map<String, Value>, AgentError> {
    value
        .as_object()
        .ok_or_else(|| AgentError::params(format!("{what}[{index}] must be an object")))
}

fn req_f64(map: &Map<String, Value>, key: &str, what: &str) -> Result<f64, AgentError> {
    match map.get(key) {
        Some(v @ (Value::Float(_) | Value::Int(_))) => v
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| AgentError::params(format!("{what}.{key} must be a finite number"))),
        Some(_) => Err(AgentError::params(format!("{what}.{key} must be a number"))),
        None => Err(AgentError::params(format!("{what}.{key} is required"))),
    }
}

fn opt_f64_key(map: &Map<String, Value>, key: &str, what: &str) -> Result<Option<f64>, AgentError> {
    match map.get(key) {
        None => Ok(None),
        Some(v @ (Value::Float(_) | Value::Int(_))) => v
            .as_f64()
            .filter(|v| v.is_finite())
            .map(Some)
            .ok_or_else(|| AgentError::params(format!("{what}.{key} must be a finite number"))),
        Some(_) => Err(AgentError::params(format!("{what}.{key} must be a number"))),
    }
}

fn req_name(map: &Map<String, Value>, key: &str, what: &str) -> Result<String, AgentError> {
    match map.get(key) {
        Some(Value::String(s)) if is_name(s) => Ok(s.clone()),
        Some(Value::String(_)) => Err(AgentError::params(format!(
            "{what}.{key} must be a name (letters, digits and _, starting with a letter or _)"
        ))),
        Some(_) => Err(AgentError::params(format!("{what}.{key} must be a string"))),
        None => Err(AgentError::params(format!("{what}.{key} is required"))),
    }
}

fn req_id(map: &Map<String, Value>, key: &str, what: &str) -> Result<u32, AgentError> {
    match map.get(key) {
        Some(v @ (Value::Int(_) | Value::Float(_))) => v.as_u64()
            .filter(|v| *v <= u32::MAX as u64)
            .map(|v| v as u32)
            .ok_or_else(|| AgentError::params(format!("{what}.{key} must be an integer node id"))),
        Some(_) => Err(AgentError::params(format!("{what}.{key} must be a number"))),
        None => Err(AgentError::params(format!("{what}.{key} is required"))),
    }
}

fn id_list(map: &Map<String, Value>, key: &str, what: &str) -> Result<Vec<u32>, AgentError> {
    let values = map
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| AgentError::params(format!("{what}.{key} must be an array of node ids")))?;
    if values.is_empty() {
        return Err(AgentError::params(format!(
            "{what}.{key} must list at least one node id"
        )));
    }
    let mut ids = Vec::with_capacity(values.len());
    for value in values {
        let id = value
            .as_u64()
            .filter(|v| *v <= u32::MAX as u64)
            .ok_or_else(|| {
                AgentError::params(format!("{what}.{key} must contain integer node ids"))
            })?;
        ids.push(id as u32);
    }
    Ok(ids)
}

fn is_name(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn num(value: f64) -> String {
    super::json_compat::json_string(&super::json_compat::IntoJson::into_json(value))
}

fn reject_unknown(
    map: &Map<String, Value>,
    allowed: &[&str],
    what: &str,
) -> Result<(), AgentError> {
    if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(AgentError::params(format!("unknown {what}.{key}")));
    }
    Ok(())
}

fn material_line(value: &Value, index: usize) -> Result<String, AgentError> {
    let what = "spec.materials";
    let map = item_object(value, what, index)?;
    reject_unknown(
        map,
        &[
            "name",
            "stiffness",
            "damping",
            "yield_strain",
            "break_strain",
            "unload_return",
            "fail_force",
        ],
        &format!("{what}[{index}]"),
    )?;
    let name = req_name(map, "name", &format!("{what}[{index}]"))?;
    let stiffness = req_f64(map, "stiffness", &format!("{what}[{index}]"))?;
    let damping = req_f64(map, "damping", &format!("{what}[{index}]"))?;
    let mut line = format!(
        "material {name} stiffness {} damping {}",
        num(stiffness),
        num(damping)
    );
    for key in [
        "yield_strain",
        "break_strain",
        "unload_return",
        "fail_force",
    ] {
        if let Some(value) = opt_f64_key(map, key, &format!("{what}[{index}]"))? {
            line.push(' ');
            line.push_str(key);
            line.push(' ');
            line.push_str(&num(value));
        }
    }
    line.push('\n');
    Ok(line)
}

fn node_line(value: &Value, index: usize) -> Result<String, AgentError> {
    let what = "spec.nodes";
    let map = item_object(value, what, index)?;
    reject_unknown(
        map,
        &["id", "x", "y", "z", "mass"],
        &format!("{what}[{index}]"),
    )?;
    let label = format!("{what}[{index}]");
    let id = req_id(map, "id", &label)?;
    let x = req_f64(map, "x", &label)?;
    let y = req_f64(map, "y", &label)?;
    let z = req_f64(map, "z", &label)?;
    let mass = req_f64(map, "mass", &label)?;
    Ok(format!(
        "node {id} {} {} {} mass {}\n",
        num(x),
        num(y),
        num(z),
        num(mass)
    ))
}

fn beam_line(value: &Value, index: usize) -> Result<String, AgentError> {
    let what = "spec.beams";
    let map = item_object(value, what, index)?;
    reject_unknown(
        map,
        &["a", "b", "material", "rest"],
        &format!("{what}[{index}]"),
    )?;
    let label = format!("{what}[{index}]");
    let a = req_id(map, "a", &label)?;
    let b = req_id(map, "b", &label)?;
    let material = req_name(map, "material", &label)?;
    let mut line = format!("beam {a} {b} {material}");
    if let Some(rest) = opt_f64_key(map, "rest", &label)? {
        line.push_str(" rest ");
        line.push_str(&num(rest));
    }
    line.push('\n');
    Ok(line)
}

fn group_line(value: &Value, index: usize) -> Result<String, AgentError> {
    let what = "spec.groups";
    let map = item_object(value, what, index)?;
    reject_unknown(map, &["name", "nodes"], &format!("{what}[{index}]"))?;
    let label = format!("{what}[{index}]");
    let name = req_name(map, "name", &label)?;
    let ids = id_list(map, "nodes", &label)?;
    let mut line = format!("group {name}");
    for id in ids {
        line.push(' ');
        line.push_str(&id.to_string());
    }
    line.push('\n');
    Ok(line)
}

fn velocity_line(value: &Value, index: usize) -> Result<String, AgentError> {
    let what = "spec.velocities";
    let map = item_object(value, what, index)?;
    reject_unknown(map, &["group", "x", "y", "z"], &format!("{what}[{index}]"))?;
    let label = format!("{what}[{index}]");
    let group = req_name(map, "group", &label)?;
    let x = req_f64(map, "x", &label)?;
    let y = req_f64(map, "y", &label)?;
    let z = req_f64(map, "z", &label)?;
    Ok(format!(
        "velocity {group} {} {} {}\n",
        num(x),
        num(y),
        num(z)
    ))
}

fn plane_line(value: &Value, index: usize) -> Result<String, AgentError> {
    let what = "spec.planes";
    let map = item_object(value, what, index)?;
    reject_unknown(
        map,
        &["px", "py", "pz", "nx", "ny", "nz"],
        &format!("{what}[{index}]"),
    )?;
    let label = format!("{what}[{index}]");
    let px = req_f64(map, "px", &label)?;
    let py = req_f64(map, "py", &label)?;
    let pz = req_f64(map, "pz", &label)?;
    let nx = req_f64(map, "nx", &label)?;
    let ny = req_f64(map, "ny", &label)?;
    let nz = req_f64(map, "nz", &label)?;
    Ok(format!(
        "plane {} {} {} {} {} {}\n",
        num(px),
        num(py),
        num(pz),
        num(nx),
        num(ny),
        num(nz)
    ))
}
