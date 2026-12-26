//! The languages of a game: its texts, files that a language has instead of others, and which one
//! the player reads. `platform/words/docs/WORDS.md` describes them.
//!
//! ```text
//! words/en.bswords                the texts, one file per language
//! words/de.bswords
//! words/de/sounds/guard.ogg       plays in German instead of sounds/guard.ogg
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use asset_db::catalog::resolve_uri;
use game_script::{Device, GameHost as _, LanguageInfo, LogLevel, WordHost};
use words::{Book, Language, Reader, Table};

use super::project::{Files, Project};
use super::state::World;

/// The folder of a project that has its languages.
pub const WORDS_FOLDER: &str = "words";
/// The ending of a file with the texts of one.
pub const WORDS_ENDING: &str = words::ENDING;
/// The player's own choice, in the folder of the player.
const CHOICE_FILE: &str = "language.txt";

/// What the engine itself says. A game can have its own texts for the same keys.
const ENGINE: [&str; 13] = [
    include_str!("../../words/en.bswords"),
    include_str!("../../words/ar.bswords"),
    include_str!("../../words/de.bswords"),
    include_str!("../../words/es.bswords"),
    include_str!("../../words/fr.bswords"),
    include_str!("../../words/it.bswords"),
    include_str!("../../words/ja.bswords"),
    include_str!("../../words/ko.bswords"),
    include_str!("../../words/nl.bswords"),
    include_str!("../../words/pl.bswords"),
    include_str!("../../words/pt.bswords"),
    include_str!("../../words/ru.bswords"),
    include_str!("../../words/zh-Hans.bswords"),
];

static OWN: LazyLock<Vec<Table>> = LazyLock::new(|| {
    let read = |json: &&str| Table::from_json(json).expect("the engine's texts are well-formed");
    ENGINE.iter().map(read).collect()
});

/// The live text for something that the engine says in English, if it has that in other languages.
pub(super) fn engine_text(kind: &str, english: &str) -> Option<String> {
    let mut texts = OWN.first()?.texts.iter();
    let of_kind = |key: &str| {
        let rest = key.strip_prefix("engine.");
        rest.is_some_and(|rest| rest.starts_with(kind))
    };
    let (key, _) = texts.find(|(key, entry)| entry.text == english && of_kind(key))?;
    Some(words::live(key, &BTreeMap::new()))
}

/// Paths of the project by the paths of the assets that they take the place of.
pub(super) type Instead = BTreeMap<String, String>;

/// What is in the folder [`WORDS_FOLDER`] of a project.
#[derive(Clone, Debug)]
pub struct Languages {
    pub book: Arc<Book>,
    /// Files that a language has instead of others.
    own: Arc<BTreeMap<Language, Instead>>,
}

/// The texts of a project together with what the engine says.
pub(super) fn with_engine(book: Book) -> Arc<Book> {
    let book = book.with_base(OWN.iter().cloned());
    Arc::new(book.expect("the engine has one file for each language"))
}

impl Default for Languages {
    fn default() -> Self {
        Self::new(Book::default(), BTreeMap::new())
    }
}

impl Languages {
    fn new(book: Book, own: BTreeMap<Language, Instead>) -> Self {
        Self {
            book: with_engine(book),
            own: Arc::new(own),
        }
    }

    /// Reads the texts of a project and looks which files its languages have. A project without
    /// the folder has no languages.
    pub fn read(root: &Path) -> Result<Self, String> {
        let shown =
            |path: &Path, error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
        let folder = root.join(WORDS_FOLDER);
        if !folder.exists() {
            return Ok(Self::default());
        }
        let book = Book::open(&folder)?;
        let mut own = BTreeMap::new();
        for entry in std::fs::read_dir(&folder).map_err(|e| shown(&folder, &e))? {
            let path = entry.map_err(|e| shown(&folder, &e))?.path();
            if !path.is_dir() {
                continue;
            }
            let name = path.file_name().and_then(|name| name.to_str());
            let name = name.ok_or_else(|| shown(&path, &"the name is not text"))?;
            let language = Language::new(name).ok().filter(|l| l.as_str() == name);
            let Some(language) = language.filter(|l| book.table(l).is_some()) else {
                let why = format!("there is no file {name}.{WORDS_ENDING} for this folder");
                return Err(shown(&path, &why));
            };
            let mut files = Instead::new();
            find_files(&path, &format!("{WORDS_FOLDER}/{name}"), "", &mut files)
                .map_err(|e| shown(&path, &e))?;
            own.insert(language, files);
        }
        for table in book.tables() {
            for font in &table.fonts {
                let there = inside(root, font).filter(|path| path.is_file());
                if there.is_none() {
                    let why = format!("the project has no font `{font}`");
                    let file = folder.join(format!("{}.{WORDS_ENDING}", table.language));
                    return Err(shown(&file, &why));
                }
            }
        }
        Ok(Self::new(book, own))
    }

    /// Every file that the languages need besides their texts.
    pub fn files(&self) -> BTreeSet<String> {
        let own = self.own.values().flat_map(BTreeMap::values);
        let fonts = self.book.tables().flat_map(|table| &table.fonts);
        own.chain(fonts).cloned().collect()
    }

    /// The languages that have files of their own.
    pub(super) fn with_files(&self) -> impl Iterator<Item = &Language> {
        self.own.keys()
    }

    /// The assets that some language has a file of its own for, with those languages.
    pub fn replaced(&self) -> BTreeMap<&str, Vec<&Language>> {
        let mut out = BTreeMap::<&str, Vec<&Language>>::new();
        for (language, files) in &*self.own {
            for asset in files.keys() {
                out.entry(asset).or_default().push(language);
            }
        }
        out
    }

    /// The files to read instead of others in a language. A language that has none of its own takes
    /// those of the languages it falls back to.
    pub(super) fn instead(&self, language: &Language) -> Instead {
        let mut out = Instead::new();
        for near in self.book.line(language) {
            for (asset, file) in self.own.get(&near).into_iter().flatten() {
                out.entry(asset.clone()).or_insert_with(|| file.clone());
            }
        }
        out
    }
}

/// Everything in `folder`, by its path from there. Hidden files belong to other programs.
fn find_files(folder: &Path, at: &str, asset: &str, out: &mut Instead) -> Result<(), String> {
    for entry in std::fs::read_dir(folder).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let name = path.file_name().and_then(|name| name.to_str());
        let name = name.ok_or("a file name in it is not text")?;
        if name.starts_with('.') {
            continue;
        }
        let asset = match asset {
            "" => name.to_owned(),
            before => format!("{before}/{name}"),
        };
        if path.is_dir() {
            find_files(&path, at, &asset, out)?;
        } else {
            out.insert(asset.clone(), format!("{at}/{asset}"));
        }
    }
    Ok(())
}

/// The place of a file by its path in the project. None if it points out of it.
pub(super) fn inside(root: &Path, path: &str) -> Option<PathBuf> {
    let clean = resolve_uri("", path)?;
    (clean == path).then(|| root.join(path))
}

/// Which language somebody wants to read.
#[derive(Clone, Debug, Default)]
pub struct LanguageChoice {
    /// Where to keep what the player chooses. Without it that is forgotten at the end.
    file: Option<PathBuf>,
    chosen: Option<Language>,
    /// Those of the computer, the most wanted first.
    computer: Vec<Language>,
}

impl LanguageChoice {
    /// What the player chose the last time, or else the language of this computer. `folder` is the
    /// player's own for the game.
    pub fn of_player(folder: &Path) -> Self {
        let file = folder.join(CHOICE_FILE);
        let chosen = std::fs::read_to_string(&file).ok();
        // One that makes no sense is as good as none.
        let chosen = chosen.and_then(|code| Language::new(code.trim()).ok());
        let computer = window_input::locale::languages();
        Self {
            file: Some(file),
            chosen,
            computer: (computer.iter())
                .filter_map(|name| Language::of_system(name))
                .collect(),
        }
    }

    /// This language, which nobody has to have chosen. It is not remembered.
    pub fn just(code: &str) -> Result<Self, String> {
        Ok(Self {
            chosen: Some(Language::new(code)?),
            ..Self::default()
        })
    }

    /// The best that a game has.
    fn best(&self, book: &Book) -> Language {
        if let Some(chosen) = self.chosen.as_ref().filter(|chosen| book.has(chosen)) {
            return chosen.clone();
        }
        let wanted: Vec<_> = self.chosen.iter().chain(&self.computer).cloned().collect();
        let best = words::choose(&wanted, book.languages());
        best.unwrap_or_else(|| book.source()).clone()
    }

    fn choose(&mut self, language: Option<Language>) -> Result<(), String> {
        self.chosen = language;
        let Some(file) = &self.file else {
            return Ok(());
        };
        let shown = |e: std::io::Error| format!("{}: {e}", file.display());
        match &self.chosen {
            Some(language) => {
                let folder = file.parent().unwrap_or(Path::new(""));
                std::fs::create_dir_all(folder).map_err(shown)?;
                std::fs::write(file, format!("{language}\n")).map_err(shown)
            }
            None => match std::fs::remove_file(file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(shown(error)),
                _ => Ok(()),
            },
        }
    }
}

/// The languages of the game that is being played, and what the player wants of them.
#[derive(Debug, Default)]
pub(super) struct Spoken {
    languages: Languages,
    choice: LanguageChoice,
    /// Whether the fonts of all languages are there, and not only those of the one that is shown.
    all_fonts: bool,
}

impl Spoken {
    pub fn new(languages: Languages, choice: LanguageChoice) -> Self {
        Self {
            languages,
            choice,
            all_fonts: false,
        }
    }

    /// The language to begin with.
    pub fn first(&self) -> Language {
        self.choice.best(&self.languages.book)
    }
}

impl Project {
    /// The files as a language has them.
    pub(super) fn files_in(&self, language: &Language) -> Files {
        self.files().with(self.languages.instead(language))
    }
}

impl World {
    /// Shows everything in a language from now on. Pictures and sounds that it has files of its
    /// own for are there at once, but not those in models: the next level brings them.
    pub(super) fn speak(&mut self, language: Language) -> Result<(), String> {
        let languages = &self.spoken.languages;
        let instead = languages.instead(&language);
        let reader = Reader::new(languages.book.clone(), Some(language));
        if self.files.instead() != &instead {
            // Nothing changes if a file cannot be read.
            let files = Arc::new(self.files.with(instead));
            let level = Rc::new(self.level.with_files(&files)?);
            self.screen.change_files(&level, &files);
            self.assets.set_files(files.clone());
            (self.files, self.level) = (files, level);
        }
        let fonts = reader.book().fonts(reader.language());
        let fonts = fonts.into_iter().map(str::to_owned).collect();
        self.add_language_fonts(fonts)?;
        self.screen.set_words(reader);
        Ok(())
    }

    fn add_language_fonts(&mut self, fonts: BTreeSet<String>) -> Result<(), String> {
        for font in fonts {
            if !self.screen.has_font(&font) {
                let bytes = self.files.read(&font);
                let bytes = bytes.map_err(|e| format!("the font `{font}`: {e}"))?;
                self.screen.add_font(&font, &bytes.into())?;
            }
        }
        Ok(())
    }

    /// The text in the language of the player.
    pub fn reader(&self) -> &Reader {
        self.screen.ui().words()
    }

    /// What the engine says, in the language of the player.
    pub(super) fn engine_word(
        &self,
        key: &str,
        values: impl IntoIterator<Item = (&'static str, String)>,
    ) -> String {
        let values = values.into_iter();
        let values = values.map(|(name, text)| (name.to_owned(), words::Value::Text(text)));
        self.reader()
            .get(&format!("engine.{key}"), &values.collect())
    }

    /// The name of a key or button for the player to read.
    pub(super) fn control_word(&self, label: String, device: Device) -> String {
        // What is printed on a gamepad is the same everywhere. `Home` is also a key.
        if device == Device::Gamepad && !label.contains(' ') {
            return label;
        }
        match engine_text("control.", &label) {
            Some(text) => self.reader().show(&text).into_owned(),
            None => label,
        }
    }

    /// Tells whoever makes the game which texts are missing that somebody would have read.
    pub(super) fn report_missing_words(&mut self) {
        let missing = self.reader().take_missing();
        if self.reader().book().is_empty() {
            return;
        }
        for key in missing {
            self.log(
                LogLevel::Warning,
                &format!("no language has a text `{key}`"),
            );
        }
    }
}

impl WordHost for World {
    fn show(&mut self, text: &str) -> String {
        self.reader().show(text).into_owned()
    }

    fn has(&mut self, key: &str) -> bool {
        self.reader().has(key)
    }

    fn language(&self) -> String {
        self.reader().language().to_string()
    }

    fn languages(&mut self) -> Vec<LanguageInfo> {
        // Whoever asks is about to show their names, each in its own letters.
        if !std::mem::replace(&mut self.spoken.all_fonts, true) {
            let book = self.spoken.languages.book.clone();
            let fonts = book.tables().flat_map(|table| table.fonts.clone());
            if let Err(error) = self.add_language_fonts(fonts.collect()) {
                self.log(LogLevel::Error, &error);
            }
        }
        let book = &self.spoken.languages.book;
        let info = |language: &Language| LanguageInfo {
            code: language.to_string(),
            name: book.name(language).to_owned(),
            done: book.done(language),
        };
        book.languages().into_iter().map(info).collect()
    }

    fn set_language(&mut self, code: Option<&str>) -> Result<(), String> {
        let book = self.spoken.languages.book.clone();
        let chosen = code.map(|code| book.language(code)).transpose()?;
        let choice = LanguageChoice {
            chosen: chosen.clone(),
            ..self.spoken.choice.clone()
        };
        self.speak(choice.best(&book))?;
        // The player reads it already, also if it cannot be kept.
        if let Err(error) = self.spoken.choice.choose(chosen) {
            self.log(
                LogLevel::Error,
                &format!("the language is not kept: {error}"),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn language(code: &str) -> Language {
        Language::new(code).unwrap()
    }

    #[test]
    fn the_engine_says_everything_in_all_its_languages() {
        let book = Book::new(OWN.iter().cloned()).unwrap();
        assert_eq!(book.languages().len(), ENGINE.len());
        let problems = words::check(&book, None);
        // Some keys are called the same in many languages, and then the file does not have them.
        let real: Vec<_> = problems
            .iter()
            .filter(|p| p.trouble != words::Trouble::Missing || !p.key.contains(".control."))
            .collect();
        assert!(real.is_empty(), "{real:?}");
    }

    #[test]
    fn what_the_engine_says_is_found_by_its_english_words() {
        let reader = Reader::new(Languages::default().book, Some(language("de")));
        let shown =
            |kind, english| engine_text(kind, english).map(|text| reader.show(&text).into_owned());
        assert_eq!(shown("control.", "Space").as_deref(), Some("Leertaste"));
        let full = game_net::Reason::Full.to_string();
        assert_eq!(shown("why.", &full).as_deref(), Some("der Server ist voll"));
        // A letter is the same everywhere.
        assert_eq!(shown("control.", "E"), None);
        assert_eq!(shown("why.", "Space"), None);
    }

    #[test]
    fn a_choice_goes_before_the_language_of_the_computer() {
        let table = |code: &str, source| Table {
            source,
            ..Table::new(language(code))
        };
        let tables = [table("en", true), table("de", false), table("pt-BR", false)];
        let book = Book::new(tables).unwrap();
        let choice = |chosen: Option<&str>, computer: &[&str]| LanguageChoice {
            file: None,
            chosen: chosen.map(language),
            computer: computer.iter().map(|code| language(code)).collect(),
        };
        for (chosen, computer, best) in [
            (None, &[][..], "en"),
            (None, &["de-AT"], "de"),
            (None, &["fr", "de"], "de"),
            (None, &["pt-PT"], "pt-BR"),
            (None, &["fr"], "en"),
            (Some("de"), &["pt-BR"], "de"),
            // The game had it once.
            (Some("fr"), &["de"], "de"),
            (Some("en-XA"), &["de"], "en-XA"),
        ] {
            let found = choice(chosen, computer).best(&book);
            assert_eq!(found.as_str(), best, "{chosen:?} {computer:?}");
        }
    }
}
