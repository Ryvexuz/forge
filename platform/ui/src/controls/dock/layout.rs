//! The arrangement of panels as plain values: what is saved, and how panels are
//! put next to each other.

use std::hash::{Hash, Hasher};

use egui_tiles::{Container, Linear, LinearDir, Tabs, Tile, TileId, Tiles};
use serde::{Deserialize, Serialize};

/// How panels are arranged. This is what gets saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    /// Panels on top of each other, one of them showing.
    Tabs {
        panels: Vec<String>,
        #[serde(default)]
        active: usize,
    },
    /// Next to each other, from left to right.
    Row(Vec<Part>),
    /// Below each other.
    Column(Vec<Part>),
}

/// One part of a row or column. Shares are relative to the other parts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub share: f32,
    pub layout: Layout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
    Above,
    Below,
}

/// A window of its own that holds panels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub layout: Layout,
    /// Top left corner of its content in points. Wayland does not tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[f32; 2]>,
    pub size: [f32; 2],
}

/// The place in the main window that a panel left, to put it back there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Home {
    pub panel: String,
    /// The tabs of its group in order, with itself.
    pub group: Vec<String>,
    /// The panels next to its group, and on which side of them it was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub beside: Vec<String>,
    pub side: Side,
    /// Its share of the row or column, compared with that neighbour.
    pub share: f32,
}

/// Far more than anyone arranges, but a damaged file could hold anything.
const DEEPEST: usize = 32;

impl Layout {
    /// Panels in one group. The first one shows.
    pub fn tabs<'a>(panels: impl IntoIterator<Item = &'a str>) -> Self {
        Self::Tabs {
            panels: panels.into_iter().map(str::to_owned).collect(),
            active: 0,
        }
    }

    pub fn row(parts: impl IntoIterator<Item = (f32, Self)>) -> Self {
        Self::Row(parts.into_iter().map(Part::from).collect())
    }

    pub fn column(parts: impl IntoIterator<Item = (f32, Self)>) -> Self {
        Self::Column(parts.into_iter().map(Part::from).collect())
    }

    /// All panels, in reading order.
    pub fn panels(&self) -> Vec<&str> {
        match self {
            Self::Tabs { panels, .. } => panels.iter().map(String::as_str).collect(),
            Self::Row(parts) | Self::Column(parts) => {
                parts.iter().flat_map(|part| part.layout.panels()).collect()
            }
        }
    }

    /// Keeps the panels `keep` agrees to, and leaves out groups that end up
    /// empty.
    pub(super) fn filtered(self, keep: &mut dyn FnMut(&str) -> bool, depth: usize) -> Option<Self> {
        if depth > DEEPEST {
            return None;
        }
        let parts = |parts: Vec<Part>, keep: &mut dyn FnMut(&str) -> bool| -> Vec<Part> {
            parts
                .into_iter()
                .filter_map(|part| {
                    let valid = part.share.is_finite() && part.share > 0.0;
                    Some(Part {
                        share: if valid { part.share } else { 1.0 },
                        layout: part.layout.filtered(keep, depth + 1)?,
                    })
                })
                .collect()
        };
        match self {
            Self::Tabs { panels, active } => {
                let showing = panels.get(active).cloned();
                let panels: Vec<_> = panels.into_iter().filter(|panel| keep(panel)).collect();
                let active = panels
                    .iter()
                    .position(|panel| Some(panel) == showing.as_ref())
                    .unwrap_or(0);
                (!panels.is_empty()).then_some(Self::Tabs { panels, active })
            }
            Self::Row(list) => Self::joined(parts(list, keep), Self::Row),
            Self::Column(list) => Self::joined(parts(list, keep), Self::Column),
        }
    }

    fn joined(mut parts: Vec<Part>, join: fn(Vec<Part>) -> Self) -> Option<Self> {
        match parts.len() {
            0 => None,
            1 => parts.pop().map(|part| part.layout),
            _ => Some(join(parts)),
        }
    }

    /// Puts `new` next to the group that holds `panel`.
    pub(super) fn split(&mut self, panel: &str, new: Self, side: Side) -> bool {
        if let Self::Tabs { panels, .. } = self {
            if !panels.iter().any(|p| p == panel) {
                return false;
            }
            let old = std::mem::replace(self, Self::Row(Vec::new()));
            let mut parts = vec![Part::from((1.0, old)), Part::from((1.0, new))];
            if matches!(side, Side::Left | Side::Above) {
                parts.reverse();
            }
            *self = match side {
                Side::Left | Side::Right => Self::Row(parts),
                Side::Above | Side::Below => Self::Column(parts),
            };
            return true;
        }
        let row = matches!(self, Self::Row(_));
        let (Self::Row(parts) | Self::Column(parts)) = self else {
            return false;
        };
        let Some(at) = parts
            .iter()
            .position(|part| part.layout.panels().contains(&panel))
        else {
            return false;
        };
        let along = row == matches!(side, Side::Left | Side::Right);
        if along && matches!(parts[at].layout, Self::Tabs { .. }) {
            // The two halve the space the group had.
            parts[at].share /= 2.0;
            let part = Part::from((parts[at].share, new));
            let after = matches!(side, Side::Right | Side::Below);
            parts.insert(at + usize::from(after), part);
            return true;
        }
        parts[at].layout.split(panel, new, side)
    }

    pub(super) fn groups(&self) -> Vec<&Vec<String>> {
        match self {
            Self::Tabs { panels, .. } => vec![panels],
            Self::Row(parts) | Self::Column(parts) => {
                parts.iter().flat_map(|part| part.layout.groups()).collect()
            }
        }
    }

    /// The tabs of the group with `panel`.
    pub(super) fn group(&self, panel: &str) -> Option<&Vec<String>> {
        match self {
            Self::Tabs { panels, .. } => panels.iter().any(|p| p == panel).then_some(panels),
            Self::Row(parts) | Self::Column(parts) => {
                parts.iter().find_map(|part| part.layout.group(panel))
            }
        }
    }

    /// Adds `new` as the showing tab of the group with `panel`.
    pub(super) fn join(&mut self, panel: &str, new: &str) -> bool {
        match self {
            Self::Tabs { panels, active } => {
                let found = panels.iter().any(|p| p == panel);
                if found {
                    panels.push(new.to_owned());
                    *active = panels.len() - 1;
                }
                found
            }
            Self::Row(parts) | Self::Column(parts) => {
                parts.iter_mut().any(|part| part.layout.join(panel, new))
            }
        }
    }

    fn holds_all(&self, wanted: &[&str]) -> bool {
        let panels = self.panels();
        wanted.iter().all(|panel| panels.contains(panel))
    }

    /// Puts `new` beside the smallest part that holds all of `anchor`, with
    /// `share` times the space that part has.
    fn insert_beside(&mut self, anchor: &[&str], new: Self, side: Side, share: f32) -> bool {
        if !self.holds_all(anchor) {
            return false;
        }
        let after = matches!(side, Side::Right | Side::Below);
        let sideways = matches!(side, Side::Left | Side::Right);
        let row = matches!(self, Self::Row(_));
        if let Self::Row(parts) | Self::Column(parts) = self
            && let Some(at) = parts.iter().position(|part| part.layout.holds_all(anchor))
        {
            let smaller = match &parts[at].layout {
                Self::Tabs { .. } => false,
                Self::Row(parts) | Self::Column(parts) => {
                    parts.iter().any(|part| part.layout.holds_all(anchor))
                }
            };
            if smaller || row != sideways {
                return parts[at].layout.insert_beside(anchor, new, side, share);
            }
            let part = Part::from((parts[at].share * share, new));
            parts.insert(at + usize::from(after), part);
            return true;
        }
        let old = std::mem::replace(self, Self::Row(Vec::new()));
        let mut parts = vec![Part::from((1.0, old)), Part::from((share, new))];
        if !after {
            parts.reverse();
        }
        *self = if sideways {
            Self::Row(parts)
        } else {
            Self::Column(parts)
        };
        true
    }

    /// Adds `new` to the group that holds others of `group`, in that order.
    fn join_in_order(&mut self, group: &[String], new: &str) -> bool {
        match self {
            Self::Tabs { panels, active } => {
                let place = |panel: &str| group.iter().position(|p| p == panel);
                if !panels.iter().any(|panel| place(panel).is_some()) {
                    return false;
                }
                let own = place(new);
                let at = panels
                    .iter()
                    .position(|panel| place(panel).is_some_and(|other| Some(other) > own))
                    .unwrap_or(panels.len());
                panels.insert(at, new.to_owned());
                *active = at;
                true
            }
            Self::Row(parts) | Self::Column(parts) => parts
                .iter_mut()
                .any(|part| part.layout.join_in_order(group, new)),
        }
    }

    /// Remembers where `panel` is.
    pub(super) fn home_of(&self, panel: &str) -> Option<Home> {
        let (Self::Row(parts) | Self::Column(parts)) = self else {
            // One group fills the window.
            return Some(Home {
                panel: panel.to_owned(),
                group: self.group(panel)?.clone(),
                beside: Vec::new(),
                side: Side::Right,
                share: 1.0,
            });
        };
        let at = parts
            .iter()
            .position(|part| part.layout.panels().contains(&panel))?;
        let Self::Tabs { panels: group, .. } = &parts[at].layout else {
            return parts[at].layout.home_of(panel);
        };
        let after = at > 0;
        let beside = parts.get(if after { at - 1 } else { at + 1 })?;
        Some(Home {
            panel: panel.to_owned(),
            group: group.clone(),
            beside: beside
                .layout
                .panels()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            side: match (self, after) {
                (Self::Row(_), true) => Side::Right,
                (Self::Row(_), false) => Side::Left,
                (_, true) => Side::Below,
                (_, false) => Side::Above,
            },
            share: parts[at].share / beside.share,
        })
    }

    /// Puts a panel back where it was, as far as its old neighbours are there.
    pub(super) fn put_home(&mut self, home: &Home) {
        let new = home.panel.as_str();
        if self.join_in_order(&home.group, new) {
            return;
        }
        let left: Vec<String> = {
            let here = self.panels();
            let left = home.beside.iter().filter(|p| here.contains(&p.as_str()));
            left.cloned().collect()
        };
        let left: Vec<&str> = left.iter().map(String::as_str).collect();
        let share = if home.share.is_finite() && home.share > 0.0 {
            home.share.clamp(0.05, 20.0)
        } else {
            1.0
        };
        if left.is_empty() || !self.insert_beside(&left, Self::tabs([new]), home.side, share) {
            let first = self.panels().first().map(|&panel| panel.to_owned());
            if let Some(first) = first {
                self.join(&first, new);
            }
        }
    }

    pub(super) fn build(&self, tiles: &mut Tiles<String>) -> TileId {
        match self {
            Self::Tabs { panels, active } => {
                let children: Vec<TileId> = panels
                    .iter()
                    .map(|panel| {
                        let id = tile_of(panel);
                        tiles.insert(id, Tile::Pane(panel.clone()));
                        id
                    })
                    .collect();
                let mut tabs = Tabs::new(children);
                tabs.active = tabs.children.get(*active).copied();
                tiles.insert_container(tabs)
            }
            Self::Row(parts) | Self::Column(parts) => {
                let children: Vec<TileId> =
                    parts.iter().map(|part| part.layout.build(tiles)).collect();
                let dir = if matches!(self, Self::Row(_)) {
                    LinearDir::Horizontal
                } else {
                    LinearDir::Vertical
                };
                let mut linear = Linear::new(dir, children.clone());
                for (id, part) in children.into_iter().zip(parts) {
                    linear.shares.set_share(id, part.share);
                }
                tiles.insert_container(linear)
            }
        }
    }

    pub(super) fn read(tiles: &Tiles<String>, id: TileId) -> Option<Self> {
        match tiles.get(id)? {
            Tile::Pane(panel) => Some(Self::tabs([panel.as_str()])),
            Tile::Container(Container::Tabs(tabs)) => {
                let mut panels = Vec::new();
                let mut active = 0;
                for &child in &tabs.children {
                    // `simplification_options` keeps everything but panels
                    // out of tabs.
                    if let Some(panel) = tiles.get_pane(&child) {
                        if tabs.active == Some(child) {
                            active = panels.len();
                        }
                        panels.push(panel.clone());
                    }
                }
                Some(Self::Tabs { panels, active })
            }
            Tile::Container(Container::Linear(linear)) => {
                let parts = linear
                    .children
                    .iter()
                    .filter_map(|&child| {
                        Some(Part {
                            share: linear.shares[child],
                            layout: Self::read(tiles, child)?,
                        })
                    })
                    .collect();
                Some(match linear.dir {
                    LinearDir::Horizontal => Self::Row(parts),
                    LinearDir::Vertical => Self::Column(parts),
                })
            }
            // Never made here, and nothing a person does makes one.
            Tile::Container(Container::Grid(_)) => None,
        }
    }
}

impl From<(f32, Layout)> for Part {
    fn from((share, layout): (f32, Layout)) -> Self {
        Self { share, layout }
    }
}

/// The same panel always gets the same tile, so the keyboard stays on it when
/// the arrangement changes.
pub(super) fn tile_of(panel: &str) -> TileId {
    let mut hasher = std::hash::DefaultHasher::new();
    panel.hash(&mut hasher);
    TileId((hasher.finish() >> 2) | (1 << 61))
}
