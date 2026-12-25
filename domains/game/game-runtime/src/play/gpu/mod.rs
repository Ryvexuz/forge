//! Shows the game through the general renderer in `gpu::scene`.
//!
//! [`GameScene`] turns a [`PlayableGame`] into that renderer's `World` and `Frame`. It reads the
//! same state and meshes as the CPU renderer, so campaigns, `.bslevel` files, exports, hot reload
//! and Habit levels all work the same. Nothing about shading lives here.
mod actors;
pub(super) mod display;
mod level;
mod look;

use super::{BiomeTheme, CamBasis, CutSelection, PlayableGame};
use actors::Actors;
use gpu::GpuError;
use gpu::scene::{
    Camera, CapturedImage, Detail, Environment, Frame, GpuTimes, SceneCapture, SceneRenderer,
    SceneStats,
};
use look::Look;

pub use display::RendererChoice;

type Vec3 = [f32; 3];

/// Display colour of anything hostile.
const ALERT: Vec3 = [1.0, 0.30, 0.12];

/// Display colours of the CPU renderer as light.
fn linear(color: Vec3) -> Vec3 {
    color.map(|c| c.max(0.0).powf(2.2))
}

/// Vertex colours of the CPU renderer as reflectance. That renderer lights them more strongly.
fn paint(color: Vec3) -> Vec3 {
    let color = linear(color);
    // Limited as a whole, so that bright colours keep their hue.
    let peak = color.into_iter().fold(0.0, f32::max);
    let gain = 1.7_f32.min(0.9 / peak.max(1e-6));
    color.map(|c| c * gain)
}

/// The level a [`SceneRenderer`] holds, and buffers for what changes every frame.
#[derive(Default)]
struct GameScene {
    level: Option<(u64, Environment)>,
    actors: Actors,
    overlay: Vec<u8>,
}

impl GameScene {
    /// Uploads the level when it is not the one on the GPU.
    fn sync(&mut self, game: &PlayableGame, renderer: &mut SceneRenderer) -> Result<(), GpuError> {
        if self
            .level
            .as_ref()
            .is_none_or(|(id, _)| *id != game.scene_id)
        {
            let theme: &BiomeTheme = &game.biome_theme;
            let look = Look::new(theme);
            let (world, floor) = level::world(game, &look);
            renderer.load(&world)?;
            self.level = Some((game.scene_id, look.environment(theme, floor)));
        }
        Ok(())
    }

    /// Describes the current frame. Everything is drawn at full detail, and the HUD says so.
    fn frame(&mut self, game: &mut PlayableGame, size: (u32, u32), hud: bool) -> Frame<'_> {
        game.last_cut = CutSelection {
            hw_clusters: game
                .dag
                .levels
                .first()
                .map_or(Vec::new(), |l| l.cluster_ids.clone()),
            active_tris: game.dag.source_tri_count,
            ..CutSelection::default()
        };
        let (w, h) = (size.0 as usize, size.1 as usize);
        self.actors.gather(game);
        if hud {
            self.overlay.clear();
            self.overlay.resize(w * h * 4, 0);
            game.render_hud(&mut self.overlay, w, h);
        }
        let view = game.camera_view(w, h);
        let basis = CamBasis::from_camera(&view, w, h);
        let camera = Camera {
            eye: view.eye,
            forward: basis.forward,
            up: basis.up,
            fov_y: view.fov_y_rad,
            near: 0.1,
            parallel: None,
        };
        let environment = self.level.map_or_else(Environment::default, |(_, env)| env);
        Frame {
            time: game.elapsed_secs,
            instances: &self.actors.instances,
            soups: &self.actors.soups,
            lights: &self.actors.lights,
            sprites: &self.actors.sprites,
            overlay: hud.then_some(&self.overlay),
            ..Frame::new(camera, environment)
        }
    }
}

/// Renders the game to memory instead of a window.
pub struct GameCapture {
    capture: SceneCapture,
    scene: GameScene,
}

impl GameCapture {
    /// Uses the precision that a window on this adapter would.
    pub fn new() -> Result<Self, GpuError> {
        let ctx = gpu::shared_context_with(gpu::GpuContextOptions::default())?;
        let detail = Detail::suited_to(&ctx);
        Ok(Self {
            capture: SceneCapture::with_context(ctx, detail)?,
            scene: GameScene::default(),
        })
    }

    /// Draws one frame and waits for its pixels.
    pub fn capture(
        &mut self,
        game: &mut PlayableGame,
        (width, height): (u32, u32),
        hud: bool,
    ) -> Result<CapturedImage, GpuError> {
        self.scene.sync(game, self.capture.renderer_mut())?;
        self.capture
            .capture(&self.scene.frame(game, (width, height), hud), width, height)
    }

    /// Draws one frame without waiting, for measuring.
    pub fn draw(
        &mut self,
        game: &mut PlayableGame,
        (width, height): (u32, u32),
        hud: bool,
    ) -> Result<(), GpuError> {
        self.scene.sync(game, self.capture.renderer_mut())?;
        self.capture
            .draw(&self.scene.frame(game, (width, height), hud), width, height)
    }

    /// Draws the scene at a share of the image's width and height. The HUD stays sharp.
    pub fn set_scale(&mut self, scale: f32) {
        self.capture.renderer_mut().set_scale(scale);
    }

    /// The latest finished GPU measurement, if there is a new one.
    pub fn take_gpu_times(&mut self) -> Option<GpuTimes> {
        self.capture.renderer_mut().take_gpu_times()
    }

    #[must_use]
    pub const fn stats(&self) -> SceneStats {
        self.capture.renderer().stats()
    }

    #[must_use]
    pub fn adapter(&self) -> String {
        let info = &self.capture.renderer().context().adapter_info;
        format!("{} ({})", info.name, info.backend)
    }
}
