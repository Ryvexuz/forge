//! Pictures of models, drawn with the renderer of the game.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use asset_db::catalog::resolve_uri;
use gpu::GpuContext;
use gpu::scene::{Backdrop, Camera, Detail, Environment, Frame, Model, Placed, SceneCapture};

use crate::folder_of;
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
    /// This model has no picture.
    Model(String),
    /// The graphics card has a problem, which says nothing about the model.
    Card,
}

pub struct Painter(SceneCapture);

impl Painter {
    pub fn new(card: Arc<GpuContext>) -> Result<Self, Failed> {
        // Only this one can leave out the background.
        let capture = SceneCapture::with_context(card.clone(), Detail::Full);
        capture.map(Self).map_err(|error| match card.lost() {
            Some(_) => Failed::Card,
            None => Failed::Model(error.to_string()),
        })
    }

    /// Draw the model at `path` in the project.
    pub fn small(&mut self, root: &Path, path: &str, edge: usize) -> Result<Small, Failed> {
        let model = read(root, path).map_err(Failed::Model)?;
        let lost = |capture: &SceneCapture| capture.renderer().lost().is_some();
        let failed = |capture: &SceneCapture, error: gpu::GpuError| match lost(capture) {
            true => Failed::Card,
            false => Failed::Model(error.to_string()),
        };
        let id = match self.0.renderer_mut().add_model(&model) {
            Ok(id) => id,
            Err(error) => return Err(failed(&self.0, error)),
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
        let drawn = self.0.capture(&frame, side, side);
        self.0.renderer_mut().remove_model(id);
        let drawn = drawn.map_err(|error| failed(&self.0, error))?;
        let across = side as usize * 4;
        let mut shrink = Shrink::new([side as usize; 2], edge);
        for row in drawn.rgba.chunks_exact(across) {
            shrink.row(|x| {
                let pixel = [row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]];
                light(pixel.map(|c| f32::from(c) / 255.0))
            });
        }
        Ok(shrink.finish(false))
    }
}

fn read(root: &Path, path: &str) -> Result<Model, String> {
    let data = fs::read(root.join(path)).map_err(|e| e.to_string())?;
    Model::from_gltf(&data, |uri| {
        let beside = resolve_uri(folder_of(path), uri).ok_or("it points outside the project")?;
        fs::read(root.join(beside)).map_err(|e| e.to_string())
    })
}
