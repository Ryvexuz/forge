//! The level as a cutscene has it at the time under its playhead, while somebody works on the
//! cutscene. The level itself stays as it is.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use animation_core::graph_def::{GraphDef, ParameterKind};
use foundation::mat::Mat3;
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::commands::{Step, changes, degrees as turn_in_degrees, numbers};
use game_editor::level_edit::{EditError, Eye, LevelEditor, Viewport};
use game_editor::session::{Moment, Reads, Session};
use game_runtime::world::{Cover, Model, SCENE_MATERIAL, View, degrees, scene_looks};
use game_script::space::{place, unplace};
use graph_screen::{Models, read_model};
use live_link::level_document::{Animation, AssetKind, LightKind, Value};
use sequence::Sequence;
use sequence_screen::{Ear, Moved, Now, Place, Stage, ValueKind};
use studio_ui::Context;
use studio_ui::loading::Library;

use crate::inspector::asset_path;
use crate::wearing::Wearing;

/// Files that a cutscene names and the level does not have.
struct Files {
    ctx: Context,
    models: Models,
    graphs: Library<GraphDef>,
    version: u64,
}

impl Files {
    /// Takes in what was read. Whether anything was.
    fn update(&mut self) -> bool {
        self.models.update();
        self.graphs.update();
        let version = self.models.version() + self.graphs.version();
        std::mem::replace(&mut self.version, version) != version
    }
}

impl Reads for Files {
    fn model(&mut self, path: &str) -> Option<Arc<Model>> {
        self.models.get(&self.ctx, path)?.ok()
    }

    fn graph(&mut self, path: &str) -> Option<Arc<GraphDef>> {
        self.graphs.get(&self.ctx, path)?.ok()
    }
}

fn read_graph(root: &Path, path: &str) -> Result<GraphDef, String> {
    let text = std::fs::read_to_string(root.join(path)).map_err(|e| e.to_string())?;
    GraphDef::from_json(&text).map_err(|e| e.to_string())
}

/// A name for each object that no other has.
#[derive(Default)]
struct Names {
    /// The revision of the level that they are of.
    of: Option<u64>,
    by_id: BTreeMap<u64, String>,
    by_name: BTreeMap<String, u64>,
}

impl Names {
    fn update(&mut self, editor: &LevelEditor) {
        if self.of.replace(editor.revision()) == Some(editor.revision()) {
            return;
        }
        let mut same: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
        for id in editor.objects() {
            let name = editor.name(id).unwrap_or("Object");
            same.entry(name).or_default().push(id);
        }
        self.by_id.clear();
        for (name, ids) in &same {
            for id in ids {
                let own = match ids.len() {
                    1 => (*name).to_owned(),
                    _ => format!("{name} ({id})"),
                };
                self.by_id.insert(*id, own);
            }
        }
        let names = self.by_id.iter().map(|(id, name)| (name.clone(), *id));
        self.by_name = names.collect();
    }
}

/// Which work the last step was in, so that undoing in the 3D view takes back that one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    Level,
    Cutscene,
}

/// What the level shows of a cutscene.
pub struct Staging {
    files: Files,
    names: Names,
    /// The cutscene that the level shows, by its path. Only one can say where things are.
    leader: Option<String>,
    /// Whether anything of it shows.
    shows: bool,
    /// Whether what somebody moves becomes keys.
    pub recording: bool,
    /// What its camera sees, if that is what shows.
    seen: Option<View>,
    cover: Option<Cover>,
    /// The object that is or has that camera, if the picture is of one camera alone.
    camera: Option<u64>,
    /// The sequence and the time that show.
    now: Option<(Arc<Sequence>, f64)>,
    problems: Vec<EditError>,
    /// How far the level and the cutscene were when this was last looked at.
    steps: (u64, u64),
    last: Last,
}

impl Staging {
    pub fn new(root: &Path) -> Self {
        Self {
            files: Files {
                ctx: Context::default(),
                models: Models::new(root, read_model),
                graphs: Library::new(root, read_graph),
                version: 0,
            },
            names: Names::default(),
            leader: None,
            shows: false,
            recording: false,
            seen: None,
            cover: None,
            camera: None,
            now: None,
            problems: Vec::new(),
            steps: (0, 0),
            last: Last::Level,
        }
    }

    /// Once for every frame, before anything shows.
    pub fn update(&mut self, ctx: &Context, session: &mut Session) {
        self.files.ctx = ctx.clone();
        if self.files.update() {
            session.forget_rehearsed();
        }
    }

    /// Files may have changed while another program had the keyboard.
    pub fn refresh(&mut self) {
        self.files.models.refresh();
        self.files.graphs.refresh();
    }

    /// The cutscene that the level shows from now on.
    pub fn follow(&mut self, session: &mut Session, viewport: &mut Viewport, file: Option<&str>) {
        if self.leader.as_deref() != file {
            self.clear(session, viewport);
            self.leader = file.map(str::to_owned);
        }
    }

    pub fn leader(&self) -> Option<&str> {
        self.leader.as_deref()
    }

    /// Whether the picture is one of a cutscene.
    pub fn shows(&self) -> bool {
        self.shows
    }

    /// Shows the level as it is.
    pub fn clear(&mut self, session: &mut Session, viewport: &mut Viewport) {
        if std::mem::replace(&mut self.shows, false) {
            session.rehearse(None, &mut self.files);
        }
        self.look_away(viewport);
        self.recording = false;
        self.now = None;
    }

    /// Somebody looks at the level from where they are again.
    fn look_away(&mut self, viewport: &mut Viewport) {
        (viewport.through, viewport.pilots) = (None, false);
        (self.seen, self.cover, self.camera) = (None, None, None);
    }

    /// What the camera of the cutscene sees, exactly as the game would have it.
    pub fn seen(&self) -> Option<View> {
        self.seen
    }

    /// What is over the picture of that camera.
    pub fn cover(&self) -> Option<&Cover> {
        self.cover.as_ref()
    }

    pub fn take_problems(&mut self) -> Vec<EditError> {
        std::mem::take(&mut self.problems)
    }

    /// Notes which of them somebody changed last.
    pub fn note(&mut self, level: u64, cutscene: u64) {
        let before = std::mem::replace(&mut self.steps, (level, cutscene));
        if before.1 != cutscene {
            self.last = Last::Cutscene;
        } else if before.0 != level {
            self.last = Last::Level;
        }
    }

    /// Whether undoing in the 3D view is about the cutscene.
    pub fn was_last(&self) -> bool {
        self.recording && self.last == Last::Cutscene
    }
}

/// The level of the screen, for one cutscene.
pub struct LevelStage<'a> {
    pub session: &'a mut Session,
    pub viewport: &'a mut Viewport,
    pub staging: &'a mut Staging,
    pub wearing: &'a Wearing,
    pub file: &'a str,
}

impl LevelStage<'_> {
    fn leads(&self) -> bool {
        self.staging.leader() == Some(self.file)
    }

    fn player(&mut self, role: &str) -> Option<u64> {
        self.session.who_plays(self.file, role)
    }

    fn names(&mut self) -> &Names {
        self.staging.names.update(&self.session.editor);
        &self.staging.names
    }

    fn done(&mut self, done: Result<(), EditError>) {
        self.staging.problems.extend(done.err());
    }

    /// What the camera of a role sees, or that of the game without the cutscene, or the person who
    /// works on it.
    fn view_of(&mut self, camera: Option<&str>) -> Option<View> {
        let own = self.session.own_view().or_else(|| self.view_here());
        let id = camera.and_then(|role| self.player(role));
        let shown = id.and_then(|id| self.session.seen_by(id, own.as_ref()));
        shown.or(own)
    }

    /// What somebody who works on the level sees, without the camera of a cutscene.
    fn view_here(&self) -> Option<View> {
        let mut camera = self.viewport.camera;
        camera.orthographic = false;
        let view = camera.view(self.viewport.size())?;
        Some(self.session.editor.picture_without_models(&view)?.view)
    }

    fn look_through(&mut self, sequence: &Sequence, time: f64) {
        let view = sequence.view(time);
        // Before the first cut the game shows what its own camera sees.
        let seen = self
            .view_of(view.and_then(|view| view.camera))
            .and_then(|now| {
                Some(match view.and_then(|view| view.from) {
                    Some((before, share)) => self.view_of(before)?.mixed(&now, share),
                    None => now,
                })
            });
        self.staging.seen = seen;
        // Between two cameras there is none that somebody could move.
        let alone = view.filter(|view| view.from.is_none());
        let camera = alone.and_then(|view| self.player(view.camera?));
        self.staging.camera = camera.filter(|&id| self.session.editor.is_led(id));
        self.viewport.pilots = self.staging.camera.is_some();
        self.viewport.through = seen.map(|view| Eye {
            at: DVec3::from(view.eye),
            forward: DVec3::from(view.forward),
            up: DVec3::from(view.up),
            fov_y: view.fov_y.into(),
        });
        let (share, color) = sequence.fade(time);
        let lines = sequence.lines(time).into_iter();
        self.staging.cover = Some(Cover {
            fade: (color, share),
            bars: sequence.bars(time),
            lines: lines
                .map(|line| (line.who.clone(), line.text.clone()))
                .collect(),
        });
    }

    /// Somebody flew the camera of the cutscene, so what has it goes along.
    fn follow_flight(&mut self) {
        let Some((eye, gesture)) = self.viewport.take_flight() else {
            return;
        };
        let (Some(id), Some(seen)) = (self.staging.camera, self.staging.seen) else {
            return;
        };
        // Whoever flies stays upright. A camera that leans to its side keeps that.
        let upright = |forward: Vec3| {
            let right = forward.cross(Vec3::Y);
            let right = if right.length() < 1e-4 {
                Vec3::X
            } else {
                right.normalize()
            };
            (right, right.cross(forward))
        };
        let (right, up) = upright(seen.forward);
        let lean = seen.up.dot(right).atan2(seen.up.dot(up));
        let forward: Vec3 = eye.forward.into();
        let (right, up) = upright(forward);
        let to = stands(&View {
            eye: eye.at.into(),
            forward,
            up: up * lean.cos() + right * lean.sin(),
            ..seen
        });
        // The camera may be below the object that is moved. It keeps its place there.
        let editor = &mut self.session.editor;
        let within = unplace(stands(&seen), editor.stands(id));
        let mut object = place(to, within);
        object.scale = editor.stands(id).scale;
        editor.move_led(id, object, gesture);
    }

    /// The model of a role's figure in the asset table.
    fn figure(&mut self, role: &str) -> Option<(u64, String)> {
        let id = self.player(role)?;
        let (figure, _) = self.session.figure_of(id)?;
        let model = self.session.editor.model(figure)?;
        Some((figure, model.asset.clone()))
    }

    /// The animation graph of a role's figure.
    fn graph(&mut self, role: &str) -> Option<Arc<GraphDef>> {
        let (figure, _) = self.figure(role)?;
        let editor = &self.session.editor;
        let Some(Animation::Graph(asset)) = &editor.model(figure)?.animation else {
            return None;
        };
        let known = editor.level().assets.get(asset)?;
        let path = (known.kind == AssetKind::Animation).then(|| known.path.clone())?;
        self.staging.files.graph(&path)
    }

    fn place_of(&mut self, at: Transform) -> Place {
        Place {
            position: at.translation.to_array(),
            turn: degrees(at.rotation),
            size: at.scale.to_array(),
        }
    }
}

impl Stage for LevelStage<'_> {
    fn show(&mut self, now: Option<Now<'_>>) {
        if !self.leads() {
            return;
        }
        let Some(now) = now else {
            self.staging.clear(self.session, self.viewport);
            return;
        };
        self.staging.shows = true;
        self.staging.recording = now.recording;
        self.staging.now = Some((now.sequence.clone(), now.time));
        let moment = Moment {
            file: self.file,
            sequence: now.sequence,
            time: now.time,
            leads_all: now.recording,
        };
        self.session.rehearse(Some(moment), &mut self.staging.files);
        if now.through_camera {
            self.look_through(now.sequence, now.time);
        } else {
            self.staging.look_away(self.viewport);
        }
    }

    fn place(&mut self, role: &str) -> Option<Place> {
        let id = self.player(role)?;
        let at = self.session.place_in_scene(self.file, id)?;
        Some(self.place_of(at))
    }

    fn moved(&mut self) -> Vec<Moved> {
        if !self.leads() {
            return Vec::new();
        }
        self.follow_flight();
        let news = self.session.editor.take_by_hand();
        if news.is_empty() {
            return Vec::new();
        }
        let sequence = self
            .staging
            .now
            .as_ref()
            .map(|(sequence, _)| sequence.clone());
        let mut roles = BTreeMap::new();
        for role in sequence.iter().flat_map(|sequence| sequence.roles()) {
            if let Some(id) = self.player(role) {
                roles.entry(id).or_insert_with(|| role.clone());
            }
        }
        let moved = news.into_iter().filter_map(|hand| {
            Some(Moved {
                role: roles.get(&hand.id)?.clone(),
                gesture: hand.gesture,
                cancelled: hand.cancelled,
            })
        });
        moved.collect()
    }

    fn value(&mut self, role: &str, of: &str) -> Option<Vec<f32>> {
        if self.leads()
            && let Some((sequence, time)) = &self.staging.now
        {
            let part = sequence.part(role, *time);
            let said = part.values.into_iter().find(|(name, _)| *name == of);
            if let Some((_, now)) = said {
                return Some(now);
            }
        }
        if of.starts_with("shape.") {
            return Some(vec![0.0]);
        }
        if let Some(name) = of.strip_prefix("graph.") {
            let graph = self.graph(role)?;
            let known = graph.parameters.iter().find(|known| known.name == name)?;
            return match known.kind {
                ParameterKind::Float { default, .. } => Some(vec![default as f32]),
                _ => None,
            };
        }
        let id = self.player(role)?;
        if let Some(name) = of.strip_prefix(SCENE_MATERIAL) {
            return self.wearing.parameters(self.session, id).remove(name);
        }
        let editor = &self.session.editor;
        match of {
            "visible" => Some(vec![1.0]),
            "light" => editor.light(id).map(|_| vec![1.0]),
            "light.intensity" => Some(vec![editor.light(id)?.intensity]),
            "light.color" => Some(editor.light(id)?.color.to_vec()),
            "light.range" => match editor.light(id)?.kind {
                LightKind::Point { range } | LightKind::Spot { range, .. } => Some(vec![range]),
                LightKind::Directional => None,
            },
            "tint" => editor.model(id).map(|_| vec![1.0; 3]),
            "glow" => editor.model(id).map(|_| vec![0.0; 3]),
            "effect" => editor.effect(id).map(|_| vec![1.0]),
            "effect.amount" => Some(vec![editor.effect(id)?.amount]),
            "effect.size" => Some(vec![editor.effect(id)?.size]),
            "effect.speed" => Some(vec![editor.effect(id)?.speed]),
            "effect.color" => Some(editor.effect(id)?.tint[..3].to_vec()),
            "effect.opacity" => Some(vec![editor.effect(id)?.tint[3]]),
            "camera.fov" => Some(vec![editor.camera(id)?.fov]),
            "camera.focus" => Some(vec![editor.camera(id)?.focus.unwrap_or(0.0)]),
            "camera.stop" => Some(vec![editor.camera(id)?.stop]),
            _ => {
                let key = of.strip_prefix("property.")?;
                match editor.components(id)?.properties.get(key)? {
                    Value::Number(number) => Some(vec![*number as f32]),
                    Value::Vec3(three) => Some(three.to_vec()),
                    _ => None,
                }
            }
        }
    }

    /// Exactly what a game can change of a role, see `docs/SEQUENCES.md`.
    fn values(&mut self, role: &str) -> Vec<ValueKind> {
        let mut found = Vec::new();
        let mut add = |of: String, parts| found.push(ValueKind { of, parts });
        let Some(id) = self.player(role) else {
            return found;
        };
        let graph = self.graph(role);
        let editor = &self.session.editor;
        for (look, parts) in scene_looks() {
            // The game only takes those that it finds something for.
            let light = editor.light(id);
            let has = match look.split('.').next() {
                Some("light") => light.is_some_and(|light| {
                    look != "light.range" || !matches!(light.kind, LightKind::Directional)
                }),
                Some("tint" | "glow") => editor.model(id).is_some(),
                Some("effect") => editor.effect(id).is_some(),
                Some("camera") => editor.camera(id).is_some(),
                _ => true,
            };
            if has {
                add(look.to_owned(), parts);
            }
        }
        if let Some((_, rig)) = self.session.figure_of(id) {
            let mut known = Vec::new();
            for shape in rig.figure().shapes() {
                if !known.contains(&shape) {
                    known.push(shape);
                    add(format!("shape.{shape}"), 1);
                }
            }
        }
        for known in graph.iter().flat_map(|graph| &graph.parameters) {
            if matches!(known.kind, ParameterKind::Float { .. }) {
                add(format!("graph.{}", known.name), 1);
            }
        }
        for (name, usual) in self.wearing.parameters(self.session, id) {
            add(format!("{SCENE_MATERIAL}{name}"), usual.len());
        }
        let properties = editor.components(id).map(|parts| parts.properties.clone());
        for (key, value) in properties.iter().flatten() {
            match value {
                Value::Number(_) => add(format!("property.{key}"), 1),
                Value::Vec3(_) => add(format!("property.{key}"), 3),
                _ => {}
            }
        }
        found
    }

    fn clips(&mut self, role: &str, file: Option<&str>) -> Vec<(String, f32)> {
        let rig = match file {
            Some(file) => {
                let model = self.staging.files.model(file);
                model.and_then(|model| model.rig.clone())
            }
            None => {
                let id = self.player(role);
                let figure = id.and_then(|id| self.session.figure_of(id));
                figure.map(|(_, rig)| rig)
            }
        };
        let Some(rig) = rig else {
            return Vec::new();
        };
        let length = |name: &String| rig.clip_length(name).unwrap_or(0.0) as f32;
        let names = rig.clip_names().into_iter();
        names.map(|name| (name.clone(), length(&name))).collect()
    }

    fn joints(&mut self, role: &str) -> Vec<String> {
        let id = self.player(role);
        let figure = id.and_then(|id| self.session.figure_of(id));
        let joints = figure.iter().flat_map(|(_, rig)| rig.joint_names());
        joints.map(str::to_owned).collect()
    }

    fn objects(&mut self) -> Vec<String> {
        self.names().by_name.keys().cloned().collect()
    }

    fn players(&mut self) -> BTreeMap<String, String> {
        let players = self.session.players_of(self.file);
        let names = &self.names().by_id;
        let named = players.into_iter();
        named
            .filter_map(|(role, id)| Some((role, names.get(&id)?.clone())))
            .collect()
    }

    fn set_player(&mut self, role: &str, object: Option<&str>) {
        let id = object.and_then(|name| self.names().by_name.get(name).copied());
        if object.is_some() && id.is_none() {
            return;
        }
        let done = self.session.set_player(self.file, role, id);
        self.done(done);
    }

    fn add_camera(&mut self) -> Option<String> {
        let view = self.staging.seen.or_else(|| self.view_here())?;
        let names = &self.names().by_name;
        let free = |name: &String| !names.contains_key(name);
        let numbered = (2..).map(|number| format!("Camera {number}"));
        let name = std::iter::once("Camera".to_owned())
            .chain(numbered)
            .find(free)?;
        let stands = stands(&view);
        let inputs = [
            ("name", name.as_str().into()),
            ("at", numbers(stands.translation).into()),
            ("turn", turn_in_degrees(stands.rotation).into()),
            ("camera", true.into()),
        ];
        let step = Step::once("Add Camera");
        match changes::ask(self.session, "object.create", inputs, step) {
            Ok(_) => Some(name),
            Err(error) => {
                self.done(Err(error));
                None
            }
        }
    }

    fn selected(&mut self) -> Vec<String> {
        let chosen: Vec<u64> = self.session.editor.selection().iter().copied().collect();
        let names = &self.names().by_id;
        let named = chosen.iter().filter_map(|id| names.get(id).cloned());
        named.collect()
    }

    fn select(&mut self, roles: &[String]) {
        let found: Vec<u64> = roles.iter().filter_map(|role| self.player(role)).collect();
        if !found.is_empty() {
            self.session.editor.select(found);
        }
    }

    fn eye(&mut self) -> Option<Place> {
        let view = self.staging.seen.or_else(|| self.view_here())?;
        let base = self.session.scene_place(self.file);
        Some(self.place_of(unplace(base, stands(&view))))
    }

    fn ear(&mut self) -> Option<Ear> {
        let view = self.staging.seen.or_else(|| self.view_here())?;
        Some(Ear {
            at: view.eye.to_array(),
            forward: view.forward.to_array(),
            up: view.up.to_array(),
        })
    }

    fn sounds_at(&mut self, role: &str) -> Option<[f32; 3]> {
        let id = self.player(role)?;
        let editor = &self.session.editor;
        let known = editor.exists(id);
        known.then(|| editor.stands(id).translation.to_array())
    }
}

/// How a camera stands that sees this.
fn stands(view: &View) -> Transform {
    let right = view.forward.cross(view.up).normalize();
    let up = right.cross(view.forward);
    let turned = Quat::from_mat3(Mat3::from_cols(right, up, view.forward * -1.0));
    Transform::new(view.eye, turned.normalize(), Vec3::ONE)
}

/// The object in the level with this cutscene, or the one that is selected.
pub fn of_selection(session: &Session) -> Option<String> {
    let editor = &session.editor;
    let id = *editor.selection().first()?;
    let asset = &editor.sequence(id)?.asset;
    Some(asset_path(editor.level(), asset))
}
