//! The properties of what is selected, or of the level if nothing is.
//!
//! Several objects can be selected. Only parts that all of them have show, and
//! a change goes to all of them in one undo step.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::SystemTime;

use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_editor::level_edit::{EditError, LevelEditor, ModelShapes, NavKind, Shapes, Viewport};
use game_editor::session::{Cast, Session};
use live_link::level_document::{
    Animation, AssetKind, Body, Camera, Collider, Components, Decal, Effect, Finish, FinishZone,
    LevelDocument, Light, LightKind, MAX_AUTHORED_ENTITY_ID, Model, ReverbZone, Script, Shape,
    Sound, Value, ZoneShape,
};
use studio_ui::controls::button::Button;
use studio_ui::controls::color::ColorSpec;
use studio_ui::controls::menu::{MenuEntry, menu_button};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::controls::text::TextField;
use studio_ui::units::Unit;
use studio_ui::{CommandSet, Edit, Icon, Palette, RichText, ScrollArea, Ui};

mod breakable;
mod level;
mod moving;
mod navigation;
mod path;
mod sequence;
mod shape;
mod thinking;
mod values;
mod water;

use shape::collider;
use values::{script, script_file, values};

/// Files of the project for each kind, to choose from.
pub type Files = BTreeMap<AssetKind, Vec<String>>;

/// One undo step for each change, however long a slider is dragged.
#[derive(Default)]
pub struct Steps {
    last: u64,
    /// The change under way.
    open: Option<u64>,
    /// Why the last change was refused, until one works.
    pub problem: Option<String>,
}

impl Steps {
    /// Turn what a control reports into steps. `change` makes the step with
    /// the token it is given.
    pub fn apply(
        &mut self,
        session: &mut Session,
        edit: Edit,
        change: impl FnOnce(&mut Session, u64) -> Result<(), EditError>,
    ) {
        if !edit.any() {
            return;
        }
        if edit.began || self.open.is_none() {
            self.last += 1;
            self.open = Some(self.last);
        }
        let token = self.last;
        if edit.cancelled {
            session.editor.take_back(token);
            self.problem = None;
        } else if edit.live {
            self.problem = change(session, token).err().map(|e| e.to_string());
        }
        if edit.committed || edit.cancelled {
            self.open = None;
        }
    }
}

#[derive(Default)]
pub struct Inspector {
    filter: String,
    pub steps: Steps,
    /// Turns as they were typed. A quaternion alone does not tell 180° around
    /// X from 180° around both others.
    turns: HashMap<u64, (Quat, [f64; 3])>,
    /// A value being typed, such as `speed = 5`.
    new_property: String,
    seen: Seen,
    events: BankEvents,
    casts: Casts,
    /// What is wrong with files, by their paths.
    pub wrong: Arc<BTreeMap<String, String>>,
}

/// The events of sound bank files, by path, as they were when the file was
/// last read.
#[derive(Default)]
pub struct BankEvents(BTreeMap<String, (Option<SystemTime>, Vec<String>)>);

impl BankEvents {
    /// Nothing if the file is missing or wrong, which shows elsewhere.
    fn of(&mut self, session: &Session, path: &str) -> &[String] {
        let file = session.root().join(path).metadata();
        let now = file.and_then(|file| file.modified()).ok();
        let known = self.0.get(path).is_some_and(|(then, _)| *then == now);
        if !known {
            let events = session.events_of(path).unwrap_or_default();
            self.0.insert(path.to_owned(), (now, events));
        }
        &self.0[path].1
    }
}

/// Who takes part in cutscenes, by the path of the file, and when their files were changed.
#[derive(Default)]
pub struct Casts(BTreeMap<String, (Vec<Option<SystemTime>>, Cast)>);

impl Casts {
    /// Nobody if a file is missing or wrong, which shows elsewhere.
    fn of(&mut self, session: &Session, path: &str) -> &Cast {
        let times = |cast: &Cast| -> Vec<_> {
            // At least the file itself, which has to be read again once it is right.
            let shots = cast.files.iter().map(String::as_str).skip(1);
            let changed = |path: &str| {
                let file = session.root().join(path).metadata();
                file.and_then(|file| file.modified()).ok()
            };
            std::iter::once(path).chain(shots).map(changed).collect()
        };
        let known = self.0.get(path);
        if !known.is_some_and(|(then, cast)| *then == times(cast)) {
            let cast = session.cast_of(path).unwrap_or_default();
            self.0.insert(path.to_owned(), (times(&cast), cast));
        }
        &self.0[path].1
    }
}

/// The parts of the selected objects as they were read last.
#[derive(Default)]
struct Seen {
    revision: u64,
    ids: Vec<u64>,
    parts: Vec<Components>,
}

impl Seen {
    fn update(&mut self, editor: &LevelEditor) {
        let same = self.revision == editor.revision()
            && self
                .ids
                .iter()
                .copied()
                .eq(editor.selection().iter().copied());
        if !same {
            self.revision = editor.revision();
            let all = editor.selection().iter();
            let all = all.filter_map(|&id| Some((id, editor.components(id)?.into_owned())));
            (self.ids, self.parts) = all.unzip();
        }
    }
}

/// What rows need to show and change parts.
struct Work<'a> {
    session: &'a mut Session,
    /// What is in hand there.
    viewport: &'a mut Viewport,
    steps: &'a mut Steps,
    ids: &'a [u64],
    parts: &'a [Components],
    files: &'a Files,
    events: &'a mut BankEvents,
    casts: &'a mut Casts,
    wrong: &'a BTreeMap<String, String>,
    /// A command that a row of a part asked for.
    picked: Option<&'static str>,
}

impl Work<'_> {
    /// `change` gets the place of the object in the selection.
    fn apply(&mut self, label: &str, edit: Edit, mut change: impl FnMut(usize, &mut Components)) {
        let ids = self.ids;
        self.steps.apply(self.session, edit, |session, token| {
            let place = |id| ids.binary_search(&id).unwrap_or(0);
            session
                .editor
                .change_components(label, Some(token), ids, |id, parts| {
                    change(place(id), parts);
                })
        });
    }

    fn all(&self, has: impl Fn(&Components) -> bool) -> bool {
        self.parts.iter().all(has)
    }

    /// Each value of a part that all have.
    fn values<T>(&self, get: impl Fn(&Components) -> Option<T>) -> Vec<T> {
        self.parts.iter().filter_map(get).collect()
    }

    fn number(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        spec: NumberSpec,
        default: Option<f64>,
        mut field: impl FnMut(&mut Components) -> Option<&mut f32>,
    ) {
        let before: Vec<f64> = self.read(&mut field, |&value| tidy(value));
        if before.len() != self.ids.len() {
            return;
        }
        let mut after = before.clone();
        let edit = rows.number(name, &mut after, spec, default);
        self.apply(name, edit, |at, parts| {
            if after[at] != before[at]
                && let Some(field) = field(parts)
            {
                *field = after[at] as f32;
            }
        });
    }

    fn whole(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        range: std::ops::RangeInclusive<u32>,
        default: Option<f64>,
        mut field: impl FnMut(&mut Components) -> Option<&mut u32>,
    ) {
        let before = self.read(&mut field, |&number| f64::from(number));
        if before.len() != self.ids.len() {
            return;
        }
        let mut after = before.clone();
        let spec = NumberSpec::default().range((*range.start()).into(), (*range.end()).into());
        let edit = rows.number(name, &mut after, spec.decimals(0, 0).speed(0.3), default);
        self.apply(name, edit, |at, parts| {
            if after[at] != before[at]
                && let Some(field) = field(parts)
            {
                *field = after[at].round() as u32;
            }
        });
    }

    fn vector(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        spec: NumberSpec,
        default: Option<[f64; 3]>,
        mut field: impl FnMut(&mut Components) -> Option<&mut [f32; 3]>,
    ) {
        let before: Vec<[f64; 3]> = self.read(&mut field, |value| value.map(tidy));
        if before.len() != self.ids.len() {
            return;
        }
        let mut after = before.clone();
        let edit = rows.vector(name, &mut after, spec, default);
        self.apply(name, edit, |at, parts| {
            if let Some(field) = field(parts) {
                keep(field, before[at], after[at]);
            }
        });
    }

    fn color(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        mut field: impl FnMut(&mut Components) -> Option<&mut [f32; 3]>,
    ) {
        let before = self.read(&mut field, |&[r, g, b]| [r, g, b, 1.0]);
        let mut after = before.clone();
        let edit = rows.color(name, &mut after, COLOR, None);
        self.apply(name, edit, |at, parts| {
            if after[at] != before[at]
                && let Some(field) = field(parts)
            {
                let [r, g, b, _] = after[at];
                *field = [r, g, b];
            }
        });
    }

    fn toggle(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        mut field: impl FnMut(&mut Components) -> Option<&mut bool>,
    ) {
        let mut values = self.read(&mut field, |&value| value);
        let edit = rows.toggle(name, &mut values, None);
        self.apply(name, edit, |at, parts| {
            if let Some(field) = field(parts) {
                *field = values[at];
            }
        });
    }

    fn text(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        get: impl Fn(&Components) -> String,
        set: impl Fn(&mut Components, &str),
    ) {
        let before: Vec<String> = self.parts.iter().map(get).collect();
        let mut after = before.clone();
        // A half typed text may be refused, so only the whole one counts.
        let edit = rows.whole_text(name, &mut after);
        self.apply(name, edit, |at, parts| {
            if after[at] != before[at] {
                set(parts, after[at].trim());
            }
        });
    }

    /// A list to choose from. `set` gets the new choice.
    fn choice(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        options: &[&str],
        get: impl Fn(&Components) -> usize,
        set: impl Fn(&mut Components, usize),
    ) {
        let before: Vec<usize> = self.parts.iter().map(get).collect();
        let mut after = before.clone();
        let edit = rows.choice(name, &mut after, options, None);
        self.apply(name, edit, |at, parts| {
            if after[at] != before[at] {
                set(parts, after[at]);
            }
        });
    }

    /// A file of the project. `set` gets its name in the asset table, or
    /// nothing to take it away.
    fn file(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        kind: AssetKind,
        get: impl Fn(&Components) -> Option<&String>,
        set: impl Fn(&mut Components, Option<String>),
    ) {
        let level = self.session.editor.level();
        let mut after: Vec<Option<String>> = (self.parts.iter())
            .map(|parts| get(parts).map(|asset| asset_path(level, asset)))
            .collect();
        let edit = file_row(rows, name, kind, self.files, &mut after);
        let ids = self.ids;
        self.steps.apply(self.session, edit, |session, token| {
            let wanted = match after.first() {
                Some(Some(path)) => Some(session.use_file(path, name, token)?),
                _ => None,
            };
            session
                .editor
                .change_components(name, Some(token), ids, |_, parts| {
                    set(parts, wanted.clone());
                })
        });
    }

    fn read<F, T>(
        &self,
        field: &mut impl FnMut(&mut Components) -> Option<&mut F>,
        get: impl Fn(&F) -> T,
    ) -> Vec<T> {
        let mut all = Vec::with_capacity(self.parts.len());
        for parts in self.parts {
            // One accessor serves reading and writing, so reading needs a copy.
            let mut parts = parts.clone();
            all.extend(field(&mut parts).map(|value| get(value)));
        }
        all
    }
}

const COLOR: ColorSpec = ColorSpec {
    alpha: false,
    hdr: false,
};

/// The file behind a name of the asset table.
pub fn asset_path(level: &LevelDocument, name: &str) -> String {
    let known = level.assets.get(name);
    known.map_or_else(|| name.to_owned(), |asset| asset.path.clone())
}

pub fn file_row(
    rows: &mut Rows<'_, '_>,
    name: &str,
    kind: AssetKind,
    files: &Files,
    values: &mut [Option<String>],
) -> Edit {
    let available: Vec<&str> = (files.get(&kind).into_iter().flatten())
        .map(String::as_str)
        .collect();
    let spec = AssetSpec {
        kind: kind.as_str(),
        icon: file_icon(kind),
        available: &available,
    };
    rows.asset(name, values, spec)
}

pub fn file_icon(kind: AssetKind) -> Icon {
    match kind {
        AssetKind::Model => Icon::Mesh,
        AssetKind::Texture => Icon::Image,
        AssetKind::Sound | AssetKind::SoundBank => Icon::Sound,
        AssetKind::Script => Icon::Script,
        AssetKind::Animation => Icon::Curve,
        AssetKind::Effect => Icon::Sparks,
        AssetKind::Decal | AssetKind::ColorTable => Icon::Image,
        AssetKind::Material => Icon::Material,
        AssetKind::Mind => Icon::Tree,
        AssetKind::Sequence => Icon::Camera,
        AssetKind::Screen => Icon::Select,
        AssetKind::Font => Icon::Letter,
        AssetKind::Ground | AssetKind::Data => Icon::File,
    }
}

/// The shortest number that is the same `f32`: 0.1 and not 0.10000000149.
pub fn tidy(value: f32) -> f64 {
    value.to_string().parse().unwrap_or_else(|_| value.into())
}

/// Write only what changed, so that nothing else is rounded.
fn keep(field: &mut [f32; 3], before: [f64; 3], after: [f64; 3]) {
    for axis in 0..3 {
        if after[axis] != before[axis] {
            field[axis] = after[axis] as f32;
        }
    }
}

const fn from_zero(spec: NumberSpec) -> NumberSpec {
    spec.range(0.0, f64::INFINITY)
}

/// For sizes, which physics wants above zero.
fn size() -> NumberSpec {
    NumberSpec::length().range(0.001, f64::INFINITY)
}

fn degrees(least: f64, most: f64) -> NumberSpec {
    // The level stores these in degrees, unlike turns.
    NumberSpec::default()
        .range(least, most)
        .speed(0.25)
        .decimals(0, 1)
}

impl Inspector {
    /// Call this when another level is open.
    pub fn reset(&mut self) {
        self.seen = Seen::default();
        self.steps.open = None;
        self.steps.problem = None;
        self.turns.clear();
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        session: &mut Session,
        viewport: &mut Viewport,
        commands: &mut CommandSet,
        files: &Files,
    ) -> Option<&'static str> {
        let mut picked = None;
        let _ = TextField::new("Filter properties")
            .hint("Filter")
            .icon(Icon::Search)
            .show(ui, &mut self.filter);
        if let Some(problem) = &self.steps.problem {
            let color = Palette::of(ui).error;
            ui.label(RichText::new(problem).color(color));
        }
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if session.editor.selection().is_empty() {
                level::show(ui, session, &mut self.steps, &self.filter, files);
            } else {
                picked = self.objects(ui, session, viewport, commands, files);
            }
        });
        picked
    }

    fn objects(
        &mut self,
        ui: &mut Ui,
        session: &mut Session,
        viewport: &mut Viewport,
        commands: &mut CommandSet,
        files: &Files,
    ) -> Option<&'static str> {
        self.seen.update(&session.editor);
        let Self {
            filter,
            steps,
            turns,
            new_property,
            seen,
            events,
            casts,
            wrong,
        } = self;
        let mut work = Work {
            session,
            viewport,
            steps,
            ids: &seen.ids,
            parts: &seen.parts,
            files,
            events,
            casts,
            wrong,
            picked: None,
        };
        // Drafts and open menus belong to the objects they were made for.
        ui.push_id(&seen.ids, |ui| {
            PropertyGrid::new("Properties")
                .filter(filter)
                .show(ui, |rows| {
                    rows.section("Object", |rows| object(rows, &mut work));
                    rows.section("Place", |rows| place(rows, &mut work, turns));
                    parts(rows, &mut work);
                    values(rows, &mut work, new_property);
                    let mut picked = work.picked.take();
                    let graph = [("edit_graph", "Edit Graph"), ("new_graph", "Make Graph…")];
                    let offered = |id: &str| commands.get(id).is_some_and(|c| c.enabled);
                    for (id, title, name, icon) in [
                        ("edit_bank", "Sound bank file", "Edit Bank", Icon::Sound),
                        (
                            "edit_effect",
                            "Particle effect",
                            "Edit Effect",
                            Icon::Sparks,
                        ),
                        ("edit_decal", "Decal", "Edit Decal", Icon::Image),
                        (
                            "edit_material",
                            "Material of nodes",
                            "Edit Material",
                            Icon::Material,
                        ),
                        ("edit_mind", "Mind file", "Edit Mind", Icon::Tree),
                        (
                            "edit_sequence",
                            "Cutscene editor",
                            "Edit Cutscene",
                            Icon::Camera,
                        ),
                    ] {
                        if offered(id) {
                            rows.section(title, |rows| {
                                let button = Button::new(name).icon(icon);
                                picked = picked.or(rows.ui().add(button).clicked().then_some(id));
                            });
                        }
                    }
                    if let Some((id, name)) = graph.into_iter().find(|(id, _)| offered(id)) {
                        rows.section("Animation graph", |rows| {
                            let button = Button::new(name).icon(Icon::Curve);
                            picked = picked.or(rows.ui().add(button).clicked().then_some(id));
                        });
                    }
                    rows.section("Add Part", |rows| {
                        picked = picked.or(missing(rows, &mut work, commands));
                    });
                    picked
                })
        })
        .inner
    }
}

fn object(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let ids = work.ids;
    let part = ids.iter().any(|&id| id > MAX_AUTHORED_ENTITY_ID);
    let editor = &work.session.editor;
    if let &[id] = ids {
        let mut name = [editor.name(id).unwrap_or_default().to_owned()];
        let prefab = editor.prefab_of(id).map(str::to_owned);
        if part {
            rows.row("Name", None, |ui, _, _| ui.label(name[0].as_str()));
        } else {
            let edit = rows.whole_text("Name", &mut name);
            work.steps.apply(work.session, edit, |session, _| {
                session.editor.rename(id, name[0].trim())
            });
        }
        if let Some(prefab) = prefab {
            rows.row("Copy of", None, |ui, _, _| ui.label(prefab));
        }
    } else {
        let many = format!("{} objects", ids.len());
        rows.row("Selected", None, |ui, _, _| ui.label(many));
    }
    work.text(
        rows,
        "Tags",
        |parts| parts.tags.iter().cloned().collect::<Vec<_>>().join(", "),
        |parts, text| {
            let tags = text.split(',').map(str::trim).filter(|tag| !tag.is_empty());
            parts.tags = tags.map(str::to_owned).collect::<BTreeSet<_>>();
        },
    );
}

fn place(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, turns: &mut HashMap<u64, (Quat, [f64; 3])>) {
    let ids = work.ids;
    let editor = &work.session.editor;
    let places: Vec<_> = ids.iter().filter_map(|&id| editor.local(id)).collect();
    if places.len() != ids.len() {
        return;
    }
    let at = |id: u64| ids.binary_search(&id).unwrap_or(0);

    let positions: Vec<[f64; 3]> = (places.iter())
        .map(|p| p.translation.to_array().map(tidy))
        .collect();
    let mut after = positions.clone();
    let edit = rows.vector("Position", &mut after, NumberSpec::length(), Some([0.0; 3]));
    work.steps.apply(work.session, edit, |session, token| {
        let editor = &mut session.editor;
        editor.change_places("Move", Some(token), ids, |id, place| {
            let mut to = place.translation.to_array();
            keep(&mut to, positions[at(id)], after[at(id)]);
            place.translation = Vec3::from_array(to);
        })
    });

    turns.retain(|id, _| ids.binary_search(id).is_ok());
    let angles: Vec<[f64; 3]> = (ids.iter().zip(&places))
        .map(|(&id, place)| match turns.get(&id) {
            Some((turn, typed)) if *turn == place.rotation => *typed,
            _ => {
                let (x, y, z) = place.rotation.to_euler_xyz();
                [x, y, z].map(f64::from)
            }
        })
        .collect();
    let mut after = angles.clone();
    let edit = rows.vector("Turn", &mut after, NumberSpec::angle(), Some([0.0; 3]));
    work.steps.apply(work.session, edit, |session, token| {
        let editor = &mut session.editor;
        editor.change_places("Rotate", Some(token), ids, |id, place| {
            let wanted = after[at(id)];
            if wanted != angles[at(id)] {
                let [x, y, z] = wanted.map(|angle| angle as f32);
                place.rotation = Quat::from_euler_xyz(x, y, z).normalize();
                turns.insert(id, (place.rotation, wanted));
            }
        })
    });

    let scales: Vec<[f64; 3]> = (places.iter())
        .map(|p| p.scale.to_array().map(tidy))
        .collect();
    let mut after = scales.clone();
    let spec = NumberSpec::default().range(0.001, f64::INFINITY);
    let edit = rows.vector("Scale", &mut after, spec, Some([1.0; 3]));
    work.steps.apply(work.session, edit, |session, token| {
        let editor = &mut session.editor;
        editor.change_places("Scale", Some(token), ids, |id, place| {
            let mut to = place.scale.to_array();
            keep(&mut to, scales[at(id)], after[at(id)]);
            place.scale = Vec3::from_array(to);
        })
    });
    on_joint(rows, work);
}

/// Which joint of the figure above them objects hang on.
fn on_joint(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let ids = work.ids;
    let editor = &work.session.editor;
    let mut above = ids.iter().map(|&id| editor.joints_above(id));
    let Some(mut names) = above.next() else {
        return;
    };
    if !above.all(|other| other == names) {
        return;
    }
    // One that the model does not have any more shows, too.
    for name in ids.iter().filter_map(|&id| editor.parent_joint(id)) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return;
    }
    let names: Vec<String> = names.into_iter().map(str::to_owned).collect();
    let options: Vec<&str> = std::iter::once("None")
        .chain(names.iter().map(String::as_str))
        .collect();
    let now = |&id: &u64| {
        let joint = editor.parent_joint(id);
        joint.map_or(0, |joint| {
            let at = names.iter().position(|name| name == joint);
            at.map_or(0, |at| at + 1)
        })
    };
    let before: Vec<usize> = ids.iter().map(now).collect();
    let mut after = before.clone();
    let edit = rows.choice("On joint", &mut after, &options, None);
    work.steps.apply(work.session, edit, |session, token| {
        let changed = ids.iter().zip(before.iter().zip(&after));
        let changed = changed.filter(|(_, (before, after))| before != after);
        let changed: Vec<(u64, usize)> = changed.map(|(id, (_, after))| (*id, *after)).collect();
        // A choice is the same for all that it changes.
        let Some(&(_, choice)) = changed.first() else {
            return Ok(());
        };
        let ids: Vec<u64> = changed.into_iter().map(|(id, _)| id).collect();
        let joint = choice.checked_sub(1).map(|at| names[at].as_str());
        session.editor.hang(&ids, joint, Some(token))
    });
}

const VEHICLE: &str = "Vehicle";

/// The sections of all parts that every selected object has.
fn parts(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    type Take = fn(&mut Components);
    type Show = fn(&mut Rows<'_, '_>, &mut Work<'_>);
    type Has = fn(&Components) -> bool;
    let sections: [(&str, Has, Take, Show); 28] = [
        ("Model", |c| c.model.is_some(), |c| c.model = None, model),
        (
            "Physics Shape",
            |c| c.collider.is_some(),
            |c| c.collider = None,
            collider,
        ),
        (
            "Breaking",
            |c| c.breakable.is_some(),
            |c| c.breakable = None,
            breakable::breakable,
        ),
        (
            "Falling",
            |c| c.falling.is_some(),
            |c| c.falling = None,
            moving::falling,
        ),
        (
            "Joint",
            |c| c.joint.is_some(),
            |c| c.joint = None,
            moving::joint,
        ),
        (
            VEHICLE,
            |c| c.vehicle.is_some(),
            |c| c.vehicle = None,
            moving::vehicle,
        ),
        (
            "Wheel",
            |c| c.wheel.is_some(),
            |c| c.wheel = None,
            moving::wheel,
        ),
        (
            "Ragdoll",
            |c| c.ragdoll.is_some(),
            |c| c.ragdoll = None,
            moving::ragdoll,
        ),
        ("Light", |c| c.light.is_some(), |c| c.light = None, light),
        (
            "Effect",
            |c| c.effect.is_some(),
            |c| c.effect = None,
            effect,
        ),
        ("Decal", |c| c.decal.is_some(), |c| c.decal = None, decal),
        ("Sound", |c| c.sound.is_some(), |c| c.sound = None, sound),
        (
            "Reverb Zone",
            |c| c.reverb.is_some(),
            |c| c.reverb = None,
            reverb,
        ),
        (
            "Finish of Pictures",
            |c| c.finish.is_some(),
            |c| c.finish = None,
            finish_zone,
        ),
        (
            "Camera",
            |c| c.camera.is_some(),
            |c| c.camera = None,
            camera,
        ),
        (
            "Cutscene",
            |c| c.sequence.is_some(),
            |c| c.sequence = None,
            sequence::sequence,
        ),
        (
            "Start Place",
            |c| c.spawn.is_some(),
            |c| c.spawn = None,
            start,
        ),
        (
            "Walker",
            |c| c.walker.is_some(),
            |c| c.walker = None,
            navigation::walker,
        ),
        (
            "Mind",
            |c| c.mind.is_some(),
            |c| c.mind = None,
            |rows, work| thinking::file(rows, work, "What it does"),
        ),
        (
            "Senses",
            |c| c.senses.is_some(),
            |c| c.senses = None,
            thinking::senses,
        ),
        (
            "Nav Link",
            |c| c.nav_link.is_some(),
            |c| c.nav_link = None,
            navigation::link,
        ),
        (
            "Nav Volume",
            |c| c.nav_volume.is_some(),
            |c| c.nav_volume = None,
            navigation::volume,
        ),
        ("Path", |c| c.path.is_some(), |c| c.path = None, path::path),
        ("Road", path::has_road, path::take_road, path::road),
        (
            "Along the Path",
            path::has_rows,
            path::take_rows,
            path::along,
        ),
        (
            "Ride",
            |c| c.rides.is_some(),
            |c| c.rides = None,
            path::rides,
        ),
        (
            "Water",
            |c| c.water.is_some(),
            |c| c.water = None,
            water::water,
        ),
        (
            "Script",
            |c| c.script.is_some(),
            |c| c.script = None,
            script,
        ),
    ];
    for (title, has, take, show) in sections {
        if work.all(has) && rows.removable_section(title, |rows| show(rows, work)) {
            if title == VEHICLE {
                // Its wheels are nothing without it.
                let done = work.session.editor.remove_vehicles();
                work.steps.problem = done.err().map(|e| e.to_string());
                continue;
            }
            let label = format!("Remove {title}");
            work.apply(&label, Edit::INSTANT, |_, parts| take(parts));
        }
    }
}

fn model(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    model_file(rows, work, "Model file");
    materials(rows, work);
    work.file(
        rows,
        "Animation graph",
        AssetKind::Animation,
        |parts| match &parts.model.as_ref()?.animation {
            Some(Animation::Graph(asset)) => Some(asset),
            _ => None,
        },
        |parts, asset| {
            if let Some(model) = &mut parts.model {
                model.animation = asset.map(Animation::Graph);
            }
        },
    );
    // The graph decides which clips play.
    let has_graph = |c: &Components| {
        let animation = c.model.as_ref().and_then(|model| model.animation.as_ref());
        matches!(animation, Some(Animation::Graph(_)))
    };
    if work.parts.iter().any(has_graph) {
        return;
    }
    // Clips can only be chosen from a model that all share.
    let shown = work.values(|c| c.model.as_ref().map(|m| m.asset.clone()));
    let clips: Vec<String> = match shown.first() {
        Some(first) if shown.iter().all(|other| other == first) => {
            let rig = work.session.model(first).map(|model| model.rig.clone());
            let clips = rig.flatten();
            clips.map_or_else(Vec::new, |rig| rig.clip_names())
        }
        _ => Vec::new(),
    };
    if clips.is_empty() {
        return;
    }
    let options: Vec<&str> = std::iter::once("None")
        .chain(clips.iter().map(String::as_str))
        .collect();
    work.choice(
        rows,
        "Animation",
        &options,
        |parts| {
            let animation = parts.model.as_ref().and_then(|m| m.animation.as_ref());
            let clip = match animation {
                Some(Animation::Clip(clip)) => clips.iter().position(|c| c == clip),
                _ => None,
            };
            clip.map_or(0, |at| at + 1)
        },
        |parts, choice| {
            if let Some(model) = &mut parts.model {
                model.animation = choice
                    .checked_sub(1)
                    .map(|at| Animation::Clip(clips[at].clone()));
            }
        },
    );
}

/// What it wears in place of the materials in its file: on all of it, and on each that has a name.
fn materials(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let shown = work.values(|c| c.model.as_ref().map(|m| m.asset.clone()));
    let one = shown
        .first()
        .filter(|first| shown.iter().all(|m| m == *first));
    let model = one.and_then(|asset| work.session.model(asset));
    let named = model.iter().flat_map(|model| &model.document.materials);
    let mut names: BTreeSet<String> = named.filter_map(|m| m.name.clone()).collect();
    // One that the file does not have any more can still be taken away.
    let worn = work.parts.iter().filter_map(|parts| parts.model.as_ref());
    names.extend(worn.flat_map(|model| model.materials.keys().cloned()));
    names.remove("");
    for part in std::iter::once(String::new()).chain(names) {
        let label = match part.is_empty() {
            true => "Material".to_owned(),
            false => format!("Material on “{part}”"),
        };
        work.file(
            rows,
            &label,
            AssetKind::Material,
            |parts| parts.model.as_ref()?.materials.get(&part),
            |parts, asset| {
                if let Some(model) = &mut parts.model {
                    match asset {
                        Some(asset) => model.materials.insert(part.clone(), asset),
                        None => model.materials.remove(&part),
                    };
                }
            },
        );
    }
}

fn model_file(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, name: &str) {
    work.file(
        rows,
        name,
        AssetKind::Model,
        |parts| parts.model.as_ref().map(|model| &model.asset),
        |parts, asset| {
            // A graph may suit the other model too, a clip belongs to its file.
            // So does what is on all of it, but not what is on a material by its name.
            let old = parts.model.take();
            parts.model = asset.map(|asset| {
                let mut model = Model::new(asset);
                if let Some(old) = old {
                    let graph = |now: &Animation| matches!(now, Animation::Graph(_));
                    model.animation = old.animation.filter(graph);
                    model.materials = old.materials;
                    model.materials.retain(|part, _| part.is_empty());
                }
                model
            });
        },
    );
}

fn light(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.choice(
        rows,
        "Kind",
        &["Point", "Spot", "Directional"],
        |parts| match parts.light.as_ref().map(|light| light.kind) {
            Some(LightKind::Point { .. }) | None => 0,
            Some(LightKind::Spot { .. }) => 1,
            Some(LightKind::Directional) => 2,
        },
        |parts, kind| {
            let Some(light) = &mut parts.light else {
                return;
            };
            let range = match light.kind {
                LightKind::Point { range } | LightKind::Spot { range, .. } => range,
                LightKind::Directional => 10.0,
            };
            light.kind = match kind {
                0 => LightKind::Point { range },
                1 => spot(range),
                _ => LightKind::Directional,
            };
        },
    );
    work.color(rows, "Color", |c| Some(&mut c.light.as_mut()?.color));
    let strength = from_zero(NumberSpec::default()).speed(0.02);
    work.number(rows, "Strength", strength, None, |c| {
        Some(&mut c.light.as_mut()?.intensity)
    });
    work.number(rows, "Reach", size(), None, |c| {
        match &mut c.light.as_mut()?.kind {
            LightKind::Point { range } | LightKind::Spot { range, .. } => Some(range),
            LightKind::Directional => None,
        }
    });
    let bulb = Some(f64::from(Light::SIZE));
    work.number(rows, "Lamp size", size(), bulb, |c| {
        let light = c.light.as_mut()?;
        (light.kind != LightKind::Directional).then_some(&mut light.size)
    });
    // The bright middle never gets wider than the whole.
    let narrow = |c: &Components| match c.light.as_ref().map(|l| l.kind) {
        Some(LightKind::Spot { inner, outer, .. }) => [inner.into(), outer.into()],
        _ => [0.0, 89.0],
    };
    let most = work.parts.iter().map(|c| narrow(c)[1]).fold(89.0, f64::min);
    let least = work.parts.iter().map(|c| narrow(c)[0]).fold(0.0, f64::max);
    work.number(
        rows,
        "Bright to °",
        degrees(0.0, most),
        None,
        |c| match &mut c.light.as_mut()?.kind {
            LightKind::Spot { inner, .. } => Some(inner),
            _ => None,
        },
    );
    work.number(
        rows,
        "Dark from °",
        degrees(least, 89.0),
        None,
        |c| match &mut c.light.as_mut()?.kind {
            LightKind::Spot { outer, .. } => Some(outer),
            _ => None,
        },
    );
    work.toggle(rows, "Shadows", |c| Some(&mut c.light.as_mut()?.shadows));
}

pub fn spot(range: f32) -> LightKind {
    LightKind::Spot {
        range,
        inner: 20.0,
        outer: 30.0,
    }
}

fn effect(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    effect_file(rows, work, "Effect file");
    let share = || NumberSpec::percent().range(0.0, 10.0);
    work.number(rows, "Amount", share(), Some(1.0), |c| {
        Some(&mut c.effect.as_mut()?.amount)
    });
    work.number(rows, "Size", share(), Some(1.0), |c| {
        Some(&mut c.effect.as_mut()?.size)
    });
    work.number(rows, "Speed", share(), Some(1.0), |c| {
        Some(&mut c.effect.as_mut()?.speed)
    });
    work.color(rows, "Tint", |c| {
        c.effect.as_mut()?.tint.first_chunk_mut::<3>()
    });
    let opacity = NumberSpec::percent().range(0.0, 1.0);
    work.number(rows, "Opacity", opacity, Some(1.0), |c| {
        c.effect.as_mut()?.tint.last_mut()
    });
}

fn effect_file(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, name: &str) {
    work.file(
        rows,
        name,
        AssetKind::Effect,
        |parts| parts.effect.as_ref().map(|effect| &effect.asset),
        |parts, asset| {
            parts.effect = asset.map(|asset| match parts.effect.take() {
                Some(effect) => Effect { asset, ..effect },
                None => Effect::new(asset),
            });
        },
    );
}

fn decal(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    decal_file(rows, work, "Decal file");
    let size = NumberSpec::percent().range(0.01, 100.0);
    work.number(rows, "Size", size, Some(1.0), |c| {
        Some(&mut c.decal.as_mut()?.size)
    });
    work.whole(rows, "Picture", 0..=4095, Some(0.0), |c| {
        Some(&mut c.decal.as_mut()?.picture)
    });
    work.color(rows, "Tint", |c| {
        c.decal.as_mut()?.tint.first_chunk_mut::<3>()
    });
    let opacity = NumberSpec::percent().range(0.0, 1.0);
    work.number(rows, "Opacity", opacity, Some(1.0), |c| {
        c.decal.as_mut()?.tint.last_mut()
    });
    rows.row("", None, |ui, _, _| {
        ui.label("It lies on what is below it. Turn it to put it on a wall.")
    });
}

fn decal_file(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, name: &str) {
    work.file(
        rows,
        name,
        AssetKind::Decal,
        |parts| parts.decal.as_ref().map(|decal| &decal.asset),
        |parts, asset| {
            parts.decal = asset.map(|asset| match parts.decal.take() {
                Some(decal) => Decal { asset, ..decal },
                None => Decal::new(asset),
            });
        },
    );
}

fn sound(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    sound_file(rows, work, "Sound file");
    sound_bank(rows, work, "Sound bank");
    event(rows, work);
    let loud = NumberSpec::percent().range(0.0, 4.0);
    work.number(rows, "Volume", loud, Some(1.0), |c| {
        Some(&mut c.sound.as_mut()?.volume)
    });
    let speed = NumberSpec::percent().range(0.1, 4.0);
    work.number(rows, "Pitch", speed, Some(1.0), |c| {
        Some(&mut c.sound.as_mut()?.pitch)
    });
    let reach = from_zero(NumberSpec::length());
    work.number(rows, "Reach", reach, None, |c| {
        Some(&mut c.sound.as_mut()?.range)
    });
    if work.all(|c| c.sound.as_ref().is_some_and(|sound| sound.range == 0.0)) {
        rows.row("", None, |ui, _, _| ui.label("Heard everywhere"));
    }
    work.toggle(rows, "Repeats", |c| Some(&mut c.sound.as_mut()?.looping));
    work.toggle(rows, "Plays at start", |c| {
        Some(&mut c.sound.as_mut()?.autoplay)
    });
}

fn sound_file(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, name: &str) {
    work.file(
        rows,
        name,
        AssetKind::Sound,
        |parts| {
            parts
                .sound
                .as_ref()
                .filter(|sound| sound.event.is_none())
                .map(|sound| &sound.asset)
        },
        |parts, asset| {
            parts.sound = asset.map(|asset| match parts.sound.take() {
                Some(sound) => Sound {
                    asset,
                    event: None,
                    ..sound
                },
                None => Sound {
                    asset,
                    event: None,
                    volume: 1.0,
                    pitch: 1.0,
                    range: 20.0,
                    looping: true,
                    autoplay: true,
                },
            });
        },
    );
}

fn sound_bank(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, name: &str) {
    let level = work.session.editor.level();
    let bank = |parts: &Components| {
        let sound = parts.sound.as_ref().filter(|sound| sound.event.is_some())?;
        Some(asset_path(level, &sound.asset))
    };
    let mut after: Vec<Option<String>> = work.parts.iter().map(bank).collect();
    let edit = file_row(rows, name, AssetKind::SoundBank, work.files, &mut after);
    let ids = work.ids;
    work.steps.apply(work.session, edit, |session, token| {
        let Some(Some(path)) = after.first() else {
            let take = |_, parts: &mut Components| parts.sound = None;
            return (session.editor).change_components(name, Some(token), ids, take);
        };
        let events = session.events_of(path)?;
        let Some(first) = events.first() else {
            let why = format!("`{path}` has no events yet. Edit it first.");
            return Err(EditError::Refused(why));
        };
        let asset = session.use_file(path, name, token)?;
        let change = |_, parts: &mut Components| {
            let new = || Sound {
                asset: asset.clone(),
                event: None,
                volume: 1.0,
                pitch: 1.0,
                range: 20.0,
                looping: true,
                autoplay: true,
            };
            let sound = parts.sound.get_or_insert_with(new);
            sound.asset.clone_from(&asset);
            let old = sound.event.take().filter(|event| events.contains(event));
            sound.event = old.or_else(|| Some(first.clone()));
        };
        (session.editor).change_components(name, Some(token), ids, change)
    });
}

/// Which event of a bank an object plays, if all play from the same bank.
fn event(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let banks = work.values(|c| {
        let sound = c.sound.as_ref().filter(|sound| sound.event.is_some())?;
        Some(sound.asset.clone())
    });
    let Some(bank) = banks.first() else {
        return;
    };
    if banks.len() != work.ids.len() || banks.iter().any(|other| other != bank) {
        return;
    }
    let path = asset_path(work.session.editor.level(), bank);
    let mut names = work.events.of(work.session, &path).to_vec();
    let known = names.len();
    let event = |c: &Components| c.sound.as_ref()?.event.clone();
    for name in work.values(event) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let gone = |(at, name): (usize, &String)| match at < known {
        true => name.clone(),
        false => format!("{name} (not in the bank)"),
    };
    let shown: Vec<String> = names.iter().enumerate().map(gone).collect();
    let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
    work.choice(
        rows,
        "Event",
        &shown,
        |c| {
            (names
                .iter()
                .position(|name| event(c).as_ref() == Some(name)))
            .unwrap_or(0)
        },
        |c, at| {
            if let Some(sound) = &mut c.sound {
                sound.event = Some(names[at].clone());
            }
        },
    );
}

fn reverb(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    zone(rows, work, |c| Some(&mut c.reverb.as_mut()?.shape));
    let decay = NumberSpec::default().range(0.1, 20.0).speed(0.05);
    work.number(rows, "Decay", decay, Some(2.0), |c| {
        Some(&mut c.reverb.as_mut()?.decay)
    });
    let unit = NumberSpec::percent().range(0.0, 1.0);
    work.number(rows, "Damping", unit, Some(0.35), |c| {
        Some(&mut c.reverb.as_mut()?.damping)
    });
    work.number(rows, "Wet", unit, Some(0.35), |c| {
        Some(&mut c.reverb.as_mut()?.wet)
    });
    work.number(rows, "Send", unit, Some(0.5), |c| {
        Some(&mut c.reverb.as_mut()?.send)
    });
    let fade = from_zero(NumberSpec::length());
    work.number(rows, "Fade", fade, Some(2.0), |c| {
        Some(&mut c.reverb.as_mut()?.fade)
    });
    priority(rows, work, |c| Some(&mut c.reverb.as_mut()?.priority));
}

/// The shape of a zone.
fn zone(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    shape: fn(&mut Components) -> Option<&mut ZoneShape>,
) {
    let kinds = work.read(&mut { shape }, |shape| match shape {
        ZoneShape::Box(_) => 0_usize,
        ZoneShape::Sphere { .. } => 1,
    });
    let mut after = kinds.clone();
    let edit = rows.choice("Shape", &mut after, &["Box", "Ball"], None);
    work.apply("Shape", edit, |at, parts| {
        if after[at] != kinds[at]
            && let Some(shape) = shape(parts)
        {
            *shape = match after[at] {
                0 => ZoneShape::Box([10.0, 4.0, 10.0]),
                _ => ZoneShape::Sphere { radius: 8.0 },
            };
        }
    });
    // These are only there if all of them have the shape.
    if kinds.iter().all(|kind| *kind == 0) {
        work.vector(rows, "Sides", size(), None, move |c| match shape(c)? {
            ZoneShape::Box(sides) => Some(sides),
            ZoneShape::Sphere { .. } => None,
        });
    }
    work.number(rows, "Radius", size(), None, move |c| match shape(c)? {
        ZoneShape::Sphere { radius } => Some(radius),
        ZoneShape::Box(_) => None,
    });
}

/// Which of two zones counts that overlap.
fn priority(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    slot: fn(&mut Components) -> Option<&mut i32>,
) {
    let before = work.read(&mut { slot }, |priority| f64::from(*priority));
    let mut after = before.clone();
    let spec = NumberSpec::default().decimals(0, 0).speed(0.2);
    let edit = rows.number("Priority", &mut after, spec, Some(0.0));
    work.apply("Priority", edit, |at, parts| {
        if after[at] != before[at]
            && let Some(priority) = slot(parts)
        {
            *priority = after[at].round() as i32;
        }
    });
}

/// How pictures are finished that are taken from within.
fn finish_zone(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    zone(rows, work, |c| Some(&mut c.finish.as_mut()?.shape));
    let fade = from_zero(NumberSpec::length());
    work.number(rows, "Fade", fade, Some(2.0), |c| {
        Some(&mut c.finish.as_mut()?.fade)
    });
    priority(rows, work, |c| Some(&mut c.finish.as_mut()?.priority));
    let has_table = work.session.editor.level().world.color_table.is_some();
    let mut usual = Finish::default();
    let numbers = usual
        .numbers()
        .map(|(name, value, range)| (name, *value, range));
    for (at, (name, usual, [least, most])) in numbers.into_iter().enumerate() {
        if name == "table" && !has_table {
            continue;
        }
        let spec = NumberSpec::default()
            .range(least.into(), most.into())
            .speed(0.01);
        let label = level::finish_label(name);
        work.number(rows, label, spec, Some(usual.into()), |c| {
            let numbers = c.finish.as_mut()?.finish.numbers();
            Some(numbers.into_iter().nth(at)?.1)
        });
    }
    for (at, (name, _)) in usual.colors().into_iter().enumerate() {
        work.color(rows, level::finish_label(name), |c| {
            let colors = c.finish.as_mut()?.finish.colors();
            Some(colors.into_iter().nth(at)?.1)
        });
    }
}

fn camera(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.number(rows, "Height of view °", degrees(1.0, 179.0), None, |c| {
        Some(&mut c.camera.as_mut()?.fov)
    });
    work.number(rows, "Sees from", size(), None, |c| {
        Some(&mut c.camera.as_mut()?.near)
    });
    work.number(rows, "Sees to", size(), None, |c| {
        Some(&mut c.camera.as_mut()?.far)
    });
    work.choice(
        rows,
        "Is sharp",
        &["Everywhere", "At a distance"],
        |c| usize::from(c.camera.is_some_and(|camera| camera.focus.is_some())),
        |c, to| {
            if let Some(camera) = &mut c.camera {
                camera.focus = (to == 1).then_some(3.0);
            }
        },
    );
    // These are only there if all of them have a distance.
    work.number(rows, "Sharp at", size(), None, |c| {
        c.camera.as_mut()?.focus.as_mut()
    });
    if work
        .parts
        .iter()
        .all(|c| c.camera.is_some_and(|camera| camera.focus.is_some()))
    {
        let [least, most] =
            [Camera::STOPS.start(), Camera::STOPS.end()].map(|stop| f64::from(*stop));
        let stops = NumberSpec::default().range(least, most).speed(0.02);
        work.number(
            rows,
            "Stop f/",
            stops,
            Some(Camera::USUAL.stop.into()),
            |c| Some(&mut c.camera.as_mut()?.stop),
        );
        let edges = NumberSpec::default().decimals(0, 0).speed(0.1);
        let edges = edges.range(0.0, f64::from(*Camera::BLADES.end()));
        let before = work.read(
            &mut |c: &mut Components| Some(&mut c.camera.as_mut()?.blades),
            |blades| f64::from(*blades),
        );
        let mut after = before.clone();
        let edit = rows.number("Edges of spots", &mut after, edges, Some(0.0));
        work.apply("Edges of spots", edit, |at, parts| {
            if after[at] != before[at]
                && let Some(camera) = &mut parts.camera
            {
                camera.blades = after[at].round() as u32;
            }
        });
    }
    work.toggle(rows, "Used at start", |c| {
        Some(&mut c.camera.as_mut()?.active)
    });
}

fn start(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    work.text(
        rows,
        "Who starts here",
        |parts| parts.spawn.clone().unwrap_or_default(),
        |parts, who| parts.spawn = Some(who.to_owned()),
    );
}

/// Slots and buttons for parts that some of the objects lack.
fn missing(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    commands: &mut CommandSet,
) -> Option<&'static str> {
    let kinds: [(&'static str, bool); 19] = [
        ("part_collider", work.all(|c| c.collider.is_some())),
        // What breaks falls as its material says.
        (
            "part_falling",
            !work.all(|c| {
                let falls = |c: &Collider| matches!(c.body, Body::Dynamic { .. });
                let falls = c.collider.as_ref().is_some_and(falls);
                falls && c.falling.is_none() && c.breakable.is_none()
            }),
        ),
        // Only a model can break, and what breaks has no limbs.
        (
            "part_breakable",
            !work.all(|c| c.model.is_some() && c.breakable.is_none() && c.ragdoll.is_none()),
        ),
        (
            "part_ragdoll",
            !work.all(|c| c.breakable.is_none() && c.ragdoll.is_none()),
        ),
        ("part_joint", work.all(|c| c.joint.is_some())),
        ("part_vehicle", work.all(|c| c.vehicle.is_some())),
        // A wheel hangs on a vehicle.
        (
            "part_wheel",
            work.all(|c| c.wheel.is_some())
                || !work.ids.iter().all(|&id| {
                    let editor = &work.session.editor;
                    let above = editor.parent(id);
                    above.is_some_and(|above| editor.vehicle(above).is_some())
                }),
        ),
        ("part_light", work.all(|c| c.light.is_some())),
        ("part_reverb", work.all(|c| c.reverb.is_some())),
        ("part_camera", work.all(|c| c.camera.is_some())),
        ("part_finish", work.all(|c| c.finish.is_some())),
        ("part_start", work.all(|c| c.spawn.is_some())),
        ("part_walker", work.all(|c| c.walker.is_some())),
        ("part_senses", work.all(|c| c.senses.is_some())),
        ("part_nav_link", work.all(|c| c.nav_link.is_some())),
        ("part_nav_volume", work.all(|c| c.nav_volume.is_some())),
        ("part_path", work.all(|c| c.path.is_some())),
        ("part_ride", work.all(|c| c.rides.is_some())),
        ("part_water", work.all(|c| c.water.is_some())),
    ];
    let entries: Vec<MenuEntry> = (kinds.iter())
        .filter(|(_, there)| !there)
        .map(|&(id, _)| MenuEntry::Command(id))
        .collect();
    let mut picked = None;
    if !entries.is_empty() {
        rows.row("Other", None, |ui, _, _| {
            picked = menu_button(ui, Icon::Plus, "Add part", commands, &entries);
        });
    }
    if !work.all(|c| c.model.is_some()) {
        model_file(rows, work, "Model");
    }
    if !work.all(|c| c.effect.is_some()) {
        effect_file(rows, work, "Effect");
    }
    if !work.all(|c| c.decal.is_some()) {
        decal_file(rows, work, "Decal");
    }
    if !work.all(|c| c.sound.is_some()) {
        sound_file(rows, work, "Sound");
        sound_bank(rows, work, "Sound bank");
    }
    if !work.all(|c| c.sequence.is_some()) {
        sequence::file(rows, work, "Cutscene");
    }
    if !work.all(|c| c.mind.is_some()) {
        thinking::file(rows, work, "Mind");
    }
    if !work.all(|c| c.script.is_some()) {
        script_file(rows, work, "Script");
    }
    picked
}

/// Give a part to all selected objects that lack it.
pub fn add_part(
    editor: &mut LevelEditor,
    part: &str,
    shapes: &ModelShapes,
) -> Result<(), EditError> {
    let navigation = match part {
        "part_walker" => Some(NavKind::Walker),
        "part_nav_link" => Some(NavKind::Link),
        "part_nav_volume" => Some(NavKind::Volume),
        _ => None,
    };
    if let Some(kind) = navigation {
        return editor.add_navigation_part(kind);
    }
    match part {
        "part_joint" => return editor.join_selected(shapes),
        "part_vehicle" => return editor.make_vehicles(shapes),
        "part_wheel" => return editor.make_wheels(shapes),
        "part_ride" => return path::add_ride(editor),
        _ => {}
    }
    let ids: Vec<u64> = editor.selection().iter().copied().collect();
    let usual = editor.level().world.finish;
    editor.change_components("Add Part", None, &ids, |_, parts| match part {
        "part_collider" => {
            let shape = match &parts.model {
                Some(model) => Shape::Mesh(model.asset.clone()),
                None => Shape::Box([1.0; 3]),
            };
            let new = || Collider::new(shape, Body::Static);
            parts.collider.get_or_insert_with(new);
        }
        "part_breakable" => breakable::add(parts, shapes),
        "part_falling" => {
            parts.falling.get_or_insert_default();
        }
        "part_ragdoll" => {
            parts.ragdoll.get_or_insert_default();
        }
        "part_light" => {
            parts.light.get_or_insert_with(lamp);
        }
        "part_reverb" => {
            parts.reverb.get_or_insert_with(ReverbZone::default);
        }
        "part_camera" => {
            parts.camera.get_or_insert(CAMERA);
        }
        "part_finish" => {
            parts.finish.get_or_insert(FinishZone {
                finish: usual,
                ..FinishZone::default()
            });
        }
        "part_path" => {
            parts.path.get_or_insert_with(path::new_path);
        }
        "part_water" => water::add(parts),
        "part_senses" => {
            parts.senses.get_or_insert_default();
        }
        "part_start" => {
            parts.spawn.get_or_insert_with(|| "player".to_owned());
        }
        _ => {}
    })
}

pub fn lamp() -> Light {
    Light {
        kind: LightKind::Point { range: 10.0 },
        color: [1.0; 3],
        intensity: 5.0,
        size: Light::SIZE,
        shadows: false,
    }
}

pub const CAMERA: Camera = Camera::USUAL;
