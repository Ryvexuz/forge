//! Animation graphs that are open beside the level, each in a panel.

use std::collections::BTreeMap;
use std::path::Path;

use game_editor::session::Session;
use graph_screen::GraphScreen;
use live_link::level_document::{Animation, AssetKind};
use studio_ui::{TextureId, Ui};

use crate::inspector::{Files, asset_path};

const PANEL: &str = "graph:";

#[derive(Default)]
pub struct Graphs {
    open: BTreeMap<String, GraphScreen>,
    /// Of the figure in the graph that shows.
    pub picture: Option<TextureId>,
    /// The graph that was shown in this frame.
    pub showing: Option<String>,
}

/// The panel for a graph file.
pub fn panel_of(path: &str) -> String {
    format!("{PANEL}{path}")
}

/// The graph file of a panel, if it is one for graphs.
pub fn path_of(panel: &str) -> Option<&str> {
    panel.strip_prefix(PANEL)
}

impl Graphs {
    pub fn get(&self, path: &str) -> Option<&GraphScreen> {
        self.open.get(path)
    }

    pub fn get_mut(&mut self, path: &str) -> Option<&mut GraphScreen> {
        self.open.get_mut(path)
    }

    pub fn all(&self) -> impl Iterator<Item = &GraphScreen> {
        self.open.values()
    }

    /// Open a graph, with the figure that uses it in the level.
    pub fn open(&mut self, session: &Session, path: &str) -> Result<(), String> {
        if self.open.contains_key(path) {
            return Ok(());
        }
        let mut screen = GraphScreen::open(session.root(), path)?;
        screen.try_on(figure_for(session, path));
        self.open.insert(path.to_owned(), screen);
        Ok(())
    }

    pub fn close(&mut self, path: &str) {
        self.open.remove(path);
    }

    /// Files with changes that are not saved.
    pub fn unsaved(&self) -> impl Iterator<Item = &str> {
        let open = self.open.values().filter(|graph| graph.is_dirty());
        open.map(GraphScreen::path)
    }

    pub fn save_all(&mut self) -> Result<(), String> {
        let mut open = self.open.values_mut().filter(|graph| graph.is_dirty());
        open.try_for_each(GraphScreen::save)
    }

    /// Another program may have changed files.
    pub fn refresh(&mut self) {
        self.open.values_mut().for_each(GraphScreen::refresh);
    }

    pub fn show(&mut self, ui: &mut Ui, path: &str, files: &Files) {
        let models = files.get(&AssetKind::Model).map_or(&[][..], Vec::as_slice);
        if let Some(graph) = self.open.get_mut(path) {
            ui.push_id(path, |ui| graph.show(ui, models, self.picture));
            self.showing = Some(path.to_owned());
        }
    }
}

/// The model of an object that moves by the graph, or of the selected one.
fn figure_for(session: &Session, path: &str) -> Option<String> {
    let editor = &session.editor;
    let level = editor.level();
    let uses = |id: &u64| {
        let parts = editor.components(*id)?;
        let model = parts.model.as_ref()?;
        match &model.animation {
            Some(Animation::Graph(asset)) if asset_path(level, asset) == path => {
                Some(model.asset.clone())
            }
            _ => None,
        }
    };
    let selected = || {
        let id = editor.selection().first()?;
        let model = editor.components(*id)?.model.as_ref()?.asset.clone();
        session.model(&model)?.rig.is_some().then_some(model)
    };
    let all: Vec<u64> = editor.objects().collect();
    let model = all.iter().find_map(uses).or_else(selected)?;
    Some(asset_path(level, &model))
}

/// The graph file of the selected object, if it has one.
pub fn of_selection(session: &Session) -> Option<String> {
    let editor = &session.editor;
    let parts = editor.components(*editor.selection().first()?)?;
    match &parts.model.as_ref()?.animation {
        Some(Animation::Graph(asset)) => Some(asset_path(editor.level(), asset)),
        _ => None,
    }
}

/// The model file of the selected object and its clips, for a new graph.
pub fn figure_of_selection(session: &Session) -> Option<(String, Vec<String>)> {
    let editor = &session.editor;
    let parts = editor.components(*editor.selection().first()?)?;
    let model = &parts.model.as_ref()?.asset;
    let clips = session.model(model)?.rig.as_ref()?.clip_names();
    let path = asset_path(editor.level(), model);
    (!clips.is_empty()).then_some((path, clips))
}

/// Make a graph for the selected object and let it follow that.
pub fn create(session: &mut Session, path: &str) -> Result<(), String> {
    let (_, clips) = figure_of_selection(session).ok_or("the object has no clips")?;
    graph_screen::create(session.root(), path, &clips)?;
    let label = "Make Animation Graph";
    // One step, whose number no control uses.
    let token = u64::MAX;
    let shown = |e: game_editor::level_edit::EditError| e.to_string();
    let asset = session.use_file(path, label, token).map_err(shown)?;
    let ids: Vec<u64> = session.editor.selection().iter().copied().collect();
    let done = session
        .editor
        .change_components(label, Some(token), &ids, |_, parts| {
            if let Some(model) = &mut parts.model {
                model.animation = Some(Animation::Graph(asset.clone()));
            }
        });
    done.map(|_| ()).map_err(shown)
}

/// A name for a new graph beside the model: `models/hero.glb` gives
/// `models/hero.bsanim`.
pub fn name_beside(root: &Path, model: &str) -> String {
    let stem = model.rsplit_once('.').map_or(model, |(stem, _)| stem);
    let free = |path: &String| root.join(path).symlink_metadata().is_err();
    let ending = graph_screen::ENDING;
    let first = format!("{stem}.{ending}");
    let mut numbered = (2..).map(|number| format!("{stem}_{number}.{ending}"));
    if free(&first) {
        first
    } else {
        numbered.find(free).unwrap_or(first)
    }
}
