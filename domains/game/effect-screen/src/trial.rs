//! The effect as it burns while it is made.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use asset_db::catalog::resolve_uri;
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{LoadedEffect, STEP, ShownEffect};
use live_link::level_document::{Sky, Sun, Terrain};
use preview_stage::{Scene, View};
use studio_ui::Context;
use vfx::{Air, Blend, Effect, EffectDef, Place, Running, Solid, Tuning};

/// Pictures of particles.
pub type Library = studio_ui::loading::Library<gpu::scene::Picture>;

pub fn read(root: &Path, path: &str) -> Result<gpu::scene::Picture, String> {
    let bytes = std::fs::read(root.join(path)).map_err(|e| e.to_string())?;
    gpu::scene::Picture::from_file(&bytes)
}

/// The paths in the project of the pictures that the effect at `path` names,
/// and what is wrong with one of them.
pub fn picture_paths(path: &str, def: &EffectDef) -> (BTreeMap<String, String>, Option<String>) {
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let mut paths = BTreeMap::new();
    let mut problem = None;
    for file in def.pictures() {
        match resolve_uri(folder, file) {
            Some(path) => {
                paths.insert(file.to_owned(), path);
            }
            None => problem = Some(format!("`{file}` points outside the project")),
        }
    }
    (paths, problem)
}

/// How the effect moves while it is tried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Moves {
    #[default]
    Not,
    Circle,
    BackAndForth,
}

impl Moves {
    pub const ALL: [(&'static str, Self); 3] = [
        ("Stands Still", Self::Not),
        ("In a Circle", Self::Circle),
        ("Back and Forth", Self::BackAndForth),
    ];

    /// Where it is, `seconds` after it began.
    fn at(self, seconds: f64) -> Vec3 {
        let turn = (seconds * std::f64::consts::TAU / 4.0).sin_cos();
        let (sin, cos) = (turn.0 as f32, turn.1 as f32);
        match self {
            Self::Not => Vec3::ZERO,
            Self::Circle => Vec3::new(2.0 * cos, 0.0, 2.0 * sin),
            Self::BackAndForth => Vec3::new(3.0 * sin, 0.0, 0.0),
        }
    }
}

/// The light around it. Things that glow look different by night.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Light {
    Day,
    #[default]
    Dusk,
    Night,
}

impl Light {
    pub const ALL: [(&'static str, Self); 3] = [
        ("Day", Self::Day),
        ("Dusk", Self::Dusk),
        ("Night", Self::Night),
    ];

    fn around(self) -> (Sky, Sun) {
        let (sky, sun) = (Sky::default(), Sun::default());
        let share = match self {
            Self::Day => return (sky, sun),
            Self::Dusk => 0.2,
            Self::Night => 0.01,
        };
        let dim = |color: [f32; 3]| color.map(|v| v * share);
        (
            Sky {
                top: dim(sky.top),
                horizon: dim(sky.horizon),
                ambient: sky.ambient * share,
                texture: None,
            },
            Sun {
                intensity: sun.intensity * share,
                ..sun
            },
        )
    }
}

/// What someone sets to try the effect. None of it is in the file.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    pub moves: Moves,
    pub light: Light,
    /// Metres above the ground.
    pub height: f32,
    /// Metres per second, along X.
    pub wind: f32,
    pub ground: bool,
    /// How fast time goes by.
    pub speed: f64,
}

impl Default for Setting {
    fn default() -> Self {
        Self {
            moves: Moves::default(),
            light: Light::default(),
            height: 0.0,
            wind: 0.0,
            ground: true,
            speed: 1.0,
        }
    }
}

/// What a trial depends on: the content of the document, what has been read,
/// and which emitters are hidden.
type Looked = (u64, u64, BTreeSet<String>);

pub struct Trial {
    pub view: View,
    pub setting: Setting,
    /// Emitters that do not show.
    pub hidden: BTreeSet<String>,
    pub paused: bool,
    /// Why a picture does not show.
    pub problem: Option<String>,
    looked: Option<Looked>,
    waiting: bool,
    going: Option<(LoadedEffect, Running)>,
    pictures: BTreeMap<String, Arc<gpu::scene::Picture>>,
    floor: Terrain,
    seed: u32,
    /// Seconds since it began, for how it moves.
    time: f64,
    /// Seconds since the last step.
    left: f64,
    /// Seconds since nothing was there any more.
    over: f64,
    took: f64,
    framed: bool,
}

/// A slow frame should not make the effect hurry.
const LONGEST: f64 = 0.1;
/// A heavy effect goes slower rather than bringing the editor to a halt.
const PATIENCE: Duration = Duration::from_millis(40);
/// An effect that ended begins again after this many seconds.
const PAUSE: f64 = 0.5;

/// Flat ground.
struct Floor;

impl Solid for Floor {
    fn ray(&self, from: Vec3, way: Vec3, reach: f32) -> Option<(f32, Vec3)> {
        let away = -from.y / way.y;
        (way.y < 0.0 && from.y >= 0.0 && away <= reach).then_some((away, Vec3::Y))
    }
}

/// The effect without what `hidden` emitters show. They go on, because others
/// may start where their particles are.
fn without(def: &EffectDef, hidden: &BTreeSet<String>) -> EffectDef {
    let mut def = def.clone();
    for emitter in &mut def.emitters {
        if hidden.contains(&emitter.name) {
            emitter.color = [[0.0; 4]; 2];
            emitter.look.blend = Blend::Alpha;
            if let Some(trail) = &mut emitter.trail {
                trail.look.blend = Blend::Alpha;
            }
            emitter.lamp = None;
        }
    }
    def
}

/// The middle and radius of where most of the points are, given how much each
/// of them counts.
fn most(points: &[(DVec3, f64)]) -> Option<(DVec3, f64)> {
    let all: f64 = points.iter().map(|(_, weight)| weight).sum();
    if !(all > 0.0 && all.is_finite()) {
        return None;
    }
    let mean = |of: &dyn Fn(DVec3) -> DVec3| {
        let sum = points.iter().map(|&(at, weight)| of(at) * weight);
        sum.fold(DVec3::ZERO, |sum, part| sum + part) * (1.0 / all)
    };
    let middle = mean(&|at| at);
    let apart = mean(&|at| (at - middle) * (at - middle));
    // Twice the usual distance holds nearly all of them.
    let widest = apart.x.max(apart.y).max(apart.z).sqrt();
    Some((middle, 2.5 * widest))
}

/// Where the document that [`Trial::update`] looks at stands.
#[derive(Clone, Copy)]
pub struct Now<'a> {
    pub path: &'a str,
    pub revision: u64,
}

impl Default for Trial {
    fn default() -> Self {
        Self {
            view: View::default(),
            setting: Setting::default(),
            hidden: BTreeSet::new(),
            paused: false,
            problem: None,
            looked: None,
            waiting: false,
            going: None,
            pictures: BTreeMap::new(),
            floor: Terrain {
                size: 5000.0,
                height_scale: 1.0,
                surface: "grass".to_owned(),
                layers: Vec::new(),
                mix: None,
                heightfield: None,
                file: None,
                land: None,
                stamps: Vec::new(),
            },
            seed: 0,
            time: 0.0,
            left: 0.0,
            over: 0.0,
            took: 0.0,
            framed: false,
        }
    }
}

impl Trial {
    fn place(&self) -> Place {
        Place {
            position: self.setting.moves.at(self.time) + Vec3::Y * self.setting.height,
            ..Place::default()
        }
    }

    fn air(&self) -> Air {
        Air {
            wind: Vec3::new(self.setting.wind, 0.0, 0.0),
            ..Air::default()
        }
    }

    /// The effect that burns, with its particles.
    pub fn running(&self) -> Option<&Running> {
        self.going.as_ref().map(|(_, running)| running)
    }

    pub fn waiting(&self) -> bool {
        self.waiting
    }

    /// Milliseconds that the last step took.
    pub fn took(&self) -> f64 {
        self.took
    }

    /// Follow the document. What burns goes on with the change.
    pub fn update(&mut self, ctx: &Context, library: &mut Library, def: &EffectDef, now: Now<'_>) {
        library.update();
        let looked = (now.revision, library.version(), self.hidden.clone());
        if self.looked.as_ref() == Some(&looked) {
            return;
        }
        self.looked = Some(looked);
        self.waiting = false;
        self.pictures.clear();
        let (paths, problem) = picture_paths(now.path, def);
        self.problem = problem;
        for path in paths.values() {
            match library.get(ctx, path) {
                Some(Ok(picture)) => {
                    self.pictures.insert(path.clone(), picture);
                }
                Some(Err(error)) => self.problem = Some(format!("`{path}`: {error}")),
                None => self.waiting = true,
            }
        }
        let made = match Effect::new(without(def, &self.hidden)) {
            Ok(effect) => Arc::new(effect),
            Err(error) => {
                self.problem = Some(error);
                return;
            }
        };
        let loaded = LoadedEffect {
            effect: made.clone(),
            pictures: paths,
        };
        self.view.changes += 1;
        match &mut self.going {
            Some((old, running)) if old.effect.def().warm_up == def.warm_up => {
                running.change(made);
                *old = loaded;
            }
            _ => {
                self.time = 0.0;
                self.going = Some((loaded, self.begin(made)));
            }
        }
    }

    fn begin(&self, effect: Arc<Effect>) -> Running {
        let (place, tuning) = (self.place(), Tuning::default());
        Running::new(effect, self.seed, place, tuning, &self.air())
    }

    /// Start over with other particles.
    pub fn restart(&mut self) {
        self.seed = self.seed.wrapping_add(0x9e37_79b9);
        (self.time, self.left, self.over) = (0.0, 0.0, 0.0);
        self.view.changes += 1;
        if let Some((loaded, _)) = &self.going {
            let running = self.begin(loaded.effect.clone());
            if let Some((_, old)) = &mut self.going {
                *old = running;
            }
        }
    }

    /// Let no more particles appear, to see how it ends. Then it begins again.
    pub fn let_end(&mut self) {
        if let Some((_, running)) = &mut self.going {
            running.stop();
        }
    }

    /// Let time pass.
    pub fn advance(&mut self, ctx: &Context, seconds: f64) {
        // How large the picture is shows after the first frame.
        if !self.framed && self.going.is_some() && self.view.pixels() != [1, 1] {
            self.framed = true;
            self.look_at_all();
        }
        if self.paused || self.going.is_none() {
            return;
        }
        ctx.request_repaint();
        self.left += seconds.min(LONGEST) * self.setting.speed;
        let begin = Instant::now();
        while self.left >= STEP {
            self.left -= STEP;
            self.step();
            if begin.elapsed() > PATIENCE {
                self.left = 0.0;
            }
        }
        self.view.changes += 1;
    }

    /// Goes on by one step of the game.
    pub fn step(&mut self) {
        self.time += STEP;
        let (place, air) = (self.place(), self.air());
        let floor = self.setting.ground.then_some(&Floor as &dyn Solid);
        let Some((_, running)) = &mut self.going else {
            return;
        };
        let begin = Instant::now();
        running.step(STEP as f32, place, &air, floor);
        // Calmer than each single number.
        let took = begin.elapsed().as_secs_f64() * 1e3;
        self.took += (took - self.took) * 0.1;
        self.view.changes += 1;
        if running.finished() {
            self.over += STEP;
            if self.over >= PAUSE {
                self.restart();
            }
        } else {
            self.over = 0.0;
        }
    }

    /// Show where most of the effect is in its first seconds. The last wisps
    /// of smoke may leave the picture, or the fire below them would be tiny.
    pub fn look_at_all(&mut self) {
        let Some((loaded, _)) = &self.going else {
            return;
        };
        let mut trial = self.begin(loaded.effect.clone());
        let (place, air) = (trial.place(), self.air());
        let floor = self.setting.ground.then_some(&Floor as &dyn Solid);
        let begin = Instant::now();
        let mut seen: Vec<(DVec3, f64)> = Vec::new();
        for step in 0..90 {
            trial.step(1.0 / 30.0, place, &air, floor);
            if step % 6 == 0 {
                for batch in trial.batches() {
                    batch.draw(1.0, &mut seen, |drawn| {
                        let [r, g, b, a] = drawn.color.map(f64::from);
                        let size = f64::from(drawn.size);
                        let strength = 0.02 + r.max(g).max(b).clamp(0.0, 4.0);
                        (drawn.position.into(), a * size * size * strength)
                    });
                }
            }
            if begin.elapsed() > PATIENCE {
                break;
            }
        }
        let (middle, radius) = most(&seen).unwrap_or((DVec3::ZERO, 1.0));
        let size = self.view.pixels().map(f64::from);
        self.view.camera.frame(middle, radius.max(0.2), size);
        self.view.changes += 1;
    }

    /// What there is to see.
    pub fn scene(&self) -> Option<Scene<'_>> {
        let (effect, running) = self.going.as_ref()?;
        let (sky, sun) = self.setting.light.around();
        Some(Scene {
            view: &self.view,
            sky,
            sun: Some(sun),
            ground: self.setting.ground.then_some(&self.floor),
            figure: None,
            effects: vec![ShownEffect {
                effect,
                running,
                part: (self.left / STEP).clamp(0.0, 1.0) as f32,
            }],
            pictures: (self.pictures.iter())
                .map(|(path, picture)| (path.as_str(), picture))
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_hardly_shows_does_not_count() {
        let fire = |i: i32| (DVec3::new(f64::from(i % 5) * 0.1, 1.0, 0.0), 1.0);
        let mut points: Vec<_> = (0..100).map(fire).collect();
        points.push((DVec3::new(0.0, 50.0, 0.0), 1e-4));
        let (middle, radius) = most(&points).unwrap();
        assert!((middle - DVec3::new(0.2, 1.0, 0.0)).length() < 0.01);
        assert!((0.2..0.5).contains(&radius), "{radius}");
        assert_eq!(most(&[]), None);
    }

    #[test]
    fn the_floor_is_only_hit_from_above() {
        let down = Vec3::new(0.0, -1.0, 0.0);
        let from = Vec3::new(1.0, 2.0, 0.0);
        assert_eq!(Floor.ray(from, down, 3.0), Some((2.0, Vec3::Y)));
        assert_eq!(Floor.ray(from, down, 1.0), None);
        assert_eq!(Floor.ray(from, Vec3::Y, 9.0), None);
        assert_eq!(Floor.ray(from, Vec3::X, 9.0), None);
        assert_eq!(Floor.ray(from * -1.0, down, 9.0), None);
    }
}
