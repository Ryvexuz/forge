//! The texts of a game in several languages.
//!
//! Each language has a file, a [`Table`] with a text for each key, and all of them are a [`Book`].
//! A [`Reader`] shows the texts of a book in one language: with plurals, numbers and dates in the
//! way of the language, and with the texts of a language nearby where one is missing.
//!
//! What goes around in a game, over the network and into saved games is not the finished text but a
//! [`live`] one, a piece of text that names the key and the values. It becomes words where it is
//! shown, so everybody reads their own language, and it follows when that changes.
//!
//! See `docs/WORDS.md`. Nothing here knows a game.

mod book;
mod check;
mod csv;
mod customs;
mod date;
mod gather;
mod language;
mod live;
mod message;
mod number;
mod plural;
mod po;
mod pseudo;
mod table;
mod texts;
mod written;

pub use book::{Book, Reader};
pub use check::{Problem, Trouble, check};
pub use csv::{read_csv, write_csv};
pub use customs::all_languages;
pub use gather::{How, Use, uses_in_code, uses_in_data};
pub use language::{Language, choose};
pub use live::{Value, is_live, live, live_message, readable, taken_apart, without_marks};
pub use message::Message;
pub use plural::{Form, form as chosen_form, forms, ordinal_forms};
pub use po::{read_po, write_po};
pub use pseudo::{PSEUDO_LONG, PSEUDO_RIGHT_TO_LEFT};
pub use table::{
    ENDING, Entry, FORMAT, MAX_FILE_BYTES, MAX_KEY, Received, Table, VERSION, check_key,
};
pub use texts::Texts;
pub use written::Words;
