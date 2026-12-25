//! Menus and displays inside games.
//!
//! A game describes a screen as a tree of [`Node`]s and hands it to [`Ui::show`], as often as it
//! likes: what is still there keeps its place in lists, its focus and its typed text, and changes
//! of looks run smoothly. [`Ui::frame`] lets time pass and finds a place for everything,
//! [`Ui::input`] takes the pointer, keys and gamepad, and [`Ui::paint`] says what to draw.
//!
//! Lengths are in units of which a screen has 1080 from top to bottom, so a menu looks the same at
//! every resolution. See `docs/SCREENS.md`.

mod fonts;
mod layout;
mod node;
mod paint;
mod screen;
mod style;
mod ui;
mod value;

pub use fonts::{Atlas, Fonts};
pub use node::{Fit, Kind, Node, Span, State, When};
pub use paint::{Clip, Paint, Quad, Source};
pub use screen::Affine;
pub use style::{Align, Ease, Fill, Justify, Prop, Shadow, Size, Style, TextAlign, TextStyle};
pub use ui::{Change, Event, Go, Input, Key, Options, Ui};
pub use value::{Color, Value};
