//! One pass from a car file to a video.
//!
//! Model the nose (Stage 5), run that edited body in a studio session (Stages 6 and 11),
//! render each step with a camera (Stage 9), and encode the frames with FFmpeg. The extruded
//! vertices are nodes of the body that is stepped, and those nodes are what the camera films.
//! Those nodes and beams come from `skin::compile`, the same coupling a free mesh uses.
//! The stage 4 rasterizer is not in this repo, so the picture is the viewport.

use crate::format::{self, Body};
use crate::mesh::{self, Editor};
use crate::replay::{self, Camera};
use crate::skin::{self, MassFrom, Spec};
use crate::studio::Studio;
use crash_sim_core::vec3::Vec3;
use crash_sim_core::Config;
use std::fs;
use std::path::Path;
use std::time::Instant;

/// What one pass produced, with the time each part took.
#[derive(Clone, Debug)]
pub struct Report {
    pub mesh_text: String,
    pub nose_m: f64,
    pub steps: u32,
    pub min_y_m: (f64, f64),
    pub max_x_m: (f64, f64),
    pub model_ms: f64,
    pub sim_ms: f64,
    pub render_ms: f64,
    pub encode_ms: f64,
    pub frames: Vec<Vec<u8>>,
    pub mp4: Vec<u8>,
    /// Sim indices of the vertices the extrude added.
    pub nose_nodes: Vec<usize>,
    /// Node positions at the start of the run, and after the last step.
    pub start_positions: Vec<Vec3>,
    pub end_positions: Vec<Vec3>,
}

/// Extrude the nose, crash the car, render it, and write an MP4.
pub fn run(
    path: impl AsRef<Path>,
    cfg: Config,
    steps: u32,
    camera: &Camera,
    fps: u32,
    extrude_m: f64,
) -> Result<Report, String> {
    let path = path.as_ref();
    let model_started = Instant::now();
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let body = format::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let (body, mesh_text, nose_nodes) = body_with_extruded_nose(&body, extrude_m)?;
    let nose_m = nose_of(&mesh::parse_mesh(&mesh_text)?);
    let model_ms = model_started.elapsed().as_secs_f64() * 1.0e3;

    let mut studio = Studio::open_car_body(path.display().to_string(), &body, cfg)?;
    let start_positions = studio.positions().to_vec();
    let mut positions = vec![start_positions.clone()];
    let sim_started = Instant::now();
    for _ in 0..steps {
        studio.run(1)?;
        positions.push(studio.positions().to_vec());
    }
    let sim_ms = sim_started.elapsed().as_secs_f64() * 1.0e3;

    let render_started = Instant::now();
    let mut frames = Vec::with_capacity(positions.len());
    for frame in &positions {
        frames.push(camera.render(frame)?);
    }
    let render_ms = render_started.elapsed().as_secs_f64() * 1.0e3;

    let encode_started = Instant::now();
    let mp4 = replay::encode_mp4(&frames, camera.width, camera.height, fps)?;
    let encode_ms = encode_started.elapsed().as_secs_f64() * 1.0e3;

    let (min_y_m, max_x_m) = ends(&studio);
    let end_positions = studio.positions().to_vec();
    Ok(Report {
        mesh_text,
        nose_m,
        steps,
        min_y_m,
        max_x_m,
        model_ms,
        sim_ms,
        render_ms,
        encode_ms,
        frames,
        mp4,
        nose_nodes,
        start_positions,
        end_positions,
    })
}

/// The car, plus one node per vertex the extrude added. `skin::compile` gives the new
/// nodes the mass and the group membership of the vertex they were pulled from, and each
/// new edge is a beam of the chassis material (or the body's first material).
fn body_with_extruded_nose(
    body: &Body,
    distance: f64,
) -> Result<(Body, String, Vec<usize>), String> {
    let skin = mesh::car_body(body)?;
    let mut editor = Editor::new(skin);
    let n = body.nodes.len();
    if editor.mesh().pos.len() != n {
        return Err("the skin does not have one vertex per chassis node".into());
    }
    let max_x = editor
        .mesh()
        .pos
        .iter()
        .map(|p| p.x)
        .fold(f64::NEG_INFINITY, f64::max);
    let front: Vec<usize> = (0..editor.mesh().faces.len())
        .filter(|&i| {
            let c = editor.mesh().face_centroid(i);
            let n = editor.mesh().face_normal(i);
            match (c, n) {
                (Some(c), Some(n)) => (c.x - max_x).abs() < 1.0e-9 && n.x > 0.9,
                _ => false,
            }
        })
        .collect();
    if front.is_empty() {
        return Err("the car body has no front face".into());
    }
    editor.select(&front)?;
    editor.extrude_selected(distance)?;
    for (i, node) in body.nodes.iter().enumerate() {
        if editor.mesh().pos[i] != node.pos {
            return Err(format!("extrude moved chassis node {i}"));
        }
    }
    let material = body
        .materials
        .iter()
        .find(|m| m.name == "chassis")
        .or_else(|| body.materials.first())
        .ok_or("the body has no material")?
        .name
        .clone();
    let coupled = skin::compile(
        &editor,
        &Spec {
            chassis: Some(body),
            mass: MassFrom::Inherit,
            beam_material: &material,
            materials: &[],
        },
    )?;
    let nose_nodes: Vec<usize> = (n..editor.mesh().pos.len())
        .map(|i| coupled.vertex_node[i])
        .collect();
    if nose_nodes.is_empty() {
        return Err("the extrude added no vertices".into());
    }
    Ok((coupled.body, mesh::write_mesh(editor.mesh()), nose_nodes))
}

fn nose_of(mesh: &mesh::Mesh) -> f64 {
    mesh.pos
        .iter()
        .map(|p| p.x)
        .fold(f64::NEG_INFINITY, f64::max)
}

fn ends(studio: &Studio) -> ((f64, f64), (f64, f64)) {
    let mut ys = Vec::new();
    let mut xs = Vec::new();
    for line in studio.log() {
        ys.push(field(line, "min_y="));
        xs.push(field(line, "max_x="));
    }
    (
        (*ys.first().unwrap_or(&0.0), *ys.last().unwrap_or(&0.0)),
        (*xs.first().unwrap_or(&0.0), *xs.last().unwrap_or(&0.0)),
    )
}

fn field(line: &str, key: &str) -> f64 {
    line.split(key)
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(f64::NAN)
}
