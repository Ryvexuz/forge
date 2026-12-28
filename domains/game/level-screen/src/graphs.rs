//! Animation graphs of the objects in the level.

use std::path::Path;

use game_editor::commands::{Step, changes};
use game_editor::session::Session;
use live_link::level_document::Animation;

use crate::beside::free_path;
use crate::inspector::asset_path;

/// The model of an object that moves by the graph, or of the selected one.
pub fn figure_for(session: &Session, path: &str) -> Option<String> {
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
    let ids: Vec<u64> = session.editor.selection().iter().copied().collect();
    let step = Step::once("Make Animation Graph");
    let done = changes::change_components(session, step, &ids, |_, parts| {
        if let Some(model) = &mut parts.model {
            model.animation = Some(Animation::Graph(path.to_owned()));
        }
    });
    done.map_err(|e| e.to_string())
}

/// A name for a new graph beside the model: `models/hero.glb` gives
/// `models/hero.bsanim`.
pub fn name_beside(root: &Path, model: &str) -> String {
    let stem = model.rsplit_once('.').map_or(model, |(stem, _)| stem);
    free_path(root, stem, graph_screen::ENDING)
}
