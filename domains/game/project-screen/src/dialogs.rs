//! Questions before files are changed, and what was deleted.

use studio_ui::controls::button::Button;
use studio_ui::controls::dialog::{Answer, Dialog};
use studio_ui::controls::text::TextField;
use studio_ui::{Align, Context, Icon, Layout, Palette, RichText, ScrollArea, Ui, theme};

use crate::librarian::{Order, Plan, Report, Task, is_in, now};
use crate::saved::{self, Saved};
use crate::sources::{ago, counted, named, size};
use crate::{Notice, OpenFile, ProjectScreen, folder_of, name_of};

/// Of the files in a dialog.
const MOST: usize = 200;

pub enum Question {
    /// Whether to do this.
    Do(Box<Plan>),
    /// What happened when files were added.
    Report(Box<Report>),
    /// The name of a new collection, or another one for something that is kept.
    Name {
        what: Naming,
        text: String,
    },
    Deleted,
    /// Whether to delete for good what has this id. The names are for people.
    GiveUp(String, String),
}

/// What gets a name.
#[derive(Clone, Debug, PartialEq)]
pub enum Naming {
    /// A collection of these files.
    Collection(Vec<String>),
    /// What is searched for now.
    Search,
    /// A saved search that has a name already.
    Again(String),
}

/// Why open files do not let others be deleted, moved or rewritten.
pub fn blocked(open: &[OpenFile], touches: &[String], deletes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for file in open {
        let name = name_of(&file.path);
        let uses = |path: &String| *path == file.path || file.uses.contains(path);
        if is_in(&file.path, deletes) {
            out.push(format!("{name} is open. Close it first"));
        } else if file.unsaved && touches.iter().any(uses) {
            out.push(format!("{name} has unsaved changes. Save it first"));
        }
    }
    out
}

fn blocks(plan: &Plan, open: &[OpenFile]) -> Vec<String> {
    if let Task::Delete(paths) = &plan.task {
        return blocked(open, &[], paths);
    }
    let moves = plan.moves.renames().iter().map(|(from, _)| from);
    let touches: Vec<String> = moves.chain(&plan.updated).cloned().collect();
    blocked(open, &touches, &[])
}

impl ProjectScreen {
    /// Do what was planned, or ask about it first if other files are affected.
    pub(crate) fn planned(&mut self, mut plan: Plan) {
        if let Task::Delete(paths) = &plan.task {
            // What an open file needs may not be saved yet.
            for file in &self.open {
                let known = plan.broken.iter().any(|(path, _)| *path == file.path);
                let lost = file.uses.iter().find(|used| is_in(used, paths));
                if let Some(lost) = lost.filter(|_| !known && !is_in(&file.path, paths)) {
                    let reason = format!("needs {}", name_of(lost));
                    plan.broken.push((file.path.clone(), reason));
                }
            }
        }
        let harmless = plan.updated.is_empty()
            && plan.broken.is_empty()
            && !matches!(plan.task, Task::Delete(_) | Task::Repair(..))
            && blocks(&plan, &self.open).is_empty();
        if harmless {
            self.carry_out(plan);
        } else {
            self.question = Some(Question::Do(Box::new(plan)));
        }
    }

    fn carry_out(&mut self, plan: Plan) {
        self.busy = true;
        self.order(Order::Go(plan.task, Some(plan.moves)));
    }

    pub(crate) fn ask(&mut self, ctx: &Context) {
        let Some(question) = self.question.take() else {
            return;
        };
        match question {
            Question::Do(plan) => {
                let blocked = blocks(&plan, &self.open);
                match ask_plan(ctx, &plan, &blocked) {
                    None => self.question = Some(Question::Do(plan)),
                    Some(Answer::Button(1)) => self.carry_out(*plan),
                    Some(_) => {}
                }
            }
            Question::Report(report) => match tell(ctx, &report) {
                None => self.question = Some(Question::Report(report)),
                Some(Answer::Button(0)) if report.added => self.undo(),
                Some(_) => {}
            },
            Question::Name { what, text } => self.ask_name(ctx, what, text),
            Question::Deleted => {
                let mut open = true;
                if let Some(act) = self.ask_deleted(ctx, &mut open) {
                    match act {
                        Way::Back(id) if !self.busy => {
                            self.busy = true;
                            self.order(Order::Go(Task::Restore(id), None));
                        }
                        Way::Back(_) => {}
                        Way::Gone(id, names) => {
                            self.question = Some(Question::GiveUp(id, names));
                            return;
                        }
                    }
                }
                if open {
                    self.question = Some(Question::Deleted);
                }
            }
            Question::GiveUp(id, names) => {
                let title = format!("Delete {names} forever?");
                let answer = Dialog::new(&title, &["Keep", "Delete Forever"])
                    .show(ctx, |ui| drop(ui.label("This cannot be undone.")));
                match answer {
                    None => self.question = Some(Question::GiveUp(id, names)),
                    Some(answer) => {
                        if answer == Answer::Button(1) && !self.busy {
                            self.busy = true;
                            self.order(Order::GiveUp(id));
                        }
                        self.question = Some(Question::Deleted);
                    }
                }
            }
        }
    }

    fn ask_name(&mut self, ctx: &Context, what: Naming, mut text: String) {
        let Some(project) = self.project.clone() else {
            return;
        };
        let (title, button, note) = match &what {
            Naming::Collection(paths) => (
                "New Collection",
                "Collect",
                match paths.len() {
                    1 => format!("With {}, wherever it is.", name_of(&paths[0])),
                    many => format!("With these {many}, wherever they are."),
                },
            ),
            Naming::Search => (
                "Save This Search",
                "Save",
                "It finds its files again each time.".to_owned(),
            ),
            Naming::Again(_) => ("Rename Search", "Rename", String::new()),
        };
        let names = &project.searches;
        let problem = saved::check(text.trim(), |name| match &what {
            // More files for one that is there are welcome.
            Naming::Collection(_) => false,
            Naming::Search => names.iter().any(|it| it.name == name),
            Naming::Again(old) => old != name && names.iter().any(|it| it.name == name),
        })
        .err();
        // Nobody needs to hear that before typing.
        let shown = problem.as_deref().filter(|_| !text.is_empty());
        let answer = Dialog::new(title, &["Cancel", button])
            .width(360.0)
            .show(ctx, |ui| {
                if !note.is_empty() {
                    ui.label(&note);
                    ui.add_space(theme::space::S);
                }
                let _ = TextField::new("Name")
                    .hint("Name")
                    .width(ui.available_width())
                    .invalid(shown)
                    .show(ui, &mut text);
            });
        match answer {
            None => self.question = Some(Question::Name { what, text }),
            Some(Answer::Button(1)) if problem.is_none() && !self.busy => {
                let name = text.trim().to_owned();
                self.give_name(&project.searches, what, name);
            }
            Some(Answer::Button(1)) => self.question = Some(Question::Name { what, text }),
            Some(_) => {}
        }
    }

    fn give_name(&mut self, searches: &[Saved], what: Naming, name: String) {
        let mut list = searches.to_vec();
        let task = match what {
            Naming::Collection(paths) => Task::Label {
                paths,
                label: name,
                on: true,
            },
            Naming::Search => {
                let said = format!("Saved the search {name}");
                let wanted = self.wanted.clone();
                list.push(Saved { name, wanted });
                Task::Save(list, said)
            }
            Naming::Again(old) => {
                let said = format!("Renamed the search {old} to {name}");
                for saved in &mut list {
                    if saved.name == old {
                        saved.name.clone_from(&name);
                    }
                }
                Task::Save(list, said)
            }
        };
        self.busy = true;
        self.order(Order::Go(task, None));
    }

    fn ask_deleted(&self, ctx: &Context, open: &mut bool) -> Option<Way> {
        let project = self.project.as_ref()?;
        let mut way = None;
        let answer = Dialog::new("Deleted Files", &["Close"])
            .width(520.0)
            .show(ctx, |ui| {
                if project.deleted.is_empty() {
                    ui.label("Nothing is deleted.");
                    return;
                }
                ui.label("They take space on the disk until you delete them forever.");
                ui.add_space(theme::space::M);
                let weak = Palette::of(ui).text_weak;
                let now = now();
                ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                    for removed in &project.deleted {
                        let folders = removed.folders.iter();
                        let paths = folders.chain(removed.files.iter().map(|(path, _)| path));
                        let mut tops: Vec<String> = Vec::new();
                        for path in paths.take(1000) {
                            if !is_in(path, &tops) {
                                tops.push(path.clone());
                            }
                        }
                        let names = named(&tops);
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let forever = format!("Delete {names} forever");
                                let forever = Button::icon_only(Icon::Trash, &forever);
                                if ui.add(forever).clicked() {
                                    way = Some(Way::Gone(removed.id.clone(), names.clone()));
                                }
                                let back = format!("Restore {names}");
                                if ui.add(Button::icon_only(Icon::Undo, &back)).clicked() {
                                    way = Some(Way::Back(removed.id.clone()));
                                }
                                let about = format!(
                                    "{}, {}, {}",
                                    counted(removed.files.len(), "file", "files"),
                                    size(removed.bytes()),
                                    ago(now, removed.time)
                                );
                                ui.label(RichText::new(about).color(weak));
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    let first = tops.first().map_or("", |path| path);
                                    let label = studio_ui::egui::Label::new(&names).truncate();
                                    ui.add(label).on_hover_text(first);
                                });
                            });
                        });
                    }
                });
            });
        *open = answer.is_none();
        way
    }
}

/// Where something that was deleted goes.
enum Way {
    Back(String),
    Gone(String, String),
}

fn ask_plan(ctx: &Context, plan: &Plan, blocked: &[String]) -> Option<Answer> {
    let (title, main) = match &plan.task {
        Task::Delete(paths) => (format!("Delete {}?", named(paths)), "Delete"),
        Task::Repair(missing, found) => (
            format!("Use {} instead of {}?", name_of(found), name_of(missing)),
            "Use It",
        ),
        Task::Move(moves) => {
            let from: Vec<String> = moves.iter().map(|(from, _)| from.clone()).collect();
            match moves.as_slice() {
                [(from, to)] if folder_of(from) == folder_of(to) => (
                    format!("Rename {} to {}?", name_of(from), name_of(to)),
                    "Rename",
                ),
                _ => {
                    let folder = moves.first().map_or("", |(_, to)| folder_of(to));
                    let folder = match folder {
                        "" => "the project folder",
                        folder => folder,
                    };
                    (format!("Move {} to {folder}?", named(&from)), "Move")
                }
            }
        }
        Task::Again(paths) => (format!("Bring in {} again?", named(paths)), "Bring In"),
        _ => ("Change these files?".to_owned(), "Change"),
    };
    Dialog::new(&title, &["Cancel", main])
        .main_enabled(blocked.is_empty())
        .width(460.0)
        .show(ctx, |ui| {
            let p = Palette::of(ui);
            let deletes = matches!(plan.task, Task::Delete(_));
            if deletes {
                let files = counted(plan.files, "file", "files");
                ui.label(format!(
                    "{files}, {}. You can bring them back from Deleted Files.",
                    size(plan.bytes)
                ));
            }
            for reason in blocked {
                ui.label(RichText::new(reason).color(p.error));
            }
            if !plan.updated.is_empty() {
                let text = match plan.updated.len() {
                    1 => "This file refers to it and will be changed:".to_owned(),
                    many => format!("{many} files refer to it and will be changed:"),
                };
                ui.add_space(theme::space::S);
                ui.label(text);
                list(
                    ui,
                    "changed",
                    plan.updated.iter().map(|path| (path.as_str(), "")),
                );
            }
            if !plan.broken.is_empty() {
                let files = plan.broken.len();
                let again = matches!(plan.task, Task::Again(_));
                let text = match (deletes, files) {
                    _ if again => "These stay as they are:".to_owned(),
                    (true, 1) => "1 file still needs this:".to_owned(),
                    (true, many) => format!("{many} times something still needs this:"),
                    (false, 1) => "This file cannot be changed and will miss it:".to_owned(),
                    (false, many) => format!("{many} files cannot be changed and will miss it:"),
                };
                ui.add_space(theme::space::S);
                ui.label(RichText::new(text).color(p.warning));
                let broken = plan.broken.iter();
                let broken = broken.map(|(path, reason)| (path.as_str(), reason.as_str()));
                list(ui, "broken", broken);
            }
        })
}

/// Everything about new files that people may not expect.
fn tell(ctx: &Context, report: &Report) -> Option<Answer> {
    let buttons: &[&str] = match report.added {
        true => &["Take It Back", "Fine"],
        false => &["Fine"],
    };
    Dialog::new(&report.title, buttons)
        .width(480.0)
        .show(ctx, |ui| {
            let p = Palette::of(ui);
            let about = &report.about;
            let lists = [
                (
                    &about.skipped,
                    "These cannot be added:",
                    Some(p.error),
                    false,
                ),
                (
                    &about.damaged,
                    "Something is wrong with these:",
                    Some(p.warning),
                    false,
                ),
                (
                    &report.notes,
                    "These are not quite as they were:",
                    None,
                    false,
                ),
                (
                    &about.missing,
                    "These need something that is not there:",
                    Some(p.warning),
                    false,
                ),
                (
                    &about.renamed,
                    "The names of these were taken, so they have new ones:",
                    None,
                    true,
                ),
                (
                    &about.brought,
                    "These came along, because others need them:",
                    None,
                    true,
                ),
                (
                    &about.same,
                    "These were in the project already:",
                    None,
                    true,
                ),
            ];
            for (at, (files, text, color, second_first)) in lists.into_iter().enumerate() {
                if files.is_empty() {
                    continue;
                }
                ui.add_space(theme::space::S);
                let text = RichText::new(text);
                ui.label(match color {
                    Some(color) => text.color(color),
                    None => text,
                });
                let files = files.iter().map(|(a, b)| match second_first {
                    true => (b.as_str(), name_of(a)),
                    false => (a.as_str(), b.as_str()),
                });
                list(ui, &format!("added {at}"), files);
            }
        })
}

fn list<'a>(ui: &mut Ui, id: &str, files: impl ExactSizeIterator<Item = (&'a str, &'a str)>) {
    let weak = Palette::of(ui).text_weak;
    let more = files.len().saturating_sub(MOST);
    ScrollArea::vertical()
        .id_salt(id)
        .max_height(140.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for (path, reason) in files.take(MOST) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(path);
                    if !reason.is_empty() {
                        ui.label(RichText::new(reason).color(weak));
                    }
                });
            }
            if more > 0 {
                ui.label(RichText::new(format!("and {more} more")).color(weak));
            }
        });
}

impl Notice {
    pub fn text(&self) -> &str {
        match self {
            Self::Done(text) | Self::Told(text) | Self::Failed(text) => text,
        }
    }
}
