//! Commands for panels, which show values and change them where they are.
//!
//! A panel says how a part should be, and only what is different goes into the command. Files that
//! are new to the level are named by their paths in the project.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use foundation::transform::Transform;
use live_link::level_document::{Components, GroundLayer, Plant, WorldSettings};
use reflect::command::{Commands, Loose, write};
use reflect::desc::Kind;
use reflect::value::Value;

use super::fields::{Fields, compare};
use super::{Paths, Step, call, degrees, level_commands, numbers, parts, world};
use crate::level_edit::EditError;
use crate::session::Session;

/// The commands for whoever has nothing but a session.
pub fn table() -> &'static Commands<Session> {
    static TABLE: LazyLock<Commands<Session>> = LazyLock::new(level_commands);
    &TABLE
}

/// [`call`] for a session.
pub fn ask(
    session: &mut Session,
    name: &str,
    inputs: impl Into<Loose>,
    step: Step<'_>,
) -> Result<Loose, EditError> {
    let done = call(table(), session, name, &inputs.into(), step);
    done.map_err(|problem| EditError::Refused(problem.why().to_owned()))
}

/// Several commands as one step to undo, or none of them.
pub fn together<R>(
    session: &mut Session,
    step: Step<'_>,
    work: impl FnOnce(&mut Session) -> Result<R, EditError>,
) -> Result<R, EditError> {
    session.editor.begin_group();
    let done = work(session);
    match &done {
        Ok(_) => {
            let label = step.label.unwrap_or("Change");
            session.editor.finish_group(label, step.token);
        }
        Err(_) => session.editor.abort_group(),
    }
    done
}

fn gone(id: u64) -> EditError {
    EditError::Refused(format!("there is no object {id}"))
}

/// The inputs that name what is different. Empty if nothing is.
fn difference<T: Clone>(
    session: &Session,
    kind: &Kind,
    (before, after): (&T, &T),
    visit: impl Fn(&mut Fields<'_>, &mut T),
) -> BTreeMap<String, Loose> {
    let change: Value = compare(before, after, &Paths(session.editor.level()), visit);
    match write(kind, &change) {
        Loose::Map(map) => map,
        _ => BTreeMap::new(),
    }
}

/// One command for all objects that change alike.
fn for_each(
    session: &mut Session,
    name: &str,
    step: Step<'_>,
    changes: Vec<(u64, BTreeMap<String, Loose>)>,
) -> Result<(), EditError> {
    let mut alike: Vec<(BTreeMap<String, Loose>, Vec<Loose>)> = Vec::new();
    for (id, change) in changes {
        if change.is_empty() {
            continue;
        }
        let id = Loose::Number(id as f64);
        match alike.iter_mut().find(|(other, _)| *other == change) {
            Some((_, ids)) => ids.push(id),
            None => alike.push((change, vec![id])),
        }
    }
    if alike.is_empty() {
        return Ok(());
    }
    together(session, step, |session| {
        for (mut change, ids) in alike {
            change.insert("ids".to_owned(), Loose::List(ids));
            ask(session, name, Loose::Map(change), step)?;
        }
        Ok(())
    })
}

/// `object.change` for these objects.
pub fn change_components(
    session: &mut Session,
    step: Step<'_>,
    ids: &[u64],
    mut change: impl FnMut(u64, &mut Components),
) -> Result<(), EditError> {
    static KIND: LazyLock<Kind> = LazyLock::new(parts::kind);
    let mut changes = Vec::with_capacity(ids.len());
    for &id in ids {
        let before = session.editor.components(id);
        let before = before.ok_or_else(|| gone(id))?;
        let mut after = before.clone().into_owned();
        change(id, &mut after);
        let pair = (before.as_ref(), &after);
        changes.push((id, difference(session, &KIND, pair, parts::parts)));
    }
    for_each(session, "object.change", step, changes)
}

/// `object.place` for these objects.
pub fn change_places(
    session: &mut Session,
    step: Step<'_>,
    ids: &[u64],
    mut change: impl FnMut(u64, &mut Transform),
) -> Result<(), EditError> {
    let mut changes = Vec::with_capacity(ids.len());
    for &id in ids {
        let before = session.editor.local(id);
        let before = before.ok_or_else(|| gone(id))?;
        let mut after = before;
        change(id, &mut after);
        let mut different = BTreeMap::new();
        if after.translation != before.translation {
            different.insert("at".to_owned(), numbers(after.translation).into());
        }
        if after.rotation != before.rotation {
            different.insert("turn".to_owned(), degrees(after.rotation).into());
        }
        if after.scale != before.scale {
            different.insert("scale".to_owned(), numbers(after.scale).into());
        }
        changes.push((id, different));
    }
    for_each(session, "object.place", step, changes)
}

/// `world.change`.
pub fn change_world(
    session: &mut Session,
    step: Step<'_>,
    change: impl FnOnce(&mut WorldSettings),
) -> Result<(), EditError> {
    static KIND: LazyLock<Kind> = LazyLock::new(world::kind);
    let before = &session.editor.level().world;
    let mut after = before.clone();
    change(&mut after);
    let different = difference(session, &KIND, (before, &after), world::world);
    if different.is_empty() {
        return Ok(());
    }
    ask(session, "world.change", Loose::Map(different), step).map(drop)
}

/// `ground.change_layer` for the layer of this index.
pub fn change_layer(
    session: &mut Session,
    step: Step<'_>,
    index: usize,
    change: impl FnOnce(&mut GroundLayer),
) -> Result<(), EditError> {
    static KIND: LazyLock<Kind> = LazyLock::new(world::layer_kind);
    let ground = session.editor.level().terrain.as_ref();
    let Some(before) = ground.and_then(|ground| ground.layers.get(index)) else {
        return Err(EditError::Refused(
            "the ground has no such layer".to_owned(),
        ));
    };
    let mut after = before.clone();
    change(&mut after);
    let mut different = difference(session, &KIND, (before, &after), world::layer);
    if after.name != before.name {
        different.insert("name".to_owned(), after.name.as_str().into());
    }
    if different.is_empty() {
        return Ok(());
    }
    different.insert("layer".to_owned(), before.name.as_str().into());
    ask(session, "ground.change_layer", Loose::Map(different), step).map(drop)
}

/// `plant.change` for the plants of this index.
pub fn change_plant(
    session: &mut Session,
    step: Step<'_>,
    index: usize,
    change: impl FnOnce(&mut Plant),
) -> Result<(), EditError> {
    static KIND: LazyLock<Kind> = LazyLock::new(world::plant_kind);
    let ground = session.editor.level().terrain.as_ref();
    let Some(before) = ground.and_then(|ground| ground.plants.get(index)) else {
        return Err(EditError::Refused(
            "the ground has no such plants".to_owned(),
        ));
    };
    let mut after = before.clone();
    change(&mut after);
    let mut different = difference(session, &KIND, (before, &after), world::plant);
    if after.name != before.name {
        different.insert("name".to_owned(), after.name.as_str().into());
    }
    if different.is_empty() {
        return Ok(());
    }
    different.insert("plant".to_owned(), before.name.as_str().into());
    ask(session, "plant.change", Loose::Map(different), step).map(drop)
}
