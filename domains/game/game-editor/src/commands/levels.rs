//! Commands for the level as a whole: its world, its files and prefabs, its steps, and saving it.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, STEP};
use game_script::LogLevel;
use live_link::level_document::{
    Components, Content, Entity, LightKind, MAX_PREFAB_NODE_ID, Prefab as Parts, PrefabInstance,
    PrefabNode, WorldSettings,
};
use reflect::command::{Commands, Effect, Nothing};
use reflect::reflect;

use super::fields::{read, write};
use super::objects::{ALWAYS, FREE, TURN, needs_navigation, only_there};
use super::{
    Desk, ObjectParts, Paths, With, WorldParts, command, degrees, in_project, meant, meant_one,
    numbers, parts, shown, table, turned, vector, world,
};
use crate::level_edit::LevelEditor;
use crate::session::Session;

reflect! {
    #[reflect(version = 1)]
    pub struct Named {
        name: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Level {
        name: String,
        #[reflect(help = "Its file in the project.")]
        path: String,
        #[reflect(help = "How many objects it has, without those that prefabs add.")]
        objects: u64,
        #[reflect(help = "There are changes that are not in the file yet.")]
        unsaved: bool,
        ground: bool,
        prefabs: u64,
        #[reflect(help = "The step that `level.undo` takes back.")]
        undo: Option<String>,
        #[reflect(help = "The step that `level.redo` does again.")]
        redo: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Problems {
        #[reflect(help = "Files that are missing or unusable, and paths that do not work out. Empty \
                          if all is well.")]
        problems: Vec<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Save {
        #[reflect(default = false, help = "Also if another program has changed the file.")]
        replace: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct SaveAs {
        #[reflect(help = "A file next to the level, such as `levels/harbour.level`.")]
        path: String,
        #[reflect(default = false, help = "Also if the file is there already.")]
        replace: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Saved {
        #[reflect(help = "In the project.")]
        path: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Steps {
        #[reflect(default = 1, min = 1.0, max = 1000.0)]
        steps: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Went {
        #[reflect(help = "What was taken back or done again, in this order.")]
        steps: Vec<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct AddFile {
        #[reflect(help = "In the project.")]
        path: String,
        #[reflect(help = "What scripts call it. Without it, a name that is made from the path.")]
        name: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Asset {
        #[reflect(help = "What scripts call it.")]
        name: String,
        kind: String,
        #[reflect(help = "In the project.")]
        path: String,
        #[reflect(help = "Something in the level uses it.")]
        used: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Assets {
        files: Vec<Asset>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct RenameFile {
        name: String,
        to: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct MakePrefab {
        #[reflect(unit = "object", help = "The object. Without it, the one that is chosen.")]
        id: Option<u64>,
        #[reflect(help = "Without it, that of the object.")]
        name: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct PlacePrefab {
        name: String,
        #[reflect(unit = "m")]
        at: Option<[f64; 3]>,
        #[reflect(unit = "degrees", help = "Degrees around x, then y, then z.")]
        turn: Option<[f64; 3]>,
        scale: Option<[f64; 3]>,
        #[reflect(help = "What the copy is called. Without it, as the prefab.")]
        object_name: Option<String>,
        #[reflect(unit = "object", help = "The object that it goes with. `at`, `turn` and `scale` \
                                           are in its space then.")]
        parent: Option<u64>,
        #[reflect(help = "The layer of the world that it belongs to.")]
        layer: Option<String>,
        #[reflect(default = false, help = ALWAYS)]
        always: bool,
        #[reflect(help = FREE)]
        id: Option<u64>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Node {
        #[reflect(min = 1.0, max = NODES, help = "Its number in the prefab. Parts that point at \
                                                  objects mean these numbers here.")]
        node: u64,
        name: String,
        #[reflect(help = "The number of the one above it. The first one of all has none.")]
        parent: Option<u64>,
        #[reflect(unit = "m", help = "In the space of the one above it.")]
        at: Option<[f64; 3]>,
        #[reflect(unit = "degrees", help = TURN)]
        turn: Option<[f64; 3]>,
        #[reflect(usual = [1.0, 1.0, 1.0])]
        scale: Option<[f64; 3]>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Nodes {
        name: String,
        objects: Vec<With<Node, ObjectParts>>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Copy {
        #[reflect(unit = "object")]
        id: u64,
        #[reflect(help = "The prefab.")]
        name: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Prefab {
        name: String,
        #[reflect(help = "How many objects are in it.")]
        objects: u64,
        #[reflect(help = "How many copies the level has.")]
        copies: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Prefabs {
        prefabs: Vec<Prefab>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct These {
        #[reflect(unit = "object", help = "The objects. Without them, those that are chosen.")]
        ids: Option<Vec<u64>>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Changed {
        #[reflect(unit = "object")]
        ids: Vec<u64>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Play {
        #[reflect(default = 5.0, min = 0.1, max = 60.0, unit = "s")]
        seconds: f64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Played {
        #[reflect(unit = "s", help = "Less than asked for if a script ended the program.")]
        seconds: f64,
        #[reflect(help = "What scripts printed.")]
        printed: Vec<String>,
        #[reflect(help = "What went wrong. Empty if all is well.")]
        errors: Vec<String>
    }
}

const NODES: f64 = MAX_PREFAB_NODE_ID as f64;

/// Lines of a game that are kept.
const MOST_LINES: usize = 1_000;

/// The level as it is now while it plays, without a window, sound or input, as fast as it goes.
pub(super) struct Playing {
    game: Game,
    frames: u32,
    played: u32,
    printed: Vec<String>,
    errors: Vec<String>,
}

impl Playing {
    pub fn start(session: &mut Session, what: &Play) -> Result<Self, String> {
        Ok(Self {
            game: session.play(GameOptions::default())?,
            frames: (what.seconds / STEP).round().max(1.0) as u32,
            played: 0,
            printed: Vec::new(),
            errors: Vec::new(),
        })
    }

    /// One step. `false` if it was the last one.
    pub fn go_on(&mut self) -> Result<bool, String> {
        self.game.frame(STEP)?;
        self.played += 1;
        for (level, line) in self.game.world_mut().take_log() {
            let lines = match level {
                LogLevel::Error => &mut self.errors,
                _ => &mut self.printed,
            };
            if lines.len() < MOST_LINES {
                lines.push(line);
            }
        }
        Ok(self.played < self.frames && !self.game.wants_to_quit())
    }

    pub fn finish(self) -> Played {
        Played {
            seconds: f64::from(self.played) * STEP,
            printed: self.printed,
            errors: self.errors,
        }
    }
}

fn play<D: Desk>(desk: &mut D, what: Play) -> Result<Played, String> {
    let mut playing = Playing::start(desk.session_mut(), &what)?;
    while playing.go_on()? {}
    Ok(playing.finish())
}

/// Where the level is in its project.
fn place_of(session: &Session) -> String {
    let path = session.path();
    let path = path.strip_prefix(session.root()).unwrap_or(path);
    path.to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

/// A free name for a prefab, close to this one.
pub fn prefab_name(session: &Session, from: &str) -> String {
    let small = |c: char| match c {
        c if c.is_ascii_alphanumeric() => c.to_ascii_lowercase(),
        _ => '_',
    };
    let mut name: String = from.trim().chars().map(small).collect();
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        name.insert_str(0, "prefab_");
    }
    let taken = &session.editor.level().prefabs;
    let names = std::iter::once(name.clone()).chain((2..).map(|n| format!("{name}_{n}")));
    let mut free = names.filter(|name| !taken.contains_key(name));
    free.next().unwrap_or_default()
}

fn describe<D: Desk>(desk: &mut D, _: Nothing) -> Result<Level, String> {
    let session = desk.session();
    let level = session.editor.level();
    Ok(Level {
        name: level.name.clone(),
        path: place_of(session),
        objects: level.entities.len() as u64,
        unsaved: session.editor.is_dirty(),
        ground: level.terrain.is_some(),
        prefabs: level.prefabs.len() as u64,
        undo: session.editor.undo_label().map(str::to_owned),
        redo: session.editor.redo_label().map(str::to_owned),
    })
}

fn check<D: Desk>(desk: &mut D, _: Nothing) -> Result<Problems, String> {
    if !desk.session_mut().read_all() {
        return Err("the files are still being read".to_owned());
    }
    let session = desk.session_mut();
    let level = session.editor.level();
    let path = |name: &str| {
        level
            .assets
            .get(name)
            .map_or(name, |asset| &asset.path)
            .to_owned()
    };
    let files = session.problems().into_iter();
    let files = files.map(|(name, problem)| format!("{}: {problem}", path(name)));
    let problems = files.chain(session.path_problems().iter().cloned());
    let mut problems: Vec<String> = problems.collect();
    // Files can be all right by themselves and not go together, which the game knows best.
    if problems.is_empty() {
        problems = session.refused_by_game();
    }
    problems.extend(lights_too_many(&session.editor));
    Ok(Problems { problems })
}

/// Only one light shines on everything from one side, and the sun of the level goes first.
fn lights_too_many(editor: &LevelEditor) -> Option<String> {
    let level = editor.level();
    let sun = level.world.sun.is_some();
    let shines = |id: &&u64| {
        let light = editor.light(**id);
        light.is_some_and(|light| light.kind == LightKind::Directional)
    };
    let lights = level.entities.keys().filter(shines);
    let dark = lights.skip(usize::from(!sun)).map(u64::to_string);
    let dark: Vec<_> = dark.collect();
    let why = if sun {
        "the level has a sun"
    } else {
        "there is another one"
    };
    (!dark.is_empty()).then(|| {
        format!(
            "directional lights that do not shine, because {why} and only one is drawn: {}",
            dark.join(", ")
        )
    })
}

/// Steps back or forth. In a script they would mix up what is one step in the end.
fn go<D: Desk>(desk: &mut D, count: u64, back: bool) -> Result<Went, String> {
    let editor = &mut desk.session_mut().editor;
    if editor.grouping() {
        return Err("a script is one step itself, so it cannot go back and forth in them".into());
    }
    let mut steps = Vec::new();
    for _ in 0..count {
        let label = if back {
            editor.undo_label()
        } else {
            editor.redo_label()
        };
        let Some(label) = label.map(str::to_owned) else {
            break;
        };
        if !(if back { editor.undo() } else { editor.redo() }) {
            break;
        }
        steps.push(label);
    }
    if steps.is_empty() {
        return Err(if back {
            "there is nothing to undo"
        } else {
            "there is nothing to redo"
        }
        .into());
    }
    Ok(Went { steps })
}

fn assets<D: Desk>(desk: &mut D, _: Nothing) -> Result<Assets, String> {
    let session = desk.session_mut();
    let others: Vec<String> = session
        .other_files()
        .iter()
        .map(|file| file.name.clone())
        .collect();
    let table = session.editor.level().assets.iter();
    let files = table.map(|(name, asset)| Asset {
        name: name.clone(),
        kind: asset.kind.as_str().to_owned(),
        path: asset.path.clone(),
        used: !others.contains(name),
    });
    let files = files.collect();
    Ok(Assets { files })
}

fn prefabs<D: Desk>(desk: &mut D, _: Nothing) -> Result<Prefabs, String> {
    let level = desk.session().editor.level();
    let copies = |name: &String| {
        let all = level.entities.values();
        let copies = all.filter(
            |entity| matches!(&entity.content, Content::Instance(copy) if copy.prefab == *name),
        );
        copies.count() as u64
    };
    let prefabs = level.prefabs.iter().map(|(name, prefab)| Prefab {
        name: name.clone(),
        objects: prefab.nodes.len() as u64,
        copies: copies(name),
    });
    let prefabs = prefabs.collect();
    Ok(Prefabs { prefabs })
}

fn read_prefab<D: Desk>(desk: &mut D, what: Named) -> Result<Nodes, String> {
    let level = desk.session().editor.level();
    let prefab = level.prefabs.get(&what.name);
    let prefab = prefab.ok_or_else(|| format!("there is no prefab `{}`", what.name))?;
    let files = Paths(level);
    let objects = prefab.nodes.iter().map(|(&node, part)| {
        let at = part.transform;
        let head = Node {
            node: node.into(),
            name: part.name.clone(),
            parent: part.parent.map(u64::from),
            at: (at.translation != Vec3::ZERO).then(|| numbers(at.translation)),
            turn: (at.rotation != Transform::IDENTITY.rotation).then(|| degrees(at.rotation)),
            scale: (at.scale != Vec3::ONE).then(|| numbers(at.scale)),
        };
        With::new(
            head,
            only_there(read(&*part.components, &files, parts::parts)),
        )
    });
    let objects = objects.collect();
    Ok(Nodes {
        name: what.name,
        objects,
    })
}

fn write_prefab<D: Desk>(desk: &mut D, what: Nodes) -> Result<Named, String> {
    let mut nodes = BTreeMap::new();
    for new in what.objects {
        let head = new.head;
        let mut components = Components::default();
        write(&mut components, new.change, &mut table(desk), parts::parts)
            .map_err(|why| format!("object {} of the prefab: {why}", head.node))?;
        needs_navigation(&mut desk.session_mut().editor, &components)?;
        let mut transform = Transform::IDENTITY;
        transform.translation = head.at.map_or(transform.translation, vector);
        transform.rotation = head.turn.map_or(transform.rotation, turned);
        transform.scale = head.scale.map_or(transform.scale, vector);
        let node = PrefabNode {
            name: head.name,
            parent: (head.parent).map(|parent| u32::try_from(parent).unwrap_or(u32::MAX)),
            transform,
            components: Arc::new(components),
        };
        if nodes.insert(head.node as u32, node).is_some() {
            return Err(format!("two objects have the number {}", head.node));
        }
    }
    let name = what.name;
    let editor = &mut desk.session_mut().editor;
    let done = editor.edit("Write Prefab", |tx| {
        tx.put_prefab(&name, Some(Parts { nodes }));
        Ok(())
    });
    done.map_err(shown)?;
    Ok(Named { name })
}

/// For each of the objects, with what is chosen afterwards as it was before.
fn each<D: Desk>(
    desk: &mut D,
    ids: Option<Vec<u64>>,
    work: impl Fn(&mut Session, u64) -> Result<(), String>,
) -> Result<Changed, String> {
    let session = desk.session_mut();
    let ids = meant(&session.editor, ids)?;
    let chosen = session.editor.selection().clone();
    for &id in &ids {
        work(session, id)?;
    }
    session.editor.select(chosen);
    Ok(Changed { ids })
}

pub(super) fn add<D: Desk + 'static>(all: &mut Commands<D>) {
    use Effect::{Changes, Files, Looks};
    let help = "Says what the level is called, where it is and what can be undone.";
    all.add(command(("level.read", "Read Level", help), Looks, describe));
    let help = "Says what keeps the game from starting: files that are missing or damaged, and what \
                does not go together. Also directional lights that would not shine.";
    all.add(command(("level.check", "Check Level", help), Looks, check));
    let help = "Plays the level as it is now, without a window, and says what its scripts said.";
    all.add(command(("level.play", "Play Level", help), Looks, play));
    let rename = |desk: &mut D, what: Named| {
        let editor = &mut desk.session_mut().editor;
        let done = editor.edit("Rename Level", |tx| {
            tx.name().clone_from(&what.name);
            Ok(())
        });
        done.map_err(shown)?;
        Ok(what)
    };
    let help = "Gives the level another name. Its file stays the same.";
    all.add(command(
        ("level.rename", "Rename Level", help),
        Changes,
        rename,
    ));
    let save = |desk: &mut D, what: Save| {
        let session = desk.session_mut();
        session.save(what.replace).map_err(shown)?;
        let path = place_of(session);
        desk.saved();
        Ok(Saved { path })
    };
    let help = "Writes the level to its file.";
    all.add(command(("level.save", "Save", help), Files, save));
    let save_as = |desk: &mut D, what: SaveAs| {
        let session = desk.session_mut();
        let path = in_project(session, &what.path)?;
        session.save_as(&path, what.replace).map_err(shown)?;
        let path = place_of(session);
        desk.saved();
        Ok(Saved { path })
    };
    let help = "Writes the level to another file of the project, and goes on with that one.";
    all.add(command(("level.save_as", "Save As", help), Files, save_as));
    let undo = |desk: &mut D, what: Steps| go(desk, what.steps, true);
    let ready = |desk: &D| match desk.session().editor.undo_label() {
        Some(_) => Ok(()),
        None => Err("there is nothing to undo".to_owned()),
    };
    let new = command(("level.undo", "Undo", "Takes back steps."), Files, undo);
    all.add(new.when(ready));
    let redo = |desk: &mut D, what: Steps| go(desk, what.steps, false);
    let ready = |desk: &D| match desk.session().editor.redo_label() {
        Some(_) => Ok(()),
        None => Err("there is nothing to redo".to_owned()),
    };
    let new = command(
        ("level.redo", "Redo", "Does again what was undone."),
        Files,
        redo,
    );
    all.add(new.when(ready));
    let reload = |desk: &mut D, _: Nothing| {
        let session = desk.session_mut();
        if session.editor.grouping() {
            return Err("a script cannot throw away the level that it works on".to_owned());
        }
        session.reload().map_err(shown)?;
        desk.reloaded();
        Ok(Nothing {})
    };
    let help = "Reads the level from its file again. All unsaved changes and steps are gone.";
    all.add(command(("level.reload", "Reload", help), Files, reload));

    let look = |desk: &mut D, _: Nothing| {
        let level = desk.session().editor.level();
        Ok(With::<Nothing, WorldParts>::new(
            Nothing {},
            read(&level.world, &Paths(level), world::world),
        ))
    };
    let help = "Says all about the world of the level, in the words that `world.change` takes.";
    all.add(command(("world.read", "Read World", help), Looks, look));
    let change = |desk: &mut D, new: With<Nothing, WorldParts>| {
        let mut now: WorldSettings = desk.session().editor.level().world.clone();
        write(&mut now, new.change, &mut table(desk), world::world)?;
        let editor = &mut desk.session_mut().editor;
        let done = editor.edit("Change World", |tx| {
            *tx.world() = now;
            Ok(())
        });
        done.map_err(shown)?;
        Ok(Nothing {})
    };
    let help = "Changes the sky, the sun, the air and the rules of the world. What is not given \
                stays as it is, and `false` takes away what can be there or not.";
    all.add(command(
        ("world.change", "Change World", help),
        Changes,
        change,
    ));

    let help = "Lists the files that the level has.";
    all.add(command(("file.list", "List Files", help), Looks, assets));
    let take = |desk: &mut D, what: AddFile| {
        let session = desk.session_mut();
        let done = match what.name {
            None => session.use_file(&what.path, "Add File", 0),
            Some(name) => (session.use_file_as(&what.path, &name, 0)).map(|()| name),
        };
        let name = done.map_err(shown)?;
        Ok(Named { name })
    };
    let help = "Adds a file of the project to the level, for scripts.";
    all.add(command(("file.add", "Add File", help), Changes, take));
    let remove = |desk: &mut D, what: Named| {
        desk.session_mut()
            .remove_file(&what.name, 0)
            .map_err(shown)?;
        Ok(Nothing {})
    };
    let help = "Takes a file that nothing uses out of the level. It stays in the project.";
    all.add(command(
        ("file.remove", "Remove File", help),
        Changes,
        remove,
    ));
    let rename = |desk: &mut D, what: RenameFile| {
        let session = desk.session_mut();
        session
            .rename_file(&what.name, &what.to, 0)
            .map_err(shown)?;
        Ok(Named { name: what.to })
    };
    let help = "Gives a file that only scripts use another name in the level.";
    all.add(command(
        ("file.rename", "Rename File", help),
        Changes,
        rename,
    ));

    let help = "Lists the prefabs of the level.";
    all.add(command(
        ("prefab.list", "List Prefabs", help),
        Looks,
        prefabs,
    ));
    let make = |desk: &mut D, what: MakePrefab| {
        let session = desk.session_mut();
        let id = meant_one(&session.editor, what.id)?;
        let own = session.editor.name(id).unwrap_or_default();
        let name = what.name.unwrap_or_else(|| prefab_name(session, own));
        session.editor.make_prefab(id, &name).map_err(shown)?;
        Ok(Copy { id, name })
    };
    let help = "Makes a prefab of an object and all below it, and leaves a copy in its place.";
    all.add(command(("prefab.make", "Make Prefab", help), Changes, make));
    let place = |desk: &mut D, what: PlacePrefab| {
        let here = match what.parent {
            Some(_) => [0.0; 3],
            None => desk.here().map(f64::from),
        };
        let mut at = Transform::IDENTITY;
        at.translation = vector(what.at.unwrap_or(here));
        at.rotation = what.turn.map_or(at.rotation, turned);
        at.scale = what.scale.map_or(at.scale, vector);
        let entity = Entity {
            name: what.object_name.unwrap_or_else(|| what.name.clone()),
            parent: what.parent,
            transform: at,
            always: what.always,
            layer: what.layer,
            content: Content::Instance(PrefabInstance {
                prefab: what.name.clone(),
                ..PrefabInstance::default()
            }),
        };
        let editor = &mut desk.session_mut().editor;
        let id = editor.add_as(what.id, entity).map_err(shown)?;
        let name = what.name;
        Ok(Copy { id, name })
    };
    let help = "Places a copy of a prefab, and chooses it.";
    all.add(command(
        ("prefab.place", "Place Prefab", help),
        Changes,
        place,
    ));
    let help = "Says what is in a prefab, in the words that `prefab.write` takes.";
    all.add(command(
        ("prefab.read", "Read Prefab", help),
        Looks,
        read_prefab,
    ));
    let help = "Makes a prefab of these objects, or puts them into one that is there. All copies \
                follow, and keep what is different in them.";
    all.add(command(
        ("prefab.write", "Write Prefab", help),
        Changes,
        write_prefab,
    ));
    let remove = |desk: &mut D, what: Named| {
        let level = desk.session().editor.level();
        if !level.prefabs.contains_key(&what.name) {
            return Err(format!("there is no prefab `{}`", what.name));
        }
        let editor = &mut desk.session_mut().editor;
        let done = editor.edit("Remove Prefab", |tx| {
            tx.put_prefab(&what.name, None);
            Ok(())
        });
        done.map_err(shown)?;
        Ok(what)
    };
    let help = "Removes a prefab that has no copies.";
    all.add(command(
        ("prefab.remove", "Remove Prefab", help),
        Changes,
        remove,
    ));
    let unpack = |desk: &mut D, what: These| {
        each(desk, what.ids, |session, id| {
            session.editor.unpack_prefab(id).map_err(shown)
        })
    };
    let help = "Makes ordinary objects of copies, which no longer follow their prefab.";
    all.add(command(
        ("prefab.unpack", "Unpack Prefab", help),
        Changes,
        unpack,
    ));
    let reset = |desk: &mut D, what: These| {
        each(desk, what.ids, |session, id| {
            session.editor.reset_to_prefab(id).map_err(shown)
        })
    };
    let help = "Takes back what was changed in copies, or in one part of a copy.";
    all.add(command(
        ("prefab.reset", "Reset to Prefab", help),
        Changes,
        reset,
    ));
}
