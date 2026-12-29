//! The list of objects, with children below their parents.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use game_editor::commands::{Step, changes};
use game_editor::level_edit::{EditError, Icon as Mark, LevelEditor, State};
use game_editor::session::Session;
use live_link::level_document::MAX_AUTHORED_ENTITY_ID;
use reflect::command::Loose;
use studio_ui::controls::menu::context_menu;
use studio_ui::controls::tree::{Tree, TreeChange, TreeSource, TreeState};
use studio_ui::{CommandSet, Icon, Id, Ui};

use crate::commands;

/// How one kind of object shows, in the list and in the view.
pub fn icon(mark: Mark) -> Icon {
    match mark {
        Mark::Sun | Mark::Spot | Mark::Lamp => Icon::Light,
        Mark::Camera | Mark::Cutscene => Icon::Camera,
        Mark::Effect => Icon::Sparks,
        Mark::Decal => Icon::Image,
        Mark::Sound => Icon::Sound,
        Mark::Spawn => Icon::Flag,
        Mark::Walker => Icon::StepForward,
        Mark::NavLink | Mark::Joint => Icon::Link,
        Mark::Path => Icon::Curve,
        Mark::Vehicle | Mark::Wheel => Icon::Wheel,
        Mark::NavVolume => Icon::Zone,
        Mark::Trigger | Mark::Collider => Icon::Zone,
        Mark::Empty => Icon::Folder,
    }
}

/// Who is below whom, so that rows need no search through the level.
#[derive(Default)]
struct Nodes {
    /// The level these were made from.
    revision: Option<u64>,
    state: Option<State>,
    version: u64,
    children: HashMap<Option<u64>, Vec<u64>>,
}

impl Nodes {
    fn update(&mut self, editor: &LevelEditor) {
        let known = self.revision.replace(editor.revision());
        let before = self.state.replace(editor.state());
        if known == Some(editor.revision()) {
            return;
        }
        // What was only moved stays below the same.
        let moved = before.and_then(|before| editor.moved_since(before));
        if known.is_some() && moved.is_some() {
            return;
        }
        self.version += 1;
        self.children.clear();
        for id in editor.objects() {
            let below = self.children.entry(editor.parent(id)).or_default();
            below.push(id);
        }
        for below in self.children.values_mut() {
            below.sort_unstable();
        }
    }
}

struct Source<'a> {
    nodes: &'a Nodes,
    editor: &'a LevelEditor,
}

fn authored(id: u64) -> bool {
    id <= MAX_AUTHORED_ENTITY_ID
}

impl TreeSource for Source<'_> {
    type Key = u64;

    fn revision(&self) -> u64 {
        self.nodes.version
    }
    fn children(&self, parent: Option<u64>, out: &mut Vec<u64>) {
        out.extend(self.nodes.children.get(&parent).into_iter().flatten());
    }
    fn has_children(&self, key: u64) -> bool {
        self.nodes.children.contains_key(&Some(key))
    }
    fn parent(&self, key: u64) -> Option<u64> {
        self.editor.parent(key)
    }
    fn contains(&self, key: u64) -> bool {
        self.editor.exists(key)
    }
    fn label(&self, key: u64) -> Cow<'_, str> {
        match self.editor.name(key) {
            Some("") | None => "Unnamed".into(),
            Some(name) => name.into(),
        }
    }
    fn icon(&self, key: u64) -> Option<Icon> {
        Some(if self.editor.prefab_of(key).is_some() {
            Icon::Object
        } else if self.editor.model(key).is_some() {
            Icon::Mesh
        } else {
            icon(self.editor.icon(key))
        })
    }
    // Parts of a prefab copy belong to the prefab.
    fn can_rename(&self, key: u64) -> bool {
        authored(key)
    }
    fn can_move(&self, key: u64) -> bool {
        authored(key)
    }
    fn can_delete(&self, key: u64) -> bool {
        authored(key)
    }
    fn accepts(&self, parent: Option<u64>, items: &[u64]) -> bool {
        // Objects show in the order of their ids, so a new place among the
        // same siblings would change nothing.
        parent.is_none_or(authored) && items.iter().any(|&id| self.editor.parent(id) != parent)
    }
}

#[derive(Default)]
pub struct Outline {
    nodes: Nodes,
    tree: TreeState<u64>,
    /// The selection that the tree shows.
    shown: BTreeSet<u64>,
    /// The tree as a control, to know whether it has the keyboard.
    pub id: Option<Id>,
}

impl Outline {
    /// Call this when another level is open.
    pub fn reset(&mut self) {
        self.nodes.revision = None;
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        session: &mut Session,
        commands: &mut CommandSet,
    ) -> Result<Option<&'static str>, EditError> {
        let editor = &mut session.editor;
        self.nodes.update(editor);
        let source = Source {
            nodes: &self.nodes,
            editor,
        };
        if *editor.selection() != self.shown {
            self.shown.clone_from(editor.selection());
            self.tree.select_all(&source, self.shown.iter().copied());
        }
        let out = Tree::new("Objects")
            .empty_text("Drag a file into the view, or use Create")
            .show(ui, &mut self.tree, &source);
        self.id = Some(out.response.id);
        if out.selection_changed {
            let ids = self.tree.selected().map(|id| (id as f64).into());
            let ids = [("ids", Loose::List(ids.collect()))];
            changes::ask(session, "object.choose", ids, Step::default())?;
            let editor = &session.editor;
            self.shown.clone_from(editor.selection());
        }
        let mut picked = context_menu(&out.response, commands, &commands::on_objects());
        if out.activated.is_some() {
            picked = Some("frame");
        }
        match out.change {
            Some(TreeChange::Rename { key, name }) => {
                let inputs = [("id", (key as f64).into()), ("name", name.as_str().into())];
                changes::ask(session, "object.rename", inputs, Step::default())?;
            }
            Some(TreeChange::Move { keys, parent, .. }) => {
                session.editor.select(keys);
                let parent = parent.map_or(Loose::None, |id| Loose::Number(id as f64));
                let inputs = [("parent", parent)];
                changes::ask(session, "object.set_parent", inputs, Step::default())?;
            }
            Some(TreeChange::Delete { keys }) => {
                session.editor.select(keys);
                changes::ask(session, "object.remove", Loose::None, Step::default())?;
            }
            None => {}
        }
        Ok(picked)
    }
}
