//! Hands the particles of a [`Picture`] to the renderer: what they look like, and their pictures.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Weak};

use gpu::scene::{
    self as scene, Particle, ParticleBatch, ParticleLook, PictureId, RibbonBatch, RibbonPoint,
    SceneRenderer,
};
use vfx::{Blend, Facing, Look};

use super::effects::LoadedEffect;
use super::picture::{ShownEffect, View};

/// What some of the particles or points have in common.
struct Part {
    look: ParticleLook,
    range: Range<usize>,
    bounds: ([f32; 3], f32),
}

#[derive(Default)]
pub struct Puffs {
    /// By asset name. Without an id, the renderer refused it.
    pictures: BTreeMap<String, (Weak<scene::PictureFile>, Option<PictureId>)>,
    particles: Vec<Particle>,
    clouds: Vec<Part>,
    points: Vec<RibbonPoint>,
    strips: Vec<Range<u32>>,
    /// Each with its strips, and where its points begin.
    trails: Vec<(Part, usize)>,
}

impl Puffs {
    /// Uploads the pictures that the renderer does not have yet and frees the others. Returns those
    /// that it refused.
    pub fn set_pictures<'a>(
        &mut self,
        pictures: impl Iterator<Item = (&'a str, &'a Arc<scene::PictureFile>)>,
        renderer: &mut SceneRenderer,
    ) -> Vec<(String, String)> {
        let mut old = std::mem::take(&mut self.pictures);
        let mut failed = Vec::new();
        for (name, picture) in pictures {
            let new = Arc::downgrade(picture);
            let id = match old.remove(name) {
                Some((known, id)) if known.ptr_eq(&new) => id,
                before => {
                    remove(before, renderer);
                    let added = renderer.add_picture(picture);
                    added
                        .map_err(|error| failed.push((name.to_owned(), error.to_string())))
                        .ok()
                }
            };
            self.pictures.insert(name.to_owned(), (new, id));
        }
        for gone in old.into_values() {
            remove(Some(gone), renderer);
        }
        failed
    }

    /// Starts over, for a new renderer.
    pub fn forget(&mut self) {
        self.pictures.clear();
    }

    /// Takes the particles that `view` may see.
    pub fn collect(&mut self, effects: &[ShownEffect<'_>], view: &View) {
        self.particles.clear();
        self.clouds.clear();
        self.points.clear();
        self.strips.clear();
        self.trails.clear();
        for ShownEffect {
            effect,
            running,
            part,
        } in effects
        {
            for batch in running.batches().filter(|batch| !batch.is_empty()) {
                let (middle, radius) = batch.bounds();
                if (middle - view.eye).dot(view.forward) < view.near - radius {
                    continue;
                }
                let emitter = batch.emitter();
                let bounds = (middle.to_array(), radius);
                let from = self.particles.len();
                batch.draw(*part, &mut self.particles, |drawn| Particle {
                    position: drawn.position.to_array(),
                    size: drawn.size,
                    velocity: drawn.velocity.to_array(),
                    angle: drawn.angle,
                    color: drawn.color,
                    frame: drawn.frame,
                    aspect: drawn.aspect,
                });
                if from < self.particles.len() {
                    self.clouds.push(Part {
                        look: self.look(effect, &emitter.look),
                        range: from..self.particles.len(),
                        bounds,
                    });
                }
                let Some(trail) = &emitter.trail else {
                    continue;
                };
                let from = (self.points.len(), self.strips.len());
                batch.trails(*part, &mut self.points, &mut self.strips, |point| {
                    RibbonPoint {
                        position: point.position.to_array(),
                        width: point.width,
                        color: point.color,
                        along: point.along,
                    }
                });
                if from.1 < self.strips.len() {
                    for strip in &mut self.strips[from.1..] {
                        // Counted from the first point of the batch.
                        *strip = strip.start - from.0 as u32..strip.end - from.0 as u32;
                    }
                    let part = Part {
                        look: self.look(effect, &trail.look),
                        range: from.1..self.strips.len(),
                        bounds,
                    };
                    self.trails.push((part, from.0));
                }
            }
        }
    }

    pub fn clouds(&self) -> Vec<ParticleBatch<'_>> {
        let clouds = self.clouds.iter().map(|part| ParticleBatch {
            look: part.look,
            particles: &self.particles[part.range.clone()],
            bounds: part.bounds,
        });
        clouds.collect()
    }

    pub fn trails(&self) -> Vec<RibbonBatch<'_>> {
        let ends = self.trails.iter().skip(1).map(|(_, first)| *first);
        let ends = ends.chain([self.points.len()]);
        let trails = self.trails.iter().zip(ends);
        let trails = trails.map(|((part, first), end)| RibbonBatch {
            look: part.look,
            points: &self.points[*first..end],
            strips: &self.strips[part.range.clone()],
            bounds: part.bounds,
        });
        trails.collect()
    }

    fn look(&self, effect: &LoadedEffect, look: &Look) -> ParticleLook {
        let picture = look.picture.as_ref().and_then(|path| {
            let name = effect.pictures.get(path)?;
            self.pictures.get(name)?.1
        });
        ParticleLook {
            picture,
            // Without its picture there is nothing to cut up.
            grid: picture.map_or([1; 2], |_| look.grid),
            blend: match look.blend {
                Blend::Alpha => scene::Blend::Alpha,
                Blend::Add => scene::Blend::Add,
                Blend::Premultiplied => scene::Blend::Premultiplied,
            },
            facing: match look.facing {
                Facing::Camera => scene::Facing::Camera,
                Facing::Upright { .. } => scene::Facing::Upright,
                Facing::Velocity { stretch } => scene::Facing::Velocity { stretch },
                Facing::Flat => scene::Facing::Flat,
            },
            lit: look.lit,
            soft: look.soft,
        }
    }
}

fn remove(
    known: Option<(Weak<scene::PictureFile>, Option<PictureId>)>,
    renderer: &mut SceneRenderer,
) {
    if let Some(id) = known.and_then(|(_, id)| id) {
        renderer.remove_picture(id);
    }
}
