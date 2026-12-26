//! Files with an editor of their own that are open beside the level, each in a
//! panel: animation graphs, sound banks, particle effects, decals, materials, minds, menus, texts,
//! scripts and cutscenes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use decal_screen::DecalScreen;
use effect_screen::EffectScreen;
use game_editor::level_edit::Viewport;
use game_editor::session::Session;
use game_runtime::world::Game;
use graph_screen::GraphScreen;
use live_link::level_document::AssetKind;
use material_screen::MaterialScreen;
use menu_screen::{Available, MenuScreen};
use mind_screen::MindScreen;
use preview_stage::{Scene, Sheet};
use script_screen::{ScriptScreen, Scripts, Wish};
use sequence_screen::{Around, SequenceScreen};
use sound_screen::{SoundScreen, Sounds};
use studio_ui::{Icon, TextureId, Ui};
use words::Book;
use words_screen::{FOLDER, WordsScreen};

use crate::cutscene::{LevelStage, Staging};
use crate::graphs;
use crate::inspector::Files;
use crate::thinking::Thinking;
use crate::wearing::Wearing;

const PANEL: &str = "file:";

/// What a file is changed with.
pub enum Editor {
    Graph(Box<GraphScreen>),
    Bank(Box<SoundScreen>),
    Effect(Box<EffectScreen>),
    Decal(Box<DecalScreen>),
    Material(Box<MaterialScreen>),
    Mind(Box<MindScreen>),
    Menu(Box<MenuScreen>),
    /// Of all languages at once.
    Words(Box<WordsScreen>),
    Script(Box<ScriptScreen>),
    Sequence(Box<SequenceScreen>),
}

/// The level behind the open files, for those that show themselves in it.
pub struct Level<'a> {
    pub session: &'a mut Session,
    pub viewport: &'a mut Viewport,
    pub staging: &'a mut Staging,
    pub wearing: &'a Wearing,
    pub scripts: &'a mut Scripts,
    /// The texts of the game.
    pub words: &'a Arc<Book>,
    /// The one that plays now.
    pub game: Option<&'a Game>,
}

impl Level<'_> {
    fn stage<'a>(&'a mut self, file: &'a str) -> LevelStage<'a> {
        LevelStage {
            session: self.session,
            viewport: self.viewport,
            staging: self.staging,
            wearing: self.wearing,
            file,
        }
    }
}

/// Calls the same function of every kind of editor.
macro_rules! each {
    ($editor:expr, $screen:ident => $call:expr) => {
        match $editor {
            Editor::Graph($screen) => $call,
            Editor::Bank($screen) => $call,
            Editor::Effect($screen) => $call,
            Editor::Decal($screen) => $call,
            Editor::Material($screen) => $call,
            Editor::Mind($screen) => $call,
            Editor::Menu($screen) => $call,
            Editor::Words($screen) => $call,
            Editor::Script($screen) => $call,
            Editor::Sequence($screen) => $call,
        }
    };
}

impl Editor {
    fn open(session: &Session, path: &str) -> Result<Self, String> {
        if path == FOLDER {
            let screen = WordsScreen::open(session.root(), session.path())?;
            return Ok(Self::Words(Box::new(screen)));
        }
        Ok(match kind_of(path) {
            Some(AssetKind::Animation) => {
                let mut screen = GraphScreen::open(session.root(), path)?;
                screen.try_on(graphs::figure_for(session, path));
                Self::Graph(Box::new(screen))
            }
            Some(AssetKind::SoundBank) => {
                Self::Bank(Box::new(SoundScreen::open(session.root(), path)?))
            }
            Some(AssetKind::Effect) => {
                Self::Effect(Box::new(EffectScreen::open(session.root(), path)?))
            }
            Some(AssetKind::Decal) => {
                Self::Decal(Box::new(DecalScreen::open(session.root(), path)?))
            }
            Some(AssetKind::Material) => {
                Self::Material(Box::new(MaterialScreen::open(session.root(), path)?))
            }
            Some(AssetKind::Mind) => Self::Mind(Box::new(MindScreen::open(session.root(), path)?)),
            Some(AssetKind::Screen) => {
                Self::Menu(Box::new(MenuScreen::open(session.root(), path)?))
            }
            Some(AssetKind::Script) => {
                Self::Script(Box::new(ScriptScreen::open(session.root(), path)?))
            }
            Some(AssetKind::Sequence) => {
                Self::Sequence(Box::new(SequenceScreen::open(session.root(), path)?))
            }
            _ => return Err(format!("`{path}` has no editor here")),
        })
    }

    pub fn is_dirty(&self) -> bool {
        each!(self, screen => screen.is_dirty())
    }

    pub fn undo_label(&self) -> Option<&str> {
        each!(self, screen => screen.undo_label())
    }

    pub fn redo_label(&self) -> Option<&str> {
        each!(self, screen => screen.redo_label())
    }

    pub fn save(&mut self) -> Result<(), String> {
        each!(self, screen => screen.save())
    }

    pub fn takes(&self, command: &str) -> bool {
        each!(self, screen => screen.takes(command))
    }

    pub fn command(&mut self, id: &str) {
        each!(self, screen => screen.command(id));
    }

    /// What its small 3D view shows, if it has one.
    fn scene(&self) -> Option<Scene<'_>> {
        match self {
            Self::Graph(graph) => graph.trial().scene(),
            Self::Bank(_)
            | Self::Menu(_)
            | Self::Mind(_)
            | Self::Words(_)
            | Self::Script(_)
            | Self::Sequence(_) => None,
            Self::Effect(effect) => effect.trial().scene(),
            Self::Decal(decal) => decal.trial().scene(),
            Self::Material(material) => material.trial().scene(),
        }
    }

    /// Its flat picture, if it has one.
    fn sheet(&self) -> Option<Sheet<'_>> {
        match self {
            Self::Menu(menu) => menu.sheet(),
            _ => None,
        }
    }

    fn refresh(&mut self) {
        each!(self, screen => screen.refresh());
    }
}

fn kind_of(path: &str) -> Option<AssetKind> {
    game_editor::session::kind_of(path)
}

/// The names that the level has for sounds, with their paths.
pub fn sound_names(session: &Session) -> BTreeMap<String, String> {
    let assets = session.editor.level().assets.iter();
    let sounds = assets.filter(|(_, asset)| asset.kind == AssetKind::Sound);
    sounds
        .map(|(name, asset)| (name.clone(), asset.path.clone()))
        .collect()
}

/// The panel for a file.
pub fn panel_of(path: &str) -> String {
    format!("{PANEL}{path}")
}

/// The file of a panel, if it is one for files.
pub fn path_of(panel: &str) -> Option<&str> {
    panel.strip_prefix(PANEL)
}

pub fn icon_of(path: &str) -> Icon {
    if path == FOLDER {
        return Icon::Letter;
    }
    kind_of(path).map_or(Icon::File, crate::inspector::file_icon)
}

/// A path that is still free, such as `sounds/house.bsbank` or
/// `sounds/house_2.bsbank`.
pub fn free_path(root: &Path, stem: &str, ending: &str) -> String {
    let free = |path: &String| root.join(path).symlink_metadata().is_err();
    let first = format!("{stem}.{ending}");
    let mut numbered = (2..).map(|number| format!("{stem}_{number}.{ending}"));
    if free(&first) {
        first
    } else {
        numbered.find(free).unwrap_or(first)
    }
}

#[derive(Default)]
pub struct Beside {
    open: BTreeMap<String, Editor>,
    /// Of the small 3D views and flat pictures, by the path of the file.
    pub pictures: BTreeMap<String, TextureId>,
    /// The files that were shown in this frame.
    pub showing: BTreeSet<String>,
    /// What the minds can name.
    thinking: Thinking,
}

impl Beside {
    pub fn get(&self, path: &str) -> Option<&Editor> {
        self.open.get(path)
    }

    pub fn get_mut(&mut self, path: &str) -> Option<&mut Editor> {
        self.open.get_mut(path)
    }

    /// Every open file by its path.
    pub fn all(&self) -> impl Iterator<Item = (&str, &Editor)> {
        self.open
            .iter()
            .map(|(path, editor)| (path.as_str(), editor))
    }

    pub fn open(&mut self, session: &Session, path: &str) -> Result<(), String> {
        if !self.open.contains_key(path) {
            let editor = Editor::open(session, path)?;
            self.open.insert(path.to_owned(), editor);
        }
        Ok(())
    }

    /// The texts of the game, if they are open.
    pub fn words(&self) -> Option<&Arc<Book>> {
        match self.open.get(FOLDER)? {
            Editor::Words(words) => Some(words.book()),
            _ => None,
        }
    }

    /// What there is to see in the small 3D views of this frame.
    pub fn scenes(&self) -> impl Iterator<Item = (&str, Scene<'_>)> {
        self.showing.iter().filter_map(|path| {
            let scene = self.open.get(path)?.scene()?;
            Some((path.as_str(), scene))
        })
    }

    /// What there is on the flat pictures of this frame.
    pub fn sheets(&self) -> impl Iterator<Item = (&str, Sheet<'_>)> {
        self.showing.iter().filter_map(|path| {
            let sheet = self.open.get(path)?.sheet()?;
            Some((path.as_str(), sheet))
        })
    }

    /// The scripts that are open.
    pub fn scripts(&mut self) -> BTreeMap<String, &mut ScriptScreen> {
        let open = self.open.iter_mut().filter_map(|(path, editor)| {
            let Editor::Script(script) = editor else {
                return None;
            };
            Some((path.clone(), &mut **script))
        });
        open.collect()
    }

    pub fn close(&mut self, path: &str) {
        self.open.remove(path);
    }

    /// Files with changes that are not saved.
    pub fn unsaved(&self) -> impl Iterator<Item = &str> {
        let open = self.open.iter().filter(|(_, editor)| editor.is_dirty());
        open.map(|(path, _)| path.as_str())
    }

    pub fn save_all(&mut self) -> Result<(), String> {
        let mut open = self.open.values_mut().filter(|editor| editor.is_dirty());
        open.try_for_each(Editor::save)
    }

    /// Where scripts lead, and from which one.
    pub fn take_wishes(&mut self) -> Vec<(String, Wish)> {
        let wishes = self.open.iter_mut().filter_map(|(path, editor)| {
            let Editor::Script(script) = editor else {
                return None;
            };
            Some((path.clone(), script.take_wish()?))
        });
        wishes.collect()
    }

    /// Another program may have changed files.
    pub fn refresh(&mut self) {
        self.open.values_mut().for_each(Editor::refresh);
    }

    /// Nothing is heard any more, because the game plays now.
    pub fn quiet(&mut self, level: &mut Level<'_>) {
        for (path, editor) in &mut self.open {
            match editor {
                Editor::Bank(bank) => bank.trial().stop(),
                Editor::Sequence(sequence) => sequence.quiet(&mut level.stage(path)),
                _ => {}
            }
        }
    }

    /// Cutscenes that nobody sees any more stop, and paths of shots and materials that somebody
    /// wants to see.
    pub fn after(&mut self, level: &mut Level<'_>) -> Vec<String> {
        let mut wanted = Vec::new();
        for (path, editor) in &mut self.open {
            let sequence = match editor {
                Editor::Sequence(sequence) => sequence,
                Editor::Material(material) => {
                    wanted.extend(material.take_wanted());
                    continue;
                }
                _ => continue,
            };
            wanted.extend(sequence.take_wanted());
            if !self.showing.contains(path) {
                sequence.quiet(&mut level.stage(path));
            }
        }
        wanted
    }

    /// The cutscene in this file, if one is open.
    pub fn sequence(&self, path: &str) -> Option<&SequenceScreen> {
        match self.open.get(path)? {
            Editor::Sequence(sequence) => Some(sequence),
            _ => None,
        }
    }

    /// `active` says whether somebody works in it.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        path: &str,
        level: &mut Level<'_>,
        files: &Files,
        active: bool,
    ) {
        let Some(editor) = self.open.get_mut(path) else {
            return;
        };
        let of = |kind| files.get(&kind).map_or(&[][..], Vec::as_slice);
        let picture = self.pictures.get(path).copied();
        self.showing.insert(path.to_owned());
        ui.push_id(path, |ui| match editor {
            Editor::Graph(graph) => graph.show(ui, of(AssetKind::Model), picture),
            Editor::Words(words) => words.show(ui, of(AssetKind::Font)),
            Editor::Effect(effect) => effect.show(ui, of(AssetKind::Texture), picture),
            Editor::Script(script) => script.show(ui, level.scripts),
            Editor::Decal(decal) => decal.show(ui, of(AssetKind::Texture), picture),
            Editor::Material(material) => {
                let files = material_screen::Files {
                    pictures: of(AssetKind::Texture),
                    models: of(AssetKind::Model),
                    materials: of(AssetKind::Material),
                    sounds: of(AssetKind::Sound),
                    effects: of(AssetKind::Effect),
                };
                material.show(ui, &files, picture);
            }
            Editor::Mind(mind) => {
                self.thinking
                    .show(ui, mind, level.session, of(AssetKind::Mind), level.game);
            }
            Editor::Menu(menu) => {
                let available = Available {
                    pictures: of(AssetKind::Texture),
                    fonts: of(AssetKind::Font),
                    words: Some(level.words),
                };
                menu.show(ui, available, picture);
            }
            Editor::Bank(bank) => {
                let sounds = Sounds {
                    files: of(AssetKind::Sound),
                    names: &sound_names(level.session),
                };
                bank.show(ui, sounds);
            }
            Editor::Sequence(sequence) => {
                let known = level.session.editor.level();
                let prefabs: Vec<String> = known.prefabs.keys().cloned().collect();
                let names = sound_names(level.session);
                sequence.show(
                    ui,
                    &mut Around {
                        files: sequence_screen::Files {
                            sequences: of(AssetKind::Sequence),
                            sounds: of(AssetKind::Sound),
                            banks: of(AssetKind::SoundBank),
                            models: of(AssetKind::Model),
                            prefabs: &prefabs,
                            words: Some(level.words),
                            sound_names: Some(&names),
                        },
                        stage: &mut level.stage(path),
                        active,
                    },
                );
            }
        });
    }
}
