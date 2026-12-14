//! Host script adapter for bounded hero image documents. A draft may be
//! incomplete, but only a fully wired, self-contained graph can be assigned.
use crate::{DesktopStudioApp, ProceduralTextureGraph, session::SOURCE};
use nodegraph::{
    document::GraphDocument,
    graph::{Graph, NodeId, Position},
    kind::KindRegistry,
    kinds::image,
    subgraph::{AssetSource, SubgraphError},
    value::Value,
};
use std::collections::BTreeSet;

const EMPTY: &str = "schema=1\nkind=graph\nnodes\nedges\n";
pub(super) const MAX_NODES: usize = 64;
pub(super) const MAX_BYTES: usize = 16 * 1024;

struct NoAssets;
impl AssetSource for NoAssets {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        Err(SubgraphError::MissingAsset { path: path.into() })
    }
}

fn kind(name: &str) -> Result<(), String> {
    match name {
        "image.solid" | "image.gradient" | "image.blur" | "image.invert" | "image.blend" => Ok(()),
        _ => Err(format!("unsupported hero node kind {name}")),
    }
}

fn id(s: &str) -> Result<NodeId, String> {
    s.parse::<u64>()
        .ok()
        .filter(|v| *v < MAX_NODES as u64)
        .map(NodeId)
        .ok_or_else(|| format!("invalid or out-of-range graph node ID {s}"))
}

fn scalar(s: &str) -> Result<Value, String> {
    s.parse()
        .ok()
        .filter(|f| (0.0..=1.0).contains(f))
        .map(Value::F64)
        .ok_or_else(|| "expected graph parameter in [0,1]".into())
}

pub(crate) fn open_graph(text: &str) -> Result<GraphDocument, String> {
    if text.len() > MAX_BYTES
        || !text.starts_with("schema=1\nkind=graph\nnodes\n")
        || text.lines().count() > 4 + 3 * MAX_NODES
    {
        return Err("expected a bounded standalone image graph".into());
    }
    parse_image(text)?;
    GraphDocument::open(text, &NoAssets, &image::register).map_err(|e| format!("graph open: {e}"))
}

pub(super) fn parse_image(text: &str) -> Result<Graph, String> {
    // GraphDocument resolves referenced assets before parsing. Parse against
    // plain image kinds first, without even a directory for an asset reader.
    let mut registry = KindRegistry::new();
    image::register(&mut registry).map_err(|e| format!("image registry: {e:?}"))?;
    let parsed = nodegraph::format::parse(text, &registry)
        .map_err(|e| format!("invalid image graph: {e:?}"))?;
    for (node, n) in parsed.nodes() {
        kind(&n.type_name)?;
        if node.0 >= MAX_NODES as u64 {
            return Err("image node ID exceeds limit".into());
        }
        for (key, value) in &n.params {
            match (key.as_str(), value) {
                ("width" | "height", Value::Int(64)) => {}
                ("factor" | "value", Value::F64(f)) if (0.0..=1.0).contains(f) => {}
                _ => return Err(format!("invalid hero parameter {key} for node {}", node.0)),
            }
        }
    }
    Ok(parsed)
}

fn validate_roles(graph: &Graph, output: NodeId, solid: NodeId) -> Result<(), String> {
    if !graph
        .node(output)
        .is_some_and(|n| n.type_name == "image.blend")
        || !graph
            .node(solid)
            .is_some_and(|n| n.type_name == "image.solid")
    {
        return Err("graph_assign needs an output blend and a solid source".into());
    }
    let mut visited = BTreeSet::new();
    let mut pending = vec![output];
    while let Some(node) = pending.pop() {
        if visited.insert(node) {
            for input in &graph.node(node).ok_or("missing graph node")?.inputs {
                let wire = graph
                    .source_of(node, &input.name)
                    .ok_or_else(|| format!("unconnected input {}.{}", node.0, input.name))?;
                pending.push(wire.from);
            }
        }
    }
    if visited.len() != graph.node_count() {
        return Err("every node must feed the assigned blend".into());
    }
    Ok(())
}

impl ProceduralTextureGraph {
    pub(crate) fn authored(
        text: &str,
        blend_node: NodeId,
        solid_node: NodeId,
    ) -> Result<Self, String> {
        let document = open_graph(text)?;
        validate_roles(document.graph(), blend_node, solid_node)?;
        Ok(Self {
            document,
            blend_node,
            solid_node,
            authored: true,
            applied_tint: None,
        })
    }
}

fn add(
    doc: &mut GraphDocument,
    name: &str,
    x: &str,
    y: &str,
    params: &[&str],
) -> Result<NodeId, String> {
    kind(name)?;
    if doc.graph().node_count() >= MAX_NODES {
        return Err("hero graph limit is 64 nodes".into());
    }
    let coord = |s: &str| {
        s.parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or("invalid node position")
    };
    let position = Position {
        x: coord(x)?,
        y: coord(y)?,
    };
    let args = match (name, params) {
        ("image.gradient", []) => vec![Value::Int(64), Value::Int(64)],
        ("image.solid", [v]) => vec![Value::Int(64), Value::Int(64), scalar(v)?],
        ("image.blend", [v]) => vec![scalar(v)?],
        ("image.blur" | "image.invert", []) => vec![],
        _ => return Err(format!("wrong parameter count for {name}")),
    };
    doc.edit(|e| {
        let added = e.add_node(name, args, position)?;
        if added.0 >= MAX_NODES as u64 {
            return Err(nodegraph::graph::GraphError::IdsExhausted.into());
        }
        Ok(added)
    })
    .map_err(|e| e.to_string())
}

impl DesktopStudioApp {
    pub(super) fn assign_material(&mut self, output: NodeId, solid: NodeId) -> Result<(), String> {
        let draft = self
            .graph_draft
            .as_ref()
            .ok_or("graph_new required before graph_assign")?;
        let source = draft.write().map_err(|e| e.to_string())?;
        // Assignment starts a new undo boundary. Replaying draft commands
        // backwards must never expose a half-wired graph to the live renderer.
        let mut next = ProceduralTextureGraph::authored(&source, output, solid)?;
        let paint = &mut self.workspace.interactive.paint;
        let db = &mut self.workspace.context.doc.db;
        paint.check_source(db)?;
        let base = next.base_pixels(Some(paint.brush_color))?;
        if !self.proc_graph.authored {
            let prior = self.proc_graph.base_pixels(self.proc_graph.applied_tint)?;
            paint.start_layer();
            if paint.pixels != prior {
                let painted = std::mem::replace(&mut paint.pixels, prior);
                paint.snapshot();
                for (i, pixel) in painted.iter().enumerate() {
                    if paint.pixels[i] != *pixel {
                        paint.mark_override(i);
                    }
                }
                paint.pixels = painted;
            }
        }
        paint.rebase_paint(&base);
        paint.commit_to_asset_db(db)?;
        self.proc_graph = next;
        self.graph_draft = None;
        self.workspace.context.selected_uri = Some(SOURCE.into());
        self.show_authored_hero();
        Ok(())
    }

    pub(crate) fn show_authored_hero(&mut self) {
        let result = self
            .workspace
            .interactive
            .paint
            .bind_dcc_preview(&mut self.workspace.context.doc.db)
            .and_then(|()| self.load_hero_mesh_to_visbuffer().map(|_| ()));
        if let Err(e) = result {
            self.mode_status = format!("Graph committed, DCC preview stale: {e}");
        }
    }

    pub(crate) fn check_graph_edit(&self) -> Result<(), String> {
        if self.graph_draft.is_some() {
            return Err("assign or abort the graph draft first".into());
        }
        if self.proc_graph.authored {
            self.workspace
                .interactive
                .paint
                .check_source(&self.workspace.context.doc.db)?;
        }
        Ok(())
    }

    pub(crate) fn graph_script(&mut self, tokens: &[&str]) -> Result<Option<String>, String> {
        match tokens {
            ["graph_new"] => {
                if self.graph_draft.is_some() {
                    return Err("assign or abort the existing draft".into());
                }
                self.graph_draft = Some(open_graph(EMPTY)?);
            }
            ["graph_abort"] => {
                self.graph_draft.take().ok_or("no graph draft")?;
            }
            ["graph_assign", out, solid] => self.assign_material(id(out)?, id(solid)?)?,
            ["query", "graph"] => {
                let doc = self
                    .graph_draft
                    .as_ref()
                    .unwrap_or(&self.proc_graph.document);
                return doc.write().map(Some).map_err(|e| e.to_string());
            }
            ["graph_undo"] | ["graph_redo"] => {
                let undo = tokens[0] == "graph_undo";
                let moved = if let Some(doc) = self.graph_draft.as_mut() {
                    if undo { doc.undo() } else { doc.redo() }.map_err(|e| e.to_string())?
                } else if undo {
                    self.undo_procedural_nodegraph()?
                } else {
                    self.redo_procedural_nodegraph()?
                };
                if !moved {
                    return Err("graph history is empty".into());
                }
            }
            _ => {
                let live = self.graph_draft.is_none();
                if live {
                    if !self.proc_graph.authored {
                        return Err("graph_new required to author a graph".into());
                    }
                    self.check_graph_edit()?;
                }
                let doc = self
                    .graph_draft
                    .as_mut()
                    .unwrap_or(&mut self.proc_graph.document);
                match tokens {
                    ["graph_add", name, x, y, params @ ..] if !live => {
                        return add(doc, name, x, y, params).map(|node| Some(node.0.to_string()));
                    }
                    ["graph_disconnect", to, port] if !live => {
                        let to = id(to)?;
                        doc.edit(|e| e.disconnect(to, port))
                            .map_err(|e| e.to_string())?;
                    }
                    ["graph_connect" | "graph_rewire", from, to, port] => {
                        let (from, to) = (id(from)?, id(to)?);
                        let replace = tokens[0] == "graph_rewire";
                        if live {
                            let mut candidate = doc.graph().clone();
                            if replace {
                                candidate.disconnect(to, port).map_err(|e| e.to_string())?;
                            }
                            candidate
                                .connect(from, "out", to, port)
                                .map_err(|e| e.to_string())?;
                            validate_roles(
                                &candidate,
                                self.proc_graph.blend_node,
                                self.proc_graph.solid_node,
                            )?;
                        }
                        doc.edit(|e| {
                            if replace {
                                e.disconnect(to, port)?;
                            }
                            e.connect(from, "out", to, port)
                        })
                        .map_err(|e| e.to_string())?;
                    }
                    ["graph_set", node, key @ ("value" | "factor"), v] => {
                        doc.set_param(id(node)?, key, scalar(v)?)
                            .map_err(|e| e.to_string())?;
                    }
                    _ => {
                        return Err(format!(
                            "unsupported graph command or arguments: {}",
                            tokens[0]
                        ));
                    }
                }
                if live {
                    self.refresh_canvas_from_proc_graph(tokens[0])?;
                }
            }
        }
        Ok(None)
    }
}
