//! One editable rectangular extrusion, a TET10 study and its authored Habit spawn.
//! Opening replays up to sixteen revisions and verifies every derived artifact.
//! The project stores the spawn rather than an in-flight solver checkpoint.
//! Peak stress and the stress ratio are preview values only.
use crate::{
    capability_pipeline::providers::{
        simulation::{solve_cad_candidate, verify_fem_export},
        studio_workflows::publish_cad_solid,
    },
    game_preview::StudyLevel,
    studio_shell::SimStudioState,
};
use asset_db::sha256_hex;
use foundation::serial::{Envelope, Value, decode_binary, encode_binary};
use game_runtime::win32_game::InputState;
use live_link::{
    LiveDocument, MaterialSpec, PartGeometry, PartProfile, PlayableLevel, ProfileSync,
};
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
        Self::replay_with_progress(name, history, &|_, _| Ok(()))
    }
    fn replay_with_progress(
        name: &str,
        history: Vec<StudySpec>,
        progress: &dyn Fn(usize, usize) -> Result<(), String>,
    ) -> Result<Self, String> {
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
            progress(i, history.len())?;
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
            // Stamp the CAD geometry revision the publication below must carry,
            // so the STEP bytes, FEM export and runtime body name the same one.
            let geometry_revision = doc.next_geometry_revision(name);
            let file_name = format!(
                "FILE_NAME('{name}-r{}-g{geometry_revision}-{identity}.step'",
                i + 1
            );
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
            let published = doc.verified_part(name).map_err(err)?;
            if published.geometry_revision != geometry_revision {
                return Err("CAD publication skipped its stamped geometry revision".into());
            }
            let dims = published.dimensions_m;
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
            let solved = doc.verified_part(name).map_err(err)?;
            if solved.geometry_revision != geometry_revision {
                return Err("FEM re-solve is not bound to the edited CAD geometry".into());
            }
        }
        progress(history.len(), history.len())?;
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
        verify_fem_export(part, &record.payload)?;
        Ok(record.payload.as_slice())
    }
}

pub struct EngineeringProject {
    current: Revision,
    level: StudyLevel,
}

/// Only the bounded, authored input history crosses from a running Study to
/// the replay worker. No view, live game or external handle travels with it.
#[derive(Clone)]
pub(crate) struct StudyEdit {
    name: String,
    history: Vec<StudySpec>,
    base: usize,
}

pub(crate) struct SolvedEdit {
    next: Revision,
    base: usize,
}

impl StudyEdit {
    pub(crate) fn spec(&self) -> &StudySpec {
        self.history.last().expect("open study has a revision")
    }

    pub(crate) fn push(&mut self, spec: StudySpec) -> Result<(), String> {
        spec.validate()?;
        if self.history.len() == MAX_REVISIONS || *self.spec() == spec {
            return Err("expected 1 to 16 distinct successive revisions".into());
        }
        self.history.push(spec);
        Ok(())
    }

    pub(crate) fn solve(
        self,
        progress: &dyn Fn(usize, usize) -> Result<(), String>,
    ) -> Result<SolvedEdit, String> {
        let next = Revision::replay_with_progress(&self.name, self.history, progress)?;
        next.fem()?;
        Ok(SolvedEdit {
            next,
            base: self.base,
        })
    }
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
        let mut edit = self.propose();
        edit.push(spec)?;
        self.accept(edit.solve(&|_, _| Ok(()))?)
    }

    pub(crate) fn propose(&self) -> StudyEdit {
        StudyEdit {
            name: self.current.name.clone(),
            history: self.current.history.clone(),
            base: self.generation(),
        }
    }

    pub(crate) fn accept(&mut self, solved: SolvedEdit) -> Result<(), String> {
        let SolvedEdit { next, base } = solved;
        if next.name != self.current.name || next.history[..base] != self.current.history {
            return Err("Study revision was superseded".into());
        }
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
    /// CAD geometry revision shared by the STEP export, FEM export and running body.
    pub fn geometry_revision(&self) -> u64 {
        self.level.source().part.geometry_revision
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
        // Name a stale or tampered revision binding before the byte comparison.
        verify_fem_export(
            current.doc.verified_part(&current.name).map_err(err)?,
            blob("fem")?,
        )?;
        if current.fem()? != blob("fem")? {
            return Err("stale or foreign FEM analysis".into());
        }
        let level = StudyLevel::open(&current.doc, blob("level")?)?;
        let part = current.doc.verified_part(&current.name).map_err(err)?;
        if level.source().part.geometry_revision != part.geometry_revision {
            return Err("stale runtime body: geometry_revision does not match CAD".into());
        }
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

/// Text header of a multi-profile engineering live-link file (`--engineering`).
pub const LINK_HEADER: &str = "bseng 1";
const LINK_MAX_BYTES: usize = 64 * 1024;

/// One authored profile revision. Profile dimensions are in metres.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileRevision {
    pub profile: PartProfile,
    pub material: MaterialSpec,
    pub load_kn: f64,
}

/// A text engineering live-link project: one part whose successive profile
/// revisions replay through CAD, the cantilever FEM study and a Habit level.
///
/// ```text
/// bseng 1
/// part arm
/// placement 0.5 1.8 1.25
/// impulse 12.96
/// rev box 1000 80 120 aluminum 0.75
/// rev l_bracket 800 100 60 10 steel 1.5
/// rev hollow_tube 1200 60 5 steel 1.0
/// ```
///
/// `rev` dimensions are millimetres: box `LENGTH HEIGHT DEPTH`, l_bracket
/// `LENGTH HEIGHT DEPTH THICKNESS`, hollow_tube `LENGTH OUTER_DIAMETER WALL`.
/// Placement is the body centre in metres, impulse is vertical in N s.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineeringLinkFile {
    pub part: String,
    pub placement: [f64; 3],
    pub impulse_y_ns: f64,
    pub revisions: Vec<ProfileRevision>,
}

fn link_number(word: &str) -> Result<f64, String> {
    let v: f64 = word.parse().map_err(|_| format!("invalid number {word}"))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("non-finite number {word}"))
    }
}

fn link_material(name: &str) -> Result<MaterialSpec, String> {
    match name {
        "aluminum" => Ok(MaterialSpec::aluminum_6061()),
        "steel" => Ok(MaterialSpec::structural_steel()),
        _ => Err(format!("unknown material {name}; choose aluminum or steel")),
    }
}

fn link_material_name(m: &MaterialSpec) -> Result<&'static str, String> {
    if *m == MaterialSpec::aluminum_6061() {
        Ok("aluminum")
    } else if *m == MaterialSpec::structural_steel() {
        Ok("steel")
    } else {
        Err("link files support aluminum or steel".into())
    }
}

impl EngineeringLinkFile {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > LINK_MAX_BYTES {
            return Err("engineering link file too large".into());
        }
        let mut lines = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'));
        if lines.next() != Some(LINK_HEADER) {
            return Err(format!("expected header `{LINK_HEADER}`"));
        }
        let (mut part, mut placement, mut impulse) = (None, None, None);
        let mut revisions = Vec::new();
        for line in lines {
            let words: Vec<_> = line.split_whitespace().collect();
            let mm = |w: &[&str]| -> Result<Vec<f64>, String> {
                w.iter().map(|v| link_number(v).map(|x| x * 1e-3)).collect()
            };
            match words.as_slice() {
                ["part", name] if part.is_none() => part = Some((*name).to_string()),
                ["placement", x, y, z] if placement.is_none() => {
                    placement = Some([link_number(x)?, link_number(y)?, link_number(z)?]);
                }
                ["impulse", v] if impulse.is_none() => impulse = Some(link_number(v)?),
                ["rev", "box", l, h, d, mat, load] => revisions.push(ProfileRevision {
                    profile: PartProfile::Box {
                        dims_m: mm(&[l, h, d])?.try_into().expect("three values"),
                    },
                    material: link_material(mat)?,
                    load_kn: link_number(load)?,
                }),
                ["rev", "l_bracket", l, h, d, t, mat, load] => {
                    let v = mm(&[l, h, d, t])?;
                    revisions.push(ProfileRevision {
                        profile: PartProfile::LBracket {
                            length_m: v[0],
                            height_m: v[1],
                            depth_m: v[2],
                            thickness_m: v[3],
                        },
                        material: link_material(mat)?,
                        load_kn: link_number(load)?,
                    });
                }
                ["rev", "hollow_tube", l, od, w, mat, load] => {
                    let v = mm(&[l, od, w])?;
                    revisions.push(ProfileRevision {
                        profile: PartProfile::HollowTube {
                            length_m: v[0],
                            outer_diameter_m: v[1],
                            wall_m: v[2],
                        },
                        material: link_material(mat)?,
                        load_kn: link_number(load)?,
                    });
                }
                _ => return Err(format!("unrecognised engineering link line `{line}`")),
            }
        }
        let file = Self {
            part: part.ok_or("missing `part NAME`")?,
            placement: placement.unwrap_or([0.5, 1.8, 1.25]),
            impulse_y_ns: impulse.unwrap_or(0.),
            revisions,
        };
        if file.part.is_empty()
            || file.part.len() > 32
            || !file
                .part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err("expected a local part identifier".into());
        }
        if !(1..=MAX_REVISIONS).contains(&file.revisions.len()) {
            return Err("expected 1 to 16 `rev` lines".into());
        }
        Ok(file)
    }

    pub fn to_text(&self) -> Result<String, String> {
        let [x, y, z] = self.placement;
        let mut out = format!(
            "{LINK_HEADER}\npart {}\nplacement {x:?} {y:?} {z:?}\nimpulse {:?}\n",
            self.part, self.impulse_y_ns
        );
        for r in &self.revisions {
            let mm: Vec<String> = r
                .profile
                .parameters_m()
                .iter()
                .map(|(_, v)| format!("{:?}", v * 1e3))
                .collect();
            out.push_str(&format!(
                "rev {} {} {} {:?}\n",
                r.profile.kind_name(),
                mm.join(" "),
                link_material_name(&r.material)?,
                r.load_kn
            ));
        }
        Ok(out)
    }
}

fn link_scene() -> PlayableLevel {
    let mut field = PlayableLevel::new("Engineering bay");
    field.player_spawn = [0., 0., 4.];
    for (id, kind, pos) in [
        (
            1,
            live_link::LevelEntityKind::PlayerSpawn,
            field.player_spawn,
        ),
        (2, live_link::LevelEntityKind::Crystal, [0., 0., -7.]),
    ] {
        field.entities.push(live_link::LevelEntity {
            id,
            name: format!("Marker{id}"),
            kind,
            pos,
            yaw: 0.,
            speed: 0.,
        });
    }
    field
}

/// Hashes that bind one live-link generation across CAD, FEM and the level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkReport {
    pub part: String,
    pub generation: usize,
    pub profile: &'static str,
    pub source_version: u64,
    /// SHA-256 of the CAD asset payload in the live document.
    pub cad_sha256: String,
    /// `source_sha256` recorded on the FEM asset.
    pub fem_source_sha256: String,
    /// SHA-256 of the FEM asset payload.
    pub fem_sha256: String,
    /// Source payload SHA-256 of the body the Habit level simulates.
    pub level_source_sha256: String,
    /// FEM asset bound into the level's body record.
    pub level_fem_sha256: String,
    /// `geometry_revision` of the CAD part, the FEM asset and the level body.
    pub geometry_revision: u64,
    pub fem_geometry_revision: u64,
    pub level_geometry_revision: u64,
}

impl std::fmt::Display for LinkReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "part={} generation={} profile={} source_version={} cad_sha256={} fem_source_sha256={} fem_sha256={} level_source_sha256={} level_fem_sha256={} geometry_revision={} fem_geometry_revision={} level_geometry_revision={}",
            self.part,
            self.generation,
            self.profile,
            self.source_version,
            self.cad_sha256,
            self.fem_source_sha256,
            self.fem_sha256,
            self.level_source_sha256,
            self.level_fem_sha256,
            self.geometry_revision,
            self.fem_geometry_revision,
            self.level_geometry_revision
        )
    }
}

/// Multi-profile CAD -> FEM -> `StudyLevel` live link. Every revision replays
/// through `LiveDocument::sync_part_profile` with the version it supersedes.
/// A reload builds a complete candidate and only replaces this project when
/// every revision, the study and the level spawn succeed.
pub struct ProfileProject {
    file: EngineeringLinkFile,
    doc: LiveDocument,
    syncs: Vec<ProfileSync>,
    level: StudyLevel,
}

impl ProfileProject {
    pub fn build(file: EngineeringLinkFile) -> Result<Self, String> {
        let mut doc = LiveDocument::new();
        let mut syncs: Vec<ProfileSync> = Vec::with_capacity(file.revisions.len());
        for (i, r) in file.revisions.iter().enumerate() {
            let sync = doc
                .sync_part_profile(
                    &file.part,
                    syncs.last().map(|s| s.source_version),
                    &r.profile,
                    r.material.clone(),
                    r.load_kn,
                )
                .map_err(|e| format!("revision {}: {e}", i + 1))?;
            syncs.push(sync);
        }
        let body = doc.spawn_bound_game_body(&file.part).map_err(err)?;
        let level = StudyLevel::spawn(
            &doc,
            &link_scene(),
            &body,
            file.placement,
            file.impulse_y_ns,
        )?;
        Ok(Self {
            file,
            doc,
            syncs,
            level,
        })
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        Self::build(EngineeringLinkFile::parse(text)?)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let mut data = String::new();
        fs::File::open(path)
            .map_err(err)?
            .take((LINK_MAX_BYTES + 1) as u64)
            .read_to_string(&mut data)
            .map_err(err)?;
        Self::parse(&data)
    }

    /// Replace this project with `file` only if it builds completely.
    pub fn reload(&mut self, file: EngineeringLinkFile) -> Result<bool, String> {
        if file == self.file {
            return Ok(false);
        }
        *self = Self::build(file)?;
        Ok(true)
    }

    /// Apply one more revision through the same atomic rebuild.
    pub fn revise(&mut self, revision: ProfileRevision) -> Result<(), String> {
        let mut next = self.file.clone();
        next.revisions.push(revision);
        if next.revisions.len() > MAX_REVISIONS {
            return Err("project history too long".into());
        }
        self.reload(next).map(|_| ())
    }

    pub fn file(&self) -> &EngineeringLinkFile {
        &self.file
    }
    pub fn document(&self) -> &LiveDocument {
        &self.doc
    }
    pub fn level(&self) -> &StudyLevel {
        &self.level
    }
    pub fn syncs(&self) -> &[ProfileSync] {
        &self.syncs
    }
    pub fn generation(&self) -> usize {
        self.syncs.len()
    }
    pub fn current(&self) -> &ProfileSync {
        self.syncs.last().expect("validated nonempty history")
    }
    pub fn step(&mut self, input: &InputState) -> Result<(), String> {
        self.level.step(&self.doc, input)
    }
    pub fn render(&mut self, bgra: &mut [u8], width: usize, height: usize) -> Result<(), String> {
        self.level.render(&self.doc, bgra, width, height)
    }

    pub fn report(&self) -> Result<LinkReport, String> {
        let part = &self.file.part;
        let cad = self
            .doc
            .db
            .get_by_uri(&format!("live://cad/{part}"))
            .ok_or("missing CAD asset")?;
        let fem = self
            .doc
            .db
            .get_by_uri(&format!("live://fem/{part}"))
            .ok_or("missing FEM asset")?;
        let source = &self.level.source().part;
        let level_fem = source.fem_asset.as_ref().ok_or("level body lacks FEM")?;
        Ok(LinkReport {
            part: part.clone(),
            generation: self.generation(),
            profile: self.current().profile.kind_name(),
            source_version: self.current().source_version,
            cad_sha256: sha256_hex(&cad.payload),
            fem_source_sha256: fem
                .metadata
                .get("source_sha256")
                .cloned()
                .ok_or("FEM asset lacks its source hash")?,
            fem_sha256: sha256_hex(&fem.payload),
            level_source_sha256: source.source.payload_sha256.clone(),
            level_fem_sha256: sha256_hex(&level_fem.payload),
            geometry_revision: self.doc.verified_part(part).map_err(err)?.geometry_revision,
            fem_geometry_revision: fem
                .metadata
                .get("geometry_revision")
                .and_then(|v| v.parse().ok())
                .ok_or("FEM asset lacks its geometry revision")?,
            level_geometry_revision: source.geometry_revision,
        })
    }
}

/// `broadsword-studio --engineering <path> --headless`: replay a project and
/// print the binding report. Text `bseng 1` files use the multi-profile link;
/// any other file is opened as a v1 binary `EngineeringProject`.
pub fn run_engineering_headless(path: &Path) -> Result<String, String> {
    let mut head = [0u8; LINK_HEADER.len()];
    let n = fs::File::open(path)
        .map_err(err)?
        .read(&mut head)
        .map_err(err)?;
    if &head[..n] == LINK_HEADER.as_bytes() {
        let mut project = ProfileProject::open(path)?;
        project.step(&InputState::default())?;
        let report = project.report()?;
        if report.cad_sha256 != report.fem_source_sha256
            || report.cad_sha256 != report.level_source_sha256
            || report.fem_sha256 != report.level_fem_sha256
            || report.geometry_revision != report.fem_geometry_revision
            || report.geometry_revision != report.level_geometry_revision
        {
            return Err(format!("live-link hash mismatch: {report}"));
        }
        return Ok(report.to_string());
    }
    let project = EngineeringProject::open(path)?;
    let body = &project.level().source().desc;
    Ok(format!(
        "part={} generation={} profile=box step_sha256={} fem_sha256={} geometry_revision={} mass_kg={:?} safety_factor={}",
        project.level().source().part.part_id,
        project.generation(),
        sha256_hex(project.step_bytes()),
        sha256_hex(project.fem_bytes()),
        project.geometry_revision(),
        body.mass_kg,
        body.fem_safety_factor
            .map_or_else(|| "none".into(), |sf| format!("{sf:?}"))
    ))
}
