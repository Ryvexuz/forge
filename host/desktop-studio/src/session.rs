//! Hosted `nodegraph` procedural texture pipeline (`Node 1.7`), unified `BSSESSION`
//! workspace persistence (`Nodes 4.2`-`4.7`), and tablet latency CSV logging (`Nodes 1.1`/`2.2`).

use std::collections::BTreeMap;
use std::fs::File;
pub mod recovery;
pub(crate) mod storage;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::material_graph::{active_library_dir, open_graph, open_graph_in_dir};
use crate::studio_shell::AudioMasterFx;
use adaptive_geom::SourceMesh;
use live_link::level::LevelBiome;
use nodegraph::document::GraphDocument;
use nodegraph::graph::{Graph, NodeId, Position};
use nodegraph::kind::KindRegistry;
use nodegraph::kinds::register_all;
use nodegraph::value::Value;

/// Live image document. The built-in graph remains the default for legacy sessions.
pub struct ProceduralTextureGraph {
    pub(crate) document: GraphDocument,
    pub(crate) solid_node: NodeId,
    pub(crate) blend_node: NodeId,
    pub(crate) authored: bool,
    pub(crate) applied_tint: Option<[u8; 4]>,
}

impl Default for ProceduralTextureGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl ProceduralTextureGraph {
    pub fn new() -> Self {
        let mut registry = KindRegistry::new();
        register_all(&mut registry).expect("nodegraph built-in kinds register cleanly");

        let mut graph = Graph::new();
        let grad = graph
            .add_node(
                &registry,
                "image.gradient",
                vec![Value::Int(64), Value::Int(64)],
                Position { x: 0.0, y: 0.0 },
            )
            .expect("image.gradient");
        let blur = graph
            .add_node(
                &registry,
                "image.blur",
                vec![],
                Position { x: 160.0, y: 0.0 },
            )
            .expect("image.blur");
        let solid_node = graph
            .add_node(
                &registry,
                "image.solid",
                vec![Value::Int(64), Value::Int(64), Value::F64(0.72)],
                Position { x: 160.0, y: 90.0 },
            )
            .expect("image.solid");
        let blend_node = graph
            .add_node(
                &registry,
                "image.blend",
                vec![Value::F64(0.35)],
                Position { x: 320.0, y: 40.0 },
            )
            .expect("image.blend");

        graph.connect(grad, "out", blur, "a").expect("grad->blur");
        graph
            .connect(blur, "out", blend_node, "a")
            .expect("blur->blend.a");
        graph
            .connect(solid_node, "out", blend_node, "b")
            .expect("solid->blend.b");

        Self {
            document: open_graph(&nodegraph::format::write(&graph).expect("preset graph"))
                .expect("preset document"),
            authored: false,
            solid_node,
            blend_node,
            applied_tint: None,
        }
    }

    pub fn blend_factor(&self) -> f64 {
        self.document
            .graph()
            .node(self.blend_node)
            .and_then(|n| n.params.iter().find(|(k, _)| k == "factor"))
            .and_then(|(_, v)| match v {
                Value::F64(f) => Some(*f),
                _ => None,
            })
            .unwrap_or(0.35)
    }

    pub fn set_blend_factor(&mut self, factor: f64) -> Result<(), String> {
        if !factor.is_finite() {
            return Err("nodegraph blend factor must be finite".to_string());
        }
        let clamped = factor.clamp(0.0, 1.0);
        self.document
            .set_param(self.blend_node, "factor", Value::F64(clamped))
            .map(|_| ())
            .map_err(|e| format!("nodegraph blend edit failed: {e:?}"))
    }

    pub fn cycle_blend_factor(&mut self) -> Result<f64, String> {
        const STEPS: [f64; 4] = [0.20, 0.45, 0.70, 0.90];
        let cur = self.blend_factor();
        let next = STEPS
            .iter()
            .copied()
            .find(|&s| s > cur + 0.04)
            .unwrap_or(STEPS[0]);
        self.set_blend_factor(next)?;
        Ok(next)
    }

    pub fn solid_luma(&self) -> f64 {
        self.document
            .graph()
            .node(self.solid_node)
            .and_then(|n| n.params.iter().find(|(k, _)| k == "value"))
            .and_then(|(_, v)| match v {
                Value::F64(f) => Some(*f),
                _ => None,
            })
            .unwrap_or(0.72)
    }

    pub fn set_solid_luma(&mut self, luma: f64) -> Result<(), String> {
        if !luma.is_finite() {
            return Err("nodegraph solid luma must be finite".to_string());
        }
        let clamped = luma.clamp(0.0, 1.0);
        self.document
            .set_param(self.solid_node, "value", Value::F64(clamped))
            .map(|_| ())
            .map_err(|e| format!("nodegraph solid edit failed: {e:?}"))
    }

    pub fn cycle_solid_luma(&mut self) -> Result<f64, String> {
        const STEPS: [f64; 4] = [0.25, 0.50, 0.72, 0.95];
        let cur = self.solid_luma();
        let next = STEPS
            .iter()
            .copied()
            .find(|&s| s > cur + 0.04)
            .unwrap_or(STEPS[0]);
        self.set_solid_luma(next)?;
        Ok(next)
    }

    pub fn undo(&mut self) -> Result<bool, String> {
        self.document
            .undo()
            .map_err(|e| format!("nodegraph undo failed: {e:?}"))
    }

    pub fn redo(&mut self) -> Result<bool, String> {
        self.document
            .redo()
            .map_err(|e| format!("nodegraph redo failed: {e:?}"))
    }

    pub fn undo_len(&self) -> usize {
        self.document.undo_len()
    }

    pub fn redo_len(&self) -> usize {
        self.document.redo_len()
    }

    pub fn node_count(&self) -> usize {
        self.document.graph().node_count()
    }

    pub fn eval_calls(&self) -> u64 {
        self.document.stats().calls
    }

    pub fn evaluate_rgba(&mut self, tint: [u8; 4]) -> Result<Vec<[u8; 4]>, String> {
        let out = self
            .document
            .evaluate(self.blend_node, "out")
            .map_err(|e| format!("nodegraph evaluation failed: {e}"))?;
        let Value::Image(img) = out else {
            return Err("nodegraph blend node did not produce an image".to_string());
        };
        if (img.width, img.height, img.pixels.len()) != (64, 64, 4096) {
            return Err("expected a complete 64x64 image output".into());
        }
        let tr = f32::from(tint[0]);
        let tg = f32::from(tint[1]);
        let tb = f32::from(tint[2]);
        Ok(img
            .pixels
            .into_iter()
            .map(|luma| {
                let s = luma.clamp(0.0, 1.0);
                let r = (24.0 + s * tr * 0.92).round().clamp(0.0, 255.0) as u8;
                let g = (28.0 + s * tg * 0.92).round().clamp(0.0, 255.0) as u8;
                let b = (36.0 + s * tb * 0.92).round().clamp(0.0, 255.0) as u8;
                [r, g, b, 255]
            })
            .collect())
    }
}

use crate::studio_shell::TexturePaintCanvas;
use asset_db::{AssetDb, AssetId, AssetKind, AssetRevision, sha256_hex};

const PROJECT_HEADER: &str = "BSSESSION 2\n";
const AUTHORED_HEADER: &str = "BSSESSION 3\n";
const MATERIAL: &str = "material=hero/base_color\n";
const MAX_SESSION_BYTES: usize = 128 * 1024;
const MODEL_HEADER: &str = "BSSESSION 4\n";
const MODEL_BYTES: usize = 1 << 20;
const MAX_SAVED_BYTES: usize = MODEL_BYTES + MAX_SESSION_BYTES + 128;
const MAX_PROJECT_BYTES: usize = MAX_SAVED_BYTES + 16 * 1024 + 128;
const DRAFT_HEADER: &str = "BSSESSION 5\ndraft=";
/// Outer envelope for named studio documents (DAW, DCC stage, CAD, media, image).
const DOCS_HEADER: &str = "BSSESSION 6\n";
const DOCS_END: &str = "docs_end\n";
const MAX_DOCS: usize = 64;
const MAX_DOCS_BYTES: usize = 8 << 20;
/// Largest file the storage layer reads: a project plus its studio documents.
const MAX_FILE_BYTES: usize = MAX_PROJECT_BYTES + MAX_DOCS_BYTES + MAX_DOCS * 96 + 256;
pub(crate) const SOURCE: &str = "textures://hero/painted_albedo.png";

pub(crate) struct RestoredMaterial {
    pub graph: ProceduralTextureGraph,
    pub paint: TexturePaintCanvas,
    pub pin: AssetRevision,
}

impl ProceduralTextureGraph {
    fn from_settings(settings: &StudioSessionData) -> Result<Self, String> {
        let mut graph = Self::new();
        graph.set_blend_factor(settings.nodegraph_blend)?;
        graph.set_solid_luma(settings.nodegraph_solid)?;
        graph.document = open_graph(&graph.source()?)?;
        Ok(graph)
    }

    pub(crate) fn source(&self) -> Result<String, String> {
        self.document
            .write()
            .map_err(|e| format!("cannot serialize material graph: {e:?}"))
    }

    pub(crate) fn base_pixels(&mut self, tint: Option<[u8; 4]>) -> Result<Vec<[u8; 4]>, String> {
        self.applied_tint = tint;
        match tint {
            Some(t) => self.evaluate_rgba(t),
            None => Ok(TexturePaintCanvas::default().pixels),
        }
    }
}

fn rgba(value: &str) -> Result<[u8; 4], String> {
    if value.len() != 8 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid material RGBA".into());
    }
    u32::from_str_radix(value, 16)
        .map(u32::to_be_bytes)
        .map_err(|_| "invalid material RGBA".into())
}

fn opaque_rgba(value: &str) -> Result<[u8; 4], String> {
    let bytes = rgba(value)?;
    if bytes[3] != 255 {
        return Err("material brush must be opaque".into());
    }
    Ok(bytes)
}

impl StudioSessionData {
    pub fn is_settings_only(&self) -> bool {
        self.material.is_none() && self.model.is_none() && self.graph_draft.is_none()
    }

    pub(crate) fn attach_material(
        &mut self,
        graph: &ProceduralTextureGraph,
        paint: &TexturePaintCanvas,
        db: &AssetDb,
        library_dir: &Path,
    ) -> Result<(), String> {
        let Some(source) = db.get_by_uri(SOURCE) else {
            if paint.stroke_count != 0 || paint.pixels != TexturePaintCanvas::default().pixels {
                return Err("missing committed material source".into());
            }
            return Ok(());
        };
        let pin = db.source_revision(source.id).map_err(|e| e.to_string())?;
        if (paint.width, paint.height, paint.pixels.len()) != (64, 64, 4096)
            || source.payload.as_slice() != paint.pixels.as_flattened()
            || pin.kind != AssetKind::Texture
            || pin.metadata != paint.source_metadata()
        {
            return Err("canvas differs from committed RGBA8 source".into());
        }
        // The graph is the base layer. Save only pixels overridden by painting.
        let base = if graph.authored {
            paint.check_source(db)?;
            let mut copy = ProceduralTextureGraph::authored_in_dir(
                &graph.source()?,
                graph.blend_node,
                graph.solid_node,
                library_dir,
            )?;
            copy.base_pixels(graph.applied_tint)?
        } else {
            ProceduralTextureGraph::from_settings(self)?.base_pixels(graph.applied_tint)?
        };
        let tint = graph.applied_tint.map_or_else(
            || "none".to_string(),
            |rgba| format!("{:08x}", u32::from_be_bytes(rgba)),
        );
        let mut body = format!(
            "{MATERIAL}source={SOURCE}\nlayout=64x64/rgba8/srgb/straight/top-left\nid={}\nversion={}\npayload={}\nmanifest={}\ntint={tint}\nbrush={:08x}\npalette={}\nradius={}\neraser={}\nstrokes={}\npaint=",
            pin.id.0,
            pin.version,
            pin.payload_sha256,
            pin.manifest_sha256,
            u32::from_be_bytes(paint.brush_color),
            paint.palette_idx,
            paint.brush_radius,
            paint.eraser,
            paint.stroke_count
        );
        for (idx, (pixel, original)) in paint.pixels.iter().zip(base).enumerate() {
            let overridden = if graph.authored {
                paint.overridden(idx)
            } else {
                *pixel != original
            };
            if !overridden && *pixel != original {
                return Err("uncommitted hero graph parameters".into());
            }
            if overridden {
                use std::fmt::Write as _;
                write!(body, "{idx:04x}{:08x}", u32::from_be_bytes(*pixel))
                    .expect("write to string");
            }
        }
        if graph.authored {
            body.push_str(&format!(
                "\nroles={},{}",
                graph.blend_node.0, graph.solid_node.0
            ));
        }
        body.push_str("\ngraph\n");
        body.push_str(&graph.source()?);
        self.material = Some(body);
        Ok(())
    }

    /// Rebuilds the saved material. Linked `.bsg` groups resolve from
    /// `library_dir` (the project's folder), never from thread-local state.
    pub(crate) fn restored_material(
        &self,
        library_dir: &Path,
    ) -> Result<Option<RestoredMaterial>, String> {
        let Some(body) = self.material.as_ref() else {
            return Ok(None);
        };
        let (fields, source) = body
            .split_once("\ngraph\n")
            .ok_or("missing material graph")?;
        let mut fields = fields.lines();
        let mut field = |name: &str| {
            fields
                .next()
                .and_then(|line| line.strip_prefix(name))
                .ok_or_else(|| format!("expected material field {name}"))
        };
        if field("material=")? != "hero/base_color"
            || field("source=")? != SOURCE
            || field("layout=")? != "64x64/rgba8/srgb/straight/top-left"
        {
            return Err("unknown material binding or layout".into());
        }
        let id = AssetId(field("id=")?.parse().map_err(|_| "bad source ID")?);
        let version = field("version=")?
            .parse()
            .map_err(|_| "bad source version")?;
        let payload_sha256 = field("payload=")?.to_string();
        let manifest_sha256 = field("manifest=")?.to_string();
        let tint = match field("tint=")? {
            "none" => None,
            raw => Some(opaque_rgba(raw)?),
        };
        let mut paint = TexturePaintCanvas::default();
        paint.brush_color = opaque_rgba(field("brush=")?)?;
        paint.palette_idx = field("palette=")?
            .parse()
            .map_err(|_| "bad palette index")?;
        paint.brush_radius = parse_finite_f32(field("radius=")?, "radius")?;
        if paint.palette_idx >= crate::studio_shell::interactive::PAINT_PALETTE.len()
            || !(1.0..=16.0).contains(&paint.brush_radius)
        {
            return Err("invalid brush controls".into());
        }
        paint.eraser = field("eraser=")?.parse().map_err(|_| "bad eraser flag")?;
        paint.stroke_count = field("strokes=")?
            .parse::<u64>()
            .map_err(|_| "bad stroke count")?;
        let edits = field("paint=")?;
        let roles = fields.next();
        if fields.next().is_some()
            || paint.stroke_count == u64::MAX
            || !edits.len().is_multiple_of(12)
            || edits.len() > 4096 * 12
            || !edits.is_ascii()
        {
            return Err("invalid material paint data".into());
        }

        let mut graph = if let Some(roles) = roles {
            // Leave ID space for the mesh, preview and both derived exports.
            if id.0 > u64::MAX - 5 || version >= u64::MAX - 1 {
                return Err("hero asset identifiers or version exhausted".into());
            }
            let (output, solid) = roles
                .strip_prefix("roles=")
                .and_then(|s| s.split_once(','))
                .ok_or("invalid material roles")?;
            let id = |s: &str| s.parse::<u64>().map(NodeId).map_err(|_| "invalid role ID");
            let graph = ProceduralTextureGraph::authored_in_dir(
                source,
                id(output)?,
                id(solid)?,
                library_dir,
            )?;
            if graph.blend_factor() != self.nodegraph_blend
                || graph.solid_luma() != self.nodegraph_solid
                || tint.is_none()
                || roles != format!("roles={},{}", graph.blend_node.0, graph.solid_node.0)
            {
                return Err("inconsistent authored material roles, tint or settings".into());
            }
            graph
        } else {
            let graph = ProceduralTextureGraph::from_settings(self)?;
            if graph.source()? != source {
                return Err("unsupported or mismatched material graph".into());
            }
            graph
        };
        paint.pixels = graph.base_pixels(tint)?;
        if graph.authored {
            paint.start_layer();
        }
        if !edits.is_empty() {
            paint.snapshot();
        }
        let mut previous = None;
        for i in (0..edits.len()).step_by(12) {
            let index =
                usize::from_str_radix(&edits[i..i + 4], 16).map_err(|_| "bad paint index")?;
            if index >= paint.pixels.len() || previous.is_some_and(|old| old >= index) {
                return Err("invalid paint override order or index".into());
            }
            previous = Some(index);
            // Generated texels store straight RGBA, including RGB under zero
            // alpha. Presence in the edit list determines layer coverage.
            paint.pixels[index] = rgba(&edits[i + 4..i + 12])?;
            paint.mark_override(index);
        }
        let pin = AssetRevision {
            id,
            uri: SOURCE.into(),
            kind: AssetKind::Texture,
            version,
            metadata: paint.source_metadata(),
            payload_sha256,
            manifest_sha256,
        };
        AssetDb::new()
            .restore_source(&pin, paint.pixels.as_flattened().to_vec())
            .map_err(|e| e.to_string())?;
        paint.track_source(&pin);
        Ok(Some(RestoredMaterial { graph, paint, pin }))
    }
}

pub const SESSION_HEADER: &str = "BSSESSION 1";

/// Legacy settings, verified artwork, or a project with editable model history.
#[derive(Clone, Debug)]
pub struct StudioSessionData {
    /// A bare BSSESSION 1 header can represent either an explicit empty
    /// project or just settings. Remember the caller's intent across clones.
    /// The header on disk stays byte-compatible with legacy settings.
    pub(crate) project_origin: bool,
    pub active_studio_idx: usize,
    pub biome: LevelBiome,
    pub sun_angle_idx: usize,
    pub cad_solid_idx: usize,
    pub cad_fillet_r_m: f32,
    pub geo_preset_idx: usize,
    pub geo_elev_scale: f32,
    pub audio_bpm: f32,
    pub audio_stereo: bool,
    pub audio_steps: [[bool; 16]; 4],
    pub audio_muted: [bool; 4],
    pub audio_gain: [f32; 4],
    pub audio_fx: AudioMasterFx,
    pub media_playhead_sec: f32,
    pub nodegraph_blend: f64,
    pub nodegraph_solid: f64,
    pub(crate) material: Option<String>,
    pub(crate) model: Option<(bool, String)>,
    pub(crate) graph_draft: Option<String>,
    /// Studio documents saved inside the project file, keyed by a stable name
    /// such as `daw` or `dcc_stage`. Unknown entries are preserved on resave.
    pub(crate) studio_docs: BTreeMap<String, String>,
}

// Equality compares captured values, including noncanonical in-memory edits.
// Whether the caller intends to install a new project is an instruction for
// apply_session, not a saved value. A named v1 file must still round-trip
// through capture_session. Destructure exhaustively so new fields are reviewed.
impl PartialEq for StudioSessionData {
    fn eq(&self, other: &Self) -> bool {
        fn content(data: &StudioSessionData) -> impl PartialEq + '_ {
            let StudioSessionData {
                project_origin: _,
                active_studio_idx,
                biome,
                sun_angle_idx,
                cad_solid_idx,
                cad_fillet_r_m,
                geo_preset_idx,
                geo_elev_scale,
                audio_bpm,
                audio_stereo,
                audio_steps,
                audio_muted,
                audio_gain,
                audio_fx,
                media_playhead_sec,
                nodegraph_blend,
                nodegraph_solid,
                material,
                model,
                graph_draft,
                studio_docs,
            } = data;
            (
                (active_studio_idx, biome, sun_angle_idx),
                (
                    cad_solid_idx,
                    cad_fillet_r_m,
                    geo_preset_idx,
                    geo_elev_scale,
                ),
                (
                    audio_bpm,
                    audio_stereo,
                    audio_steps,
                    audio_muted,
                    audio_gain,
                    audio_fx,
                ),
                (media_playhead_sec, nodegraph_blend, nodegraph_solid),
                (material, model, graph_draft, studio_docs),
            )
        }
        content(self) == content(other)
    }
}

/// `StudioSessionData::studio_docs` key of the imported OBJ or GLB mesh.
pub(crate) const IMPORTED_MESH_DOC: &str = "imported_mesh";
const IMPORTED_MESH_HEADER: &str = "BSIMPORTEDMESH 1\n";
/// Room for an imported mesh in a project that has no other studio document.
pub(crate) const MAX_IMPORTED_MESH_BYTES: usize = MAX_DOCS_BYTES;

/// An imported mesh as stored in a project: a GLB as its original bytes, an OBJ
/// as its vertices and faces. The OBJ importer derives everything else from them.
pub(crate) enum StoredMesh {
    Obj(SourceMesh),
    Glb(Vec<u8>),
}

pub(crate) struct ImportedMeshDoc {
    pub name: String,
    /// Whether the viewport showed the mesh when the project was saved.
    pub shown: bool,
    pub mesh: StoredMesh,
}

/// The part of the document that does not depend on the view. `None` if it can
/// never fit in a project, found without encoding a huge mesh in full.
pub(crate) fn imported_obj_body(name: &str, mesh: &SourceMesh) -> Option<String> {
    use std::fmt::Write as _;
    let mut body = mesh_body_header("obj", name);
    for [x, y, z] in &mesh.positions {
        // `{:?}` is the shortest text that reads back as the same f32.
        let _ = writeln!(body, "v {x:?} {y:?} {z:?}");
        if body.len() > MAX_IMPORTED_MESH_BYTES {
            return None;
        }
    }
    for tri in &mesh.indices {
        let [a, b, c] = tri.map(|i| u64::from(i) + 1);
        let _ = writeln!(body, "f {a} {b} {c}");
        if body.len() > MAX_IMPORTED_MESH_BYTES {
            return None;
        }
    }
    Some(body)
}

/// As [`imported_obj_body`], for the bytes of a GLB file.
pub(crate) fn imported_glb_body(name: &str, glb: &[u8]) -> Option<String> {
    if glb.len().div_ceil(3) * 4 > MAX_IMPORTED_MESH_BYTES {
        return None;
    }
    let mut body = mesh_body_header("glb", name);
    encode_base64(glb, &mut body);
    Some(body)
}

fn mesh_body_header(format: &str, name: &str) -> String {
    // The name takes one line.
    let name: String = name
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    format!("format={format}\nname={name}\n")
}

pub(crate) fn imported_mesh_text(shown: bool, body: &str) -> String {
    format!("{IMPORTED_MESH_HEADER}shown={}\n{body}", u8::from(shown))
}

pub(crate) fn parse_imported_mesh(text: &str) -> Result<ImportedMeshDoc, String> {
    let rest = text
        .strip_prefix(IMPORTED_MESH_HEADER)
        .ok_or("unsupported imported mesh format")?;
    let mut fields = rest.splitn(4, '\n');
    let mut field = |key: &str| {
        fields
            .next()
            .and_then(|line| line.strip_prefix(key))
            .ok_or_else(|| format!("imported mesh is missing '{key}'"))
    };
    let shown = match field("shown=")? {
        "0" => false,
        "1" => true,
        other => return Err(format!("invalid imported mesh view '{other}'")),
    };
    let format = field("format=")?;
    let name = field("name=")?.to_owned();
    let payload = field("")?;
    let mesh = match format {
        "obj" => StoredMesh::Obj(SourceMesh::from_obj_str(payload)?),
        "glb" => StoredMesh::Glb(decode_base64(payload)?),
        other => return Err(format!("unknown imported mesh format '{other}'")),
    };
    Ok(ImportedMeshDoc { name, shown, mesh })
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(input: &[u8], out: &mut String) {
    out.reserve(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let mut group = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                BASE64[(bits >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    const INVALID: &str = "invalid base64 in imported mesh";
    let digits = input.trim_end_matches('=');
    if !input.len().is_multiple_of(4) || input.len() - digits.len() > 2 {
        return Err(INVALID.into());
    }
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    for chunk in digits.as_bytes().chunks(4) {
        let mut bits = 0_u32;
        for &c in chunk {
            let value = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return Err(INVALID.into()),
            };
            bits = bits << 6 | u32::from(value);
        }
        bits <<= 6 * (4 - chunk.len());
        let bytes = &bits.to_be_bytes()[1..];
        let (kept, spare) = bytes.split_at(chunk.len() - 1);
        if spare.iter().any(|b| *b != 0) {
            return Err(INVALID.into());
        }
        out.extend_from_slice(kept);
    }
    Ok(out)
}

pub(crate) fn valid_doc_name(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Whether `docs` may hold `text` under `name`: a valid name, at most
/// `MAX_DOCS` documents and `MAX_DOCS_BYTES` in total.
pub(crate) fn check_studio_doc(
    docs: &BTreeMap<String, String>,
    name: &str,
    text: &str,
) -> Result<(), String> {
    if !valid_doc_name(name) {
        return Err(format!("invalid studio document name '{name}'"));
    }
    let others: usize = docs
        .iter()
        .filter(|(key, _)| key.as_str() != name)
        .map(|(_, body)| body.len())
        .sum();
    let count = docs.len() + usize::from(!docs.contains_key(name));
    check_studio_doc_budget(count, others + text.len())
}

/// The same aggregate limits apply to a single edit and a complete recapture.
pub(crate) fn check_studio_doc_budget(count: usize, bytes: usize) -> Result<(), String> {
    if bytes > MAX_DOCS_BYTES || count > MAX_DOCS {
        return Err(format!(
            "studio documents exceed the project size limit ({count}/{MAX_DOCS} documents, {bytes}/{MAX_DOCS_BYTES} bytes)"
        ));
    }
    Ok(())
}

impl StudioSessionData {
    /// Returns a studio document stored in this project.
    pub fn studio_doc(&self, name: &str) -> Option<&str> {
        self.studio_docs.get(name).map(String::as_str)
    }

    /// Names and contents of every stored studio document, in canonical order.
    pub fn studio_docs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.studio_docs
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
    }

    /// Stores a studio document. Names are lowercase `[a-z0-9_-]`, at most 48 bytes.
    pub fn set_studio_doc(&mut self, name: &str, text: String) -> Result<(), String> {
        check_studio_doc(&self.studio_docs, name, &text)?;
        self.studio_docs.insert(name.to_owned(), text);
        Ok(())
    }

    pub fn remove_studio_doc(&mut self, name: &str) -> Option<String> {
        self.studio_docs.remove(name)
    }

    pub fn to_text(&self) -> String {
        let core = self.core_text();
        if self.studio_docs.is_empty() {
            return core;
        }
        let mut body = String::from(DOCS_HEADER);
        for (name, text) in &self.studio_docs {
            body.push_str(&format!("doc={name} {}\n{text}\n", text.len()));
        }
        body.push_str(DOCS_END);
        body.push_str(&core);
        format!("{body}session_sha256={}\n", sha256_hex(body.as_bytes()))
    }

    fn parse_docs(text: &str, library_dir: &Path) -> Result<Self, String> {
        if text.len() > MAX_FILE_BYTES {
            return Err("project exceeds size limit".into());
        }
        let (body, checksum) = text
            .rsplit_once("session_sha256=")
            .ok_or("missing project checksum")?;
        if checksum.strip_suffix('\n') != Some(sha256_hex(body.as_bytes()).as_str()) {
            return Err("project checksum mismatch".into());
        }
        let mut rest = &body[DOCS_HEADER.len()..];
        let mut docs = BTreeMap::new();
        while let Some(entry) = rest.strip_prefix("doc=") {
            let (fields, payload) = entry.split_once('\n').ok_or("truncated studio document")?;
            let (name, size) = fields.split_once(' ').ok_or("missing document size")?;
            let size = size
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= MAX_DOCS_BYTES)
                .ok_or("invalid studio document size")?;
            let (doc, after) = payload
                .split_at_checked(size)
                .ok_or("truncated studio document")?;
            rest = after
                .strip_prefix('\n')
                .ok_or("unterminated studio document")?;
            if !valid_doc_name(name) || docs.insert(name.to_owned(), doc.to_owned()).is_some() {
                return Err(format!("invalid or repeated studio document '{name}'"));
            }
        }
        let core = rest
            .strip_prefix(DOCS_END)
            .ok_or("missing end of studio documents")?;
        if core.starts_with(DOCS_HEADER) {
            return Err("nested studio documents".into());
        }
        let mut data = Self::from_text_in(core, library_dir)?;
        data.project_origin = true;
        for (name, doc) in docs {
            data.set_studio_doc(&name, doc)?;
        }
        if data.to_text() != text {
            return Err("noncanonical studio documents".into());
        }
        Ok(data)
    }

    fn core_text(&self) -> String {
        let Some(draft) = &self.graph_draft else {
            return self.project_text();
        };
        let body = format!(
            "{DRAFT_HEADER}{}\n{draft}{}",
            draft.len(),
            self.project_text()
        );
        format!("{body}session_sha256={}\n", sha256_hex(body.as_bytes()))
    }

    fn project_text(&self) -> String {
        let base = self.base_text();
        let Some((visible, scene)) = &self.model else {
            return base;
        };
        // Keep the v1-v3 document intact. Neither a model's embedded strings
        // nor a material graph may be treated as record separators.
        let mut body = format!(
            "{MODEL_HEADER}model={} {}\n{scene}{base}",
            u8::from(*visible),
            scene.len()
        );
        let digest = sha256_hex(body.as_bytes());
        body.push_str(&format!("session_sha256={digest}\n"));
        body
    }

    fn base_text(&self) -> String {
        let mut out = String::new();
        if let Some(body) = &self.material {
            out.push_str(if body.contains("\nroles=") {
                AUTHORED_HEADER
            } else {
                PROJECT_HEADER
            });
        } else {
            out.push_str(SESSION_HEADER);
            out.push('\n');
        }
        out.push_str(&format!("studio={}\n", self.active_studio_idx));
        out.push_str(&format!("biome={}\n", self.biome.as_str()));
        out.push_str(&format!("sun={}\n", self.sun_angle_idx));
        out.push_str(&format!("cad_solid={}\n", self.cad_solid_idx));
        out.push_str(&format!("cad_fillet={:.6}\n", self.cad_fillet_r_m));
        out.push_str(&format!("geo_preset={}\n", self.geo_preset_idx));
        out.push_str(&format!("geo_elev={:.6}\n", self.geo_elev_scale));
        out.push_str(&format!("audio_bpm={:.4}\n", self.audio_bpm));
        out.push_str(&format!(
            "audio_stereo={}\n",
            if self.audio_stereo { 1 } else { 0 }
        ));
        out.push_str(&format!(
            "audio_muted={},{},{},{}\n",
            u8::from(self.audio_muted[0]),
            u8::from(self.audio_muted[1]),
            u8::from(self.audio_muted[2]),
            u8::from(self.audio_muted[3])
        ));
        out.push_str(&format!(
            "audio_gain={:.4},{:.4},{:.4},{:.4}\n",
            self.audio_gain[0], self.audio_gain[1], self.audio_gain[2], self.audio_gain[3]
        ));
        out.push_str(&format!("audio_fx={}\n", self.audio_fx.as_str()));
        for (t, row) in self.audio_steps.iter().enumerate() {
            let bits: String = row.iter().map(|&on| if on { '1' } else { '0' }).collect();
            out.push_str(&format!("audio_step_{t}={bits}\n"));
        }
        out.push_str(&format!("media_playhead={:.6}\n", self.media_playhead_sec));
        out.push_str(&format!("nodegraph_blend={}\n", self.nodegraph_blend));
        out.push_str(&format!("nodegraph_solid={}\n", self.nodegraph_solid));
        if let Some(body) = &self.material {
            out.push_str(body);
            let digest = sha256_hex(out.as_bytes());
            out.push_str(&format!("session_sha256={digest}\n"));
        }
        out
    }

    /// Parses a project, resolving linked material groups from the active
    /// material library. Prefer [`Self::from_text_in`] when the project's
    /// folder is known.
    pub fn from_text(text: &str) -> Result<Self, String> {
        Self::from_text_in(text, &active_library_dir())
    }

    /// Parses a project, resolving linked `.bsg` material groups strictly
    /// from `library_dir`.
    pub fn from_text_in(text: &str, library_dir: &Path) -> Result<Self, String> {
        if text.starts_with(DOCS_HEADER) {
            return Self::parse_docs(text, library_dir);
        }
        if text.len() > MAX_PROJECT_BYTES {
            return Err("session exceeds size limit".into());
        }
        if let Some(envelope) = text.strip_prefix(DRAFT_HEADER) {
            let (length, rest) = envelope.split_once('\n').ok_or("missing draft length")?;
            let n = length
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=16 * 1024).contains(n))
                .ok_or("invalid draft length")?;
            let (draft, rest) = rest.split_at_checked(n).ok_or("truncated draft")?;
            let (project, _) = rest
                .rsplit_once("session_sha256=")
                .ok_or("missing recovery checksum")?;
            let mut data = Self::parse_project(project, library_dir)?;
            open_graph_in_dir(draft, library_dir)?;
            data.graph_draft = Some(draft.to_string());
            if data.to_text() != text {
                return Err("recovery checksum mismatch or noncanonical project".into());
            }
            return Ok(data);
        }
        let mut data = Self::parse_project(text, library_dir)?;
        data.project_origin = !data.is_settings_only();
        Ok(data)
    }

    fn parse_project(text: &str, library_dir: &Path) -> Result<Self, String> {
        if text.len() > MAX_SAVED_BYTES {
            return Err("project exceeds size limit".into());
        }
        if !text.starts_with(MODEL_HEADER) {
            return Self::parse_base(text, library_dir);
        }
        let (body, checksum) = text
            .rsplit_once("session_sha256=")
            .ok_or("missing project checksum")?;
        if checksum.strip_suffix('\n') != Some(sha256_hex(body.as_bytes()).as_str()) {
            return Err("project checksum mismatch".into());
        }
        let (fields, payload) = body
            .strip_prefix(MODEL_HEADER)
            .and_then(|s| s.split_once('\n'))
            .ok_or("missing model header")?;
        let (visible, size) = fields.split_once(' ').ok_or("missing model size")?;
        let visible = match visible {
            "model=0" => false,
            "model=1" => true,
            _ => return Err("invalid model visibility".into()),
        };
        let size = size
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=MODEL_BYTES).contains(n))
            .ok_or("invalid model size")?;
        let (scene, base) = payload.split_at_checked(size).ok_or("truncated model")?;
        let mut data = Self::parse_base(base, library_dir)?;
        data.model = Some((visible, scene.to_owned()));
        if data.to_text() != text {
            return Err("noncanonical model project".into());
        }
        super::model_editor::open_project_model(scene)?;
        Ok(data)
    }

    fn parse_base(text: &str, library_dir: &Path) -> Result<Self, String> {
        if text.len() > MAX_SESSION_BYTES {
            return Err("session exceeds size limit".into());
        }
        if text.starts_with(PROJECT_HEADER) || text.starts_with(AUTHORED_HEADER) {
            let (body, checksum) = text
                .rsplit_once("session_sha256=")
                .ok_or("missing session checksum")?;
            if checksum.strip_suffix('\n') != Some(sha256_hex(body.as_bytes()).as_str()) {
                return Err("session checksum mismatch".into());
            }
            let (settings, material) = body[PROJECT_HEADER.len()..]
                .split_once(MATERIAL)
                .ok_or("missing material")?;
            let mut data = Self::parse_settings(&format!("{SESSION_HEADER}\n{settings}"))?;
            data.material = Some(format!("{MATERIAL}{material}"));
            if data.to_text() != text {
                return Err("invalid or incomplete project settings".into());
            }
            data.restored_material(library_dir)?;
            return Ok(data);
        }
        Self::parse_settings(text)
    }

    fn parse_settings(text: &str) -> Result<Self, String> {
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        let Some(first) = lines.next() else {
            return Err("empty session file".to_string());
        };
        if first != SESSION_HEADER {
            return Err(format!(
                "invalid session header '{first}' (expected '{SESSION_HEADER}')"
            ));
        }

        let mut data = Self {
            project_origin: true,
            active_studio_idx: 0,
            biome: LevelBiome::Alpine,
            sun_angle_idx: 0,
            cad_solid_idx: 0,
            cad_fillet_r_m: 0.012,
            geo_preset_idx: 0,
            geo_elev_scale: 18.0,
            audio_bpm: 120.0,
            audio_stereo: true,
            audio_steps: [[false; 16]; 4],
            audio_muted: [false; 4],
            audio_gain: [1.0; 4],
            audio_fx: AudioMasterFx::Clean,
            media_playhead_sec: 2.0,
            nodegraph_blend: 0.35,
            nodegraph_solid: 0.72,
            material: None,
            model: None,
            graph_draft: None,
            studio_docs: BTreeMap::new(),
        };

        for line in lines {
            let Some((k, v)) = line.split_once('=') else {
                return Err(format!("malformed session line '{line}'"));
            };
            match k {
                "studio" => {
                    let idx: usize = v.parse().map_err(|_| format!("bad studio '{v}'"))?;
                    if idx >= 9 {
                        return Err(format!("studio index {idx} out of range"));
                    }
                    data.active_studio_idx = idx;
                }
                "biome" => {
                    data.biome = LevelBiome::parse(v)
                        .map_err(|e| format!("unknown session biome '{v}': {e}"))?;
                }
                "sun" => {
                    data.sun_angle_idx = v.parse().map_err(|_| format!("bad sun '{v}'"))?;
                }
                "cad_solid" => {
                    data.cad_solid_idx = v.parse().map_err(|_| format!("bad cad_solid '{v}'"))?;
                }
                "cad_fillet" => {
                    data.cad_fillet_r_m = parse_finite_f32(v, k)?;
                }
                "geo_preset" => {
                    data.geo_preset_idx = v.parse().map_err(|_| format!("bad geo_preset '{v}'"))?;
                }
                "geo_elev" => {
                    data.geo_elev_scale = parse_finite_f32(v, k)?;
                }
                "audio_bpm" => {
                    data.audio_bpm = parse_finite_f32(v, k)?.clamp(40.0, 240.0);
                }
                "audio_stereo" => {
                    data.audio_stereo = match v {
                        "1" => true,
                        "0" => false,
                        _ => return Err(format!("invalid audio_stereo '{v}'")),
                    };
                }
                "audio_muted" => {
                    let parts: Vec<&str> = v.split(',').collect();
                    if parts.len() != 4 {
                        return Err("audio_muted must have 4 entries".to_string());
                    }
                    for (i, p) in parts.iter().enumerate() {
                        data.audio_muted[i] = match *p {
                            "1" => true,
                            "0" => false,
                            _ => return Err(format!("invalid mute flag '{p}'")),
                        };
                    }
                }
                "audio_gain" => {
                    let parts: Vec<&str> = v.split(',').collect();
                    if parts.len() != 4 {
                        return Err("audio_gain must have 4 entries".to_string());
                    }
                    for (i, p) in parts.iter().enumerate() {
                        data.audio_gain[i] = parse_finite_f32(p, "audio_gain")?.clamp(0.0, 1.5);
                    }
                }
                "audio_step_0" | "audio_step_1" | "audio_step_2" | "audio_step_3" => {
                    let t: usize = k["audio_step_".len()..]
                        .parse()
                        .map_err(|_| format!("bad step key '{k}'"))?;
                    if v.len() != 16 || !v.bytes().all(|b| b == b'0' || b == b'1') {
                        return Err(format!("invalid 16-step bitstring '{v}'"));
                    }
                    for (s, ch) in v.bytes().enumerate() {
                        data.audio_steps[t][s] = ch == b'1';
                    }
                }
                "audio_fx" => {
                    data.audio_fx = AudioMasterFx::parse(v)?;
                }
                "media_playhead" => {
                    data.media_playhead_sec = parse_finite_f32(v, k)?.max(0.0);
                }
                "nodegraph_blend" => {
                    let f: f64 = v.parse().map_err(|_| format!("bad float '{v}'"))?;
                    if !f.is_finite() {
                        return Err("non-finite nodegraph_blend".to_string());
                    }
                    data.nodegraph_blend = f.clamp(0.0, 1.0);
                }
                "nodegraph_solid" => {
                    let f: f64 = v.parse().map_err(|_| format!("bad float '{v}'"))?;
                    if !f.is_finite() {
                        return Err("non-finite nodegraph_solid".to_string());
                    }
                    data.nodegraph_solid = f.clamp(0.0, 1.0);
                }
                other => return Err(format!("unknown session key '{other}'")),
            }
        }
        Ok(data)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        storage::prepare(path)?;
        storage::publish(path, self, storage::Target::Replace).map(|_| ())
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        storage::Projects::open(path).map(|(data, _, _)| data)
    }
}

fn parse_finite_f32(raw: &str, name: &str) -> Result<f32, String> {
    let v: f32 = raw
        .parse()
        .map_err(|_| format!("invalid float for {name}: '{raw}'"))?;
    if !v.is_finite() {
        return Err(format!("non-finite float for {name}: '{raw}'"));
    }
    Ok(v)
}

/// Versioned CSV logger for Win32 input-to-present latency and stylus pressure (`Nodes 1.1`/`2.2`).
pub struct LatencyCsvLogger {
    writer: BufWriter<File>,
    trace: bool,
}

impl LatencyCsvLogger {
    pub fn create(path: &Path) -> Result<Self, String> {
        Self::open(path, false)
    }

    pub fn create_trace(path: &Path) -> Result<Self, String> {
        Self::open(path, true)
    }

    fn open(path: &Path, trace: bool) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create latency log dir: {e}"))?;
        }
        let file = File::create(path)
            .map_err(|e| format!("failed to create latency log {}: {e}", path.display()))?;
        let mut writer = BufWriter::new(file);
        writeln!(
            writer,
            "{}",
            if trace {
                PAINT_TRACE_HEADER
            } else {
                LATENCY_CSV_HEADER
            }
        )
        .map_err(|e| format!("failed to write CSV header: {e}"))?;
        writer
            .flush()
            .map_err(|e| format!("failed to flush CSV header: {e}"))?;
        Ok(Self { writer, trace })
    }

    pub fn log_painted(
        &mut self,
        sample_idx: u64,
        dab: PaintedSample,
        present_us: u64,
    ) -> Result<(), String> {
        if !self.trace {
            return Err("paint samples require a v2 trace".into());
        }
        let ms = validate_dab(dab, present_us)?;
        let p = dab.sample;
        let source = match p.source {
            PenTimeSource::Synthetic => "synthetic",
            PenTimeSource::PointerQpc => "pointer_qpc",
            PenTimeSource::DispatchQpc => "dispatch_qpc",
            PenTimeSource::LinuxMonotonic => "linux_monotonic",
            PenTimeSource::DispatchMonotonic => "dispatch_monotonic",
        };
        let phase = if p.phase == PenPhase::Down {
            "down"
        } else {
            "move"
        };
        writeln!(
            self.writer,
            "2,{sample_idx},{ms},{},1,{source},{},{phase},{},{},{},{},{},{},{present_us}",
            p.pressure, p.id, p.x, p.y, p.tilt_x, p.tilt_y, p.t0_us, dab.painted_us
        )
        .and_then(|_| self.writer.flush())
        .map_err(|e| format!("failed to write paint trace: {e}"))
    }

    pub fn log_sample(
        &mut self,
        sample_idx: u64,
        latency_ms: f32,
        pen_pressure: f32,
        pen_active: bool,
    ) -> Result<(), String> {
        if !latency_ms.is_finite() || latency_ms < 0.0 || !(0.0..=1.0).contains(&pen_pressure) {
            return Err("invalid latency or pressure".into());
        }
        if self.trace {
            if pen_active || pen_pressure != 1.0 {
                return Err("use log_painted for pen samples".into());
            }
            writeln!(
                self.writer,
                "2,{sample_idx},{latency_ms},1,0,frame_qpc,,,,,,,,,"
            )
        } else {
            writeln!(
                self.writer,
                "1,{sample_idx},{latency_ms:.3},{pen_pressure:.3},{}",
                u8::from(pen_active)
            )
        }
        .map_err(|e| format!("failed to write latency CSV sample: {e}"))?;
        self.writer
            .flush()
            .map_err(|e| format!("failed to flush latency CSV sample: {e}"))
    }
}

pub const GAME_PKG_HEADER: &str = "BSGAMEPKG 1";
pub const EXPORT_MANIFEST_SCHEMA_VERSION: u64 = 1;

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    asset_db::fnv1a_64(bytes)
}

pub use foundation::json::{JsonValue, parse_json};

pub fn json_escape(s: &str) -> String {
    foundation::json::to_json_compact(&JsonValue::String(s.to_owned()))
        .expect("JSON string serialization")
}

fn validate_pkg_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel.contains('\\')
        || rel.contains(':')
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("unsafe relative path in manifest: '{rel}'"));
    }
    let mut target = PathBuf::new();
    for seg in rel.split('/') {
        target.push(seg);
    }
    Ok(target)
}

#[cfg(windows)]
pub const GAME_EXE_PACKAGE_NAME: &str = "broadsword-game.exe";
#[cfg(not(windows))]
pub const GAME_EXE_PACKAGE_NAME: &str = "broadsword-game";

#[cfg(windows)]
pub const STUDIO_EXE_NAME: &str = "broadsword-studio.exe";
#[cfg(not(windows))]
pub const STUDIO_EXE_NAME: &str = "broadsword-studio";

#[cfg(windows)]
pub const LAUNCHER_SCRIPT_NAME: &str = "launch_playtest.bat";
#[cfg(not(windows))]
pub const LAUNCHER_SCRIPT_NAME: &str = "launch_playtest.sh";

/// Verifies a self-contained portable game package created by `export_portable_game_package`
/// (`PACKAGE_MANIFEST.txt` header `BSGAMEPKG 1`, exact byte lengths, `fnv1a64` hashes, relative paths,
/// relocatable launcher script, and `export_manifest.json` SHA-256 inventory).
pub fn verify_portable_game_package(pkg_dir: &Path) -> Result<usize, String> {
    let manifest_path = pkg_dir.join("PACKAGE_MANIFEST.txt");
    let manifest_txt = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let mut lines = manifest_txt
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return Err("empty PACKAGE_MANIFEST.txt".to_string());
    };
    if header != GAME_PKG_HEADER {
        return Err(format!(
            "invalid package manifest header '{header}' (expected '{GAME_PKG_HEADER}')"
        ));
    }

    let mut verified_count = 0usize;
    for line in lines {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 3 {
            return Err(format!("malformed package manifest entry '{line}'"));
        }
        let rel = parts[0];
        let rel_pb = validate_pkg_rel_path(rel)?;
        let expected_size: usize = parts[1]
            .parse()
            .map_err(|_| format!("bad size '{}' for '{rel}'", parts[1]))?;
        let expected_hash = parts[2];

        let target = pkg_dir.join(rel_pb);
        let bytes = std::fs::read(&target)
            .map_err(|e| format!("missing package file '{}': {e}", target.display()))?;
        if bytes.len() != expected_size {
            return Err(format!(
                "size mismatch for '{rel}': expected {expected_size}, got {}",
                bytes.len()
            ));
        }
        let got_hash = format!("{:016x}", fnv1a64(&bytes));
        if got_hash != expected_hash {
            return Err(format!(
                "checksum mismatch for '{rel}': expected {expected_hash}, got {got_hash}"
            ));
        }
        verified_count += 1;
    }

    if verified_count < 5 {
        return Err(format!(
            "incomplete portable game package: only {verified_count} verified files (expected >= 5)"
        ));
    }

    #[cfg(windows)]
    {
        let bat_path = pkg_dir.join(LAUNCHER_SCRIPT_NAME);
        let bat = std::fs::read_to_string(&bat_path)
            .map_err(|e| format!("missing launcher script {}: {e}", bat_path.display()))?;
        if !bat.contains("%~dp0") {
            return Err("launch_playtest.bat must use relocatable %~dp0 paths".to_string());
        }
        if !bat.contains(GAME_EXE_PACKAGE_NAME) || bat.contains(STUDIO_EXE_NAME) {
            return Err(
                "launch_playtest.bat must launch broadsword-game.exe (not broadsword-studio.exe)"
                    .to_string(),
            );
        }
        let has_drive_path = bat
            .as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_alphabetic() && w[1] == b':');
        if has_drive_path {
            return Err("launch_playtest.bat must not contain hardcoded drive letters".to_string());
        }
    }
    #[cfg(not(windows))]
    {
        let sh_path = pkg_dir.join(LAUNCHER_SCRIPT_NAME);
        let sh = std::fs::read_to_string(&sh_path)
            .map_err(|e| format!("missing launcher script {}: {e}", sh_path.display()))?;
        if !sh.starts_with("#!/bin/sh\n") || !sh.contains("dirname") {
            return Err(
                "launch_playtest.sh must be a POSIX shell script using relocatable dirname paths"
                    .to_string(),
            );
        }
        if !sh.contains(GAME_EXE_PACKAGE_NAME) || sh.contains("broadsword-studio") {
            return Err(
                "launch_playtest.sh must launch broadsword-game (not broadsword-studio)"
                    .to_string(),
            );
        }
        if sh.contains("/home/")
            || sh.contains("/tmp/")
            || sh
                .as_bytes()
                .windows(2)
                .any(|w| w[0].is_ascii_alphabetic() && w[1] == b':')
        {
            return Err("launch_playtest.sh must not contain hardcoded host paths".to_string());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&sh_path)
                .map_err(|e| format!("failed to stat {}: {e}", sh_path.display()))?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                return Err(format!(
                    "launcher script {} must have execute permission",
                    sh_path.display()
                ));
            }
        }
    }
    if pkg_dir.join("broadsword-studio.exe").exists() || pkg_dir.join("broadsword-studio").exists()
    {
        return Err(format!(
            "portable game package must not bundle {STUDIO_EXE_NAME}"
        ));
    }

    let json_path = pkg_dir.join("export_manifest.json");
    let json_txt = std::fs::read_to_string(&json_path)
        .map_err(|e| format!("missing {}: {e}", json_path.display()))?;
    let json = parse_json(&json_txt).map_err(|e| format!("invalid export_manifest.json: {e}"))?;
    let schema = json
        .get("schema_version")
        .and_then(JsonValue::as_u64)
        .ok_or("export_manifest.json missing integer schema_version")?;
    if schema != EXPORT_MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported export_manifest.json schema_version {schema}"
        ));
    }
    let exe_obj = json
        .get("executable")
        .ok_or("export_manifest.json missing executable object")?;
    if exe_obj.get("present").and_then(JsonValue::as_bool) != Some(true) {
        return Err("export_manifest.json executable.present must be true".to_string());
    }
    if exe_obj.get("package_path").and_then(JsonValue::as_str) != Some(GAME_EXE_PACKAGE_NAME) {
        return Err(format!(
            "export_manifest.json executable.package_path must be {GAME_EXE_PACKAGE_NAME}"
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let exe_path = pkg_dir.join(GAME_EXE_PACKAGE_NAME);
        let mode = std::fs::metadata(&exe_path)
            .map_err(|e| format!("missing packaged executable {}: {e}", exe_path.display()))?
            .permissions()
            .mode();
        if mode & 0o111 == 0 {
            return Err(format!(
                "packaged executable {} must have execute permission",
                exe_path.display()
            ));
        }
    }
    let is_authored = json
        .get("is_authored_scene")
        .and_then(JsonValue::as_bool)
        .ok_or("export_manifest.json missing boolean is_authored_scene")?;
    let is_demo = json
        .get("is_demo_fallback")
        .and_then(JsonValue::as_bool)
        .ok_or("export_manifest.json missing boolean is_demo_fallback")?;
    if is_authored == is_demo {
        return Err("export_manifest.json is_authored_scene must be !is_demo_fallback".to_string());
    }
    let assets = json
        .get("assets")
        .and_then(JsonValue::as_array)
        .ok_or("export_manifest.json missing assets array")?;
    if assets.len() < 5 {
        return Err("export_manifest.json assets inventory incomplete".to_string());
    }
    for entry in assets {
        let rel = entry
            .get("path")
            .and_then(JsonValue::as_str)
            .ok_or("export_manifest.json asset missing path")?;
        let expected_sha = entry
            .get("sha256")
            .and_then(JsonValue::as_str)
            .ok_or("export_manifest.json asset missing sha256")?;
        let expected_size = entry
            .get("size_bytes")
            .and_then(JsonValue::as_u64)
            .ok_or("export_manifest.json asset missing size_bytes")?
            as usize;
        let rel_pb = validate_pkg_rel_path(rel)?;
        let bytes = std::fs::read(pkg_dir.join(rel_pb))
            .map_err(|e| format!("missing manifest asset '{rel}': {e}"))?;
        if bytes.len() != expected_size {
            return Err(format!(
                "export_manifest.json size mismatch for '{rel}': expected {expected_size}, got {}",
                bytes.len()
            ));
        }
        let actual_sha = asset_db::sha256_hex(&bytes);
        if actual_sha != expected_sha {
            return Err(format!(
                "export_manifest.json sha256 mismatch for '{rel}': expected {expected_sha}, got {actual_sha}"
            ));
        }
    }

    Ok(verified_count)
}

use crate::pen_input::PaintedSample;
use window_input::pen::{PenPhase, PenSample, PenTimeSource};

pub const PAINT_TRACE_HEADER: &str = "version,sample_idx,latency_ms,pen_pressure,pen_active,source,pointer_id,phase,x,y,tilt_x,tilt_y,t0_us,painted_us,present_us";

fn validate_dab(dab: PaintedSample, present_us: u64) -> Result<f32, String> {
    if !dab.sample.valid()
        || !matches!(dab.sample.phase, PenPhase::Down | PenPhase::Move)
        || dab.sample.t0_us > dab.painted_us
        || dab.painted_us > present_us
    {
        return Err("invalid paint sample or timestamp order".into());
    }
    Ok((present_us - dab.sample.t0_us) as f32 / 1000.0)
}

/// Decode one v2 row after header validation. Frame-only rows have no pen payload.
pub fn decode_paint_row(row: &str) -> Result<Option<(PaintedSample, u64)>, String> {
    let cols: Vec<_> = row.split(',').collect();
    if cols.len() != 15 || cols[0] != "2" {
        return Err("expected a v2 latency row".into());
    }
    let invalid = || "invalid paint trace field".to_string();
    let _: u64 = cols[1].parse().map_err(|_| invalid())?;
    let ms: f32 = cols[2].parse().map_err(|_| invalid())?;
    let pressure: f32 = cols[3].parse().map_err(|_| invalid())?;
    if !ms.is_finite() || ms < 0.0 {
        return Err(invalid());
    }
    if cols[5] == "frame_qpc"
        && cols[4] == "0"
        && pressure == 1.0
        && cols[6..].iter().all(|value| value.is_empty())
    {
        return Ok(None);
    }
    if cols[4] != "1" {
        return Err(invalid());
    }
    let sample = PenSample {
        source: match cols[5] {
            "synthetic" => PenTimeSource::Synthetic,
            "pointer_qpc" => PenTimeSource::PointerQpc,
            "dispatch_qpc" => PenTimeSource::DispatchQpc,
            "linux_monotonic" => PenTimeSource::LinuxMonotonic,
            "dispatch_monotonic" => PenTimeSource::DispatchMonotonic,
            _ => return Err(invalid()),
        },
        id: cols[6].parse().map_err(|_| invalid())?,
        phase: match cols[7] {
            "down" => PenPhase::Down,
            "move" => PenPhase::Move,
            _ => return Err(invalid()),
        },
        x: cols[8].parse().map_err(|_| invalid())?,
        y: cols[9].parse().map_err(|_| invalid())?,
        pressure,
        tilt_x: cols[10].parse().map_err(|_| invalid())?,
        tilt_y: cols[11].parse().map_err(|_| invalid())?,
        rotation: 0,
        t0_us: cols[12].parse().map_err(|_| invalid())?,
    };
    let dab = PaintedSample {
        sample,
        painted_us: cols[13].parse().map_err(|_| invalid())?,
    };
    let present_us = cols[14].parse().map_err(|_| invalid())?;
    if ms != validate_dab(dab, present_us)? {
        return Err("latency disagrees with the paint timestamps".into());
    }
    Ok(Some((dab, present_us)))
}

pub const LATENCY_CSV_HEADER: &str = "version,sample_idx,latency_ms,pen_pressure,pen_active";

/// Summary statistics from a `--log-latency` CSV capture (`Nodes 1.1`/`2.2`).
#[derive(Clone, Debug, PartialEq)]
pub struct LatencyCsvReport {
    pub sample_count: usize,
    pub pen_active_count: usize,
    pub sources: Vec<String>,
    pub min_pressure: f32,
    pub max_pressure: f32,
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    pub within_budget_16ms: bool,
}

impl LatencyCsvReport {
    pub fn summary_line(&self) -> String {
        format!(
            "latency_ok samples={} pen_active={} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3} max_ms={:.3} budget_16ms={} sources={}",
            self.sample_count,
            self.pen_active_count,
            self.p50_ms,
            self.p95_ms,
            self.p99_ms,
            self.max_ms,
            self.within_budget_16ms,
            self.sources.join("+")
        )
    }
}

pub fn analyze_latency_csv_text(text: &str) -> Result<LatencyCsvReport, String> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return Err("empty latency CSV".to_string());
    };
    let trace = header == PAINT_TRACE_HEADER;
    if !trace && header != LATENCY_CSV_HEADER {
        return Err(format!(
            "invalid latency CSV header '{header}' (expected '{LATENCY_CSV_HEADER}')"
        ));
    }

    let mut sources = std::collections::BTreeSet::new();
    let mut latencies: Vec<f32> = Vec::new();
    let mut pen_active_count = 0usize;
    let mut min_pressure = f32::INFINITY;
    let mut max_pressure = f32::NEG_INFINITY;

    for (row_idx, line) in lines.enumerate() {
        let cols: Vec<&str> = line.split(',').collect();
        if trace {
            decode_paint_row(line)?;
            sources.insert(cols[5].to_string());
        } else if cols.len() != 5 {
            return Err(format!("malformed CSV row {}: '{line}'", row_idx + 1));
        }
        if !trace && cols[0] != "1" {
            return Err(format!("unsupported latency CSV version '{}'", cols[0]));
        }
        let _: u64 = cols[1]
            .parse()
            .map_err(|_| format!("invalid sample_idx '{}' at row {}", cols[1], row_idx + 1))?;
        let lat: f32 = cols[2]
            .parse()
            .map_err(|_| format!("invalid latency_ms '{}' at row {}", cols[2], row_idx + 1))?;
        if !lat.is_finite() || lat < 0.0 {
            return Err(format!("invalid negative/non-finite latency_ms '{lat}'"));
        }
        let pres: f32 = cols[3]
            .parse()
            .map_err(|_| format!("invalid pen_pressure '{}' at row {}", cols[3], row_idx + 1))?;
        if !pres.is_finite() || !(0.0..=1.0).contains(&pres) {
            return Err(format!("pen_pressure '{pres}' out of 0.0..=1.0 range"));
        }
        let pen_active = match cols[4] {
            "1" => true,
            "0" => false,
            other => return Err(format!("invalid pen_active flag '{other}'")),
        };

        if pen_active {
            pen_active_count += 1;
        }
        min_pressure = min_pressure.min(pres);
        max_pressure = max_pressure.max(pres);
        latencies.push(lat);
    }

    if latencies.is_empty() {
        return Err("latency CSV contains zero data samples".to_string());
    }

    latencies.sort_by(f32::total_cmp);
    let n = latencies.len();
    let pct = |p: f64| -> f32 {
        let idx = ((p * (n - 1) as f64).ceil() as usize).min(n - 1);
        latencies[idx]
    };
    let p50_ms = pct(0.50);
    let p95_ms = pct(0.95);
    let p99_ms = pct(0.99);
    let max_ms = latencies[n - 1];

    Ok(LatencyCsvReport {
        sample_count: n,
        pen_active_count,
        sources: if trace {
            sources.into_iter().collect()
        } else {
            vec!["legacy_unspecified".into()]
        },
        min_pressure,
        max_pressure,
        p50_ms,
        p95_ms,
        p99_ms,
        max_ms,
        within_budget_16ms: p99_ms <= 16.67,
    })
}

pub fn analyze_latency_csv_path(path: &Path) -> Result<LatencyCsvReport, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read latency CSV {}: {e}", path.display()))?;
    analyze_latency_csv_text(&text)
}
