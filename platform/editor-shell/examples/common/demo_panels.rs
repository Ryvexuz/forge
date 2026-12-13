//! Shared deterministic demo core and 6 panel providers for `shell_bench`, `shell_live`, and `plugin_check`.

#![allow(dead_code)]

use editor_shell::dock::{DockTree, PanelId, Rect, SplitDir, RATIO_SCALE};
use editor_shell::layout_file::Layout;
use editor_shell::mode::{ModeDescriptor, Workspace};
use editor_shell::panel::{PanelProvider, RegisteredProvider};
use editor_shell::protocol::{
    CoreEdit, CoreValue, DrawCmd, DrawList, PanelInputMsg, PanelOutputMsg,
};
use editor_shell::services::{
    CoreAccess, CoreEditError, PropertyDescriptor, PropertyType, WireframeEdge,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct DemoCore {
    pub revision: u64,
    pub selected: Option<u64>,
    pub objects: BTreeMap<u64, BTreeMap<String, (PropertyType, CoreValue, bool)>>,
    pub outliner_names: Vec<(u64, String)>,
    pub edges: Vec<WireframeEdge>,
    pub logs: Vec<String>,
    pub copy_calls: AtomicU64,
}

impl DemoCore {
    pub fn new(seed: u64) -> Self {
        let mut objects = BTreeMap::new();
        let mut outliner_names = Vec::with_capacity(10_000);
        for id in 1..=10_000u64 {
            outliner_names.push((id, format!("node_{id:05}")));
            if id <= 50 {
                let mut props = BTreeMap::new();
                for p in 0..200 {
                    let key = format!("prop_{p}");
                    let val = match p % 4 {
                        0 => (
                            PropertyType::Float,
                            CoreValue::Float(((p as u64 ^ seed) % 100) as f64 * 0.25),
                            true,
                        ),
                        1 => (PropertyType::Int, CoreValue::Int(p as i64), true),
                        2 => (PropertyType::Bool, CoreValue::Bool((p + id as usize).is_multiple_of(2)), true),
                        _ => (
                            PropertyType::Text,
                            CoreValue::Text(format!("item_{id}_{p}")),
                            true,
                        ),
                    };
                    props.insert(key, val);
                }
                objects.insert(id, props);
            }
        }

        let mut edges = Vec::with_capacity(1000);
        let mut rng = seed ^ 0x9e37_79b9_7f4a_7c15;
        for _ in 0..1000 {
            rng = lcg(rng);
            let x0 = (rng % 400) as i32;
            rng = lcg(rng);
            let y0 = (rng % 300) as i32;
            rng = lcg(rng);
            let x1 = (rng % 400) as i32;
            rng = lcg(rng);
            let y1 = (rng % 300) as i32;
            edges.push(WireframeEdge { x0, y0, x1, y1 });
        }

        let logs = (0..10_000)
            .map(|i| format!("[{i:05}] frame tick steady"))
            .collect();

        Self {
            revision: 1,
            selected: Some(1),
            objects,
            outliner_names,
            edges,
            logs,
            copy_calls: AtomicU64::new(0),
        }
    }

    fn validate_edit(&self, index: usize, edit: &CoreEdit) -> Result<(), CoreEditError> {
        match edit {
            CoreEdit::SelectObject { object_id } => {
                if *object_id == 0 || *object_id > 10_000 {
                    return Err(CoreEditError::UnknownObject {
                        index,
                        id: *object_id,
                    });
                }
                Ok(())
            }
            CoreEdit::SetProperty {
                object_id,
                key,
                value,
            } => {
                let props = self
                    .objects
                    .get(object_id)
                    .ok_or(CoreEditError::UnknownObject {
                        index,
                        id: *object_id,
                    })?;
                let (ty, _, editable) =
                    props.get(key).ok_or_else(|| CoreEditError::UnknownProperty {
                        index,
                        id: *object_id,
                        key: key.clone(),
                    })?;
                if !*editable {
                    return Err(CoreEditError::ReadOnly {
                        index,
                        key: key.clone(),
                    });
                }
                match (ty, value) {
                    (PropertyType::Bool, CoreValue::Bool(_)) => Ok(()),
                    (PropertyType::Int, CoreValue::Int(_)) => Ok(()),
                    (PropertyType::Float, CoreValue::Float(v)) => {
                        if !v.is_finite() {
                            return Err(CoreEditError::NonFiniteFloat {
                                index,
                                key: key.clone(),
                            });
                        }
                        Ok(())
                    }
                    (PropertyType::Text, CoreValue::Text(_)) => Ok(()),
                    (PropertyType::Id, CoreValue::Id(id)) if *id >= 1 && *id <= 10_000 => Ok(()),
                    _ => Err(CoreEditError::TypeMismatch {
                        index,
                        key: key.clone(),
                        expected: format!("{ty:?}"),
                        got: format!("{value:?}"),
                    }),
                }
            }
        }
    }
}

impl CoreAccess for DemoCore {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn content_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |hash: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *hash ^= b as u64;
                *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        mix(&mut h, &self.revision.to_le_bytes());
        mix(&mut h, &self.selected.unwrap_or(0).to_le_bytes());
        for (id, props) in &self.objects {
            mix(&mut h, &id.to_le_bytes());
            for (k, (_, v, _)) in props {
                mix(&mut h, k.as_bytes());
                match v {
                    CoreValue::Bool(b) => mix(&mut h, &[u8::from(*b)]),
                    CoreValue::Int(i) => mix(&mut h, &i.to_le_bytes()),
                    CoreValue::Float(f) => mix(&mut h, &f.to_bits().to_le_bytes()),
                    CoreValue::Text(s) => mix(&mut h, s.as_bytes()),
                    CoreValue::Id(x) => mix(&mut h, &x.to_le_bytes()),
                }
            }
        }
        h
    }

    fn selected_id(&self) -> Option<u64> {
        self.selected
    }

    fn object_exists(&self, id: u64) -> bool {
        (1..=10_000).contains(&id)
    }

    fn wireframe_edges(&self, _id: u64, out: &mut Vec<WireframeEdge>) {
        out.extend_from_slice(&self.edges);
    }

    fn properties_for(&self, id: u64) -> Vec<PropertyDescriptor> {
        let Some(props) = self.objects.get(&id) else {
            return Vec::new();
        };
        props
            .iter()
            .map(|(k, (ty, val, ed))| PropertyDescriptor {
                object_id: id,
                key: k.clone(),
                ty: ty.clone(),
                value: val.clone(),
                editable: *ed,
            })
            .collect()
    }

    fn outliner_count(&self) -> usize {
        self.outliner_names.len()
    }

    fn outliner_range(&self, start: usize, count: usize, out: &mut Vec<(u64, String)>) {
        for (id, name) in self.outliner_names.iter().skip(start).take(count) {
            out.push((*id, name.clone()));
        }
    }

    fn log_count(&self) -> usize {
        self.logs.len()
    }

    fn log_range(&self, start: usize, count: usize, out: &mut Vec<String>) {
        for line in self.logs.iter().skip(start).take(count) {
            out.push(line.clone());
        }
    }

    fn apply_checked(&mut self, edits: &[CoreEdit]) -> Result<u64, CoreEditError> {
        if edits.is_empty() {
            return Err(CoreEditError::EmptyBatch);
        }
        for (idx, edit) in edits.iter().enumerate() {
            self.validate_edit(idx, edit)?;
        }
        for edit in edits {
            match edit {
                CoreEdit::SelectObject { object_id } => {
                    self.selected = Some(*object_id);
                }
                CoreEdit::SetProperty {
                    object_id,
                    key,
                    value,
                } => {
                    if let Some(props) = self.objects.get_mut(object_id)
                        && let Some((_, v, _)) = props.get_mut(key) {
                            *v = value.clone();
                        }
                }
            }
        }
        self.revision = self.revision.saturating_add(1);
        Ok(self.revision)
    }

    fn validate(&self) -> Result<(), String> {
        if let Some(sel) = self.selected
            && (sel == 0 || sel > 10_000) {
                return Err(format!("invalid selected id {sel}"));
            }
        for (id, props) in &self.objects {
            for (k, (ty, val, _)) in props {
                if let (PropertyType::Float, CoreValue::Float(f)) = (ty, val)
                    && !f.is_finite() {
                        return Err(format!("non-finite float in {id}.{k}"));
                    }
            }
        }
        Ok(())
    }

    fn copy_call_count(&self) -> u64 {
        self.copy_calls.load(Ordering::Relaxed)
    }

    fn snapshot_copy_forbidden(&self) -> Vec<u8> {
        self.copy_calls.fetch_add(1, Ordering::Relaxed);
        Vec::new()
    }
}

pub enum DemoPanelKind {
    Viewport,
    Inspector,
    Outliner,
    Log,
    Toolbar,
    Timeline,
}

pub struct DemoPanel {
    pub kind_name: String,
    pub variant: DemoPanelKind,
    scroll: BTreeMap<PanelId, usize>,
    pub edge_scratch: Vec<WireframeEdge>,
    pub outliner_scratch: Vec<(u64, String)>,
    pub log_scratch: Vec<String>,
}

impl DemoPanel {
    pub fn new(kind_name: impl Into<String>, variant: DemoPanelKind) -> Self {
        Self {
            kind_name: kind_name.into(),
            variant,
            scroll: BTreeMap::new(),
            edge_scratch: Vec::with_capacity(1024),
            outliner_scratch: Vec::with_capacity(64),
            log_scratch: Vec::with_capacity(64),
        }
    }
}

impl PanelProvider for DemoPanel {
    fn kind(&self) -> &str {
        &self.kind_name
    }

    fn on_input(&mut self, panel_id: PanelId, msg: &PanelInputMsg) -> Vec<PanelOutputMsg> {
        if let PanelInputMsg::Wheel { delta_y, .. } = msg {
            let row = self.scroll.entry(panel_id).or_default();
            if *delta_y < 0 {
                *row = row.saturating_add(1);
            } else if *delta_y > 0 {
                *row = row.saturating_sub(1);
            }
        }
        Vec::new()
    }

    fn draw(
        &mut self,
        panel_id: PanelId,
        core: &dyn CoreAccess,
        rect: Rect,
    ) -> Result<DrawList, String> {
        let mut commands = Vec::with_capacity(64);
        match self.variant {
            DemoPanelKind::Viewport => {
                commands.push(DrawCmd::Rect {
                    x: rect.x + 2,
                    y: rect.y + 2,
                    w: (rect.w - 4).max(0),
                    h: (rect.h - 4).max(0),
                    rgba: 0x161920ff,
                });
                self.edge_scratch.clear();
                let sel = core.selected_id().unwrap_or(1);
                core.wireframe_edges(sel, &mut self.edge_scratch);
                let rw = rect.w.max(1);
                let rh = rect.h.max(1);
                for edge in &self.edge_scratch {
                    commands.push(DrawCmd::Line {
                        x0: rect.x + (edge.x0 * rw / 400),
                        y0: rect.y + (edge.y0 * rh / 300),
                        x1: rect.x + (edge.x1 * rw / 400),
                        y1: rect.y + (edge.y1 * rh / 300),
                        rgba: 0x61af_efff,
                    });
                }
            }
            DemoPanelKind::Inspector => {
                let sel = core.selected_id().unwrap_or(1);
                let props = core.properties_for(sel);
                // The inspector submits the full list. The painter clips rows
                // outside the panel, as it does for viewport geometry.
                for (i, prop) in props.iter().enumerate() {
                    let ry = rect.y + 4 + (i as i32) * 18;
                    commands.push(DrawCmd::Rect {
                        x: rect.x + 4,
                        y: ry,
                        w: (rect.w - 8).max(0),
                        h: 16,
                        rgba: if i % 2 == 0 { 0x242832ff } else { 0x20242cff },
                    });
                    commands.push(DrawCmd::Glyphs {
                        x: rect.x + 8,
                        y: ry,
                        rgba: 0xdcdf_e4ff,
                        cells: prop.key.as_bytes().to_vec(),
                    });
                }
            }
            DemoPanelKind::Outliner => {
                let rows = (rect.h / 18).max(1) as usize;
                let total = core.outliner_count();
                let start = if total > rows { self.scroll.get(&panel_id).copied().unwrap_or(0) % (total - rows + 1) } else { 0 };
                self.outliner_scratch.clear();
                core.outliner_range(start, rows, &mut self.outliner_scratch);
                for (i, (_, name)) in self.outliner_scratch.iter().enumerate() {
                    let ry = rect.y + 4 + (i as i32) * 18;
                    commands.push(DrawCmd::Glyphs {
                        x: rect.x + 8,
                        y: ry,
                        rgba: 0x98c3_79ff,
                        cells: name.as_bytes().to_vec(),
                    });
                }
            }
            DemoPanelKind::Log => {
                let rows = (rect.h / 18).max(1) as usize;
                let total = core.log_count();
                let start = if total > rows { self.scroll.get(&panel_id).copied().unwrap_or(0) % (total - rows + 1) } else { 0 };
                self.log_scratch.clear();
                core.log_range(start, rows, &mut self.log_scratch);
                for (i, line) in self.log_scratch.iter().enumerate() {
                    let ry = rect.y + 4 + (i as i32) * 18;
                    commands.push(DrawCmd::Glyphs {
                        x: rect.x + 8,
                        y: ry,
                        rgba: 0xe5c0_7bff,
                        cells: line.as_bytes().to_vec(),
                    });
                }
            }
            DemoPanelKind::Toolbar => {
                let btn_w = ((rect.w - 24) / 4).max(12);
                for i in 0..4 {
                    commands.push(DrawCmd::Rect {
                        x: rect.x + 4 + i * (btn_w + 4),
                        y: rect.y + 4,
                        w: btn_w,
                        h: (rect.h - 8).max(8),
                        rgba: 0x3b4252ff,
                    });
                }
            }
            DemoPanelKind::Timeline => {
                commands.push(DrawCmd::Rect {
                    x: rect.x + 4,
                    y: rect.y + 6,
                    w: (rect.w - 8).max(0),
                    h: (rect.h - 12).max(4),
                    rgba: 0x2e3440ff,
                });
                let step = (rect.w / 10).max(8);
                let mut x = rect.x + 8;
                while x < rect.x + rect.w - 4 {
                    commands.push(DrawCmd::Line {
                        x0: x,
                        y0: rect.y + 4,
                        x1: x,
                        y1: rect.y + rect.h - 4,
                        rgba: 0x88c0_d0ff,
                    });
                    x += step;
                }
            }
        }
        Ok(DrawList { commands })
    }

    fn state(&self, panel_id: PanelId) -> Vec<u8> {
        (self.scroll.get(&panel_id).copied().unwrap_or(0) as u64).to_le_bytes().to_vec()
    }

    fn restore_state(&mut self, panel_id: PanelId, bytes: &[u8]) {
        if bytes.len() == 8 {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(bytes);
            self.scroll.insert(panel_id, u64::from_le_bytes(arr) as usize);
        }
    }
}

pub fn build_demo_tree(panel_count: usize, kind_prefix: &str, seed: u64) -> DockTree {
    let kinds = [
        "viewport",
        "inspector",
        "outliner",
        "log",
        "toolbar",
        "timeline",
    ];
    let first_kind = format!("{kind_prefix}.{}", kinds[0]);
    let mut tree = DockTree::new_single(first_kind, Vec::new()).expect("valid initial tree");
    let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
    for i in 1..panel_count {
        rng = lcg(rng);
        let rects = tree.rects(1920, 1080).unwrap_or_default();
        let (target, dir) = if let Some((id, r)) = rects
            .into_iter()
            .max_by_key(|(_, r)| (r.w as i64) * (r.h as i64))
        {
            let dir = if r.w >= r.h {
                SplitDir::Horizontal
            } else {
                SplitDir::Vertical
            };
            (id, dir)
        } else {
            let ids = tree.panel_ids();
            (ids[(rng as usize) % ids.len()], SplitDir::Horizontal)
        };
        let ratio = RATIO_SCALE / 2;
        // For 20 panels, the last eight repeat only the four heavy providers.
        let cycle = if panel_count == 20 && i >= 12 { 4 } else { kinds.len() };
        let kind = format!("{kind_prefix}.{}", kinds[i % cycle]);
        let _ = tree.split(target, dir, ratio, kind, vec![i as u8]);
    }
    tree
}

pub fn register_demo_workspace(panels_per_mode: usize, seed: u64) -> Workspace {
    let modes = ["model", "render", "engine"];
    let perspectives: Vec<(String, DockTree)> = modes
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            (
                (*m).to_string(),
                build_demo_tree(panels_per_mode, m, seed.wrapping_add(idx as u64 * 17)),
            )
        })
        .collect();

    let layout = Layout {
        active_mode: "model".to_string(),
        perspectives,
    };
    let mut ws = Workspace::new(layout, editor_shell::theme::Theme::default());

    for m in modes {
        let kinds = [
            (format!("{m}.viewport"), DemoPanelKind::Viewport),
            (format!("{m}.inspector"), DemoPanelKind::Inspector),
            (format!("{m}.outliner"), DemoPanelKind::Outliner),
            (format!("{m}.log"), DemoPanelKind::Log),
            (format!("{m}.toolbar"), DemoPanelKind::Toolbar),
            (format!("{m}.timeline"), DemoPanelKind::Timeline),
        ];
        let kind_names: Vec<String> = kinds.iter().map(|(k, _)| k.clone()).collect();
        ws.registry
            .register(
                format!("builtin.{m}"),
                ModeDescriptor {
                    id: m.to_string(),
                    name: m.to_string(),
                    group: format!("group.{m}"),
                    panel_kinds: kind_names,
                    tool_ids: vec![format!("{m}.select")],
                },
                None,
            )
            .expect("register demo mode");
        for (kind, variant) in kinds {
            ws.register_provider(RegisteredProvider::new(
                format!("builtin.{m}"),
                Box::new(DemoPanel::new(kind, variant)),
            ));
        }
    }
    ws.registry.select("model").expect("select model");
    ws
}

pub fn lcg(state: u64) -> u64 {
    state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
}

pub fn resolve_asset_path(arg: &str) -> PathBuf {
    let p = Path::new(arg);
    if p.is_absolute() || p.exists() {
        return p.to_path_buf();
    }
    let from_manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join(p);
    if from_manifest.exists() {
        return from_manifest;
    }
    p.to_path_buf()
}

pub fn resolve_scratch_output(arg: &str) -> PathBuf {
    let p = Path::new(arg);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    for var in ["FORGE_SCRATCH_DIR", "BROADSWORD_SCRATCH_DIR", "CARGO_TARGET_TMPDIR"] {
        if let Some(val) = std::env::var_os(var)
            && !val.is_empty() {
                return PathBuf::from(val).join(p);
            }
    }
    std::env::temp_dir().join("forge-scratch").join(p)
}

/// One mouse move and a one-row wheel event for each independent log.
pub fn bench_inputs(
    ws: &Workspace,
    rng: u64,
    width: u32,
    height: u32,
    wheel: i32,
) -> Vec<(Option<PanelId>, PanelInputMsg)> {
    let mut inputs = vec![(None, PanelInputMsg::MouseMove {
        x: (rng % width as u64) as i32,
        y: ((rng >> 16) % height as u64) as i32,
    })];
    if let Some(tree) = ws.layout.active_tree() {
        for id in tree.panel_ids() {
            if tree.find_panel(id).is_some_and(|slot| slot.kind.ends_with(".log")) {
                inputs.push((Some(id), PanelInputMsg::Wheel {
                    delta_x: 0, delta_y: wheel, x: 100, y: 100,
                }));
            }
        }
    }
    inputs
}

/// Persist scroll positions for the built-in demo views. Opaque slots and
/// dormant providers keep the original bytes.
pub fn save_demo_layout(ws: &Workspace) -> String {
    let mut layout = ws.layout.clone();
    for (_, tree) in &mut layout.perspectives {
        for id in tree.panel_ids() {
            let slot = tree.find_panel_mut(id).expect("existing panel");
            if (slot.kind.ends_with(".log") || slot.kind.ends_with(".outliner"))
                && let Some(provider) = ws.providers.get(&slot.kind)
            {
                slot.state = provider.provider.state(id);
            }
        }
    }
    editor_shell::layout_file::save(&layout)
}

pub fn load_demo_layout(ws: &mut Workspace, text: &str) -> Result<(), String> {
    let layout = editor_shell::layout_file::load(text).map_err(|e| e.to_string())?;
    ws.registry.select(&layout.active_mode).map_err(|e| e.to_string())?;
    for (_, tree) in &layout.perspectives {
        for id in tree.panel_ids() {
            let slot = tree.find_panel(id).expect("existing panel");
            if (slot.kind.ends_with(".log") || slot.kind.ends_with(".outliner"))
                && let Some(provider) = ws.providers.get_mut(&slot.kind)
            {
                provider.provider.restore_state(id, &slot.state);
            }
        }
    }
    ws.layout = layout;
    Ok(())
}
