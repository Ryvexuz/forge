//! One editable rectangular extrusion, a TET10 study and its authored Habit spawn.
//! Opening replays up to sixteen revisions and verifies every derived artifact.
//! The project stores the spawn rather than an in-flight solver checkpoint.
//! Peak stress and the stress ratio are preview values only.
use crate::{
    capability_pipeline::providers::{
        simulation::solve_cad_candidate, studio_workflows::publish_cad_solid,
    },
    game_preview::StudyLevel,
    studio_shell::SimStudioState,
};
use asset_db::sha256_hex;
use foundation::serial::{Envelope, Value, decode_binary, encode_binary};
use game_runtime::win32_game::InputState;
use live_link::{LiveDocument, MaterialSpec, PartGeometry, PlayableLevel};
use parametric_cad::{
    history::CommandHistory,
    model::{
        DimensionAxis, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, PartDocument,
        SketchConstraint as C, SketchPlane, SketchPoint, SketchSegment, SketchSpec,
    },
    settings::ParametricConfig,
    transaction::PartSession,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_BYTES: usize = 512 * 1024;
const MAX_REVISIONS: usize = 16;
const UNITS: &str =
    "CAD mm XYZ Z-up corner; FEM m Y-up corner; body m Y-up center; load kN -Y; impulse N s +Y";
type Fields = BTreeMap<String, Value>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn bytes(value: &Value) -> Result<Vec<u8>, String> {
    encode_binary(value).map_err(err)
}
fn text<'a>(m: &'a Fields, key: &str) -> Result<&'a str, String> {
    match m.get(key) {
        Some(Value::Str(v)) => Ok(v),
        _ => Err(format!("missing text field {key}")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    /// Clamped left face, distributed right-face traction.
    Cantilever,
    /// Pin and roller, distributed line load across the top at midspan.
    PinRoller,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StudySpec {
    /// CAD length, depth and height along X, Y and Z in millimetres.
    pub dims_mm: [f64; 3],
    pub material: MaterialSpec,
    pub load_kn: f32,
    pub support: Support,
}
impl StudySpec {
    fn validate(&self) -> Result<(), String> {
        self.material.validate().map_err(err)?;
        if self.material.name.len() > 128
            || self.material.name.trim().is_empty()
            || self.material.name.contains([';', '=', '\r', '\n', '\0'])
        {
            return Err("expected an unambiguous material name".into());
        }
        if !self.load_kn.is_finite()
            || self.load_kn <= 0.
            || self.dims_mm.iter().any(|v| !v.is_finite() || *v <= 0.)
        {
            return Err("expected positive finite dimensions and downward load".into());
        }
        Ok(())
    }
    fn value(&self) -> Value {
        let m = &self.material;
        let [w, d, h] = self.dims_mm;
        Value::Map(
            [
                ("length_mm", Value::Float(w)),
                ("depth_mm", Value::Float(d)),
                ("height_mm", Value::Float(h)),
                ("material", Value::Str(m.name.clone())),
                ("density_kg_m3", Value::Float(m.density_kg_m3)),
                ("youngs_modulus_pa", Value::Float(m.youngs_modulus_pa)),
                ("poisson_ratio", Value::Float(m.poisson_ratio)),
                ("yield_strength_pa", Value::Float(m.yield_strength_pa)),
                ("friction_coeff", Value::Float(m.friction_coeff)),
                ("restitution_coeff", Value::Float(m.restitution_coeff)),
                ("load_kn", Value::Float(f64::from(self.load_kn))),
                (
                    "support",
                    Value::Str(
                        match self.support {
                            Support::Cantilever => "clamped_face",
                            Support::PinRoller => "pin_roller",
                        }
                        .into(),
                    ),
                ),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v))
            .collect(),
        )
    }
    fn read(v: &Value) -> Result<Self, String> {
        let Value::Map(m) = v else {
            return Err("invalid study revision".into());
        };
        let number = |key: &str| match m.get(key) {
            Some(Value::Float(f)) => Ok(*f),
            _ => Err(format!("missing numeric field {key}")),
        };
        let spec = Self {
            dims_mm: [
                number("length_mm")?,
                number("depth_mm")?,
                number("height_mm")?,
            ],
            material: MaterialSpec {
                name: text(m, "material")?.into(),
                density_kg_m3: number("density_kg_m3")?,
                youngs_modulus_pa: number("youngs_modulus_pa")?,
                poisson_ratio: number("poisson_ratio")?,
                yield_strength_pa: number("yield_strength_pa")?,
                friction_coeff: number("friction_coeff")?,
                restitution_coeff: number("restitution_coeff")?,
            },
            load_kn: number("load_kn")? as f32,
            support: match text(m, "support")? {
                "clamped_face" => Support::Cantilever,
                "pin_roller" => Support::PinRoller,
                _ => return Err("unsupported support".into()),
            },
        };
        if &spec.value() != v {
            return Err("noncanonical study revision".into());
        }
        Ok(spec)
    }
}

fn prism([w, d, h]: [f64; 3]) -> Result<PartSession, String> {
    let cfg = ParametricConfig::parse_strict_toml(include_str!(
        "../../../domains/cad/parametric-cad/broadsword.toml"
    ))
    .map_err(err)?;
    let sketch = SketchSpec {
        plane: SketchPlane::XY,
        points: [(0., 0.), (w, 0.), (w, d), (0., d)]
            .into_iter()
            .enumerate()
            .map(|(i, (x, y))| SketchPoint { id: i as u32, x, y })
            .collect(),
        segments: (0..4)
            .map(|id| SketchSegment {
                id,
                start: id,
                end: (id + 1) % 4,
            })
            .collect(),
        constraints: vec![
            C::FixedPoint {
                point: 0,
                x: 0.,
                y: 0.,
            },
            C::Horizontal { p1: 0, p2: 1 },
            C::NamedDimension {
                name: "w".into(),
                p1: 0,
                p2: 1,
                axis: DimensionAxis::X,
                value_mm: w,
            },
            C::Vertical { p1: 1, p2: 2 },
            C::NamedDimension {
                name: "d".into(),
                p1: 1,
                p2: 2,
                axis: DimensionAxis::Y,
                value_mm: d,
            },
            C::Horizontal { p1: 3, p2: 2 },
            C::Vertical { p1: 0, p2: 3 },
        ],
    };
    let extrusion = ExtrudeSpec {
        sketch: FeatureId(1),
        base_solid: None,
        attach_face: None,
        height_mm: h,
        height_dim_name: Some("h".into()),
        direction_sign: 1,
    };
    let mut doc = PartDocument::new();
    doc.features.push(FeatureNode {
        id: FeatureId(1),
        kind: FeatureKind::Sketch(sketch),
    });
    doc.features.push(FeatureNode {
        id: FeatureId(2),
        kind: FeatureKind::Extrude(extrusion),
    });
    PartSession::from_document(doc, CommandHistory::new(), cfg).map_err(err)
}

struct Revision {
    name: String,
    history: Vec<StudySpec>,
    doc: LiveDocument,
    part: PartSession,
    step: String,
    study_uri: String,
}
impl Revision {
    fn replay(name: &str, history: Vec<StudySpec>) -> Result<Self, String> {
        if name.is_empty()
            || name.len() > 32
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err("expected a local part identifier".into());
        }
        if !(1..=MAX_REVISIONS).contains(&history.len()) || history.windows(2).any(|p| p[0] == p[1])
        {
            return Err("expected 1 to 16 distinct successive revisions".into());
        }
        for item in &history {
            item.validate()?;
        }
        let mut part = prism(history[0].dims_mm)?;
        let mut doc = LiveDocument::new();
        let mut step = String::new();
        let mut study_uri = String::new();
        let mut prefix = Vec::new();
        for (i, spec) in history.iter().enumerate() {
            if i > 0 {
                for (k, (id, dimension)) in [(1, "w"), (1, "d"), (2, "h")].into_iter().enumerate() {
                    if spec.dims_mm[k] != history[i - 1].dims_mm[k] {
                        part.edit_dimension(FeatureId(id), dimension, spec.dims_mm[k])
                            .map_err(err)?;
                    }
                }
            }
            let solid = part.final_solid().ok_or("missing regenerated extrusion")?;
            // Only the validated rectangular prism may use the box analysis and collider.
            if solid.vertices().len() != 8
                || solid.faces().len() != 6
                || solid.edges().len() != 12
                || (0..8).any(|mask| {
                    !solid.vertices().iter().any(|v| {
                        (0..3).all(|axis| {
                            let x = if mask & (1 << axis) == 0 {
                                0.
                            } else {
                                spec.dims_mm[axis]
                            };
                            (v.point[axis] - x).abs() <= part.brep_config().length_tol_mm
                        })
                    })
                })
            {
                return Err("regenerated part is not the requested rectangular prism".into());
            }
            let volume = solid.mass_properties().map_err(err)?.volume_mm3;
            let expected = spec.dims_mm.iter().product::<f64>();
            if !volume.is_finite()
                || !expected.is_finite()
                || (volume - expected).abs() > expected * 1e-7
            {
                return Err("regenerated volume mismatch".into());
            }
            prefix.push(spec.value());
            let identity = sha256_hex(&bytes(&Value::List(prefix.clone()))?);
            let generated =
                brep_kernel::step::export_step_solid(solid, part.brep_config()).map_err(err)?;
            let file_name = format!("FILE_NAME('{name}-r{}-{identity}.step'", i + 1);
            step = generated.replacen("FILE_NAME('export.step'", &file_name, 1);
            if generated == step {
                return Err("missing STEP revision header".into());
            }
            publish_cad_solid(
                &mut doc,
                name.into(),
                spec.dims_mm,
                spec.material.clone(),
                PartGeometry::RectangularBox,
                solid,
                step.clone(),
            )?;
            let dims = doc.verified_part(name).map_err(err)?.dimensions_m;
            let mut sim = SimStudioState {
                preset_idx: usize::from(spec.support == Support::PinRoller),
                supported_strip: false,
                load_kn: spec.load_kn,
                stiffness_gpa: (spec.material.youngs_modulus_pa / 1e9) as f32,
                length_m: dims[0] as f32,
                ..SimStudioState::default()
            };
            study_uri =
                solve_cad_candidate(&mut sim, &mut doc, name, dims, &spec.material)?.asset_uri;
        }
        Ok(Self {
            name: name.into(),
            history,
            doc,
            part,
            step,
            study_uri,
        })
    }
    fn fem(&self) -> Result<&[u8], String> {
        let part = self.doc.verified_part(&self.name).map_err(err)?;
        // The attached game record is a summary. Persist the solver export so
        // the archive binds the load, reactions, support and preview flags too.
        let record = self
            .doc
            .db
            .get_by_uri(&self.study_uri)
            .ok_or("missing FEM export")?;
        if self.doc.db.dependencies(record.id) != [part.asset_id] {
            return Err("foreign FEM export".into());
        }
        Ok(record.payload.as_slice())
    }
}

pub struct EngineeringProject {
    current: Revision,
    level: StudyLevel,
}

impl EngineeringProject {
    pub fn new(
        name: &str,
        spec: StudySpec,
        scene: &PlayableLevel,
        placement: [f64; 3],
        impulse_y_ns: f64,
    ) -> Result<Self, String> {
        let current = Revision::replay(name, vec![spec])?;
        let source = current.doc.spawn_bound_game_body(name).map_err(err)?;
        let level = StudyLevel::spawn(&current.doc, scene, &source, placement, impulse_y_ns)?;
        Ok(Self { current, level })
    }
    /// Rebuild in isolation. A failed solve or invalid spawn keeps the current game and part.
    pub fn revise(&mut self, spec: StudySpec) -> Result<(), String> {
        let mut history = self.current.history.clone();
        history.push(spec);
        let next = Revision::replay(&self.current.name, history)?;
        let source = next.doc.spawn_bound_game_body(&next.name).map_err(err)?;
        self.level.replace(&next.doc, &source)?;
        self.current = next;
        Ok(())
    }
    pub fn step(&mut self, input: &InputState) -> Result<(), String> {
        self.level.step(&self.current.doc, input)
    }
    pub fn render(&mut self, bgra: &mut [u8], width: usize, height: usize) -> Result<(), String> {
        self.level.render(&self.current.doc, bgra, width, height)
    }
    pub fn level(&self) -> &StudyLevel {
        &self.level
    }
    pub fn document(&self) -> &LiveDocument {
        &self.current.doc
    }
    pub fn generation(&self) -> usize {
        self.current.history.len()
    }
    pub fn spec(&self) -> &StudySpec {
        self.current
            .history
            .last()
            .expect("validated nonempty history")
    }
    pub fn step_bytes(&self) -> &[u8] {
        self.current.step.as_bytes()
    }
    pub fn fem_bytes(&self) -> &[u8] {
        self.current.fem().expect("verified immutable study")
    }
    pub fn part(&self) -> &PartSession {
        &self.current.part
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let level = self.level.save(self.document())?;
        if level.len() > 128 * 1024 {
            return Err("study level too large to reopen".into());
        }
        let mut m = Fields::from([
            ("name".into(), Value::Str(self.current.name.clone())),
            ("units".into(), Value::Str(UNITS.into())),
            (
                "revisions".into(),
                Value::List(self.current.history.iter().map(StudySpec::value).collect()),
            ),
            (
                "pcad".into(),
                Value::Str(self.part().save_to_string().map_err(err)?),
            ),
            ("step".into(), Value::Bytes(self.step_bytes().to_vec())),
            ("fem".into(), Value::Bytes(self.current.fem()?.to_vec())),
            ("level".into(), Value::Bytes(level)),
        ]);
        let digest = sha256_hex(&bytes(&Value::Map(m.clone()))?);
        m.insert("digest".into(), Value::Str(digest));
        let payload = bytes(
            &Envelope {
                schema: 1,
                data: Value::Map(m),
            }
            .to_value(),
        )?;
        if payload.len() > MAX_BYTES {
            return Err("project too large".into());
        }
        Ok(payload)
    }
    pub fn decode(payload: &[u8]) -> Result<Self, String> {
        if payload.len() > MAX_BYTES {
            return Err("project too large".into());
        }
        let envelope = Envelope::from_value(&decode_binary(payload).map_err(err)?).map_err(err)?;
        let Envelope {
            schema: 1,
            data: Value::Map(mut m),
        } = envelope
        else {
            return Err("unknown engineering project schema".into());
        };
        if m.remove("digest") != Some(Value::Str(sha256_hex(&bytes(&Value::Map(m.clone()))?))) {
            return Err("damaged project checksum".into());
        }
        if text(&m, "units")? != UNITS {
            return Err("unknown units or coordinate frame".into());
        }
        let Some(Value::List(records)) = m.get("revisions") else {
            return Err("missing project revisions".into());
        };
        if records.len() > MAX_REVISIONS {
            return Err("project history too long".into());
        }
        let history = records
            .iter()
            .map(StudySpec::read)
            .collect::<Result<Vec<_>, _>>()?;
        let current = Revision::replay(text(&m, "name")?, history)?;
        if current.part.save_to_string().map_err(err)? != text(&m, "pcad")? {
            return Err("stale or unsupported parametric part".into());
        }
        let blob = |key: &str| match m.get(key) {
            Some(Value::Bytes(b)) => Ok(b.as_slice()),
            _ => Err(format!("missing project {key}")),
        };
        if current.step.as_bytes() != blob("step")? {
            return Err("stale or foreign STEP revision".into());
        }
        if current.fem()? != blob("fem")? {
            return Err("stale or foreign FEM analysis".into());
        }
        let level = StudyLevel::open(&current.doc, blob("level")?)?;
        let project = Self { current, level };
        if project.encode()? != payload {
            return Err("noncanonical project".into());
        }
        Ok(project)
    }
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut data = Vec::new();
        fs::File::open(path)
            .map_err(err)?
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut data)
            .map_err(err)?;
        Self::decode(&data)
    }
    /// Publish a new revision beside the prior one. No existing path is replaced.
    /// The destination directory must exist and support same-volume hard links.
    pub fn save_new(&self, path: &Path) -> Result<(), String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut stage_name = path
            .file_name()
            .ok_or("missing project filename")?
            .to_owned();
        if path.try_exists().map_err(err)? {
            return Err("choose a new project path".into());
        }
        let data = self.encode()?;
        stage_name.push(format!(
            ".study-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let stage = path.with_file_name(stage_name);
        let mut f = fs::File::create_new(&stage).map_err(err)?;
        let result = (|| {
            f.write_all(&data)?;
            f.sync_all()?;
            drop(f);
            fs::hard_link(&stage, path)
        })();
        let cleanup = fs::remove_file(&stage);
        result.map_err(err)?;
        cleanup.map_err(|e| format!("project published but could not remove staging link: {e}"))
    }
}
