//! Renames and removes parts of a bank together with everything that names them.

use std::collections::BTreeMap;
use std::sync::Arc;

use game_audio::{ContainerNode, EventDef};

use super::SoundBank;

/// A part of a bank that has a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BankPart<'a> {
    Event(&'a str),
    Parameter(&'a str),
    /// How many sounds of a kind play at once.
    Limit(&'a str),
    Segment(&'a str),
    Playlist(&'a str),
    State(&'a str),
    Snapshot(&'a str),
}

impl<'a> BankPart<'a> {
    pub fn name(self) -> &'a str {
        match self {
            Self::Event(name)
            | Self::Parameter(name)
            | Self::Limit(name)
            | Self::Segment(name)
            | Self::Playlist(name)
            | Self::State(name)
            | Self::Snapshot(name) => name,
        }
    }

    pub fn kind(self) -> &'static str {
        match self {
            Self::Event(_) => "event",
            Self::Parameter(_) => "parameter",
            Self::Limit(_) => "limit",
            Self::Segment(_) => "music segment",
            Self::Playlist(_) => "playlist",
            Self::State(_) => "music state",
            Self::Snapshot(_) => "snapshot",
        }
    }

    fn named(self, name: &str) -> BankPart<'_> {
        match self {
            Self::Event(_) => BankPart::Event(name),
            Self::Parameter(_) => BankPart::Parameter(name),
            Self::Limit(_) => BankPart::Limit(name),
            Self::Segment(_) => BankPart::Segment(name),
            Self::Playlist(_) => BankPart::Playlist(name),
            Self::State(_) => BankPart::State(name),
            Self::Snapshot(_) => BankPart::Snapshot(name),
        }
    }
}

/// Moves an entry to another name. Its value is told about it.
fn moved<T>(map: &mut BTreeMap<String, T>, from: &str, to: &str, tell: impl FnOnce(&mut T)) {
    if let Some(mut value) = map.remove(from) {
        tell(&mut value);
        map.insert(to.to_owned(), value);
    }
}

fn swap(name: &mut String, from: &str, to: &str) {
    if name == from {
        to.clone_into(name);
    }
}

impl SoundBank {
    pub fn event(&self, name: &str) -> Option<&EventDef> {
        self.events.events.get(name).map(Arc::as_ref)
    }

    pub fn event_mut(&mut self, name: &str) -> Option<&mut EventDef> {
        self.events.events.get_mut(name).map(Arc::make_mut)
    }

    pub fn has(&self, part: BankPart<'_>) -> bool {
        let name = part.name();
        match part {
            BankPart::Event(_) => self.events.events.contains_key(name),
            BankPart::Parameter(_) => self.events.params.contains_key(name),
            BankPart::Limit(_) => self.events.concurrency_groups.contains_key(name),
            BankPart::Segment(_) => self.music.segments.contains_key(name),
            BankPart::Playlist(_) => self.music.playlists.contains_key(name),
            BankPart::State(_) => self.music.states.contains_key(name),
            BankPart::Snapshot(_) => self.snapshots.contains_key(name),
        }
    }

    /// A name like that of `part` which nothing of its kind has.
    pub fn free_name(&self, part: BankPart<'_>) -> String {
        let stem = part.name().trim_end_matches(|c: char| c.is_ascii_digit());
        let stem = stem.trim_end_matches('_');
        let free = |name: &String| !self.taken(part.named(name));
        let wanted = part.name().to_owned();
        if free(&wanted) {
            return wanted;
        }
        let mut names = (2_usize..).map(|n| format!("{stem}_{n}"));
        names.find(free).unwrap_or(wanted)
    }

    /// Whether something has the name already. A script asks for music by the name alone, so
    /// segments, playlists and states share theirs.
    fn taken(&self, part: BankPart<'_>) -> bool {
        let name = part.name();
        match part {
            BankPart::Segment(_) | BankPart::Playlist(_) | BankPart::State(_) => {
                self.has(BankPart::Segment(name))
                    || self.has(BankPart::Playlist(name))
                    || self.has(BankPart::State(name))
            }
            _ => self.has(part),
        }
    }

    pub fn rename(&mut self, part: BankPart<'_>, to: &str) -> Result<(), String> {
        let from = part.name();
        if !self.has(part) {
            return Err(format!("there is no {} `{from}`", part.kind()));
        }
        if from == to {
            return Ok(());
        }
        if to.is_empty() {
            return Err(format!("a {} needs a name", part.kind()));
        }
        if self.taken(part.named(to)) {
            return Err(format!("`{to}` is there already"));
        }
        match part {
            BankPart::Event(_) => {
                moved(&mut self.events.events, from, to, |event| {
                    to.clone_into(&mut Arc::make_mut(event).name);
                });
                if self.loop_whole_events.remove(from) {
                    self.loop_whole_events.insert(to.to_owned());
                }
            }
            BankPart::Parameter(_) => {
                moved(&mut self.events.params, from, to, |def| {
                    to.clone_into(&mut def.name);
                });
                for event in self.events.events.values_mut() {
                    if event.bindings.iter().any(|binding| binding.param == from) {
                        for binding in &mut Arc::make_mut(event).bindings {
                            swap(&mut binding.param, from, to);
                        }
                    }
                }
                for segment in self.music.segments.values_mut() {
                    for layer in &mut segment.layers {
                        if let Some((param, _)) = &mut layer.param_curve {
                            swap(param, from, to);
                        }
                    }
                }
                for state in self.music.states.values_mut() {
                    moved(&mut state.params, from, to, |_| {});
                }
            }
            BankPart::Limit(_) => {
                moved(&mut self.events.concurrency_groups, from, to, |def| {
                    to.clone_into(&mut def.name);
                });
                for event in self.events.events.values_mut() {
                    if event.concurrency_group.as_deref() == Some(from) {
                        Arc::make_mut(event).concurrency_group = Some(to.to_owned());
                    }
                }
            }
            BankPart::Segment(_) => {
                moved(&mut self.music.segments, from, to, |def| {
                    to.clone_into(&mut def.id);
                });
                for link in &mut self.music.transitions {
                    for end in [&mut link.from, &mut link.to].into_iter().flatten() {
                        swap(end, from, to);
                    }
                }
                let lists = self.music.playlists.values_mut();
                for entry in lists.flat_map(|list| &mut list.segments) {
                    swap(entry, from, to);
                }
                let states = self.music.states.values_mut();
                for segment in states.filter_map(|state| state.segment.as_mut()) {
                    swap(segment, from, to);
                }
            }
            BankPart::Playlist(_) => {
                moved(&mut self.music.playlists, from, to, |_| {});
                let states = self.music.states.values_mut();
                for playlist in states.filter_map(|state| state.playlist.as_mut()) {
                    swap(playlist, from, to);
                }
            }
            BankPart::State(_) => moved(&mut self.music.states, from, to, |_| {}),
            BankPart::Snapshot(_) => moved(&mut self.snapshots, from, to, |_| {}),
        }
        Ok(())
    }

    /// Takes a part out. It stays if something else in the bank needs it.
    pub fn remove(&mut self, part: BankPart<'_>) -> Result<(), String> {
        let name = part.name();
        if let Some(user) = self.user_of(part) {
            return Err(format!("`{name}` is used by {user}"));
        }
        let was_there = match part {
            BankPart::Event(_) => {
                self.loop_whole_events.remove(name);
                self.events.events.remove(name).is_some()
            }
            BankPart::Parameter(_) => self.events.params.remove(name).is_some(),
            BankPart::Limit(_) => self.events.concurrency_groups.remove(name).is_some(),
            BankPart::Segment(_) => self.music.segments.remove(name).is_some(),
            BankPart::Playlist(_) => self.music.playlists.remove(name).is_some(),
            BankPart::State(_) => self.music.states.remove(name).is_some(),
            BankPart::Snapshot(_) => self.snapshots.remove(name).is_some(),
        };
        match was_there {
            true => Ok(()),
            false => Err(format!("there is no {} `{name}`", part.kind())),
        }
    }

    /// Something in the bank that names a part, in words.
    fn user_of(&self, part: BankPart<'_>) -> Option<String> {
        let wanted = part.name();
        let mut events = self.events.events.values();
        let mut states = self.music.states.iter();
        match part {
            BankPart::Event(_) | BankPart::State(_) | BankPart::Snapshot(_) => None,
            BankPart::Parameter(_) => {
                let event = events.find(|event| event.bindings.iter().any(|b| b.param == wanted));
                if let Some(event) = event {
                    return Some(format!("the event `{}`", event.name));
                }
                let follows = |curve: &Option<(String, _)>| {
                    curve.as_ref().is_some_and(|(param, _)| param == wanted)
                };
                let mut segments = self.music.segments.values();
                let segment = segments.find(|s| s.layers.iter().any(|l| follows(&l.param_curve)));
                if let Some(segment) = segment {
                    return Some(format!("the music segment `{}`", segment.id));
                }
                let state = states.find(|(_, state)| state.params.contains_key(wanted));
                state.map(|(name, _)| format!("the music state `{name}`"))
            }
            BankPart::Limit(_) => {
                let uses =
                    |event: &&Arc<EventDef>| event.concurrency_group.as_deref() == Some(wanted);
                let event = events.find(uses);
                event.map(|event| format!("the event `{}`", event.name))
            }
            BankPart::Segment(_) => {
                let ends = |end: &Option<String>| end.as_deref() == Some(wanted);
                let mut links = self.music.transitions.iter();
                if links.any(|link| ends(&link.from) || ends(&link.to)) {
                    return Some("a transition".to_owned());
                }
                let mut lists = self.music.playlists.iter();
                let list = lists.find(|(_, list)| list.segments.iter().any(|s| s == wanted));
                if let Some((name, _)) = list {
                    return Some(format!("the playlist `{name}`"));
                }
                let state = states.find(|(_, state)| ends(&state.segment));
                state.map(|(name, _)| format!("the music state `{name}`"))
            }
            BankPart::Playlist(_) => {
                let plays = |playlist: &Option<String>| playlist.as_deref() == Some(wanted);
                let state = states.find(|(_, state)| plays(&state.playlist));
                state.map(|(name, _)| format!("the music state `{name}`"))
            }
        }
    }

    /// Goes through every place that names a sound, with words for what names it.
    pub fn each_sound(
        &mut self,
        visit: &mut dyn FnMut(&str, &mut String) -> Result<(), String>,
    ) -> Result<(), String> {
        for (name, event) in &mut self.events.events {
            let who = format!("event `{name}`");
            sounds_of(&mut Arc::make_mut(event).root, &mut |sound| {
                visit(&who, sound)
            })?;
        }
        for (name, segment) in &mut self.music.segments {
            let who = format!("music segment `{name}`");
            for layer in &mut segment.layers {
                visit(&who, &mut layer.sound)?;
            }
        }
        for link in &mut self.music.transitions {
            if let Some(stinger) = &mut link.stinger {
                visit("music transition stinger", stinger)?;
            }
            if let Some((sound, _)) = &mut link.bridge {
                visit("music transition bridge", sound)?;
            }
        }
        Ok(())
    }

    /// Every sound that the bank names, as it is written there.
    pub fn sounds(&self) -> std::collections::BTreeSet<String> {
        let mut all = std::collections::BTreeSet::new();
        for event in self.events.events.values() {
            all.extend(event.required_paths());
        }
        let segments = self.music.segments.values();
        all.extend(segments.flat_map(|s| s.layers.iter().map(|layer| layer.sound.clone())));
        for link in &self.music.transitions {
            all.extend(link.stinger.iter().cloned());
            all.extend(link.bridge.iter().map(|(sound, _)| sound.clone()));
        }
        all
    }
}

fn sounds_of(
    node: &mut ContainerNode,
    visit: &mut dyn FnMut(&mut String) -> Result<(), String>,
) -> Result<(), String> {
    match node {
        ContainerNode::Clip(clip) => visit(&mut clip.path),
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => children
            .iter_mut()
            .try_for_each(|child| sounds_of(child, visit)),
        ContainerNode::Layered { layers } => layers
            .iter_mut()
            .try_for_each(|layer| sounds_of(&mut layer.child, visit)),
        ContainerNode::Switch { cases, default, .. } => (cases.values_mut())
            .chain(default.as_deref_mut())
            .try_for_each(|child| sounds_of(child, visit)),
    }
}
