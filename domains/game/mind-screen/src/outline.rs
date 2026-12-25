//! The tree of a mind.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use minds::{MindDef, NodeDef, Taken};
use studio_ui::controls::menu::{MenuEntry, context_menu};
use studio_ui::controls::tree::{Tree, TreeChange, TreeSource, TreeState};
use studio_ui::egui::{Label, Popup, Sense};
use studio_ui::{CommandSet, Icon, Palette, Rect, RichText, Ui, theme, vec2};

use crate::document::Document;
use crate::watch::Watched;
use crate::words;

struct Entry {
    parent: Option<u32>,
    title: String,
    tail: String,
    icon: Icon,
    holds: bool,
    children: Vec<u32>,
}

/// The nodes by id, so that rows need no search.
#[derive(Default)]
struct Entries {
    revision: Option<u64>,
    all: HashMap<u32, Entry>,
    root: Option<u32>,
}

impl Entries {
    fn update(&mut self, mind: &MindDef, revision: u64) {
        if self.revision == Some(revision) {
            return;
        }
        self.revision = Some(revision);
        self.all.clear();
        self.root = Some(mind.root.id);
        fn go(all: &mut HashMap<u32, Entry>, node: &NodeDef, parent: Option<u32>) {
            let entry = Entry {
                parent,
                title: node.title(),
                tail: words::tail(node),
                icon: words::icon(&node.does),
                holds: node.holds(),
                children: node.children().iter().map(|child| child.id).collect(),
            };
            all.insert(node.id, entry);
            for child in node.children() {
                go(all, child, Some(node.id));
            }
        }
        go(&mut self.all, &mind.root, None);
    }
}

impl TreeSource for Entries {
    type Key = u32;

    fn revision(&self) -> u64 {
        self.revision.unwrap_or(0)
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
        self.all.get(&key).map(|e| e.icon)
    }
    fn can_move(&self, key: u32) -> bool {
        self.root != Some(key)
    }
    fn can_delete(&self, key: u32) -> bool {
        self.root != Some(key)
    }
    fn accepts(&self, parent: Option<u32>, _: &[u32]) -> bool {
        parent.is_some_and(|id| self.all.get(&id).is_some_and(|e| e.holds))
    }
}

#[derive(Default)]
pub struct Outline {
    entries: Entries,
    tree: TreeState<u32>,
    /// The nodes that the tree shows as chosen.
    shown: Vec<u32>,
    /// The nodes that were opened once. New ones show what is below them.
    opened: HashSet<u32>,
}

/// Where a new node goes: below the chosen one, or after it if nothing can be below.
pub fn place_for_new(mind: &MindDef, chosen: &[u32]) -> (u32, usize) {
    let end = |node: &NodeDef| (node.id, node.children().len());
    let node = chosen.first().and_then(|id| mind.get(*id));
    match node {
        Some(node) if node.holds() => end(node),
        Some(node) => mind
            .parent_of(node.id)
            .map_or(end(&mind.root), |(parent, at)| (parent.id, at + 1)),
        None => end(&mind.root),
    }
}

/// Adds nodes where the chosen one is, and chooses them.
pub fn add(document: &mut Document, chosen: &mut Vec<u32>, label: &str, new: Vec<Taken>) {
    let mut ids = Vec::new();
    let done = document.edit(label, |mind| {
        if !mind.root.holds() {
            // Only one thing was done until now, which stays the first.
            let root = mind.root.id;
            mind.wrap(&[root], minds::Does::usual("all").ok_or("unknown")?)?;
        }
        let (parent, at) = place_for_new(mind, chosen);
        ids = mind.insert(parent, at, new)?;
        Ok(())
    });
    if done {
        *chosen = ids;
    }
}

impl Outline {
    /// Opens all that a node is below, so that it can be seen.
    pub fn reveal(&mut self, mind: &MindDef, mut id: u32) {
        while let Some((parent, _)) = mind.parent_of(id) {
            id = parent.id;
            self.tree.set_expanded(id, true);
        }
    }

    /// `true` if the keyboard is on the tree. `run` is a command that was picked in its menu.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        document: &mut Document,
        chosen: &mut Vec<u32>,
        watched: Option<&Watched>,
        commands: &mut CommandSet,
        run: &mut Option<&'static str>,
    ) -> bool {
        self.entries.update(document.now(), document.revision());
        for (id, entry) in &self.entries.all {
            if !entry.children.is_empty() && self.opened.insert(*id) {
                self.tree.set_expanded(*id, true);
            }
        }
        if *chosen != self.shown {
            for id in &*chosen {
                self.reveal(document.now(), *id);
            }
            self.tree.select_all(&self.entries, chosen.iter().copied());
            self.shown.clone_from(chosen);
        }
        let entries = &self.entries;
        let p = Palette::of(ui);
        let width = (ui.available_width() * 0.5).max(120.0);
        let mut tail = |ui: &mut Ui, key: u32| {
            let (rect, _) =
                ui.allocate_exact_size(vec2(width, theme::size::CONTROL), Sense::hover());
            let Some(entry) = entries.all.get(&key) else {
                return;
            };
            let mut rest = rect;
            if let Some((mark, ink, says)) = watched.and_then(|watched| watched.mark(key, p)) {
                let place = rect.left_center() + vec2(8.0, 0.0);
                let place = Rect::from_center_size(place, vec2(12.0, 12.0));
                mark.paint(ui.painter(), place, ink);
                let id = ui.scope_id().with(("state", key));
                ui.interact(place, id, Sense::hover()).on_hover_text(says);
            }
            rest.min.x += 20.0;
            if !entry.tail.is_empty() {
                let text = RichText::new(&entry.tail).small().color(p.text_weak);
                let label = Label::new(text)
                    .truncate()
                    .halign(studio_ui::egui::Align::Min);
                ui.put(rest, label);
            }
        };
        let out = Tree::new("Mind")
            .tail(width, &mut tail)
            .show(ui, &mut self.tree, entries);
        if out.selection_changed {
            // The one that was clicked last is the one whose values show.
            let mut ids: Vec<u32> = self.tree.selected().collect();
            let cursor = self.tree.cursor();
            ids.sort_by_key(|id| (Some(*id) != cursor, *id));
            self.shown.clone_from(&ids);
            *chosen = ids;
        }
        let listens = out.response.has_focus();
        let entries = [
            MenuEntry::Command("copy_nodes"),
            MenuEntry::Command("paste_nodes"),
            MenuEntry::Command("duplicate"),
            MenuEntry::Separator,
            MenuEntry::Command("wrap_first"),
            MenuEntry::Command("wrap_all"),
            MenuEntry::Separator,
            MenuEntry::Command("delete"),
        ];
        *run = context_menu(&out.response, commands, &entries).or(*run);
        match out.change {
            Some(TreeChange::Rename { key, name }) => {
                document.edit("Rename", |mind| {
                    if let Some(node) = mind.get_mut(key) {
                        name.trim().clone_into(&mut node.name);
                    }
                    Ok(())
                });
            }
            Some(TreeChange::Move {
                keys,
                parent: Some(parent),
                before,
            }) => {
                document.edit("Move", |mind| mind.move_to(&keys, parent, before));
            }
            Some(TreeChange::Delete { keys }) => crate::delete(document, chosen, &keys),
            _ => {}
        }
        listens
    }
}

/// A button that lists all kinds of nodes. Returns the word of the one that was picked.
pub fn kinds(button: &studio_ui::Response, name: &str) -> Option<&'static str> {
    let mut wanted = None;
    Popup::menu(button).accessible_name(name).show(|ui| {
        let p = Palette::of(ui);
        for (title, kinds) in words::GROUPS {
            ui.label(RichText::new(title).small().color(p.text_weak));
            for (word, name, says) in kinds {
                let button = studio_ui::controls::button::Button::new(name);
                let button = button.icon(words::icon_of(word));
                if ui.add(button).on_hover_text(*says).clicked() {
                    wanted = Some(*word);
                }
            }
        }
        if wanted.is_some() {
            ui.close();
        }
    });
    wanted
}
