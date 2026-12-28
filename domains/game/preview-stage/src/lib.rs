//! A small 3D view inside an editor, for something of the game that is being
//! made: a figure that tries a graph, or an effect that burns.
//!
//! The editor has a [`View`], which takes the mouse, and says with a [`Scene`]
//! what there is to see. Whoever has the graphics card draws that with a
//! [`PreviewStage`] and hands the picture back.

use std::sync::Arc;

mod extent;
mod sheet;
pub mod solids;

pub use extent::{Extent, Floor, LOOK_STEP, extent};
pub use sheet::{Sheet, SheetStage};

use game_runtime::world::{
    self, LoadedMaterial, Model, Show, ShownDecal, ShownDress, ShownEffect, ShownModel, ShownPose,
    ShownTrack, lamps_of,
};
use gpu::scene::{Detail, Quality, SceneRenderer, Smoothing};
use live_link::level_document::{Sky, Sun, Terrain};
use studio_ui::egui::WidgetInfo;
use studio_ui::gpu_output::GpuOutput;
use studio_ui::picture::Picture;
use studio_ui::{
    Color32, Palette, PointerButton, Rect, Response, Sense, TextureId, Ui, Vec2, accesskit, pos2,
};
use viewport_tools::{Camera, Lens, Up};

/// Where someone looks from, and how large the picture is.
#[derive(Clone, Debug)]
pub struct View {
    pub camera: Camera,
    /// Counts everything that the picture depends on. Editors add to it when
    /// what they show changed.
    pub changes: u64,
    pixels: [u32; 2],
}

impl Default for View {
    fn default() -> Self {
        Self {
            camera: Camera::new(Up::Y),
            changes: 0,
            pixels: [1, 1],
        }
    }
}

impl View {
    pub fn pixels(&self) -> [u32; 2] {
        self.pixels
    }

    /// Shows the picture and turns, slides and zooms the camera with the mouse.
    /// What a double click does is up to the editor.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        name: &str,
        size: Vec2,
        picture: Option<TextureId>,
    ) -> Response {
        let (area, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, name));
        let scale = ui.pixels_per_point();
        self.pixels =
            [area.width(), area.height()].map(|side| (side * scale).round().max(1.0) as u32);
        let by = response.drag_delta();
        let by = [f64::from(by.x), f64::from(by.y)];
        let points = [f64::from(area.width()), f64::from(area.height())];
        if response.dragged_by(PointerButton::Middle) {
            self.camera.pan(by, points);
            self.changes += 1;
        } else if response.dragged() {
            self.camera.orbit(by);
            self.changes += 1;
        }
        if response.contains_pointer() {
            let steps = ui.input_mut(|input| {
                let scroll = std::mem::take(&mut input.smooth_scroll_delta).y;
                f64::from(scroll) / 50.0
            });
            if steps != 0.0 {
                let middle = points.map(|side| side / 2.0);
                self.camera.zoom(steps, middle, points);
                self.changes += 1;
            }
        }
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(area, 3.0, Palette::of(ui).window);
        if let Some(picture) = picture {
            let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(picture, area, whole, Color32::WHITE);
        }
        response
    }
}

/// A model that is seen where the world begins.
#[derive(Clone, Debug)]
pub struct Figure<'a> {
    pub model: &'a Arc<Model>,
    pub pose: Option<ShownPose>,
    /// What it wears, by the names in [`Scene::materials`].
    pub dresses: Vec<ShownDress<'a>>,
}

/// Everything there is to see.
#[derive(Clone, Debug)]
pub struct Scene<'a> {
    pub view: &'a View,
    pub sky: Sky,
    pub sun: Option<Sun>,
    pub ground: Option<&'a Terrain>,
    pub figure: Option<Figure<'a>>,
    pub effects: Vec<ShownEffect<'a>>,
    pub decals: Vec<ShownDecal<'a>>,
    pub tracks: Vec<ShownTrack<'a>>,
    pub materials: Vec<(&'a str, &'a Arc<LoadedMaterial>)>,
    /// For the effects, decals and materials, by the names that they give them.
    pub pictures: Vec<(&'a str, &'a Arc<gpu::scene::PictureFile>)>,
    /// What materials take for the time.
    pub seconds: f64,
}

const FIGURE: &str = "figure";
/// In the middle, neither turned nor stretched.
const HERE: world::Rows = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

pub struct PreviewStage {
    renderer: SceneRenderer,
    show: Show,
    target: Picture,
    current: bool,
    /// Which moment it was, and how large.
    drawn: Option<(u64, [u32; 2])>,
    ground: Option<Terrain>,
    problems: Vec<String>,
}

impl PreviewStage {
    /// Uses the device of the interface. `budget` is the time in milliseconds
    /// that the graphics card may take for one image.
    pub fn new(output: &GpuOutput, budget: f64) -> Result<Self, String> {
        let ctx = output.context().clone();
        let renderer = SceneRenderer::new(ctx, output.format(), Detail::Compact);
        let mut renderer = renderer.map_err(|e| e.to_string())?;
        renderer.set_budget(budget);
        // It is only drawn when something changes, so there are no later pictures that could add up.
        renderer.set_quality(Quality {
            smoothing: Smoothing::Samples,
            ..Quality::HIGH
        });
        Ok(Self {
            renderer,
            show: Show::default(),
            target: Picture::default(),
            current: false,
            drawn: None,
            ground: None,
            problems: Vec::new(),
        })
    }

    /// The picture for the editor.
    pub fn picture(&self) -> Option<TextureId> {
        self.target.id().filter(|_| self.current)
    }

    pub fn take_problems(&mut self) -> Vec<String> {
        self.problems.extend(self.show.take_notes());
        std::mem::take(&mut self.problems)
    }

    /// Bring the picture up to date, after the editor was shown. After an error
    /// make another stage. `true` if the next picture of the same scene will be another one: shaders are
    /// still being made, or it is drawn at full size once nothing moves.
    pub fn draw(&mut self, output: &mut GpuOutput, scene: &Scene<'_>) -> Result<bool, String> {
        self.current = false;
        let size = scene.view.pixels;
        let Some(view) = scene.view.camera.view(size.map(f64::from)) else {
            return Ok(false);
        };
        let Lens::Perspective { fov_y } = view.lens() else {
            return Ok(false);
        };
        let now = (scene.view.changes, size);
        let mut waits = false;
        if self.drawn != Some(now) || self.renderer.stays() {
            let models = scene.figure.iter().map(|figure| (FIGURE, figure.model));
            let failed = self.show.set_models(models, &mut self.renderer);
            self.problems.extend(failed.into_iter().map(|(_, e)| e));
            let decals = scene.decals.iter().map(|shown| shown.decal);
            let decals = decals.chain(scene.tracks.iter().map(|shown| shown.decal));
            let picture = |name: &str| {
                let mut all = scene.pictures.iter();
                all.find(|(known, _)| *known == name)
                    .map(|(_, picture)| *picture)
            };
            let mut failed = self.show.set_decals(decals, picture, &mut self.renderer);
            let worn = scene.materials.iter().copied();
            failed.extend(self.show.set_materials(worn, picture, &mut self.renderer));
            let puffs = !scene.effects.is_empty();
            let pictures = scene.pictures.iter().copied().filter(|_| puffs);
            failed.extend(self.show.set_pictures(pictures, &mut self.renderer));
            let failed = failed.into_iter().map(|(name, e)| format!("{name}: {e}"));
            self.problems.extend(failed);
            if self.ground.as_ref() != scene.ground {
                // Such ground has no pictures of its own.
                self.show
                    .set_ground(scene.ground, |_| None, |_| None, &mut self.renderer)?;
                self.ground = scene.ground.cloned();
            }
            let models = scene.figure.iter().map(|figure| ShownModel {
                pose: figure.pose.clone(),
                dresses: figure.dresses.clone(),
                ..ShownModel::new(1, FIGURE, HERE)
            });
            let picture = world::Picture {
                view: world::View {
                    eye: view.eye().into(),
                    forward: view.forward().into(),
                    up: view.up().into(),
                    fov_y: fov_y as f32,
                    near: 0.02,
                    far: 1e4,
                    focus: None,
                },
                lenses: Default::default(),
                sky: &scene.sky,
                sun: scene.sun.as_ref(),
                fog: None,
                mist: None,
                look: Default::default(),
                wind: [0.0; 3],
                models: models.collect(),
                far: Vec::new(),
                lights: lamps_of(&scene.effects).collect(),
                effects: scene.effects.clone(),
                decals: scene.decals.clone(),
                tracks: scene.tracks.clone(),
                waters: Vec::new(),
                finish: Default::default(),
                presses: Vec::new(),
                stirs: Vec::new(),
            };
            let target = self.target.view(output, size, "Preview");
            let renderer = &mut self.renderer;
            let done = self.show.frame(&picture, scene.seconds as f32, |frame| {
                renderer.render(frame, target, size.into())
            });
            done.map_err(|e| e.to_string())?;
            let (wardrobe, renderer) = (self.show.wardrobe(), &self.renderer);
            waits = wardrobe.waits(renderer);
            let faults = wardrobe.faults(renderer).into_iter();
            self.problems
                .extend(faults.map(|(name, fault)| format!("{name}: {fault}")));
            self.drawn = (!waits).then_some(now);
        }
        self.current = true;
        Ok(waits || self.renderer.is_rough())
    }

    /// The next picture is of something else.
    pub fn forget(&mut self) {
        self.current = false;
        self.drawn = None;
    }

    /// Let go of the picture. Call this before the stage is dropped, unless
    /// the output goes, too.
    pub fn close(&mut self, output: &mut GpuOutput) {
        self.target.close(output);
        self.forget();
    }
}
