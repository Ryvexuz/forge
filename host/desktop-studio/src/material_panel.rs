//! Paint's material editor uses the same document transactions as graph scripts.
use crate::{
    DesktopStudioApp,
    material_graph::open_graph,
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
    Cancel,
}

impl Panel {
    pub(super) fn beside(&mut self, project: &Path) {
        self.folder = project.parent().map(Path::to_owned);
        self.reset();
        self.slot = 0;
    }

    fn group_path(&self) -> PathBuf {
        let name = format!("material-{:02}.bsgraph", self.slot + 1);
        match &self.folder {
            Some(dir) => dir.join(name),
            None => resolve_scratch_file(&name),
        }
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
                self.graph_draft = Some(open_graph(&doc.write().map_err(|e| e.to_string())?)?);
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
                if matches!(name, "image.solid" | "image.blend") {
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
                let port = &g.node(id).ok_or("Missing node")?.inputs[index].name;
                let cmd = if g.source_of(id, port).is_some() {
                    "graph_rewire"
                } else {
                    "graph_connect"
                };
                let port = port.clone();
                self.graph_script(&[cmd, &from.0.to_string(), &id.0.to_string(), &port])?;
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
                let (id, key, value) =
                    panel.parameter(g).ok_or("Select a solid or blend header")?;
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
                let draft = self
                    .graph_draft
                    .as_mut()
                    .ok_or("Start a draft before inserting a group")?;
                let first = draft.graph().node_count();
                panel.marked = groups::insert(draft, &slot)?;
                panel.selected = panel.marked.first().copied();
                panel.page = first / PAGE;
                return Ok(format!(
                    "Inserted {} nodes as one edit. Wire the exposed sockets.",
                    panel.marked.len()
                ));
            }
            A::Cancel => {}
        }
        Ok("Choose OUT, then an input. Select a node header to adjust its value.".into())
    }
}
