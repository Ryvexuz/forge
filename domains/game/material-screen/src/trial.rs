//! The material on something, while it is made.

use std::collections::{BTreeMap, btree_map::Entry};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use effect_screen::{Light, Pictures};
use foundation::vec::DVec3;
use game_runtime::world::{LoadedMaterial, Model, ShownDress};
use graph_screen::Models;
use materials::{Compiled, Fault, MaterialDef, MaterialFile, Wire};
use preview_stage::{Figure, Scene, View, solids};
use studio_ui::Context;
use studio_ui::loading::Library;

use crate::document::placed;

/// Materials that others are instances of.
pub type Materials = Library<MaterialFile>;

pub fn read(root: &Path, path: &str) -> Result<MaterialFile, String> {
    let text = std::fs::read_to_string(root.join(path)).map_err(|e| e.to_string())?;
    placed(MaterialFile::from_json(&text)?, path)
}

/// Time between two pictures of something that moves by itself.
const FRAME: Duration = Duration::from_millis(33);
/// The name of the material for the stage.
const NAME: &str = "material";

/// What the material is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum On {
    #[default]
    Ball,
    Cube,
    Plane,
    /// One of the project.
    Model,
}

impl On {
    pub const ALL: [(&'static str, Self); 4] = [
        ("Ball", Self::Ball),
        ("Cube", Self::Cube),
        ("Plane", Self::Plane),
        ("Model", Self::Model),
    ];
}

/// What someone sets to try the material. None of it is in the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Setting {
    pub on: On,
    /// The path of the model.
    pub model: Option<String>,
    pub night: bool,
    pub paused: bool,
    /// Show only what one output of a node has.
    pub looks_at: Option<Wire>,
}

/// What a trial depends on: the content of the document and what was read.
type Looked = (u64, [u64; 3]);

/// The files that a material needs.
pub struct Libraries {
    pub pictures: Pictures,
    pub models: Models,
    pub materials: Materials,
}

impl Libraries {
    pub fn new(root: &Path) -> Self {
        Self {
            pictures: Pictures::new(root, effect_screen::read_picture),
            models: Models::new(root, graph_screen::read_model),
            materials: Materials::new(root, read),
        }
    }

    pub fn refresh(&mut self) {
        self.pictures.refresh();
        self.models.refresh();
        self.materials.refresh();
    }

    fn update(&mut self) -> [u64; 3] {
        self.pictures.update();
        self.models.update();
        self.materials.update();
        [
            self.pictures.version(),
            self.models.version(),
            self.materials.version(),
        ]
    }
}

/// An answer for the text that it is about.
type Checked = (Arc<Compiled>, Result<(), Fault>);

pub struct Trial {
    pub view: View,
    setting: Setting,
    /// What is wrong with a file.
    pub problem: Option<String>,
    /// What is wrong with the nodes. The picture is of what was right before.
    pub fault: Option<Fault>,
    looked: Option<Looked>,
    waiting: bool,
    /// With the nodes of what it is an instance of.
    whole: Option<MaterialDef>,
    loaded: Option<Arc<LoadedMaterial>>,
    pictures: BTreeMap<String, Arc<gpu::scene::PictureFile>>,
    solids: BTreeMap<On, Arc<Model>>,
    model: Option<Arc<Model>>,
    /// What stood in the middle when the camera was last brought to it.
    framed: Option<(On, Option<String>)>,
    seconds: f64,
    send: Sender<Checked>,
    receive: Receiver<Checked>,
}

impl Default for Trial {
    fn default() -> Self {
        let (send, receive) = channel();
        Self {
            view: View::default(),
            setting: Setting::default(),
            problem: None,
            fault: None,
            looked: None,
            waiting: false,
            whole: None,
            loaded: None,
            pictures: BTreeMap::new(),
            solids: BTreeMap::new(),
            model: None,
            framed: None,
            seconds: 0.0,
            send,
            receive,
        }
    }
}

/// Where the document that [`Trial::update`] looks at stands.
#[derive(Clone, Copy)]
pub struct Now<'a> {
    pub path: &'a str,
    pub material: &'a MaterialFile,
    pub revision: u64,
}

impl Trial {
    pub fn setting(&self) -> &Setting {
        &self.setting
    }

    pub fn set(&mut self, setting: Setting) {
        if setting != self.setting {
            self.setting = setting;
            self.looked = None;
            self.view.changes += 1;
        }
    }

    pub fn waiting(&self) -> bool {
        self.waiting
    }

    /// The nodes that show, with the values that this file gives them.
    pub fn whole(&self) -> Option<&MaterialDef> {
        self.whole.as_ref()
    }

    /// The material as the renderer gets it, and its pictures by their paths.
    pub fn loaded(&self) -> Option<&Arc<LoadedMaterial>> {
        self.loaded.as_ref()
    }

    pub fn pictures(&self) -> &BTreeMap<String, Arc<gpu::scene::PictureFile>> {
        &self.pictures
    }

    /// Follow the document and the time.
    pub fn update(&mut self, ctx: &Context, libraries: &mut Libraries, now: Now<'_>, passed: f64) {
        let looked = (now.revision, libraries.update());
        if self.looked != Some(looked) {
            self.looked = Some(looked);
            self.follow(ctx, libraries, now);
            self.view.changes += 1;
        }
        for (compiled, checked) in self.receive.try_iter() {
            let ours = self.loaded.as_ref().map(|loaded| &loaded.compiled);
            if ours.is_some_and(|ours| ours.text == compiled.text) {
                self.fault = checked.err();
            }
        }
        let moves = self.loaded.as_ref().is_some_and(|l| l.compiled.moves);
        if moves && !self.setting.paused {
            // A slow frame should not make it hurry.
            self.seconds += passed.min(0.1);
            self.view.changes += 1;
            ctx.request_repaint_after(FRAME);
        }
        let stands = (self.setting.on, self.setting.model.clone());
        // How large the picture is shows after the first frame.
        if self.framed.as_ref() != Some(&stands)
            && self.model.is_some()
            && self.view.pixels() != [1, 1]
        {
            self.framed = Some(stands);
            self.look_at_all();
        }
    }

    fn follow(&mut self, ctx: &Context, libraries: &mut Libraries, now: Now<'_>) {
        self.waiting = false;
        self.problem = None;
        self.model = self.stand(ctx, libraries);
        let mut waits = false;
        let whole = placed(now.material.clone(), now.path).and_then(|material| {
            material.unfold(|path| match libraries.materials.get(ctx, path) {
                Some(Ok(material)) => Ok((*material).clone()),
                Some(Err(error)) => Err(error),
                None => {
                    waits = true;
                    Err("is still being read".to_owned())
                }
            })
        });
        if waits {
            self.waiting = true;
            return;
        }
        let (whole, lost) = match whole {
            Ok(whole) => whole,
            Err(problem) => {
                self.problem = Some(problem);
                return;
            }
        };
        if !lost.is_empty() {
            let names = lost.join("`, `");
            self.problem = Some(format!("the material has no parameter `{names}`"));
        }
        // A node that is gone cannot be looked at.
        let seen = (self.setting.looks_at.take()).filter(|wire| whole.node(wire.node).is_some());
        let def = match &seen {
            Some(wire) => whole.showing(wire.clone()),
            None => whole.clone(),
        };
        self.setting.looks_at = seen;
        self.whole = Some(whole);
        match LoadedMaterial::new(def, true, |path| Ok(path.to_owned())) {
            Ok(loaded) => {
                self.check(ctx, &loaded);
                self.loaded = Some(Arc::new(loaded));
            }
            Err(fault) => self.fault = Some(fault),
        }
        let files = self.loaded.iter().flat_map(|l| l.pictures.iter().flatten());
        let mut pictures = BTreeMap::new();
        for path in files {
            match libraries.pictures.get(ctx, path) {
                Some(Ok(picture)) => {
                    pictures.insert(path.clone(), picture);
                }
                Some(Err(error)) => self.problem = Some(format!("`{path}`: {error}")),
                None => self.waiting = true,
            }
        }
        self.pictures = pictures;
    }

    /// Lines that somebody wrote may say anything. Everything else is known to be right.
    fn check(&mut self, ctx: &Context, loaded: &LoadedMaterial) {
        let before = self.loaded.as_ref().map(|loaded| &loaded.compiled.text);
        if before == Some(&loaded.compiled.text) && self.fault.is_none() {
            return;
        }
        if !loaded.def.nodes.iter().any(|node| node.kind == "code") {
            self.fault = None;
            return;
        }
        let (send, ctx, compiled) = (self.send.clone(), ctx.clone(), loaded.compiled.clone());
        let check = move || {
            let checked = gpu::scene::check_graph(&compiled);
            // Nobody listens any more if the editor was closed.
            let _ = send.send((compiled, checked));
            ctx.request_repaint();
        };
        threads::spawn_beside("material check", check).expect("a thread to check a material");
    }

    /// What the material is on.
    fn stand(&mut self, ctx: &Context, libraries: &mut Libraries) -> Option<Arc<Model>> {
        let on = self.setting.on;
        if on == On::Model
            && let Some(path) = &self.setting.model
        {
            match libraries.models.get(ctx, path) {
                Some(Ok(model)) => return Some(model),
                Some(Err(error)) => self.problem = Some(format!("`{path}`: {error}")),
                None => self.waiting = true,
            }
            return self.model.clone();
        }
        let place = match self.solids.entry(on) {
            Entry::Occupied(there) => return Some(there.get().clone()),
            Entry::Vacant(place) => place,
        };
        let made = match on {
            On::Ball | On::Model => solids::ball(),
            On::Cube => solids::cube(),
            On::Plane => solids::plane(),
        };
        match made {
            Ok(made) => Some(place.insert(Arc::new(made)).clone()),
            Err(error) => {
                self.problem = Some(error);
                None
            }
        }
    }

    pub fn look_at_all(&mut self) {
        let Some(model) = &self.model else {
            return;
        };
        let solid = model.solid.triangles();
        let corners = solid.vertices.iter();
        let all = corners.map(|at| DVec3::new(at.x.into(), at.y.into(), at.z.into()));
        let all = all.fold(foundation::aabb::DAabb3::EMPTY, |all, at| {
            all.expand_point(at)
        });
        let (centre, radius) = if all.is_empty() {
            (DVec3::ZERO, 1.0)
        } else {
            (all.center(), (all.max - all.min).length() / 2.0)
        };
        // The corners of the room around a ball are empty.
        let radius = match self.setting.on {
            On::Ball => radius * 0.62,
            _ => radius * 0.85,
        };
        let size = self.view.pixels().map(f64::from);
        self.view.camera.frame(centre, radius, size);
        self.view.changes += 1;
    }

    /// What there is to see.
    pub fn scene(&self) -> Option<Scene<'_>> {
        let light = match self.setting.night {
            true => Light::Night,
            false => Light::Day,
        };
        let (sky, sun) = light.around();
        let model = self.model.as_ref()?;
        let loaded = self.loaded.as_ref();
        Some(Scene {
            view: &self.view,
            sky,
            sun: Some(sun),
            ground: None,
            figure: Some(Figure {
                model,
                pose: None,
                dresses: (loaded.iter())
                    .map(|_| ShownDress {
                        part: None,
                        material: NAME,
                        values: Vec::new(),
                    })
                    .collect(),
            }),
            effects: Vec::new(),
            decals: Vec::new(),
            tracks: Vec::new(),
            materials: loaded.map(|loaded| (NAME, loaded)).into_iter().collect(),
            seconds: self.seconds,
            pictures: (self.pictures.iter())
                .map(|(path, picture)| (path.as_str(), picture))
                .collect(),
        })
    }
}
