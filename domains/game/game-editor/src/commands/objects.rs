//! Commands for objects: what is there, making and removing it, and changing what it is made of.

use foundation::transform::Transform;
use foundation::vec::DVec3;
use live_link::level_document::{
    Body, ComponentKind, Components, Entity, FinishZone, MAX_AUTHORED_ENTITY_ID, ReverbZone, Rides,
    Shape,
};
use reflect::command::{Commands, Effect, Nothing};
use reflect::reflect;
use reflect::value::Value;

use super::fields::{read, write};
use super::parts::{
    self, CAMERA, MASS, fit_breaking, lamp, new_collider, new_path, new_water, reshape,
};
use super::{
    Desk, ObjectParts, Paths, With, command, degrees, meant, meant_one, numbers, shown, table,
    turned, vector, with_chosen,
};
use crate::level_edit::{LevelEditor, NavKind, Shapes, WALKER_SIZE};

/// Most objects that one answer lists if nobody asks for more.
const LISTED: u64 = 1000;
pub(super) const TURN: &str = "Degrees around x, then y, then z.";
pub(super) const ALWAYS: &str =
    "It is there wherever the players are, in a level that is loaded in pieces.";
pub(super) const FREE: &str = "A number that no other object has. Without it, the next one.";
pub(super) const OF_PARENT: &str =
    "In the space of the object above it, or of the level without one.";

reflect! {
    #[reflect(version = 1)]
    pub struct Create {
        #[reflect(default = "Object".to_owned())]
        name: String,
        #[reflect(unit = "m", help = OF_PARENT)]
        at: Option<[f64; 3]>,
        #[reflect(unit = "degrees", help = TURN)]
        turn: Option<[f64; 3]>,
        #[reflect(usual = [1.0, 1.0, 1.0])]
        scale: Option<[f64; 3]>,
        #[reflect(unit = "object", help = "The object that it goes with.")]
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
    pub struct Made {
        #[reflect(unit = "object")]
        id: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct ManyMade {
        #[reflect(unit = "object")]
        ids: Vec<u64>
    }
}

const THESE: &str = "The objects. Without them, those that are chosen.";
const THIS: &str = "The object. Without it, the one that is chosen.";

reflect! {
    #[reflect(version = 1)]
    pub struct Change {
        #[reflect(unit = "object", help = THESE)]
        ids: Option<Vec<u64>>,
        name: Option<String>,
        #[reflect(unit = "m", help = OF_PARENT)]
        at: Option<[f64; 3]>,
        #[reflect(unit = "degrees", help = TURN)]
        turn: Option<[f64; 3]>,
        #[reflect(help = "Along the axes of the object.")]
        scale: Option<[f64; 3]>,
        #[reflect(help = "The layer of the world that it belongs to.")]
        layer: Option<Option<String>>,
        #[reflect(help = ALWAYS)]
        always: Option<bool>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct These {
        #[reflect(unit = "object", help = THESE)]
        ids: Option<Vec<u64>>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct This {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Place {
        #[reflect(unit = "object", help = THESE)]
        ids: Option<Vec<u64>>,
        #[reflect(unit = "m", help = OF_PARENT)]
        at: Option<[f64; 3]>,
        #[reflect(unit = "m", help = "Moves it from where it is, after `at`.")]
        by: Option<[f64; 3]>,
        #[reflect(unit = "degrees", help = TURN)]
        turn: Option<[f64; 3]>,
        #[reflect(help = "Along the axes of the object.")]
        scale: Option<[f64; 3]>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct OnePlace {
        #[reflect(unit = "object")]
        id: u64,
        #[reflect(unit = "m", help = OF_PARENT)]
        at: Option<[f64; 3]>,
        #[reflect(unit = "degrees", help = TURN)]
        turn: Option<[f64; 3]>,
        #[reflect(help = "Along the axes of the object.")]
        scale: Option<[f64; 3]>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct PlaceEach {
        places: Vec<OnePlace>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Rename {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>,
        name: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Removed {
        #[reflect(unit = "object")]
        ids: Vec<u64>,
        #[reflect(help = "How many values elsewhere pointed at them, and are gone as well.")]
        links: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Duplicate {
        #[reflect(unit = "object", help = THESE)]
        ids: Option<Vec<u64>>,
        #[reflect(unit = "m", help = "How far from the first ones the copies are.")]
        by: Option<[f64; 3]>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Group {
        #[reflect(unit = "object", help = THESE)]
        ids: Option<Vec<u64>>,
        #[reflect(default = "Group".to_owned())]
        name: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct SetParent {
        #[reflect(unit = "object", help = THESE)]
        ids: Option<Vec<u64>>,
        #[reflect(unit = "object", help = "Without it they go with nothing.")]
        parent: Option<u64>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Hang {
        #[reflect(unit = "object", help = THESE)]
        ids: Option<Vec<u64>>,
        #[reflect(help = "A joint of the figure above. Without it they hang on the figure as a whole.")]
        joint: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct FromFile {
        #[reflect(help = "A model, an effect, a decal, a sound, a sound bank or a cutscene.")]
        path: String,
        #[reflect(unit = "m", help = "In the level.")]
        at: Option<[f64; 3]>
    }
}

reflect! {
    pub enum Part {
        Collider, Falling, Breakable, Joint, Vehicle, Wheel, Ragdoll, Light, Reverb, Camera,
        Finish, Spawn, Walker, Senses, NavLink, NavVolume, Path, Rides, Water
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct AddPart {
        #[reflect(unit = "object", help = THESE)]
        ids: Option<Vec<u64>>,
        part: Part
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Choose {
        #[reflect(unit = "object")]
        ids: Vec<u64>,
        #[reflect(default = false, help = "Those that are chosen already stay so.")]
        add: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct List {
        #[reflect(help = "A part of the name, in small or large letters.")]
        name: Option<String>,
        tag: Option<String>,
        #[reflect(help = "Only those that have this part, such as `light`.")]
        part: Option<String>,
        #[reflect(unit = "object", help = "Only those right below this one.")]
        parent: Option<u64>,
        #[reflect(help = "Only those that are chosen.", default = false)]
        chosen: bool,
        #[reflect(default = LISTED, min = 1.0, max = 100_000.0)]
        most: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Listed {
        #[reflect(unit = "object")]
        id: u64,
        name: String,
        #[reflect(unit = "object")]
        parent: Option<u64>,
        #[reflect(unit = "m", help = "In the level.")]
        at: [f64; 3],
        #[reflect(help = "The prefab that it is a copy of.")]
        prefab: Option<String>,
        parts: Vec<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct AllListed {
        objects: Vec<Listed>,
        #[reflect(help = "How many there are, also if not all of them are listed.")]
        count: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Object {
        #[reflect(unit = "object")]
        id: u64,
        name: String,
        #[reflect(unit = "object")]
        parent: Option<u64>,
        #[reflect(unit = "m", help = OF_PARENT)]
        at: [f64; 3],
        #[reflect(unit = "degrees", help = TURN)]
        turn: [f64; 3],
        scale: [f64; 3],
        #[reflect(unit = "m", help = "Where it is in the level.")]
        stands: [f64; 3],
        #[reflect(help = "The prefab that it is a copy of.")]
        prefab: Option<String>,
        layer: Option<String>,
        always: bool
    }
}

fn make<D: Desk>(desk: &mut D, new: With<Create, ObjectParts>) -> Result<Made, String> {
    let head = new.head;
    let mut components = Components::default();
    write(&mut components, new.change, &mut table(desk), parts::parts)?;
    needs_navigation(&mut desk.session_mut().editor, &components)?;
    let mut entity = Entity::new(head.name, components);
    entity.parent = head.parent;
    entity.layer = head.layer;
    entity.always = head.always;
    let here = match head.parent {
        Some(_) => [0.0; 3],
        None => desk.here(),
    };
    let at = head.at.map_or(here, |at| at.map(|v| v as f32));
    entity = entity.at(at);
    if let Some(turn) = head.turn {
        entity.transform.rotation = turned(turn);
    }
    if let Some(scale) = head.scale {
        entity.transform.scale = vector(scale);
    }
    let editor = &mut desk.session_mut().editor;
    let id = editor.add_as(head.id, entity).map_err(shown)?;
    Ok(Made { id })
}

/// Walkers and what guides them need a world with navigation, so a level gets it with the first.
pub(super) fn needs_navigation(editor: &mut LevelEditor, parts: &Components) -> Result<(), String> {
    let wants = parts.walker.is_some() || parts.nav_link.is_some() || parts.nav_volume.is_some();
    if !wants || !editor.level().world.navigation.is_empty() {
        return Ok(());
    }
    let done = editor.edit("Navigation", |tx| {
        tx.world().navigation = vec![WALKER_SIZE];
        Ok(())
    });
    done.map_err(shown)
}

fn change<D: Desk>(desk: &mut D, new: With<Change, ObjectParts>) -> Result<ManyMade, String> {
    let ids = meant(&desk.session().editor, new.head.ids.clone())?;
    let mut wanted = Vec::with_capacity(ids.len());
    for &id in &ids {
        let now = desk.session().editor.components(id);
        let mut now = now
            .ok_or_else(|| format!("there is no object {id}"))?
            .into_owned();
        write(&mut now, new.change.clone(), &mut table(desk), parts::parts)?;
        needs_navigation(&mut desk.session_mut().editor, &now)?;
        wanted.push(now);
    }
    let editor = &mut desk.session_mut().editor;
    let mut wanted = ids.iter().copied().zip(wanted);
    let done = editor.change_components("Change", None, &ids, |_, parts| {
        // It asks in the order of the ids.
        if let Some((_, new)) = wanted.next() {
            *parts = new;
        }
    });
    done.map_err(shown)?;
    let head = new.head;
    if head.at.is_some() || head.turn.is_some() || head.scale.is_some() {
        let to = Place {
            ids: Some(ids.clone()),
            at: head.at,
            by: None,
            turn: head.turn,
            scale: head.scale,
        };
        place(desk, to)?;
    }
    let editor = &mut desk.session_mut().editor;
    if head.name.is_some() || head.layer.is_some() || head.always.is_some() {
        let done = editor.edit("Change", |tx| {
            for &id in &ids {
                let entity = tx.entity(id)?;
                if let Some(name) = &head.name {
                    entity.name.clone_from(name);
                }
                if let Some(layer) = &head.layer {
                    entity.layer.clone_from(layer);
                }
                entity.always = head.always.unwrap_or(entity.always);
            }
            Ok(())
        });
        done.map_err(shown)?;
    }
    Ok(ManyMade { ids })
}

fn place<D: Desk>(desk: &mut D, to: Place) -> Result<ManyMade, String> {
    let editor = &mut desk.session_mut().editor;
    let ids = meant(editor, to.ids)?;
    let done = editor.change_places("Place", None, &ids, |_, place: &mut Transform| {
        if let Some(at) = to.at {
            place.translation = vector(at);
        }
        if let Some(by) = to.by {
            place.translation += vector(by);
        }
        if let Some(turn) = to.turn {
            place.rotation = turned(turn);
        }
        if let Some(scale) = to.scale {
            place.scale = vector(scale);
        }
    });
    done.map_err(shown)?;
    Ok(ManyMade { ids })
}

fn duplicate<D: Desk>(desk: &mut D, what: Duplicate) -> Result<ManyMade, String> {
    let editor = &mut desk.session_mut().editor;
    let ids = with_chosen(editor, what.ids, LevelEditor::duplicate_selected)?;
    if let Some(by) = what.by {
        let done = editor.change_places("Duplicate", None, &ids, |_, place| {
            place.translation += vector(by);
        });
        done.map_err(shown)?;
    }
    editor.select(ids.iter().copied());
    Ok(ManyMade { ids })
}

/// Lets objects go along the first path of the level.
fn add_ride(editor: &mut LevelEditor, ids: &[u64]) -> Result<(), String> {
    let mut paths = editor.objects().filter(|&id| editor.path(id).is_some());
    let path = paths.find(|id| !ids.contains(id));
    drop(paths);
    let path = path.ok_or("the level has no path to go along yet")?;
    let done = editor.change_components("Add Part", None, ids, |_, parts| {
        parts.rides.get_or_insert_with(|| Rides::new(path, 3.0));
        // Physics must not push it off its way.
        if let Some(collider) = &mut parts.collider
            && matches!(collider.body, Body::Static | Body::Dynamic { .. })
        {
            collider.body = Body::Kinematic;
        }
    });
    done.map_err(shown)
}

/// The middle and the sides of a model.
fn bounds(shapes: &impl Shapes, asset: &str) -> Option<[[f32; 3]; 2]> {
    let bounds = shapes.model_bounds(asset)?;
    let short = |v: DVec3| v.to_array().map(|v| v as f32);
    Some([short(bounds.center()), short(bounds.max - bounds.min)])
}

/// Lets something break. It needs a shape for physics that stands or falls.
fn add_breaking(parts: &mut Components, shapes: &impl Shapes) {
    let Some(model) = &parts.model else {
        return;
    };
    if parts.collider.is_none() && bounds(shapes, &model.asset).is_some() {
        let mut collider = new_collider(parts);
        reshape(&mut collider, "box", None, |asset| bounds(shapes, asset));
        parts.collider = Some(collider);
    }
    parts.breakable.get_or_insert_with(parts::concrete);
    fit_breaking(parts);
}

/// Says how something falls. Only what physics moves can fall, and it cannot be made of triangles.
fn add_falling(parts: &mut Components, shapes: &impl Shapes) {
    let mut collider = parts.collider.take().unwrap_or_else(|| new_collider(parts));
    if !matches!(collider.body, Body::Dynamic { .. }) {
        collider.body = Body::Dynamic { mass: MASS };
        if matches!(collider.shape, Shape::Mesh(_)) {
            reshape(&mut collider, "box", None, |asset| bounds(shapes, asset));
        }
    }
    parts.collider = Some(collider);
    parts.falling.get_or_insert_default();
}

/// Gives a part to all of the objects that lack it, with what is usual.
fn add_part<D: Desk>(desk: &mut D, what: AddPart) -> Result<ManyMade, String> {
    desk.session_mut().read_all();
    let shapes = desk.session().shapes().clone();
    let editor = &mut desk.session_mut().editor;
    let ids = meant(editor, what.ids.clone())?;
    let navigation = match what.part {
        Part::Walker => Some(NavKind::Walker),
        Part::NavLink => Some(NavKind::Link),
        Part::NavVolume => Some(NavKind::Volume),
        _ => None,
    };
    if let Some(kind) = navigation {
        with_chosen(editor, what.ids, |editor| editor.add_navigation_part(kind))?;
        return Ok(ManyMade { ids });
    }
    match what.part {
        Part::Joint => with_chosen(editor, what.ids, |editor| editor.join_selected(&shapes))?,
        Part::Vehicle => with_chosen(editor, what.ids, |editor| editor.make_vehicles(&shapes))?,
        Part::Wheel => with_chosen(editor, what.ids, |editor| editor.make_wheels(&shapes))?,
        Part::Rides => add_ride(editor, &ids)?,
        part => {
            let usual = editor.level().world.finish;
            let give = |_: u64, parts: &mut Components| match part {
                Part::Collider => {
                    let new = new_collider(parts);
                    parts.collider.get_or_insert(new);
                }
                Part::Breakable => add_breaking(parts, &shapes),
                Part::Falling => add_falling(parts, &shapes),
                Part::Ragdoll => {
                    parts.ragdoll.get_or_insert_default();
                }
                Part::Light => {
                    parts.light.get_or_insert_with(lamp);
                }
                Part::Reverb => {
                    parts.reverb.get_or_insert_with(ReverbZone::default);
                }
                Part::Camera => {
                    parts.camera.get_or_insert(CAMERA);
                }
                Part::Finish => {
                    // It begins as the level is.
                    parts.finish.get_or_insert(FinishZone {
                        finish: usual,
                        ..FinishZone::default()
                    });
                }
                Part::Path => {
                    parts.path.get_or_insert_with(new_path);
                }
                Part::Water => {
                    let new = new_water(parts);
                    parts.water.get_or_insert(new);
                }
                Part::Senses => {
                    parts.senses.get_or_insert_default();
                }
                Part::Spawn => {
                    parts.spawn.get_or_insert_with(|| "player".to_owned());
                }
                _ => {}
            };
            (editor.change_components("Add Part", None, &ids, give)).map_err(shown)?;
        }
    }
    Ok(ManyMade { ids })
}

fn has(c: &Components, kind: ComponentKind) -> bool {
    match kind {
        ComponentKind::Model => c.model.is_some(),
        ComponentKind::Collider => c.collider.is_some(),
        ComponentKind::Falling => c.falling.is_some(),
        ComponentKind::Breakable => c.breakable.is_some(),
        ComponentKind::Light => c.light.is_some(),
        ComponentKind::Effect => c.effect.is_some(),
        ComponentKind::Decal => c.decal.is_some(),
        ComponentKind::Sound => c.sound.is_some(),
        ComponentKind::Reverb => c.reverb.is_some(),
        ComponentKind::Camera => c.camera.is_some(),
        ComponentKind::Finish => c.finish.is_some(),
        ComponentKind::Walker => c.walker.is_some(),
        ComponentKind::NavLink => c.nav_link.is_some(),
        ComponentKind::NavVolume => c.nav_volume.is_some(),
        ComponentKind::Joint => c.joint.is_some(),
        ComponentKind::Vehicle => c.vehicle.is_some(),
        ComponentKind::Wheel => c.wheel.is_some(),
        ComponentKind::Ragdoll => c.ragdoll.is_some(),
        ComponentKind::ParentJoint => c.parent_joint.is_some(),
        ComponentKind::Grips => c.grips.is_some(),
        ComponentKind::Path => c.path.is_some(),
        ComponentKind::Rides => c.rides.is_some(),
        ComponentKind::Water => c.water.is_some(),
        ComponentKind::Sequence => c.sequence.is_some(),
        ComponentKind::Spawn => c.spawn.is_some(),
        ComponentKind::Mind => c.mind.is_some(),
        ComponentKind::Senses => c.senses.is_some(),
        ComponentKind::Script => c.script.is_some(),
        ComponentKind::Hidden => c.hidden,
        ComponentKind::Tags => !c.tags.is_empty(),
        ComponentKind::Properties => !c.properties.is_empty(),
    }
}

/// What a part is called in a change.
fn part_word(kind: ComponentKind) -> String {
    match kind {
        ComponentKind::Grips => "grips".to_owned(),
        kind => kind.as_str().replace('-', "_"),
    }
}

fn list<D: Desk>(desk: &mut D, what: List) -> Result<AllListed, String> {
    let editor = &desk.session().editor;
    let part = match &what.part {
        None => None,
        Some(word) => {
            let mut all = ComponentKind::ALL.into_iter();
            let part = all.find(|kind| part_word(*kind) == *word);
            Some(part.ok_or_else(|| format!("there is no part `{word}`"))?)
        }
    };
    let name = what.name.map(|name| name.to_lowercase());
    let (mut objects, mut count) = (Vec::new(), 0);
    for id in editor.objects() {
        let own = editor.name(id).unwrap_or_default();
        if what.chosen && !editor.selection().contains(&id)
            || what.parent.is_some() && editor.parent(id) != what.parent
            || name
                .as_ref()
                .is_some_and(|name| !own.to_lowercase().contains(name))
        {
            continue;
        }
        let Some(parts) = editor.components(id) else {
            continue;
        };
        if part.is_some_and(|part| !has(&parts, part))
            || what
                .tag
                .as_ref()
                .is_some_and(|tag| !parts.tags.contains(tag))
        {
            continue;
        }
        count += 1;
        if count > what.most {
            continue;
        }
        let words = ComponentKind::ALL
            .into_iter()
            .filter(|kind| has(&parts, *kind));
        objects.push(Listed {
            id,
            name: own.to_owned(),
            parent: editor.parent(id),
            at: numbers(editor.stands(id).translation),
            prefab: editor.prefab_of(id).map(str::to_owned),
            parts: words.map(part_word).collect(),
        });
    }
    Ok(AllListed { objects, count })
}

fn look<D: Desk>(desk: &mut D, what: This) -> Result<With<Object, ObjectParts>, String> {
    let editor = &desk.session().editor;
    let id = meant_one(editor, what.id)?;
    let (Some(at), Some(components)) = (editor.local(id), editor.components(id)) else {
        return Err(format!("there is no object {id}"));
    };
    let entity = editor.level().entities.get(&id);
    let head = Object {
        id,
        name: editor.name(id).unwrap_or_default().to_owned(),
        parent: editor.parent(id),
        at: numbers(at.translation),
        turn: degrees(at.rotation),
        scale: numbers(at.scale),
        stands: numbers(editor.stands(id).translation),
        prefab: editor.prefab_of(id).map(str::to_owned),
        layer: entity.and_then(|entity| entity.layer.clone()),
        always: entity.is_some_and(|entity| entity.always),
    };
    let all = read(components.as_ref(), &Paths(editor.level()), parts::parts);
    Ok(With::new(head, only_there(all)))
}

/// Without the parts that an object does not have.
pub(super) fn only_there(all: Value) -> Value {
    let Value::Struct(mut values) = all else {
        return all;
    };
    let nothing = Value::Option(Some(Box::new(Value::Option(None))));
    let empty = Value::Option(Some(Box::new(Value::List(Vec::new()))));
    // Only `hidden` is a yes or no by itself.
    let off = Value::Option(Some(Box::new(Value::Bool(false))));
    for value in &mut values {
        if *value == nothing || *value == empty || *value == off {
            *value = Value::Option(None);
        }
    }
    Value::Struct(values)
}

pub(super) fn add<D: Desk + 'static>(all: &mut Commands<D>) {
    use Effect::{Changes, Looks, Shows};
    let help = "Puts something new into the level and chooses it. It has the parts that are given.";
    all.add(command(
        ("object.create", "Create Object", help),
        Changes,
        make,
    ));
    let help = "Changes what objects are made of. What is not given stays as it is, `false` takes \
                a part or a value away, and a part that is new has the usual values.";
    all.add(command(
        ("object.change", "Change Object", help),
        Changes,
        change,
    ));
    let help = "Moves, turns and scales objects.";
    all.add(command(
        ("object.place", "Place Object", help),
        Changes,
        place,
    ));
    let place_each = |desk: &mut D, to: PlaceEach| {
        let editor = &mut desk.session_mut().editor;
        let ids: Vec<u64> = to.places.iter().map(|one| one.id).collect();
        if meant(editor, Some(ids.clone()))?.len() != ids.len() {
            return Err("an object has two places".to_owned());
        }
        let mut places = to.places.into_iter();
        let done = editor.change_places("Place", None, &ids, |_, place| {
            // It asks in the order of the ids.
            let Some(to) = places.next() else {
                return;
            };
            place.translation = to.at.map_or(place.translation, vector);
            place.rotation = to.turn.map_or(place.rotation, turned);
            place.scale = to.scale.map_or(place.scale, vector);
        });
        done.map_err(shown)?;
        Ok(ManyMade { ids })
    };
    let help = "Moves, turns and scales several objects, each to a place of its own.";
    all.add(command(
        ("object.place_each", "Place Objects", help),
        Changes,
        place_each,
    ));
    let rename = |desk: &mut D, what: Rename| {
        let editor = &mut desk.session_mut().editor;
        let id = meant_one(editor, what.id)?;
        editor.rename(id, &what.name).map_err(shown)?;
        Ok(Made { id })
    };
    all.add(command(
        (
            "object.rename",
            "Rename Object",
            "Gives an object another name.",
        ),
        Changes,
        rename,
    ));
    let remove = |desk: &mut D, what: These| {
        let editor = &mut desk.session_mut().editor;
        let ids = meant(editor, what.ids.clone())?;
        if ids.iter().any(|&id| id > MAX_AUTHORED_ENTITY_ID) {
            return Err("a part of a prefab copy cannot be removed; unpack the copy first".into());
        }
        let links = with_chosen(editor, what.ids, LevelEditor::delete_selected)?;
        let links = links as u64;
        Ok(Removed { ids, links })
    };
    let help = "Removes objects with everything below them, and what pointed at them.";
    all.add(command(("object.remove", "Delete", help), Changes, remove));
    let help = "Copies objects with everything below them, and chooses the copies.";
    all.add(command(
        ("object.duplicate", "Duplicate", help),
        Changes,
        duplicate,
    ));
    let group = |desk: &mut D, what: Group| {
        let editor = &mut desk.session_mut().editor;
        let id = with_chosen(editor, what.ids, |editor| editor.group_selected(&what.name))?;
        editor.select([id]);
        Ok(Made { id })
    };
    let help = "Puts objects below a new one in the middle of them, and chooses it. Nothing moves.";
    all.add(command(("object.group", "Group", help), Changes, group));
    let set_parent = |desk: &mut D, what: SetParent| {
        let editor = &mut desk.session_mut().editor;
        let ids = meant(editor, what.ids.clone())?;
        with_chosen(editor, what.ids, |editor| {
            editor.reparent_selected(what.parent)
        })?;
        Ok(ManyMade { ids })
    };
    let help = "Lets objects go with another one, or with none. Nothing moves.";
    all.add(command(
        ("object.set_parent", "Change Parent", help),
        Changes,
        set_parent,
    ));
    let hang = |desk: &mut D, what: Hang| {
        let editor = &mut desk.session_mut().editor;
        let ids = meant(editor, what.ids)?;
        editor
            .hang(&ids, what.joint.as_deref(), None)
            .map_err(shown)?;
        Ok(ManyMade { ids })
    };
    let help = "Hangs objects on a joint of the figure above them. Nothing moves.";
    all.add(command(
        ("object.hang", "Hang on Joint", help),
        Changes,
        hang,
    ));
    let from_file = |desk: &mut D, what: FromFile| {
        let here = desk.here().map(f64::from);
        let at = DVec3::from_array(what.at.unwrap_or(here));
        let id = desk.session_mut().place(&what.path, at).map_err(shown)?;
        Ok(Made { id })
    };
    let help = "Places a file of the project as a new object, and chooses it.";
    all.add(command(
        ("object.from_file", "Place File", help),
        Changes,
        from_file,
    ));
    let help = "Gives objects a part with the usual values, and what it needs besides. A vehicle \
                gets wheels, and a walker a body.";
    all.add(command(
        ("object.add_part", "Add Part", help),
        Changes,
        add_part,
    ));
    let take_apart = |desk: &mut D, what: These| {
        let editor = &mut desk.session_mut().editor;
        let ids = meant(editor, what.ids.clone())?;
        with_chosen(editor, what.ids, LevelEditor::remove_vehicles)?;
        Ok(ManyMade { ids })
    };
    let help = "Makes vehicles ordinary objects again, and their wheels too.";
    all.add(command(
        ("object.remove_vehicle", "Remove Vehicle", help),
        Changes,
        take_apart,
    ));
    let help = "Lists objects, also those that prefabs add.";
    all.add(command(("object.list", "List Objects", help), Looks, list));
    let help = "Says all about one object, in the words that `object.change` takes.";
    all.add(command(("object.read", "Read Object", help), Looks, look));
    let choose = |desk: &mut D, what: Choose| {
        let editor = &mut desk.session_mut().editor;
        if !what.ids.is_empty() {
            meant(editor, Some(what.ids.clone()))?;
        }
        let before = if what.add {
            editor.selection().clone()
        } else {
            Default::default()
        };
        editor.select(before.into_iter().chain(what.ids));
        let ids = editor.selection().iter().copied().collect();
        Ok(ManyMade { ids })
    };
    let help = "Chooses objects. Commands that name none are for those.";
    all.add(command(
        ("object.choose", "Choose Objects", help),
        Shows,
        choose,
    ));
    let choose_all = |desk: &mut D, _: Nothing| {
        let editor = &mut desk.session_mut().editor;
        let ids: Vec<u64> = editor.level().entities.keys().copied().collect();
        editor.select(ids.iter().copied());
        Ok(ManyMade { ids })
    };
    all.add(command(
        ("object.choose_all", "Select All", "Chooses every object."),
        Shows,
        choose_all,
    ));
}
