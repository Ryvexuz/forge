//! The decals of the level in the 3D view while it is edited.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use asset_db::catalog::resolve_uri;
use decals::DecalDef;
use effect_screen::{Pictures, read_picture};
use foundation::transform::Transform;
use game_editor::level_edit::{Has, LevelEditor, State};
use game_editor::session::Session;
use game_runtime::world::{LoadedDecal, ShownDecal, hung};
use live_link::level_document::Decal;
use studio_ui::Context;
use studio_ui::loading::Library;

use crate::beside::{Beside, Editor};
use crate::inspector::asset_path;

/// What a decal was made from.
#[derive(Clone)]
enum Source {
    File(Arc<DecalDef>),
    /// Its panel, saved or not.
    Panel(u64),
}

impl Source {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => Arc::ptr_eq(a, b),
            (Self::Panel(a), Self::Panel(b)) => a == b,
            _ => false,
        }
    }
}

struct Known {
    source: Source,
    /// `None` if one of its pictures is outside the project.
    loaded: Option<Arc<LoadedDecal>>,
}

pub struct Hanging {
    files: Library<DecalDef>,
    pictures: Pictures,
    /// By the path of the decal.
    known: BTreeMap<String, Known>,
    /// The level that `all` is of.
    of: Option<State>,
    /// Path, how it hangs and where.
    all: Vec<(String, Decal, Transform)>,
    /// The pictures of all decals, by path.
    shown: BTreeMap<String, Arc<gpu::scene::PictureFile>>,
    /// Grows with each change of `shown` or `known`.
    pictured: u64,
    /// Grows whenever a new picture of the level would look different.
    changes: u64,
    problems: Vec<String>,
}

fn read(root: &Path, path: &str) -> Result<DecalDef, String> {
    let text = std::fs::read_to_string(root.join(path)).map_err(|e| e.to_string())?;
    DecalDef::from_json(&text)
}

impl Hanging {
    pub fn new(root: &Path) -> Self {
        Self {
            files: Library::new(root, read),
            pictures: Pictures::new(root, read_picture),
            known: BTreeMap::new(),
            of: None,
            all: Vec::new(),
            shown: BTreeMap::new(),
            pictured: 0,
            changes: 0,
            problems: Vec::new(),
        }
    }

    /// Read files again that other programs changed.
    pub fn refresh(&mut self) {
        self.files.refresh();
        self.pictures.refresh();
    }

    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// The decals of the level by the paths of their files, and a number that
    /// grows when they or their pictures change.
    pub fn loaded(&self) -> (u64, impl Iterator<Item = (&str, &Arc<LoadedDecal>)>) {
        let known = self.known.iter();
        let loaded =
            known.filter_map(|(path, known)| Some((path.as_str(), known.loaded.as_ref()?)));
        (self.pictured, loaded)
    }

    /// A picture that one of [`Self::loaded`] names, once it has been read.
    pub fn picture(&self, path: &str) -> Option<&Arc<gpu::scene::PictureFile>> {
        self.shown.get(path)
    }

    pub fn shown(&self) -> Vec<ShownDecal<'_>> {
        let all = self.all.iter();
        let shown = all.filter_map(|(path, decal, at)| {
            let loaded = self.known.get(path)?.loaded.as_ref()?;
            Some(hung(decal, loaded, *at, [1.0; 3]))
        });
        shown.collect()
    }

    /// What is wrong with decals, each time it is noticed.
    pub fn take_problems(&mut self) -> Vec<String> {
        std::mem::take(&mut self.problems)
    }

    /// Whether every picture that the decals need is there.
    pub fn ready(&self) -> bool {
        let loaded = self.known.values().filter_map(|k| k.loaded.as_ref());
        let mut files = loaded.flat_map(|loaded| loaded.pictures.iter().flatten());
        files.all(|file| self.shown.contains_key(file))
    }

    /// Follow the level.
    pub fn update(&mut self, ctx: &Context, session: &Session, beside: &Beside) {
        self.files.update();
        self.pictures.update();
        let editor = &session.editor;
        if self.of.replace(editor.state()) != Some(editor.state()) {
            self.look_through(editor);
        }
        self.learn(ctx, beside);
    }

    /// Finds the decals of the level.
    fn look_through(&mut self, editor: &LevelEditor) {
        let mut all: Vec<_> = (editor.roll().with(Has::DECAL))
            .filter_map(|one| {
                let decal = editor.decal(one.id)?;
                let path = asset_path(editor.level(), &decal.asset);
                Some((one.id, (path, decal.clone(), one.stands())))
            })
            .collect();
        all.sort_unstable_by_key(|(id, _)| *id);
        let all: Vec<_> = all.into_iter().map(|(_, one)| one).collect();
        if all != self.all {
            self.all = all;
            self.changes += 1;
        }
    }

    fn learn(&mut self, ctx: &Context, beside: &Beside) {
        let paths: BTreeSet<&str> = self.all.iter().map(|(path, ..)| path.as_str()).collect();
        let before = self.known.len();
        self.known.retain(|path, _| paths.contains(path.as_str()));
        let mut changed = self.known.len() != before;
        for path in paths {
            let panel = match beside.get(path) {
                Some(Editor::Decal(panel)) => Some(panel),
                _ => None,
            };
            let (source, def) = match (panel, self.files.get(ctx, path)) {
                (Some(panel), _) => (Source::Panel(panel.revision()), None),
                (None, Some(Ok(def))) => (Source::File(def.clone()), Some(def)),
                // The level lists what is wrong with its files.
                (None, Some(Err(_))) => {
                    changed |= self.known.remove(path).is_some();
                    continue;
                }
                (None, None) => continue,
            };
            let known = self.known.get(path);
            if known.is_some_and(|known| known.source.same(&source)) {
                continue;
            }
            let def = match (panel, &def) {
                (Some(panel), _) => panel.decal().clone(),
                (None, Some(def)) => (**def).clone(),
                (None, None) => continue,
            };
            let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
            let loaded = LoadedDecal::of(def, |file| {
                resolve_uri(folder, file)
                    .ok_or_else(|| format!("`{file}` points outside the project"))
            });
            let loaded = loaded.map_err(|e| self.problems.push(format!("{path}: {e}")));
            let known = Known {
                source,
                loaded: loaded.ok().map(Arc::new),
            };
            self.known.insert(path.to_owned(), known);
            changed = true;
        }

        let loaded = self.known.values().filter_map(|k| k.loaded.as_ref());
        let files: BTreeSet<&String> = loaded.flat_map(|l| l.pictures.iter().flatten()).collect();
        let mut shown = BTreeMap::new();
        for file in files {
            if let Some(Ok(picture)) = self.pictures.get(ctx, file) {
                shown.insert(file.clone(), picture);
            }
        }
        let same = shown.len() == self.shown.len()
            && (shown.iter().zip(&self.shown))
                .all(|((a, one), (b, other))| a == b && Arc::ptr_eq(one, other));
        if changed || !same {
            self.shown = shown;
            self.pictured += 1;
            self.changes += 1;
        }
    }
}
