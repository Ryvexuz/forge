//! Menus and displays inside games.
//!
//! A game describes a screen as a tree of [`Node`]s and hands it to [`Ui::show`], as often as it
//! likes: what is still there keeps its place in lists, its focus and its typed text, and changes
//! of looks run smoothly. [`Ui::frame`] lets time pass and finds a place for everything,
//! [`Ui::input`] takes the pointer, keys and gamepad, and [`Ui::paint`] says what to draw.
//!
//! Lengths are in units of which a screen has 1080 from top to bottom, so a menu looks the same at
//! every resolution. See `docs/SCREENS.md`.

mod def;
mod file;
mod fonts;
mod layout;
mod make;
mod node;
mod paint;
mod ready;
mod screen;
mod style;
mod ui;
mod value;

pub use def::{FileUse, LookDef, MAX_DEPTH, MAX_PARTS, PartDef, PieceDef, ScreenDef};
pub use file::{DESCRIPTION, MAX_FILE_BYTES, SCREEN_FORMAT, SCREEN_VERSION};
pub use fonts::{Atlas, Fonts};
pub use make::{Part, Values, is_state, state_props};
pub use node::{Fit, Kind, Node, Span, State, When};
pub use paint::{Clip, Paint, Quad, Source};
pub use ready::READY_MADE;
pub use screen::Affine;
pub use style::{Align, Ease, Fill, Justify, Prop, Shadow, Size, Style, TextAlign, TextStyle};
pub use ui::{Change, Event, Go, Input, Key, Options, Seen, Shown, Ui};
pub use value::{Color, Value};
