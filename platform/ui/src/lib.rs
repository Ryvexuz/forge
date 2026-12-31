//! Studio's shared interface layer.
//!
//! Everything Studio draws outside its 3D views is built from this crate: one
//! [`theme`], one set of [`fonts`] and [`icons`], one way from window events
//! into controls ([`input`]), one way from controls to pixels ([`output`]) and
//! the shared [`controls`] themselves. Studio code needs only this crate; the
//! parts of egui it may use are re-exported here.
//!
//! Every control that changes a value reports an [`Edit`], which says when a
//! change begins, while it is live and when it is committed. That is what makes
//! one slider drag one undo step. See [`edit`].

pub mod access;
pub mod app;
pub mod commands;
pub mod controls;
pub mod document;
pub mod edit;
mod focus;
pub mod fonts;
pub mod gpu_output;
pub mod gpu_screens;
pub mod harness;
pub mod icons;
pub mod input;
pub mod kept;
pub mod lines;
pub mod loading;
pub mod memory;
pub mod output;
pub mod picture;
mod popups;
pub mod software;
pub mod software_screens;
pub mod stamps;
pub mod theme;
pub mod units;

pub use commands::{Command, CommandSet, Shortcut};
pub use edit::{Edit, Step, UndoRecorder};
pub use icons::Icon;
pub use theme::{Palette, Theme};

pub use egui;
pub use egui::accesskit;
pub use egui::{
    Align, Align2, CentralPanel, Color32, Context, CursorIcon, FontId, Frame, Id, Key, Layout,
    Margin, Modifiers, Panel, PointerButton, Pos2, Rect, Response, RichText, ScrollArea, Sense,
    Shape, Stroke, TextStyle, TextureHandle, TextureId, Ui, Vec2, WidgetText, pos2, vec2,
};
pub use egui_tiles;

/// Whether the person works in a window of the application. What only moves to be looked at can
/// stand still until then.
pub fn in_use(ctx: &Context) -> bool {
    ctx.input(|input| {
        let mut windows = input.raw.viewports.values();
        input.focused || windows.any(|window| window.focused == Some(true))
    })
}

/// Prepares a context for Studio: the fonts and both themes. Call once, before
/// the first frame. [`app::Runner`] and [`harness::Harness`] do it themselves.
pub fn install(ctx: &Context, theme: Theme) {
    fonts::install(ctx);
    theme::install(ctx);
    focus::install(ctx);
    ctx.add_plugin(controls::drag::Dragging::default());
    ctx.add_plugin(popups::AtOnce);
    theme.apply(ctx);
}
