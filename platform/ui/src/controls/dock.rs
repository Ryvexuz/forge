//! Panels in tabs and splits that people arrange themselves, in one window or
//! in several.
//!
//! A [`Dock`] knows its panels by name, such as `"viewport"`. What they are
//! called and what they show comes from [`DockContent`]. The arrangement is a
//! plain [`Layout`], which saves to readable JSON and comes back exactly.
//!
//! With the pointer: drag a tab to move it, drag it to an edge to split, drag it
//! out of the window to give it a window of its own, drag the line between two
//! panels to resize them, double click it to make them equal, click a tab with
//! the middle button to close it, or with the right one for a menu. A tab from
//! another window can be dragged back, or goes back to its old place with the
//! button in its tab bar. With the keyboard:
//!
//! | Key | |
//! |---|---|
//! | Ctrl+Tab, Ctrl+Shift+Tab | next and previous tab of this group |
//! | F6, Shift+F6 | next and previous group, in all windows |
//! | Ctrl+Alt+arrow | move the tab to a new group on that side, or join the one there |
//! | Ctrl+Alt+Enter | move the panel to a window of its own, or back |
//! | arrows on a tab | the tab next to it |
//! | Delete on a tab | close it |
//! | Shift+F10 on a tab | its menu |
//! | arrows on a line between panels | move it |
//!
//! On Wayland no program knows where its windows are. There the new window
//! appears where the desktop puts it, and a tab that is dragged onto another
//! window shows where it goes only after the drop.

use std::cell::Cell;
use std::collections::HashSet;

use egui::accesskit::Role;
use egui::style::ScrollAnimation;
use egui::{
    Context, CursorIcon, HighlightState, Id, Key, LayerId, Modifiers, Painter, Pos2, Rect,
    Response, Sense, Stroke, Ui, UiBuilder, Vec2, ViewportBuilder, ViewportCommand, ViewportId,
    Visuals, WidgetInfo, WidgetText, pos2, vec2,
};
use egui_tiles::{
    Behavior, Container, LinearDir, SimplificationOptions, TabState, Tabs, Tile, TileId, Tiles,
    UiResponse,
};
use serde::{Deserialize, Serialize};

use super::button::Button;
use super::menu::{MenuEntry, context_menu};
use super::{describe, elided, focus_ring, keep_keys, take_key, text_at};
use crate::theme::{Palette, body, size, small, space};
use crate::{Command, CommandSet, Edit, Icon, Shortcut};

mod layout;

use layout::{Home, tile_of};
pub use layout::{Layout, Part, Side, Window};

#[derive(Serialize, Deserialize)]
struct Saved {
    format: String,
    version: u32,
    layout: Option<Layout>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    windows: Vec<Window>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    homes: Vec<Home>,
}

const FORMAT: &str = "studio dock layout";
const VERSION: u32 = 1;

/// What the panels are called and show.
pub trait DockContent {
    fn title(&self, panel: &str) -> String;
    fn show(&mut self, ui: &mut Ui, panel: &str);

    fn icon(&self, _panel: &str) -> Option<Icon> {
        None
    }
    fn can_close(&self, _panel: &str) -> bool {
        true
    }
    /// Work that is not saved yet shows as a dot on the tab.
    fn is_modified(&self, _panel: &str) -> bool {
        false
    }
}

/// The panels of one window.
struct Place {
    tree: egui_tiles::Tree<String>,
    /// The active panel whose tab was scrolled into view.
    in_view: Option<String>,
    /// Where it was drawn last, in points of its window.
    area: Rect,
    layer: LayerId,
    /// How large the panels were that showed last, with their tab bar.
    sizes: Vec<(String, Vec2)>,
}

impl Place {
    fn new(id: Id) -> Self {
        Self {
            tree: egui_tiles::Tree::empty(id),
            in_view: None,
            area: Rect::NOTHING,
            layer: LayerId::background(),
            sizes: Vec::new(),
        }
    }

    fn layout(&self) -> Option<Layout> {
        Layout::read(&self.tree.tiles, self.tree.root?)
    }

    fn set(&mut self, layout: Option<Layout>) {
        let mut tiles = Tiles::default();
        self.tree.root = layout.map(|layout| layout.build(&mut tiles));
        self.tree.tiles = tiles;
        self.tree.simplify(&SIMPLIFY);
        // Its tab can be out of sight in the new place.
        self.in_view = None;
    }

    fn holds(&self, panel: &str) -> bool {
        self.tree.tiles.get(tile_of(panel)).is_some()
    }

    fn is_showing(&self, panel: &str) -> bool {
        self.tree.active_tiles().contains(&tile_of(panel))
    }

    /// The panels that are not behind another tab, in reading order.
    fn showing(&self) -> Vec<String> {
        let panels = self.layout();
        let panels = panels.iter().flat_map(Layout::panels);
        panels
            .filter(|panel| self.is_showing(panel))
            .map(str::to_owned)
            .collect()
    }

    fn activate(&mut self, panel: &str) {
        let id = tile_of(panel);
        self.tree.make_active(|tile, _| tile == id);
    }

    /// The tab that shows when this one leaves its group.
    fn next_tab(&self, panel: &str) -> Option<String> {
        let layout = self.layout()?;
        let group = layout.group(panel)?;
        let at = group.iter().position(|p| p == panel)?;
        let previous = at.checked_sub(1).map(|at| &group[at]);
        group.get(at + 1).or(previous).cloned()
    }

    fn remove(&mut self, panel: &str) {
        let neighbour = self.next_tab(panel).filter(|_| self.is_showing(panel));
        let layout = self
            .layout()
            .and_then(|layout| layout.filtered(&mut |p| p != panel, 0));
        self.set(layout);
        if let Some(neighbour) = neighbour {
            self.activate(&neighbour);
        }
    }

    /// The panel that shows on that side of this one.
    fn neighbour(&self, panel: &str, side: Side) -> Option<String> {
        let tiles = &self.tree.tiles;
        let from = tiles.rect(tile_of(panel))?;
        let showing = self.tree.active_tiles();
        let mut best: Option<(f32, &String)> = None;
        for id in showing {
            let (Some(other), Some(rect)) = (tiles.get_pane(&id), tiles.rect(id)) else {
                continue;
            };
            let (gap, overlap) = match side {
                Side::Left => (from.left() - rect.right(), overlap(from, rect, false)),
                Side::Right => (rect.left() - from.right(), overlap(from, rect, false)),
                Side::Above => (from.top() - rect.bottom(), overlap(from, rect, true)),
                Side::Below => (rect.top() - from.bottom(), overlap(from, rect, true)),
            };
            if other == panel || gap < -1.0 || overlap <= 0.0 {
                continue;
            }
            let score = gap - overlap / 10_000.0;
            if best.is_none_or(|(least, _)| score < least) {
                best = Some((score, other));
            }
        }
        best.map(|(_, other)| other.clone())
    }

    /// Moves the line behind child `index` of a row or column.
    fn move_line(&mut self, id: TileId, index: usize, points: f32) {
        let tiles = &mut self.tree.tiles;
        let Some(Container::Linear(linear)) = tiles.get_container(id) else {
            return;
        };
        let [first, second] = [index, index + 1].map(|i| linear.children.get(i).copied());
        let (Some(first), Some(second)) = (first, second) else {
            return;
        };
        let (Some(a), Some(b)) = (tiles.rect(first), tiles.rect(second)) else {
            return;
        };
        let (a, b) = match linear.dir {
            LinearDir::Horizontal => (a.width(), b.width()),
            LinearDir::Vertical => (a.height(), b.height()),
        };
        let points = points.clamp((SMALLEST - a).min(0.0), (b - SMALLEST).max(0.0));
        if let Some(Tile::Container(Container::Linear(linear))) = tiles.get_mut(id) {
            let shares = linear.shares[first] + linear.shares[second];
            let moved = points / (a + b).max(1.0) * shares;
            linear.shares[first] += moved;
            linear.shares[second] -= moved;
        }
    }

    /// Where a tab from another window goes when it is dropped at `pos`.
    fn zone(&self, pos: Pos2) -> Zone {
        let tiles = &self.tree.tiles;
        for panel in self.showing() {
            let Some(rect) = tiles.rect(tile_of(&panel)) else {
                continue;
            };
            let bar = rect.with_max_y(rect.top()).with_min_y(rect.top() - TAB_BAR);
            if bar.contains(pos) {
                let rect = rect.union(bar);
                return Zone {
                    rect,
                    next_to: Some((panel, None)),
                };
            }
            if !rect.contains(pos) {
                continue;
            }
            let (x, y) = (
                (pos.x - rect.left()) / rect.width(),
                (pos.y - rect.top()) / rect.height(),
            );
            let (middle, half) = (rect.center(), rect.size() / 2.0);
            let (depth, side, part) = [
                (x, Side::Left, rect.with_max_x(middle.x)),
                (1.0 - x, Side::Right, rect.with_min_x(middle.x)),
                (y, Side::Above, rect.with_max_y(middle.y)),
                (1.0 - y, Side::Below, rect.with_min_y(middle.y)),
            ]
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .expect("four sides");
            // No halves too small to use.
            let fits = match side {
                Side::Left | Side::Right => half.x >= SMALLEST,
                Side::Above | Side::Below => half.y >= SMALLEST,
            };
            return if depth < 0.3 && fits {
                Zone {
                    rect: part,
                    next_to: Some((panel, Some(side))),
                }
            } else {
                Zone {
                    rect,
                    next_to: Some((panel, None)),
                }
            };
        }
        // On a line between panels, or in a window without panels.
        Zone {
            rect: self.area,
            next_to: self.showing().into_iter().next().map(|panel| (panel, None)),
        }
    }
}

struct Zone {
    rect: Rect,
    /// A panel, and the side of it. Without a side it becomes a tab there.
    next_to: Option<(String, Option<Side>)>,
}

/// A window besides the main one.
struct Floating {
    /// Names the window as long as it is open.
    number: u64,
    place: Place,
    /// What it opened with. Later the person moves and resizes it.
    opened_at: Option<Pos2>,
    opened_size: Vec2,
    position: Option<Pos2>,
    size: Vec2,
}

impl Floating {
    fn viewport(&self, dock: Id) -> ViewportId {
        ViewportId::from_hash_of((dock, "window", self.number))
    }
}

/// A tab on its way to another place.
struct Drag {
    panel: String,
    from: usize,
    /// The panels that showed before it began. Resting on a tab shows that tab
    /// meanwhile, and the group the panel comes from shows another one.
    showing: Vec<String>,
    /// What shows in the old group once the panel is gone.
    next: Option<String>,
    /// Let go outside its window.
    dropped: bool,
}

/// The arrangement of panels, in the main window and further ones.
pub struct Dock {
    id: Id,
    main: Place,
    main_viewport: ViewportId,
    floating: Vec<Floating>,
    homes: Vec<Home>,
    last_number: u64,
    /// The panel the person works in.
    active: Option<String>,
    editing: bool,
    /// Brings the keyboard to this panel's tab in the next frame.
    focus: Option<String>,
    drag: Option<Drag>,
}

/// What happened in the dock in this frame.
pub struct DockOutput {
    /// Changes of the arrangement. Dragging a line is one change.
    pub edit: Edit,
    /// Panels the person closed.
    pub closed: Vec<String>,
    /// A window was moved or resized: worth saving, but no undo step.
    pub window_moved: bool,
}

/// What the panels in one window asked for during a frame.
#[derive(Default)]
struct Asked {
    now_active: Option<String>,
    close: Vec<String>,
    float: Option<String>,
    put_back: Vec<String>,
}

impl Dock {
    pub fn new(name: &str, layout: Layout) -> Self {
        let id = Id::unique(("dock", name));
        let mut dock = Self {
            id,
            main: Place::new(id),
            main_viewport: ViewportId::ROOT,
            floating: Vec::new(),
            homes: Vec::new(),
            last_number: 0,
            active: None,
            editing: false,
            focus: None,
            drag: None,
        };
        dock.set_layout(layout);
        dock
    }

    /// The arrangement in the main window. `None` when no panel is there.
    pub fn layout(&self) -> Option<Layout> {
        self.main.layout()
    }

    /// The other windows with panels.
    pub fn windows(&self) -> Vec<Window> {
        let windows = self.floating.iter();
        windows
            .filter_map(|floating| {
                Some(Window {
                    layout: floating.place.layout()?,
                    position: floating.position.map(|pos| [pos.x, pos.y]),
                    size: floating.size.into(),
                })
            })
            .collect()
    }

    /// Replaces the arrangement, and closes other windows. A panel that is
    /// named twice shows once.
    pub fn set_layout(&mut self, layout: Layout) {
        self.set(Some(layout), Vec::new(), Vec::new(), &|_| true);
    }

    fn set(
        &mut self,
        layout: Option<Layout>,
        windows: Vec<Window>,
        homes: Vec<Home>,
        known: &dyn Fn(&str) -> bool,
    ) {
        let mut seen = HashSet::new();
        let mut keep = |panel: &str| known(panel) && seen.insert(panel.to_owned());
        self.main
            .set(layout.and_then(|layout| layout.filtered(&mut keep, 0)));
        let mut old = std::mem::take(&mut self.floating);
        for window in windows {
            let Some(layout) = window.layout.filtered(&mut keep, 0) else {
                continue;
            };
            // Undo must not close a window and open the same one again.
            let same = old.iter().position(|floating| {
                let panels = layout.panels();
                panels.iter().any(|panel| floating.place.holds(panel))
            });
            let mut floating = match same {
                Some(at) => old.remove(at),
                None => {
                    let [x, y] = window.size;
                    let sound =
                        |v: f32, least: f32| if v.is_finite() { v.max(least) } else { least };
                    let size = vec2(sound(x, LEAST_WINDOW.x), sound(y, LEAST_WINDOW.y));
                    let position = window
                        .position
                        .filter(|pos| pos.iter().all(|v| v.is_finite()));
                    self.new_window(position.map(Pos2::from), size)
                }
            };
            floating.place.set(Some(layout));
            self.floating.push(floating);
        }
        self.homes = homes
            .into_iter()
            .filter(|home| self.floating.iter().any(|f| f.place.holds(&home.panel)))
            .collect();
        self.drag = None;
    }

    fn new_window(&mut self, position: Option<Pos2>, size: Vec2) -> Floating {
        self.last_number += 1;
        let number = self.last_number;
        Floating {
            number,
            place: Place::new(self.id.with(("window", number))),
            opened_at: position,
            opened_size: size,
            position,
            size,
        }
    }

    /// The arrangement of all windows as JSON text.
    pub fn save(&self) -> String {
        let saved = Saved {
            format: FORMAT.to_owned(),
            version: VERSION,
            layout: self.layout(),
            windows: self.windows(),
            homes: self.homes.clone(),
        };
        serde_json::to_string_pretty(&saved).expect("names and numbers can always be written")
    }

    /// Brings back a saved arrangement. Panels `known` does not agree to are
    /// left out, such as those of an extension that is gone. If the text can
    /// not be read, everything stays as it is.
    pub fn restore(&mut self, text: &str, known: impl Fn(&str) -> bool) -> Result<(), String> {
        let saved: Saved =
            serde_json::from_str(text).map_err(|e| format!("The layout can not be read: {e}"))?;
        if saved.format != FORMAT {
            return Err("This is not a layout.".to_owned());
        }
        if saved.version != VERSION {
            return Err(format!(
                "The layout is from another version of Studio ({}).",
                saved.version
            ));
        }
        self.set(saved.layout, saved.windows, saved.homes, &known);
        Ok(())
    }

    /// The main window is place 0.
    fn place(&self, at: usize) -> &Place {
        match at.checked_sub(1) {
            None => &self.main,
            Some(at) => &self.floating[at].place,
        }
    }

    fn place_mut(&mut self, at: usize) -> &mut Place {
        match at.checked_sub(1) {
            None => &mut self.main,
            Some(at) => &mut self.floating[at].place,
        }
    }

    fn places(&self) -> std::ops::RangeInclusive<usize> {
        0..=self.floating.len()
    }

    fn place_of(&self, panel: &str) -> Option<usize> {
        self.places().find(|&at| self.place(at).holds(panel))
    }

    pub fn is_open(&self, panel: &str) -> bool {
        self.place_of(panel).is_some()
    }

    /// Whether the panel shows, and is not behind another tab.
    pub fn is_showing(&self, panel: &str) -> bool {
        self.place_of(panel)
            .is_some_and(|at| self.place(at).is_showing(panel))
    }

    /// Whether the panel is in a window besides the main one.
    pub fn is_floating(&self, panel: &str) -> bool {
        self.place_of(panel).is_some_and(|at| at > 0)
    }

    /// The panel the person last clicked or typed in.
    pub fn active_panel(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// Shows a panel and puts the keyboard on its tab. A closed one opens as a
    /// tab next to the active panel.
    pub fn open(&mut self, panel: &str) {
        if !self.is_open(panel) {
            let next_to = self
                .active
                .clone()
                .filter(|active| self.is_open(active))
                .or_else(|| {
                    let layout = self.layout()?;
                    layout.panels().first().map(|&panel| panel.to_owned())
                });
            let at = next_to.as_ref().and_then(|next_to| self.place_of(next_to));
            let place = self.place_mut(at.unwrap_or(0));
            let layout = match (place.layout(), next_to) {
                (Some(mut layout), Some(next_to)) => {
                    layout.join(&next_to, panel);
                    layout
                }
                _ => Layout::tabs([panel]),
            };
            place.set(Some(layout));
        }
        self.activate(panel);
        self.focus = Some(panel.to_owned());
    }

    fn activate(&mut self, panel: &str) {
        if let Some(at) = self.place_of(panel) {
            self.place_mut(at).activate(panel);
        }
        self.active = Some(panel.to_owned());
    }

    pub fn close(&mut self, panel: &str) {
        let Some(at) = self.place_of(panel) else {
            return;
        };
        let next = self.place(at).next_tab(panel);
        let was_showing = self.place(at).is_showing(panel);
        self.take(panel);
        if self.active.as_deref() == Some(panel) {
            self.active = None;
        }
        if was_showing && next.is_some() {
            self.active = next;
        }
    }

    /// Takes a panel out of its window. A window without panels closes.
    fn take(&mut self, panel: &str) {
        if let Some(at) = self.place_of(panel) {
            self.place_mut(at).remove(panel);
        }
        self.floating
            .retain(|floating| floating.place.tree.root.is_some());
        self.homes.retain(|home| home.panel != panel);
        // It counts on the windows that were open.
        self.drag = None;
    }

    /// Moves a panel to a window of its own.
    pub fn float(&mut self, panel: &str) {
        self.tear_off(panel, None);
    }

    /// Where a panel belongs in the main window.
    fn home(&self, panel: &str, at: usize) -> Option<Home> {
        if at > 0 {
            return self.homes.iter().find(|h| h.panel == panel).cloned();
        }
        let mut home = self.main.layout()?.home_of(panel)?;
        // Others of its group can be away already. They know the whole order.
        let whole = self.homes.iter().map(|other| &other.group);
        let whole = whole.filter(|group| group.iter().any(|p| p == panel));
        if let Some(group) = whole.max_by_key(|group| group.len())
            && group.len() > home.group.len()
        {
            home.group.clone_from(group);
        }
        Some(home)
    }

    fn tear_off(&mut self, panel: &str, position: Option<Pos2>) {
        let Some(at) = self.place_of(panel) else {
            return;
        };
        let layout = self.place(at).layout();
        if at > 0 && layout.as_ref().is_some_and(|l| l.panels().len() == 1) {
            return; // it has one
        }
        let home = self.home(panel, at);
        // As large as it was. Behind another tab it has no size of its own.
        let group = layout.as_ref().and_then(|layout| layout.group(panel));
        let sizes = &self.place(at).sizes;
        let size = sizes
            .iter()
            .find(|(shown, _)| group.is_some_and(|group| group.contains(shown)))
            .map_or(vec2(480.0, 360.0), |&(_, size)| size);
        self.take(panel);
        self.homes.extend(home);
        let mut floating = self.new_window(position, size.max(LEAST_WINDOW));
        floating.place.set(Some(Layout::tabs([panel])));
        self.floating.push(floating);
        self.active = Some(panel.to_owned());
        self.focus = Some(panel.to_owned());
    }

    /// Moves a panel from its own window back to where it was in the main one.
    pub fn put_back(&mut self, panel: &str) {
        if !self.is_floating(panel) {
            return;
        }
        let home = self.homes.iter().find(|h| h.panel == panel).cloned();
        self.take(panel);
        let layout = match (self.main.layout(), home) {
            (None, _) => Layout::tabs([panel]),
            (Some(mut layout), Some(home)) => {
                layout.put_home(&home);
                layout
            }
            (Some(mut layout), None) => {
                let first = layout.panels()[0].to_owned();
                layout.join(&first, panel);
                layout
            }
        };
        self.main.set(Some(layout));
        self.activate(panel);
        self.focus = Some(panel.to_owned());
    }

    /// Moves a panel to one side: into the group that is there, or, when it
    /// shares its group with others, into a new one.
    pub fn move_panel(&mut self, panel: &str, side: Side) {
        let Some(at) = self.place_of(panel) else {
            return;
        };
        let place = self.place_mut(at);
        let Some(layout) = place.layout() else {
            return;
        };
        let Some(group) = layout.group(panel).cloned() else {
            return;
        };
        let keep_others = |layout: Layout| layout.filtered(&mut |p| p != panel, 0);
        let moved = if let Some(stays) = group.iter().find(|p| *p != panel) {
            keep_others(layout).map(|mut layout| {
                layout.split(stays, Layout::tabs([panel]), side);
                layout
            })
        } else if let Some(next) = place.neighbour(panel, side) {
            keep_others(layout).map(|mut layout| {
                layout.join(&next, panel);
                layout
            })
        } else {
            return;
        };
        let neighbour = place.next_tab(panel).filter(|_| place.is_showing(panel));
        place.set(moved);
        if let Some(neighbour) = neighbour {
            place.activate(&neighbour);
        }
        self.activate(panel);
        self.focus = Some(panel.to_owned());
    }

    /// Everything that makes an undo step.
    fn arrangement(&self) -> Vec<Option<Layout>> {
        self.places().map(|at| self.place(at).layout()).collect()
    }

    /// Shows the panels in all the space there is, and the other windows.
    pub fn show(&mut self, ui: &mut Ui, content: &mut dyn DockContent) -> DockOutput {
        let before = self.arrangement();
        let ctx = ui.ctx().clone();
        self.main_viewport = ctx.viewport_id();
        let mut asked = Asked::default();
        self.show_place(0, ui, content, &mut asked);
        let mut window_moved = false;
        let mut closed = Vec::new();
        let mut at = 1;
        while at <= self.floating.len() {
            let number = self.floating[at - 1].number;
            let (moved, close) = self.show_window(at, &ctx, content, &mut asked);
            window_moved |= moved;
            if close {
                self.close_window(at, content, &mut closed);
            }
            // The window can be gone by now.
            if self
                .floating
                .get(at - 1)
                .is_some_and(|f| f.number == number)
            {
                at += 1;
            }
        }
        self.finish_drag(&ctx);

        if asked.now_active.is_some() {
            self.active = asked.now_active;
        }
        for panel in &asked.close {
            let next = self.active.as_deref() == Some(panel);
            self.close(panel);
            if next {
                self.focus = self.active.clone();
            }
        }
        closed.extend(asked.close);
        if let Some(panel) = asked.float {
            self.float(&panel);
        }
        for panel in &asked.put_back {
            self.put_back(panel);
        }

        let mut edit = Edit::NONE;
        // While a tab is dragged the arrangement stays as it was.
        if self.arrangement() != before {
            edit.live = true;
            edit.began = !self.editing;
            self.editing = true;
            ctx.request_repaint();
        }
        if self.editing && self.drag.is_none() && !self.any_button_down(&ctx) {
            edit.committed = true;
            self.editing = false;
        }
        DockOutput {
            edit,
            closed,
            window_moved,
        }
    }

    /// Shows one of the other windows. Returns whether the person moved it and
    /// whether they closed it.
    fn show_window(
        &mut self,
        at: usize,
        ctx: &Context,
        content: &mut dyn DockContent,
        asked: &mut Asked,
    ) -> (bool, bool) {
        let floating = &self.floating[at - 1];
        let titles: Vec<String> = floating
            .place
            .showing()
            .iter()
            .map(|panel| content.title(panel))
            .collect();
        let mut builder = ViewportBuilder::default()
            .with_title(titles.join(", "))
            .with_inner_size(floating.opened_size)
            .with_min_inner_size(LEAST_WINDOW);
        if let Some(position) = floating.opened_at {
            builder = builder.with_position(position);
        }
        let viewport = floating.viewport(self.id);
        ctx.show_viewport_immediate(viewport, builder, |ui, class| {
            self.show_place(at, ui, content, asked);
            if class == egui::ViewportClass::EmbeddedWindow {
                return (false, false);
            }
            let (inner, close) = ui.input(|input| {
                let viewport = input.viewport();
                (viewport.inner_rect, viewport.close_requested())
            });
            let size = ui.ctx().content_rect().size();
            let floating = &mut self.floating[at - 1];
            let position = inner.map(|rect| rect.min);
            let moved = floating.size != size || floating.position != position;
            floating.size = size;
            floating.position = position;
            (moved, close)
        })
    }

    /// The person closed a window: its panels close, too. What can not be
    /// closed goes back to the main window.
    fn close_window(&mut self, at: usize, content: &dyn DockContent, closed: &mut Vec<String>) {
        let layout = self.floating[at - 1].place.layout();
        for panel in layout.iter().flat_map(Layout::panels) {
            if content.can_close(panel) {
                self.close(panel);
                closed.push(panel.to_owned());
            } else {
                self.put_back(panel);
            }
        }
    }

    fn show_place(
        &mut self,
        at: usize,
        ui: &mut Ui,
        content: &mut dyn DockContent,
        asked: &mut Asked,
    ) {
        let ctx = ui.ctx().clone();
        let embedded = ctx.embed_viewports();
        // Windows inside the main one share its keyboard.
        if at == 0 || !embedded {
            self.keyboard(&ctx, at);
        }
        let place = self.place_mut(at);
        place.area = ui.available_rect_before_wrap();
        place.layer = ui.layer_id();
        if let Some(panel) = &self.focus
            && self.place(at).holds(panel)
        {
            let tab = tile_of(panel).egui_id(self.place(at).tree.id());
            ui.memory_mut(|memory| memory.request_focus(tab));
            if !embedded && !ui.input(|input| input.focused) {
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            }
            // A window inside the main one is only measured in its first
            // frame. Nothing in it can have the keyboard yet.
            if !ui.is_sizing_pass() {
                self.focus = None;
            }
        }
        self.follow_drag(at, &ctx);

        let carried = self.drag.as_ref().filter(|drag| drag.from == at);
        let away = carried.is_some() && self.is_away(at, &ctx);
        let away = away.then(|| self.window_under_pointer(&ctx, at).is_some());
        let released = carried.is_some() && ui.input(|input| input.pointer.any_released());
        // Another window's tab is over this one.
        let guest = self.drag.as_ref().is_some_and(|drag| drag.from != at)
            && self
                .drag
                .as_ref()
                .and_then(|drag| self.window_under_pointer(&ctx, drag.from))
                .is_some_and(|(under, _)| under == at);

        let active = self.active.clone();
        let tab_ids = self.id;
        let place = self.place_mut(at);
        let before = place.layout();
        let lines = place
            .tree
            .tiles
            .iter()
            .filter_map(|(&id, tile)| match tile {
                Tile::Container(Container::Linear(linear)) => Some((id, linear.children.clone())),
                _ => None,
            })
            .collect();
        let reveal =
            active != place.in_view && active.as_deref().is_some_and(|panel| place.holds(panel));
        let mut inside = Inside {
            content,
            dock_id: tab_ids,
            tree_id: place.tree.id(),
            root: place.tree.root,
            active: active.clone(),
            asked,
            go: None,
            before: before.clone(),
            lines,
            moved_line: Cell::new(None),
            reveal,
            revealed: false,
            floating: at > 0,
            away,
        };
        if place.tree.root.is_none() {
            let p = Palette::of(ui);
            let rect = place.area;
            let text = "No panels here. Open one from the View menu.";
            let galley = elided(ui.painter(), text, body(), p.text_weak, rect.width() - 24.0);
            let x = rect.center().x - galley.size().x / 2.0;
            text_at(ui.painter(), x, rect.center().y, galley);
        }
        place.tree.ui(&mut inside, ui);
        let tiles = &place.tree.tiles;
        place.sizes = tiles
            .iter()
            .filter_map(|(&id, _)| {
                let size = tiles.rect(id)?.size() + vec2(0.0, TAB_BAR);
                Some((tiles.get_pane(&id)?.clone(), size))
            })
            .collect();

        let Inside {
            go,
            moved_line,
            revealed,
            ..
        } = inside;
        if revealed {
            place.in_view = active;
        }
        if let Some((id, index, points)) = moved_line.get() {
            place.move_line(id, index, points);
        }
        if guest && let Some(pos) = ctx.pointer_latest_pos() {
            paint_target(ui.painter(), Palette::of(ui), place.zone(pos).rect);
        }
        if let Some(panel) = go {
            self.activate(&panel);
            self.focus = Some(panel);
        }
        if released {
            if away.is_some() {
                // The tiles take a tab from anywhere; it was not meant here.
                self.place_mut(at).set(before);
                if let Some(drag) = &mut self.drag {
                    drag.dropped = true;
                }
            } else if let Some(drag) = self.drag.take() {
                self.settle_tabs(&drag, true);
            }
        }
    }

    /// Notices when a tab is picked up, and when Escape puts it down again.
    fn follow_drag(&mut self, at: usize, ctx: &Context) {
        let place = self.place(at);
        let dragged = place.tree.dragged_id(ctx);
        let dragged = dragged.and_then(|tile| place.tree.tiles.get_pane(&tile));
        match (&self.drag, dragged) {
            (None, Some(panel)) => {
                self.drag = Some(Drag {
                    panel: panel.clone(),
                    from: at,
                    showing: self
                        .places()
                        .flat_map(|at| self.place(at).showing())
                        .collect(),
                    next: place.next_tab(panel),
                    dropped: false,
                });
            }
            (Some(drag), None) if drag.from == at => {
                if let Some(drag) = self.drag.take() {
                    self.settle_tabs(&drag, false);
                }
            }
            _ => {}
        }
    }

    /// Every group shows what it showed before a drag; only the group that got
    /// the tab shows that.
    fn settle_tabs(&mut self, drag: &Drag, arrived: bool) {
        for at in self.places() {
            let layout = self.place(at).layout();
            for group in layout.iter().flat_map(Layout::groups) {
                let has = |panel: &&String| group.contains(panel);
                let show = arrived
                    .then_some(&drag.panel)
                    .filter(has)
                    .or_else(|| drag.showing.iter().find(has))
                    .or_else(|| drag.next.as_ref().filter(has));
                if let Some(show) = show {
                    self.place_mut(at).activate(show);
                }
            }
        }
        if arrived {
            if let Some(at) = self.place_of(&drag.panel) {
                self.place_mut(at).in_view = None;
            }
            self.active = Some(drag.panel.clone());
        }
    }

    fn viewport(&self, at: usize) -> ViewportId {
        match at.checked_sub(1) {
            None => self.main_viewport,
            Some(at) => self.floating[at].viewport(self.id),
        }
    }

    /// Whether the pointer has left the window it dragged a tab from.
    fn is_away(&self, at: usize, ctx: &Context) -> bool {
        // The last known place: letting go outside a window ends there.
        let Some(pos) = ctx.pointer_interact_pos() else {
            return false;
        };
        if !ctx.embed_viewports() {
            return !ctx.content_rect().contains(pos);
        }
        let own = self.place(at).layer;
        if at > 0 {
            let area = ctx.memory(|memory| memory.area_rect(own.id));
            return !area.is_some_and(|area| area.contains(pos));
        }
        !ctx.content_rect().contains(pos) || self.window_under_pointer(ctx, at).is_some()
    }

    /// Another window with panels that is under the pointer, and where.
    fn window_under_pointer(&self, ctx: &Context, from: usize) -> Option<(usize, Pos2)> {
        let others = self.places().rev().filter(|&at| at != from);
        if ctx.embed_viewports() {
            let pos = ctx.pointer_interact_pos()?;
            let top = ctx.layer_id_at(pos);
            return others
                .filter(|&at| {
                    self.place(at).area.contains(pos)
                        && (top == Some(self.place(at).layer) || at == 0 && top.is_none())
                })
                .map(|at| (at, pos))
                .next();
        }
        others
            .filter_map(|at| {
                let pos = ctx.input_for(self.viewport(at), |input| input.pointer.latest_pos())?;
                self.place(at).area.contains(pos).then_some((at, pos))
            })
            .next()
    }

    /// Puts a tab that was dropped outside its window where it belongs.
    fn finish_drag(&mut self, ctx: &Context) {
        let Some(drag) = self.drag.take_if(|drag| drag.dropped) else {
            return;
        };
        let panel = drag.panel.as_str();
        if let Some((at, pos)) = self.window_under_pointer(ctx, drag.from) {
            let zone = self.place(at).zone(pos);
            let target = at.checked_sub(1).map(|at| self.floating[at].number);
            let home = self.home(panel, drag.from);
            // Its old window can close, so the others change places.
            self.take(panel);
            let place = match target {
                None => &mut self.main,
                Some(number) => {
                    self.homes.extend(home);
                    let window = self.floating.iter_mut().find(|f| f.number == number);
                    &mut window.expect("only the old window closes").place
                }
            };
            let layout = match (place.layout(), zone.next_to) {
                (Some(mut layout), Some((next_to, side))) => {
                    match side {
                        Some(side) => layout.split(&next_to, Layout::tabs([panel]), side),
                        None => layout.join(&next_to, panel),
                    };
                    layout
                }
                _ => Layout::tabs([panel]),
            };
            place.set(Some(layout));
        } else {
            // The new window comes under the pointer, as if held by the tab.
            let from = self.viewport(drag.from);
            let position = ctx.input_for(from, |input| {
                let window = input.raw.viewports.get(&from)?.inner_rect?;
                let pos = input.pointer.interact_pos()?;
                Some(window.min + pos.to_vec2() - vec2(40.0, TAB_BAR / 2.0))
            });
            let alone = self
                .place(drag.from)
                .layout()
                .is_some_and(|layout| layout.panels().len() == 1);
            if drag.from > 0 && alone {
                if let Some(position) = position.filter(|_| !ctx.embed_viewports()) {
                    ctx.send_viewport_cmd_to(from, ViewportCommand::OuterPosition(position));
                }
            } else {
                self.tear_off(panel, position);
            }
        }
        self.settle_tabs(&drag, true);
    }

    fn any_button_down(&self, ctx: &Context) -> bool {
        if ctx.embed_viewports() {
            return ctx.input(|input| input.pointer.any_down());
        }
        self.places()
            .any(|at| ctx.input_for(self.viewport(at), |input| input.pointer.any_down()))
    }

    fn keyboard(&mut self, ctx: &Context, at: usize) {
        let ctrl_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let ctrl_alt = Modifiers::COMMAND | Modifiers::ALT;
        let step = take_key(ctx, Modifiers::COMMAND, Key::Tab) as i64
            - take_key(ctx, ctrl_shift, Key::Tab) as i64;
        let group_step = take_key(ctx, Modifiers::NONE, Key::F6) as i64
            - take_key(ctx, Modifiers::SHIFT, Key::F6) as i64;
        let here = |panel: &String| ctx.embed_viewports() || self.place(at).holds(panel);
        let active = self
            .active
            .clone()
            .filter(|panel| self.is_open(panel) && here(panel))
            .or_else(|| self.place(at).showing().into_iter().next());
        let Some(active) = active else {
            return;
        };
        if step != 0
            && let Some(layout) = self
                .place_of(&active)
                .and_then(|at| self.place(at).layout())
            && let Some(group) = layout.group(&active)
            && let Some(at) = group.iter().position(|panel| *panel == active)
        {
            let next = (at as i64 + step).rem_euclid(group.len() as i64) as usize;
            let next = group[next].clone();
            self.activate(&next);
            self.focus = Some(next);
        }
        if group_step != 0 {
            let showing: Vec<String> = self
                .places()
                .flat_map(|at| self.place(at).showing())
                .collect();
            if let Some(at) = showing.iter().position(|panel| *panel == active) {
                let next = (at as i64 + group_step).rem_euclid(showing.len() as i64) as usize;
                self.active = Some(showing[next].clone());
                self.focus = Some(showing[next].clone());
            }
        }
        for (key, side) in [
            (Key::ArrowLeft, Side::Left),
            (Key::ArrowRight, Side::Right),
            (Key::ArrowUp, Side::Above),
            (Key::ArrowDown, Side::Below),
        ] {
            if take_key(ctx, ctrl_alt, key) > 0 {
                self.move_panel(&active, side);
            }
        }
        if take_key(ctx, FLOAT_KEY.modifiers, FLOAT_KEY.key) > 0 {
            if self.is_floating(&active) {
                self.put_back(&active);
            } else {
                self.float(&active);
            }
        }
    }
}

const FLOAT_KEY: Shortcut = Shortcut::new(Modifiers::COMMAND.plus(Modifiers::ALT), Key::Enter);
const FLOAT: &str = "dock_float";
const PUT_BACK: &str = "dock_put_back";
const CLOSE: &str = "dock_close";

/// The menu of a tab.
fn tab_menu(response: &Response, floating: bool, closable: bool) -> Option<&'static str> {
    let ctx = &response.ctx;
    let open = egui::Popup::is_id_open(ctx, egui::Popup::default_response_id(response));
    if !open && !response.secondary_clicked() && !response.has_focus() {
        return None;
    }
    let (id, title) = if floating {
        (PUT_BACK, "Put Back into the Main Window")
    } else {
        (FLOAT, "Move to a New Window")
    };
    let mut commands = CommandSet::new([
        Command::new(id, "Panels", title)
            .icon(Icon::Dock)
            .shortcut(FLOAT_KEY),
        Command::new(CLOSE, "Panels", "Close Panel")
            .icon(Icon::Close)
            .shortcut(Shortcut::plain(Key::Delete))
            .enabled(closable),
    ]);
    let entries = [
        MenuEntry::Command(id),
        MenuEntry::Separator,
        MenuEntry::Command(CLOSE),
    ];
    context_menu(response, &mut commands, &entries)
}

/// Shows where a tab goes when it is let go.
fn paint_target(painter: &Painter, p: &Palette, rect: Rect) {
    painter.rect(
        rect,
        1.0,
        p.accent.gamma_multiply(0.25),
        Stroke::new(2.0, p.accent),
        egui::StrokeKind::Inside,
    );
}

fn overlap(a: Rect, b: Rect, horizontal: bool) -> f32 {
    if horizontal {
        a.right().min(b.right()) - a.left().max(b.left())
    } else {
        a.bottom().min(b.bottom()) - a.top().max(b.top())
    }
}

/// No panel gets smaller than this.
const SMALLEST: f32 = 64.0;
/// Every panel sits in a group with a tab bar, and nothing else does.
const SIMPLIFY: SimplificationOptions = SimplificationOptions {
    prune_empty_tabs: true,
    prune_empty_containers: true,
    prune_single_child_tabs: true,
    prune_single_child_containers: true,
    all_panes_must_have_tabs: true,
    join_nested_linear_containers: true,
    flatten_tabs_in_tabs: true,
};
/// The smallest window for panels.
const LEAST_WINDOW: Vec2 = vec2(240.0, 160.0);
const TAB_BAR: f32 = 26.0;
const GAP: f32 = 4.0;

struct Inside<'a> {
    content: &'a mut dyn DockContent,
    dock_id: Id,
    tree_id: Id,
    root: Option<TileId>,
    active: Option<String>,
    asked: &'a mut Asked,
    /// The tab the arrow keys went to.
    go: Option<String>,
    /// The arrangement at the start of the frame.
    before: Option<Layout>,
    /// Rows and columns, to know which line is which.
    lines: Vec<(TileId, Vec<TileId>)>,
    moved_line: Cell<Option<(TileId, usize, f32)>>,
    /// The active tab has to come into view, and whether it did.
    reveal: bool,
    revealed: bool,
    /// Not in the main window.
    floating: bool,
    /// A tab is dragged outside this window. `true` if another one is there.
    away: Option<bool>,
}

impl Behavior<String> for Inside<'_> {
    fn pane_ui(&mut self, ui: &mut Ui, _: TileId, panel: &mut String) -> UiResponse {
        let p = Palette::of(ui);
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, p.panel);
        // The panel keeps its state wherever it moves.
        let mut child = ui.new_child(
            UiBuilder::new()
                .scope_id(self.dock_id.with(("panel", panel.as_str())))
                .max_rect(rect)
                .accessibility_role(Role::TabPanel)
                .accessibility_label(self.content.title(panel)),
        );
        child.shrink_clip_rect(rect);
        describe(child.ctx(), child.scope_id(), rect, |_| {});
        self.content.show(&mut child, panel);

        let pressed = ui.input(|input| input.pointer.any_pressed());
        if pressed && ui.rect_contains_pointer(rect) {
            self.asked.now_active = Some(panel.clone());
        }
        UiResponse::None
    }

    fn tab_title_for_pane(&mut self, panel: &String) -> WidgetText {
        self.content.title(panel).into()
    }

    fn is_tab_closable(&self, tiles: &Tiles<String>, id: TileId) -> bool {
        tiles
            .get_pane(&id)
            .is_some_and(|panel| self.content.can_close(panel))
    }

    fn tab_ui(
        &mut self,
        tiles: &mut Tiles<String>,
        ui: &mut Ui,
        id: Id,
        tile: TileId,
        state: &TabState,
    ) -> Response {
        let p = Palette::of(ui);
        let Some(panel) = tiles.get_pane(&tile).cloned() else {
            return ui.allocate_response(vec2(0.0, 0.0), Sense::hover());
        };
        let title = self.content.title(&panel);
        let icon = self.content.icon(&panel);
        let galley = elided(ui.painter(), title.as_str(), body(), p.text, 220.0);
        let icon_width = icon.map_or(0.0, |_| size::ICON + space::S);
        // For the button to close it, or the dot of work that is not saved.
        let modified = self.content.is_modified(&panel);
        let close = if state.closable || modified {
            18.0
        } else {
            0.0
        };
        let width = (10.0 + icon_width + galley.size().x.ceil() + 6.0 + close + 4.0).max(48.0);
        let (_, rect) = ui.allocate_space(vec2(width, ui.available_height()));

        let focused = ui.memory(|memory| memory.has_focus(id));
        if focused {
            let ctx = ui.ctx();
            let step = take_key(ctx, Modifiers::NONE, Key::ArrowRight) as i64
                - take_key(ctx, Modifiers::NONE, Key::ArrowLeft) as i64;
            if step != 0
                && let Some(group) = self.before.as_ref().and_then(|l| l.group(&panel))
                && let Some(at) = group.iter().position(|p| *p == panel)
            {
                let next = (at as i64 + step).rem_euclid(group.len() as i64) as usize;
                self.go = Some(group[next].clone());
            }
            if state.closable && take_key(ctx, Modifiers::NONE, Key::Delete) > 0 {
                self.asked.now_active = Some(panel.clone());
                self.active = Some(panel.clone());
                self.asked.close.push(panel.clone());
            }
        }
        let response = ui.interact(rect, id, Sense::click_and_drag());
        if focused {
            keep_keys(ui, id, true, false, false);
        }
        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::labeled(Role::Tab, enabled, title.as_str()));
        ui.ctx()
            .accesskit_node_builder(id, |node| node.set_selected(state.active));
        if state.active && self.reveal && self.active.as_ref() == Some(&panel) {
            // A tab bar can be too narrow for all its tabs.
            ui.scroll_to_rect_animation(rect, None, ScrollAnimation::none());
            self.revealed = true;
        }
        if response.clicked() || response.drag_started() {
            self.asked.now_active = Some(panel.clone());
        }
        if modified {
            ui.ctx()
                .accesskit_node_builder(id, |node| node.set_description("Not saved"));
        }

        let close_rect = Rect::from_center_size(
            pos2(rect.right() - 13.0, rect.center().y),
            egui::Vec2::splat(16.0),
        );
        // Only the pointer needs this button; the keyboard has Delete.
        let close_button = state.closable.then(|| {
            let response = ui.interact(close_rect, id.with("close"), Sense::CLICK);
            response.widget_info(|| {
                WidgetInfo::labeled(Role::Button, enabled, format!("Close {title}"))
            });
            response
        });
        let close_hovered = close_button.as_ref().is_some_and(Response::hovered);
        if close_button.as_ref().is_some_and(Response::clicked)
            || state.closable && response.middle_clicked()
        {
            self.asked.close.push(panel.clone());
        }

        if ui.is_rect_visible(rect) && !state.is_being_dragged {
            let hovered = response.hovered() || close_hovered;
            let working = self.active.as_deref() == Some(panel.as_str());
            let painter = ui.painter();
            if state.active {
                painter.rect_filled(rect, 0.0, p.panel);
                let line = if working { p.accent } else { p.control_border };
                painter.rect_filled(rect.with_max_y(rect.top() + 2.0), 0.0, line);
            } else if hovered {
                painter.rect_filled(rect, 0.0, p.button_hover);
            }
            let ink = if state.active || hovered {
                p.text
            } else {
                p.text_weak
            };
            let mut x = rect.left() + 10.0;
            if let Some(icon) = icon {
                let at = Rect::from_min_size(
                    pos2(x, rect.center().y - size::ICON / 2.0),
                    egui::Vec2::splat(size::ICON),
                );
                icon.paint(painter, at, ink);
                x += size::ICON + space::S;
            }
            let galley = elided(painter, title.as_str(), body(), ink, 220.0);
            text_at(painter, x, rect.center().y, galley);
            if close_hovered {
                painter.rect_filled(close_rect, 3.0, p.button_pressed);
            }
            if modified && !hovered {
                painter.circle_filled(close_rect.center(), 3.0, ink);
            } else if state.closable && (state.active || hovered) {
                Icon::Close.paint(painter, close_rect.shrink(2.0), ink);
            }
            if focused {
                focus_ring(ui, rect);
            }
        }
        match tab_menu(&response, self.floating, state.closable) {
            Some(FLOAT) => self.asked.float = Some(panel),
            Some(PUT_BACK) => self.asked.put_back.push(panel),
            Some(CLOSE) => self.asked.close.push(panel),
            _ => {}
        }
        response
    }

    fn top_bar_right_ui(
        &mut self,
        tiles: &Tiles<String>,
        ui: &mut Ui,
        _: TileId,
        tabs: &Tabs,
        _: &mut f32,
    ) {
        if !self.floating {
            return;
        }
        ui.add_space(2.0);
        let button = Button::icon_only(Icon::Dock, "Put back into the main window").size(22.0);
        if ui.add(button).clicked() {
            let panels = tabs.children.iter().filter_map(|id| tiles.get_pane(id));
            self.asked.put_back.extend(panels.cloned());
        }
    }

    fn drag_ui(&mut self, tiles: &Tiles<String>, ui: &mut Ui, tile: TileId) {
        let p = Palette::of(ui);
        let title = tiles
            .get_pane(&tile)
            .map_or_else(|| "Panels".to_owned(), |panel| self.content.title(panel));
        egui::Frame::new()
            .fill(p.panel)
            .stroke(Stroke::new(1.0, p.accent))
            .corner_radius(crate::theme::RADIUS)
            .inner_margin(egui::Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.label(title);
                if self.away == Some(false) && !self.floating {
                    ui.label(
                        egui::RichText::new("Let go for a window of its own")
                            .font(small())
                            .color(p.text_weak),
                    );
                }
            });
    }

    /// Only tabs. The tiles would make the empty part of a bar draggable too,
    /// but as a stop for Tab without a name. [`Self::tab_bar_left_ui`] does it.
    fn is_tile_draggable(&self, tiles: &Tiles<String>, id: TileId) -> bool {
        tiles.get_pane(&id).is_some()
    }

    /// Moves a whole group by the empty part of its bar. This comes before the
    /// tabs, so they stay on top.
    fn tab_bar_left_ui(&mut self, _: &Tiles<String>, ui: &mut Ui, id: TileId, _: &Tabs) {
        if self.root == Some(id) {
            return;
        }
        let bar = self.tree_id.with((id, "bar"));
        // With clicks, so that a press alone is not a drag yet.
        let response = ui
            .interact(ui.max_rect(), bar, Sense::CLICK | Sense::DRAG)
            .on_hover_cursor(CursorIcon::Grab);
        if response.drag_started() {
            ui.set_dragged_id(id.egui_id(self.tree_id));
        }
    }

    fn tab_hover_cursor_icon(&self) -> CursorIcon {
        CursorIcon::Default
    }

    fn tab_bar_height(&self, _: &egui::Style) -> f32 {
        TAB_BAR
    }

    fn tab_bar_color(&self, visuals: &Visuals) -> egui::Color32 {
        Palette::of_visuals(visuals).bar
    }

    fn gap_width(&self, _: &egui::Style) -> f32 {
        GAP
    }

    fn min_size(&self) -> f32 {
        SMALLEST
    }

    fn cycle_tabs_with_keyboard(&self) -> bool {
        false // only works under the pointer; see `Dock::keyboard`
    }

    fn simplification_options(&self) -> SimplificationOptions {
        SIMPLIFY
    }

    /// Called for every line between two panels, which is the only place where
    /// they can get a name and listen to the keyboard.
    fn resize_stroke(&self, ui: &Ui, line: Id, state: HighlightState) -> Stroke {
        let p = Palette::of(ui);
        let found = self.lines.iter().find_map(|(id, children)| {
            (0..children.len().saturating_sub(1))
                .find(|index| ui.scope_id().with((*id, "resize", *index)) == line)
                .map(|index| (*id, index))
        });
        let focused = ui.memory(|memory| memory.has_focus(line));
        if let Some((id, index)) = found {
            let area = ui.ctx().read_response(line).map(|line| line.rect);
            describe(ui.ctx(), line, area.unwrap_or(ui.max_rect()), |node| {
                node.set_role(Role::Splitter);
                node.set_label("Resize panels");
            });
            if focused {
                keep_keys(ui, line, true, true, false);
                let ctx = ui.ctx();
                let count = |key| take_key(ctx, Modifiers::NONE, key) as f32;
                let points = 8.0
                    * (count(Key::ArrowRight) + count(Key::ArrowDown)
                        - count(Key::ArrowLeft)
                        - count(Key::ArrowUp));
                if points != 0.0 {
                    self.moved_line.set(Some((id, index, points)));
                }
            }
        }
        if focused {
            return Stroke::new(GAP, p.focus);
        }
        match state {
            HighlightState::Idle => Stroke::new(GAP, p.window),
            HighlightState::Hovered | HighlightState::Active => Stroke::new(GAP, p.accent),
        }
    }

    fn paint_drag_preview(&self, visuals: &Visuals, painter: &Painter, _: Option<Rect>, to: Rect) {
        // Outside, the tiles would show the place next to the pointer.
        if self.away.is_none() {
            paint_target(painter, Palette::of_visuals(visuals), to);
        }
    }
}
