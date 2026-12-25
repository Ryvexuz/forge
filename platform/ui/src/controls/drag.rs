//! Dragging things from a list onto another control or into a 3D view.
//!
//! The things are whatever the application likes: a list says that a drag
//! began, and the application answers with its own values.
//!
//! ```no_run
//! # use studio_ui::controls::drag;
//! # use studio_ui::Icon;
//! # #[derive(Clone)] struct Asset(u64);
//! # fn show(ui: &mut studio_ui::Ui, list: studio_ui::egui::Response, rows: Option<Vec<usize>>,
//! #         view: studio_ui::egui::Response, place: impl Fn(&Asset, studio_ui::Pos2)) {
//! // At the list:
//! if let Some(rows) = rows {
//!     let assets: Vec<Asset> = rows.iter().map(|&row| Asset(row as u64)).collect();
//!     drag::carry(ui, &list, assets, "3 assets", Some(Icon::Mesh));
//! }
//! // At the 3D view:
//! if let Some(over) = drag::over(ui, &view, |carried| carried.items::<Asset>().is_some()) {
//!     // Show what would happen at `over.pos`, or do it if `over.dropped`.
//!     for asset in over.carried.items::<Asset>().unwrap_or_default() {
//!         place(asset, over.pos);
//!     }
//! }
//! # }
//! ```
//!
//! It works across windows. With the keyboard, Ctrl+Shift+D in a list picks the
//! selected things up, Tab goes to where they belong and Enter puts them there.
//! Escape gives up.
//!
//! [`files_over`] does the same for files from a file manager.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{
    Context, CursorIcon, Id, Key, LayerId, Modifiers, Order, Plugin, Pos2, Rect, Response, Stroke,
    StrokeKind, Ui, ViewportId, pos2, vec2,
};

use super::{elided, take_key, text_at};
use crate::Icon;
use crate::theme::{Palette, RADIUS, body, size, space};

/// What is being dragged.
#[derive(Clone)]
pub struct Carried {
    items: Arc<dyn Any + Send + Sync>,
    /// Shown at the pointer.
    pub label: String,
    pub icon: Option<Icon>,
    /// The control it comes from.
    pub from: Id,
}

impl std::fmt::Debug for Carried {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Carried")
            .field("label", &self.label)
            .field("from", &self.from)
            .finish_non_exhaustive()
    }
}

impl Carried {
    /// The things, if they are of this type.
    pub fn items<T: 'static>(&self) -> Option<&[T]> {
        self.items.downcast_ref::<Vec<T>>().map(Vec::as_slice)
    }
}

/// Something is held over a control that takes it.
#[derive(Clone, Debug)]
pub struct Over {
    pub carried: Carried,
    /// The pointer, or the middle of the control when the keyboard is used.
    pub pos: Pos2,
    /// It was let go here, in this frame.
    pub dropped: bool,
}

#[derive(Default)]
pub(crate) struct Dragging {
    carried: Option<Carried>,
    /// Picked up with the keyboard.
    keyboard: bool,
    /// The window it comes from.
    window: ViewportId,
    /// The button was let go. The windows after this one still have to see it.
    over: bool,
    /// Something took it.
    taken: bool,
    /// The cursor of what would take it, in this frame and in the last one.
    accepted: Option<CursorIcon>,
    was_accepted: Option<CursorIcon>,
    /// Enter was pressed in this window.
    enter: Option<ViewportId>,
}

impl Dragging {
    fn stop(&mut self) {
        *self = Self::default();
    }
}

impl Plugin for Dragging {
    fn debug_name(&self) -> &'static str {
        "Dragging"
    }

    fn on_begin_pass(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let window = ctx.viewport_id();
        if window == ViewportId::ROOT {
            let window_is_gone = !ctx.input(|input| input.raw.viewports.contains_key(&self.window));
            if self.over || self.carried.is_some() && window_is_gone {
                self.stop();
            }
            self.was_accepted = self.accepted.take();
        }
        let Some(carried) = &self.carried else {
            return;
        };
        let escape = ctx.input(|input| input.key_pressed(Key::Escape));
        if self.keyboard {
            let from = carried.from;
            if take_key(&ctx, Modifiers::NONE, Key::Enter) > 0 {
                self.enter = Some(window);
            }
            if escape {
                take_key(&ctx, Modifiers::NONE, Key::Escape);
                ctx.memory_mut(|memory| memory.request_focus(from));
                self.stop();
            } else if ctx.input(|input| input.pointer.any_pressed()) {
                self.stop();
            }
        } else if escape {
            // The list it comes from has to see the key as well.
            self.stop();
        }
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        let window = ui.ctx().viewport_id();
        if self.enter == Some(window) {
            self.enter = None;
        }
        let Some(carried) = &self.carried else {
            return;
        };
        if self.over {
            return;
        }
        let pos = if self.keyboard {
            let focused = ui.memory(egui::Memory::focused);
            focused
                .and_then(|id| ui.ctx().read_response(id))
                .map(|response| response.rect.left_top() + vec2(4.0, 4.0))
        } else {
            let (inside, down) = ui.input(|input| {
                let inside = input.pointer.latest_pos();
                (inside, input.pointer.any_down())
            });
            // Another window never had the button down, so there it says nothing.
            self.over = window == self.window && !down;
            let cursor = self.accepted.or(self.was_accepted);
            ui.set_cursor_icon(cursor.unwrap_or(CursorIcon::NoDrop));
            inside.map(|pos| pos + vec2(14.0, 10.0))
        };
        if let Some(pos) = pos
            && ui.ctx().content_rect().contains(pos)
            && !self.over
        {
            label(ui, &carried.label, carried.icon, pos);
        }
    }
}

/// The name of what is dragged, next to the pointer.
fn label(ui: &Ui, text: &str, icon: Option<Icon>, pos: Pos2) {
    let p = Palette::of(ui);
    let painter = ui
        .ctx()
        .layer_painter(LayerId::new(Order::Tooltip, Id::unique("what is dragged")));
    let text = elided(&painter, text, body(), p.text, 240.0);
    let space_for_icon = if icon.is_some() {
        size::ICON + space::S
    } else {
        0.0
    };
    let wanted = vec2(
        text.size().x + space_for_icon + 2.0 * space::M,
        size::CONTROL,
    );
    let window = ui.ctx().content_rect();
    let pos = pos2(
        pos.x.min(window.right() - wanted.x).max(window.left()),
        pos.y.min(window.bottom() - wanted.y).max(window.top()),
    );
    let rect = Rect::from_min_size(pos, wanted);
    painter.rect_filled(rect, RADIUS, p.panel);
    let line = Stroke::new(1.0, p.accent);
    painter.rect_stroke(rect, RADIUS, line, StrokeKind::Inside);
    let left = rect.left() + space::M;
    if let Some(icon) = icon {
        let at = pos2(left, rect.center().y - size::ICON / 2.0);
        let at = Rect::from_min_size(at, egui::Vec2::splat(size::ICON));
        icon.paint(&painter, at, p.text_weak);
    }
    text_at(&painter, left + space_for_icon, rect.center().y, text);
}

/// Starts carrying things. Call it when a list says that a drag began, with
/// that list's response.
pub fn carry<T: Send + Sync + 'static>(
    ui: &Ui,
    from: &Response,
    items: Vec<T>,
    label: impl Into<String>,
    icon: Option<Icon>,
) {
    if items.is_empty() {
        return;
    }
    let keyboard = !ui.input(|input| input.pointer.any_down());
    let dragging = ui.ctx().plugin::<Dragging>();
    *dragging.lock() = Dragging {
        carried: Some(Carried {
            items: Arc::new(items),
            label: label.into(),
            icon,
            from: from.id,
        }),
        keyboard,
        window: ui.ctx().viewport_id(),
        ..Dragging::default()
    };
    ui.request_repaint();
}

/// What is being dragged at the moment.
pub fn carried(ctx: &Context) -> Option<Carried> {
    let dragging = ctx.plugin::<Dragging>();
    let dragging = dragging.lock();
    dragging.carried.clone().filter(|_| !dragging.taken)
}

/// Whether something is held over this control that it takes. `accepts` decides
/// from what it is.
///
/// Draws a frame around the control. Drawn over a 3D view, the frame needs the
/// `ui` the view was added to.
pub fn over(ui: &Ui, response: &Response, accepts: impl FnOnce(&Carried) -> bool) -> Option<Over> {
    let over = quietly_over(ui, response, accepts)?;
    if !over.dropped {
        ui.painter().rect_stroke(
            response.rect,
            RADIUS,
            Stroke::new(2.0, Palette::of(ui).accent),
            StrokeKind::Inside,
        );
    }
    Some(over)
}

/// [`over`] for controls that show the place themselves.
pub(crate) fn quietly_over(
    ui: &Ui,
    response: &Response,
    accepts: impl FnOnce(&Carried) -> bool,
) -> Option<Over> {
    let ctx = ui.ctx();
    let carried = carried(ctx)?;
    if !ui.is_enabled() {
        return None;
    }
    let dragging = ctx.plugin::<Dragging>();
    let (keyboard, enter) = {
        let dragging = dragging.lock();
        (dragging.keyboard, dragging.enter == Some(ctx.viewport_id()))
    };
    let (pos, dropped) = if keyboard {
        if !response.has_focus() {
            return None;
        }
        (response.rect.center(), enter)
    } else {
        if !response.contains_pointer() {
            return None;
        }
        ui.input(|input| {
            let pos = input.pointer.interact_pos()?;
            Some((pos, input.pointer.primary_released()))
        })?
    };
    if !accepts(&carried) {
        return None;
    }
    if keyboard && !dropped {
        let text = format!("Press Enter to drop {} here", carried.label);
        ctx.accesskit_node_builder(response.id, |node| node.set_description(text));
    }
    let mut dragging = dragging.lock();
    dragging.accepted = Some(CursorIcon::Copy);
    if dropped {
        dragging.taken = true;
        dragging.over = true;
        ui.request_repaint();
    }
    Some(Over {
        carried,
        pos,
        dropped,
    })
}

/// Tells that the control the drag comes from would take the things itself.
/// Returns whether anything is carried.
pub(crate) fn stays_inside(ctx: &Context, would_take: bool) -> bool {
    let dragging = ctx.plugin::<Dragging>();
    let mut dragging = dragging.lock();
    if would_take && dragging.carried.is_some() {
        dragging.accepted = Some(CursorIcon::Grabbing);
    }
    dragging.carried.is_some()
}

/// Whether the person asks to pick the selected things up with the keyboard.
pub(crate) fn picks_up(ctx: &Context) -> bool {
    take_key(ctx, Modifiers::COMMAND | Modifiers::SHIFT, Key::D) > 0
}

/// Where the pointer holds things, or `None` if the keyboard does.
pub(crate) fn pointer(ui: &Ui) -> Option<Pos2> {
    let keyboard = ui.ctx().plugin::<Dragging>().lock().keyboard;
    ui.input(|input| input.pointer.interact_pos())
        .filter(|_| !keyboard)
}

/// Files from a file manager over a control, or dropped on it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilesOver {
    /// Where the pointer is.
    pub pos: Pos2,
    /// Which files they are. Empty while the system does not tell: Linux says
    /// so only when they are dropped.
    pub names: Vec<PathBuf>,
    /// The files that were dropped in this frame. Several files can arrive over
    /// several frames.
    pub dropped: Vec<PathBuf>,
}

/// Whether files are held over this control. `accepts` decides from the name;
/// files the system does not name yet count as fitting.
///
/// Draws a frame around the control and says what would arrive.
pub fn files_over(
    ui: &Ui,
    response: &Response,
    accepts: impl Fn(&Path) -> bool,
) -> Option<FilesOver> {
    if !ui.is_enabled() || !response.contains_pointer() {
        return None;
    }
    let (pos, hovering, mut names, mut dropped) = ui.input(|input| {
        let named = |path: Option<&PathBuf>| path.cloned();
        let hovered = &input.raw.hovered_files;
        let names: Vec<_> = hovered
            .iter()
            .filter_map(|f| named(f.path.as_ref()))
            .collect();
        let dropped = &input.raw.dropped_files;
        let dropped: Vec<_> = dropped.iter().map(|file| file.path().to_owned()).collect();
        let pos = input
            .pointer
            .interact_pos()
            .unwrap_or(response.rect.center());
        (pos, !hovered.is_empty(), names, dropped)
    });
    let unknown = names.is_empty();
    names.retain(|name| accepts(name));
    dropped.retain(|name| accepts(name));
    if dropped.is_empty() && (!hovering || names.is_empty() && !unknown) {
        return None;
    }
    if dropped.is_empty() {
        let p = Palette::of(ui);
        let line = Stroke::new(2.0, p.accent);
        ui.painter()
            .rect_stroke(response.rect, RADIUS, line, StrokeKind::Inside);
        let text = match &names[..] {
            [] => "Drop the files here".to_owned(),
            [one] => one
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            several => format!("{} files", several.len()),
        };
        label(ui, &text, Some(Icon::File), pos + vec2(14.0, 10.0));
        ui.ctx()
            .accesskit_node_builder(response.id, |node| node.set_description(text));
    }
    Some(FilesOver {
        pos,
        names,
        dropped,
    })
}
