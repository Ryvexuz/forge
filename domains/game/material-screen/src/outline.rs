//! What stands beside the nodes: on what the material is tried, its parameters, and the materials
//! to begin with.

use asset_db::catalog::resolve_uri;
use materials::{MaterialFile, ParameterKind, READY_MADE};
use studio_ui::controls::button::Button;
use studio_ui::controls::drag;
use studio_ui::controls::parts::{heading, line};
use studio_ui::controls::property::{AssetSpec, PropertyGrid, section_heading};
use studio_ui::{Icon, Palette, RichText, ScrollArea, Ui, theme};

use crate::document::folder_of;
use crate::finder::Pick;
use crate::trial::On;
use crate::{Chosen, Files, MaterialScreen, nodes, words};

/// A parameter on its way to the nodes, by its name.
#[derive(Clone, Debug)]
pub struct Dragged(pub String);

pub fn show(ui: &mut Ui, screen: &mut MaterialScreen, files: &Files<'_>) {
    ScrollArea::vertical()
        .id_salt("material parts")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            setting(ui, screen, files);
            ui.add_space(theme::space::S);
            match screen.material() {
                MaterialFile::Nodes(_) => {
                    parameters(ui, screen);
                    ui.add_space(theme::space::S);
                    ready_made(ui, screen);
                }
                MaterialFile::Instance(def) => {
                    let of = resolve_uri(folder_of(screen.path()), &def.of);
                    if ui.add(Button::new("Open Its Nodes")).clicked() {
                        screen.wanted = of;
                    }
                }
            }
            if ui.add(Button::new("Make an Instance of This")).clicked() {
                instance(screen);
            }
        });
}

/// How the material is tried. None of it is in the file.
fn setting(ui: &mut Ui, screen: &mut MaterialScreen, files: &Files<'_>) {
    let mut setting = screen.trial.setting().clone();
    let moves = screen.trial.loaded().is_some_and(|l| l.compiled.moves);
    PropertyGrid::new("Try It").show(ui, |rows| {
        let names = On::ALL.map(|(name, _)| name);
        let now = On::ALL.iter().position(|(_, on)| *on == setting.on);
        let mut values = [now.unwrap_or(0)];
        if rows
            .choice("Shown on", &mut values, &names, None)
            .value_changed()
        {
            setting.on = On::ALL[values[0]].1;
        }
        if setting.on == On::Model {
            let available: Vec<&str> = files.models.iter().map(String::as_str).collect();
            let spec = AssetSpec {
                kind: "model",
                icon: Icon::Mesh,
                available: &available,
            };
            let mut model = [setting.model.take()];
            let _ = rows.asset("Model", &mut model, spec);
            [setting.model] = model;
        }
        let mut values = [setting.night];
        if rows.toggle("Night", &mut values, None).value_changed() {
            setting.night = values[0];
        }
        if moves {
            let mut values = [setting.paused];
            if rows
                .toggle("Time stands still", &mut values, None)
                .value_changed()
            {
                setting.paused = values[0];
            }
        }
    });
    screen.trial.set(setting);
}

fn parameters(ui: &mut Ui, screen: &mut MaterialScreen) {
    let (open, add) = heading(ui, "Parameters", "New Parameter");
    if add.clicked() {
        // Without a node, because it may become a picture.
        screen.new_parameter();
    }
    if !open {
        return;
    }
    let known: Vec<(String, String, Icon)> = (screen.nodes().into_iter())
        .flat_map(|def| &def.parameters)
        .map(|parameter| {
            let (value, icon) = match &parameter.kind {
                ParameterKind::Picture(picture) => {
                    let file = picture.file.as_deref().map_or("none", words::file_name);
                    (file.to_owned(), Icon::Image)
                }
                ParameterKind::Color { value } => (words::list(&value[..3]), Icon::Material),
                kind => (words::list(kind.numbers()), Icon::Settings),
            };
            (parameter.name.clone(), value, icon)
        })
        .collect();
    if known.is_empty() {
        let weak = Palette::of(ui).text_weak;
        let text = "Levels, scripts and instances can change parameters.";
        ui.label(RichText::new(text).color(weak));
    }
    for (name, value, icon) in known {
        let on = screen.chosen == Chosen::Parameter(name.clone());
        let row = line(ui, icon, "Parameter", &name, &value, on);
        if row.clicked() {
            screen.chosen = Chosen::Parameter(name.clone());
        }
        if row.double_clicked() {
            let at = screen.canvas.place;
            screen.add(Pick::Parameter(name.clone()), at, None);
        }
        if row.drag_started() {
            drag::carry(ui, &row, vec![Dragged(name.clone())], name, Some(icon));
        }
    }
}

/// They take the place of what is there, in one step.
fn ready_made(ui: &mut Ui, screen: &mut MaterialScreen) {
    screen.starts = section_heading(ui, "Start From", screen.starts);
    for ready in READY_MADE.iter().filter(|_| screen.starts) {
        let button = ui.add(Button::new(ready.title)).on_hover_text(ready.about);
        if !button.clicked() {
            continue;
        }
        // Its pictures and sounds go into the folder of the material.
        let root = screen.libraries.pictures.root();
        let def = match ready.bring(&root.join(folder_of(screen.path()))) {
            Ok(MaterialFile::Nodes(def)) => def,
            Ok(MaterialFile::Instance(_)) => continue,
            Err(problem) => {
                screen.document.problem = Some(problem);
                continue;
            }
        };
        screen.document.edit(
            ready.title,
            nodes(|now| {
                *now = *def;
                Ok(())
            }),
        );
        screen.chosen = Chosen::Material;
        screen.canvas.show_all();
    }
}

/// A new file beside this one, which opens at once.
fn instance(screen: &mut MaterialScreen) {
    let root = screen.libraries.pictures.root().to_owned();
    let of = screen.path().to_owned();
    let stem = of.strip_suffix(&format!(".{}", crate::ENDING));
    let stem = stem.unwrap_or(&of).to_owned();
    let mut all = (2..).map(|number| format!("{stem}_{number}.{}", crate::ENDING));
    let free = all.find(|path| root.join(path).symlink_metadata().is_err());
    let made = free.map(|path| crate::create_instance(&root, &path, &of).map(|()| path));
    match made {
        Some(Ok(path)) => screen.wanted = Some(path),
        Some(Err(problem)) => screen.document.problem = Some(problem),
        None => {}
    }
}
