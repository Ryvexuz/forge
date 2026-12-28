//! Work on the texts of a project: looking for mistakes, and files for translators.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use live_link::level_document::AssetKind;
use words::{Book, Problem, Received, Table, Trouble, Use};

use super::languages::{WORDS_ENDING, WORDS_FOLDER};
use super::project::Project;

/// Where the project of a level asks for texts, by what is in its files now.
pub fn find_uses(level: &Path) -> Result<Vec<(String, Vec<Use>)>, String> {
    uses_of(&Project::open(level)?)
}

/// Where a project asks for texts: its levels, scripts, screens and cutscenes by path.
pub fn uses_of(project: &Project) -> Result<Vec<(String, Vec<Use>)>, String> {
    let mut out = BTreeMap::new();
    for name in project.levels.keys() {
        let level = project.document(name)?;
        let text = level.to_text();
        let text = text.map_err(|e| format!("level `{name}`: {e}"))?;
        out.insert(format!("{name}.bslevel"), words::uses_in_data(&text));
        for asset in level.assets.values() {
            let find = match asset.kind {
                AssetKind::Script => words::uses_in_code,
                AssetKind::Screen | AssetKind::Sequence => words::uses_in_data,
                _ => continue,
            };
            if !out.contains_key(&asset.path) {
                let text = std::fs::read_to_string(project.root.join(&asset.path));
                let text = text.map_err(|e| format!("{}: {e}", asset.path))?;
                out.insert(asset.path.clone(), find(&text));
            }
        }
    }
    let replaced = project.languages.replaced();
    for file in project.languages.files() {
        // The screens of a language ask for texts as well.
        let screen = replaced.keys().find(|asset| file.ends_with(**asset));
        if screen.is_some_and(|asset| asset.ends_with(".bsui")) {
            let text = std::fs::read_to_string(project.root.join(&file));
            let text = text.map_err(|e| format!("{file}: {e}"))?;
            out.insert(file, words::uses_in_data(&text));
        }
    }
    Ok(out.into_iter().collect())
}

/// What is wrong with the texts of a project, and files of languages that nothing uses.
pub fn check_words(project: &Project) -> Result<(Vec<Problem>, Vec<String>), String> {
    let uses = uses_of(project)?;
    let problems = words::check(&project.languages.book, Some(&uses));
    let assets = project.asset_paths()?;
    let lost = (project.languages.replaced().into_iter())
        .filter(|(asset, _)| !assets.contains(*asset))
        .map(|(asset, languages)| {
            let languages: Vec<_> = languages.iter().map(|l| l.as_str()).collect();
            format!(
                "{}: `{asset}` takes the place of a file that no level has",
                languages.join(", ")
            )
        });
    Ok((problems, lost.collect()))
}

/// How many of the texts of each language are fine, and then the problems. The second value is
/// how many of them the game cannot be played with as it is meant.
pub fn words_report(project: &Project) -> Result<(String, usize), String> {
    let (problems, lost) = check_words(project)?;
    let book = &project.languages.book;
    let mut out = String::new();
    for language in book.languages() {
        let of = |trouble: fn(&Trouble) -> bool| {
            let own = problems.iter().filter(|p| p.language == *language);
            own.filter(|p| trouble(&p.trouble)).count()
        };
        let texts = book.table(language).map_or(0, |table| table.texts.len());
        let missing = of(|t| matches!(t, Trouble::Missing));
        let outdated = of(|t| matches!(t, Trouble::Outdated { .. }));
        let _ = writeln!(
            out,
            "{language} ({}): {texts} texts, {missing} missing, {outdated} outdated",
            book.name(language)
        );
    }
    for problem in &problems {
        let _ = writeln!(out, "{problem}");
    }
    for problem in &lost {
        let _ = writeln!(out, "{problem}");
    }
    let bad = problems.iter().filter(|p| p.trouble.is_error()).count();
    Ok((out, bad))
}

/// The kind of a file for translators, by its ending.
enum Exchange<'a> {
    /// One language, which gives the file its name.
    Po(&'a str),
    /// All of them.
    Csv,
}

fn exchange(file: &Path) -> Result<Exchange<'_>, String> {
    let ending = file.extension().and_then(|ending| ending.to_str());
    let name = file.file_stem().and_then(|name| name.to_str());
    match (ending, name) {
        (Some("po"), Some(name)) => Ok(Exchange::Po(name)),
        (Some("csv"), _) => Ok(Exchange::Csv),
        _ => Err(format!(
            "{}: the file has to be called like a language with the ending .po, or end with .csv",
            file.display()
        )),
    }
}

fn source_of(book: &Book) -> Result<&Table, String> {
    let source = book.table(book.source());
    source.ok_or_else(|| {
        format!("the project has no texts yet: it needs a file {WORDS_FOLDER}/en.{WORDS_ENDING}")
    })
}

/// Writes a file for translators: `de.po` for one language, or `*.csv` for all. A language that the
/// game does not have yet begins without texts. `game` is what the file calls the game.
pub fn export_words(book: &Book, game: &str, file: &Path) -> Result<(), String> {
    let source = source_of(book)?;
    let text = match exchange(file)? {
        Exchange::Csv => words::write_csv(book),
        Exchange::Po(name) => {
            let language = words::Language::new(name)?;
            if language == *book.source() {
                return Err(format!("the texts are written in {language} first"));
            }
            let new = Table::new(language.clone());
            let table = book.table(&language).unwrap_or(&new);
            words::write_po(game, source, table)
        }
    };
    std::fs::write(file, text).map_err(|e| format!("{}: {e}", file.display()))
}

/// Takes in what translators did. A language that the game does not have yet is added.
pub fn import_words(
    book: &mut Book,
    file: &Path,
) -> Result<Vec<(words::Language, Received)>, String> {
    let shown = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
    let source = source_of(book)?.clone();
    let text = std::fs::read_to_string(file).map_err(|e| shown(&e))?;
    match exchange(file)? {
        Exchange::Csv => words::read_csv(&text, book).map_err(|e| shown(&e)),
        Exchange::Po(name) => {
            let language = words::Language::new(name)?;
            if language == source.language {
                return Err(shown(&"the texts are written in this language first"));
            }
            let mut new = Table::new(language.clone());
            let table = book.table_mut(&language);
            let is_new = table.is_none();
            let table = table.unwrap_or(&mut new);
            let received = words::read_po(&text, &source, table).map_err(|e| shown(&e))?;
            if is_new && received.changed > 0 {
                book.add(new)?;
            }
            Ok(vec![(language, received)])
        }
    }
}

/// Like [`import_words`], and writes the files of the languages that changed.
pub fn import_and_save(
    project: &Project,
    file: &Path,
) -> Result<Vec<(words::Language, Received)>, String> {
    let mut book = (*project.languages.book).clone();
    let received = import_words(&mut book, file)?;
    for (language, received) in &received {
        if let Some(table) = book.table(language).filter(|_| received.changed > 0) {
            save_table(&project.root, table)?;
        }
    }
    Ok(received)
}

/// Writes the texts of a language into its file. The old file stays until the new one is whole.
pub fn save_table(root: &Path, table: &Table) -> Result<(), String> {
    let folder = root.join(WORDS_FOLDER);
    let path = folder.join(format!("{}.{WORDS_ENDING}", table.language));
    let shown = |e: std::io::Error| format!("{}: {e}", path.display());
    let text = table.to_json()?;
    std::fs::create_dir_all(&folder).map_err(shown)?;
    let staged = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = std::fs::write(&staged, text).and_then(|()| std::fs::rename(&staged, &path));
    written.map_err(|error| {
        // The first error is the one to report; the staged file may not exist at all.
        let _ = std::fs::remove_file(&staged);
        shown(error)
    })
}
