//! What the running game and its scripts have to say.

use std::borrow::Cow;

use game_script::LogLevel;
use studio_ui::controls::button::Button;
use studio_ui::controls::table::{Column, Table, TableSource, TableState};
use studio_ui::{Icon, Ui};

/// More are not kept, so that a script that writes in every step does not fill
/// the memory. The oldest go first.
const MOST: usize = 5000;

struct Message {
    level: LogLevel,
    text: String,
    times: u64,
}

#[derive(Default)]
pub struct Messages {
    list: Vec<Message>,
    revision: u64,
    table: TableState,
    /// Errors since the last call of [`Self::take_errors`].
    errors: Vec<String>,
}

impl Messages {
    pub fn add(&mut self, level: LogLevel, text: String) {
        self.revision += 1;
        if level == LogLevel::Error {
            self.errors.push(text.clone());
        }
        // The same thing again only counts. Several can take turns.
        let recent = self.list.len().saturating_sub(16);
        let same = |old: &&mut Message| old.level == level && old.text == text;
        if let Some(old) = self.list[recent..].iter_mut().rev().find(same) {
            old.times += 1;
            return;
        }
        if self.list.len() == MOST {
            self.list.remove(0);
        }
        self.list.push(Message {
            level,
            text,
            times: 1,
        });
    }

    pub fn clear(&mut self) {
        self.list.clear();
        self.errors.clear();
        self.revision += 1;
    }

    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    pub fn show(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let button = Button::new("Clear").icon(Icon::Trash);
            if ui.add_enabled(!self.list.is_empty(), button).clicked() {
                self.clear();
            }
        });
        let columns = [Column::new("Message", 420.0), Column::number("Times", 56.0)];
        let source = Rows(&self.list, self.revision);
        let _ = Table::new("Messages", &columns)
            .empty_text("Messages of the game appear here while it runs")
            .show(ui, &mut self.table, &source);
    }
}

struct Rows<'a>(&'a [Message], u64);

impl TableSource for Rows<'_> {
    fn revision(&self) -> u64 {
        self.1
    }

    fn row_count(&self) -> usize {
        self.0.len()
    }

    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        let message = &self.0[row];
        match column {
            0 => message.text.as_str().into(),
            _ if message.times == 1 => "".into(),
            _ => message.times.to_string().into(),
        }
    }

    fn icon(&self, row: usize) -> Option<Icon> {
        Some(match self.0[row].level {
            LogLevel::Info => Icon::Info,
            LogLevel::Warning => Icon::Warning,
            LogLevel::Error => Icon::Error,
        })
    }
}
