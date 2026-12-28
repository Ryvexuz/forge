//! Shows an open level as a cutscene has it at some time, by the rules of the game: places are next
//! to the object that has the cutscene, and what has no keys is as it was.

use std::collections::BTreeMap;
use std::sync::Arc;

use animation_core::clip::SampledClip;
use animation_core::graph_def::GraphDef;
use foundation::transform::Transform;
use game_runtime::world::{
    Animation, Model, ReadyGraph, Rest, Rig, SCENE_MATERIAL, STEP, SceneDress, ToldClip, View,
    has_place, looking, next_to, scene_looks, seen_by,
};
use game_script::GraphValue;
use game_script::space::{place, unplace};
use live_link::level_document::{
    self, AssetKind, Content, Entity, MAX_AUTHORED_ENTITY_ID, PrefabInstance,
};
use sequence::{PartNow, Sequence};

use super::Session;
use crate::commands::{Step, changes};
use crate::level_edit::{Act, Acted, EditError, LevelEditor, Look, Posed};

/// Seconds before something changes hands at which everything still is as before.
const JUST: f64 = 1e-4;
/// How long an animation graph gets to follow the values of a cutscene.
const SETTLE: f64 = 1.5;

/// Files that a cutscene needs and the level may not have.
pub trait Reads {
    /// `None` while it is still being read, or if it cannot be.
    fn model(&mut self, path: &str) -> Option<Arc<Model>>;
    fn graph(&mut self, path: &str) -> Option<Arc<GraphDef>>;
}

/// What to show.
#[derive(Clone, Copy)]
pub struct Moment<'a> {
    /// The path of the cutscene in the project.
    pub file: &'a str,
    /// Its files are named from the folder of the project.
    pub sequence: &'a Arc<Sequence>,
    /// Seconds from its beginning.
    pub time: f64,
    /// Whether moving whoever plays a role is up to the cutscene, also if it does not say yet
    /// where they are.
    pub leads_all: bool,
}

/// What is known of the cutscene that shows, so that the next moment is quick.
#[derive(Default)]
pub(super) struct Rehearsing {
    /// What the rest was made from.
    of: Option<(Arc<Sequence>, u64, Option<u64>)>,
    time: f64,
    rests: BTreeMap<(String, u64), Rest>,
    clips: BTreeMap<(String, Option<String>, String), Arc<SampledClip>>,
    graphs: BTreeMap<String, Option<(Arc<GraphDef>, ReadyGraph)>>,
    guests: BTreeMap<String, u64>,
    /// The object that has a cutscene, by the path of its file, and the level that this is of.
    owners: (u64, BTreeMap<String, Option<u64>>),
}

/// Who plays, for one cutscene.
struct Stage<'a> {
    sequence: &'a Arc<Sequence>,
    /// Where the object with the cutscene is.
    base: Transform,
    cast: Vec<(String, u64)>,
    leads_all: bool,
}

impl Session {
    /// The object whose cutscene is in this file, or has it as a shot. A selected one goes before
    /// others.
    pub fn scene_of(&mut self, file: &str) -> Option<u64> {
        let editor = &self.editor;
        let known = |id: &u64| {
            let asset = &editor.sequence(*id)?.asset;
            let path = &editor.level().assets.get(asset)?.path;
            (path == file).then_some(*id)
        };
        if let Some(id) = editor.selection().iter().find_map(known) {
            return Some(id);
        }
        let revision = editor.revision();
        if self.rehearsing.owners.0 != revision {
            self.rehearsing.owners = (revision, BTreeMap::new());
        }
        if let Some(owner) = self.rehearsing.owners.1.get(file) {
            return *owner;
        }
        let owner = editor.objects().find_map(|id| known(&id)).or_else(|| {
            editor.objects().find(|&id| {
                let asset = editor.sequence(id).map(|sequence| &sequence.asset);
                let asset = asset.and_then(|asset| editor.level().assets.get(asset));
                let cast = asset.and_then(|asset| self.cast_of(&asset.path).ok());
                cast.is_some_and(|cast| cast.files.iter().any(|path| path == file))
            })
        });
        self.rehearsing.owners.1.insert(file.to_owned(), owner);
        owner
    }

    /// Who plays the roles of a cutscene, as the level says.
    pub fn players_of(&mut self, file: &str) -> BTreeMap<String, u64> {
        let owner = self.scene_of(file);
        let scene = owner.and_then(|id| self.editor.sequence(id));
        let mut roles = scene.map(|scene| scene.roles.clone()).unwrap_or_default();
        roles.retain(|_, id| self.editor.exists(*id));
        roles
    }

    /// Gives a role to an object, or to nobody, as a step of the level. A level that does not have
    /// the cutscene yet gets it.
    pub fn set_player(
        &mut self,
        file: &str,
        role: &str,
        object: Option<u64>,
    ) -> Result<(), EditError> {
        let owner = match (self.scene_of(file), object) {
            (Some(owner), _) => owner,
            (None, None) => return Ok(()),
            (None, Some(_)) => {
                let chosen = self.editor.selection().clone();
                let inputs = [("path", file.into()), ("at", [0.0; 3].into())];
                let step = Step::once("Place File");
                changes::ask(self, "object.from_file", inputs, step)?;
                let owner = self.editor.selection().first().copied();
                self.editor.select(chosen);
                match owner {
                    Some(owner) => owner,
                    None => return Ok(()),
                }
            }
        };
        let label = format!("Role {role}");
        changes::change_components(self, Step::once(&label), &[owner], |_, parts| {
            if let Some(scene) = &mut parts.sequence {
                match object {
                    Some(id) => scene.roles.insert(role.to_owned(), id),
                    None => scene.roles.remove(role),
                };
            }
        })
    }

    /// Shows the level as a cutscene has it, or with `None` as it is. The level does not change.
    pub fn rehearse(&mut self, moment: Option<Moment<'_>>, reads: &mut dyn Reads) {
        let Some(moment) = moment else {
            self.rehearsing = Rehearsing::default();
            let led: Vec<u64> = self.editor.moved_away().collect();
            led.into_iter().for_each(|id| self.editor.let_lead(id));
            self.editor.set_act(Act::default());
            return;
        };
        let owner = self.scene_of(moment.file);
        let sequence = moment.sequence;
        let revision = self.editor.revision();
        let same = self.rehearsing.of.as_ref().is_some_and(|(old, at, of)| {
            Arc::ptr_eq(old, sequence) && (*at, *of) == (revision, owner)
        });
        self.forget_hands(&moment);
        if !same {
            self.rehearsing.rests.clear();
            self.rehearsing.of = Some((sequence.clone(), revision, owner));
        }
        self.rehearsing.time = moment.time;
        let mut players = self.players_of(moment.file);
        let guests = self.guests(sequence, &mut players);
        let base = self
            .editor
            .as_authored(|editor| owner.map(|owner| editor.stands(owner)));
        // Those above come first, so that what hangs on them knows where they are.
        let above = |id: u64| std::iter::successors(Some(id), |&id| self.editor.parent(id)).count();
        let known = |role: &String| Some((role.clone(), *players.get(role)?));
        let mut cast: Vec<(String, u64)> = sequence.roles().iter().filter_map(known).collect();
        cast.sort_by_key(|(_, id)| above(*id));
        let stage = Stage {
            sequence,
            base: base.unwrap_or_default(),
            cast,
            leads_all: moment.leads_all,
        };
        let act = Act {
            guests,
            ..Act::default()
        };
        let shown = std::mem::take(&mut self.rehearsing);
        let mut work = Work {
            session: self,
            known: shown,
            reads,
            stage,
            guests: act,
        };
        let act = work.at(moment.time);
        self.rehearsing = work.known;
        self.editor.set_act(act);
    }

    /// Who plays a role now, also if the cutscene made them itself.
    pub fn who_plays(&mut self, file: &str, role: &str) -> Option<u64> {
        let guest = self.rehearsing.guests.get(role).copied();
        let guest = guest.filter(|id| self.editor.act().guests.contains_key(id));
        guest.or_else(|| self.players_of(file).get(role).copied())
    }

    /// Where the object with a cutscene is, which its places are next to.
    pub fn scene_place(&mut self, file: &str) -> Transform {
        let owner = self.scene_of(file);
        let place = self
            .editor
            .as_authored(|editor| owner.map(|owner| editor.stands(owner)));
        place.unwrap_or_default()
    }

    /// Where an object is, as a cutscene would have to say it: next to the object with the
    /// cutscene, or next to who holds it now.
    pub fn place_in_scene(&mut self, file: &str, id: u64) -> Option<Transform> {
        let held = self.editor.act().objects.get(&id);
        if held.is_some_and(|acted| acted.tie.is_some()) {
            return self.editor.local(id);
        }
        let base = self.scene_place(file);
        self.editor
            .exists(id)
            .then(|| unplace(base, self.editor.stands(id)))
    }

    /// What somebody moved stays there until the cutscene has something else to say of it.
    fn forget_hands(&mut self, moment: &Moment<'_>) {
        // A drag goes on whatever becomes of it.
        if self.editor.dragging() {
            return;
        }
        let moved: Vec<u64> = self.editor.moved_away().collect();
        if moved.is_empty() {
            return;
        }
        let players = self.players_of(moment.file);
        for id in moved {
            let role = players.iter().find(|(_, player)| **player == id);
            let stays = role.is_some_and(|(role, _)| {
                self.rehearsing.of.as_ref().is_some_and(|(old, ..)| {
                    let time = self.rehearsing.time;
                    time == moment.time
                        && (Arc::ptr_eq(old, moment.sequence)
                            || old.part(role, time) == moment.sequence.part(role, time))
                })
            });
            if !stays {
                self.editor.let_lead(id);
            }
        }
    }

    /// Those that the cutscene makes for itself, and their part in it.
    fn guests(
        &mut self,
        sequence: &Sequence,
        players: &mut BTreeMap<String, u64>,
    ) -> BTreeMap<u64, Entity> {
        let level = self.editor.level();
        let known = &mut self.rehearsing.guests;
        known.retain(|_, id| !level.entities.contains_key(id));
        let mut guests = BTreeMap::new();
        for role in sequence.roles() {
            let Some(prefab) = sequence
                .spawns(role)
                .filter(|_| !players.contains_key(role))
            else {
                continue;
            };
            if !level.prefabs.contains_key(prefab) {
                continue;
            }
            let id = known.get(role).copied().or_else(|| {
                let free = |id: &u64| {
                    !level.entities.contains_key(id) && !known.values().any(|known| known == id)
                };
                (1..=MAX_AUTHORED_ENTITY_ID).rev().find(free)
            });
            let Some(id) = id else {
                continue;
            };
            known.insert(role.clone(), id);
            players.insert(role.clone(), id);
            let mut entity = Entity::new(role, level_document::Components::default());
            entity.content = Content::Instance(PrefabInstance {
                prefab: prefab.to_owned(),
                ..PrefabInstance::default()
            });
            guests.insert(id, entity);
        }
        guests
    }

    /// Files that a cutscene needs came or changed.
    pub fn forget_rehearsed(&mut self) {
        self.rehearsing.rests.clear();
        self.rehearsing.clips.clear();
        self.rehearsing.graphs.clear();
    }

    /// The figure of an object: its own model, or the first below it that can move.
    pub fn figure_of(&self, id: u64) -> Option<(u64, Arc<Rig>)> {
        self.editor.figures_at(id).into_iter().find_map(|id| {
            let model = self.editor.model(id)?;
            Some((id, self.model(&model.asset)?.rig.clone()?))
        })
    }

    /// What the camera on an object or below it sees, as the game would show it. Without one it
    /// looks the way the object faces, with the lens of `usual`.
    pub fn seen_by(&self, id: u64, usual: Option<&View>) -> Option<View> {
        let editor = &self.editor;
        let mut below = editor.below(id).into_iter();
        if let Some((id, camera)) = below.find_map(|id| Some((id, editor.camera(id)?))) {
            return Some(seen_by(camera, editor.stands(id)));
        }
        let mut view = looking(editor.exists(id).then(|| editor.stands(id))?);
        if let Some(usual) = usual {
            (view.fov_y, view.near, view.far) = (usual.fov_y, usual.near, usual.far);
        }
        Some(view)
    }

    /// What players see without a cutscene: the camera that is marked active, else the first one.
    pub fn own_view(&self) -> Option<View> {
        let editor = &self.editor;
        let cameras = editor
            .objects()
            .filter_map(|id| Some((id, editor.camera(id)?)));
        let (id, camera) = cameras.min_by_key(|(id, camera)| (!camera.active, *id))?;
        Some(seen_by(camera, editor.stands(id)))
    }
}

/// Works out one moment.
struct Work<'a> {
    session: &'a mut Session,
    known: Rehearsing,
    reads: &'a mut dyn Reads,
    stage: Stage<'a>,
    /// Nothing but those that the cutscene makes for itself.
    guests: Act,
}

impl Work<'_> {
    /// Everything at some time.
    fn at(&mut self, time: f64) -> Act {
        let sequence = self.stage.sequence.clone();
        let mut act = self.guests.clone();
        let cast = std::mem::take(&mut self.stage.cast);
        let parts: Vec<_> = (cast.iter())
            .map(|(role, id)| (role, *id, sequence.part(role, time)))
            .collect();
        self.stage.cast.clone_from(&cast);
        for (role, id, part) in &parts {
            self.values(&mut act, *id, part);
            self.pose(&mut act, role, *id, part, time, false);
        }
        // What hangs on somebody first, for that needs no other place.
        let mut free = Vec::new();
        for (role, id, part) in &parts {
            let since = sequence.tied_since(role, time);
            // Without a place, those that it makes for itself are where the cutscene is.
            let guest = self.guests.guests.contains_key(id);
            let leads = has_place(part) || since.is_some() || guest || self.stage.leads_all;
            if !leads {
                continue;
            }
            let rest = self.rest(role, *id, since);
            let next = next_to(part, &rest);
            match &part.held {
                Some(held) => {
                    let to = cast.iter().find(|(role, _)| role == held.to);
                    if let Some((_, to)) = to {
                        let acted = act.objects.entry(*id).or_default();
                        acted.tie = Some((*to, held.joint.map(str::to_owned)));
                        acted.local = Some(next);
                    }
                }
                None => free.push((*id, next)),
            }
        }
        for (id, next) in free {
            let world = place(self.stage.base, next);
            let local = self.with(&mut act, |editor| unplace(editor.space_of(id), world));
            act.objects.entry(id).or_default().local = Some(local);
        }
        act
    }

    /// Asks the level something while it is shown like this.
    fn with<R>(&mut self, act: &mut Act, ask: impl FnOnce(&LevelEditor) -> R) -> R {
        self.session.editor.while_acted(act, ask)
    }

    /// The same for the level as it is, with those that the cutscene makes for itself.
    fn in_level<R>(&mut self, ask: impl FnOnce(&LevelEditor) -> R) -> R {
        self.session.editor.while_acted(&mut self.guests, ask)
    }

    /// Where a role is without keys: as in the level, or where it was when it last took hold of
    /// something or let go. The game does that in the first step at or after this time. Everything
    /// is still as the step before left it then, but for the roles whose names come first: those
    /// have made the step already.
    fn rest(&mut self, role: &str, id: u64, since: Option<f64>) -> Rest {
        let key = (role.to_owned(), since.unwrap_or(-1.0).to_bits());
        if let Some(rest) = self.known.rests.get(&key) {
            return *rest;
        }
        let base = self.stage.base;
        let next = match since {
            None => {
                let own = self.in_level(|editor| editor.stands(id));
                match self.guests.guests.contains_key(&id) {
                    true => own,
                    false => unplace(base, own),
                }
            }
            Some(since) => {
                let step = (since / STEP - 1e-3).ceil() * STEP;
                let sequence = self.stage.sequence.clone();
                let held = sequence
                    .part(role, (since + JUST).min(sequence.length()))
                    .held;
                let to = held.and_then(|held| {
                    let to = self.stage.cast.iter().find(|(role, _)| role == held.to)?;
                    Some((to.0.clone(), to.1, held.joint.map(str::to_owned)))
                });
                let begins = since < JUST;
                let mut act = match begins {
                    true => self.guests.clone(),
                    false => self.at((step - STEP).max(0.0)),
                };
                let mut before = self.with(&mut act, |editor| editor.stands(id));
                if begins && self.guests.guests.contains_key(&id) {
                    before = place(base, before);
                }
                match to {
                    Some((holder, to, joint)) => {
                        if holder.as_str() < role && !begins {
                            // Whoever holds it does not ask where it is, so any place will do.
                            self.known.rests.insert(key.clone(), Rest::new(before));
                            act = self.at(step.min(sequence.length()));
                        } else if begins {
                            // The cutscene has not moved the figure yet.
                            let part = PartNow::default();
                            self.pose(&mut act, &holder, to, &part, 0.0, true);
                        }
                        let tied = Acted {
                            tie: Some((to, joint)),
                            ..Acted::default()
                        };
                        act.objects.insert(id, tied);
                        self.with(&mut act, |editor| unplace(editor.space_of(id), before))
                    }
                    None => unplace(base, before),
                }
            }
        };
        let rest = Rest::new(next);
        self.known.rests.insert(key, rest);
        rest
    }

    /// Gives a role what the cutscene changes about it, as far as it shows in a picture.
    fn values(&mut self, act: &mut Act, id: u64, part: &PartNow<'_>) {
        let looks = || {
            let known = |name: &str| {
                name.starts_with(SCENE_MATERIAL) || scene_looks().any(|(look, _)| look == name)
            };
            part.values.iter().filter(move |(name, _)| known(name))
        };
        let fov = part.values.iter().find(|(name, _)| *name == "camera.fov");
        if fov.is_none() && looks().next().is_none() {
            return;
        }
        let (dress, own_light, camera) = self.in_level(|editor| {
            let light = editor.light(id);
            let values = looks().map(|(name, value)| (*name, value.as_slice()));
            let dress = SceneDress::new(light, editor.effect(id), values);
            (dress, light.cloned(), editor.camera(id).cloned())
        });
        let acted = act.objects.entry(id).or_default();
        if let (Some(mut camera), Some(&[fov])) = (camera, fov.map(|(_, value)| value.as_slice())) {
            camera.fov = fov.clamp(1.0, 179.0);
            acted.camera = Some(camera);
        }
        if looks().next().is_none() {
            return;
        }
        acted.look = Some(Look {
            visible: dress.visible,
            lit: own_light.is_none() || dress.light.is_some(),
            tint: dress.tint,
            glow: dress.glow,
            effect: dress.effect,
        });
        acted.light = dress.light.or(own_light);
        acted.given = dress.values;
    }

    /// Moves the figure of a role. With `always` also if the cutscene has nothing to say of it.
    fn pose(
        &mut self,
        act: &mut Act,
        role: &str,
        id: u64,
        part: &PartNow<'_>,
        time: f64,
        always: bool,
    ) {
        let shapes = || {
            let named = part.values.iter();
            named.filter_map(|(name, value)| Some((name.strip_prefix("shape.")?, *value.first()?)))
        };
        let follows = part
            .values
            .iter()
            .any(|(name, _)| name.starts_with("graph."));
        if !always && part.clips.is_empty() && shapes().next().is_none() && !follows {
            return;
        }
        let figures = self.in_level(|editor| {
            let figures = editor.figures_at(id).into_iter();
            let model = |id: u64| Some((id, editor.model(id)?.clone()));
            figures.filter_map(model).collect::<Vec<_>>()
        });
        let figure = figures.into_iter().find_map(|(id, model)| {
            let made = self.session.model(&model.asset)?.clone();
            let rig = made.rig.clone()?;
            Some((id, model, made, rig))
        });
        let Some((figure, model, made, rig)) = figure else {
            return;
        };
        let mut told = Vec::new();
        for now in &part.clips {
            let key = (
                model.asset.clone(),
                now.file.map(str::to_owned),
                now.clip.to_owned(),
            );
            let known = self.known.clips.get(&key).cloned();
            let clip = known.or_else(|| {
                let from = match now.file {
                    Some(file) => Some(self.reads.model(file)?.rig.clone()?),
                    None => None,
                };
                let clip = Arc::new(rig.take_clip(from.as_deref(), now.clip).ok()?);
                self.known.clips.insert(key, clip.clone());
                Some(clip)
            });
            told.extend(clip.map(|clip| ToldClip {
                clip,
                time: now.time,
                looping: now.looping,
                weight: now.weight,
            }));
        }
        let mut animation = self.usual(&model, &made, &rig, role, time);
        for (name, weight) in shapes() {
            // A name that the figure does not have changes nothing, as in the game.
            let _ = animation.set_shape(name, Some(weight));
        }
        animation.tell(told, true);
        let joints = animation.drawn_joints(1.0);
        let names = rig.joint_names().enumerate();
        let joints = names
            .map(|(at, name)| (name.to_owned(), joints.get(at)))
            .collect();
        let shown = animation.shown(1.0);
        act.objects.entry(figure).or_default().pose = Some(Arc::new(Posed { shown, joints }));
    }

    /// What a figure does apart from the clips of the cutscene.
    fn usual(
        &mut self,
        model: &level_document::Model,
        made: &Model,
        rig: &Arc<Rig>,
        role: &str,
        time: f64,
    ) -> Animation {
        match &model.animation {
            None => {}
            Some(level_document::Animation::Clip(clip)) => {
                if let Ok(mut animation) = Animation::new(rig.clone(), clip, true, 1.0) {
                    animation.advance(time);
                    return animation;
                }
            }
            Some(level_document::Animation::Graph(graph)) => {
                if let Some(animation) = self.graph(graph, model, made, role, time) {
                    return animation;
                }
            }
        }
        Animation::still(rig.clone())
    }

    /// An animation graph that has followed the cutscene for a while.
    fn graph(
        &mut self,
        asset: &str,
        model: &level_document::Model,
        made: &Model,
        role: &str,
        time: f64,
    ) -> Option<Animation> {
        let known = self.session.editor.level().assets.get(asset);
        let path = known
            .filter(|known| known.kind == AssetKind::Animation)?
            .path
            .clone();
        let def = self.reads.graph(&path)?;
        let key = format!("{asset} {}", model.asset);
        let fresh =
            matches!(self.known.graphs.get(&key), Some(Some((of, ..))) if Arc::ptr_eq(of, &def));
        if !fresh {
            let folder = path
                .rsplit_once('/')
                .map_or("", |(folder, _)| folder)
                .to_owned();
            let mut missing = false;
            let rig = made.rig.as_ref()?.with_clips_of(&def, |file| {
                let path = asset_db::catalog::resolve_uri(&folder, file);
                let model = path.and_then(|path| self.reads.model(&path));
                missing |= model.is_none();
                let rig = model.and_then(|model| model.rig.clone());
                rig.ok_or_else(|| format!("nothing in `{file}` moves"))
            });
            if missing {
                // It may still be on its way.
                return None;
            }
            let ready = rig.and_then(|rig| {
                let graph = ReadyGraph::new(Arc::new(rig), &def, &made.document)?;
                Ok((def.clone(), graph))
            });
            self.known.graphs.insert(key.clone(), ready.ok());
        }
        let (_, graph) = self.known.graphs.get(&key)?.as_ref()?;
        let mut animation = Animation::with_graph(graph).ok()?;
        let sequence = &self.stage.sequence;
        let steps = (SETTLE / STEP) as u32;
        for step in (0..=steps).rev() {
            let then = (time - f64::from(step) * STEP).max(0.0);
            for (name, value) in sequence.part(role, then).values {
                if let (Some(name), [value]) = (name.strip_prefix("graph."), value.as_slice()) {
                    let _ = animation.set(name, GraphValue::Number((*value).into()));
                }
            }
            animation.step(STEP).ok()?;
        }
        Some(animation)
    }
}
