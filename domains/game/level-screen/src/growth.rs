//! What grows on the ground: the kinds of plants of a level and where each likes to be.

use std::collections::BTreeSet;

use game_editor::commands::{Step, changes};
use game_editor::level_edit::EditError;
use game_editor::session::Session;
use live_link::level_document::{
    AssetKind, GroundLayer, LEAST_SOLID_SPACING, LEAST_SPACING, MAX_PLANT_ROWS, MAX_PLANTS, Plant,
    Trunk,
};
use reflect::command::Loose;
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

/// What plants wear in place of the materials in the file of their model: on all of it, and on each that
/// has a name.
fn wears(
    rows: &mut Rows<'_, '_>,
    session: &mut Session,
    steps: &mut Steps,
    files: &Files,
    (index, plant): (usize, &Plant),
) {
    let Some(model) = &plant.model else {
        return;
    };
    let model = session.model(model);
    let named = model.iter().flat_map(|model| &model.document.materials);
    let mut names: BTreeSet<String> = named.filter_map(|m| m.name.clone()).collect();
    // One that the file does not have any more can still be taken away.
    names.extend(plant.materials.keys().cloned());
    names.remove("");
    for part in std::iter::once(String::new()).chain(names) {
        let label = match part.is_empty() {
            true => "Material".to_owned(),
            false => format!("Material on “{part}”"),
        };
        let level = session.editor.level();
        let known = plant.materials.get(&part);
        let mut path = [known.map(|name| asset_path(level, name))];
        let edit = file_row(rows, &label, AssetKind::Material, files, &mut path);
        steps.apply(session, edit, |session, token| {
            let step = Step::live("Plant Material", token);
            let [path] = path;
            changes::change_plant(session, step, index, |plant| {
                match path {
                    Some(path) => plant.materials.insert(part, path),
                    None => plant.materials.remove(&part),
                };
            })
        });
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
            let on = layers.get(layer).map(|layer| layer.name.as_str());
            let inputs = [("on", on.map_or(Loose::None, Loose::from))];
            changes::ask(session, "plant.add", inputs, Step::default())?;
            self.chosen = plants.len();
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
            let inputs = [("name", plants[index].name.as_str().into())];
            changes::ask(session, "plant.remove", inputs, Step::default())?;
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
            changes::change_plant(session, Step::live(label, token), index, &to)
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
            let step = Step::live("Rename Plants", token);
            changes::change_plant(session, step, index, |plant| {
                name[0].trim().clone_into(&mut plant.name);
            })
        });

        let level = session.editor.level();
        let mut path = [plant.model.as_ref().map(|name| asset_path(level, name))];
        let edit = file_row(rows, "Model", AssetKind::Model, files, &mut path);
        steps.apply(session, edit, |session, token| {
            let step = Step::live("Plant Model", token);
            let [path] = path;
            changes::change_plant(session, step, index, |plant| plant.model = path)
        });
        wears(rows, session, steps, files, (index, plant));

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
