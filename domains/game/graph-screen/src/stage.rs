//! Draws the figure with the renderer of the game.

use game_runtime::world::{Picture as Seen, Show, ShownModel, View};
use gpu::scene::{Detail, SceneRenderer};
use live_link::level_document::{Sky, Sun};
use studio_ui::TextureId;
use studio_ui::gpu_output::GpuOutput;
use studio_ui::picture::Picture;
use viewport_tools::Lens;

use crate::GraphScreen;

/// GPU time for one image. It is small, and the level may be drawn, too.
const BUDGET_MS: f64 = 4.0;
const FIGURE: &str = "figure";

pub struct FigureStage {
    renderer: SceneRenderer,
    show: Show,
    target: Picture,
    current: bool,
    /// Which graph, which of its moments, and how large.
    drawn: Option<(String, u64, [u32; 2])>,
    sky: Sky,
    sun: Sun,
    problems: Vec<String>,
}

impl FigureStage {
    /// Uses the device of the interface.
    pub fn new(output: &GpuOutput) -> Result<Self, String> {
        let ctx = output.context().clone();
        let renderer = SceneRenderer::new(ctx, output.format(), Detail::Compact);
        let mut renderer = renderer.map_err(|e| e.to_string())?;
        renderer.set_budget(BUDGET_MS);
        Ok(Self {
            renderer,
            show: Show::default(),
            target: Picture::default(),
            current: false,
            drawn: None,
            sky: Sky::default(),
            sun: Sun::default(),
            problems: Vec::new(),
        })
    }

    /// The picture for [`GraphScreen::show`].
    pub fn picture(&self) -> Option<TextureId> {
        self.target.id().filter(|_| self.current)
    }

    pub fn take_problems(&mut self) -> Vec<String> {
        self.problems.extend(self.show.take_notes());
        std::mem::take(&mut self.problems)
    }

    /// Bring the picture up to date, after [`GraphScreen::show`]. `true` if
    /// [`Self::picture`] changed. After an error make another stage.
    pub fn draw(&mut self, output: &mut GpuOutput, screen: &GraphScreen) -> Result<bool, String> {
        let before = self.picture();
        self.current = false;
        let trial = screen.trial();
        let size = screen.pixels();
        let lens = size.map(f64::from);
        let Some((model, view)) = trial.model().zip(trial.camera.view(lens)) else {
            return Ok(before.is_some());
        };
        let Lens::Perspective { fov_y } = view.lens() else {
            return Ok(before.is_some());
        };
        let now = (screen.path().to_owned(), trial.changes, size);
        if self.drawn.as_ref() != Some(&now) {
            let models = std::iter::once((FIGURE, model));
            let failed = self.show.set_models(models, &mut self.renderer);
            self.problems.extend(failed.into_iter().map(|(_, e)| e));
            let picture = Seen {
                view: View {
                    eye: view.eye().into(),
                    forward: view.forward().into(),
                    up: view.up().into(),
                    fov_y: fov_y as f32,
                    near: 0.02,
                    far: 1e4,
                },
                sky: &self.sky,
                sun: Some(&self.sun),
                fog: None,
                models: vec![ShownModel {
                    entity: 1,
                    model: FIGURE,
                    place: [
                        [1.0, 0.0, 0.0, 0.0],
                        [0.0, 1.0, 0.0, 0.0],
                        [0.0, 0.0, 1.0, 0.0],
                    ],
                    pose: trial.pose(),
                }],
                far: Vec::new(),
                lights: Vec::new(),
                effects: Vec::new(),
            };
            let target = self.target.view(output, size, "Figure");
            let renderer = &mut self.renderer;
            let done = self.show.frame(&picture, 0.0, |frame| {
                renderer.render(frame, target, size.into())
            });
            done.map_err(|e| e.to_string())?;
            self.drawn = Some(now);
        }
        self.current = true;
        Ok(self.picture() != before)
    }

    /// Let go of the picture. Call this before the stage is dropped, unless
    /// the output goes, too.
    pub fn close(&mut self, output: &mut GpuOutput) {
        self.target.close(output);
        self.current = false;
        self.drawn = None;
    }
}
