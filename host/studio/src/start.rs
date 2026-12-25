//! The page that Studio begins with: recent levels and new projects.

use std::path::{Path, PathBuf};

use studio_ui::controls::button::Button;
use studio_ui::controls::card::{self, Card};
use studio_ui::theme::{self, space};
use studio_ui::{
    Align, CentralPanel, Frame, Icon, Layout, Palette, RichText, ScrollArea, Ui, vec2,
};

use crate::settings::Settings;
use crate::template::{Template, project_of};

pub enum Pick {
    Open(PathBuf),
    /// Choose a level with a dialog.
    Browse,
    New(Template),
    /// Take it off the list. The file stays.
    Forget(PathBuf),
}

const WIDTH: f32 = 860.0;
const COLUMN: f32 = 400.0;

pub fn show(ui: &mut Ui, settings: &Settings) -> Option<Pick> {
    let p = Palette::of(ui);
    let mut pick = None;
    let frame = Frame::new().fill(p.window).inner_margin(space::XL);
    CentralPanel::default().frame(frame).show(ui, |ui| {
        ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| pick = page(ui, settings));
    });
    pick
}

fn page(ui: &mut Ui, settings: &Settings) -> Option<Pick> {
    let mut pick = None;
    let width = ui.available_width();
    let height = ui.available_height();
    ui.add_space((height * 0.12).min(90.0));
    let side = ((width - WIDTH) / 2.0).max(0.0);
    ui.horizontal(|ui| {
        ui.add_space(side);
        ui.vertical(|ui| {
            ui.set_width(WIDTH.min(width));
            ui.label(RichText::new("Studio").size(28.0).family(theme::semibold()));
            ui.add_space(space::XL);
            // One below the other when the window is narrow.
            let wide = width >= 2.0 * COLUMN + space::XL;
            let direction = if wide {
                Layout::left_to_right(Align::Min)
            } else {
                Layout::top_down(Align::Min)
            };
            ui.with_layout(direction, |ui| {
                let column = if wide { COLUMN } else { width };
                ui.allocate_ui_with_layout(vec2(column, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(column);
                    pick = pick.take().or(recent(ui, settings));
                });
                ui.add_space(space::XL);
                ui.allocate_ui_with_layout(vec2(column, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(column);
                    pick = pick.take().or(new(ui));
                });
            });
        });
    });
    pick
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(theme::heading()));
    ui.add_space(space::S);
}

fn recent(ui: &mut Ui, settings: &Settings) -> Option<Pick> {
    heading(ui, "Open");
    ui.spacing_mut().item_spacing = vec2(space::S, space::S);
    let mut pick = None;
    let open = Card::new(Icon::Folder, "Open Level…", "Choose a file");
    if ui.add(open).clicked() {
        pick = Some(Pick::Browse);
    }
    for (at, level) in settings.recent.iter().enumerate() {
        let (name, folder) = names(level);
        ui.push_id(("recent", at), |ui| {
            let row = vec2(ui.available_width(), card::HEIGHT);
            ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                let remove = format!("Take {name} off the list");
                if ui.add(Button::icon_only(Icon::Close, &remove)).clicked() {
                    pick = Some(Pick::Forget(level.clone()));
                }
                let card = Card::new(Icon::Grid, &name, &folder);
                if ui.add(card).on_hover_text(&folder).clicked() {
                    pick = Some(Pick::Open(level.clone()));
                }
            });
        });
    }
    pick
}

fn new(ui: &mut Ui) -> Option<Pick> {
    heading(ui, "New Project");
    ui.spacing_mut().item_spacing = vec2(space::S, space::S);
    let mut pick = None;
    for template in Template::ALL {
        let icon = match template {
            Template::FirstLevel => Icon::Plus,
            Template::KeyAndDoor => Icon::Play,
        };
        if ui
            .add(Card::new(icon, template.name(), template.about()))
            .clicked()
        {
            pick = Some(Pick::New(template));
        }
    }
    pick
}

/// The project and the level, and the folder of the project.
fn names(level: &Path) -> (String, String) {
    let project = project_of(level);
    let text = |part: Option<&std::ffi::OsStr>| {
        part.map_or_else(String::new, |part| part.to_string_lossy().into_owned())
    };
    let name = text(level.file_stem());
    let name = match text(project.file_name()) {
        project if project.is_empty() => name,
        project => format!("{project} – {name}"),
    };
    (name, project.display().to_string())
}
