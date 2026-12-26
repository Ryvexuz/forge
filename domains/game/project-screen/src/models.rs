//! Pictures that need the graphics card, drawn with the renderer of the game. Models are here,
//! levels and effects in `scenes.rs`, and menus in `menus.rs`.

use std::fmt::Display;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use asset_db::catalog::resolve_uri;
use game_runtime::world::Show;
use gpu::GpuContext;
use gpu::scene::{
    Backdrop, Camera, CapturedImage, Detail, Environment, Frame, Model, Placed, SceneCapture,
};

use crate::folder_of;
use crate::kinds::FileKind;
use crate::shrink::{Shrink, Small, light};

/// From the bottom to the top of the picture.
const FIELD: f32 = 0.5;
/// Where the model is seen from: its front, a little from the side and from above.
const FROM: [f32; 3] = [0.55, 0.42, 1.0];
const HERE: [[f32; 4]; 3] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

pub enum Failed {
    /// This file has no picture.
    File(String),
    /// The graphics card has a problem, which says nothing about the file.
    Card,
}

pub struct Painter {
    pub(crate) capture: SceneCapture,
    pub(crate) show: Show,
}

impl Painter {
    pub fn new(card: Arc<GpuContext>) -> Result<Self, Failed> {
        // Only this one can leave out the background.
        let capture = SceneCapture::with_context(card.clone(), Detail::Full);
        let capture = capture.map_err(|error| match card.lost() {
            Some(_) => Failed::Card,
            None => Failed::File(error.to_string()),
        })?;
        Ok(Self {
            capture,
            show: Show::default(),
        })
    }

    /// Draw the file at `path` in the project.
    pub fn small(&mut self, root: &Path, path: &str, edge: usize) -> Result<Small, Failed> {
        // So that whoever opens it later has its pictures compressed already.
        (self.show).compress_pictures(root, self.capture.renderer_mut());
        match FileKind::of(path) {
            FileKind::Effect => self.effect(root, path, edge),
            FileKind::Decal => self.decal(root, path, edge),
            FileKind::Material => self.material(root, path, edge),
            FileKind::Level => self.level(root, path, edge),
            FileKind::Menu => self.menu(root, path, edge),
            _ => self.model(root, path, edge),
        }
    }

    /// Whose fault it was.
    pub(crate) fn failed(&self, error: impl Display) -> Failed {
        match self.capture.renderer().lost() {
            Some(_) => Failed::Card,
            None => Failed::File(error.to_string()),
        }
    }

    fn model(&mut self, root: &Path, path: &str, edge: usize) -> Result<Small, Failed> {
        let model = read(root, path).map_err(Failed::File)?;
        let id = match self.capture.renderer_mut().add_model(&model) {
            Ok(id) => id,
            Err(error) => return Err(self.failed(error)),
        };
        let (middle, radius) = model.bounds();
        let radius = radius.max(1e-4);
        let distance = radius / (FIELD / 2.0).sin() * 1.02;
        let length = FROM.iter().map(|c| c * c).sum::<f32>().sqrt();
        let eye = std::array::from_fn(|k| middle[k] + FROM[k] / length * distance);
        let mut camera = Camera::look_at(eye, middle, FIELD);
        camera.near = (distance - radius * 1.5).max(distance * 0.01);
        let mut light_and_air = Environment::default();
        light_and_air.fog.limit = 0.0;
        light_and_air.sun.shadow_distance = distance * 3.0;
        let models = [Placed::new(id, HERE)];
        let frame = Frame {
            backdrop: Backdrop::Clear,
            models: &models,
            ..Frame::new(camera, light_and_air)
        };
        // Twice as large, for smooth edges.
        let side = edge as u32 * 2;
        let drawn = self.capture.capture(&frame, side, side);
        self.capture.renderer_mut().remove_model(id);
        let drawn = drawn.map_err(|error| self.failed(error))?;
        Ok(small(&drawn, edge))
    }
}

/// Makes a picture smaller that was drawn larger.
pub fn small(drawn: &CapturedImage, edge: usize) -> Small {
    let size = [drawn.width as usize, drawn.height as usize];
    let mut shrink = Shrink::new(size, edge);
    for row in drawn.rgba.chunks_exact(size[0] * 4) {
        shrink.row(|x| {
            let pixel = [row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]];
            light(pixel.map(|c| f32::from(c) / 255.0))
        });
    }
    shrink.finish(false)
}

fn read(root: &Path, path: &str) -> Result<Model, String> {
    let data = fs::read(root.join(path)).map_err(|e| e.to_string())?;
    Model::from_gltf(&data, |uri| {
        let beside = resolve_uri(folder_of(path), uri).ok_or("it points outside the project")?;
        fs::read(root.join(beside)).map_err(|e| e.to_string())
    })
}
