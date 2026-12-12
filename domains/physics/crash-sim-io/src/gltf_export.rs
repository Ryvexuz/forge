//! glTF 2.0 frames of a deformed body, for Broadsword graphics v2.
//!
//! The renderer and this crate meet only through the file. `load_gltf` on Broadsword
//! `render-master` (merge `78fd6a3`) reads one static triangle mesh: positions, normals,
//! indices and a metallic-roughness material. It ignores animations, skins, morphs and
//! lights, so each output step is its own `.gltf` with the buffer embedded as a data URI.
//! The directory player on that branch (`src/dir_play.rs`, PR #5 merge `191b3f4`, PR #8
//! merge `238a9c2`) reads `manifest.txt` in the `gltf-replay 1` grammar and opens
//! `frame_NNNNNN.gltf` only up to the manifest's frame count.
//! Nothing here writes back into the solver.

use crate::mesh::{FaceMaterial, Mesh};
use crate::replay::Replay;
use crash_sim_core::vec3::Vec3;
use crash_sim_core::{step_count, Body, Sim};
use std::path::Path;

/// Text header of [`GltfReplay::manifest`].
pub const MANIFEST_HEADER: &str = "gltf-replay 1";
/// `asset.generator`. The same words as [`MANIFEST_HEADER`].
pub const GENERATOR: &str = "crash-sim gltf-replay 1";

/// Plain-paint metalness. Chosen so the skin is a dielectric, not fitted to a car.
pub const PAINT_METALLIC: f64 = 0.0;
/// Plain-paint roughness, in 0..=1. Chosen, not measured.
pub const PAINT_ROUGHNESS: f64 = 0.5;
/// Beam-strut metalness. Chosen so a strut is a metal next to the dielectric skin.
pub const BEAM_METALLIC: f64 = 1.0;
/// Beam-strut roughness. Chosen, not measured.
pub const BEAM_ROUGHNESS: f64 = 0.35;
/// Linear base colour of a beam strut (a cool grey). Chosen, not measured.
pub const BEAM_COLOR: [f64; 3] = [0.55, 0.56, 0.58];
/// Default strut radius (m) when the export draws beams.
pub const DEFAULT_BEAM_RADIUS: f64 = 0.02;
/// Largest accepted strut radius (m).
pub const MAX_BEAM_RADIUS: f64 = 1.0;
/// Largest frame count, including the pose at t = 0.
pub const MAX_FRAMES: usize = 2000;
/// Largest node count. A hostile body stays bounded.
pub const MAX_NODES: usize = 100_000;
/// Largest triangle count in one frame, before a broken beam is dropped.
pub const MAX_TRIANGLES: usize = 100_000;
/// Largest `frame_NNNNNN.gltf`, in bytes. The directory player refuses a larger file
/// before parsing it (`GLTF_REPLAY_MAX_FILE_BYTES` in `src/dir_play.rs`). A frame of
/// this many bytes is still accepted; one byte more is refused.
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// Metallic-roughness factors written into the file. Colours are linear, as glTF stores them.
#[derive(Clone, Debug, PartialEq)]
pub struct GltfMaterial {
    pub name: String,
    pub base_color: [f64; 4],
    pub metallic: f64,
    pub roughness: f64,
}

/// How the nodes are turned into triangles. Built once from the rest pose; each frame
/// only substitutes positions.
#[derive(Clone, Debug)]
pub struct Structure {
    name: &'static str,
    nodes: usize,
    kind: Kind,
}

#[derive(Clone, Debug)]
enum Kind {
    Faces(Vec<FacePrim>),
    Beams {
        ends: Vec<(u32, u32)>,
        radius: f64,
        material: GltfMaterial,
    },
}

#[derive(Clone, Debug)]
struct FacePrim {
    material: GltfMaterial,
    triangles: Vec<[u32; 3]>,
}

impl Structure {
    /// `skin` (axis-aligned lattice), `cube` (the bit-numbered 8-node cube), `beams`, or `mesh`.
    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn nodes(&self) -> usize {
        self.nodes
    }
}

/// One directory of frames.
#[derive(Clone, Debug, PartialEq)]
pub struct GltfReplay {
    pub dt: f64,
    /// `skin`, `cube`, `beams` or `mesh`.
    pub structure: String,
    pub nodes: usize,
    /// `gltf-replay 1` text. Ends with a newline.
    pub manifest: String,
    /// One self-contained `.gltf` document per frame, in order, each ending with a newline.
    pub frames: Vec<String>,
}

/// One stdout line: `frames=<n> structure=<name> dt=<seconds>`.
pub fn summary(replay: &GltfReplay) -> String {
    format!(
        "frames={} structure={} dt={}\n",
        replay.frames.len(),
        replay.structure,
        format_f64(replay.dt).unwrap_or_else(|_| replay.dt.to_string())
    )
}

/// Rest pose to a structure.
///
/// An axis-aligned rectangular lattice becomes its outer skin (`skin`), unless `force_beams`.
/// Eight nodes whose beams include the twelve edges of the bit-numbered cube become the six
/// outer faces (`cube`). Anything else becomes one triangular prism per beam (`beams`).
pub fn structure_from(
    rest: &[Vec3],
    beams: &[(u32, u32)],
    force_beams: bool,
    radius: f64,
) -> Result<Structure, String> {
    check_radius(radius)?;
    check_nodes(rest)?;
    check_beams(rest.len(), beams)?;
    if !force_beams {
        if let Ok(mesh) = crate::mesh::skin_from_lattice(rest) {
            return faces_structure("skin", rest.len(), &mesh);
        }
        if rest.len() == 8 && cube_edges_present(beams) {
            return faces_structure("cube", 8, &cube_mesh(rest));
        }
    }
    if beams.is_empty() {
        return Err("the body has no lattice skin and no beam to export".into());
    }
    let triangles = beams.len().saturating_mul(8);
    if triangles > MAX_TRIANGLES {
        return Err(format!(
            "too many triangles: {triangles} (at most {MAX_TRIANGLES})"
        ));
    }
    Ok(Structure {
        name: "beams",
        nodes: rest.len(),
        kind: Kind::Beams {
            ends: beams.to_vec(),
            radius,
            material: beam_material(),
        },
    })
}

/// An explicit triangle mesh. Vertices are the nodes, in order. The CLI does not read a
/// `.bsm`; this is the library path for a painted skin.
pub fn structure_from_mesh(mesh: &Mesh) -> Result<Structure, String> {
    check_nodes(&mesh.pos)?;
    if mesh.materials.len() != mesh.faces.len() {
        return Err(format!(
            "the mesh has {} faces and {} materials",
            mesh.faces.len(),
            mesh.materials.len()
        ));
    }
    for (fi, face) in mesh.faces.iter().enumerate() {
        if face.len() < 3 {
            return Err(format!("face {fi} has fewer than 3 vertices"));
        }
        for &i in face {
            if i as usize >= mesh.pos.len() {
                return Err(format!(
                    "face {fi} names vertex {i}, and the mesh has {} vertices",
                    mesh.pos.len()
                ));
            }
        }
    }
    faces_structure("mesh", mesh.pos.len(), mesh)
}

/// Step `sim` the same way `run_checked` does (the pose at t = 0, then one sample after each
/// `advance`) and encode every pose. On an unstable step nothing is returned.
pub fn export_sim(mut sim: Sim, force_beams: bool, radius: f64) -> Result<GltfReplay, String> {
    let steps = step_count(&sim.cfg);
    // `step_count` saturates at `u64::MAX` for a huge duration. The `+ 1` is the pose at
    // t = 0, and it has to be a checked add: a wrapping add in release would skip this
    // refusal and then loop `for _ in 0..u64::MAX`.
    let frames = frame_budget(steps)?;
    let beams = beam_pairs(&sim)?;
    let structure = structure_from(&sim.pos, &beams, force_beams, radius)?;
    let mut positions = Vec::with_capacity(frames);
    let mut broken = Vec::with_capacity(frames);
    positions.push(sim.pos.clone());
    broken.push(sim.broken.clone());
    for _ in 0..steps {
        sim.advance();
        if let Err(e) = sim.check() {
            return Err(format!("unstable at t = {:.4} s: {e}", sim.sample().t));
        }
        positions.push(sim.pos.clone());
        broken.push(sim.broken.clone());
    }
    assemble(structure, sim.cfg.dt, &positions, Some(&broken))
}

/// Pose `replay` on `body` without stepping. Node `i` of each frame is body node `i` in file
/// order. The rest pose (the file, not frame 0) decides skin, cube or beams, so a crushed
/// frame stays on the rest connectivity. `rpl 1` has no break list, so every beam that still
/// has length is drawn. A beam pinched to zero length is skipped.
pub fn export_replay(
    replay: &Replay,
    body: &Body,
    force_beams: bool,
    radius: f64,
) -> Result<GltfReplay, String> {
    if replay.frames.is_empty() {
        return Err("a replay needs at least one frame".into());
    }
    if replay.frames.len() > MAX_FRAMES {
        return Err(format!(
            "too many frames: {} (at most {MAX_FRAMES})",
            replay.frames.len()
        ));
    }
    let built = body.build();
    let beams = beam_pairs_from(&built.beams)?;
    let structure = structure_from(&built.pos, &beams, force_beams, radius)?;
    let got = replay.frames[0].len();
    if got != structure.nodes {
        return Err(format!(
            "the replay has {got} nodes, the body has {}",
            structure.nodes
        ));
    }
    assemble(structure, replay.dt, &replay.frames, None)
}

/// One frame. `broken` is the solver's per-beam flag (`true` means severed). A skin or cube
/// ignores it. A beam export drops a severed strut. `None` draws every beam.
pub fn frame_gltf(
    structure: &Structure,
    positions: &[Vec3],
    broken: Option<&[bool]>,
    frame: u64,
    dt: f64,
) -> Result<String, String> {
    check_frame(structure, positions)?;
    let prims = geometry(structure, positions, broken)?;
    let text = document(&prims, frame, dt, structure.name, structure.nodes)?;
    frame_within_player_limit(text.len())?;
    Ok(text)
}

/// The player's file cap. `len > MAX_FRAME_BYTES` matches `metadata.len() > cap` there:
/// a frame of exactly the cap is still playable.
fn frame_within_player_limit(bytes: usize) -> Result<(), String> {
    if bytes > MAX_FRAME_BYTES {
        Err(format!("frame is {bytes} bytes, above {MAX_FRAME_BYTES}"))
    } else {
        Ok(())
    }
}

/// Write `manifest.txt` and `frame_000000.gltf` onward. Creates `dir`. Overwrites those
/// names and leaves every other file in the directory alone, including a higher
/// `frame_NNNNNN.gltf` left by a longer run. A player stops at the manifest's frame count.
pub fn write_gltf_replay(dir: &Path, replay: &GltfReplay) -> Result<(), String> {
    if dir.exists() && !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let manifest = dir.join("manifest.txt");
    std::fs::write(&manifest, &replay.manifest)
        .map_err(|e| format!("cannot write {}: {e}", manifest.display()))?;
    for (i, frame) in replay.frames.iter().enumerate() {
        let path = dir.join(format!("frame_{i:06}.gltf"));
        std::fs::write(&path, frame)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Frames in the export, including the pose at t = 0. `steps` is `step_count`. A count that
/// does not fit, or that is above [`MAX_FRAMES`], is an error and is not stepped.
fn frame_budget(steps: u64) -> Result<usize, String> {
    let frames = match steps.checked_add(1) {
        Some(n) if n <= MAX_FRAMES as u64 => n,
        Some(n) => {
            return Err(format!("too many frames: {n} (at most {MAX_FRAMES})"));
        }
        None => {
            return Err(format!(
                "too many frames: step count does not fit (at most {MAX_FRAMES})"
            ));
        }
    };
    Ok(frames as usize)
}

fn assemble(
    structure: Structure,
    dt: f64,
    frames: &[Vec<Vec3>],
    broken: Option<&[Vec<bool>]>,
) -> Result<GltfReplay, String> {
    if !(dt.is_finite() && dt > 0.0) {
        return Err("replay dt must be a finite number greater than 0".into());
    }
    let mut encoded = Vec::with_capacity(frames.len());
    for (i, frame) in frames.iter().enumerate() {
        let mask = broken.map(|all| all[i].as_slice());
        encoded.push(frame_gltf(&structure, frame, mask, i as u64, dt)?);
    }
    let manifest = manifest_text(dt, frames.len(), structure.nodes, structure.name)?;
    Ok(GltfReplay {
        dt,
        structure: structure.name.to_string(),
        nodes: structure.nodes,
        manifest,
        frames: encoded,
    })
}

fn manifest_text(dt: f64, frames: usize, nodes: usize, structure: &str) -> Result<String, String> {
    Ok(format!(
        "{MANIFEST_HEADER}\ndt {}\nframes {frames}\nnodes {nodes}\nstructure {structure}\n",
        format_f64(dt)?
    ))
}

fn check_radius(radius: f64) -> Result<(), String> {
    if radius.is_finite() && radius > 0.0 && radius <= MAX_BEAM_RADIUS {
        Ok(())
    } else {
        Err(format!(
            "beam radius {radius} must be a finite number > 0 and <= {MAX_BEAM_RADIUS}"
        ))
    }
}

fn finite(p: Vec3) -> bool {
    p.x.is_finite() && p.y.is_finite() && p.z.is_finite()
}

fn check_nodes(rest: &[Vec3]) -> Result<(), String> {
    if rest.is_empty() {
        return Err("the body has no nodes".into());
    }
    if rest.len() > MAX_NODES {
        return Err(format!(
            "too many nodes: {} (at most {MAX_NODES})",
            rest.len()
        ));
    }
    if rest.iter().any(|p| !finite(*p)) {
        return Err("a rest position is not finite".into());
    }
    Ok(())
}

fn check_beams(nodes: usize, beams: &[(u32, u32)]) -> Result<(), String> {
    for (i, &(a, b)) in beams.iter().enumerate() {
        if a as usize >= nodes || b as usize >= nodes {
            return Err(format!("beam {i} names a node the body does not have"));
        }
        if a == b {
            return Err(format!("beam {i} joins a node to itself"));
        }
    }
    Ok(())
}

fn check_frame(structure: &Structure, positions: &[Vec3]) -> Result<(), String> {
    if positions.len() != structure.nodes {
        return Err(format!(
            "a frame has {} nodes, the structure has {}",
            positions.len(),
            structure.nodes
        ));
    }
    if positions.iter().any(|p| !finite(*p)) {
        return Err("a node position is not finite".into());
    }
    Ok(())
}

fn beam_pairs(sim: &Sim) -> Result<Vec<(u32, u32)>, String> {
    beam_pairs_from(&sim.beams)
}

fn beam_pairs_from(beams: &[crash_sim_core::Beam]) -> Result<Vec<(u32, u32)>, String> {
    let mut out = Vec::with_capacity(beams.len());
    for (i, b) in beams.iter().enumerate() {
        let a = u32::try_from(b.a)
            .map_err(|_| format!("beam {i} names a node index that does not fit in u32"))?;
        let c = u32::try_from(b.b)
            .map_err(|_| format!("beam {i} names a node index that does not fit in u32"))?;
        out.push((a, c));
    }
    Ok(out)
}

fn faces_structure(name: &'static str, nodes: usize, mesh: &Mesh) -> Result<Structure, String> {
    let prims = face_prims(mesh)?;
    let triangles: usize = prims.iter().map(|p| p.triangles.len()).sum();
    if triangles == 0 {
        return Err("the skin has no triangle".into());
    }
    if triangles > MAX_TRIANGLES {
        return Err(format!(
            "too many triangles: {triangles} (at most {MAX_TRIANGLES})"
        ));
    }
    Ok(Structure {
        name,
        nodes,
        kind: Kind::Faces(prims),
    })
}

fn face_prims(mesh: &Mesh) -> Result<Vec<FacePrim>, String> {
    if mesh.materials.len() != mesh.faces.len() {
        return Err(format!(
            "the skin has {} faces and {} materials",
            mesh.faces.len(),
            mesh.materials.len()
        ));
    }
    let mut prims: Vec<FacePrim> = Vec::new();
    for (fi, face) in mesh.faces.iter().enumerate() {
        if face.len() < 3 {
            return Err(format!("face {fi} has fewer than 3 vertices"));
        }
        let material = material_from_face(&mesh.materials[fi]);
        let mut triangles = Vec::with_capacity(face.len() - 2);
        for i in 1..face.len() - 1 {
            triangles.push([face[0], face[i], face[i + 1]]);
        }
        if let Some(existing) = prims.iter_mut().find(|p| p.material == material) {
            existing.triangles.extend(triangles);
        } else {
            prims.push(FacePrim {
                material,
                triangles,
            });
        }
    }
    let mut seen: Vec<String> = Vec::new();
    for (i, prim) in prims.iter_mut().enumerate() {
        if seen.iter().any(|s| s == &prim.material.name) {
            prim.material.name = format!("{}_{i}", prim.material.name);
        }
        seen.push(prim.material.name.clone());
    }
    Ok(prims)
}

fn material_from_face(m: &FaceMaterial) -> GltfMaterial {
    GltfMaterial {
        name: m.name.clone(),
        base_color: [m.paint.r, m.paint.g, m.paint.b, 1.0],
        metallic: PAINT_METALLIC,
        roughness: PAINT_ROUGHNESS,
    }
}

fn beam_material() -> GltfMaterial {
    GltfMaterial {
        name: "beam".into(),
        base_color: [BEAM_COLOR[0], BEAM_COLOR[1], BEAM_COLOR[2], 1.0],
        metallic: BEAM_METALLIC,
        roughness: BEAM_ROUGHNESS,
    }
}

/// Twelve edges of the bit-numbered cube: node `i` has x = bit 0, y = bit 1, z = bit 2.
fn cube_edges_present(beams: &[(u32, u32)]) -> bool {
    const EDGES: [(u32, u32); 12] = [
        (0, 1),
        (0, 2),
        (0, 4),
        (1, 3),
        (1, 5),
        (2, 3),
        (2, 6),
        (3, 7),
        (4, 5),
        (4, 6),
        (5, 7),
        (6, 7),
    ];
    EDGES.iter().all(|&(a, b)| {
        beams
            .iter()
            .any(|&(c, d)| (c == a && d == b) || (c == b && d == a))
    })
}

/// Six outward quads. Winding is counter-clockwise from outside on the untilted cube,
/// which a rigid motion of that cube preserves.
fn cube_mesh(rest: &[Vec3]) -> Mesh {
    const QUADS: [[u32; 4]; 6] = [
        [1, 3, 7, 5],
        [0, 4, 6, 2],
        [2, 6, 7, 3],
        [0, 1, 5, 4],
        [4, 5, 7, 6],
        [0, 2, 3, 1],
    ];
    Mesh {
        pos: rest.to_vec(),
        faces: QUADS.iter().map(|q| q.to_vec()).collect(),
        materials: vec![FaceMaterial::plain(); QUADS.len()],
    }
}

struct BuiltPrim {
    material: GltfMaterial,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    indices: Vec<u32>,
}

fn geometry(
    structure: &Structure,
    positions: &[Vec3],
    broken: Option<&[bool]>,
) -> Result<Vec<BuiltPrim>, String> {
    match &structure.kind {
        Kind::Faces(prims) => {
            let mut out = Vec::new();
            for prim in prims {
                let mut built = BuiltPrim {
                    material: prim.material.clone(),
                    positions: Vec::new(),
                    normals: Vec::new(),
                    indices: Vec::new(),
                };
                for tri in &prim.triangles {
                    let p = [
                        node_at(positions, tri[0])?,
                        node_at(positions, tri[1])?,
                        node_at(positions, tri[2])?,
                    ];
                    let Some(n) = unit_normal(p[0], p[1], p[2]) else {
                        continue;
                    };
                    push_triangle(&mut built, &p, n)?;
                }
                if !built.indices.is_empty() {
                    out.push(built);
                }
            }
            if out.is_empty() {
                return Err("the frame has no triangle".into());
            }
            Ok(out)
        }
        Kind::Beams {
            ends,
            radius,
            material,
        } => {
            if let Some(mask) = broken {
                if mask.len() != ends.len() {
                    return Err(format!(
                        "broken list has {} beams, the structure has {}",
                        mask.len(),
                        ends.len()
                    ));
                }
            }
            let mut built = BuiltPrim {
                material: material.clone(),
                positions: Vec::new(),
                normals: Vec::new(),
                indices: Vec::new(),
            };
            for (i, &(a, b)) in ends.iter().enumerate() {
                if broken.is_some_and(|mask| mask[i]) {
                    continue;
                }
                let pa = node_at(positions, a)?;
                let pb = node_at(positions, b)?;
                // A severed beam is already skipped. A beam pinched to zero length, or one
                // whose prism does not survive f32, is skipped the same way: one collapsed
                // strut must not throw away the beams that still have length.
                let Ok(tris) = prism(pa, pb, *radius) else {
                    continue;
                };
                append_prism(&mut built, &tris);
            }
            if built.indices.is_empty() {
                return Err("the frame has no triangle".into());
            }
            Ok(vec![built])
        }
    }
}

/// Eight triangles of one prism. `false` drops the whole prism (a zero-area face, or a
/// face that collapses when stored as f32) and leaves `built` unchanged.
fn append_prism(built: &mut BuiltPrim, tris: &[[Vec3; 3]; 8]) -> bool {
    let mut scratch = BuiltPrim {
        material: built.material.clone(),
        positions: Vec::new(),
        normals: Vec::new(),
        indices: Vec::new(),
    };
    for tri in tris {
        let Some(n) = unit_normal(tri[0], tri[1], tri[2]) else {
            return false;
        };
        if push_triangle(&mut scratch, tri, n).is_err() {
            return false;
        }
    }
    let Ok(base) = u32::try_from(built.positions.len()) else {
        return false;
    };
    let mut shifted = Vec::with_capacity(scratch.indices.len());
    for idx in &scratch.indices {
        let Some(n) = base.checked_add(*idx) else {
            return false;
        };
        shifted.push(n);
    }
    built.positions.append(&mut scratch.positions);
    built.normals.append(&mut scratch.normals);
    built.indices.extend(shifted);
    true
}

fn push_triangle(built: &mut BuiltPrim, p: &[Vec3; 3], n: Vec3) -> Result<(), String> {
    let base = u32::try_from(built.positions.len())
        .map_err(|_| "too many vertices for a u32 index".to_string())?;
    let mut stored = [[0.0f32; 3]; 3];
    for k in 0..3 {
        stored[k] = f32_vec(p[k])?;
        built.positions.push(stored[k]);
        built.normals.push(f32_vec(n)?);
    }
    if stored[0] == stored[1] || stored[1] == stored[2] || stored[0] == stored[2] {
        return Err("a triangle collapsed when stored as f32".into());
    }
    built.indices.extend_from_slice(&[base, base + 1, base + 2]);
    Ok(())
}

fn node_at(positions: &[Vec3], i: u32) -> Result<Vec3, String> {
    positions
        .get(i as usize)
        .copied()
        .ok_or_else(|| format!("node index {i} is outside the frame"))
}

fn unit_normal(a: Vec3, b: Vec3, c: Vec3) -> Option<Vec3> {
    (b - a).cross(c - a).try_normalize_scaled()
}

fn f32_vec(p: Vec3) -> Result<[f32; 3], String> {
    let o = [p.x as f32, p.y as f32, p.z as f32];
    if o.iter().all(|c| c.is_finite()) {
        Ok(o)
    } else {
        Err("a position does not fit in f32".into())
    }
}

fn prism(a: Vec3, b: Vec3, radius: f64) -> Result<[[Vec3; 3]; 8], String> {
    let dir = (b - a).try_normalize_scaled().ok_or("has zero length")?;
    let axis = if dir.x.abs() <= dir.y.abs() && dir.x.abs() <= dir.z.abs() {
        Vec3::new(1.0, 0.0, 0.0)
    } else if dir.y.abs() <= dir.z.abs() {
        Vec3::new(0.0, 1.0, 0.0)
    } else {
        Vec3::new(0.0, 0.0, 1.0)
    };
    let u = dir.cross(axis).try_normalize_scaled().ok_or("has no cross section")?;
    let v = dir.cross(u);
    let s = 3.0_f64.sqrt() * 0.5;
    let p0 = u * radius;
    let p1 = u * (-0.5 * radius) + v * (s * radius);
    let p2 = u * (-0.5 * radius) + v * (-s * radius);
    let a0 = a + p0;
    let a1 = a + p1;
    let a2 = a + p2;
    let b0 = b + p0;
    let b1 = b + p1;
    let b2 = b + p2;
    let side = |q0, q1, q2, q3, hint| [wind([q0, q1, q2], hint), wind([q0, q2, q3], hint)];
    let s01 = side(a0, b0, b1, a1, p0 + p1);
    let s12 = side(a1, b1, b2, a2, p1 + p2);
    let s20 = side(a2, b2, b0, a0, p2 + p0);
    Ok([
        wind([a0, a2, a1], -dir),
        wind([b0, b1, b2], dir),
        s01[0],
        s01[1],
        s12[0],
        s12[1],
        s20[0],
        s20[1],
    ])
}

fn wind(tri: [Vec3; 3], outward: Vec3) -> [Vec3; 3] {
    let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]);
    if n.dot(outward) < 0.0 {
        [tri[0], tri[2], tri[1]]
    } else {
        tri
    }
}

struct Acc {
    offset: usize,
    length: usize,
    component: u32,
    count: usize,
    ty: &'static str,
    min: Option<[f32; 3]>,
    max: Option<[f32; 3]>,
}

struct PrimRef {
    material: usize,
    position: usize,
    normal: usize,
    indices: usize,
}

fn document(
    prims: &[BuiltPrim],
    frame: u64,
    dt: f64,
    structure: &str,
    nodes: usize,
) -> Result<String, String> {
    let dt_text = format_f64(dt)?;
    let packed = pack(prims)?;
    let bin = packed.bin;
    let accs = packed.accessors;
    let refs = packed.prims;
    let uri = base64(&bin);
    let mut s = String::new();
    s.push_str("{\n");
    s.push_str("  \"asset\": {\n");
    s.push_str("    \"version\": \"2.0\",\n");
    s.push_str("    \"generator\": ");
    push_json_str(&mut s, GENERATOR);
    s.push_str(",\n    \"extras\": {\n");
    s.push_str(&format!("      \"frame\": {frame},\n"));
    s.push_str("      \"structure\": ");
    push_json_str(&mut s, structure);
    s.push_str(",\n");
    s.push_str(&format!("      \"dt\": {dt_text},\n"));
    s.push_str(&format!("      \"nodes\": {nodes}\n"));
    s.push_str("    }\n  },\n");
    s.push_str("  \"scene\": 0,\n");
    s.push_str("  \"scenes\": [{ \"nodes\": [0] }],\n");
    s.push_str("  \"nodes\": [{ \"mesh\": 0, \"name\": \"structure\" }],\n");
    s.push_str("  \"meshes\": [{\n    \"name\": \"structure\",\n    \"primitives\": [\n");
    for (i, r) in refs.iter().enumerate() {
        if i > 0 {
            s.push_str(",\n");
        }
        s.push_str("      {\n        \"attributes\": { \"POSITION\": ");
        s.push_str(&r.position.to_string());
        s.push_str(", \"NORMAL\": ");
        s.push_str(&r.normal.to_string());
        s.push_str(" },\n        \"indices\": ");
        s.push_str(&r.indices.to_string());
        s.push_str(",\n        \"material\": ");
        s.push_str(&r.material.to_string());
        s.push_str(",\n        \"mode\": 4\n      }");
    }
    s.push_str("\n    ]\n  }],\n  \"materials\": [\n");
    for (i, prim) in prims.iter().enumerate() {
        if i > 0 {
            s.push_str(",\n");
        }
        let m = &prim.material;
        s.push_str("    {\n      \"name\": ");
        push_json_str(&mut s, &m.name);
        s.push_str(",\n      \"doubleSided\": false,\n      \"alphaMode\": \"OPAQUE\",\n");
        s.push_str("      \"pbrMetallicRoughness\": {\n        \"baseColorFactor\": [");
        for (k, c) in m.base_color.iter().enumerate() {
            if k > 0 {
                s.push_str(", ");
            }
            s.push_str(&format_f64(*c)?);
        }
        s.push_str("],\n        \"metallicFactor\": ");
        s.push_str(&format_f64(m.metallic)?);
        s.push_str(",\n        \"roughnessFactor\": ");
        s.push_str(&format_f64(m.roughness)?);
        s.push_str("\n      }\n    }");
    }
    s.push_str("\n  ],\n  \"accessors\": [\n");
    for (i, a) in accs.iter().enumerate() {
        if i > 0 {
            s.push_str(",\n");
        }
        s.push_str("    { \"bufferView\": ");
        s.push_str(&i.to_string());
        s.push_str(", \"componentType\": ");
        s.push_str(&a.component.to_string());
        s.push_str(", \"count\": ");
        s.push_str(&a.count.to_string());
        s.push_str(", \"type\": \"");
        s.push_str(a.ty);
        s.push('"');
        if let (Some(lo), Some(hi)) = (a.min, a.max) {
            s.push_str(", \"min\": [");
            push_f32_3(&mut s, lo)?;
            s.push_str("], \"max\": [");
            push_f32_3(&mut s, hi)?;
            s.push(']');
        }
        s.push_str(" }");
    }
    s.push_str("\n  ],\n  \"bufferViews\": [\n");
    for (i, a) in accs.iter().enumerate() {
        if i > 0 {
            s.push_str(",\n");
        }
        s.push_str(&format!(
            "    {{ \"buffer\": 0, \"byteOffset\": {}, \"byteLength\": {} }}",
            a.offset, a.length
        ));
    }
    s.push_str("\n  ],\n  \"buffers\": [{ \"byteLength\": ");
    s.push_str(&bin.len().to_string());
    s.push_str(", \"uri\": \"data:application/octet-stream;base64,");
    s.push_str(&uri);
    s.push_str("\" }]\n}\n");
    Ok(s)
}

fn push_f32_3(s: &mut String, v: [f32; 3]) -> Result<(), String> {
    for (k, c) in v.iter().enumerate() {
        if k > 0 {
            s.push_str(", ");
        }
        s.push_str(&format_f32(*c)?);
    }
    Ok(())
}

struct Packed {
    bin: Vec<u8>,
    accessors: Vec<Acc>,
    prims: Vec<PrimRef>,
}

fn pack(prims: &[BuiltPrim]) -> Result<Packed, String> {
    let mut bin = Vec::new();
    let mut accs = Vec::new();
    let mut refs = Vec::new();
    for (material, prim) in prims.iter().enumerate() {
        if prim.normals.len() != prim.positions.len() || prim.indices.len() % 3 != 0 {
            return Err("internal glTF primitive is not a triangle list".into());
        }
        let position = push_vec3(&mut bin, &mut accs, &prim.positions, true)?;
        let normal = push_vec3(&mut bin, &mut accs, &prim.normals, false)?;
        let indices = push_indices(&mut bin, &mut accs, &prim.indices)?;
        refs.push(PrimRef {
            material,
            position,
            normal,
            indices,
        });
    }
    Ok(Packed {
        bin,
        accessors: accs,
        prims: refs,
    })
}

fn align4(bin: &mut Vec<u8>) {
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
}

fn push_vec3(
    bin: &mut Vec<u8>,
    accs: &mut Vec<Acc>,
    values: &[[f32; 3]],
    bounds: bool,
) -> Result<usize, String> {
    align4(bin);
    let offset = bin.len();
    let mut lo = values[0];
    let mut hi = values[0];
    for v in values {
        for k in 0..3 {
            lo[k] = lo[k].min(v[k]);
            hi[k] = hi[k].max(v[k]);
            bin.extend_from_slice(&v[k].to_le_bytes());
        }
    }
    let index = accs.len();
    accs.push(Acc {
        offset,
        length: bin.len() - offset,
        component: 5126,
        count: values.len(),
        ty: "VEC3",
        min: if bounds { Some(lo) } else { None },
        max: if bounds { Some(hi) } else { None },
    });
    Ok(index)
}

fn push_indices(bin: &mut Vec<u8>, accs: &mut Vec<Acc>, indices: &[u32]) -> Result<usize, String> {
    align4(bin);
    let offset = bin.len();
    let max = indices.iter().copied().max().unwrap_or(0);
    let u16_ok = max <= u16::MAX as u32;
    if u16_ok {
        for i in indices {
            bin.extend_from_slice(&(*i as u16).to_le_bytes());
        }
    } else {
        for i in indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
    }
    let index = accs.len();
    accs.push(Acc {
        offset,
        length: bin.len() - offset,
        component: if u16_ok { 5123 } else { 5125 },
        count: indices.len(),
        ty: "SCALAR",
        min: None,
        max: None,
    });
    Ok(index)
}

fn format_f32(v: f32) -> Result<String, String> {
    if !v.is_finite() {
        return Err("a JSON number is not finite".into());
    }
    let s = format!("{v:?}");
    let back: f32 = s
        .parse()
        .map_err(|_| format!("`{s}` does not parse as f32"))?;
    if back.to_bits() != v.to_bits() {
        return Err(format!("`{s}` does not round-trip {v:?}"));
    }
    Ok(s)
}

fn format_f64(v: f64) -> Result<String, String> {
    if !v.is_finite() {
        return Err("a JSON number is not finite".into());
    }
    let s = format!("{v:?}");
    let back: f64 = s
        .parse()
        .map_err(|_| format!("`{s}` does not parse as f64"))?;
    if back.to_bits() != v.to_bits() {
        return Err(format!("`{s}` does not round-trip the value"));
    }
    Ok(s)
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push(T[(n & 63) as usize] as char);
        i += 3;
    }
    if i < data.len() {
        let b0 = data[i];
        let b1 = if i + 1 < data.len() { data[i + 1] } else { 0 };
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        if i + 1 < data.len() {
            out.push(T[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        out.push('=');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{base64, material_from_face};
    use crate::mesh::{FaceMaterial, Paint};

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn the_player_file_cap_allows_the_limit_and_refuses_one_byte_over() {
        assert_eq!(super::MAX_FRAME_BYTES, 32 * 1024 * 1024);
        assert!(super::frame_within_player_limit(super::MAX_FRAME_BYTES).is_ok());
        let err = super::frame_within_player_limit(super::MAX_FRAME_BYTES + 1).unwrap_err();
        assert!(err.contains("above"), "{err}");
        assert!(
            err.contains(&(super::MAX_FRAME_BYTES + 1).to_string()),
            "{err}"
        );
    }

    #[test]
    fn plain_paint_is_the_skin_colour() {
        let m = material_from_face(&FaceMaterial::plain());
        assert_eq!(m.name, "default");
        assert_eq!(
            m.base_color,
            [Paint::DEFAULT.r, Paint::DEFAULT.g, Paint::DEFAULT.b, 1.0]
        );
        assert_eq!(m.metallic, 0.0);
        assert_eq!(m.roughness, 0.5);
    }
}
