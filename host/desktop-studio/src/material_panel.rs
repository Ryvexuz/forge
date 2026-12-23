//! Paint's material editor uses the same document transactions as graph scripts.
use crate::{
    DesktopStudioApp,
    material_graph::set_active_library_dir,
    modes_ui::{UiRect, resolve_scratch_file},
    studio_shell::StudioMode,
    win32_host::HostEvent,
};
use nodegraph::{
    document::GraphDocument,
    graph::{Graph, NodeId, Position},
    value::Value,
};
use std::path::{Path, PathBuf};

mod groups;
mod view;
use Action as A;

pub(super) const ENTRY: UiRect = UiRect::new(32, 275, 108, 17);
const PAGE: usize = 16;

// Preserve saved coordinates outside the inserted selection. Reusing the
// group's old location could put a new node on top of an existing one.
fn free_positions(g: &Graph) -> impl Iterator<Item = Position> {
    (0..crate::material_graph::MAX_NODES)
        .map(|i| Position {
            x: ((i % 4) * 212) as f32,
            y: ((i / 4) * 112) as f32,
        })
        .filter(|&pos| !g.nodes().any(|(_, node)| node.position == pos))
}

#[derive(Default)]
pub(super) struct Panel {
    visible: bool,
    selected: Option<NodeId>,
    wire: Option<NodeId>,
    marked: Vec<NodeId>,
    solid: Option<NodeId>,
    blend: Option<NodeId>,
    page: usize,
    slot: u8,
    named_group: Option<String>,
    named_graph: Option<String>,
    folder: Option<PathBuf>,
}

#[derive(Clone, Copy)]
enum Action {
    New,
    Copy,
    Undo,
    Redo,
    Discard,
    Leave,
    Add(&'static str),
    Remove,
    Page(bool),
    Select(NodeId),
    Mark(NodeId),
    Output(NodeId),
    Input(NodeId, usize),
    Adjust(f64),
    Solid,
    Blend,
    Assign,
    Slot(bool),
    Save,
    Insert,
    NamedGroup(bool),
    SaveNamedGroup,
    InsertLinked,
    LoadNamedGroup,
    ReloadLinked,
    SaveNamedGraph,
    LoadNamedGraph,
    Cancel,
}

impl Panel {
    pub(super) fn beside(&mut self, project: &Path) {
        self.folder = project.parent().map(Path::to_owned);
        set_active_library_dir(self.folder.clone());
        self.reset();
        self.slot = 0;
        self.named_group = None;
        self.named_graph = None;
    }

    pub(crate) fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    pub(crate) fn set_folder(&mut self, dir: PathBuf) {
        self.folder = Some(dir);
        self.named_group = None;
        self.named_graph = None;
    }

    fn group_path(&self) -> PathBuf {
        let name = format!("material-{:02}.bsgraph", self.slot + 1);
        match &self.folder {
            Some(dir) => dir.join(name),
            None => resolve_scratch_file(&name),
        }
    }

    fn selected_named_group<'a>(&'a self, list: &'a [String]) -> Option<&'a str> {
        self.named_group
            .as_deref()
            .filter(|name| list.iter().any(|entry| entry == name))
            .or_else(|| list.first().map(String::as_str))
    }

    fn cycle_named_group(&mut self, list: &[String], next: bool) -> Option<String> {
        if list.is_empty() {
            self.named_group = None;
            return None;
        }
        let current = self
            .named_group
            .as_deref()
            .and_then(|name| list.iter().position(|entry| entry == name))
            .unwrap_or(0);
        let idx = if next {
            (current + 1) % list.len()
        } else {
            (current + list.len() - 1) % list.len()
        };
        let picked = list[idx].clone();
        self.named_group = Some(picked.clone());
        Some(picked)
    }

    fn selected_named_graph<'a>(&'a self, list: &'a [String]) -> Option<&'a str> {
        self.named_graph
            .as_deref()
            .filter(|name| list.iter().any(|entry| entry == name))
            .or_else(|| list.first().map(String::as_str))
    }

    fn reset(&mut self) {
        self.wire = None;
        self.selected = None;
        self.marked.clear();
        self.solid = None;
        self.blend = None;
        self.page = 0;
    }

    fn role(&self, g: &Graph, solid: bool) -> Option<NodeId> {
        let (pick, kind) = if solid {
            (self.solid, "image.solid")
        } else {
            (self.blend, "image.blend")
        };
        pick.filter(|&id| g.node(id).is_some_and(|n| n.type_name == kind))
            .or_else(|| {
                g.nodes()
                    .filter(|(_, n)| n.type_name == kind)
                    .map(|(id, _)| id)
                    .find(|&id| solid || !g.edges().any(|edge| edge.from == id))
            })
    }

    fn parameter<'a>(&self, g: &'a Graph) -> Option<(NodeId, &'a str, f64)> {
        let id = self.selected?;
        g.node(id)?
            .params
            .iter()
            .find_map(|(name, value)| match value {
                Value::F64(v) => Some((id, name.as_str(), *v)),
                _ => None,
            })
    }
}

impl DesktopStudioApp {
    fn material_doc(&self) -> &GraphDocument {
        self.graph_draft
            .as_ref()
            .unwrap_or(&self.proc_graph.document)
    }

    pub(super) fn showing_material(&self) -> bool {
        self.material_panel.visible
            && self.workspace.active_mode == StudioMode::Paint
            && self.playtest.is_none()
    }

    pub(super) fn material_click(&mut self, x: i32, y: i32) -> bool {
        if self.showing_material() {
            let action = self.material_panel.hit(self.material_doc().graph(), x, y);
            self.panel_action(action);
            return true;
        }
        if self.workspace.active_mode == StudioMode::Paint
            && self.playtest.is_none()
            && ENTRY.contains(x, y)
        {
            self.material_panel.visible = true;
            self.material_panel.wire = None;
            self.mode_status = if self.graph_draft.is_some() {
                "Draft open. Connect all inputs before assigning.".into()
            } else {
                "Start a new material or copy the current graph into a draft.".into()
            };
            return true;
        }
        false
    }

    pub(super) fn material_event(&mut self, event: HostEvent) -> bool {
        use HostEvent as E;
        match event {
            E::SelectStudio(_)
            | E::FunctionKey(_)
            | E::Click { .. }
            | E::Close
            | E::QuickSaveSession
            | E::QuickLoadSession => return false,
            E::ViewportPointerDown {
                x,
                y,
                right_button: false,
                ..
            } => {
                self.material_click(x, y);
            }
            E::Undo => self.panel_action(A::Undo),
            E::Redo => self.panel_action(A::Redo),
            E::ViewportPointerDown {
                right_button: true, ..
            } => self.panel_action(A::Cancel),
            _ => {}
        }
        true
    }

    fn panel_action(&mut self, action: Action) {
        self.mode_status.clear();
        self.mode_status = match self.edit_material(action) {
            Ok(message) => message,
            Err(e) => format!("Cannot edit: {e}"),
        };
    }

    fn edit_material(&mut self, action: Action) -> Result<String, String> {
        let panel = &mut self.material_panel;
        if !matches!(action, A::Input(..) | A::Output(_) | A::Page(_)) {
            panel.wire = None;
        }
        let doc = self
            .graph_draft
            .as_ref()
            .unwrap_or(&self.proc_graph.document);
        let g = doc.graph();
        match action {
            A::Leave => {
                panel.visible = false;
                return Ok(if self.graph_draft.is_some() {
                    "Draft kept in Material Graph"
                } else {
                    "Paint"
                }
                .into());
            }
            A::New => {
                self.graph_script(&["graph_new"])?;
                self.material_panel.reset();
                return Ok("New draft. Add a gradient, a solid and a blend to start.".into());
            }
            A::Copy => {
                if self.graph_draft.is_some() {
                    return Err("Finish the existing draft first".into());
                }
                self.copy_material_draft()?;
                let panel = &mut self.material_panel;
                panel.reset();
                panel.blend = Some(self.proc_graph.blend_node);
                panel.solid = Some(self.proc_graph.solid_node);
                return Ok("Copied the current graph into a draft".into());
            }
            A::Discard => {
                self.graph_script(&["graph_abort"])?;
                self.material_panel.reset();
                return Ok("Discarded draft. Material unchanged.".into());
            }
            A::Undo | A::Redo | A::Remove => {
                if matches!(action, A::Remove) {
                    let id = panel.selected.ok_or("Select a draft node to remove")?;
                    self.graph_draft
                        .as_mut()
                        .ok_or("Remove nodes in a draft")?
                        .edit(|e| e.remove_node(id))
                        .map_err(|e| e.to_string())?;
                } else {
                    self.graph_script(&[if matches!(action, A::Undo) {
                        "graph_undo"
                    } else {
                        "graph_redo"
                    }])?;
                }
                let g = self
                    .graph_draft
                    .as_ref()
                    .unwrap_or(&self.proc_graph.document)
                    .graph();
                let panel = &mut self.material_panel;
                panel.marked.retain(|&n| g.node(n).is_some());
                panel.selected = panel.selected.filter(|&n| g.node(n).is_some());
                panel.page = panel.page.min(g.node_count().saturating_sub(1) / PAGE);
            }
            A::Add(name) => {
                let i = g.node_count();
                let pos = free_positions(g).next().ok_or("Graph limit is 64 nodes")?;
                let x = pos.x.to_string();
                let y = pos.y.to_string();
                let mut tokens = vec!["graph_add", name, &x, &y];
                if matches!(name, "image.solid" | "image.blend" | "image.threshold") {
                    tokens.push("0.5");
                }
                let id = self.graph_script(&tokens)?.ok_or("No new node ID")?;
                self.material_panel.selected =
                    Some(NodeId(id.parse().map_err(|_| "Unexpected node ID")?));
                self.material_panel.page = i / PAGE;
            }
            A::Output(id) => {
                panel.wire = (panel.wire != Some(id)).then_some(id);
                if panel.wire.is_some() {
                    return Ok(format!(
                        "From #{}. Click an input to connect or replace its wire. Click empty space to cancel.",
                        id.0
                    ));
                }
            }
            A::Input(id, index) => {
                let from = panel
                    .wire
                    .take()
                    .ok_or("Choose OUT on a source node first")?;
                let from_port = g
                    .node(from)
                    .ok_or("Missing source node")?
                    .outputs
                    .first()
                    .ok_or("Source node has no output port")?
                    .name
                    .clone();
                let port = &g.node(id).ok_or("Missing node")?.inputs[index].name;
                let cmd = if g.source_of(id, port).is_some() {
                    "graph_rewire"
                } else {
                    "graph_connect"
                };
                let port = port.clone();
                let from_id = from.0.to_string();
                let to_id = id.0.to_string();
                if from_port == "out" {
                    self.graph_script(&[cmd, &from_id, &to_id, &port])?;
                } else {
                    self.graph_script(&[cmd, &from_id, &from_port, &to_id, &port])?;
                }
                self.material_panel.selected = Some(id);
                return Ok(format!("Connected #{} to #{}.{}", from.0, id.0, port));
            }
            A::Select(id) => panel.selected = Some(id),
            A::Mark(id) => {
                if panel.marked.contains(&id) {
                    panel.marked.retain(|&n| n != id);
                } else {
                    panel.marked.push(id);
                }
            }
            A::Page(next) => {
                let end = g.node_count().saturating_sub(1) / PAGE;
                panel.page = if next {
                    (panel.page + 1).min(end)
                } else {
                    panel.page.saturating_sub(1)
                };
            }
            A::Adjust(amount) => {
                let (id, key, value) = panel
                    .parameter(g)
                    .ok_or("Select a solid, blend, or threshold header")?;
                let key = key.to_owned();
                let value = (value + amount).clamp(0., 1.);
                self.graph_script(&["graph_set", &id.0.to_string(), &key, &value.to_string()])?;
                return Ok(format!("Updated #{} {} to {value:.2}", id.0, key));
            }
            A::Solid | A::Blend => {
                if self.graph_draft.is_none() {
                    return Err("Choose roles in a draft".into());
                }
                let id = panel.selected.ok_or("Select a node header")?;
                match (action, g.node(id).map(|n| n.type_name.as_str())) {
                    (A::Solid, Some("image.solid")) => panel.solid = Some(id),
                    (A::Blend, Some("image.blend")) => panel.blend = Some(id),
                    _ => return Err("Select a matching node header".into()),
                }
            }
            A::Assign => {
                let blend = panel.role(g, false).ok_or("Choose an output blend")?;
                let solid = panel.role(g, true).ok_or("Choose a solid source")?;
                self.assign_material(blend, solid)?;
                self.material_panel.reset();
                if !self.mode_status.contains("stale") {
                    return Ok(
                        "Assigned to Paint. Adjust values here or copy to start another draft."
                            .into(),
                    );
                }
                return Ok(self.mode_status.clone());
            }
            A::Slot(next) => {
                panel.slot = if next {
                    (panel.slot + 1) % 99
                } else {
                    (panel.slot + 98) % 99
                }
            }
            A::Save => {
                groups::save(doc, &panel.marked, &panel.group_path())?;
                return Ok(format!(
                    "Saved {} nodes to {}",
                    panel.marked.len(),
                    panel.group_path().display()
                ));
            }
            A::Insert => {
                let slot = panel.group_path();
                let dir = self.material_library_dir();
                let draft = self
                    .graph_draft
                    .as_mut()
                    .ok_or("Start a draft before inserting a group")?;
                let first = draft.graph().node_count();
                let marked = groups::insert(draft, &slot, &dir)?;
                let panel = &mut self.material_panel;
                panel.marked = marked;
                panel.selected = panel.marked.first().copied();
                panel.page = first / PAGE;
                return Ok(format!(
                    "Inserted {} nodes as one edit. Wire the exposed sockets.",
                    panel.marked.len()
                ));
            }
            A::NamedGroup(next) => {
                let dir = self.material_library_dir();
                let list = groups::list_groups(&dir)?;
                return match self.material_panel.cycle_named_group(&list, next) {
                    Some(name) => Ok(format!("Selected linked group '{name}'")),
                    None => Ok("No named groups in library yet.".into()),
                };
            }
            A::SaveNamedGroup => {
                let dir = self.material_library_dir();
                let list = groups::list_groups(&dir)?;
                let name = self
                    .material_panel
                    .named_group
                    .clone()
                    .or_else(|| list.first().cloned())
                    .unwrap_or_else(|| format!("group_{:02}", self.material_panel.slot + 1));
                let selection: Vec<NodeId> = if !self.material_panel.marked.is_empty() {
                    self.material_panel.marked.clone()
                } else {
                    g.nodes().map(|(id, _)| id).collect()
                };
                if selection.is_empty() {
                    return Err("Mark nodes with + or add nodes first".into());
                }
                self.check_active_groups(&dir)?;
                groups::save_named(doc, &selection, &name, &dir)?;
                self.material_panel.named_group = Some(name.clone());
                return Ok(format!(
                    "Saved linked group '{name}' ({} nodes)",
                    selection.len()
                ));
            }
            A::InsertLinked => {
                let dir = self.material_library_dir();
                let list = groups::list_groups(&dir)?;
                let name = self
                    .material_panel
                    .selected_named_group(&list)
                    .ok_or("No named group saved in library")?
                    .to_owned();
                let draft = self
                    .graph_draft
                    .as_mut()
                    .ok_or("Start a draft before inserting a linked group")?;
                let first = draft.graph().node_count();
                let pos = free_positions(draft.graph())
                    .next()
                    .ok_or("Graph limit is 64 nodes")?;
                let versions = &mut self.linked_baseline.get_or_insert_default().draft;
                let added = groups::insert_linked(draft, &name, &dir, pos, versions)?;
                self.bind_graph_library(&dir);
                let panel = &mut self.material_panel;
                panel.named_group = Some(name.clone());
                panel.selected = Some(added);
                panel.page = first / PAGE;
                return Ok(format!(
                    "Inserted linked group '{name}' as #{}. Wire its exposed sockets.",
                    added.0
                ));
            }
            A::LoadNamedGroup => {
                if self.graph_draft.is_some() {
                    return Err("Finish the existing draft first".into());
                }
                let dir = self.material_library_dir();
                let list = groups::list_groups(&dir)?;
                let name = self
                    .material_panel
                    .selected_named_group(&list)
                    .ok_or("No named group saved in library")?
                    .to_owned();
                let draft = groups::load_named_group(&name, &dir)?;
                self.adopt_material_draft(draft);
                let panel = &mut self.material_panel;
                panel.reset();
                panel.named_group = Some(name.clone());
                return Ok(format!(
                    "Loaded group '{name}' into draft. Edit and save to update dependents."
                ));
            }
            A::ReloadLinked => {
                self.reload_linked_material_groups()?;
                let g = self
                    .graph_draft
                    .as_ref()
                    .unwrap_or(&self.proc_graph.document)
                    .graph();
                let panel = &mut self.material_panel;
                panel.marked.retain(|&n| g.node(n).is_some());
                panel.selected = panel.selected.filter(|&n| g.node(n).is_some());
                panel.page = panel.page.min(g.node_count().saturating_sub(1) / PAGE);
                return Ok("Reloaded linked groups from library.".into());
            }
            A::SaveNamedGraph => {
                let dir = self.material_library_dir();
                let list = groups::list_graphs(&dir)?;
                let name = self
                    .material_panel
                    .named_graph
                    .clone()
                    .or_else(|| list.first().cloned())
                    .unwrap_or_else(|| format!("graph_{:02}", self.material_panel.slot + 1));
                self.check_active_groups(&dir)?;
                groups::save_named_graph(doc, &name, &dir)?;
                self.material_panel.named_graph = Some(name.clone());
                return Ok(format!("Saved named graph '{name}'"));
            }
            A::LoadNamedGraph => {
                if self.graph_draft.is_some() {
                    return Err("Finish the existing draft first".into());
                }
                let dir = self.material_library_dir();
                let list = groups::list_graphs(&dir)?;
                let name = self
                    .material_panel
                    .selected_named_graph(&list)
                    .ok_or("No named graph saved in library")?
                    .to_owned();
                let draft = groups::load_named_graph(&name, &dir)?;
                self.adopt_material_draft(draft);
                let panel = &mut self.material_panel;
                panel.reset();
                panel.named_graph = Some(name.clone());
                return Ok(format!("Loaded named graph '{name}' into draft"));
            }
            A::Cancel => {}
        }
        Ok("Choose OUT, then an input. Select a node header to adjust its value.".into())
    }

    /// Saves a reusable linked group to numbered slot `material-{slot:02}.bsg`
    /// (`slot` in `1..=99`) in the active material library directory.
    /// When `nodes` is empty, all nodes in the active draft (or live graph) are saved.
    pub fn save_linked_material_slot(
        &self,
        slot: u8,
        nodes: &[NodeId],
    ) -> Result<String, String> {
        let dir = self.material_library_dir();
        set_active_library_dir(Some(dir.clone()));
        let doc = self
            .graph_draft
            .as_ref()
            .unwrap_or(&self.proc_graph.document);
        let all_nodes: Vec<NodeId>;
        let selection = if nodes.is_empty() {
            all_nodes = doc.graph().nodes().map(|(id, _)| id).collect();
            &all_nodes
        } else {
            nodes
        };
        self.check_active_groups(&dir)?;
        groups::save_linked_slot(doc, selection, slot, &dir)
    }

    /// Inserts numbered slot `material-{slot:02}.bsg` (`slot` in `1..=99`) as a
    /// linked `asset/material-{slot:02}.bsg` instance node into the active draft.
    /// Leaves the legacy expanding slot insert (`material-{slot:02}.bsgraph`) intact.
    pub fn insert_linked_material_slot(
        &mut self,
        slot: u8,
        pos: Option<Position>,
    ) -> Result<NodeId, String> {
        let dir = self.material_library_dir();
        set_active_library_dir(Some(dir.clone()));
        let draft = self
            .graph_draft
            .as_mut()
            .ok_or("start a draft before inserting a linked slot group")?;
        let first = draft.graph().node_count();
        let position = match pos {
            Some(p) => p,
            None => free_positions(draft.graph())
                .next()
                .ok_or("Graph limit is 64 nodes")?,
        };
        let versions = &mut self.linked_baseline.get_or_insert_default().draft;
        let added = groups::insert_linked_slot(draft, slot, &dir, position, versions)?;
        self.bind_graph_library(&dir);
        let panel = &mut self.material_panel;
        panel.named_group = groups::slot_group_name(slot).ok();
        panel.selected = Some(added);
        panel.page = first / PAGE;
        Ok(added)
    }

    /// Unlinks ("make unique") a linked group instance node in the active draft,
    /// replacing it with an independent inline copy preserving params and wires.
    pub fn graph_group_unlink(&mut self, node: NodeId) -> Result<Vec<NodeId>, String> {
        let dir = self.material_library_dir();
        set_active_library_dir(Some(dir.clone()));
        self.check_active_groups(&dir)?;
        let draft = self
            .graph_draft
            .as_mut()
            .ok_or("start a draft before unlinking a group")?;
        let created = groups::graph_group_unlink(draft, node, &dir)?;
        let g = draft.graph();
        let panel = &mut self.material_panel;
        panel.marked = created.clone();
        panel.selected = created.first().copied();
        panel.page = panel.page.min(g.node_count().saturating_sub(1) / PAGE);
        Ok(created)
    }
}
