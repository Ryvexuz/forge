//! Draws the picture for the 3D view with the renderer of the game, so that a
//! level looks the same here as it does when it is played.

use foundation::file_bytes::FileBytes;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use game_editor::level_edit::State;
use game_editor::session::Session;
use game_runtime::world::{Cover, CoverScreen, Overlay, Show, View as GameView, lamps_of};
use gpu::scene::{Detail, SceneRenderer};
use live_link::level_document::Terrain;
use preview_stage::{PreviewStage, SheetStage};
use studio_ui::TextureId;
use studio_ui::gpu_output::GpuOutput;
use studio_ui::picture::Picture;
use viewport_tools::{Lens, View};

use crate::LevelScreen;
use crate::inspector::asset_path;

/// GPU time for one image. The renderer lowers its resolution to stay below, so
/// that half of the graphics card stays free.
const BUDGET_MS: f64 = 8.0;
/// The same for the small 3D view of a file beside the level.
const SMALL_MS: f64 = 5.0;

/// Between two looks at whether pictures were compressed in the background.
const LOOK: Duration = Duration::from_millis(50);

/// What a picture of the level depends on. The same again is not drawn again.
#[derive(PartialEq)]
struct Drawn {
    view: View,
    /// The camera of a cutscene, exactly as the game has it.
    seen: Option<GameView>,
    /// What it puts over the picture.
    cover: Option<Cover>,
    /// The level, with what is dragged and what a cutscene has another way.
    state: State,
    size: [u32; 2],
    changes: u64,
    /// Particles that moved.
    burning: u64,
    hanging: u64,
    wearing: u64,
}

pub struct Stage {
    renderer: SceneRenderer,
    /// How many milliseconds the GPU may take for a picture, if anybody minds.
    limit: Option<f64>,
    show: Show,
    /// Menus and displays of the running game.
    overlay: Overlay,
    /// What a cutscene puts over the picture of its camera.
    cover: CoverScreen,
    target: Picture,
    /// Whether the picture is of what the screen shows now.
    current: bool,
    drawn: Option<Drawn>,
    /// What the renderer has of the level, outside of a game.
    level: Option<Level>,
    /// What the models that the renderer has are of. They stay for as long as only the view changes.
    kept: Option<Kept>,
    /// The state of the materials that the running game was given, and the names of those that are
    /// not as it read them.
    tried: Option<(u64, BTreeSet<String>)>,
    /// Large ground or shaders are still on their way.
    coming: bool,
    problems: Vec<String>,
    /// For files beside the level that have a 3D view, by path.
    small: BTreeMap<String, PreviewStage>,
    /// For the flat pictures of menus.
    sheets: BTreeMap<String, SheetStage>,
    /// [`GpuOutput::generation`] of the device that all of this is on.
    generation: u64,
}

/// The state of the level, of its files and of its materials.
type Kept = (State, u64, u64);

struct Level {
    /// The ground with the roads in it.
    terrain: Option<Arc<Terrain>>,
    /// The pictures of its layers, as far as they are read.
    pictures: Vec<Option<FileBytes>>,
    sky: Option<FileBytes>,
    colors: Option<FileBytes>,
    /// The state of the pictures of particles.
    pictured: u64,
    /// The state of the decals and their pictures.
    hanging: u64,
    /// The state of the materials and their pictures.
    wearing: u64,
    changes: u64,
    revision: u64,
}

/// Somebody waits for the window, but whoever has the patience gets everything at once.
fn show(limit: Option<f64>) -> Show {
    let mut show = Show::default();
    if limit.is_some() {
        show.bring_plants_later();
    }
    show
}

impl Stage {
    /// Uses the device of the interface.
    pub fn new(output: &GpuOutput) -> Result<Self, String> {
        Self::within(output, Some(BUDGET_MS))
    }

    /// The same without a limit for the time that a picture takes. None is ever drawn smaller, or
    /// before the shaders are there that it will have in the end, so what it shows does not depend on
    /// what else the computer has to do.
    pub fn patient(output: &GpuOutput) -> Result<Self, String> {
        Self::within(output, None)
    }

    fn within(output: &GpuOutput, limit: Option<f64>) -> Result<Self, String> {
        Ok(Self {
            renderer: renderer(output, limit)?,
            limit,
            show: show(limit),
            overlay: Overlay::default(),
            cover: CoverScreen::default(),
            target: Picture::default(),
            current: false,
            drawn: None,
            level: None,
            kept: None,
            tried: None,
            coming: false,
            problems: Vec::new(),
            small: BTreeMap::new(),
            sheets: BTreeMap::new(),
            generation: output.generation(),
        })
    }

    /// Go on with the new device of the interface after the old one was lost.
    fn renew(&mut self, output: &GpuOutput) -> Result<(), String> {
        self.renderer = renderer(output, self.limit)?;
        self.show = show(self.limit);
        self.overlay.forget();
        self.cover.forget();
        self.generation = output.generation();
        self.target.renew();
        // Its texture went with the old device.
        self.small.clear();
        self.sheets.clear();
        self.forget();
        Ok(())
    }

    /// The picture for [`LevelScreen::show`]. `None` until there is one, and
    /// for views that the renderer cannot draw.
    pub fn picture(&self) -> Option<TextureId> {
        self.target.id().filter(|_| self.current)
    }

    /// What is wrong with files that the renderer was given.
    pub fn take_problems(&mut self) -> Vec<String> {
        self.problems.extend(self.show.take_notes());
        self.problems.extend(self.overlay.take_notes());
        let small = self.small.values_mut();
        self.problems
            .extend(small.flat_map(PreviewStage::take_problems));
        std::mem::take(&mut self.problems)
    }

    /// Bring the picture up to date with `screen`, at the `size` it asked for.
    /// Do this after [`LevelScreen::show`] and before the interface is drawn:
    /// then the picture and the handles over it belong to the same moment.
    ///
    /// `true` if [`Self::picture`] changed, so that the screen has to be shown
    /// again, or if more of the ground will come with the next one. If not, [`Self::looks_again`]
    /// may still want it a little later. After an error make another stage. While the graphics
    /// device is lost there is no picture, and with the next one it comes back.
    pub fn draw(
        &mut self,
        output: &mut GpuOutput,
        screen: &mut LevelScreen,
        size: [u32; 2],
    ) -> Result<bool, String> {
        // For the pictures of models.
        screen.files.set_card(output.context());
        let small = self.draw_small(output, screen)?;
        Ok(self.draw_level(output, screen, size)? || small)
    }

    /// The small 3D views of the files beside the level that show.
    fn draw_small(
        &mut self,
        output: &mut GpuOutput,
        screen: &mut LevelScreen,
    ) -> Result<bool, String> {
        let lost = output.context().lost().is_some() || self.generation != output.generation();
        let mut pictures = BTreeMap::new();
        let mut waits = false;
        if !lost {
            let shown: Vec<String> = (screen.beside.scenes())
                .map(|(path, _)| path.to_owned())
                .collect();
            for (path, scene) in screen.beside.scenes() {
                if !self.small.contains_key(path) {
                    // Take over from a file that does not show, for that is quicker.
                    let free = self.small.keys().find(|known| !shown.contains(known));
                    let free = free.cloned().and_then(|known| self.small.remove(&known));
                    let stage = match free {
                        Some(mut stage) => {
                            stage.forget();
                            stage
                        }
                        None => PreviewStage::new(output, SMALL_MS)?,
                    };
                    self.small.insert(path.to_owned(), stage);
                }
                if let Some(stage) = self.small.get_mut(path) {
                    waits |= stage.draw(output, &scene)?;
                    pictures.extend(stage.picture().map(|picture| (path.to_owned(), picture)));
                }
            }
        }
        if !lost {
            let shown: Vec<String> = (screen.beside.sheets())
                .map(|(path, _)| path.to_owned())
                .collect();
            let gone = self.sheets.extract_if(.., |path, _| !shown.contains(path));
            for (_, mut stage) in gone {
                stage.close(output);
            }
            for (path, sheet) in screen.beside.sheets() {
                let stage =
                    (self.sheets.entry(path.to_owned())).or_insert_with(|| SheetStage::new(output));
                stage.draw(output, &sheet)?;
                pictures.extend(stage.picture().map(|picture| (path.to_owned(), picture)));
            }
        }
        let changed = pictures != screen.beside.pictures;
        screen.beside.pictures = pictures;
        Ok(changed || waits)
    }

    fn draw_level(
        &mut self,
        output: &mut GpuOutput,
        screen: &LevelScreen,
        size: [u32; 2],
    ) -> Result<bool, String> {
        if screen.stands_still() && self.generation == output.generation() {
            // Nobody can have the game in the middle of a step. Its last picture stays.
            return Ok(false);
        }
        let before = self.picture();
        self.current = false;
        let came = std::mem::take(&mut self.coming);
        let lost = output.context().lost().is_some();
        if !lost && self.generation != output.generation() {
            self.renew(output)?;
        }
        if lost || size.contains(&0) {
            return Ok(self.picture() != before);
        }
        let drew = if let Some((game, seconds)) = screen.game() {
            self.level = None;
            self.kept = None;
            self.drawn = None;
            self.coming = false;
            self.try_on(screen);
            self.show.sync(game, &mut self.renderer)?;
            let view = self.target.view(output, size, "3D view");
            let renderer = &mut self.renderer;
            let done = self.show.frame(&game.picture(), seconds, |frame| {
                renderer.render(frame, view, size.into())
            });
            let ctx = renderer.context();
            let format = output.format();
            done.and_then(|_| self.overlay.draw(game, ctx, format, view, size.into()))
                .map(|()| true)
        } else if let Some(view) = screen.viewport().view().filter(|_| !screen.stands_still()) {
            self.tried = None;
            self.update(screen);
            if (self.cover).speak(screen.texts.book(), screen.texts.language()) {
                self.drawn = None;
            }
            let editor = &screen.session().editor;
            if !matches!(view.lens(), Lens::Perspective { .. }) {
                // The renderer has no such pictures.
                return Ok(before.is_some());
            }
            let seen = screen.staging().seen();
            let eye = seen.map_or_else(|| view.eye().into(), |seen| seen.eye);
            self.coming = (self.show).follow_ground(eye, &mut self.renderer)
                | self.show.wardrobe().waits(&self.renderer)
                | self.show.waits_for_models();
            if self.coming || self.is_getting_better(screen) {
                self.drawn = None;
            }
            let now = Drawn {
                view,
                seen,
                cover: screen.staging().cover().cloned(),
                state: editor.state(),
                size,
                changes: screen.changes(),
                burning: screen.burning().changes(),
                hanging: screen.hanging().changes(),
                wearing: screen.wearing().changes(),
            };
            if self.drawn.as_ref() == Some(&now) && !self.renderer.stays() {
                Ok(true)
            } else {
                let Some(mut picture) = editor.picture_without_models(&view) else {
                    return Ok(before.is_some());
                };
                // Everything in the level is gone through for this, so only when it changed. What
                // is still coming can be there now.
                let of = (editor.state(), now.changes, now.wearing);
                let moved = self
                    .kept
                    .filter(|_| !came && !self.coming)
                    .and_then(|kept| {
                        let same = (kept.1, kept.2) == (of.1, of.2);
                        same.then(|| editor.moved_since(kept.0)).flatten()
                    });
                if let Some(moved) = moved {
                    if !moved.is_empty() {
                        self.show.move_kept(&editor.shown_places(&moved));
                    }
                    self.kept = Some(of);
                } else {
                    let mut models = editor.shown_models();
                    screen.wearing().dress(screen.session(), &mut models);
                    self.show.keep_models(&models);
                    self.kept = Some(of);
                }
                picture.view = seen.unwrap_or(picture.view);
                picture.effects = screen.burning().shown();
                picture.decals = screen.hanging().shown();
                picture.lights.extend(lamps_of(&picture.effects));
                let view = self.target.view(output, size, "3D view");
                let renderer = &mut self.renderer;
                let done = self.show.frame_kept(&picture, 0.0, |frame| {
                    renderer.render(frame, view, size.into())
                });
                let (ctx, format) = (renderer.context(), output.format());
                let done = done.and_then(|()| match &now.cover {
                    Some(cover) => (self.cover).draw(cover, ctx, format, view, size.into()),
                    None => Ok(()),
                });
                let (wardrobe, renderer) = (self.show.wardrobe(), &self.renderer);
                self.coming |= wardrobe.waits(renderer);
                let faults = wardrobe.faults(renderer).into_iter();
                self.problems
                    .extend(faults.map(|(name, fault)| format!("Material “{name}”: {fault}")));
                self.drawn = (!self.coming).then_some(now);
                done.map(|()| true)
            }
        } else {
            Ok(false)
        };
        self.current = match drew {
            Ok(drew) => drew,
            Err(_) if output.context().lost().is_some() => false,
            Err(error) => return Err(error.to_string()),
        };
        // What burns looks different again before a picture could be drawn at full size.
        let rests = self.drawn.is_some() && !screen.burning().goes();
        let rough = self.current && rests && self.renderer.is_rough();
        let soon = self.is_getting_better(screen) || rough;
        Ok(self.picture() != before || self.coming || soon)
    }

    /// Whether the next picture brings better pictures of models closer. While something burns, the
    /// next one comes soon enough for those that can only be asked for after a few more.
    fn is_getting_better(&self, screen: &LevelScreen) -> bool {
        let asks = self.renderer.asks_for_sizes() && !screen.burning().goes();
        asks || self.renderer.brings_better_pictures()
    }

    /// After how long to show the screen again although nothing has changed, once [`Self::draw`] has
    /// said `false`: pictures of models are made on other threads, and before one is done the level
    /// would look the same.
    pub fn looks_again(&self) -> Option<Duration> {
        let waits = self.renderer.is_compressing() || self.renderer.has_better_pictures();
        waits.then_some(LOOK)
    }

    /// Whether the same view will soon look better: at full size, once nothing moves, with the
    /// compressed pictures of models, or with ground and materials that are still being made.
    pub fn is_sharpening(&self) -> bool {
        // While the level is not drawn, nothing changes to them.
        let still = self.drawn.is_some();
        let better = still && self.renderer.is_rough() || self.renderer.has_better_pictures();
        self.renderer.is_compressing() || self.current && (better || self.coming)
    }

    /// Give the running game the materials as they are in their panels.
    fn try_on(&mut self, screen: &LevelScreen) {
        let changes = screen.wearing().changes();
        let (known, before) = match self.tried.take() {
            Some((known, before)) => (Some(known), before),
            None => (None, self.show.tried().map(str::to_owned).collect()),
        };
        if known == Some(changes) {
            self.tried = Some((changes, before));
            return;
        }
        let now = screen.wearing().changed(screen.session());
        let names: BTreeSet<String> = now.keys().cloned().collect();
        for gone in before.difference(&names) {
            self.show.try_on(gone, None, &mut self.renderer);
        }
        for (name, material) in now {
            self.show.try_on(&name, Some(material), &mut self.renderer);
        }
        self.tried = Some((changes, names));
    }

    /// Give the renderer the models. A window goes on without those that are not ready yet, and
    /// whoever has the patience gets them all at once.
    fn models(&mut self, session: &Session) {
        if self.limit.is_some() {
            return self.show.bring_models(session.models(), &mut self.renderer);
        }
        let failed = self.show.set_models(session.models(), &mut self.renderer);
        let failed = failed.into_iter();
        self.problems
            .extend(failed.map(|(name, error)| format!("Model “{name}”: {error}")));
    }

    /// Give the renderer what changed in the level since the last picture.
    fn update(&mut self, screen: &LevelScreen) {
        let session = screen.session();
        (self.show).compress_pictures(session.root(), &mut self.renderer);
        let (changes, revision) = (screen.changes(), session.editor.revision());
        let (pictured, _) = screen.burning().pictures();
        let (hanging, decals) = screen.hanging().loaded();
        let wearing = screen.wearing().changes();
        if let Some(level) = &self.level
            && (level.changes, level.revision) == (changes, revision)
            && (level.pictured, level.hanging, level.wearing) == (pictured, hanging, wearing)
        {
            if self.show.waits_for_models() {
                self.models(session);
            }
            return;
        }
        let (_, pictures) = screen.burning().pictures();
        let mut failed = self.show.set_pictures(pictures, &mut self.renderer);
        let decals = decals.map(|(_, decal)| &**decal);
        let picture = |path: &str| screen.hanging().picture(path);
        failed.extend(self.show.set_decals(decals, picture, &mut self.renderer));
        let picture = |path: &str| screen.wearing().picture(path);
        let materials = screen.wearing().loaded();
        failed.extend((self.show).set_materials(materials, picture, &mut self.renderer));
        let failed = failed.into_iter();
        self.problems
            .extend(failed.map(|(name, error)| format!("Picture “{name}”: {error}")));
        self.models(session);
        let old = self.level.take();

        let terrain = session.editor.shown_ground();
        let layers = terrain.iter().flat_map(|terrain| &terrain.layers);
        let names = layers.flat_map(|layer| [&layer.texture, &layer.normal]);
        let pictures: Vec<_> = names
            .map(|name| session.picture(name.as_ref()?).cloned())
            .collect();
        let same = |a: &Option<FileBytes>, b: &Option<FileBytes>| match (a, b) {
            (Some(a), Some(b)) => a.is(b),
            (None, None) => true,
            _ => false,
        };
        let mut layers = terrain.iter().flat_map(|terrain| &terrain.layers);
        let worn = layers.any(|layer| layer.material.is_some());
        let known = old.as_ref().is_some_and(|old| {
            same_ground(old.terrain.as_ref(), terrain.as_ref())
                && (!worn || old.wearing == wearing)
                && old.pictures.len() == pictures.len()
                && old.pictures.iter().zip(&pictures).all(|(a, b)| same(a, b))
        });
        if !known {
            let file = |name: &str| session.picture(name);
            let done = {
                let level = session.editor.level();
                let material = |name: &str| screen.wearing().laid(&asset_path(level, name));
                (self.show).set_ground(terrain.as_deref(), file, material, &mut self.renderer)
            };
            self.problems.extend(done.err());
        }

        let sky = session.sky();
        let same = |known: Option<Option<&FileBytes>>, now: Option<&FileBytes>| {
            known.is_some_and(|known| match (known, now) {
                (Some(a), Some(b)) => a.is(b),
                (None, None) => true,
                _ => false,
            })
        };
        if !same(old.as_ref().map(|old| old.sky.as_ref()), sky) {
            let done = self.show.set_sky(sky, &mut self.renderer);
            self.problems
                .extend(done.err().map(|error| format!("The sky: {error}")));
        }
        let colors = session.colors();
        if !same(old.as_ref().map(|old| old.colors.as_ref()), colors) {
            let done = self.show.set_colors(colors, &mut self.renderer);
            self.problems
                .extend(done.err().map(|error| format!("The color table: {error}")));
        }
        self.level = Some(Level {
            terrain,
            pictures,
            sky: sky.cloned(),
            colors: colors.cloned(),
            pictured,
            hanging,
            wearing,
            changes,
            revision,
        });
    }

    /// The next picture is of another [`LevelScreen`].
    pub fn forget(&mut self) {
        self.current = false;
        self.drawn = None;
        self.level = None;
        self.kept = None;
    }

    /// Let go of the picture. Call this before the stage is dropped, unless
    /// the output goes, too.
    pub fn close(&mut self, output: &mut GpuOutput) {
        self.target.close(output);
        for mut stage in std::mem::take(&mut self.sheets).into_values() {
            stage.close(output);
        }
        for mut stage in std::mem::take(&mut self.small).into_values() {
            stage.close(output);
        }
        self.current = false;
        self.drawn = None;
    }
}

/// The editor hands out the same one for as long as nothing about it changed.
fn same_ground(a: Option<&Arc<Terrain>>, b: Option<&Arc<Terrain>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn renderer(output: &GpuOutput, limit: Option<f64>) -> Result<SceneRenderer, String> {
    let ctx = output.context().clone();
    let detail = Detail::suited_to(&ctx);
    let renderer = SceneRenderer::new(ctx, output.format(), detail);
    let mut renderer = renderer.map_err(|e| e.to_string())?;
    match limit {
        Some(limit) => renderer.set_budget(limit),
        None => renderer.set_wait_for_shaders(true),
    }
    // The view is only drawn when something changes, so there are no later pictures that what is gone
    // could fade in.
    renderer.set_stills(true);
    Ok(renderer)
}
