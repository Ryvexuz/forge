//! What is asked in a window of its own.

use std::collections::BTreeSet;

use studio_ui::controls::button::checkbox;
use studio_ui::controls::dialog::{Answer, Dialog};
use studio_ui::controls::text::TextField;
use studio_ui::{Context, Icon, Id, Palette, RichText, ScrollArea};

use crate::{Around, SequenceScreen};

pub enum Question {
    /// A time, as it was typed so far.
    GoTo(String),
    /// How far to move what is chosen.
    MoveBy(String),
    /// Who plays a new role: something in the level, something that is made
    /// from a prefab for it, or a name for what is there when the game runs.
    Role {
        name: String,
        objects: Vec<String>,
        prefabs: Vec<String>,
    },
}

impl SequenceScreen {
    pub(crate) fn ask(&mut self, ctx: &Context, around: &mut Around<'_>) {
        let Some(question) = self.question.take() else {
            return;
        };
        let clock = self.times();
        let field = Id::unique("what a cutscene asks for");
        // The field has the keyboard as soon as it is there.
        let begin = |ui: &studio_ui::Ui| {
            let asked = field.with("asked");
            if ui.data(|data| data.get_temp::<bool>(asked)).is_none() {
                ui.data_mut(|data| data.insert_temp(asked, true));
                ui.memory_mut(|memory| memory.request_focus(field));
            }
        };
        let answered = |answer: Option<Answer>| {
            if answer.is_some() {
                ctx.data_mut(|data| data.remove::<bool>(field.with("asked")));
            }
            answer
        };
        match question {
            Question::GoTo(mut text) => {
                let time = clock.read(&text);
                let answer = Dialog::new("Go to Time", &["Cancel", "Go"])
                    .main_enabled(time.is_some())
                    .show(ctx, |ui| {
                        let wrong = time.is_none().then_some("This is not a time");
                        let time = TextField::new("Time").id(field).invalid(wrong);
                        let _ = time.show(ui, &mut text);
                        ui.label(RichText::new(HOW).color(Palette::of(ui).text_weak));
                        begin(ui);
                    });
                match (answered(answer), time) {
                    (Some(Answer::Button(1)), Some(time)) => {
                        self.run = None;
                        self.go(time);
                    }
                    (Some(_), _) => {}
                    (None, _) => self.question = Some(Question::GoTo(text)),
                }
            }
            Question::MoveBy(mut text) => {
                let back = text.trim_start().starts_with('-');
                let by = clock.read(text.trim().trim_start_matches(['+', '-']));
                let by = by.map(|by| if back { -by } else { by });
                let answer = Dialog::new("Move By", &["Cancel", "Move"])
                    .main_enabled(by.is_some())
                    .show(ctx, |ui| {
                        let empty = text.trim().is_empty();
                        let wrong = (by.is_none() && !empty).then_some("This is not a time");
                        let time = TextField::new("Time").id(field).invalid(wrong);
                        let _ = time.hint("-10").show(ui, &mut text);
                        ui.label(RichText::new(HOW).color(Palette::of(ui).text_weak));
                        begin(ui);
                    });
                match (answered(answer), by) {
                    (Some(Answer::Button(1)), Some(by)) => self.nudge(by),
                    (Some(_), _) => {}
                    (None, _) => self.question = Some(Question::MoveBy(text)),
                }
            }
            Question::Role {
                mut name,
                objects,
                prefabs,
            } => {
                let picked_id = field.with("picked");
                let mut picked: BTreeSet<String> = ctx
                    .data(|data| data.get_temp(picked_id))
                    .unwrap_or_default();
                let words = name.trim().to_lowercase();
                let taken = self.film().role(name.trim()).is_some();
                let made: Vec<String> = prefabs.iter().map(|p| format!("{NEW}{p}")).collect();
                let ready = !picked.is_empty() || (!words.is_empty() && !taken);
                let answer = Dialog::new("New Role", &["Cancel", "Add Role"])
                    .main_enabled(ready)
                    .width(420.0)
                    .show(ctx, |ui| {
                        let weak = Palette::of(ui).text_weak;
                        let wrong = taken.then_some("There is already a role with this name");
                        let search = TextField::new("Name").id(field).icon(Icon::Search);
                        let hint = "Search the level, or name somebody who comes later";
                        let _ = search.hint(hint).invalid(wrong).show(ui, &mut name);
                        let fits = |object: &&String| object.to_lowercase().contains(&words);
                        let found: Vec<&String> =
                            (objects.iter().chain(&made)).filter(fits).collect();
                        if objects.is_empty() && made.is_empty() {
                            let text = "Nothing in the level can play another role.";
                            ui.label(RichText::new(text).color(weak));
                        }
                        let list = ScrollArea::vertical().max_height(240.0);
                        list.auto_shrink([false, true]).show_rows(
                            ui,
                            22.0,
                            found.len(),
                            |ui, rows| {
                                for object in &found[rows] {
                                    let mut on = [picked.contains(*object)];
                                    if checkbox(ui, object, &mut on).edit.value_changed() {
                                        match on[0] {
                                            true => picked.insert((*object).clone()),
                                            false => picked.remove(*object),
                                        };
                                    }
                                }
                            },
                        );
                        begin(ui);
                    });
                match answered(answer) {
                    Some(answer) => {
                        ctx.data_mut(|data| data.remove::<BTreeSet<String>>(picked_id));
                        if answer == Answer::Button(1) {
                            // One that is the only one of its name needs no click.
                            let same = |object: &&String| object.to_lowercase() == words;
                            let names: Vec<String> = match picked.is_empty() {
                                false => picked.into_iter().collect(),
                                true => match objects.iter().find(same) {
                                    Some(object) => vec![object.clone()],
                                    None => vec![name.trim().to_owned()],
                                },
                            };
                            let prefab = |name: &String| {
                                let prefab = name.strip_prefix(NEW)?.to_owned();
                                let is = !objects.contains(name) && prefabs.contains(&prefab);
                                is.then_some(prefab)
                            };
                            let from: Vec<String> = names.iter().filter_map(prefab).collect();
                            let names = names.into_iter().filter(|name| prefab(name).is_none());
                            self.add_roles(names.collect());
                            for prefab in from {
                                self.add_figure(&prefab);
                            }
                            self.enable(around.stage);
                        }
                    }
                    None => {
                        ctx.data_mut(|data| data.insert_temp(picked_id, picked));
                        self.question = Some(Question::Role {
                            name,
                            objects,
                            prefabs,
                        });
                    }
                }
            }
        }
    }
}

/// Before the name of a prefab that a role is made from.
const NEW: &str = "New ";

const HOW: &str = "A time code such as 1:12, frames such as 42f, or seconds such as 1.4s.";
