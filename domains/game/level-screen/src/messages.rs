//! What the running game and its scripts have to say, and what is wrong with the scripts before
//! anybody plays.

use std::borrow::Cow;

use game_script::LogLevel;
use script_screen::{Place, Scripts, Severity, is_error};
use studio_ui::controls::button::Button;
use studio_ui::controls::table::{Column, Table, TableSource, TableState};
use studio_ui::{Icon, PointerButton, Ui};

/// More are not kept, so that a script that writes in every step does not fill
/// the memory. The oldest go first.
const MOST: usize = 5000;

struct Message {
    level: LogLevel,
    text: String,
    times: u64,
}

/// Something wrong with a file.
struct Problem {
    level: LogLevel,
    text: String,
    path: String,
    at: Place,
}

#[derive(Default)]
pub struct Messages {
    list: Vec<Message>,
    /// They stay until they are repaired, and are above the messages.
    problems: Vec<Problem>,
    /// What [`Scripts`] knew when `problems` was made.
    seen: Option<u64>,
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

    /// Takes over what is wrong with the scripts. `false` if nothing has changed since the last
    /// call.
    pub fn follow(&mut self, scripts: &Scripts) -> bool {
        let now = scripts.revision();
        if self.seen.replace(now) == Some(now) {
            return false;
        }
        self.revision += 1;
        self.problems.clear();
        if let Some(problem) = scripts.failed() {
            self.problems.push(Problem {
                level: LogLevel::Warning,
                text: format!("Scripts are not checked: {problem}"),
                path: String::new(),
                at: Place::default(),
            });
        }
        for (path, problem) in scripts.settings_problems() {
            self.problems.push(Problem {
                level: LogLevel::Error,
                text: problem.to_owned(),
                path,
                at: Place::default(),
            });
        }
        for (path, problems) in scripts.problems() {
            // What is not used shows in the script itself.
            let told = problems
                .iter()
                .filter(|one| one.severity != Severity::Unused);
            self.problems.extend(told.map(|problem| Problem {
                level: match is_error(problem) {
                    true => LogLevel::Error,
                    false => LogLevel::Warning,
                },
                text: problem.text.clone(),
                path: path.clone(),
                at: problem.range.start,
            }));
        }
        self.problems
            .sort_by_key(|problem| problem.level != LogLevel::Error);
        true
    }

    /// How many errors the scripts have.
    pub fn mistakes(&self) -> usize {
        let errors = self.problems.iter();
        errors.filter(|one| one.level == LogLevel::Error).count()
    }

    /// Forgets what the game has said.
    pub fn clear(&mut self) {
        self.list.clear();
        self.errors.clear();
        self.revision += 1;
    }

    pub fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.errors)
    }

    /// Gives the place in a file that the person wants to go to.
    pub fn show(&mut self, ui: &mut Ui) -> Option<(String, Place)> {
        ui.horizontal(|ui| {
            let button = Button::new("Clear").icon(Icon::Trash);
            if ui.add_enabled(!self.list.is_empty(), button).clicked() {
                self.clear();
            }
        });
        let columns = [
            Column::new("Message", 480.0),
            Column::new("Place", 190.0),
            Column::number("Times", 56.0),
        ];
        let source = Rows {
            problems: &self.problems,
            list: &self.list,
            revision: self.revision,
        };
        let out = Table::new("Messages", &columns)
            .empty_text("Mistakes in scripts appear here, and messages of the game while it runs")
            .show(ui, &mut self.table, &source);
        let clicked = out.response.clicked_by(PointerButton::Primary);
        let row = out.hovered.filter(|_| clicked).or(out.activated)?;
        source.place(row).map(|(path, at)| (path.to_owned(), at))
    }
}

struct Rows<'a> {
    problems: &'a [Problem],
    list: &'a [Message],
    revision: u64,
}

impl Rows<'_> {
    /// The problem in a row, or else the message.
    fn row(&self, row: usize) -> Result<&Problem, &Message> {
        let problems = self.problems.len();
        self.problems
            .get(row)
            .ok_or_else(|| &self.list[row - problems])
    }

    fn place(&self, row: usize) -> Option<(&str, Place)> {
        match self.row(row) {
            Ok(problem) => (!problem.path.is_empty()).then_some((&problem.path, problem.at)),
            Err(message) => place_in(&message.text),
        }
    }
}

/// The first place in a script that a message of the game names, such as
/// `scripts/door.luau:12: …`.
fn place_in(text: &str) -> Option<(&str, Place)> {
    const ENDING: &str = ".luau";
    let end = text.find(ENDING)? + ENDING.len();
    let start = text[..end].rfind(|c: char| c.is_whitespace() || "`'\"(".contains(c));
    let path = &text[start.map_or(0, |at| at + 1)..end];
    let line = text[end..].strip_prefix(':').and_then(|rest| {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        rest[..digits].parse::<u32>().ok()
    });
    let line = line.map_or(0, |line| line.saturating_sub(1));
    Some((path, Place::new(line, 0)))
}

impl TableSource for Rows<'_> {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn row_count(&self) -> usize {
        self.problems.len() + self.list.len()
    }

    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        match (column, self.row(row)) {
            (0, Ok(problem)) => match problem.text.split_once('\n') {
                Some(_) => problem.text.replace('\n', " ").into(),
                None => problem.text.as_str().into(),
            },
            (0, Err(message)) => message.text.as_str().into(),
            (1, _) => match self.place(row) {
                Some((path, at)) if at.line > 0 || at.column > 0 => {
                    format!("{path}:{}", at.line + 1).into()
                }
                Some((path, _)) => path.into(),
                None => "".into(),
            },
            (_, Err(message)) if message.times > 1 => message.times.to_string().into(),
            _ => "".into(),
        }
    }

    fn icon(&self, row: usize) -> Option<Icon> {
        let level = match self.row(row) {
            Ok(problem) => problem.level,
            Err(message) => message.level,
        };
        Some(match level {
            LogLevel::Info => Icon::Info,
            LogLevel::Warning => Icon::Warning,
            LogLevel::Error => Icon::Error,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_of_the_game_say_where() {
        let place = |text| place_in(text).map(|(path, at)| (path.to_owned(), at.line));
        let at = |path: &str, line| Some((path.to_owned(), line));
        assert_eq!(
            place("scripts/door.luau:12: no"),
            at("scripts/door.luau", 11)
        );
        assert_eq!(
            place("in start (scripts/lib/a b.luau:3)"),
            at("b.luau", 2),
            "a space ends a path"
        );
        assert_eq!(
            place("scripts/door.luau #4: hello"),
            at("scripts/door.luau", 0)
        );
        assert_eq!(place("nothing here"), None);
    }
}
