//! Minds that are open beside the level: what they can name, and what goes on in the game that
//! plays.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::SystemTime;

use game_editor::session::Session;
use game_runtime::world::Game;
use live_link::level_document::AssetKind;
use mind_screen::{Available, MindScreen, Watch};
use studio_ui::Ui;

use crate::inspector::asset_path;

/// The functions of a script, as of when it was written.
#[derive(Default)]
struct Read {
    file: PathBuf,
    at: Option<SystemTime>,
    tasks: Vec<String>,
}

#[derive(Default)]
pub struct Thinking {
    scripts: Vec<Read>,
}

/// The mind of the selected object.
pub fn of_selection(session: &Session) -> Option<String> {
    let editor = &session.editor;
    let parts = editor.components(*editor.selection().first()?)?;
    Some(asset_path(editor.level(), parts.mind.as_ref()?))
}

/// The global functions of a script that a mind can begin. Those that the game calls by itself are
/// none.
fn tasks_of(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        let name = match line.strip_prefix("function ") {
            Some(rest) => rest.split_once('(')?.0,
            None => {
                let (name, value) = line.split_once('=')?;
                value.trim_start().strip_prefix("function")?;
                name
            }
        };
        let name = name.trim();
        let fits = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let is_name = !name.is_empty() && name.chars().all(fits);
        (is_name && !game_script::is_hook(name)).then_some(name)
    })
}

impl Thinking {
    /// The scripts are read again only after they were written.
    fn tasks(&mut self, files: Vec<PathBuf>) -> Vec<String> {
        self.scripts.retain(|read| files.contains(&read.file));
        for file in files {
            let written = file.metadata().and_then(|data| data.modified());
            let at = written.ok();
            let known = self.scripts.iter().position(|read| read.file == file);
            if known.is_some_and(|known| self.scripts[known].at == at) {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let tasks = tasks_of(&text).map(str::to_owned).collect();
            let read = Read { file, at, tasks };
            match known {
                Some(known) => self.scripts[known] = read,
                None => self.scripts.push(read),
            }
        }
        let all: BTreeSet<&String> = self.scripts.iter().flat_map(|read| &read.tasks).collect();
        all.into_iter().cloned().collect()
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        mind: &mut MindScreen,
        session: &Session,
        minds: &[String],
        game: Option<&Game>,
    ) {
        let editor = &session.editor;
        let level = editor.level();
        // What all the objects have that go by this mind. A mind that is only a part of others has
        // none, and then everything counts.
        let path = mind.path().to_owned();
        let all: Vec<_> = (editor.objects())
            .filter_map(|id| editor.components(id))
            .filter(|parts| parts.mind.is_some())
            .collect();
        let own = |mind: &Option<String>| {
            (mind.as_ref()).is_some_and(|asset| asset_path(level, asset) == path)
        };
        let used = all.iter().any(|parts| own(&parts.mind));
        let (mut clips, mut scripts) = (BTreeSet::new(), BTreeSet::new());
        for parts in all.iter().filter(|parts| !used || own(&parts.mind)) {
            let rig = (parts.model.as_ref()).and_then(|model| session.model(&model.asset));
            if let Some(rig) = rig.and_then(|model| model.rig.as_ref()) {
                clips.extend(rig.clip_names());
            }
            if let Some(script) = &parts.script {
                scripts.insert(session.root().join(asset_path(level, &script.asset)));
            }
        }
        let sounds = level.assets.iter();
        let sounds = sounds.filter(|(_, asset)| asset.kind == AssetKind::Sound);
        let available = Available {
            minds,
            clips: &clips.into_iter().collect::<Vec<_>>(),
            sounds: &sounds.map(|(name, _)| name.clone()).collect::<Vec<_>>(),
            tasks: &self.tasks(scripts.into_iter().collect()),
        };

        let assets = level.assets.iter();
        let asset = assets.filter(|(_, asset)| asset.kind == AssetKind::Mind);
        let asset = asset.filter(|(_, asset)| asset.path == path);
        let asset = asset.map(|(name, _)| name.as_str()).next();
        let playing = game.and_then(|game| Some((game.world(), asset?)));
        let characters = playing.map_or_else(Vec::new, |(world, asset)| world.who_thinks(asset));
        let shown = characters.iter();
        let shown = shown
            .clone()
            .find(|(_, name)| Some(name.as_str()) == mind.wanted())
            .or_else(|| characters.first());
        let watch = playing.zip(shown).and_then(|((world, asset), (id, name))| {
            let report = world.watch_mind(*id, asset)?;
            Some(Watch {
                name: name.clone(),
                nodes: report.nodes,
                known: report.known,
            })
        });
        mind.watch(watch);
        let names: Vec<String> = characters.into_iter().map(|(_, name)| name).collect();
        mind.show(ui, available, &names);
    }
}

#[cfg(test)]
mod tests {
    use super::tasks_of;

    #[test]
    fn a_mind_can_begin_the_functions_that_a_script_has_for_itself() {
        let text = "local function inner() end\nfunction strike(power)\nend\nreload = function()\n\
                    end\nfunction start()\nend\nspeed = 4\nfunction tools.cut() end\n\
                    \tfunction nested() end\nif a == function_b then end\n";
        assert_eq!(tasks_of(text).collect::<Vec<_>>(), ["strike", "reload"]);
    }
}
