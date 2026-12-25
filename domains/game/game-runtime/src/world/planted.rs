//! What grows on the ground of the level that is played: scripts find it and take it away.
//!
//! Nothing says what stands there but the ground itself, so what is gone is kept as clearings, like
//! those of the level. Everybody who has the same ones has the same wood.

use std::sync::Arc;

use foundation::vec::Vec3;
use game_script::{PlantFound, PlantHost};
use live_link::level_document::{Clearing, MAX_CLEARING, MAX_CLEARINGS, Plant};

use super::plants::{Area, Cleared, Grove, Soil, grow};
use super::project::LoadedLevel;
use super::state::World;

/// More places than this are not looked at for one question.
const MOST_SPOTS: f64 = 50_000.0;

#[derive(Default)]
pub(super) struct Planted {
    soil: Option<Soil>,
    /// What is in the way.
    pub grove: Option<Grove>,
    /// What scripts have cleared since the level began.
    pub felled: Vec<Clearing>,
}

impl std::fmt::Debug for Planted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Planted({} felled)", self.felled.len())
    }
}

impl Planted {
    pub fn new(level: &LoadedLevel, felled: Vec<Clearing>) -> Self {
        let terrain = level.document.terrain.as_ref();
        let terrain = terrain.filter(|terrain| !terrain.plants.is_empty());
        let soil = terrain.and_then(|terrain| {
            let all = [&terrain.clearings[..], &felled].concat();
            let soil = Soil::new(terrain, level.land.as_ref())?;
            Some(soil.with(Arc::new(Cleared::new(&all))))
        });
        let grove = (terrain.zip(soil.as_ref()))
            .and_then(|(terrain, soil)| Grove::on(soil.clone(), &terrain.plants));
        Self {
            soil,
            grove,
            felled,
        }
    }

    /// Where nothing grows.
    pub fn cleared(&self) -> Option<&Arc<Cleared>> {
        self.soil.as_ref().map(Soil::cleared)
    }
}

/// Whether nothing grows there already.
fn covers(all: &[Clearing], new: &Clearing) -> bool {
    all.iter().any(|known| {
        let away = (known.at[0] - new.at[0]).hypot(known.at[1] - new.at[1]);
        away + new.radius <= known.radius && (known.of.is_none() || known.of == new.of)
    })
}

impl World {
    /// The kinds of plants that a clearing is about.
    fn kinds<'a>(&'a self, of: Option<&'a str>) -> impl Iterator<Item = &'a Plant> {
        let terrain = self.level.document.terrain.as_ref();
        let plants = terrain.into_iter().flat_map(|terrain| &terrain.plants);
        plants.filter(move |plant| of.is_none_or(|of| of == plant.name))
    }

    /// The plants with a model in a round place, the nearest first.
    fn plants_in(&self, place: &Clearing) -> Result<Vec<PlantFound>, String> {
        let of = place.of.as_deref();
        if let Some(of) = of
            && self.kinds(Some(of)).next().is_none()
        {
            return Err(format!("the ground has no plants `{of}`"));
        }
        let Some(soil) = &self.planted.soil else {
            return Ok(Vec::new());
        };
        let kinds = || self.kinds(of).filter(|plant| plant.model.is_some());
        let side = 2.0 * f64::from(place.radius);
        let spots: f64 = kinds()
            .map(|plant| (side / f64::from(plant.every)).powi(2))
            .sum();
        if spots > MOST_SPOTS {
            return Err("that is too much ground to look for plants at once".to_owned());
        }
        let away = |at: Vec3| (at.x - place.at[0]).hypot(at.z - place.at[1]);
        let mut out = Vec::new();
        for plant in kinds() {
            let all = grow(plant, soil, &Area::around(place))?;
            let near = all.into_iter().filter(|p| away(p.at) < place.radius);
            out.extend(near.map(|p| PlantFound {
                kind: plant.name.clone(),
                at: p.at,
                size: p.size,
                turn: p.turn * std::f32::consts::TAU,
            }));
        }
        out.sort_by(|a, b| away(a.at).total_cmp(&away(b.at)));
        Ok(out)
    }

    /// Takes away what grows in a place, for everybody who plays along.
    fn fell(&mut self, place: Clearing) -> Result<Vec<PlantFound>, String> {
        let found = self.plants_in(&place)?;
        // Blades of grass are not told one by one.
        let blades = (self.kinds(place.of.as_deref())).any(|plant| plant.model.is_none());
        let level = self.level.document.terrain.as_ref();
        let known = level.is_some_and(|terrain| covers(&terrain.clearings, &place))
            || covers(&self.planted.felled, &place);
        if self.planted.soil.is_none() || known || (found.is_empty() && !blades) {
            return Ok(found);
        }
        if self.planted.felled.len() >= MAX_CLEARINGS {
            return Err(format!(
                "a level has at most {MAX_CLEARINGS} cleared places"
            ));
        }
        if self.party.linked {
            self.party.news.felled.push(place.clone());
        }
        self.clear_ground(place)?;
        Ok(found)
    }

    /// Lets nothing grow in a place from now on.
    pub(super) fn clear_ground(&mut self, place: Clearing) -> Result<(), String> {
        let Some(soil) = &mut self.planted.soil else {
            return Ok(());
        };
        let mut cleared = soil.cleared().clone();
        Arc::make_mut(&mut cleared).push(place.clone());
        *soil = soil.with(cleared);
        let area = Area::around(&place);
        self.planted.felled.push(place);
        let Some(grove) = &mut self.planted.grove else {
            return Ok(());
        };
        *grove = grove.on_other(soil.clone());
        self.replant_solid(&area)?;
        self.walk_replant(&area)
    }
}

impl PlantHost for World {
    fn plants_near(
        &mut self,
        at: Vec3,
        radius: f32,
        kind: Option<&str>,
    ) -> Result<Vec<PlantFound>, String> {
        self.plants_in(&place(at, radius, kind)?)
    }

    fn clear_plants(
        &mut self,
        at: Vec3,
        radius: f32,
        kind: Option<&str>,
    ) -> Result<Vec<PlantFound>, String> {
        self.fell(place(at, radius, kind)?)
    }
}

fn place(at: Vec3, radius: f32, kind: Option<&str>) -> Result<Clearing, String> {
    if !(radius > 0.0 && radius <= MAX_CLEARING) {
        return Err(format!(
            "the radius has to be more than 0 and at most {MAX_CLEARING} m"
        ));
    }
    Ok(Clearing {
        at: [at.x, at.z],
        radius,
        of: kind.map(str::to_owned),
    })
}
