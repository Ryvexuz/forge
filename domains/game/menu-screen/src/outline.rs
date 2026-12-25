//! The list of the parts of a screen, and of the looks that they share.

use std::borrow::Cow;
use std::collections::HashMap;

use game_ui::{LookDef, Part, PartDef, READY_MADE, ScreenDef};
use studio_ui::controls::button::Button;
use studio_ui::controls::parts::{heading, line};
use studio_ui::controls::tree::{Tree, TreeChange, TreeSource, TreeState};
use studio_ui::egui::Popup;
use studio_ui::{Icon, Ui};

use crate::document::Document;
use crate::parts::{self, insert, kind_name, new_part, title};
use crate::{Chosen, free_look};

fn icon(part: Part) -> Icon {
    match part {
        Part::Row | Part::Column => Icon::Dock,
        Part::Grid => Icon::Grid,
        Part::Stack => Icon::Object,
        Part::Scroll => Icon::SortDown,
        Part::Label => Icon::Letter,
        Part::Image => Icon::Image,
        Part::Button => Icon::Select,
        Part::Toggle => Icon::Check,
        Part::Slider => Icon::Minus,
        Part::Field => Icon::File,
    }
}

struct Entry {
    parent: Option<u32>,
    title: String,
    part: Part,
    children: Vec<u32>,
}

/// The parts by id, so that rows need no search.
#[derive(Default)]
struct Entries {
    revision: u64,
    all: HashMap<u32, Entry>,
    root: Option<u32>,
}

impl Entries {
    fn update(&mut self, screen: &ScreenDef, revision: u64) {
        if self.revision == revision {
            return;
        }
        self.revision = revision;
        self.all.clear();
        self.root = Some(screen.root.id);
        fn go(all: &mut HashMap<u32, Entry>, part: &PartDef, parent: Option<u32>) {
            let entry = Entry {
                parent,
                title: title(part),
                part: part.part,
                children: part.children.iter().map(|child| child.id).collect(),
            };
            all.insert(part.id, entry);
            for child in &part.children {
                go(all, child, Some(part.id));
            }
        }
        go(&mut self.all, &screen.root, None);
    }
}

impl TreeSource for Entries {
    type Key = u32;

    fn revision(&self) -> u64 {
        self.revision
    }
    fn children(&self, parent: Option<u32>, out: &mut Vec<u32>) {
        match parent {
            None => out.extend(self.root),
            Some(parent) => out.extend(self.all.get(&parent).iter().flat_map(|e| &e.children)),
        }
    }
    fn has_children(&self, key: u32) -> bool {
        self.all.get(&key).is_some_and(|e| !e.children.is_empty())
    }
    fn parent(&self, key: u32) -> Option<u32> {
        self.all.get(&key)?.parent
    }
    fn contains(&self, key: u32) -> bool {
        self.all.contains_key(&key)
    }
    fn label(&self, key: u32) -> Cow<'_, str> {
        self.all.get(&key).map_or("", |e| &e.title).into()
    }
    fn icon(&self, key: u32) -> Option<Icon> {
        self.all.get(&key).map(|e| icon(e.part))
    }
    fn can_move(&self, key: u32) -> bool {
        self.root != Some(key)
    }
    fn can_delete(&self, key: u32) -> bool {
        self.root != Some(key)
    }
    fn accepts(&self, parent: Option<u32>, _: &[u32]) -> bool {
        parent.is_some_and(|id| self.all.get(&id).is_some_and(|e| e.part.holds()))
    }
}

#[derive(Default)]
pub struct Outline {
    entries: Entries,
    tree: TreeState<u32>,
    /// The parts that the tree shows as chosen.
    shown: Vec<u32>,
    /// Everything was opened once.
    opened: bool,
}

/// Where a new part goes: into the chosen one, or behind it if nothing can be
/// inside.
pub fn place_for_new(screen: &ScreenDef, chosen: &Chosen) -> (u32, usize) {
    let end = |part: &PartDef| (part.id, part.children.len());
    let Some(id) = chosen.part() else {
        return end(&screen.root);
    };
    match parts::get(screen, id) {
        Some(part) if part.part.holds() && part.part != Part::Button => end(part),
        Some(_) => parts::parent_of(screen, id)
            .map_or(end(&screen.root), |(parent, at)| (parent.id, at + 1)),
        None => end(&screen.root),
    }
}

/// Adds parts where the chosen one is, and chooses them.
pub fn add(document: &mut Document, chosen: &mut Chosen, new: Vec<PartDef>) {
    let mut ids = Vec::new();
    let done = document.edit("Add Part", |screen| {
        let (parent, at) = place_for_new(screen, chosen);
        ids = insert(screen, parent, at, new)?;
        Ok(())
    });
    if done {
        *chosen = Chosen::Parts(ids);
    }
}

/// Puts a screen that is ready-made into this one, with its looks.
fn add_ready(document: &mut Document, chosen: &mut Chosen, ready: &ScreenDef) {
    let mut ids = Vec::new();
    let done = document.edit("Add Part", |screen| {
        let mut root = ready.root.clone();
        for (name, look) in &ready.looks {
            let to = match screen.looks.get(name) {
                Some(there) if there == look => name.clone(),
                Some(_) => free_look(screen, name),
                None => name.clone(),
            };
            root.walk_mut(&mut |part| {
                if part.look == *name {
                    part.look.clone_from(&to);
                }
            });
            screen.looks.insert(to, look.clone());
        }
        // A screen that is still empty becomes the new one.
        if screen.root.children.is_empty() && !screen.modal {
            (screen.modal, screen.layer) = (ready.modal, ready.layer);
        }
        let (parent, at) = place_for_new(screen, chosen);
        ids = insert(screen, parent, at, vec![root])?;
        Ok(())
    });
    if done {
        *chosen = Chosen::Parts(ids);
    }
}

impl Outline {
    /// `true` if the keyboard is on the list.
    pub fn show(&mut self, ui: &mut Ui, document: &mut Document, chosen: &mut Chosen) -> bool {
        ui.spacing_mut().item_spacing.y = 1.0;
        let on = *chosen == Chosen::Screen;
        if line(ui, Icon::Settings, "Screen", "Settings", "", on).clicked() {
            *chosen = Chosen::Screen;
        }
        self.looks(ui, document, chosen);
        let (open, button) = heading(ui, "Parts", "Add Part");
        add_menu(&button, document, chosen);
        if !open {
            return false;
        }
        self.entries.update(document.now(), document.revision());
        if !self.opened {
            self.opened = true;
            self.tree.expand_all(&self.entries, document.now().root.id);
        }
        let now = match chosen {
            Chosen::Parts(ids) => ids.clone(),
            _ => Vec::new(),
        };
        if now != self.shown {
            self.tree.select_all(&self.entries, now.iter().copied());
            self.shown = now;
        }
        let out = Tree::new("Parts").show(ui, &mut self.tree, &self.entries);
        if out.selection_changed {
            // The one that was clicked last is the one whose values show.
            let mut ids: Vec<u32> = self.tree.selected().collect();
            let cursor = self.tree.cursor();
            ids.sort_by_key(|id| (Some(*id) != cursor, *id));
            self.shown.clone_from(&ids);
            *chosen = match ids.is_empty() {
                true => Chosen::Screen,
                false => Chosen::Parts(ids),
            };
        }
        match out.change {
            Some(TreeChange::Rename { key, name }) => {
                document.edit("Rename", |screen| {
                    if let Some(part) = parts::get_mut(screen, key) {
                        name.trim().clone_into(&mut part.name);
                    }
                    Ok(())
                });
            }
            Some(TreeChange::Move {
                keys,
                parent: Some(parent),
                before,
            }) => {
                document.edit("Move", |s| parts::move_to(s, &keys, parent, before));
            }
            Some(TreeChange::Delete { keys }) => crate::delete(document, chosen, &keys),
            _ => {}
        }
        out.response.has_focus()
    }

    fn looks(&mut self, ui: &mut Ui, document: &mut Document, chosen: &mut Chosen) {
        let (open, button) = heading(ui, "Looks", "Add Look");
        if open {
            let looks = &document.now().looks;
            for name in looks.keys() {
                let on = matches!(chosen, Chosen::Look(look) if look == name);
                let mut uses = 0;
                document.now().root.walk(&mut |_, part| {
                    uses += usize::from(part.look == *name);
                });
                let tail = match uses {
                    0 => "not used".to_owned(),
                    1 => "1 part".to_owned(),
                    uses => format!("{uses} parts"),
                };
                if line(ui, Icon::Material, "Look", name, &tail, on).clicked() {
                    *chosen = Chosen::Look(name.clone());
                }
            }
        }
        if button.clicked() {
            let name = free_look(document.now(), "look");
            let done = document.edit("Add Look", |screen| {
                screen.looks.insert(name.clone(), LookDef::default());
                Ok(())
            });
            if done {
                *chosen = Chosen::Look(name);
            }
        }
    }
}

fn add_menu(button: &studio_ui::Response, document: &mut Document, chosen: &mut Chosen) {
    enum New {
        Part(Part),
        Ready(&'static str),
    }
    let mut wanted = None;
    Popup::menu(button).accessible_name("Add Part").show(|ui| {
        for part in [
            Part::Label,
            Part::Image,
            Part::Button,
            Part::Toggle,
            Part::Slider,
            Part::Field,
            Part::Column,
            Part::Row,
            Part::Grid,
            Part::Stack,
            Part::Scroll,
        ] {
            let button = Button::new(kind_name(part)).icon(icon(part));
            if ui.add(button).clicked() {
                wanted = Some(New::Part(part));
            }
        }
        ui.separator();
        for (name, _) in READY_MADE {
            if ui.add(Button::new(name)).clicked() {
                wanted = Some(New::Ready(name));
            }
        }
        if wanted.is_some() {
            ui.close();
        }
    });
    match wanted {
        Some(New::Part(part)) => add(document, chosen, vec![new_part(part)]),
        Some(New::Ready(name)) => match ScreenDef::ready_made(name) {
            Ok(ready) => add_ready(document, chosen, &ready),
            Err(problem) => document.problem = Some(problem),
        },
        None => {}
    }
}
