//! The list of everything in a bank.

use std::collections::BTreeMap;
use std::sync::Arc;

use game_audio::{ConcurrencyRule, NamedConcurrencyGroup, ParamDef, PlaylistMode, SyncPoint};
use game_audio::{ContainerNode, TimeSignature};
use game_runtime::world::{
    BankPart, MusicLayerDef, MusicPlaylistDef, MusicSegmentDef, MusicStateDef, MusicTransitionDef,
    SnapshotDef, SoundBank,
};
use studio_ui::controls::parts::{heading, line};
use studio_ui::controls::search::fuzzy_match;
use studio_ui::controls::table::natural_order;
use studio_ui::controls::text::TextField;
use studio_ui::egui::{Popup, PopupCloseBehavior};
use studio_ui::{Icon, Response, ScrollArea, Ui};

use crate::document::Document;
use crate::library::Sounds;
use crate::nodes::Group;
use crate::sounds::{begin_finding, pick};
use crate::trial::Trial;
use crate::{Chosen, event_of, nodes};

/// The list as it is being shown.
struct List<'a> {
    document: &'a mut Document,
    trial: &'a Trial,
    chosen: &'a mut Chosen,
    query: &'a str,
    /// The keyboard is on one of the lines.
    focused: bool,
}

impl List<'_> {
    fn finds(&self, name: &str) -> bool {
        self.query.is_empty() || fuzzy_match(self.query, name).is_some()
    }

    fn line(&mut self, ui: &mut Ui, icon: Icon, kind: &str, name: &str, tail: &str, to: Chosen) {
        let on = *self.chosen == to;
        let response = line(ui, icon, kind, name, tail, on);
        self.follow(&response, to);
    }

    fn follow(&mut self, response: &Response, to: Chosen) {
        if response.clicked() {
            response.request_focus();
            *self.chosen = to;
        }
        self.focused |= response.has_focus();
    }

    /// Adds something with a free name and shows it.
    fn add(&mut self, label: &str, part: BankPart<'_>, add: impl FnOnce(&mut SoundBank, &str)) {
        let name = self.document.now().free_name(part);
        let done = self.document.edit(label, |bank| {
            add(bank, &name);
            Ok(())
        });
        if done {
            *self.chosen = Chosen::renamed(part, &name);
        }
    }
}

/// A name made from that of a file: `sounds/Door Open.wav` gives `door_open`.
pub fn name_from(path: &str) -> String {
    let stem = nodes::stem(path).to_lowercase();
    let name = stem.replace(|c: char| !c.is_alphanumeric(), "_");
    let name = name.trim_matches('_').to_owned();
    if name.is_empty() {
        "sound".to_owned()
    } else {
        name
    }
}

/// `true` if the keyboard is on something in the list.
pub fn show(
    ui: &mut Ui,
    document: &mut Document,
    trial: &Trial,
    chosen: &mut Chosen,
    query: &mut String,
    sounds: Sounds<'_>,
) -> bool {
    TextField::new("Find in bank")
        .hint("Find")
        .icon(Icon::Search)
        .show(ui, query);
    let bank = document.shared();
    let mut list = List {
        document,
        trial,
        chosen,
        query: query.trim(),
        focused: false,
    };
    ui.spacing_mut().item_spacing.y = 1.0;
    ScrollArea::vertical()
        .id_salt("bank outline")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            events(ui, &mut list, &bank, sounds);
            segments(ui, &mut list, &bank, sounds);
            transitions(ui, &mut list, &bank);
            playlists(ui, &mut list, &bank);
            states(ui, &mut list, &bank);
            snapshots(ui, &mut list, &bank);
            parameters(ui, &mut list, &bank);
            limits(ui, &mut list, &bank);
        });
    list.focused
}

/// A button that asks for a file first.
fn choose(ui: &Ui, button: &Response, title: &str, sounds: Sounds<'_>) -> Option<String> {
    let mut found = None;
    let kept = button.id.with("query");
    Popup::menu(button)
        .accessible_name(title)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(320.0);
            let mut query: String = ui.data(|data| data.get_temp(kept)).unwrap_or_default();
            found = pick(ui, &mut query, sounds.files);
            ui.data_mut(|data| data.insert_temp(kept, query));
        });
    if button.clicked() {
        begin_finding(ui);
    }
    found
}

/// What an open heading shows, the way people sort names: `step 9` before `step 10`.
fn in_order<T>(open: bool, all: &BTreeMap<String, T>) -> Vec<(&String, &T)> {
    let mut all: Vec<_> = all.iter().filter(|_| open).collect();
    all.sort_by(|(a, _), (b, _)| natural_order(a, b));
    all
}

fn events(ui: &mut Ui, list: &mut List<'_>, bank: &SoundBank, sounds: Sounds<'_>) {
    let (open, button) = heading(ui, "Events", "Add Event");
    for (name, event) in in_order(open, &bank.events.events) {
        if !list.finds(name) {
            continue;
        }
        let icon = match list.trial.event() == Some(name) {
            true => Icon::Play,
            false => Icon::Sound,
        };
        let tail = match &event.root {
            ContainerNode::Clip(_) => "",
            group => match Group::of(group) {
                Some(Group::Random) => "random",
                Some(Group::Sequence) => "in turn",
                Some(Group::Layered) => "layers",
                Some(Group::Switch) => "by state",
                None => "",
            },
        };
        let to = Chosen::Event(name.clone());
        list.line(ui, icon, "Event", name, tail, to);
    }
    if let Some(path) = choose(ui, &button, "Add Event", sounds) {
        let name = name_from(&path);
        list.add("Add Event", BankPart::Event(&name), |bank, name| {
            if let Some(event) = event_of(name, &[path]) {
                let events = &mut bank.events.events;
                events.insert(name.to_owned(), Arc::new(event));
            }
        });
    }
}

fn segments(ui: &mut Ui, list: &mut List<'_>, bank: &SoundBank, sounds: Sounds<'_>) {
    let (open, button) = heading(ui, "Music", "Add Music");
    for (name, segment) in in_order(open, &bank.music.segments) {
        if !list.finds(name) {
            continue;
        }
        let playing = list.trial.position().is_some_and(|(now, _)| now == name);
        let icon = if playing { Icon::Play } else { Icon::Curve };
        let tail = format!("{} bpm", segment.bpm);
        let to = Chosen::Segment(name.clone());
        list.line(ui, icon, "Music", name, &tail, to);
    }
    if let Some(path) = choose(ui, &button, "Add Music", sounds) {
        let name = name_from(&path);
        list.add("Add Music", BankPart::Segment(&name), |bank, name| {
            let segment = MusicSegmentDef {
                id: name.to_owned(),
                bpm: 120.0,
                time_sig: TimeSignature::FOUR_FOUR,
                length_frames: None,
                layers: vec![MusicLayerDef {
                    name: "main".to_owned(),
                    sound: path,
                    gain: 1.0,
                    param_curve: None,
                }],
                markers: Vec::new(),
            };
            bank.music.segments.insert(name.to_owned(), segment);
        });
    }
}

fn transitions(ui: &mut Ui, list: &mut List<'_>, bank: &SoundBank) {
    let (open, button) = heading(ui, "Transitions", "Add Transition");
    for (index, link) in bank.music.transitions.iter().enumerate().filter(|_| open) {
        let end = |end: &Option<String>| end.clone().unwrap_or_else(|| "any".to_owned());
        let name = format!("{} to {}", end(&link.from), end(&link.to));
        if !list.finds(&name) {
            continue;
        }
        let tail = match link.sync {
            SyncPoint::Immediate => "at once",
            SyncPoint::NextBeat => "beat",
            SyncPoint::NextBar => "bar",
            SyncPoint::NextGrid { .. } => "part of a beat",
            SyncPoint::NextMarker(_) => "marker",
        };
        let to = Chosen::Transition(index);
        list.line(ui, Icon::SkipForward, "Transition", &name, tail, to);
    }
    if button.clicked() {
        let new = MusicTransitionDef {
            from: None,
            to: None,
            sync: SyncPoint::NextBar,
            fade_secs: 0.5,
            stinger: None,
            bridge: None,
            match_position: false,
        };
        let index = bank.music.transitions.len();
        let done = list.document.edit("Add Transition", |bank| {
            bank.music.transitions.push(new);
            Ok(())
        });
        if done {
            *list.chosen = Chosen::Transition(index);
        }
    }
}

fn playlists(ui: &mut Ui, list: &mut List<'_>, bank: &SoundBank) {
    let (open, button) = heading(ui, "Playlists", "Add Playlist");
    for (name, playlist) in in_order(open, &bank.music.playlists) {
        if !list.finds(name) {
            continue;
        }
        let icon = match list.trial.music() == Some(name) {
            true => Icon::Play,
            false => Icon::Grid,
        };
        let tail = format!("{}", playlist.segments.len());
        let to = Chosen::Playlist(name.clone());
        list.line(ui, icon, "Playlist", name, &tail, to);
    }
    if button.clicked() {
        let Some(first) = bank.music.segments.keys().next().cloned() else {
            list.document.problem = Some("add music first, for the list to play".into());
            return;
        };
        list.add(
            "Add Playlist",
            BankPart::Playlist("playlist"),
            |bank, name| {
                let new = MusicPlaylistDef {
                    mode: PlaylistMode::Loop,
                    segments: vec![first],
                };
                bank.music.playlists.insert(name.to_owned(), new);
            },
        );
    }
}

fn states(ui: &mut Ui, list: &mut List<'_>, bank: &SoundBank) {
    let (open, button) = heading(ui, "Music States", "Add Music State");
    for (name, state) in in_order(open, &bank.music.states) {
        if !list.finds(name) {
            continue;
        }
        let icon = match list.trial.music() == Some(name) {
            true => Icon::Play,
            false => Icon::Flag,
        };
        let tail = state.segment.as_ref().or(state.playlist.as_ref());
        let tail = tail.map_or("", String::as_str);
        let to = Chosen::State(name.clone());
        list.line(ui, icon, "Music state", name, tail, to);
    }
    if button.clicked() {
        let first = bank.music.segments.keys().next().cloned();
        list.add("Add Music State", BankPart::State("state"), |bank, name| {
            let new = MusicStateDef {
                segment: first,
                playlist: None,
                params: Default::default(),
            };
            bank.music.states.insert(name.to_owned(), new);
        });
    }
}

fn snapshots(ui: &mut Ui, list: &mut List<'_>, bank: &SoundBank) {
    let (open, button) = heading(ui, "Mixer Snapshots", "Add Snapshot");
    for (name, _) in in_order(open, &bank.snapshots) {
        if !list.finds(name) {
            continue;
        }
        let tail = match list.trial.snapshot() == Some(name) {
            true => "heard now",
            false => "",
        };
        let to = Chosen::Snapshot(name.clone());
        list.line(ui, Icon::Settings, "Snapshot", name, tail, to);
    }
    if button.clicked() {
        list.add(
            "Add Snapshot",
            BankPart::Snapshot("snapshot"),
            |bank, name| {
                let new = SnapshotDef {
                    default_fade_secs: 0.25,
                    buses: Default::default(),
                };
                bank.snapshots.insert(name.to_owned(), new);
            },
        );
    }
}

fn parameters(ui: &mut Ui, list: &mut List<'_>, bank: &SoundBank) {
    let (open, button) = heading(ui, "Parameters", "Add Parameter");
    for (name, def) in in_order(open, &bank.events.params) {
        if !list.finds(name) {
            continue;
        }
        let tail = format!("{} to {}", def.min, def.max);
        let to = Chosen::Parameter(name.clone());
        list.line(ui, Icon::Keyframe, "Parameter", name, &tail, to);
    }
    if button.clicked() {
        list.add(
            "Add Parameter",
            BankPart::Parameter("value"),
            |bank, name| {
                let new = ParamDef {
                    name: name.to_owned(),
                    default: 0.0,
                    min: 0.0,
                    max: 1.0,
                };
                bank.events.params.insert(name.to_owned(), new);
            },
        );
    }
}

fn limits(ui: &mut Ui, list: &mut List<'_>, bank: &SoundBank) {
    let (open, button) = heading(ui, "Limits", "Add Limit");
    for (name, def) in in_order(open, &bank.events.concurrency_groups) {
        if !list.finds(name) {
            continue;
        }
        let tail = format!("{} at once", def.max_instances);
        let to = Chosen::Limit(name.clone());
        list.line(ui, Icon::Minus, "Limit", name, &tail, to);
    }
    if button.clicked() {
        list.add("Add Limit", BankPart::Limit("limit"), |bank, name| {
            let new = NamedConcurrencyGroup {
                name: name.to_owned(),
                max_instances: 4,
                rule: ConcurrencyRule::StopOldest,
            };
            let groups = &mut bank.events.concurrency_groups;
            groups.insert(name.to_owned(), new);
        });
    }
}
