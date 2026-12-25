//! What grows on the ground: the kinds of plants of a level and where each likes to be.

use game_editor::level_edit::EditError;
use game_editor::session::Session;
use live_link::level_document::{
    AssetKind, GroundLayer, LEAST_SOLID_SPACING, LEAST_SPACING, MAX_PLANT_ROWS, MAX_PLANTS, Plant,
    Trunk,
};
use studio_ui::controls::button::Button;
use studio_ui::controls::color::ColorSpec;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::Rows;
use studio_ui::{Edit, Icon};

use crate::inspector::{Files, Steps, asset_path, file_row, tidy};

/// The panel section for them.
#[derive(Default)]
pub struct Growth {
    /// Which kind the panel shows.
    pub chosen: usize,
}

/// How tall ground can be, in metres.
const HIGH: f64 = 10_000.0;

/// Writes only what changed, so that nothing else is rounded.
fn keep(to: &mut [f32; 2], before: [f64; 2], after: [f64; 2]) {
    for end in 0..2 {
        if after[end] != before[end] {
            to[end] = after[end] as f32;
        }
    }
}

/// Moves the other values of a plant to where its spacing allows them.
fn fit(plant: &mut Plant) {
    let least = match plant.solid {
        Some(_) => LEAST_SOLID_SPACING,
        None => LEAST_SPACING,
    };
    plant.every = plant.every.max(least);
    plant.reach = plant.reach.min(plant.every * MAX_PLANT_ROWS);
}

/// The same kind as something else: a model, or blades of grass.
fn become_of(plant: &Plant, model: Option<String>) -> Plant {
    if plant.model.is_some() == model.is_some() {
        return Plant {
            model,
            ..plant.clone()
        };
    }
    let new = match model {
        Some(model) => Plant::of(plant.name.as_str(), model),
        None => Plant::blades(plant.name.as_str()),
    };
    Plant {
        on: plant.on.clone(),
        heights: plant.heights,
        groups: plant.groups,
        gaps: plant.gaps,
        ..new
    }
}

impl Growth {
    /// `layer` is the one that the brush paints. New plants grow on it.
    pub fn rows(
        &mut self,
        rows: &mut Rows<'_, '_>,
        session: &mut Session,
        steps: &mut Steps,
        files: &Files,
        (layers, layer): (&[GroundLayer], usize),
    ) -> Result<(), EditError> {
        let terrain = session.editor.level().terrain.as_ref();
        let plants = terrain.map(|terrain| terrain.plants.clone());
        let plants = plants.unwrap_or_default();
        self.chosen = self.chosen.min(plants.len().saturating_sub(1));
        let mut new = false;
        if plants.len() < MAX_PLANTS {
            rows.row("New", None, |ui, _, _| {
                let add = Button::new("Add Plants").icon(Icon::Plus);
                new = ui.add(add).clicked();
            });
        }
        if new {
            let free = (plants.len() + 1..)
                .map(|n| format!("Plant{n}"))
                .find(|name| plants.iter().all(|plant| plant.name != *name));
            let on = layers.get(layer).map(|layer| layer.name.clone());
            let plant = Plant {
                on,
                ..Plant::blades(free.unwrap_or_default())
            };
            self.chosen = session.editor.add_plant(plant)?;
            return Ok(());
        }
        let Some(plant) = plants.get(self.chosen) else {
            return Ok(());
        };
        let names: Vec<&str> = plants.iter().map(|plant| plant.name.as_str()).collect();
        let mut chosen = [self.chosen];
        let edit = rows.choice("Plants", &mut chosen, &names, None);
        let index = self.chosen;
        self.chosen = chosen[0];
        if edit.any() {
            return Ok(());
        }
        self.looks(rows, session, steps, files, plant);
        self.places(rows, session, steps, layers, plant);
        let mut gone = false;
        rows.row("", None, |ui, _, _| {
            let remove = Button::new("Remove Plants").icon(Icon::Trash);
            gone = ui.add(remove).clicked();
        });
        if gone {
            session.editor.remove_plant(index)?;
        }
        Ok(())
    }

    fn change(
        &self,
        session: &mut Session,
        steps: &mut Steps,
        (edit, label): (Edit, &str),
        to: impl Fn(&mut Plant),
    ) {
        let index = self.chosen;
        steps.apply(session, edit, |session, token| {
            session.editor.edit_live(label, token, |tx| {
                let ground = tx.terrain().as_mut();
                if let Some(plant) = ground.and_then(|ground| ground.plants.get_mut(index)) {
                    to(plant);
                    fit(plant);
                }
                Ok(())
            })
        });
    }

    fn looks(
        &self,
        rows: &mut Rows<'_, '_>,
        session: &mut Session,
        steps: &mut Steps,
        files: &Files,
        plant: &Plant,
    ) {
        let usual = match &plant.model {
            Some(model) => Plant::of("", model.as_str()),
            None => Plant::blades(""),
        };
        let mut name = [plant.name.clone()];
        let edit = rows.whole_text("Plant name", &mut name);
        let index = self.chosen;
        steps.apply(session, edit, |session, token| {
            session.editor.edit_live("Rename Plants", token, |tx| {
                if let Some(ground) = tx.terrain() {
                    ground.rename_plant(index, name[0].trim());
                }
                Ok(())
            })
        });

        let level = session.editor.level();
        let mut path = [plant.model.as_ref().map(|name| asset_path(level, name))];
        let edit = file_row(rows, "Model", AssetKind::Model, files, &mut path);
        steps.apply(session, edit, |session, token| {
            let model = match &path[0] {
                Some(path) => Some(session.use_file(path, "Plant Model", token)?),
                None => None,
            };
            session.editor.edit_live("Plant Model", token, |tx| {
                let ground = tx.terrain().as_mut();
                if let Some(plant) = ground.and_then(|ground| ground.plants.get_mut(index)) {
                    *plant = become_of(plant, model);
                    fit(plant);
                }
                Ok(())
            })
        });

        let before = plant.size.map(tidy);
        let (label, spec) = match plant.model {
            Some(_) => ("Size", NumberSpec::default().range(0.01, 100.0)),
            None => ("Height", NumberSpec::length().range(0.01, 10.0)),
        };
        let mut size = [before];
        let edit = rows.between(label, &mut size, spec, Some(usual.size.map(tidy)));
        self.change(session, steps, (edit, "Plant Size"), |plant| {
            keep(&mut plant.size, before, size[0]);
        });

        let [r, g, b] = plant.color;
        let mut color = [[r, g, b, 1.0]];
        let plain = ColorSpec {
            alpha: false,
            hdr: false,
        };
        let [ur, ug, ub] = usual.color;
        let edit = rows.color("Tint", &mut color, plain, Some([ur, ug, ub, 1.0]));
        self.change(session, steps, (edit, "Plant Color"), |plant| {
            let [[r, g, b, _]] = color;
            plant.color = [r, g, b];
        });
        let mut slide = |label: &str, name, spec, (now, usual), to: fn(&mut Plant) -> &mut f32| {
            let mut value = [tidy(now)];
            let edit = rows.slider(label, &mut value, spec, Some(tidy(usual)));
            self.change(session, steps, (edit, name), |plant| {
                *to(plant) = value[0] as f32;
            });
        };
        slide(
            "Darker ones",
            "Plant Shades",
            NumberSpec::percent(),
            (plant.varied, usual.varied),
            |plant| &mut plant.varied,
        );
        slide(
            "Sway",
            "Plant Sway",
            NumberSpec::default().range(0.0, 4.0),
            (plant.sway, usual.sway),
            |plant| &mut plant.sway,
        );
        let most = f64::from(plant.every * MAX_PLANT_ROWS).min(2_000.0);
        slide(
            "Seen up to",
            "Plant Reach",
            NumberSpec::length().range(5.0, most.max(6.0)),
            (plant.reach, usual.reach),
            |plant| &mut plant.reach,
        );
        // Blades of grass have none.
        if plant.model.is_some() {
            let mut shadows = [plant.shadows];
            let edit = rows.toggle("Shadows", &mut shadows, Some(usual.shadows));
            self.change(session, steps, (edit, "Plant Shadows"), |plant| {
                plant.shadows = shadows[0];
            });
        }
    }

    fn places(
        &self,
        rows: &mut Rows<'_, '_>,
        session: &mut Session,
        steps: &mut Steps,
        layers: &[GroundLayer],
        plant: &Plant,
    ) {
        let mut names = vec!["Everywhere"];
        names.extend(layers.iter().map(|layer| layer.name.as_str()));
        let on = |layer: &GroundLayer| plant.on.as_ref() == Some(&layer.name);
        let mut place = [layers.iter().position(on).map_or(0, |layer| layer + 1)];
        let edit = rows.choice("Grows on", &mut place, &names, None);
        self.change(session, steps, (edit, "Plant Layer"), |plant| {
            let layer = place[0].checked_sub(1).and_then(|layer| layers.get(layer));
            plant.on = layer.map(|layer| layer.name.clone());
        });

        let mut every = [tidy(plant.every)];
        let least = match plant.solid {
            Some(_) => LEAST_SOLID_SPACING,
            None => LEAST_SPACING,
        };
        let spec = NumberSpec::length().range(f64::from(least), 1_000.0);
        let edit = rows.number("One every", &mut every, spec, None);
        self.change(session, steps, (edit, "Plant Distance"), |plant| {
            plant.every = every[0] as f32;
        });

        let before = plant.slope.map(tidy);
        let mut slope = [before.map(f64::to_radians)];
        let spec = NumberSpec::angle().range(0.0, 90f64.to_radians());
        let usual = [0.0, 40f64.to_radians()];
        let edit = rows.between("Slope", &mut slope, spec, Some(usual));
        self.change(session, steps, (edit, "Plant Slope"), |plant| {
            let after = slope[0].map(|angle| tidy(angle.to_degrees() as f32));
            keep(&mut plant.slope, before, after);
        });

        let mut limited = [plant.heights.is_some()];
        let edit = rows.toggle("Only at heights", &mut limited, Some(false));
        self.change(session, steps, (edit, "Plant Heights"), |plant| {
            plant.heights = limited[0].then_some([0.0, 100.0]);
        });
        if let Some(heights) = plant.heights {
            let before = heights.map(tidy);
            let mut heights = [before];
            let spec = NumberSpec::length().range(-HIGH, HIGH);
            let edit = rows.between("Heights", &mut heights, spec, None);
            self.change(session, steps, (edit, "Plant Heights"), |plant| {
                if let Some(to) = &mut plant.heights {
                    keep(to, before, heights[0]);
                }
            });
        }

        let mut number = |label: &str, name, spec, now, to: fn(&mut Plant) -> &mut f32| {
            let mut value = [tidy(now)];
            let edit = rows.slider(label, &mut value, spec, Some(0.0));
            self.change(session, steps, (edit, name), |plant| {
                *to(plant) = value[0] as f32;
            });
        };
        let (metres, part) = (NumberSpec::length(), NumberSpec::percent());
        number(
            "Groups",
            "Plant Groups",
            metres.range(0.0, 500.0),
            plant.groups,
            |plant| &mut plant.groups,
        );
        number("Gaps", "Plant Gaps", part, plant.gaps, |plant| {
            &mut plant.gaps
        });
        number("Leans", "Plant Lean", part, plant.leans, |plant| {
            &mut plant.leans
        });
        let deep = metres.range(0.0, 5.0);
        number("In the ground", "Plant Depth", deep, plant.sink, |plant| {
            &mut plant.sink
        });

        let mut solid = [plant.solid.is_some()];
        let edit = rows.toggle("In the way", &mut solid, Some(false));
        self.change(session, steps, (edit, "Plant Trunk"), |plant| {
            plant.solid = solid[0].then_some(Trunk {
                radius: 0.3,
                height: 4.0,
            });
        });
        if let Some(trunk) = plant.solid {
            let spec = metres.range(0.01, 100.0);
            let mut size = [tidy(trunk.radius)];
            let edit = rows.number("Trunk radius", &mut size, spec, Some(0.3));
            self.change(session, steps, (edit, "Trunk Radius"), |plant| {
                if let Some(trunk) = &mut plant.solid {
                    trunk.radius = size[0] as f32;
                }
            });
            let mut size = [tidy(trunk.height)];
            let edit = rows.number("Trunk height", &mut size, spec, Some(4.0));
            self.change(session, steps, (edit, "Trunk Height"), |plant| {
                if let Some(trunk) = &mut plant.solid {
                    trunk.height = size[0] as f32;
                }
            });
        }
    }
}
