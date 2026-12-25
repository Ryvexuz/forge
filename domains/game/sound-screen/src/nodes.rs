//! The sounds of an event as a tree: groups that play their parts in some
//! way, with files at the ends.

use std::borrow::Cow;
use std::collections::BTreeMap;

use game_audio::{ClipRef, ContainerNode, EventDef, LayerNode, ParamTarget};
use studio_ui::Icon;
use studio_ui::controls::tree::TreeSource;

/// A place in the tree: seven bits for each step down. Banks nest nine deep at
/// most and have 64 parts in a group.
pub type Key = u64;

pub const ROOT: Key = 0;

pub fn child(parent: Key, index: usize) -> Key {
    parent << 7 | (index as u64 + 1)
}

fn above(key: Key) -> Option<Key> {
    (key != ROOT).then_some(key >> 7)
}

/// Place among the parts of the group.
fn place(key: Key) -> usize {
    (key & 127).saturating_sub(1) as usize
}

fn steps(mut key: Key) -> Vec<usize> {
    let mut steps = Vec::new();
    while let Some(parent) = above(key) {
        steps.push(place(key));
        key = parent;
    }
    steps.reverse();
    steps
}

/// How a group plays its parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Random,
    Sequence,
    Layered,
    Switch,
}

impl Group {
    pub const ALL: [Self; 4] = [Self::Random, Self::Sequence, Self::Layered, Self::Switch];
    pub const NAMES: [&'static str; 4] = [
        "One at Random",
        "One After Another",
        "All Together",
        "By a State",
    ];

    pub fn of(node: &ContainerNode) -> Option<Self> {
        Some(match node {
            ContainerNode::Clip(_) => return None,
            ContainerNode::Random { .. } => Self::Random,
            ContainerNode::Sequence { .. } => Self::Sequence,
            ContainerNode::Layered { .. } => Self::Layered,
            ContainerNode::Switch { .. } => Self::Switch,
        })
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// A part of a group with the name and volume it has there.
struct Part {
    name: Option<String>,
    gain_db: f32,
    node: ContainerNode,
}

pub fn clip(path: &str) -> ContainerNode {
    ContainerNode::Clip(ClipRef {
        path: path.to_owned(),
        weight: 1.0,
        gain_db: 0.0,
        pitch_st: 0.0,
        stream: false,
    })
}

/// The name of a file without its folder and ending.
pub fn stem(path: &str) -> &str {
    let file = path.rsplit_once('/').map_or(path, |(_, file)| file);
    file.rsplit_once('.').map_or(file, |(stem, _)| stem)
}

/// What takes the place of a part that is on its way elsewhere. No bank may
/// hold a group without parts, so it is never mistaken for one.
fn gap() -> ContainerNode {
    ContainerNode::Sequence {
        children: Vec::new(),
    }
}

fn is_gap(node: &ContainerNode) -> bool {
    matches!(node, ContainerNode::Sequence { children } if children.is_empty())
}

fn parts(node: &ContainerNode) -> Vec<(Option<&str>, &ContainerNode)> {
    match node {
        ContainerNode::Clip(_) => Vec::new(),
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => {
            children.iter().map(|child| (None, child)).collect()
        }
        ContainerNode::Layered { layers } => {
            let layers = layers.iter();
            layers.map(|l| (Some(l.name.as_str()), &l.child)).collect()
        }
        ContainerNode::Switch { cases, default, .. } => {
            let cases = cases.iter().map(|(name, case)| (Some(name.as_str()), case));
            cases
                .chain(default.as_deref().map(|default| (None, default)))
                .collect()
        }
    }
}

fn part_mut(node: &mut ContainerNode, index: usize) -> Option<&mut ContainerNode> {
    match node {
        ContainerNode::Clip(_) => None,
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => {
            children.get_mut(index)
        }
        ContainerNode::Layered { layers } => layers.get_mut(index).map(|l| &mut l.child),
        ContainerNode::Switch { cases, default, .. } => {
            cases.values_mut().chain(default.as_deref_mut()).nth(index)
        }
    }
}

pub fn find(root: &ContainerNode, key: Key) -> Option<&ContainerNode> {
    let mut node = root;
    for index in steps(key) {
        node = parts(node).get(index)?.1;
    }
    Some(node)
}

pub fn find_mut(root: &mut ContainerNode, key: Key) -> Option<&mut ContainerNode> {
    let mut node = root;
    for index in steps(key) {
        node = part_mut(node, index)?;
    }
    Some(node)
}

/// The group that a part is in.
pub fn group_of(root: &ContainerNode, key: Key) -> Option<&ContainerNode> {
    find(root, above(key)?)
}

/// The name that a part has in its group: that of a layer or of a case.
pub fn name_of(root: &ContainerNode, key: Key) -> Option<&str> {
    parts(group_of(root, key)?).get(place(key))?.0
}

/// The layer that a key stands for.
pub fn layer_mut(root: &mut ContainerNode, key: Key) -> Option<&mut LayerNode> {
    match find_mut(root, above(key)?)? {
        ContainerNode::Layered { layers } => layers.get_mut(place(key)),
        _ => None,
    }
}

pub fn layer(root: &ContainerNode, key: Key) -> Option<&LayerNode> {
    match group_of(root, key)? {
        ContainerNode::Layered { layers } => layers.get(place(key)),
        _ => None,
    }
}

/// Names of all layers, for curves that follow one.
pub fn layer_names(root: &ContainerNode) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    walk(root, &mut |node| {
        if let ContainerNode::Layered { layers } = node {
            for layer in layers {
                if !names.contains(&layer.name) {
                    names.push(layer.name.clone());
                }
            }
        }
    });
    names
}

/// States that switch something, with the cases they are asked for.
pub fn states(root: &ContainerNode) -> BTreeMap<String, Vec<String>> {
    let mut states: BTreeMap<String, Vec<String>> = BTreeMap::new();
    walk(root, &mut |node| {
        if let ContainerNode::Switch {
            state_name, cases, ..
        } = node
        {
            let known = states.entry(state_name.clone()).or_default();
            for case in cases.keys() {
                if !known.contains(case) {
                    known.push(case.clone());
                }
            }
        }
    });
    states
}

fn walk(node: &ContainerNode, visit: &mut dyn FnMut(&ContainerNode)) {
    visit(node);
    for (_, part) in parts(node) {
        walk(part, visit);
    }
}

fn free(wanted: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(wanted) {
        return wanted.to_owned();
    }
    let mut names = (2_usize..).map(|n| format!("{wanted}_{n}"));
    names.find(|name| !taken(name)).unwrap_or_default()
}

/// Puts parts into a group, in front of the part `at`. A file becomes a group
/// with them.
fn put(node: &mut ContainerNode, at: usize, mut new: Vec<Part>) {
    if !matches!(node, ContainerNode::Layered { .. }) {
        // Only layers have a volume of their own. The file keeps it.
        for part in &mut new {
            if let ContainerNode::Clip(clip) = &mut part.node {
                clip.gain_db += std::mem::take(&mut part.gain_db);
            }
        }
    }
    if matches!(node, ContainerNode::Clip(_)) {
        let first = std::mem::replace(node, gap());
        *node = ContainerNode::Random {
            avoid_repeat: true,
            children: vec![first],
        };
    }
    match node {
        ContainerNode::Clip(_) => {}
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => {
            let at = at.min(children.len());
            children.splice(at..at, new.into_iter().map(|part| part.node));
        }
        ContainerNode::Layered { layers } => {
            for (offset, part) in new.into_iter().enumerate() {
                let taken = |name: &str| {
                    let mut others = layers.iter().filter(|layer| !is_gap(&layer.child));
                    others.any(|layer| layer.name == name)
                };
                let name = free(&title(&part), taken);
                let at = (at + offset).min(layers.len());
                layers.insert(
                    at,
                    LayerNode {
                        name,
                        gain_db: part.gain_db,
                        child: part.node,
                    },
                );
            }
        }
        ContainerNode::Switch { cases, .. } => {
            for part in new {
                let taken = |name: &str| cases.get(name).is_some_and(|case| !is_gap(case));
                let name = free(&title(&part), taken);
                cases.insert(name, part.node);
            }
        }
    }
}

/// What a part is called when its group needs names.
fn title(part: &Part) -> String {
    match (&part.name, &part.node) {
        (Some(name), _) => name.clone(),
        (None, ContainerNode::Clip(clip)) => stem(&clip.path).to_owned(),
        (None, _) => "part".to_owned(),
    }
}

/// Takes a part out and leaves a gap.
fn take(root: &mut ContainerNode, key: Key) -> Option<Part> {
    let name = name_of(root, key).map(str::to_owned);
    let gain_db = layer(root, key).map_or(0.0, |layer| layer.gain_db);
    let node = std::mem::replace(find_mut(root, key)?, gap());
    Some(Part {
        name,
        gain_db,
        node,
    })
}

/// Closes gaps, and groups that have nothing left go with them.
fn close(node: &mut ContainerNode) {
    match node {
        ContainerNode::Clip(_) => {}
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => {
            children.iter_mut().for_each(close);
            children.retain(|child| !is_gap(child));
            if children.is_empty() {
                *node = gap();
            }
        }
        ContainerNode::Layered { layers } => {
            layers.iter_mut().for_each(|layer| close(&mut layer.child));
            layers.retain(|layer| !is_gap(&layer.child));
            if layers.is_empty() {
                *node = gap();
            }
        }
        ContainerNode::Switch { cases, default, .. } => {
            cases.values_mut().for_each(close);
            cases.retain(|_, case| !is_gap(case));
            if let Some(case) = default {
                close(case);
                if is_gap(case) {
                    *default = None;
                }
            }
            if cases.is_empty() && default.is_none() {
                *node = gap();
            }
        }
    }
}

fn closed(root: &mut ContainerNode) -> Result<(), String> {
    close(root);
    match is_gap(root) {
        true => Err("an event needs a sound to play".to_owned()),
        false => Ok(()),
    }
}

pub fn remove(root: &mut ContainerNode, keys: &[Key]) -> Result<(), String> {
    for &key in keys {
        take(root, key);
    }
    closed(root)
}

/// Adds files to a group, or to the group that is made of a single file.
pub fn add(root: &mut ContainerNode, group: Key, before: Option<Key>, paths: &[String]) {
    let new = paths.iter().map(|path| Part {
        name: None,
        gain_db: 0.0,
        node: clip(path),
    });
    let new = new.collect();
    if let Some(node) = find_mut(root, group) {
        put(node, before.map_or(usize::MAX, place), new);
    }
}

/// Puts a copy behind a part.
pub fn duplicate(root: &mut ContainerNode, key: Key) {
    let Some(copy) = find(root, key).cloned() else {
        return;
    };
    let part = Part {
        name: name_of(root, key).map(str::to_owned),
        gain_db: layer(root, key).map_or(0.0, |layer| layer.gain_db),
        node: copy,
    };
    let (group, at) = match above(key) {
        Some(group) => (group, place(key) + 1),
        None => {
            // Both go in a new group.
            wrap(root, ROOT, Group::Random);
            (ROOT, usize::MAX)
        }
    };
    if let Some(node) = find_mut(root, group) {
        put(node, at, vec![part]);
    }
}

/// The first file of all.
pub fn first_clip(root: &ContainerNode) -> Option<&str> {
    match root {
        ContainerNode::Clip(clip) => Some(&clip.path),
        group => parts(group)
            .into_iter()
            .find_map(|(_, part)| first_clip(part)),
    }
}

pub fn has_clip(root: &ContainerNode, path: &str) -> bool {
    match root {
        ContainerNode::Clip(clip) => clip.path == path,
        group => parts(group).iter().any(|(_, part)| has_clip(part, path)),
    }
}

/// Moves parts to another place, in the order given.
pub fn shift(
    root: &mut ContainerNode,
    keys: &[Key],
    group: Key,
    before: Option<Key>,
) -> Result<(), String> {
    let new = keys.iter().filter_map(|&key| take(root, key)).collect();
    if let Some(node) = find_mut(root, group) {
        put(node, before.map_or(usize::MAX, place), new);
    }
    closed(root)
}

/// Makes a part a group of one, which more can be put into.
pub fn wrap(root: &mut ContainerNode, key: Key, kind: Group) {
    if let Some(node) = find_mut(root, key) {
        let inner = std::mem::replace(node, gap());
        *node = ContainerNode::Sequence {
            children: vec![inner],
        };
        regroup(node, kind);
    }
}

/// Lets a group play its parts in another way.
pub fn regroup(node: &mut ContainerNode, kind: Group) {
    if Group::of(node).is_none_or(|now| now == kind) {
        return;
    }
    let all: Vec<Part> = match std::mem::replace(node, gap()) {
        ContainerNode::Clip(_) => return,
        ContainerNode::Random { children, .. } | ContainerNode::Sequence { children } => {
            let part = |node| Part {
                name: None,
                gain_db: 0.0,
                node,
            };
            children.into_iter().map(part).collect()
        }
        ContainerNode::Layered { layers } => {
            let part = |layer: LayerNode| Part {
                name: Some(layer.name),
                gain_db: layer.gain_db,
                node: layer.child,
            };
            layers.into_iter().map(part).collect()
        }
        ContainerNode::Switch { cases, default, .. } => {
            let part = |(name, node)| Part {
                name,
                gain_db: 0.0,
                node,
            };
            let cases = cases.into_iter().map(|(name, node)| (Some(name), node));
            let default = default.map(|node| (Some("else".to_owned()), *node));
            cases.chain(default).map(part).collect()
        }
    };
    *node = match kind {
        Group::Random => ContainerNode::Random {
            avoid_repeat: true,
            children: Vec::new(),
        },
        Group::Sequence => gap(),
        Group::Layered => ContainerNode::Layered { layers: Vec::new() },
        Group::Switch => ContainerNode::Switch {
            state_name: "state".to_owned(),
            cases: BTreeMap::new(),
            default: None,
        },
    };
    put(node, 0, all);
}

/// Gives a layer or a case another name. Curves of the event follow the layer.
pub fn rename(event: &mut EventDef, key: Key, to: &str) -> Result<(), String> {
    let to = to.trim();
    let Some(from) = name_of(&event.root, key).map(str::to_owned) else {
        return Ok(());
    };
    if from == to {
        return Ok(());
    }
    if to.is_empty() {
        return Err("a part of this group needs a name".to_owned());
    }
    let group = above(key).and_then(|key| find_mut(&mut event.root, key));
    match group {
        Some(ContainerNode::Layered { layers }) => {
            if layers.iter().any(|layer| layer.name == to) {
                return Err(format!("`{to}` is there already"));
            }
            if let Some(layer) = layers.get_mut(place(key)) {
                to.clone_into(&mut layer.name);
            }
            for binding in &mut event.bindings {
                if let ParamTarget::LayerBlend(layer) = &mut binding.target
                    && *layer == from
                {
                    to.clone_into(layer);
                }
            }
        }
        Some(ContainerNode::Switch { cases, .. }) => {
            if cases.contains_key(to) {
                return Err(format!("`{to}` is there already"));
            }
            if let Some(case) = cases.remove(&from) {
                cases.insert(to.to_owned(), case);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Whether it plays for one value of a state.
pub fn is_case(root: &ContainerNode, key: Key) -> bool {
    let group = group_of(root, key);
    matches!(group, Some(ContainerNode::Switch { .. })) && name_of(root, key).is_some()
}

/// Lets a case play for all values that have none of their own.
pub fn make_default(root: &mut ContainerNode, key: Key) {
    let name = name_of(root, key).map(str::to_owned);
    let group = above(key).and_then(|key| find_mut(root, key));
    if let Some(ContainerNode::Switch { cases, default, .. }) = group
        && let Some(name) = name
        && let Some(case) = cases.remove(&name)
        && let Some(old) = default.replace(Box::new(case))
    {
        cases.insert(name, *old);
    }
}

struct Entry {
    label: String,
    icon: Icon,
    parts: usize,
    group: bool,
}

/// The tree as it is shown.
#[derive(Default)]
pub struct Shown {
    revision: u64,
    entries: BTreeMap<Key, Entry>,
}

impl Shown {
    pub fn new(revision: u64, root: &ContainerNode) -> Self {
        let mut shown = Self {
            revision,
            entries: BTreeMap::new(),
        };
        shown.fill(ROOT, None, root, false);
        shown
    }

    fn fill(&mut self, key: Key, name: Option<&str>, node: &ContainerNode, is_else: bool) {
        let what = match node {
            ContainerNode::Clip(clip) => {
                let path = clip.path.as_str();
                let file = path.rsplit_once('/').map_or(path, |(_, file)| file);
                file.to_owned()
            }
            ContainerNode::Switch { state_name, .. } => format!("By {state_name}"),
            _ => Group::of(node)
                .map_or("", |group| Group::NAMES[group.index()])
                .to_owned(),
        };
        let label = match name {
            Some(name) => format!("{name}: {what}"),
            None if is_else => format!("otherwise: {what}"),
            None => what,
        };
        let icon = match Group::of(node) {
            None => Icon::Sound,
            Some(Group::Random) => Icon::Sparks,
            Some(Group::Sequence) => Icon::StepForward,
            Some(Group::Layered) => Icon::Copy,
            Some(Group::Switch) => Icon::Link,
        };
        let below = parts(node);
        for (index, (name, part)) in below.iter().enumerate() {
            let switches = matches!(node, ContainerNode::Switch { .. });
            self.fill(child(key, index), *name, part, switches && name.is_none());
        }
        let entry = Entry {
            label,
            icon,
            parts: below.len(),
            group: Group::of(node).is_some(),
        };
        self.entries.insert(key, entry);
    }

    pub fn groups(&self) -> impl Iterator<Item = Key> + '_ {
        let groups = self.entries.iter().filter(|(_, entry)| entry.group);
        groups.map(|(key, _)| *key)
    }
}

impl TreeSource for Shown {
    type Key = Key;

    fn revision(&self) -> u64 {
        self.revision
    }

    fn children(&self, parent: Option<Key>, out: &mut Vec<Key>) {
        match parent {
            None => out.push(ROOT),
            Some(key) => {
                let count = self.entries.get(&key).map_or(0, |entry| entry.parts);
                out.extend((0..count).map(|index| child(key, index)));
            }
        }
    }

    fn has_children(&self, key: Key) -> bool {
        self.entries.get(&key).is_some_and(|entry| entry.parts > 0)
    }

    fn parent(&self, key: Key) -> Option<Key> {
        above(key)
    }

    fn contains(&self, key: Key) -> bool {
        self.entries.contains_key(&key)
    }

    fn label(&self, key: Key) -> Cow<'_, str> {
        self.entries
            .get(&key)
            .map_or("", |e| e.label.as_str())
            .into()
    }

    fn icon(&self, key: Key) -> Option<Icon> {
        self.entries.get(&key).map(|entry| entry.icon)
    }

    /// Names are in the properties. Here they stand beside the file.
    fn can_rename(&self, _key: Key) -> bool {
        false
    }

    fn can_move(&self, key: Key) -> bool {
        key != ROOT
    }

    fn can_delete(&self, key: Key) -> bool {
        key != ROOT
    }

    fn accepts(&self, parent: Option<Key>, _items: &[Key]) -> bool {
        parent.is_some_and(|key| self.entries.get(&key).is_some_and(|entry| entry.group))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(children: Vec<ContainerNode>) -> ContainerNode {
        ContainerNode::Random {
            avoid_repeat: true,
            children,
        }
    }

    fn list(root: &ContainerNode) -> Vec<String> {
        let shown = Shown::new(1, root);
        let mut all = Vec::new();
        let mut open = vec![ROOT];
        while let Some(key) = open.pop() {
            all.push(shown.label(key).into_owned());
            let mut below = Vec::new();
            shown.children(Some(key), &mut below);
            open.extend(below.into_iter().rev());
        }
        all
    }

    #[test]
    fn a_file_becomes_a_group_when_more_are_added() {
        let mut root = clip("a/one.wav");
        add(
            &mut root,
            ROOT,
            None,
            &["b/two.wav".into(), "three.wav".into()],
        );
        let all = ["One at Random", "one.wav", "two.wav", "three.wav"];
        assert_eq!(list(&root), all);
        remove(&mut root, &[child(ROOT, 0), child(ROOT, 2)]).unwrap();
        assert_eq!(list(&root), ["One at Random", "two.wav"]);
        assert!(remove(&mut root, &[child(ROOT, 0)]).is_err());
    }

    #[test]
    fn parts_move_between_groups_and_empty_ones_go() {
        let inner = random(vec![clip("b.wav"), clip("c.wav")]);
        let mut root = random(vec![clip("a.wav"), inner, clip("d.wav")]);
        let group = child(ROOT, 1);
        // Later parts first, and in front of the first one.
        let keys = [child(ROOT, 2), child(group, 0)];
        shift(&mut root, &keys, ROOT, Some(child(ROOT, 0))).unwrap();
        let all = [
            "One at Random",
            "d.wav",
            "b.wav",
            "a.wav",
            "One at Random",
            "c.wav",
        ];
        assert_eq!(list(&root), all);
        shift(&mut root, &[child(child(ROOT, 3), 0)], ROOT, None).unwrap();
        let all = ["One at Random", "d.wav", "b.wav", "a.wav", "c.wav"];
        assert_eq!(list(&root), all);
        // Into a group further down in the same list.
        let mut root = random(vec![clip("a.wav"), random(vec![clip("b.wav")])]);
        shift(&mut root, &[child(ROOT, 0)], child(ROOT, 1), None).unwrap();
        let all = ["One at Random", "One at Random", "b.wav", "a.wav"];
        assert_eq!(list(&root), all);
    }

    #[test]
    fn groups_change_their_kind_and_keep_their_parts() {
        let mut root = random(vec![clip("wind.wav"), clip("x/wind.wav"), clip("rain.wav")]);
        regroup(&mut root, Group::Layered);
        let all = [
            "All Together",
            "wind: wind.wav",
            "wind_2: wind.wav",
            "rain: rain.wav",
        ];
        assert_eq!(list(&root), all);
        layer_mut(&mut root, child(ROOT, 1)).unwrap().gain_db = -6.0;
        shift(&mut root, &[child(ROOT, 1)], ROOT, Some(child(ROOT, 0))).unwrap();
        let first = layer(&root, child(ROOT, 0)).unwrap();
        assert_eq!((first.name.as_str(), first.gain_db), ("wind_2", -6.0));
        regroup(&mut root, Group::Switch);
        make_default(&mut root, child(ROOT, 0));
        let all = [
            "By state",
            "wind: wind.wav",
            "wind_2: wind.wav",
            "otherwise: rain.wav",
        ];
        assert_eq!(list(&root), all);
        assert_eq!(states(&root)["state"], ["wind", "wind_2"]);
        regroup(&mut root, Group::Sequence);
        assert_eq!(list(&root).len(), 4);
        wrap(&mut root, child(ROOT, 2), Group::Random);
        let all = [
            "One After Another",
            "wind.wav",
            "wind.wav",
            "One at Random",
            "rain.wav",
        ];
        assert_eq!(list(&root), all);
    }
}
