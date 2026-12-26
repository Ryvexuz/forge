//! The lines at which the scripts of a project stop, by the text that is in their files. That is what
//! a game runs. An editor with changes that are not saved moves them to where the lines are now.

use std::collections::BTreeMap;

pub use game_script::debug::Breakpoint;

#[derive(Default)]
pub struct Stops {
    files: BTreeMap<String, Vec<Breakpoint>>,
    revision: u64,
}

impl Stops {
    /// The breakpoints in a script, in the order of its lines.
    pub fn of(&self, path: &str) -> &[Breakpoint] {
        self.files.get(path).map_or(&[], Vec::as_slice)
    }

    pub fn set(&mut self, path: &str, mut list: Vec<Breakpoint>) {
        list.sort_by_key(|one| one.line);
        list.dedup_by_key(|one| one.line);
        if self.of(path) == list {
            return;
        }
        self.revision += 1;
        if list.is_empty() {
            self.files.remove(path);
        } else {
            self.files.insert(path.to_owned(), list);
        }
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.revision += 1;
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &[Breakpoint])> {
        let files = self.files.iter();
        files.map(|(path, list)| (path.as_str(), list.as_slice()))
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Changes with them.
    pub fn revision(&self) -> u64 {
        self.revision
    }
}

/// Where a script of the game stands still, for the editor that shows it.
pub struct Standing {
    pub path: String,
    /// Counted from 1, in the text that the game has.
    pub line: u32,
    /// Another number for every stop.
    pub stop: u64,
    /// An expression that somebody points at, and what it is worth once that is known.
    value: Option<(String, Option<Option<String>>)>,
}

impl Standing {
    pub fn new(path: String, line: u32, stop: u64) -> Self {
        Self {
            path,
            line,
            stop,
            value: None,
        }
    }

    /// An editor wants to know what an expression is worth.
    pub(crate) fn point_at(&mut self, text: &str) {
        if self.value.as_ref().is_none_or(|(known, _)| known != text) {
            self.value = Some((text.to_owned(), None));
        }
    }

    /// What somebody has to find out.
    pub fn wanted(&self) -> Option<&str> {
        let (text, known) = self.value.as_ref()?;
        known.is_none().then_some(text)
    }

    /// The answer to that. Nothing, if it is not worth anything here.
    pub fn answer(&mut self, worth: Option<String>) {
        if let Some((_, known)) = &mut self.value {
            *known = Some(worth);
        }
    }

    /// What an expression is worth, if that is known.
    pub(crate) fn worth(&self, text: &str) -> Option<&str> {
        let (known, worth) = self.value.as_ref()?;
        worth.as_ref()?.as_deref().filter(|_| known == text)
    }
}

/// The number that a line of one text has in another one, or `None` for a line that is in the part
/// that is different. Both count from 0.
pub fn carry(from: &str, to: &str, line: usize) -> Option<usize> {
    if from == to {
        return Some(line);
    }
    let (from, to): (Vec<&str>, Vec<&str>) = (from.split('\n').collect(), to.split('\n').collect());
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    if line < same {
        return Some(line);
    }
    let most = from.len().min(to.len()) - same;
    let backwards = from.iter().rev().zip(to.iter().rev());
    let below = backwards.take(most).take_while(|(a, b)| a == b).count();
    (line < from.len() && line + below >= from.len()).then(|| line + to.len() - from.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_keep_their_place_around_what_changed() {
        let (old, new) = ("a\nb\nc\nd", "a\nx\ny\nc\nd");
        assert_eq!(carry(old, new, 0), Some(0));
        assert_eq!(carry(old, new, 1), None);
        assert_eq!(carry(old, new, 2), Some(3));
        assert_eq!(carry(old, new, 3), Some(4));
        assert_eq!(carry(new, old, 4), Some(3));
        assert_eq!(carry(new, old, 2), None);
        assert_eq!(carry(old, old, 2), Some(2));
        // Equal lines on both sides count once.
        assert_eq!(carry("a\na", "a\na\na", 1), Some(1));
        assert_eq!(carry("a", "a\nb", 7), None);
    }

    #[test]
    fn there_is_one_in_a_line() {
        let mut stops = Stops::default();
        let at = |line| Breakpoint {
            line,
            condition: None,
        };
        stops.set("a.luau", vec![at(5), at(2), at(5)]);
        assert_eq!(stops.of("a.luau"), [at(2), at(5)]);
        let before = stops.revision();
        stops.set("a.luau", vec![at(2), at(5)]);
        assert_eq!(stops.revision(), before);
        stops.set("a.luau", Vec::new());
        assert!(stops.is_empty() && stops.revision() > before);
    }
}
