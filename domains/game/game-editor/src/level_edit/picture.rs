//! What the camera of the editor sees, as the plain data that a running game
//! gives the renderer, too.

use foundation::mat::DMat4;
use foundation::transform::{DTransform, Transform};
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{Picture, Rows, ShownLight, ShownModel, View as GameView, finish_at};
use live_link::level_document::{Finish, Light, WorldSettings};
use viewport_tools::{Lens, View};

use super::{LevelEditor, narrow, wide};

/// Metres. Nearer than a player's camera, because editors look at small things
/// from close up.
const NEAR: f32 = 0.02;
const FAR: f32 = 1e5;

impl LevelEditor {
    /// The level as it is now, dragged objects and what a cutscene does included. `None` for a view
    /// without perspective, which pictures cannot have.
    pub fn picture(&self, view: &View) -> Option<Picture<'_>> {
        let Lens::Perspective { fov_y } = view.lens() else {
            return None;
        };
        let WorldSettings {
            sky,
            sun,
            fog,
            mist,
            look,
            finish,
            wind,
            ..
        } = &self.level.world;
        let mut models = Vec::new();
        let mut lights = Vec::new();
        let mut zones = Vec::new();
        for entity in self.objects() {
            if let Some(zone) = self.finish_zone(entity).filter(|_| !self.is_unseen(entity)) {
                let at = self.world(entity);
                let at =
                    Transform::new(at.translation.into(), narrow(at.rotation), at.scale.into());
                zones.push((entity, zone, at));
            }
            let (model, light) = (self.model(entity), self.light(entity));
            if (model.is_none() && light.is_none()) || self.is_unseen(entity) {
                continue;
            }
            let at = self.world(entity);
            let look = self.look(entity);
            if let Some(model) = model {
                let posed = self.acted(entity).and_then(|acted| acted.pose.as_ref());
                let mut shown = ShownModel::new(entity, &model.asset, rows(at.to_mat4()));
                shown.pose = posed.map(|posed| posed.shown.clone());
                if let Some(look) = look {
                    (shown.tint, shown.glow) = (look.tint, look.glow);
                }
                models.push(shown);
            }
            if let Some(light) = light.filter(|_| look.is_none_or(|look| look.lit)) {
                lights.push(shown_light(entity, light, at));
            }
        }
        // Roads, and what stands along paths.
        for thing in &self.laid().things {
            if self.level().entities.contains_key(&thing.id) {
                continue;
            }
            let at = wide(thing.at);
            if let Some(model) = &thing.model {
                models.push(ShownModel::new(thing.id, model, rows(at.to_mat4())));
            }
            if let Some(light) = &thing.light {
                lights.push(shown_light(thing.id, light, at));
            }
        }
        // The renderer wants them in ascending order.
        models.sort_by_key(|model| model.entity);
        Some(Picture {
            view: GameView {
                eye: view.eye().into(),
                forward: view.forward().into(),
                up: view.up().into(),
                fov_y: fov_y as f32,
                near: NEAR,
                far: FAR,
                focus: None,
            },
            lenses: Default::default(),
            sky,
            sun: sun.as_ref(),
            fog: fog.as_ref(),
            mist: mist.as_ref(),
            look: *look,
            wind: *wind,
            models,
            far: Vec::new(),
            lights,
            effects: Vec::new(),
            decals: Vec::new(),
            tracks: Vec::new(),
            waters: self.waters(),
            // Nobody would see what they do if it was blurred while the view turns.
            finish: Finish {
                shutter: 0.0,
                ..finish_at(*finish, zones, view.eye().into())
            },
            presses: Vec::new(),
            stirs: Vec::new(),
        })
    }
}

fn shown_light(entity: u64, light: &Light, at: DTransform) -> ShownLight {
    ShownLight {
        entity: Some(entity),
        kind: light.kind,
        position: at.translation.into(),
        direction: at.rotation.rotate_vec(-DVec3::Z).into(),
        color: Vec3::from_array(light.color) * light.intensity,
        size: light.size,
        shadows: light.shadows,
    }
}

fn rows(to_world: DMat4) -> Rows {
    let [x, y, z, _] = to_world.to_rows();
    [x, y, z].map(|row| row.map(|value| value as f32))
}
