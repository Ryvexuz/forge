//! What the camera of the editor sees, as the plain data that a running game
//! gives the renderer, too.

use std::collections::BTreeSet;

use foundation::mat::DMat4;
use foundation::transform::DTransform;
use foundation::vec::{DVec3, Vec3};
use game_runtime::world::{Picture, Rows, ShownLight, ShownModel, View as GameView, finish_at};
use live_link::level_document::{Finish, Light, WorldSettings};
use viewport_tools::{Lens, View};

use super::{Has, LevelEditor, wide};

/// Metres. Nearer than a player's camera, because editors look at small things
/// from close up.
const NEAR: f32 = 0.02;
const FAR: f32 = 1e5;

impl LevelEditor {
    /// The level as it is now, dragged objects and what a cutscene does included. `None` for a view
    /// without perspective, which pictures cannot have.
    pub fn picture(&self, view: &View) -> Option<Picture<'_>> {
        let mut picture = self.picture_without_models(view)?;
        picture.models = self.shown_models();
        Some(picture)
    }

    /// What of [`Self::picture`] has an entity of its own to show, in ascending order. It is the
    /// same for every view, for as long as [`Self::state`] is.
    pub fn shown_models(&self) -> Vec<ShownModel<'_>> {
        let mut models = Vec::new();
        for one in self.roll().with(Has::MODEL) {
            let entity = one.id;
            if self.is_unseen(entity) {
                continue;
            }
            let Some(model) = self.model(entity) else {
                continue;
            };
            let posed = self.acted(entity).and_then(|acted| acted.pose.as_ref());
            let place = rows(one.world.to_mat4());
            let mut shown = ShownModel::new(entity, &model.asset, place);
            shown.pose = posed.map(|posed| posed.shown.clone());
            if let Some(look) = self.look(entity) {
                (shown.tint, shown.glow) = (look.tint, look.glow);
            }
            models.push(shown);
        }
        // Roads, and what stands along paths.
        for thing in &self.laid().things {
            if let Some(model) = &thing.model
                && !self.level().entities.contains_key(&thing.id)
            {
                let place = rows(wide(thing.at).to_mat4());
                models.push(ShownModel::new(thing.id, model, place));
            }
        }
        // The renderer wants them in ascending order.
        models.sort_by_key(|model| model.entity);
        models
    }

    /// Where these objects are in the list of [`Self::shown_models`], in ascending order.
    pub fn shown_places(&self, ids: &BTreeSet<u64>) -> Vec<(u64, Rows)> {
        let roll = self.roll();
        let some = roll.with(Has::MODEL).filter(|one| ids.contains(&one.id));
        let mut places: Vec<_> = some
            .map(|one| (one.id, rows(one.world.to_mat4())))
            .collect();
        places.sort_unstable_by_key(|(id, _)| *id);
        places
    }

    /// [`Self::picture`] with everything but the models.
    pub fn picture_without_models(&self, view: &View) -> Option<Picture<'_>> {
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
        let mut lights = Vec::new();
        let mut zones = Vec::new();
        for one in self.roll().with(Has::LIGHT | Has::FINISH) {
            let entity = one.id;
            let has = |kind| one.has.any(kind);
            if self.is_unseen(entity) {
                continue;
            }
            if let Some(zone) = has(Has::FINISH).then(|| self.finish_zone(entity)).flatten() {
                zones.push((entity, zone, one.stands()));
            }
            let light = has(Has::LIGHT).then(|| self.light(entity)).flatten();
            let look = self.look(entity);
            if let Some(light) = light.filter(|_| look.is_none_or(|look| look.lit)) {
                lights.push(shown_light(entity, light, one.world));
            }
        }
        for thing in &self.laid().things {
            if let Some(light) = &thing.light
                && !self.level().entities.contains_key(&thing.id)
            {
                lights.push(shown_light(thing.id, light, wide(thing.at)));
            }
        }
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
            sky: sky.clone(),
            sun: sun.clone(),
            fog: fog.as_ref(),
            mist: mist.clone(),
            look: *look,
            wind: *wind,
            models: Vec::new(),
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
