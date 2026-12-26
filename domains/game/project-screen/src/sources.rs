//! The listed files as the grid and the table want them.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeMap;

use asset_db::catalog::check_path;
use studio_ui::Icon;
use studio_ui::controls::grid::{GridSource, Picture};
use studio_ui::controls::table::{Column, Sort, TableSource};

use crate::kinds::FileKind;
use crate::librarian::{By, Listed, Project, Row};
use crate::previews::Previews;
use crate::{folder_of, joined, name_of};

pub struct FileGrid<'a> {
    pub listed: &'a Listed,
    pub project: &'a Project,
    pub previews: Option<&'a Previews>,
    /// Edge of the pictures on the screen.
    pub pixels: f32,
    pub wrong: &'a BTreeMap<String, String>,
}

fn icon(row: &Row, wrong: &BTreeMap<String, String>) -> Icon {
    match row {
        Row::File(entry) if wrong.contains_key(&entry.path) => Icon::Error,
        Row::Folder(_) => Icon::Folder,
        Row::File(entry) => FileKind::of(&entry.path).icon(),
    }
}

impl GridSource for FileGrid<'_> {
    fn count(&self) -> usize {
        self.listed.rows.len()
    }
    fn label(&self, item: usize) -> Cow<'_, str> {
        self.listed.rows[item].name().into()
    }
    fn picture(&self, item: usize) -> Picture {
        match (&self.listed.rows[item], self.previews) {
            (Row::File(entry), Some(previews)) => {
                previews.picture(&self.project.catalog, entry, self.pixels)
            }
            _ => Picture::None,
        }
    }
    fn icon(&self, item: usize) -> Icon {
        icon(&self.listed.rows[item], self.wrong)
    }
    fn can_rename(&self, _: usize) -> bool {
        true
    }
    fn rename_part(&self, item: usize) -> usize {
        let row = &self.listed.rows[item];
        let whole = row.name();
        let stem = match row {
            Row::Folder(_) => whole,
            Row::File(_) => whole.rsplit_once('.').map_or(whole, |(stem, _)| stem),
        };
        stem.chars().count()
    }
    fn check_name(&self, item: usize, name: &str) -> Result<(), String> {
        check_name(self.project, self.listed.rows[item].path(), name)
    }
}

/// Whether a file or folder may be called `name`.
pub fn check_name(project: &Project, path: &str, name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("A name has at least one letter".to_owned());
    }
    if name.contains(['/', '\\']) {
        return Err("A name cannot have a slash. Drag files to move them".to_owned());
    }
    if name.starts_with('.') {
        return Err("Names that start with a dot are hidden".to_owned());
    }
    let new = joined(folder_of(path), name);
    check_path(&new)?;
    if new != path && (project.catalog.get(&new).is_some() || project.catalog.has_folder(&new)) {
        return Err("There is already something with this name".to_owned());
    }
    Ok(())
}

pub const COLUMNS: [Column<'static>; 6] = [
    Column::new("Name", 220.0),
    Column::new("Kind", 90.0),
    Column::number("Size", 80.0),
    Column::number("Changed", 100.0),
    Column::new("Folder", 200.0),
    Column::new("Labels", 140.0).unsortable(),
];

/// The order that a column stands for.
pub fn by_column(column: usize) -> By {
    match column {
        1 => By::Kind,
        2 => By::Size,
        3 => By::Changed,
        4 => By::Folder,
        _ => By::Name,
    }
}

/// How the table shows an order.
pub fn sorting(order: By, descending: bool) -> Option<Sort> {
    let column = (0..5).find(|&column| by_column(column) == order)?;
    Some(Sort { column, descending })
}

pub struct FileTable<'a> {
    pub listed: &'a Listed,
    pub project: &'a Project,
    pub now: u64,
    pub wrong: &'a BTreeMap<String, String>,
}

impl TableSource for FileTable<'_> {
    fn revision(&self) -> u64 {
        self.listed.revision
    }
    fn row_count(&self) -> usize {
        self.listed.rows.len()
    }
    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        let row = &self.listed.rows[row];
        match (column, row) {
            (0, row) => row.name().into(),
            (1, Row::Folder(_)) => "Folder".into(),
            (1, Row::File(entry)) => FileKind::of(&entry.path).name().into(),
            (2, Row::File(entry)) => size(entry.bytes).into(),
            (3, Row::File(entry)) => ago(self.now, entry.modified).into(),
            (4, row) => folder_of(row.path()).into(),
            (5, Row::File(entry)) => {
                let labels: Vec<&str> = self.project.catalog.labels_of(&entry.path).collect();
                labels.join(", ").into()
            }
            _ => "".into(),
        }
    }
    /// The librarian has sorted them already, and this keeps its order both ways.
    fn compare(&self, a: usize, b: usize, _: usize) -> Ordering {
        match self.listed.wanted.descending {
            true => b.cmp(&a),
            false => a.cmp(&b),
        }
    }
    fn icon(&self, row: usize) -> Option<Icon> {
        Some(icon(&self.listed.rows[row], self.wrong))
    }
    fn can_edit(&self, _: usize, column: usize) -> bool {
        column == 0
    }
    fn check(&self, row: usize, _: usize, text: &str) -> Result<(), String> {
        check_name(self.project, self.listed.rows[row].path(), text.trim())
    }
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} kB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

/// `1234567` as `1,234,567`.
pub fn count(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub fn counted(number: usize, one: &str, many: &str) -> String {
    match number {
        1 => format!("1 {one}"),
        number => format!("{} {many}", count(number)),
    }
}

/// How long ago something was, or its day if that is long. Both in nanoseconds since 1970.
pub fn ago(now: u64, then: u64) -> String {
    let seconds = now.saturating_sub(then) / 1_000_000_000;
    match seconds {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        86_400..172_800 => "yesterday".to_owned(),
        172_800..2_592_000 => format!("{} days ago", seconds / 86_400),
        _ => day(then / 86_400_000_000_000),
    }
}

/// The date of a day counted from the start of 1970.
fn day(since: u64) -> String {
    // Years are counted from March here, so that the day that some have comes last.
    let days = since + 719_468;
    let (era, rest) = (days / 146_097, days % 146_097);
    let year = (rest - rest / 1460 + rest / 36_524 - rest / 146_096) / 365;
    let of_year = rest - (365 * year + year / 4 - year / 100);
    let part = (5 * of_year + 2) / 153;
    let date = of_year - (153 * part + 2) / 5 + 1;
    let month = if part < 10 { part + 3 } else { part - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!("{year}-{month:02}-{date:02}")
}

/// What a command is about: one name, or how many.
pub fn named(paths: &[String]) -> String {
    match paths {
        [one] => name_of(one).to_owned(),
        many => counted(many.len(), "item", "items"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_times_are_written_for_people() {
        assert_eq!(
            [count(7), count(1234), count(1_234_567)],
            ["7", "1,234", "1,234,567"]
        );
        assert_eq!(
            [size(999), size(1500), size(2_500_000)],
            ["999 B", "2 kB", "2.5 MB"]
        );
        for (since, text) in [
            (0, "1970-01-01"),
            (59, "1970-03-01"),
            (11_016, "2000-02-29"),
            (20_811, "2026-12-24"),
        ] {
            assert_eq!(day(since), text);
        }
        let now = 1_800_000_000_000_000_000;
        assert_eq!(ago(now, now + 5), "just now");
        assert_eq!(ago(now, now - 7_200_000_000_000), "2 h ago");
    }
}
