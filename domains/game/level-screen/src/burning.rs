//! The particle effects of the level, which go on in the 3D view while it is
//! edited, as they do in the game.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use effect_screen::{Pictures, picture_paths, read_picture};
use foundation::vec::Vec3;
use game_editor::level_edit::{Has, LevelEditor, State};
use game_editor::session::Session;
use game_runtime::world::{
    Ground, GroundAround, LoadedEffect, STEP, ShownEffect, Surroundings, View as GameView, air,
    place_of, tuning_of,
};
use live_link::level_document::Terrain;
use studio_ui::Context;
use studio_ui::loading::Library;
use vfx::{Air, Effect, EffectDef, Place, Running, Solid, Tuning};
use viewport_tools::View;

use crate::beside::{Beside, Editor};
use crate::inspector::asset_path;

/// Between two pictures while something burns. Half of what the screen could
/// show leaves the graphics card to other work.
const PICTURE: Duration = Duration::from_millis(33);
/// A slow picture should not make the effects hurry.
const LONGEST: f64 = 0.1;
/// In each picture. Many heavy effects go slower rather than bringing the
/// editor to a halt.
const PATIENCE: Duration = Duration::from_millis(8);
/// An effect that ended begins again after this many seconds, for the game
/// may start it at any time.
const PAUSE: f64 = 1.0;
/// Seconds that what particles hit may be behind the level. Building it for
/// each step of a drag would be slow in a large level.
const BEHIND: f64 = 0.25;
/// Seconds that new effects go on even if nobody works in Studio, so that the picture shows them.
const START: f64 = 2.0;

/// From where the level is seen: the view, and the camera of a cutscene.
pub type Eye = (Option<View>, Option<GameView>);

/// What an effect was made from.
#[derive(Clone)]
enum Source {
    File(Arc<EffectDef>),
    /// Its panel, saved or not.
    Panel(u64),
}

impl Source {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => Arc::ptr_eq(a, b),
            (Self::Panel(a), Self::Panel(b)) => a == b,
            _ => false,
        }
    }
}

struct Known {
    source: Source,
    /// `None` if it cannot burn.
    loaded: Option<Arc<LoadedEffect>>,
}

struct Going {
    path: String,
    loaded: Arc<LoadedEffect>,
    running: Running,
    seed: u32,
    unseen: bool,
    /// Seconds since nothing was there any more.
    over: f64,
}

/// An object with an effect.
struct Wanted {
    id: u64,
    path: String,
    tuning: Tuning,
    /// It goes on, but is not to be seen.
    unseen: bool,
    place: Place,
}

/// What particles hit, and the state of the level that it was made from.
struct Things {
    solid: Surroundings,
    from: (u64, u64, u64),
    built: f64,
}

pub struct Burning {
    /// Whether time goes on. If not, the particles stay where they are.
    pub moves: bool,
    /// Whether it does now.
    goes: bool,
    /// Seconds until effects may stand still because nobody works in Studio.
    starts: f64,
    files: Library<EffectDef>,
    pictures: Pictures,
    /// By the path of the effect.
    known: BTreeMap<String, Known>,
    /// By the object they hang on.
    going: BTreeMap<u64, Going>,
    /// The objects with effects in ascending order, and the level that they are of.
    wanted: Vec<Wanted>,
    of: Option<State>,
    things: Option<Things>,
    ground: Option<(Arc<Terrain>, Ground)>,
    /// Large ground where particles can hit it.
    around: GroundAround,
    /// The pictures of all effects, by path.
    shown: BTreeMap<String, Arc<gpu::scene::PictureFile>>,
    /// Grows with each change of `shown`.
    pictured: u64,
    /// Grows whenever a new picture would look different.
    changes: u64,
    /// Seconds since the last step.
    left: f64,
    /// Seconds since the last picture that they are not told of yet.
    waited: f64,
    eye: Eye,
    time: f64,
    problems: Vec<String>,
}

fn read(root: &Path, path: &str) -> Result<EffectDef, String> {
    let text = std::fs::read_to_string(root.join(path)).map_err(|e| e.to_string())?;
    EffectDef::from_json(&text)
}

impl Burning {
    pub fn new(root: &Path) -> Self {
        Self {
            moves: true,
            goes: true,
            starts: 0.0,
            files: Library::new(root, read),
            pictures: Pictures::new(root, read_picture),
            known: BTreeMap::new(),
            going: BTreeMap::new(),
            wanted: Vec::new(),
            of: None,
            things: None,
            ground: None,
            around: GroundAround::default(),
            shown: BTreeMap::new(),
            pictured: 0,
            changes: 0,
            left: 0.0,
            waited: 0.0,
            eye: (None, None),
            time: 0.0,
            problems: Vec::new(),
        }
    }

    /// Read files again that other programs changed.
    pub fn refresh(&mut self) {
        self.files.refresh();
        self.pictures.refresh();
    }

    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// Whether another picture of what burns comes soon.
    pub fn goes(&self) -> bool {
        self.goes && !self.going.is_empty()
    }

    /// The pictures of the particles by their names in [`Self::shown`], and a
    /// number that grows when they change.
    pub fn pictures(
        &self,
    ) -> (
        u64,
        impl Iterator<Item = (&str, &Arc<gpu::scene::PictureFile>)>,
    ) {
        let pictures = self.shown.iter();
        (
            self.pictured,
            pictures.map(|(path, picture)| (path.as_str(), picture)),
        )
    }

    pub fn shown(&self) -> Vec<ShownEffect<'_>> {
        let part = (self.left / STEP).clamp(0.0, 1.0) as f32;
        let going = self.going.values().filter(|going| !going.unseen);
        going
            .map(|going| ShownEffect {
                effect: &going.loaded,
                running: &going.running,
                part,
            })
            .collect()
    }

    /// What is wrong with effects, each time it is noticed.
    pub fn take_problems(&mut self) -> Vec<String> {
        std::mem::take(&mut self.problems)
    }

    /// Whether every picture that the effects need is there.
    pub fn ready(&self) -> bool {
        let loaded = self
            .known
            .values()
            .filter_map(|known| known.loaded.as_ref());
        let mut files = loaded.flat_map(|loaded| loaded.pictures.values());
        files.all(|file| self.shown.contains_key(file))
    }

    /// How many particles there are.
    pub fn count(&self) -> usize {
        let going = self.going.values();
        going.map(|going| going.running.count()).sum()
    }

    /// Follow the level and let time go on, unless the person works in another window: then what
    /// burns stands still. `changes` are those of the level that are not steps of its editor.
    ///
    /// While the level and the `eye` stay as they are, there are no more pictures than at rest,
    /// however often the interface is shown.
    pub fn update(
        &mut self,
        ctx: &Context,
        session: &Session,
        beside: &Beside,
        changes: u64,
        eye: Eye,
    ) {
        let (now, focused) = ctx.input(|input| {
            let mut windows = input.raw.viewports.values();
            let any = windows.any(|window| window.focused == Some(true));
            (input.time, input.focused || any)
        });
        let passed = (now - std::mem::replace(&mut self.time, now)).clamp(0.0, LONGEST);
        self.starts -= passed;
        self.goes = self.moves && (focused || self.starts > 0.0);
        self.files.update();
        self.pictures.update();
        let editor = &session.editor;
        let mut drawn = self.eye != eye;
        self.eye = eye;
        if self.of.replace(editor.state()) != Some(editor.state()) {
            self.wanted = burning(editor);
            drawn = true;
        }
        self.waited += passed;
        let still = !drawn && self.waited < PICTURE.as_secs_f64();
        let wanted = std::mem::take(&mut self.wanted);
        self.go_on(ctx, session, beside, changes, still, &wanted);
        self.wanted = wanted;
    }

    fn go_on(
        &mut self,
        ctx: &Context,
        session: &Session,
        beside: &Beside,
        changes: u64,
        still: bool,
        wanted: &[Wanted],
    ) {
        let editor = &session.editor;
        self.learn(ctx, beside, wanted);
        let air = air(&editor.level().world);
        self.follow(wanted, &air);
        self.goes |= self.moves && self.starts > 0.0;
        if !self.goes || self.going.is_empty() {
            self.waited = 0.0;
            return;
        }
        if still {
            let rest = PICTURE.saturating_sub(Duration::from_secs_f64(self.waited));
            return ctx.request_repaint_after(rest);
        }
        let passed = std::mem::take(&mut self.waited);
        ctx.request_repaint_after(PICTURE);
        let places: Vec<Vec3> = (self.going.values())
            .filter(|going| hits(&going.loaded))
            .map(|going| going.running.place().position)
            .collect();
        if places.is_empty() {
            self.things = None;
        } else {
            self.around
                .follow(editor.shown_ground().as_deref(), &places);
            let problems = self.around.take_problems();
            let problems = problems.iter().map(|why| format!("the ground: {why}"));
            self.problems.extend(problems);
            let from = (editor.revision(), changes, self.around.revision());
            self.surround(session, from);
        }
        self.left += passed;
        let begin = Instant::now();
        while self.left >= STEP {
            self.left -= STEP;
            self.step(wanted, &air);
            if begin.elapsed() > PATIENCE {
                self.left = 0.0;
            }
        }
        if passed > 0.0 {
            self.changes += 1;
        }
    }

    /// Bring what is known of the effects up to date with their files and
    /// panels.
    fn learn(&mut self, ctx: &Context, beside: &Beside, wanted: &[Wanted]) {
        let paths: BTreeSet<&str> = wanted.iter().map(|wanted| wanted.path.as_str()).collect();
        self.known.retain(|path, _| paths.contains(path.as_str()));
        for path in paths {
            let panel = match beside.get(path) {
                Some(Editor::Effect(panel)) => Some(panel),
                _ => None,
            };
            let source = match panel {
                Some(panel) => Source::Panel(panel.revision()),
                None => match self.files.get(ctx, path) {
                    Some(Ok(def)) => Source::File(def),
                    // The level lists what is wrong with its files.
                    Some(Err(_)) => {
                        self.known.remove(path);
                        continue;
                    }
                    None => continue,
                },
            };
            let known = self.known.get(path);
            if known.is_some_and(|known| known.source.same(&source)) {
                continue;
            }
            let def = match (panel, &source) {
                (Some(panel), _) => panel.effect().clone(),
                (None, Source::File(def)) => (**def).clone(),
                (None, Source::Panel(_)) => continue,
            };
            let loaded = {
                let (pictures, problem) = picture_paths(path, &def);
                self.problems
                    .extend(problem.map(|p| format!("{path}: {p}")));
                Effect::new(def).map(|effect| {
                    let effect = Arc::new(effect);
                    Arc::new(LoadedEffect { effect, pictures })
                })
            };
            let loaded = loaded.map_err(|e: String| self.problems.push(format!("{path}: {e}")));
            let loaded = loaded.ok();
            self.known.insert(path.to_owned(), Known { source, loaded });
        }

        let loaded = self
            .known
            .values()
            .filter_map(|known| known.loaded.as_ref());
        let files: BTreeSet<&String> = loaded.flat_map(|l| l.pictures.values()).collect();
        let mut shown = BTreeMap::new();
        for file in files {
            if let Some(Ok(picture)) = self.pictures.get(ctx, file) {
                shown.insert(file.clone(), picture);
            }
        }
        let same = shown.len() == self.shown.len()
            && (shown.iter().zip(&self.shown))
                .all(|((a, one), (b, other))| a == b && Arc::ptr_eq(one, other));
        if !same {
            self.shown = shown;
            self.pictured += 1;
            self.changes += 1;
        }
    }

    /// Start, change and end what burns, so that it is what the level says.
    fn follow(&mut self, wanted: &[Wanted], air: &Air) {
        let before = self.going.len();
        self.going.retain(|id, going| {
            let at = wanted.binary_search_by_key(id, |wanted| wanted.id);
            at.is_ok_and(|at| wanted[at].path == going.path)
        });
        let mut changed = self.going.len() != before;
        for Wanted {
            id,
            path,
            tuning,
            unseen,
            place,
        } in wanted
        {
            let known = self.known.get(path);
            let Some(loaded) = known.and_then(|known| known.loaded.as_ref()) else {
                changed |= self.going.remove(id).is_some();
                continue;
            };
            match self.going.get_mut(id) {
                None => {
                    // Another number for each, so that no two look the same.
                    let seed = (*id as u32).wrapping_mul(0x9e37_79b9);
                    let effect = loaded.effect.clone();
                    let going = Going {
                        path: path.clone(),
                        loaded: loaded.clone(),
                        running: Running::new(effect, seed, *place, *tuning, air),
                        seed,
                        unseen: *unseen,
                        over: 0.0,
                    };
                    self.going.insert(*id, going);
                    self.starts = START;
                    changed = true;
                }
                Some(going) => {
                    if !Arc::ptr_eq(&going.loaded, loaded) {
                        going.running.change(loaded.effect.clone());
                        going.loaded = loaded.clone();
                        changed = true;
                    }
                    if going.unseen != *unseen {
                        going.unseen = *unseen;
                        changed = true;
                    }
                    if going.running.tuning != *tuning {
                        going.running.tuning = *tuning;
                        changed = true;
                    }
                    if !self.goes && going.running.place() != *place {
                        going.running.jump(*place);
                        changed = true;
                    }
                }
            }
        }
        self.changes += u64::from(changed);
    }

    /// Know what particles hit, if that has changed.
    fn surround(&mut self, session: &Session, from: (u64, u64, u64)) {
        let fresh = |things: &Things| things.from == from || self.time - things.built < BEHIND;
        if self.things.as_ref().is_some_and(fresh) {
            return;
        }
        let editor = &session.editor;
        let terrain = editor.shown_ground();
        let small = terrain.filter(|terrain| terrain.file.is_none());
        let known = match (&self.ground, &small) {
            (Some((known, _)), Some(now)) => Arc::ptr_eq(known, now),
            (None, None) => true,
            _ => false,
        };
        if !known {
            self.ground = small.map(|terrain| {
                let ground = Ground::new(&terrain);
                (terrain, ground)
            });
        }
        let roll = editor.roll();
        let things = roll.with(Has::COLLIDER).filter_map(|one| {
            let collider = editor.collider(one.id)?;
            Some((one.id, collider, one.stands()))
        });
        let ground = self.ground.as_ref().map(|(_, ground)| ground);
        let mesh = |asset: &str| session.model(asset).map(|model| &model.solid);
        match Surroundings::new(things, ground, &self.around, mesh) {
            Ok(solid) => {
                let built = self.time;
                self.things = Some(Things { solid, from, built });
            }
            Err(problem) => {
                self.things = None;
                self.problems.push(problem);
            }
        }
    }

    /// Goes on by one step of the game.
    fn step(&mut self, wanted: &[Wanted], air: &Air) {
        let seconds = STEP as f32;
        for Wanted { id, place, .. } in wanted {
            let Some(going) = self.going.get_mut(id) else {
                continue;
            };
            let things = self.things.as_ref();
            let around = things.map(|things| things.solid.around(Some(*id)));
            let around = around.as_ref().map(|around| around as &dyn Solid);
            going.running.step(seconds, *place, air, around);
            if !going.running.finished() {
                going.over = 0.0;
                continue;
            }
            going.over += STEP;
            if going.over >= PAUSE {
                going.over = 0.0;
                going.seed = going.seed.wrapping_add(0x9e37_79b9);
                let (effect, tuning) = (going.loaded.effect.clone(), going.running.tuning);
                going.running = Running::new(effect, going.seed, *place, tuning, air);
            }
        }
    }
}

/// The objects with effects.
fn burning(editor: &LevelEditor) -> Vec<Wanted> {
    let mut wanted: Vec<Wanted> = (editor.roll().with(Has::EFFECT))
        .filter_map(|one| {
            let id = one.id;
            let effect = editor.effect(id)?;
            let acted = editor.look(id).and_then(|look| look.effect);
            Some(Wanted {
                id,
                path: asset_path(editor.level(), &effect.asset),
                tuning: acted.unwrap_or_else(|| tuning_of(effect)),
                unseen: editor.is_unseen(id),
                place: place_of(one.stands()),
            })
        })
        .collect();
    wanted.sort_unstable_by_key(|wanted| wanted.id);
    wanted
}

fn hits(effect: &LoadedEffect) -> bool {
    let emitters = &effect.effect.def().emitters;
    emitters.iter().any(|emitter| emitter.hits.is_some())
}
