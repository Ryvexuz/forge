//! What commands do.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sequence::{
    ClipDef, CutDef, HoldDef, LineDef, MarkDef, NoteDef, RoleDef, SequenceDef, ShotDef, SoundDef,
    Track,
};
use studio_ui::egui::{Event, Popup};
use studio_ui::{Context, Id, Key};

use crate::Casting;
use crate::film::{Chosen, CurveId, Film, Item, Kind};
use crate::ops::{self, Side, Way};
use crate::others::{self, Others};
use crate::questions::Question;
use crate::rows::{self, RowId};
use crate::stage::{Place, Stage};
use crate::{Around, SequenceScreen, curves, paths};

/// Where the last things that were copied are, for all sequences that are open.
pub(crate) fn clipboard() -> Id {
    Id::unique("copied from a cutscene")
}

/// Speeds of the keys J and L, one after the other.
const SPEEDS: [f64; 4] = [1.0, 2.0, 4.0, 8.0];

impl SequenceScreen {
    // --- The keyboard ------------------------------------------------------

    /// Commands whose keys were pressed. Where something is typed or picked from
    /// a list, letters and arrows belong to that.
    pub(crate) fn shortcuts(&mut self, ctx: &Context, active: bool) -> Vec<&'static str> {
        if self.question.is_some() || self.is_naming(ctx) || Popup::is_any_open(ctx) {
            return Vec::new();
        }
        let focus = ctx.memory(|memory| memory.focused());
        let own = |id: Option<studio_ui::Id>| id.is_some() && focus == id;
        let on_time = own(self.lanes.id) || own(self.curves.as_ref().and_then(|pane| pane.id));
        let on_list = own(self.list.id);
        // A number or a choice in the properties, or a name in the list.
        let elsewhere = focus.is_some_and(|id| {
            !on_time
                && !on_list
                && ctx.read_response(id).is_some_and(|response| {
                    let at = response.rect.center();
                    let areas = [self.lanes.details, self.list.search, self.list.values];
                    areas.iter().flatten().any(|area| area.contains(at))
                })
        });
        // Buttons that the keyboard is on are pressed with these.
        let on_widget = focus.is_some() && !on_time && !on_list;
        let arrows = [Key::ArrowLeft, Key::ArrowRight, Key::Home, Key::End];
        let mut off = Vec::new();
        for command in self.commands.iter() {
            let Some(shortcut) = command.shortcut.filter(|_| command.enabled) else {
                continue;
            };
            let held = shortcut.modifiers;
            let plain = !(held.ctrl || held.command || held.alt);
            let is_arrow = arrows.contains(&shortcut.key);
            let belongs = match shortcut.key {
                Key::Enter => !on_list,
                Key::Space => on_widget,
                _ => is_arrow && (on_widget || on_list) && held.is_none(),
            };
            if belongs || plain && (!active || elsewhere) || (!active && focus.is_none()) {
                off.push(command.id);
            }
        }
        for &id in &off {
            self.command_mut(id, |command| command.enabled = false);
        }
        let mut pressed = self.commands.take_shortcuts(ctx);
        for id in off {
            self.command_mut(id, |command| command.enabled = true);
        }
        // Windows send these as what they mean, besides the keys.
        if active && !ctx.text_edit_focused() && !elsewhere {
            ctx.input_mut(|input| {
                input.events.retain(|event| {
                    let id = match event {
                        Event::Copy => "copy",
                        Event::Cut => "cut",
                        Event::Paste(text) => {
                            self.lanes.pasted = Some(text.clone());
                            "paste"
                        }
                        _ => return true,
                    };
                    if !pressed.contains(&id) {
                        pressed.push(id);
                    }
                    false
                });
            });
        } else {
            pressed.retain(|id| !matches!(*id, "copy" | "cut" | "paste"));
        }
        pressed
    }

    /// Does what a command says. Those of other screens are ignored. What needs
    /// to know what is in the level is done with the next frame.
    pub fn command(&mut self, id: &str) {
        let known = self.commands.get(id).map(|command| command.id);
        if let Some(id) = known {
            self.lanes.waiting.push(id);
        }
    }

    /// Does what was asked for since the last frame.
    pub(crate) fn run_waiting(&mut self, around: &mut Around<'_>) {
        for id in std::mem::take(&mut self.lanes.waiting) {
            self.run_command(id, around);
        }
    }

    pub(crate) fn run_command(&mut self, id: &'static str, around: &mut Around<'_>) {
        let clock = self.times();
        let frame = clock.seconds(1.0);
        match id {
            "undo" | "redo" => {
                let before = self.film().clone();
                match id {
                    "undo" => self.document.undo(),
                    _ => self.document.redo(),
                }
                self.chosen = Chosen::of_changed(&before, self.film());
                self.chosen.keep(self.document.now());
            }
            // Time.
            "to_start" => self.go(0.0),
            "to_end" => self.go(self.length()),
            "step_back" => self.step(-1.0),
            "step_on" => self.step(1.0),
            "leap_back" => self.step(-10.0),
            "leap_on" => self.step(10.0),
            "run" => match self.run.is_some() {
                true => self.stand(),
                false => self.start(self.speed.abs()),
            },
            "halt" => {
                self.run = None;
                self.preview = false;
                self.go(0.0);
            }
            "still" => self.stand(),
            "faster" => self.shuttle(1.0),
            "slower" => self.shuttle(-1.0),
            "before" | "after" => {
                let times = self.edges();
                self.go_beside(&times, id == "after");
            }
            "mark_before" | "mark_after" => {
                let own = &self.film().own;
                let marks = own.marks.iter().map(|mark| f64::from(mark.at));
                let mut times: Vec<f64> = marks
                    .chain(own.notes.iter().map(|note| f64::from(note.at)))
                    .collect();
                times.sort_by(f64::total_cmp);
                self.go_beside(&times, id == "mark_after");
            }
            "shot_before" | "shot_after" => self.loop_shot(id == "shot_after"),
            "go_to" => self.question = Some(Question::GoTo(clock.text(self.time))),
            "again" => self.again = !self.again,
            "range_start" => {
                let (_, to) = self.range.unwrap_or((0.0, self.length()));
                let to = if to > self.time { to } else { self.length() };
                self.set_range(Some((self.time, to)));
            }
            "range_end" => {
                let (from, _) = self.range.unwrap_or((0.0, self.length()));
                let from = if from < self.time { from } else { 0.0 };
                self.set_range(Some((from, self.time)));
            }
            "range_chosen" => {
                let span = self.chosen_span();
                self.set_range(span.or(self.range));
            }
            "range_none" => self.range = None,
            "end_here" => {
                let length = clock.tidy(self.time).max(frame as f32);
                self.document.edit("End Here", |film| {
                    film.own.length = length;
                    Ok(())
                });
            }
            "time_shown" => self.shown = self.shown.next(),
            // Preview.
            "preview" => self.preview = !self.preview,
            "sounds" => self.heard.muted = !self.heard.muted,
            "camera" => self.through_camera = !self.through_camera,
            "record" => self.record = !self.record,
            // Keys.
            "key" => self.key(around.stage, 0..9, true),
            "key_position" => self.key(around.stage, 0..3, false),
            "key_turn" => self.key(around.stage, 3..6, false),
            "key_size" => self.key(around.stage, 6..9, false),
            "smooth" => self.set_way(Way::Smooth),
            "linear" => self.set_way(Way::Linear),
            "hold" => self.set_way(Way::Hold),
            "by_hand" => self.set_way(Way::Hand),
            "level" | "straighten" | "soften" | "unwind" => {
                let keys = self.chosen.keys.clone();
                let (label, change): (_, fn(&mut Film, &_)) = match id {
                    "level" => ("Level Handles", ops::level),
                    "soften" => ("Soften", ops::soften),
                    "unwind" => ("Turn the Short Way", ops::unwind),
                    _ => ("Join Handles", ops::straighten),
                };
                self.document.edit(label, |film| {
                    change(film, &keys);
                    Ok(())
                });
            }
            "keep_curves" => self.keep_curves(),
            "swap_curves" => self.swap_curves(),
            "forget_curves" => self.kept.clear(),
            "thin_out" => self.thin_out(),
            "bake" => {
                let keys = self.chosen.keys.clone();
                self.edit("Key Every Frame", |film, chosen| {
                    chosen.keys = ops::bake(film, &keys, clock);
                    Ok(())
                });
            }
            // Items.
            "select_all" => {
                let mut all = ops::everything(self.film());
                all.keep(self.film());
                self.choose(all);
            }
            "select_none" => self.choose(Chosen::default()),
            "select_before" | "select_after" => {
                let found = ops::beside(self.film(), self.time, id == "select_after");
                self.choose(found);
            }
            "previous" | "next" => self.choose_beside(id == "next"),
            "select_track" => {
                let mut found = Chosen::default();
                for track in &self.tracks {
                    found.add(&self.on_track(track));
                }
                found.keep(self.film());
                self.choose(found);
            }
            "nudge_back" => self.nudge(-frame),
            "nudge_on" => self.nudge(frame),
            "push_back" => self.nudge(-10.0 * frame),
            "push_on" => self.nudge(10.0 * frame),
            "move_by" => self.question = Some(Question::MoveBy(String::new())),
            "split" => self.split(),
            "trim_start" | "trim_end" => {
                let side = match id {
                    "trim_start" => Side::Start,
                    _ => Side::End,
                };
                self.trim_here(side);
            }
            "copy" => self.copy(),
            "cut" => {
                self.copy();
                self.delete("Cut");
            }
            "paste" => self.paste(),
            "duplicate" => self.duplicate(),
            "delete" => self.delete("Delete"),
            "close_gap" => self.close_gap(),
            "snap" => self.snap.on = !self.snap.on,
            "snap_frames" => self.snap.frames = !self.snap.frames,
            "snap_things" => self.snap.things = !self.snap.things,
            "others_stay" => self.others = Others::Stay,
            "others_pushed" => self.others = Others::Push,
            "others_replaced" => self.others = Others::Replace,
            "snap_playhead" => self.snap.playhead = !self.snap.playhead,
            // New things.
            "add_role" => {
                let mut objects = around.stage.objects();
                let players = self.busy(around.stage);
                objects.retain(|name| !players.contains(name));
                self.question = Some(Question::Role {
                    name: String::new(),
                    objects,
                    prefabs: around.files.prefabs.to_vec(),
                });
            }
            "add_selected" => {
                let mut names = around.stage.selected();
                let players = self.busy(around.stage);
                names.retain(|name| !players.contains(name));
                self.add_roles(names);
            }
            "add_eye" => self.add_eye(around.stage),
            id if id.starts_with("add_") => self.add(id, around),
            // Tracks.
            "group" => self.group(),
            "rename" => {
                if let Some(row) = self.tracks.first().cloned() {
                    self.begin_name(&row);
                }
            }
            "turn_off" => self.switch(false),
            "lock" => self.switch(true),
            "only" => {
                if self.only.is_empty() {
                    let film = self.document.now();
                    let mut roles: BTreeSet<usize> =
                        self.tracks.iter().filter_map(RowId::role).collect();
                    for track in &self.tracks {
                        if let RowId::Folder(folder) = track {
                            roles.extend(rows::roles_in(film, folder));
                        }
                    }
                    roles.extend(self.role_at_hand());
                    let names = roles.into_iter().filter_map(|at| film.roles.get(at));
                    self.only = names.map(|role| role.name.clone()).collect();
                } else {
                    self.only.clear();
                }
            }
            "select_object" => {
                let film = self.document.now();
                let roles = self.tracks.iter().filter_map(RowId::role);
                let roles = roles.chain(self.role_at_hand()).collect::<BTreeSet<_>>();
                let names = roles.iter().filter_map(|&at| film.roles.get(at));
                let names: Vec<String> = names.map(|role| role.name.clone()).collect();
                around.stage.select(&names);
            }
            "open_all" => {
                let film = self.document.now();
                let mut open = BTreeSet::new();
                for (at, role) in film.roles.iter().enumerate() {
                    open.insert(RowId::Role(at).key(film));
                    let mut folder = role.folder.as_str();
                    while !folder.is_empty() {
                        open.insert(RowId::Folder(folder.to_owned()).key(film));
                        folder = paths::folder(folder);
                    }
                }
                self.open = open;
            }
            "close_all" => self.open.clear(),
            "used" => self.filter.used = !self.filter.used,
            // View.
            "frame" => match self.chosen.is_empty() {
                true => self.show_everything(),
                false => self.show_chosen(),
            },
            "everything" => self.show_everything(),
            "closer" => self.zoom(1.4),
            "farther" => self.zoom(1.0 / 1.4),
            "follow" => self.follow = !self.follow,
            "curves" => match self.curves {
                Some(_) => self.curves = None,
                None => {
                    self.curves = Some(curves::CurvePane::default());
                    self.pin();
                }
            },
            "own_size" => {
                let pane = self.curves.get_or_insert_default();
                pane.own_size = !pane.own_size;
                pane.fit();
            }
            "details" => self.details = !self.details,
            "open_shot" => {
                let shot = self.chosen.items.iter().find(|i| i.kind == Kind::Shot);
                let shot = shot.and_then(|item| self.film().own.shots.get(item.at));
                let path = shot.and_then(|shot| paths::place(self.folder(), &shot.sequence));
                self.wanted = path;
            }
            _ => {}
        }
        self.clear_stale_tracks();
    }

    /// Changes the film in a step of its own. `change` can say what is chosen
    /// then.
    pub(crate) fn edit(
        &mut self,
        label: &str,
        change: impl FnOnce(&mut Film, &mut Chosen) -> Result<(), String>,
    ) -> bool {
        let mut chosen = self.chosen.clone();
        let done = self.document.edit(label, |film| change(film, &mut chosen));
        if done {
            self.chosen = chosen;
        }
        done
    }

    /// The names of roles may have changed since a track was chosen.
    fn clear_stale_tracks(&mut self) {
        let film = self.document.now();
        self.chosen.keep(film);
    }

    // --- Choosing ----------------------------------------------------------

    /// Chooses things on the timeline. The curves of keys show below.
    pub(crate) fn choose(&mut self, chosen: Chosen) {
        self.chosen = chosen;
        self.tracks.clear();
        self.pin();
    }

    /// Shows the curves of what is chosen in the lower part.
    pub(crate) fn pin(&mut self) {
        let film = self.document.now();
        let mut curves: Vec<CurveId> = self.chosen.keys.curves().map(|(curve, _)| curve).collect();
        if curves.is_empty() {
            curves = self.tracks.iter().flat_map(|t| t.curves(film)).collect();
            curves.sort_unstable();
            curves.dedup();
        }
        curves.retain(|id| film.curve(*id).is_some_and(|curve| !curve.0.is_empty()));
        if !curves.is_empty() && curves != self.pinned {
            self.pinned = curves;
            if let Some(pane) = &mut self.curves {
                pane.fit();
            }
        }
    }

    /// Everything that lies on a track.
    pub(crate) fn on_track(&self, track: &RowId) -> Chosen {
        let film = self.film();
        let mut found = Chosen {
            items: track.items(film).collect(),
            ..Chosen::default()
        };
        for id in track.curves(film) {
            let count = film.curve(id).map_or(0, |curve| curve.0.len());
            found.keys.set(id, (0..count).collect());
        }
        if let RowId::Role(role) = track {
            for track in [RowId::Clips(*role), RowId::Holds(*role)] {
                found.items.extend(track.items(film));
            }
        }
        found
    }

    /// The next key or item on the same track, or the first one after the
    /// playhead.
    fn choose_beside(&mut self, after: bool) {
        let film = self.document.now();
        let one = self.chosen.items.iter().next().copied();
        let next = |at: usize, count: usize| match after {
            true => (at + 1 < count).then_some(at + 1),
            false => at.checked_sub(1),
        };
        let mut found = None;
        if let Some(item) = one {
            let count = film.count(item.kind, item.role);
            found = next(item.at, count).map(|at| Chosen::item(Item { at, ..item }));
        } else if !self.chosen.keys.is_empty() {
            let mut keys = crate::Keys::default();
            for (id, places) in self.chosen.keys.curves() {
                let count = film.curve(id).map_or(0, |curve| curve.0.len());
                let end = if after { places.last() } else { places.first() };
                if let Some(at) = end.and_then(|&at| next(at, count)) {
                    keys.insert(id, at);
                }
            }
            found = (!keys.is_empty()).then(|| Chosen {
                keys,
                ..Chosen::default()
            });
        } else if let Some(track) = self.cursor.clone().or(self.tracks.first().cloned()) {
            let all = self.on_track(&track);
            let now = self.time;
            let near = |at: f32| match after {
                true => f64::from(at) >= now - 1e-6,
                false => f64::from(at) <= now + 1e-6,
            };
            let mut items = all.items.iter().filter(|i| film.at(**i).is_some_and(near));
            let item = match after {
                true => items.next(),
                false => items.next_back(),
            };
            found = item.map(|item| Chosen::item(*item)).or_else(|| {
                let times = self.key_times(&track);
                let mut times = times.iter().copied().filter(|at| near(*at));
                let at = match after {
                    true => times.next(),
                    false => times.next_back(),
                }?;
                Some(self.keys_at(&track, at))
            });
        }
        if let Some(found) = found {
            let film = self.document.now();
            if let Some((at, _)) = found.span(film) {
                let (area, clock) = (self.lanes.area, self.times());
                self.view.reveal(area, clock.frame(at.into()));
            }
            let pinned = self.pinned.clone();
            self.chosen = found;
            self.chosen.keep(self.document.now());
            self.pinned = pinned;
        }
    }

    /// The keys of a track that are at this time.
    pub(crate) fn keys_at(&self, track: &RowId, at: f32) -> Chosen {
        let film = self.film();
        let mut found = Chosen::default();
        for id in track.curves(film) {
            let Some(curve) = film.curve(id) else {
                continue;
            };
            let place = curve.0.partition_point(|key| key.at < at);
            if curve.0.get(place).is_some_and(|key| key.at == at) {
                found.keys.insert(id, place);
            }
        }
        found
    }

    /// From when to when everything chosen lasts.
    pub(crate) fn chosen_span(&self) -> Option<(f64, f64)> {
        let (from, to) = self.chosen.span(self.film())?;
        let ends = self.chosen.items.iter().filter_map(|&i| self.end_of(i));
        Some((from.into(), ends.fold(f64::from(to), f64::max)))
    }

    // --- Time --------------------------------------------------------------

    pub(crate) fn go(&mut self, time: f64) {
        self.put(time);
        let (area, clock) = (self.lanes.area, self.times());
        self.view.reveal(area, clock.frame(self.time));
    }

    fn step(&mut self, frames: f64) {
        self.run = None;
        let clock = self.times();
        let frame = clock.frame(self.time);
        // From between two frames it goes to the one beside it.
        let near = (frame - frame.round()).abs() < 0.01;
        let frame = match near {
            true => frame.round() + frames,
            false if frames < 0.0 => frame.floor() + frames + 1.0,
            false => frame.ceil() + frames - 1.0,
        };
        self.go(clock.seconds(frame));
    }

    fn shuttle(&mut self, way: f64) {
        let now = self.run.as_ref().map_or(0.0, |run| run.head.speed);
        let faster = SPEEDS.iter().find(|speed| **speed > now.abs());
        let speed = match now * way > 0.0 {
            true => faster.copied().unwrap_or(SPEEDS[SPEEDS.len() - 1]),
            false => SPEEDS[0],
        };
        self.start(speed * way);
    }

    /// The times of keys and edges on the chosen tracks, or on those that show.
    fn edges(&mut self) -> Vec<f64> {
        let film = self.document.now();
        let mut tracks: Vec<RowId> = self.tracks.iter().cloned().collect();
        if tracks.is_empty() {
            if let Some(role) = self.role_at_hand() {
                tracks = vec![RowId::Role(role), RowId::Clips(role), RowId::Holds(role)];
            } else {
                let kinds = self.chosen.items.iter().map(|item| item.kind);
                let kinds: BTreeSet<Kind> = kinds.collect();
                let rows = self.layout.rows.iter().map(|row| row.id.clone());
                tracks = rows
                    .filter(|row| {
                        kinds.is_empty() || row.kind().is_some_and(|kind| kinds.contains(&kind))
                    })
                    .collect();
            }
        }
        for at in 0..tracks.len() {
            if let RowId::Role(role) = tracks[at] {
                tracks.extend([RowId::Clips(role), RowId::Holds(role)]);
            }
        }
        let mut times: Vec<f64> = Vec::new();
        for track in &tracks {
            for item in track.items(film) {
                times.extend(film.at(item).map(f64::from));
                if item.kind != Kind::Cut {
                    times.extend(self.end_of(item));
                }
            }
        }
        for track in tracks {
            times.extend(self.key_times(&track).iter().map(|at| f64::from(*at)));
        }
        times.sort_by(f64::total_cmp);
        times.dedup();
        times
    }

    fn go_beside(&mut self, times: &[f64], after: bool) {
        // The same time in a file is a little different.
        let room = self.times().seconds(0.01);
        let found = match after {
            true => times.iter().find(|at| **at > self.time + room),
            false => times.iter().rev().find(|at| **at < self.time - room),
        };
        let end = if after { self.length() } else { 0.0 };
        self.run = None;
        self.go(found.copied().unwrap_or(end));
    }

    pub(crate) fn set_range(&mut self, range: Option<(f64, f64)>) {
        let length = self.length();
        self.range = range
            .map(|(from, to)| (from.clamp(0.0, length), to.clamp(0.0, length)))
            .filter(|(from, to)| *to > from + 1e-6);
        self.again |= self.range.is_some();
    }

    fn loop_shot(&mut self, after: bool) {
        let shots = self.film().own.shots.iter();
        let mut shots = shots.map(|shot| (f64::from(shot.at), f64::from(shot.at + shot.length)));
        let from = match self.range {
            Some((from, _)) => from,
            None if after => -1.0,
            None => f64::INFINITY,
        };
        let found = match after {
            true => shots.find(|shot| shot.0 > from + 1e-3),
            false => shots.rfind(|shot| shot.0 < from - 1e-3),
        };
        if let Some(shot) = found {
            self.set_range(Some(shot));
            self.go(shot.0);
        }
    }

    // --- Keys --------------------------------------------------------------

    fn set_way(&mut self, way: Way) {
        let keys = self.chosen.keys.clone();
        self.document.edit(way.name(), |film| {
            ops::set_way(film, &keys, way);
            Ok(())
        });
    }

    /// Curves that commands for whole curves are about: those of chosen keys, or
    /// those that are shown.
    fn curves_at_hand(&self) -> Vec<CurveId> {
        let chosen: Vec<CurveId> = self.chosen.keys.curves().map(|(id, _)| id).collect();
        match chosen.is_empty() {
            true => self.pinned.clone(),
            false => chosen,
        }
    }

    /// Remembers curves as they are now, to be seen behind what becomes of them.
    fn keep_curves(&mut self) {
        let film = self.document.now();
        let kept = self.curves_at_hand().into_iter().filter_map(|id| {
            let name = RowId::Curve(id).key(film);
            Some((name, film.curve(id)?.clone()))
        });
        let kept: Vec<_> = kept.collect();
        self.kept.extend(kept);
        if self.curves.is_none() {
            self.curves = Some(curves::CurvePane::default());
            self.pin();
        }
    }

    /// Curves become what they were when they were kept, and the other way round.
    fn swap_curves(&mut self) {
        let film = self.document.now();
        let ids = self.curves_at_hand().into_iter();
        let swaps = ids
            .filter(|id| !film.is_curve_locked(*id))
            .filter_map(|id| {
                let name = RowId::Curve(id).key(film);
                let old = self.kept.get(&name)?.clone();
                Some((id, name, old))
            });
        let swaps: Vec<_> = swaps.collect();
        if swaps.is_empty() {
            return;
        }
        let mut now = Vec::new();
        self.edit("Swap Curves", |film, chosen| {
            for (id, name, old) in swaps {
                if let Some(curve) = film.curve_mut(id) {
                    now.push((name, std::mem::replace(curve, old)));
                }
            }
            chosen.clear();
            Ok(())
        });
        self.kept.extend(now);
    }

    fn thin_out(&mut self) {
        let clock = self.times();
        let keys = self.chosen.keys.clone();
        self.edit("Take Out Needless Keys", |film, chosen| {
            let mut left = crate::Keys::default();
            for (id, places) in keys.curves() {
                let values = film.curve(id).into_iter().flat_map(|curve| &curve.0);
                let values = values.map(|key| key.value);
                let (low, high) = values.fold((f32::MAX, f32::MIN), |(low, high), value| {
                    (low.min(value), high.max(value))
                });
                // Nobody sees a five hundredth of the whole way.
                let room = ((high - low) * 0.002).max(1e-5);
                let mut one = crate::Keys::default();
                one.set(id, places.to_vec());
                let still = ops::thin_out(film, &one, clock, room);
                left.set(id, still.of(id).to_vec());
            }
            chosen.keys = left;
            Ok(())
        });
    }

    /// Keys of what plays the chosen roles, from where it is now. Without any
    /// chosen role for all of them. `values` keys its other tracks as well.
    fn key(&mut self, stage: &mut dyn Stage, which: std::ops::Range<usize>, values: bool) {
        let film = self.document.now();
        let at = self.times().tidy(self.time);
        let mut curves: BTreeSet<CurveId> = BTreeSet::new();
        for track in &self.tracks {
            if let RowId::Folder(folder) = track {
                let roles = rows::roles_in(film, folder);
                curves.extend(roles.into_iter().flat_map(|role| film.curves_of(role)));
            } else if values || matches!(track, RowId::Role(_)) {
                curves.extend(track.curves(film));
            }
        }
        curves.extend(self.chosen.keys.curves().map(|(curve, _)| curve));
        if curves.is_empty() {
            let role = self.role_at_hand();
            let roles = role.map_or(0..film.roles.len(), |role| role..role + 1);
            curves.extend(roles.flat_map(|role| film.curves_of(role)));
        }
        curves.retain(|curve| match curve {
            CurveId::Move { which: axis, .. } => which.contains(axis),
            _ => values,
        });
        let mut new: Vec<(CurveId, f32)> = Vec::new();
        for id in curves {
            let value = self.value_now(stage, id);
            new.extend(value.map(|value| (id, value)));
        }
        if new.is_empty() {
            let why = "nothing in the level plays a chosen role, so there is nothing to key";
            self.document.problem = Some(why.to_owned());
            return;
        }
        self.set_keys("Key", at, &new);
    }

    /// What a curve would have to say for things to stay as they are.
    pub(crate) fn value_now(&self, stage: &mut dyn Stage, id: CurveId) -> Option<f32> {
        let film = self.film();
        let before = film.curve(id).and_then(|curve| curve.at(self.time));
        match id {
            CurveId::Move { role, which } => {
                let place = stage.place(&film.roles.get(role)?.name);
                let now = place.map(|place| self.said_near(role, place).numbers()[which]);
                now.or(before)
            }
            CurveId::Value { role, value, part } => {
                let role = film.roles.get(role)?;
                let now = stage.value(&role.name, &role.values.get(value)?.of);
                now.and_then(|now| now.get(part).copied()).or(before)
            }
            CurveId::Fade | CurveId::Bars => Some(before.unwrap_or(0.0)),
        }
    }

    /// The same place with its turn said in the way that goes on from the keys
    /// before, so that nothing turns the long way round.
    fn said_near(&self, role: usize, place: Place) -> Place {
        let film = self.film();
        let before: [Option<f32>; 3] = std::array::from_fn(|axis| {
            let which = 3 + axis;
            film.curve(CurveId::Move { role, which })?.at(self.time)
        });
        match before {
            [Some(x), Some(y), Some(z)] => Place {
                turn: ops::turn_near([x, y, z], place.turn),
                ..place
            },
            _ => place,
        }
    }

    /// Sets keys at a time in one step. They are chosen then.
    pub(crate) fn set_keys(&mut self, label: &str, at: f32, new: &[(CurveId, f32)]) {
        self.edit(label, |film, chosen| {
            chosen.clear();
            for &(id, value) in new {
                if film.is_curve_locked(id) {
                    continue;
                }
                if let Some(place) = ops::set_key(film, id, at, value) {
                    chosen.keys.insert(id, place);
                }
            }
            match chosen.keys.is_empty() {
                true => Err("the track is locked".to_owned()),
                false => Ok(()),
            }
        });
        if self.pinned.is_empty() {
            self.pin();
        }
    }

    /// Keys of what somebody moved in the level.
    pub(crate) fn record(&mut self, stage: &mut dyn Stage) {
        let moved = stage.moved();
        if !self.record || self.run.is_some() {
            return;
        }
        let at = self.times().tidy(self.time);
        for moved in moved {
            if moved.cancelled {
                if let Some((_, token)) = self.recording.take_if(|(g, _)| *g == moved.gesture) {
                    self.document.take_back(token);
                }
                continue;
            }
            let film = self.document.now();
            let Some(role) = film.role(&moved.role) else {
                continue;
            };
            let Some(place) = stage.place(&moved.role) else {
                continue;
            };
            let mut new = Vec::new();
            let place = self.said_near(role, place);
            for (which, now) in place.numbers().into_iter().enumerate() {
                let id = CurveId::Move { role, which };
                let before = film.curve(id).and_then(|curve| curve.at(self.time));
                let usual = Place::default().numbers()[which];
                let now = match before {
                    Some(before) if (3..6).contains(&which) => ops::nearest_turn(before, now),
                    _ => now,
                };
                // Only what is not as the sequence has it already. The first key
                // of the position is for all three axes, so that it is whole.
                let changed = match before {
                    // Far away from the middle numbers are coarser.
                    Some(before) => (now - before).abs() > 1e-4 * before.abs().max(1.0),
                    None => which < 3 || (now - usual).abs() > 1e-4,
                };
                if changed && !film.is_curve_locked(id) {
                    new.push((id, now));
                }
            }
            let token = match self.recording {
                Some((gesture, token)) if gesture == moved.gesture => token,
                _ => self.document.token(),
            };
            self.recording = Some((moved.gesture, token));
            if new.is_empty() {
                continue;
            }
            let label = format!("Move {}", moved.role);
            self.document.change(&label, token, |film| {
                for (id, value) in new {
                    ops::set_key(film, id, at, value);
                }
                Ok(())
            });
        }
    }

    // --- Items -------------------------------------------------------------

    pub(crate) fn nudge(&mut self, by: f64) {
        let clock = self.times();
        let (mode, end) = (self.others, self.ends_of_all());
        self.edit("Move", |film, chosen| {
            *chosen = match mode {
                Others::Push => others::push(film, chosen, clock, by),
                _ => ops::shift(film, chosen, clock, by),
            };
            if mode == Others::Replace {
                *chosen = others::replace(film, chosen, end);
            }
            Ok(())
        });
    }

    fn split(&mut self) {
        let (film, time) = (self.document.now(), self.time);
        let mut items = self.chosen.items.clone();
        if items.is_empty() {
            // Everything under the playhead, on the chosen tracks if there are any.
            let tracks = &self.tracks;
            let on = |item: &Item| {
                tracks.is_empty()
                    || tracks.iter().any(|track| match track {
                        RowId::Role(role) => item.kind.is_of_role() && item.role == *role,
                        track => track.items(film).any(|other| other == *item),
                    })
            };
            let all = film.items(&Kind::ALL).filter(on);
            items = all.filter(|item| !film.is_item_locked(*item)).collect();
        }
        let clock = self.times();
        let ends: BTreeMap<Item, f64> = (items.iter())
            .filter_map(|&item| Some((item, self.end_of(item)?)))
            .collect();
        let keep = self.chosen.clone();
        self.edit("Split", |film, chosen| {
            *chosen = ops::split(film, &items, clock, time, |item| ends.get(&item).copied());
            if chosen.is_empty() {
                *chosen = keep;
            }
            Ok(())
        });
    }

    fn trim_here(&mut self, side: Side) {
        let (clock, time) = (self.times(), self.time);
        let ends: BTreeMap<Item, f64> = (self.chosen.items.iter())
            .filter_map(|&item| Some((item, self.end_of(item)?)))
            .collect();
        let (mode, end) = (self.others, self.ends_of_all());
        self.edit("Trim", |film, chosen| {
            let keys = std::mem::take(&mut chosen.keys);
            let until = |item: Item| ends.get(&item).copied();
            *chosen = match mode {
                Others::Push => others::trim(film, chosen, clock, side, |_| time, until),
                _ => ops::trim(film, chosen, clock, side, |_| time, until),
            };
            if mode == Others::Replace {
                *chosen = others::replace(film, chosen, end);
            }
            chosen.keys = keys;
            Ok(())
        });
    }

    fn copy(&mut self) {
        let copied = ops::copy(self.film(), &self.chosen);
        self.lanes.copied = Some(copied);
    }

    /// Puts what was copied on the clipboard, for other sequences.
    pub(crate) fn hand_out(&mut self, ctx: &Context) {
        if let Some(copied) = self.lanes.copied.take() {
            match copied.loose() {
                Ok(text) => {
                    // From a menu there is no other way to get it back.
                    ctx.data_mut(|data| data.insert_temp(clipboard(), text.clone()));
                    ctx.copy_text(text);
                }
                Err(error) => self.document.problem = Some(error),
            }
        }
    }

    fn paste(&mut self) {
        let Some(text) = self.lanes.pasted.take() else {
            self.document.problem = Some("nothing was copied yet".to_owned());
            return;
        };
        let copied = match SequenceDef::from_json(&text) {
            Ok(copied) => Film::from(copied),
            Err(_) => {
                self.document.problem = Some("there are no keys or items to paste".to_owned());
                return;
            }
        };
        // To the role whose track is chosen, not to one that only has an item
        // chosen: that would surprise.
        let onto = self.tracks.iter().find_map(RowId::role);
        let (clock, time) = (self.times(), self.time);
        let (mode, end) = (self.others, self.ends_of_all());
        self.edit("Paste", |film, chosen| {
            *chosen = ops::paste(film, &copied, clock, time, onto)?;
            *chosen = mode.settle(film, chosen, clock, end);
            Ok(())
        });
    }

    fn duplicate(&mut self) {
        let clock = self.times();
        if !self.chosen.is_empty() {
            let copied = ops::copy(self.film(), &self.chosen);
            let Some((from, to)) = self.chosen_span() else {
                return;
            };
            // Right after the old ones, as far as they are long.
            let to = if to > from {
                to
            } else {
                from + clock.seconds(10.0)
            };
            let (mode, end) = (self.others, self.ends_of_all());
            self.edit("Duplicate", |film, chosen| {
                *chosen = ops::paste(film, &copied, clock, to, None)?;
                *chosen = mode.settle(film, chosen, clock, end);
                Ok(())
            });
            return;
        }
        let roles = self.tracks.iter().filter_map(|track| match track {
            RowId::Role(role) => Some(*role),
            _ => None,
        });
        let roles: BTreeSet<usize> = roles.collect();
        if roles.is_empty() {
            return;
        }
        let mut new = BTreeSet::new();
        self.document.edit("Duplicate Role", |film| {
            new = ops::duplicate_roles(film, &roles);
            Ok(())
        });
        self.tracks = new.into_iter().map(RowId::Role).collect();
    }

    /// Knows when things end that do not say so themselves, whatever becomes of
    /// the film.
    pub(crate) fn ends_of_all(&self) -> impl Fn(&Film, Item) -> Option<f64> + use<> {
        let sounds = self.film().own.sounds.iter();
        let length = |sound: &SoundDef| Some((sound.sound.clone(), self.lasts(&sound.sound)?));
        let known: BTreeMap<String, f64> = sounds.filter_map(length).collect();
        move |film, item| crate::until(film, |sound| known.get(sound).copied(), item)
    }

    fn close_gap(&mut self) {
        let (clock, end) = (self.times(), self.ends_of_all());
        self.edit("Delete and Close", |film, chosen| {
            let before = film.clone();
            others::close(film, chosen, clock, |item| end(&before, item));
            chosen.clear();
            Ok(())
        });
    }

    fn delete(&mut self, label: &str) {
        if !self.chosen.is_empty() {
            self.edit(label, |film, chosen| {
                ops::remove(film, chosen);
                chosen.clear();
                Ok(())
            });
            return;
        }
        let film = self.document.now();
        let mut roles = BTreeSet::new();
        let mut values: Vec<(usize, usize)> = Vec::new();
        for track in &self.tracks {
            match track {
                RowId::Role(role) => {
                    roles.insert(*role);
                }
                RowId::Folder(folder) => roles.extend(rows::roles_in(film, folder)),
                RowId::Value(role, value) => values.push((*role, *value)),
                _ => {}
            }
        }
        if roles.is_empty() && values.is_empty() {
            return;
        }
        values.sort_unstable();
        self.document.edit("Delete Tracks", |film| {
            // From the last one, so that the places of the others stay.
            for (role, value) in values.into_iter().rev() {
                if let Some(role) = film.role_mut(role) {
                    role.values.remove(value);
                }
            }
            ops::remove_roles(film, &roles);
            Ok(())
        });
        self.tracks.clear();
        self.pinned.clear();
    }

    /// Turns the chosen tracks off, or locks them. If all are, on or free.
    fn switch(&mut self, lock: bool) {
        let film = self.document.now();
        let is = |track: &RowId| match lock {
            true => track.is_locked(film),
            false => track.is_off(film),
        };
        let mut tracks: Vec<RowId> = self.tracks.iter().cloned().collect();
        tracks.retain(|track| is(track).is_some());
        let on = !tracks.iter().all(|track| is(track) == Some(true));
        self.set_switch(&tracks, lock, on);
    }

    pub(crate) fn set_switch(&mut self, tracks: &[RowId], lock: bool, on: bool) {
        let label = match (lock, on) {
            (true, true) => "Lock",
            (true, false) => "Unlock",
            (false, true) => "Turn Off",
            (false, false) => "Turn On",
        };
        self.document.edit(label, |film| {
            tracks.iter().for_each(|track| track.set(film, lock, on));
            Ok(())
        });
    }

    // --- New things --------------------------------------------------------

    /// What plays a role of this sequence already.
    fn busy(&self, stage: &mut dyn Stage) -> BTreeSet<String> {
        let players = stage.players().into_iter();
        let here = players.filter(|(role, _)| self.film().role(role).is_some());
        here.map(|(_, object)| object).collect()
    }

    /// A role for each of these, which plays it if it is in the level.
    pub(crate) fn add_roles(&mut self, names: Vec<String>) {
        let mut new = Vec::new();
        let casting = &mut self.casting;
        self.document.edit("Add Role", |film| {
            for object in names {
                let name = ops::free_name(film, &object);
                casting.push(Casting::Give(name.clone(), Some(object)));
                film.roles.push(Arc::new(RoleDef {
                    name,
                    ..RoleDef::default()
                }));
                new.push(film.roles.len() - 1);
            }
            Ok(())
        });
        if new.is_empty() {
            return;
        }
        self.chosen.clear();
        self.tracks = new.iter().map(|&role| RowId::Role(role)).collect();
        self.cursor = new.last().map(|&role| RowId::Role(role));
        let film = self.document.now();
        let keys = new.iter().map(|&role| RowId::Role(role).key(film));
        self.open.extend(keys);
        self.list.reveal = true;
    }

    /// A camera where somebody looks from, with a cut to it.
    fn add_eye(&mut self, stage: &mut dyn Stage) {
        let Some(eye) = stage.eye() else {
            self.document.problem = Some("there is no view to take the place of".to_owned());
            return;
        };
        let object = stage.add_camera();
        let at = self.times().tidy(self.time);
        let mut chosen = Chosen::default();
        let casting = &mut self.casting;
        self.document.edit("Add Camera", |film| {
            let name = ops::free_name(film, "Camera");
            casting.push(Casting::Give(name.clone(), object));
            film.roles.push(Arc::new(RoleDef {
                name: name.clone(),
                spawn: None,
                ..RoleDef::default()
            }));
            let role = film.roles.len() - 1;
            for (which, value) in eye.numbers().into_iter().enumerate().take(6) {
                ops::set_key(film, CurveId::Move { role, which }, at, value);
            }
            let cut = CutDef {
                at,
                camera: Some(name),
                blend: 0.0,
            };
            let place = ops::place(&mut film.own.cuts, cut);
            chosen = Chosen::item(Item {
                kind: Kind::Cut,
                role: 0,
                at: place,
            });
            Ok(())
        });
        self.choose(chosen);
    }

    /// Something new at the playhead.
    fn add(&mut self, id: &str, around: &mut Around<'_>) {
        let at = self.times().tidy(self.time);
        let film = self.document.now();
        let role = self.role_at_hand();
        let name = role.and_then(|role| Some(film.roles.get(role)?.name.clone()));
        match id {
            "add_mark" => {
                let name = "mark".to_owned();
                self.put_new(Kind::Mark, 0, |film| {
                    let new = MarkDef {
                        at,
                        name,
                        ..MarkDef::default()
                    };
                    ops::place(&mut film.own.marks, new)
                });
            }
            "add_note" => self.put_new(Kind::Note, 0, |film| {
                let new = NoteDef {
                    at,
                    text: "Note".to_owned(),
                    color: None,
                };
                ops::place(&mut film.own.notes, new)
            }),
            "add_line" => self.put_new(Kind::Line, 0, |film| {
                let new = LineDef {
                    at,
                    length: 2.0,
                    who: name,
                    text: "…".to_owned(),
                };
                ops::place(&mut film.own.lines, new)
            }),
            "add_cut" => {
                // To the next camera, as cuts mostly go back and forth.
                let cameras: Vec<String> = film
                    .own
                    .cuts
                    .iter()
                    .filter_map(|cut| cut.camera.clone())
                    .collect();
                let before = film.own.cuts.iter().rfind(|cut| cut.at < at);
                let before = before.and_then(|cut| cut.camera.clone());
                let other = cameras
                    .into_iter()
                    .rfind(|camera| Some(camera) != before.as_ref());
                let named = |role: &&Arc<RoleDef>| role.name.to_lowercase().contains("camera");
                let named = film.roles.iter().find(named).map(|role| role.name.clone());
                let camera = name.filter(|name| name.to_lowercase().contains("camera"));
                let camera = camera.or(other).or(named);
                self.put_new(Kind::Cut, 0, |film| {
                    let blend = 0.0;
                    ops::place(&mut film.own.cuts, CutDef { at, camera, blend })
                });
            }
            "add_sound" => match around.files.sounds.first() {
                Some(path) => self.add_file(Kind::Sound, path, self.time, None),
                None => self.miss("sound files"),
            },
            "add_shot" => {
                let own = self.path().to_owned();
                let mut others = around.files.sequences.iter().filter(|path| **path != own);
                match others.next() {
                    Some(path) => self.add_file(Kind::Shot, path, self.time, None),
                    None => self.miss("other sequences"),
                }
            }
            "add_clip" => {
                let (Some(role), Some(name)) = (role, name) else {
                    return;
                };
                let clips = around.stage.clips(&name, None);
                let (clip, length) = match clips.first() {
                    Some((clip, length)) => (clip.clone(), length.max(0.1)),
                    None => ("clip".to_owned(), 1.0),
                };
                self.put_new(Kind::Clip, role, |film| {
                    let new = ClipDef {
                        at,
                        length,
                        clip,
                        ..ClipDef::default()
                    };
                    let role = film.role_mut(role);
                    role.map_or(0, |role| ops::place(&mut role.clips, new))
                });
                self.open_track(role);
            }
            "add_hold" => {
                let (Some(role), Some(name)) = (role, name) else {
                    return;
                };
                let film = self.document.now();
                let other = film.roles.iter().find(|other| other.name != name);
                let Some(to) = other.map(|other| other.name.clone()) else {
                    return;
                };
                self.put_new(Kind::Hold, role, |film| {
                    let new = HoldDef {
                        at,
                        length: Some(1.0),
                        to,
                        joint: None,
                    };
                    let role = film.role_mut(role);
                    role.map_or(0, |role| ops::place(&mut role.holds, new))
                });
                self.open_track(role);
            }
            _ => {}
        }
    }

    fn miss(&mut self, what: &str) {
        self.document.problem = Some(format!("the project has no {what}"));
    }

    fn open_track(&mut self, role: usize) {
        let key = RowId::Role(role).key(self.document.now());
        self.open.insert(key);
    }

    /// Adds something in a step of its own and chooses it.
    pub(crate) fn put_new(
        &mut self,
        kind: Kind,
        role: usize,
        add: impl FnOnce(&mut Film) -> usize,
    ) {
        let mut at = None;
        let label = format!("Add {}", kind.word());
        self.document.edit(&label, |film| {
            at = Some(add(film));
            Ok(())
        });
        if self.document.problem.is_none()
            && let Some(at) = at
        {
            self.choose(Chosen::item(Item { kind, role, at }));
        }
    }

    /// Adds a file of the project at a time. `role` is what a sound comes from.
    pub(crate) fn add_file(&mut self, kind: Kind, path: &str, time: f64, role: Option<usize>) {
        let at = self.times().tidy(time);
        let written = paths::write(self.folder(), path);
        let from = role.and_then(|role| Some(self.film().roles.get(role)?.name.clone()));
        match kind {
            Kind::Sound => self.put_new(kind, 0, |film| {
                let new = SoundDef {
                    at,
                    sound: written,
                    from,
                    ..SoundDef::default()
                };
                ops::place(&mut film.own.sounds, new)
            }),
            Kind::Shot => {
                // As long as it is, or until the next one.
                let file = self.document.folder().join(&written);
                let read = std::fs::read_to_string(file).map_err(|e| e.to_string());
                let length = read
                    .and_then(|text| SequenceDef::from_json(&text))
                    .map(|def| def.length);
                let length = match length {
                    Ok(length) => length,
                    Err(error) => {
                        self.document.problem = Some(format!("`{path}`: {error}"));
                        return;
                    }
                };
                let next = self.film().own.shots.iter().find(|shot| shot.at > at);
                let room = next.map_or(f32::INFINITY, |next| next.at - at);
                self.put_new(kind, 0, |film| {
                    let new = ShotDef {
                        at,
                        length: length.min(room),
                        sequence: written,
                        ..ShotDef::default()
                    };
                    ops::place(&mut film.own.shots, new)
                });
            }
            _ => {}
        }
    }

    // --- View --------------------------------------------------------------

    pub(crate) fn show_everything(&mut self) {
        let clock = self.times();
        let end = clock.frame(self.length());
        self.view.fit(self.lanes.area, 0.0, end);
        if let Some(pane) = &mut self.curves {
            pane.fit();
        }
    }

    fn show_chosen(&mut self) {
        let Some((from, to)) = self.chosen_span() else {
            return;
        };
        let clock = self.times();
        let (from, to) = (clock.frame(from), clock.frame(to));
        // A single key gets some time around it.
        let room = if to - from < 1.0 { clock.rate } else { 0.0 };
        self.view.fit(self.lanes.area, from - room, to + room);
        if let Some(pane) = &mut self.curves {
            pane.fit_chosen();
        }
    }

    fn zoom(&mut self, by: f64) {
        let area = self.lanes.area;
        let x = self.view.x_of(area, self.times().frame(self.time));
        let x = match area.x_range().contains(x) {
            true => x,
            false => area.center().x,
        };
        self.view.zoom_around(area, x, by);
    }
}

impl Film {
    /// Writes a part of a film, in which roles are named that have nothing.
    pub fn loose(&self) -> Result<String, String> {
        let mut def = self.def();
        let known: BTreeSet<String> = def.roles.iter().map(|role| role.name.clone()).collect();
        let holds = def.roles.iter().flat_map(|role| &role.holds);
        let named = (def.cuts.iter().filter_map(|cut| cut.camera.as_ref()))
            .chain(def.sounds.iter().filter_map(|sound| sound.from.as_ref()))
            .chain(def.marks.iter().filter_map(|mark| mark.to.as_ref()))
            .chain(holds.map(|hold| &hold.to));
        let missing: BTreeSet<String> = named
            .filter(|name| !known.contains(*name))
            .cloned()
            .collect();
        def.roles.extend(missing.into_iter().map(|name| RoleDef {
            name,
            ..RoleDef::default()
        }));
        // Whoever gets it needs no more than what was copied.
        def.off.retain(|track| *track != Track::Shots);
        def.to_json()
    }
}
