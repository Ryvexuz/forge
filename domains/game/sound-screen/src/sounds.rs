//! The sounds of an event: a tree of groups and files, and a picture of the
//! chosen file.

use game_audio::{ContainerNode, LoopRegion};
use game_runtime::world::SoundBank;
use live_link::level_document::AssetKind;
use studio_ui::controls::button::Button;
use studio_ui::controls::menu::{MenuEntry, context_menu};
use studio_ui::controls::property::AssetDrag;
use studio_ui::controls::search::{Entry, SearchList};
use studio_ui::controls::tree::{Tree, TreeChange, TreeState};
use studio_ui::egui::{Popup, PopupCloseBehavior, StrokeKind, WidgetInfo};
use studio_ui::{
    Align2, CommandSet, CursorIcon, Icon, Id, Palette, Rect, RichText, Sense, Stroke, Ui,
    accesskit, pos2, theme, vec2,
};

use crate::document::Document;
use crate::library::{Library, Sound, Sounds};
use crate::nodes::{self, Group, Key, ROOT};
use crate::strip::{self, Strip};
use crate::trial::{Trial, folder};

/// What the views in the middle need.
pub struct Shown<'a> {
    pub document: &'a mut Document,
    pub library: &'a mut Library,
    pub trial: &'a mut Trial,
    pub sounds: Sounds<'a>,
}

impl Shown<'_> {
    /// The sound that the bank writes this way, once it is read.
    pub fn sound(&mut self, ui: &Ui, written: &str) -> Option<Result<Sound, String>> {
        let path = self.sounds.place(folder(self.document.path()), written);
        self.library.get(ui.ctx(), &path)
    }
}

#[derive(Default)]
pub struct SoundsView {
    state: TreeState<Key>,
    shown: nodes::Shown,
    /// The event and the revision that `shown` was made from.
    made: Option<(String, u64)>,
    /// Counts what the tree has shown, so that it notices another event.
    count: u64,
    query: String,
    strip: Strip,
    /// The file in the picture.
    pictured: String,
    /// The keyboard is on the tree.
    pub focused: bool,
}

const MENU: [MenuEntry; 7] = [
    MenuEntry::Command("listen"),
    MenuEntry::Separator,
    MenuEntry::Command("group"),
    MenuEntry::Command("make_default"),
    MenuEntry::Command("duplicate"),
    MenuEntry::Separator,
    MenuEntry::Command("delete"),
];

/// Changes the tree of an event.
fn change(
    document: &mut Document,
    label: &str,
    event: &str,
    change: impl FnOnce(&mut ContainerNode) -> Result<(), String>,
) -> bool {
    document.edit(label, |bank: &mut SoundBank| match bank.event_mut(event) {
        Some(event) => change(&mut event.root),
        None => Ok(()),
    })
}

impl SoundsView {
    pub fn selected(&self) -> Vec<Key> {
        self.state.selected().collect()
    }

    pub fn command(&mut self, id: &str, document: &mut Document, event: &str) {
        let keys = self.selected();
        match id {
            "group" => {
                change(document, "Group", event, |root| {
                    let Some((&first, rest)) = keys.split_first() else {
                        nodes::wrap(root, ROOT, Group::Random);
                        return Ok(());
                    };
                    nodes::wrap(root, first, Group::Random);
                    // Those that are beside the first one go in with it.
                    let beside = |key: &&Key| **key >> 7 == first >> 7 && first != ROOT;
                    let others: Vec<Key> = rest.iter().filter(beside).copied().collect();
                    nodes::shift(root, &others, first, None)
                });
            }
            "make_default" => {
                if let [key] = keys[..] {
                    change(document, "Make Default", event, |root| {
                        nodes::make_default(root, key);
                        Ok(())
                    });
                }
            }
            "duplicate" => {
                change(document, "Duplicate", event, |root| {
                    // From the end, so that places before stay as they are.
                    for &key in keys.iter().rev() {
                        nodes::duplicate(root, key);
                    }
                    Ok(())
                });
            }
            "delete" => {
                change(document, "Delete Sound", event, |root| {
                    nodes::remove(root, &keys)
                });
            }
            _ => {}
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        shown: &mut Shown<'_>,
        commands: &mut CommandSet,
        name: &str,
    ) -> Option<&'static str> {
        let made = (name.to_owned(), shown.document.revision());
        let event = shown.document.now().event(name)?;
        let root = event.root.clone();
        let looped = event.loop_region;
        if self.made.as_ref() != Some(&made) {
            let another = self.made.as_ref().is_none_or(|(old, _)| old != name);
            self.count += 1;
            self.shown = nodes::Shown::new(self.count, &root);
            for key in self.shown.groups() {
                self.state.set_expanded(key, true);
            }
            if another {
                self.state.clear_selection();
                self.state.select(&self.shown, ROOT);
            }
            self.made = Some(made);
        }
        let path = self.toolbar(ui, shown, name);
        if let Some(path) = path {
            self.add(shown.document, name, &root, vec![path]);
        }

        let kind = AssetKind::Sound.as_str();
        let accept = |carried: &studio_ui::controls::drag::Carried, _: Option<Key>| {
            let files = carried.items::<AssetDrag>();
            files.is_some_and(|files| files.iter().all(|file| file.kind == kind))
        };
        let height = (ui.available_height() * 0.5).max(80.0);
        let out = Tree::new("Sounds")
            .height(height)
            .double_click_opens()
            .accept(&accept)
            .show(ui, &mut self.state, &self.shown);
        self.focused = out.response.has_focus();
        if let Some(command) = commands.get_mut("make_default") {
            command.enabled = match self.selected()[..] {
                [key] => nodes::is_case(&root, key),
                _ => false,
            };
        }
        let mut picked = context_menu(&out.response, commands, &MENU);
        if out.activated.is_some() {
            picked = Some("listen");
        }
        match out.change {
            Some(TreeChange::Move {
                keys,
                parent,
                before,
            }) => {
                change(shown.document, "Move Sound", name, |root| {
                    nodes::shift(root, &keys, parent.unwrap_or(ROOT), before)
                });
                self.state.clear_selection();
            }
            Some(TreeChange::Delete { keys }) => {
                change(shown.document, "Delete Sound", name, |root| {
                    nodes::remove(root, &keys)
                });
                self.state.clear_selection();
            }
            Some(TreeChange::Rename { .. }) | None => {}
        }
        if let Some(dropped) = out.dropped
            && let Some(files) = dropped.carried.items::<AssetDrag>()
        {
            let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
            change(shown.document, "Add Sound", name, |root| {
                nodes::add(root, dropped.parent.unwrap_or(ROOT), dropped.before, &paths);
                Ok(())
            });
        }
        // Lists that carry one thing in egui's own way.
        let held = out.response.dnd_hover_payload::<AssetDrag>();
        if held.is_some_and(|file| file.kind == kind) {
            let line = Stroke::new(2.0, Palette::of(ui).accent);
            let inside = StrokeKind::Inside;
            ui.painter()
                .rect_stroke(out.response.rect, 3.0, line, inside);
        }
        if let Some(file) = out.response.dnd_release_payload::<AssetDrag>()
            && file.kind == kind
        {
            self.add(shown.document, name, &root, vec![file.path.clone()]);
        }

        ui.add_space(theme::space::S);
        self.picture(ui, shown, name, &root, looped);
        picked
    }

    /// Adds files to the group that is selected, or to the one around it.
    fn add(&self, document: &mut Document, event: &str, root: &ContainerNode, paths: Vec<String>) {
        let mut group = self.state.cursor().unwrap_or(ROOT);
        let holds = |key| nodes::find(root, key).is_some_and(|node| Group::of(node).is_some());
        while group != ROOT && !holds(group) {
            group >>= 7;
        }
        change(document, "Add Sound", event, |root| {
            nodes::add(root, group, None, &paths);
            Ok(())
        });
    }

    fn toolbar(&mut self, ui: &mut Ui, shown: &Shown<'_>, name: &str) -> Option<String> {
        let mut found = None;
        ui.add_space(theme::space::XS);
        ui.horizontal(|ui| {
            ui.add_space(theme::space::S);
            ui.label(RichText::new(name).font(theme::heading()));
            let button = ui.add(Button::new("Add Sound").icon(Icon::Plus));
            let popup = Popup::menu(&button)
                .accessible_name("Add Sound")
                .close_behavior(PopupCloseBehavior::CloseOnClickOutside);
            popup.show(|ui| {
                ui.set_min_width(320.0);
                found = pick(ui, &mut self.query, shown.sounds.files);
            });
            if button.clicked() {
                begin_finding(ui);
            }
        });
        ui.add_space(theme::space::XS);
        found
    }

    /// The chosen file, with what loops and where it plays now.
    fn picture(
        &mut self,
        ui: &mut Ui,
        shown: &mut Shown<'_>,
        event: &str,
        root: &ContainerNode,
        looped: Option<LoopRegion>,
    ) {
        let heard: Vec<(String, f64)> = (shown.trial.heard().into_iter())
            .map(|(path, since)| (path.to_owned(), since))
            .collect();
        let chosen = self.state.cursor().and_then(|key| nodes::find(root, key));
        // A group shows what it plays at the moment.
        let written = match chosen {
            Some(ContainerNode::Clip(clip)) => clip.path.clone(),
            _ => match heard.first() {
                Some((path, _)) => path.clone(),
                None if !self.pictured.is_empty() => self.pictured.clone(),
                None => nodes::first_clip(root).unwrap_or_default().to_owned(),
            },
        };
        let there = |path: &String| nodes::has_clip(root, path);
        let written = Some(written).filter(there);
        let written = written.unwrap_or_else(|| {
            let first = nodes::first_clip(root);
            first.unwrap_or_default().to_owned()
        });
        if written != self.pictured {
            self.pictured.clone_from(&written);
            self.strip = Strip::default();
        }
        let size = vec2(ui.available_width(), ui.available_height().max(60.0));
        let (area, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let label = format!("Picture of {written}");
        response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Canvas, true, &label));
        let p = Palette::of(ui);
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(area, 0.0, p.window);
        let weak = |text: &str| {
            let middle = Align2::CENTER_CENTER;
            painter.text(area.center(), middle, text, theme::body(), p.text_weak);
        };
        let sound = match shown.sound(ui, &written) {
            None => return weak("Reading the file…"),
            Some(Err(error)) => return weak(&error),
            Some(Ok(sound)) => sound,
        };
        let length = sound.data.duration_secs();
        let title = Rect::from_min_max(area.min, pos2(area.right(), area.top() + 20.0));
        let below = Rect::from_min_max(pos2(area.left(), title.bottom()), area.max);
        let scale = self.strip.update(ui, &response, below, length);
        let rate = f64::from(sound.data.sample_rate());
        if let Some(part) = looped {
            let [from, to] = [part.start_frame, part.end_frame].map(|frame| frame as f64 / rate);
            let inside = Rect::from_x_y_ranges(scale.x(from)..=scale.x(to), below.y_range());
            painter.rect_filled(inside, 0.0, p.selection.gamma_multiply(0.35));
        }
        (self.strip).wave(&painter, 0, scale, &sound, length, p.accent);
        if let Some(part) = looped {
            self.ends(ui, shown.document, event, part, scale, sound.data.as_ref());
        }
        for (path, since) in &heard {
            let now = match looped.map(|part| [part.start_frame, part.end_frame]) {
                _ if *path != written => continue,
                Some([from, to]) if since * rate > to as f64 => {
                    let (from, to) = (from as f64 / rate, to as f64 / rate);
                    from + (since - to) % (to - from)
                }
                _ if length > 0.0 => since % length,
                _ => continue,
            };
            strip::upright(&painter, scale, now, Stroke::new(1.5, p.success));
        }
        let kind = match sound.data.channels() {
            1 => "mono".to_owned(),
            2 => "stereo".to_owned(),
            more => format!("{more} channels"),
        };
        let rate = rate / 1000.0;
        let text = format!("{written}   {length:.2} s, {kind}, {rate} kHz");
        let at = title.left_center() + vec2(8.0, 0.0);
        painter.text(at, Align2::LEFT_CENTER, text, theme::small(), p.text_weak);
    }

    /// The ends of the part that loops, which can be dragged.
    fn ends(
        &self,
        ui: &Ui,
        document: &mut Document,
        event: &str,
        part: LoopRegion,
        scale: strip::Scale,
        data: &game_audio::SoundData,
    ) {
        let rate = f64::from(data.sample_rate());
        let p = Palette::of(ui);
        let (from, to) = (part.start_frame, part.end_frame);
        for (name, frame) in [("Loop start", from), ("Loop end", to)] {
            let seconds = frame as f64 / rate;
            let id = ui.scope_id().with(name);
            let response = ui.interact(strip::grip(scale, seconds), id, Sense::drag());
            response.widget_info(|| WidgetInfo::labeled(accesskit::Role::Splitter, true, name));
            let on = response.hovered() || response.dragged();
            let line = Stroke::new(if on { 3.0 } else { 1.5 }, p.warning);
            strip::upright(ui.painter(), scale, seconds, line);
            if on {
                ui.set_cursor_icon(CursorIcon::ResizeHorizontal);
            }
            let edit = strip::dragged(ui, &response);
            let Some(at) = response.interact_pointer_pos() else {
                continue;
            };
            let frame = (scale.time(at.x) * rate).round().max(0.0) as u64;
            let frame = frame.min(data.frames() as u64);
            let ends = match name {
                "Loop start" => [frame.min(to.saturating_sub(1)), to],
                _ => [from, frame.max(from + 1)],
            };
            document.apply("Loop", edit, |bank| {
                if let Some(event) = bank.event_mut(event) {
                    event.loop_region = LoopRegion::new(ends[0], ends[1]);
                }
                Ok(())
            });
        }
    }
}

/// The text field of the list.
fn finder() -> Id {
    Id::unique("find a sound")
}

/// The list opens, and gets the keyboard as soon as it is there.
pub fn begin_finding(ui: &Ui) {
    ui.data_mut(|data| data.insert_temp(finder(), true));
}

/// A list to choose a sound file from.
pub fn pick(ui: &mut Ui, query: &mut String, files: &[String]) -> Option<String> {
    if !ui.is_sizing_pass() && ui.data_mut(|data| data.remove_temp(finder())) == Some(true) {
        ui.memory_mut(|memory| memory.request_focus(finder()));
    }
    let entries: Vec<Entry<'_>> = files
        .iter()
        .map(|path| Entry {
            text: path,
            icon: Some(Icon::Sound),
            enabled: true,
            ..Entry::default()
        })
        .collect();
    let list = SearchList {
        name: "Find a sound",
        hint: "Find a sound",
        rows: 12,
    };
    let picked = list.show(ui, finder(), query, &entries, |_| 0).picked?;
    ui.close();
    query.clear();
    files.get(picked).cloned()
}
