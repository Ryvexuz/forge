//! What is known about the selected files, or about the whole project when none is.

use std::collections::BTreeMap;
use std::sync::Arc;

use asset_db::catalog::{Entry, Fact};
use studio_ui::controls::button::{Button, ButtonKind, checkbox};
use studio_ui::controls::grid::Picture;
use studio_ui::controls::text::TextField;
use studio_ui::egui::WidgetInfo;
use studio_ui::{
    Color32, Icon, Key, Palette, Rect, RichText, ScrollArea, Sense, Ui, accesskit, pos2, theme,
    vec2,
};

use crate::kinds::FileKind;
use crate::librarian::{Project, Show};
use crate::sources::{ago, count, counted, size};
use crate::{folder_of, name_of};

/// Of long lists. There is a button for the rest.
const MOST: usize = 50;
/// Labels to tick. Others are typed.
const LABELS: usize = 30;

/// What the person did in the details.
pub enum Act {
    Go(String),
    Find(Show),
    /// Everything that needs a file.
    Users(String),
    Repair(String, String),
    Label(String, bool),
    /// Files from elsewhere once more.
    Again(Vec<String>),
}

/// Worked out once, whenever something else is selected.
pub struct About {
    pub paths: Vec<String>,
    /// Without those in selected folders.
    pub files: Vec<String>,
    pub entry: Option<Arc<Entry>>,
    inside: usize,
    bytes: u64,
    /// With whether they are there.
    uses: Vec<(String, bool)>,
    used_by: Vec<String>,
    users: usize,
    labels: BTreeMap<String, usize>,
}

impl About {
    pub fn new(project: &Project, paths: Vec<String>) -> Self {
        let catalog = &project.catalog;
        let (mut files, mut inside, mut bytes) = (Vec::new(), 0, 0);
        let mut labels = BTreeMap::new();
        for path in &paths {
            if let Some(entry) = catalog.get(path) {
                bytes += entry.bytes;
                files.push(path.clone());
                for label in catalog.labels_of(path) {
                    *labels.entry(label.to_owned()).or_default() += 1;
                }
            } else {
                let below = catalog.inside(path);
                inside += below.len();
                bytes += below.iter().map(|entry| entry.bytes).sum::<u64>();
            }
        }
        let one = (paths.len() == 1).then(|| paths[0].as_str());
        let entry = one.and_then(|path| catalog.get(path)).cloned();
        let uses = entry.iter().flat_map(|entry| &entry.uses);
        let uses = uses.map(|path| (path.clone(), catalog.get(path).is_some()));
        let users = one.map(|path| catalog.used_by(path)).unwrap_or_default();
        Self {
            uses: uses.collect(),
            users: users.len(),
            used_by: (users.iter().take(MOST))
                .map(|entry| entry.path.clone())
                .collect(),
            paths,
            files,
            entry,
            inside,
            bytes,
            labels,
        }
    }
}

fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(theme::space::M);
    ui.label(RichText::new(text).font(theme::body_medium()));
}

fn weak(ui: &mut Ui, text: impl Into<String>) {
    let color = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(color));
}

/// The path of a file, to go there.
fn link(ui: &mut Ui, icon: Icon, path: &str) -> bool {
    let button = Button::new(path).icon(icon).kind(ButtonKind::Flat);
    ui.add(button.hint("Go to this file")).clicked()
}

pub fn show(
    ui: &mut Ui,
    project: &Project,
    about: &About,
    picture: Option<Picture>,
    new_label: &mut String,
    wrong: &BTreeMap<String, String>,
    now: u64,
) -> Option<Act> {
    let mut act = None;
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = theme::space::XS;
        if about.paths.is_empty() {
            overview(ui, project, &mut act);
            return;
        }
        if let Some(picture) = picture {
            large(ui, about, picture);
        }
        let title = match about.paths.as_slice() {
            [one] => name_of(one).to_owned(),
            many => format!("{} selected", counted(many.len(), "item", "items")),
        };
        ui.label(RichText::new(title).font(theme::heading()));
        match &about.entry {
            Some(entry) => {
                let wrong = wrong.get(&entry.path).map(String::as_str);
                facts(ui, entry, wrong, now);
                origin(ui, project, entry, now, &mut act);
            }
            None => {
                let files = about.files.len() + about.inside;
                let text = counted(files, "file", "files");
                weak(ui, format!("{text}, {}", size(about.bytes)));
            }
        }
        if !about.files.is_empty() {
            labels(ui, project, about, new_label, &mut act);
        }
        if about.entry.is_some() {
            needs(ui, about, &mut act);
        }
    });
    act
}

fn large(ui: &mut Ui, about: &About, picture: Picture) {
    let Picture::Ready(texture, real) = picture else {
        return;
    };
    let most = vec2(ui.available_width(), 160.0);
    let shown = real * (most.x / real.x).min(most.y / real.y).min(1.0);
    let (rect, response) = ui.allocate_exact_size(vec2(most.x, shown.y), Sense::hover());
    let name = name_of(&about.paths[0]);
    response.widget_info(|| {
        WidgetInfo::labeled(accesskit::Role::Image, true, format!("Picture of {name}"))
    });
    let place = Rect::from_center_size(rect.center(), shown);
    let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    ui.painter().image(texture, place, all, Color32::WHITE);
}

fn facts(ui: &mut Ui, entry: &Entry, wrong: Option<&str>, now: u64) {
    let folder = folder_of(&entry.path);
    if !folder.is_empty() {
        weak(ui, folder);
    }
    if let Some(problem) = &entry.problem {
        let color = Palette::of(ui).error;
        ui.label(RichText::new(format!("Cannot be read: {problem}")).color(color));
    }
    if let Some(wrong) = wrong {
        let color = Palette::of(ui).error;
        ui.label(RichText::new(wrong).color(color));
    }
    let mut fact = |name: &str, value: String| {
        ui.horizontal(|ui| {
            let mut name = name.replace('_', " ");
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            weak(ui, format!("{name}:"));
            ui.label(value);
        });
    };
    fact("Kind", FileKind::of(&entry.path).name().to_owned());
    fact("Size", size(entry.bytes));
    fact("Changed", ago(now, entry.modified));
    for (name, value) in &entry.facts {
        let value = match value {
            Fact::Text(text) => text.clone(),
            Fact::Number(n) if n.fract() == 0.0 && (0.0..1e15).contains(n) => count(*n as usize),
            Fact::Number(n) => format!("{}", (n * 100.0).round() / 100.0),
        };
        fact(name, value);
    }
}

/// Where it came from, and whether it is different there now.
fn origin(ui: &mut Ui, project: &Project, entry: &Entry, now: u64, act: &mut Option<Act>) {
    let Some(origin) = project.catalog.origin_of(&entry.path) else {
        return;
    };
    let from = origin.path.display().to_string();
    let name = origin.path.file_name().unwrap_or_default();
    ui.horizontal(|ui| {
        weak(ui, "Came from:");
        let name = studio_ui::egui::Label::new(name.to_string_lossy()).truncate();
        ui.add(name).on_hover_text(&from);
    });
    if project
        .catalog
        .outdated()
        .binary_search(&entry.path)
        .is_ok()
    {
        let color = Palette::of(ui).warning;
        let text = "The original has changed since then";
        ui.label(RichText::new(text).color(color));
        let hint = format!("Put what is in {from} now in the place of this file");
        let button = Button::new("Bring In Again").icon(Icon::Reset);
        if ui.add(button.hint(&hint)).clicked() {
            *act = Some(Act::Again(vec![entry.path.clone()]));
        }
    } else {
        weak(ui, format!("Saved there {}", ago(now, origin.modified)));
    }
}

fn labels(
    ui: &mut Ui,
    project: &Project,
    about: &About,
    new_label: &mut String,
    act: &mut Option<Act>,
) {
    heading(ui, "Labels");
    // Those of the selection first, so that none of them is ever left out.
    let own = about.labels.keys().map(String::as_str);
    let others = project.labels.iter().map(|(name, _)| name.as_str());
    let others = others.filter(|name| !about.labels.contains_key(*name));
    ui.horizontal_wrapped(|ui| {
        for name in own.chain(others).take(LABELS.max(about.labels.len())) {
            let with = about.labels.get(name).copied().unwrap_or(0);
            // All, some or none of the files.
            let mut on = [with > 0, with == about.files.len()];
            if checkbox(ui, name, &mut on).edit.committed {
                *act = Some(Act::Label(name.to_owned(), on[0]));
            }
        }
    });
    let field = TextField::new("New label")
        .hint("New label")
        .icon(Icon::Plus);
    let done = field.show(ui, new_label);
    let enter = ui.input(|input| input.key_pressed(Key::Enter));
    if done.response.lost_focus() && enter && !new_label.trim().is_empty() {
        *act = Some(Act::Label(new_label.trim().to_owned(), true));
        new_label.clear();
        done.response.request_focus();
    }
}

fn needs(ui: &mut Ui, about: &About, act: &mut Option<Act>) {
    let p = Palette::of(ui);
    if !about.uses.is_empty() {
        heading(ui, &format!("Uses ({})", count(about.uses.len())));
        for (path, there) in about.uses.iter().take(MOST) {
            if *there {
                if link(ui, FileKind::of(path).icon(), path) {
                    *act = Some(Act::Go(path.clone()));
                }
            } else {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(
                        studio_ui::Vec2::splat(theme::size::ICON),
                        Sense::hover(),
                    );
                    Icon::Warning.paint(ui.painter(), rect, p.warning);
                    ui.label(RichText::new(format!("{path} is missing")).color(p.warning));
                });
            }
        }
        if about.uses.len() > MOST {
            weak(ui, format!("and {} more", count(about.uses.len() - MOST)));
        }
    }
    heading(ui, &format!("Used by ({})", count(about.users)));
    if about.users == 0 {
        weak(ui, "Nothing that is known needs it");
    }
    for path in &about.used_by {
        if link(ui, FileKind::of(path).icon(), path) {
            *act = Some(Act::Go(path.clone()));
        }
    }
    if about.users > about.used_by.len() {
        let text = format!("Show all {}", count(about.users));
        if ui.add(Button::new(&text).icon(Icon::Search)).clicked() {
            *act = Some(Act::Users(about.paths[0].clone()));
        }
    }
}

fn overview(ui: &mut Ui, project: &Project, act: &mut Option<Act>) {
    let p = Palette::of(ui);
    let catalog = &project.catalog;
    ui.label(RichText::new("Project").font(theme::heading()));
    let files = counted(catalog.entries().len(), "file", "files");
    let folders = counted(catalog.folders_inside("").len(), "folder", "folders");
    weak(ui, format!("{files} in {folders}"));

    heading(ui, "Unused files");
    if project.unused == 0 {
        weak(ui, "Every file is used by another one");
    } else {
        let text = format!(
            "Show {}",
            counted(project.unused, "unused file", "unused files")
        );
        if ui.add(Button::new(&text).icon(Icon::Search)).clicked() {
            *act = Some(Act::Find(Show::Unused));
        }
    }

    let outdated = catalog.outdated();
    if !outdated.is_empty() {
        let count_of = count(outdated.len());
        heading(ui, &format!("Changed outside of the project ({count_of})"));
        for path in outdated.iter().take(MOST) {
            if link(ui, FileKind::of(path).icon(), path) {
                *act = Some(Act::Go(path.clone()));
            }
        }
        if outdated.len() > MOST {
            weak(ui, format!("and {} more", count(outdated.len() - MOST)));
        }
        let button = Button::new("Bring Them In Again").icon(Icon::Reset);
        if ui.add(button).clicked() {
            *act = Some(Act::Again(outdated.to_vec()));
        }
    }

    let missing = &project.missing;
    heading(ui, &format!("Missing files ({})", count(missing.len())));
    if missing.is_empty() {
        weak(ui, "Everything that is needed is there");
    } else {
        let show = Button::new("Show files that need them").icon(Icon::Search);
        if ui.add(show).clicked() {
            *act = Some(Act::Find(Show::Incomplete));
        }
    }
    for lost in missing.iter().take(MOST) {
        ui.add_space(theme::space::S);
        ui.label(RichText::new(&lost.path).color(p.warning));
        for user in lost.used_by.iter().take(3) {
            if link(ui, FileKind::of(user).icon(), user) {
                *act = Some(Act::Go(user.clone()));
            }
        }
        if lost.used_by.len() > 3 {
            weak(
                ui,
                format!("and {} more need it", count(lost.used_by.len() - 3)),
            );
        }
        for found in lost.maybe.iter().take(3) {
            let text = format!("Use {found}");
            let hint = "Everything that needs the missing file will use this one";
            if ui
                .add(Button::new(&text).icon(Icon::Link).hint(hint))
                .clicked()
            {
                *act = Some(Act::Repair(lost.path.clone(), found.clone()));
            }
        }
    }
    if missing.len() > MOST {
        weak(ui, format!("and {} more", count(missing.len() - MOST)));
    }

    let skipped = catalog.skipped();
    if !skipped.is_empty() {
        heading(ui, &format!("Not listed ({})", count(skipped.len())));
        for (path, reason) in skipped.iter().take(MOST) {
            weak(ui, format!("{path}: {reason}"));
        }
    }
}
