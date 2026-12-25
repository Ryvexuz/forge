//! The list of the emitters of an effect.

use studio_ui::controls::button::Button;
use studio_ui::controls::parts::{heading, line};
use studio_ui::egui::Popup;
use studio_ui::{Icon, ScrollArea, Ui};
use vfx::{EmitterDef, READY_MADE};

use crate::document::Document;
use crate::trial::Trial;
use crate::{Chosen, free_name};

/// `true` if the keyboard is on an emitter.
pub fn show(ui: &mut Ui, document: &mut Document, trial: &mut Trial, chosen: &mut Chosen) -> bool {
    let mut listens = false;
    let effect = document.now().clone();
    ui.spacing_mut().item_spacing.y = 1.0;
    ScrollArea::vertical()
        .id_salt("effect outline")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let on = *chosen == Chosen::Effect;
            if line(ui, Icon::Settings, "Effect", "Settings", "", on).clicked() {
                *chosen = Chosen::Effect;
            }
            let (open, button) = heading(ui, "Emitters", "Add Emitter");
            for emitter in effect.emitters.iter().filter(|_| open) {
                listens |= show_emitter(ui, trial, chosen, emitter);
            }
            let mut wanted = None;
            Popup::menu(&button)
                .accessible_name("Add Emitter")
                .show(|ui| {
                    if ui.add(Button::new("Soft Puffs")).clicked() {
                        wanted = Some(vec![EmitterDef::new("puffs")]);
                    }
                    for ready in READY_MADE {
                        if ui
                            .add(Button::new(&format!("All of {}", ready.name)))
                            .clicked()
                        {
                            // Its pictures go into the folder of the effect.
                            match ready.bring(document.folder()) {
                                Ok(def) => wanted = Some(def.emitters),
                                Err(problem) => document.problem = Some(problem),
                            }
                            ui.close();
                        }
                    }
                    if wanted.is_some() {
                        ui.close();
                    }
                });
            if let Some(new) = wanted {
                add(document, chosen, new);
            }
        });
    listens
}

fn show_emitter(ui: &mut Ui, trial: &mut Trial, chosen: &mut Chosen, emitter: &EmitterDef) -> bool {
    let name = &emitter.name;
    let tail = match (&emitter.after, emitter.looping) {
        (Some(after), _) => format!("after {}", after.emitter),
        (None, true) => String::new(),
        (None, false) => "once".to_owned(),
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let hidden = trial.hidden.contains(name);
        let (icon, what) = if hidden {
            (Icon::Hidden, format!("Show {name}"))
        } else {
            (Icon::Visible, format!("Hide {name}"))
        };
        if ui.add(Button::icon_only(icon, &what)).clicked() && !trial.hidden.remove(name) {
            trial.hidden.insert(name.clone());
        }
        let on = *chosen == Chosen::Emitter(name.clone());
        let response = line(ui, Icon::Sparks, "Emitter", name, &tail, on);
        if response.clicked() {
            response.request_focus();
            *chosen = Chosen::Emitter(name.clone());
        }
        response.has_focus()
    })
    .inner
}

/// Puts emitters into the effect that belong together.
fn add(document: &mut Document, chosen: &mut Chosen, new: Vec<EmitterDef>) {
    let mut first = None;
    let done = document.edit("Add Emitter", |effect| {
        let mut names = Vec::new();
        for emitter in new {
            let name = free_name(effect, &emitter.name);
            names.push((emitter.name.clone(), name.clone()));
            first.get_or_insert(name.clone());
            effect.emitters.push(EmitterDef { name, ..emitter });
        }
        // They come after each other, not after others that had the name first.
        let start = effect.emitters.len() - names.len();
        for emitter in &mut effect.emitters[start..] {
            if let Some(after) = &mut emitter.after
                && let Some((_, now)) = names.iter().find(|(was, _)| *was == after.emitter)
            {
                after.emitter.clone_from(now);
            }
        }
        Ok(())
    });
    if let Some(name) = first.filter(|_| done) {
        *chosen = Chosen::Emitter(name);
    }
}
