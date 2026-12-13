//! One editable procedural mesh bound to a node in a schema-1 scene.
//!
//! The scene stores names, hierarchy, transforms, instances and layers. Its
//! schema deliberately rejects embedded meshes. Persist the generator and
//! local-space edits alongside that scene and rebuild the derived mesh.
use std::fmt::Write;

use mesh_kernel::halfedge::Mesh;
use mesh_kernel::modifier::{Base, MAX_SUBDIV_LEVELS, Modifier, Stack};
use mesh_kernel::vec3::Vec3;
use procedural_geometry::asset::{AssetError, ProceduralAsset};
use procedural_geometry::config::ProceduralConfig;
use scene::format::{FormatError, SceneFile, read_scene, write_scene};
use scene::scene::Mesh as SceneMesh;

use crate::brush::{BrushError, SculptDab, apply_dab, parse_dab_stream};
use crate::config::SculptConfig;
use crate::mesh::SculptMesh;

const HEADER: &str = "schema=model_scene_v1";
const MAX_BYTES: usize = 1 << 20;
// Bound both the largest half-edge conversion and total replay work. These
// limits apply to this compact editable format, not to the chunked renderer.
const MAX_TRIANGLES: usize = 131_072;
const MAX_REPLAY_TRIANGLES: usize = 4_194_304;

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Width(f64),
    Floors(usize),
    Subdivide(usize),
    Dab(SculptDab),
}

#[derive(Debug)]
pub enum ModelError {
    InvalidFile,
    UnknownNode,
    Limit,
    Scene(FormatError),
    Generator(AssetError),
    Brush(BrushError),
    ParameterAfterGeometry,
    InvalidSubdivision,
    InvalidMesh,
    NoContact,
}

impl Edit {
    fn line(&self) -> String {
        match self {
            Self::Width(w) => format!("width {w}"),
            Self::Floors(n) => format!("floors {n}"),
            Self::Subdivide(n) => format!("subdivide {n}"),
            Self::Dab(d) => format!(
                "dab {},{},{},{},{},{},{},{},{}",
                d.x,
                d.y,
                d.z,
                d.radius,
                d.strength,
                d.pressure,
                d.spacing,
                d.stabilizer,
                d.timestamp_us
            ),
        }
    }

    fn parse(line: &str, cfg: &SculptConfig) -> Result<Self, ModelError> {
        let (kind, value) = line.split_once(' ').ok_or(ModelError::InvalidFile)?;
        Ok(match kind {
            "width" => Self::Width(value.parse().map_err(|_| ModelError::InvalidFile)?),
            "floors" => Self::Floors(value.parse().map_err(|_| ModelError::InvalidFile)?),
            "subdivide" => Self::Subdivide(value.parse().map_err(|_| ModelError::InvalidFile)?),
            "dab" => {
                let stream = format!("schema=dab_stream_v1\n{value}\n");
                let mut dabs = parse_dab_stream(&stream, cfg).map_err(ModelError::Brush)?;
                Self::Dab(dabs.pop().ok_or(ModelError::InvalidFile)?)
            }
            _ => return Err(ModelError::InvalidFile),
        })
    }
}

#[derive(Debug)]
pub struct ModelScene {
    file: SceneFile,
    hierarchy: String,
    target: usize,
    asset: ProceduralAsset,
    generation: ProceduralConfig,
    sculpt: SculptConfig,
    history: Vec<Edit>,
    cursor: usize,
}

impl ModelScene {
    pub fn new(
        mut file: SceneFile,
        target: usize,
        asset: ProceduralAsset,
        generation: &ProceduralConfig,
        sculpt: &SculptConfig,
    ) -> Result<Self, ModelError> {
        let hierarchy = write_scene(&file).map_err(ModelError::Scene)?;
        file.scene
            .hierarchy
            .world_matrices()
            .map_err(|_| ModelError::InvalidFile)?;
        let node = file
            .scene
            .hierarchy
            .nodes
            .get_mut(target)
            .ok_or(ModelError::UnknownNode)?;
        node.mesh = Some(0);
        let encoded = asset.serialize();
        if ProceduralAsset::deserialize(encoded.as_bytes(), generation)
            .map_err(ModelError::Generator)?
            != asset
        {
            return Err(ModelError::InvalidFile);
        }
        let mut model = Self {
            file,
            hierarchy,
            target,
            asset,
            generation: generation.clone(),
            sculpt: sculpt.clone(),
            history: Vec::new(),
            cursor: 0,
        };
        if model.serialize().len() > MAX_BYTES {
            return Err(ModelError::Limit);
        }
        let mesh = model.evaluate(&[])?;
        model.file.scene.meshes.push(mesh);
        Ok(model)
    }

    pub fn file(&self) -> &SceneFile {
        &self.file
    }

    pub fn asset(&self) -> &ProceduralAsset {
        &self.asset
    }

    pub fn history(&self) -> (&[Edit], &[Edit]) {
        self.history.split_at(self.cursor)
    }

    /// Parameters precede the local geometry edits. Undoing to an earlier
    /// parameter and editing it branches the history only after success.
    pub fn edit(&mut self, edit: Edit) -> Result<(), ModelError> {
        if self.cursor >= self.sculpt.max_undo_steps {
            return Err(ModelError::Limit);
        }
        let mut candidate = self.history[..self.cursor].to_vec();
        candidate.push(Edit::parse(&edit.line(), &self.sculpt)?);
        if self.encode(&candidate, candidate.len()).len() > MAX_BYTES {
            return Err(ModelError::Limit);
        }
        let mesh = self.evaluate(&candidate)?;
        self.file.scene.meshes[0] = mesh;
        self.cursor = candidate.len();
        self.history = candidate;
        Ok(())
    }

    fn seek(&mut self, cursor: usize) -> Result<bool, ModelError> {
        if self.cursor == cursor || cursor > self.history.len() {
            return Ok(false);
        }
        self.file.scene.meshes[0] = self.evaluate(&self.history[..cursor])?;
        self.cursor = cursor;
        Ok(true)
    }

    pub fn undo(&mut self) -> Result<bool, ModelError> {
        self.seek(self.cursor.saturating_sub(1))
    }

    pub fn redo(&mut self) -> Result<bool, ModelError> {
        self.seek(self.cursor + 1)
    }

    fn encode(&self, history: &[Edit], cursor: usize) -> String {
        let generator = self.asset.serialize();
        let mut text = format!(
            "{HEADER}\n{} {cursor} {} {} {}\n{}{}",
            self.target,
            history.len(),
            self.hierarchy.len(),
            generator.len(),
            self.hierarchy,
            generator
        );
        for edit in history {
            writeln!(text, "{}", edit.line()).expect("writing to a String");
        }
        text
    }

    pub fn serialize(&self) -> String {
        self.encode(&self.history, self.cursor)
    }

    pub fn open(
        text: &str,
        generation: &ProceduralConfig,
        sculpt: &SculptConfig,
    ) -> Result<Self, ModelError> {
        if text.len() > MAX_BYTES {
            return Err(ModelError::Limit);
        }
        let (schema, rest) = text.split_once('\n').ok_or(ModelError::InvalidFile)?;
        if schema != HEADER {
            return Err(ModelError::InvalidFile);
        }
        let (fields, rest) = rest.split_once('\n').ok_or(ModelError::InvalidFile)?;
        let mut numbers = fields.split(' ');
        let mut next = || {
            numbers
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or(ModelError::InvalidFile)
        };
        let (target, cursor, count, scene_len, asset_len) =
            (next()?, next()?, next()?, next()?, next()?);
        if numbers.next().is_some() || count > sculpt.max_undo_steps || cursor > count {
            return Err(ModelError::InvalidFile);
        }
        let (hierarchy, rest) = rest
            .split_at_checked(scene_len)
            .ok_or(ModelError::InvalidFile)?;
        let (generator, edits) = rest
            .split_at_checked(asset_len)
            .ok_or(ModelError::InvalidFile)?;
        let file = read_scene(hierarchy).map_err(ModelError::Scene)?;
        let asset = ProceduralAsset::deserialize(generator.as_bytes(), generation)
            .map_err(ModelError::Generator)?;
        let mut model = Self::new(file, target, asset, generation, sculpt)?;
        for line in edits.lines() {
            if model.history.len() == count {
                return Err(ModelError::InvalidFile);
            }
            model.history.push(Edit::parse(line, sculpt)?);
        }
        model.cursor = cursor;
        if model.history.len() != count || model.serialize() != text {
            return Err(ModelError::InvalidFile);
        }
        // Validate the redo branch too, without publishing a partial document.
        if cursor < count {
            model.evaluate(&model.history)?;
        }
        model.file.scene.meshes[0] = model.evaluate(&model.history[..cursor])?;
        Ok(model)
    }

    fn evaluate(&self, edits: &[Edit]) -> Result<SceneMesh, ModelError> {
        let cfg = &self.generation;
        let mut instance = self.asset.instantiate(cfg).map_err(ModelError::Generator)?;
        let mut geometry = edits;
        while let Some((edit, rest)) = geometry.split_first() {
            match edit {
                Edit::Width(w) => instance.set_width(*w, cfg),
                Edit::Floors(n) => instance.set_floors(*n, cfg),
                _ => break,
            }
            .map_err(ModelError::Generator)?;
            geometry = rest;
        }
        let (source, _) = instance.evaluate_mesh(cfg).map_err(ModelError::Generator)?;
        let limit = MAX_TRIANGLES
            .min(self.sculpt.max_faces)
            .min(self.sculpt.max_triangles);
        // Charge every operation, including those after undo, before building
        // the first potentially expensive half-edge mesh.
        let mut size = source.faces.len().checked_mul(2).ok_or(ModelError::Limit)?;
        if size > limit {
            return Err(ModelError::Limit);
        }
        let mut remaining = MAX_REPLAY_TRIANGLES;
        for edit in geometry {
            match edit {
                Edit::Subdivide(n) => {
                    if *n == 0 || *n > MAX_SUBDIV_LEVELS || *n > self.sculpt.max_subdiv_levels {
                        return Err(ModelError::InvalidSubdivision);
                    }
                    // Each triangle becomes three quads. Later levels split each
                    // quad into four. Final triangulation yields two per quad.
                    size = size
                        .checked_mul(6 * 4usize.pow((*n - 1) as u32))
                        .filter(|count| *count <= limit)
                        .ok_or(ModelError::Limit)?;
                }
                Edit::Dab(_) => (),
                _ => return Err(ModelError::ParameterAfterGeometry),
            }
            remaining = remaining.checked_sub(size).ok_or(ModelError::Limit)?;
        }

        let triangles = source
            .faces
            .into_iter()
            .flat_map(|[a, b, c, d]| [[a, b, c], [a, c, d]])
            .collect();
        let mut mesh = self.sculpt_mesh(source.positions, triangles)?;
        for edit in geometry {
            match edit {
                Edit::Subdivide(n) => {
                    let vertices = mesh
                        .positions
                        .into_iter()
                        .map(|[x, y, z]| Vec3::new(x, y, z))
                        .collect();
                    let base = Base {
                        mesh: Mesh::from_triangles(vertices, &mesh.triangles)
                            .map_err(|_| ModelError::InvalidMesh)?,
                        attrs: Default::default(),
                    };
                    let mut stack = Stack::new();
                    stack
                        .insert(0, Modifier::Subdivide { levels: *n })
                        .map_err(|_| ModelError::InvalidSubdivision)?;
                    let result = stack
                        .evaluate(&base)
                        .map_err(|_| ModelError::InvalidSubdivision)?;
                    if !result.is_watertight() {
                        return Err(ModelError::InvalidMesh);
                    }
                    let (vertices, triangles) = result.to_triangles();
                    mesh = self.sculpt_mesh(
                        vertices.into_iter().map(|p| [p.x, p.y, p.z]).collect(),
                        triangles,
                    )?;
                }
                Edit::Dab(dab) => {
                    let touched =
                        apply_dab(&mut mesh, dab, &self.sculpt).map_err(ModelError::Brush)?;
                    if touched == 0 || dab.strength == 0.0 || dab.pressure == 0.0 {
                        return Err(ModelError::NoContact);
                    }
                }
                _ => return Err(ModelError::ParameterAfterGeometry),
            }
        }
        Ok(SceneMesh {
            positions: mesh
                .positions
                .into_iter()
                .map(|p| p.map(|v| v as f32))
                .collect(),
            indices: mesh
                .triangles
                .into_iter()
                .flatten()
                .map(|i| i as u32)
                .collect(),
        })
    }

    fn sculpt_mesh(
        &self,
        positions: Vec<[f64; 3]>,
        triangles: Vec<[usize; 3]>,
    ) -> Result<SculptMesh, ModelError> {
        let masks = vec![1.0; positions.len()];
        SculptMesh::from_parts(positions, masks, triangles, &self.sculpt)
            .map_err(|_| ModelError::InvalidMesh)
    }
}
