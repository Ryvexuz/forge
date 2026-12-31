//! The editor for texts, used through mouse and keyboard only.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers};
use words::{Language, Table};
use words_screen::{Chosen, WordsScreen};

/// A copy of the example game, whose texts are in English and German.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

const EN: &str = r#"{
  "format": "game-words", "version": 1, "language": "en", "source": true,
  "texts": {
    "coins": { "text": "{n, plural, one {# coin} other {# coins}}", "note": "In the bag", "most": 12 },
    "door.locked": { "text": "The door is locked." },
    "door.open": { "text": "It opens." },
    "long": { "text": "First line\nSecond line" }
  }
}"#;

const DE: &str = r#"{
  "format": "game-words", "version": 1, "language": "de",
  "texts": {
    "door.locked": { "text": "Die Tür ist zu.", "from": "The door is shut." },
    "door.open": { "text": "Sie geht auf.", "from": "It opens." }
  }
}"#;

impl Folder {
    fn new(name: &str) -> Self {
        let id = std::process::id();
        let to = std::env::temp_dir().join(format!("forge-words-screen-{name}-{id}"));
        let _ = fs::remove_dir_all(&to);
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../platform/game-script/examples/key_and_door");
        copy(&from, &to);
        fs::remove_dir_all(to.join("words")).unwrap();
        Self(to.canonicalize().unwrap())
    }

    /// With the two languages above, and one script that asks for texts.
    fn with_texts(name: &str) -> Self {
        let folder = Self::new(name);
        fs::create_dir_all(folder.0.join("words")).unwrap();
        fs::write(folder.0.join("words/en.bswords"), EN).unwrap();
        fs::write(folder.0.join("words/de.bswords"), DE).unwrap();
        folder
    }

    fn level(&self) -> PathBuf {
        self.0.join("levels/gate.bslevel")
    }

    fn table(&self, language: &str) -> Table {
        Table::open(&self.0.join(format!("words/{language}.bswords"))).unwrap()
    }
}

type Screen = Harness<WordsScreen>;

fn open(folder: &Folder) -> Screen {
    let screen = WordsScreen::open(&folder.0, &folder.level()).unwrap();
    let mut h = Harness::new([1700.0, 1400.0], screen, |ui, screen| {
        screen.show(ui, &["fonts/kana.ttf".to_owned()]);
    });
    h.frame();
    checked(&mut h);
    h
}

/// Waits for the thread that looks for mistakes.
fn checked(h: &mut Screen) {
    let start = Instant::now();
    h.frame();
    while h.state.is_checking() {
        assert!(start.elapsed() < Duration::from_secs(60), "it never ends");
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    h.settle();
}

fn language(code: &str) -> Language {
    Language::new(code).unwrap()
}

fn text(h: &Screen, code: &str, key: &str) -> Option<String> {
    let table = h.state.book().table(&language(code)).unwrap();
    table.texts.get(key).map(|entry| entry.text.clone())
}

fn fill(h: &mut Screen, role: Role, name: &str, value: &str) {
    h.click(role, name);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
}

fn choose(h: &mut Screen, name: &str, option: &str) {
    h.click(Role::ComboBox, name);
    h.click(Role::ListBoxOption, option);
}

/// Types into the cell that has the keyboard after a click on `cell`.
fn write_in(h: &mut Screen, cell: &str, value: &str) {
    let at = h.find(Role::GridCell, cell).rect.center();
    h.click_at(at);
    h.key(Key::F2);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
    checked(h);
}

/// Writes the window to the folder in `WORDS_SCREEN_PICTURES`, for people to look at.
fn picture(h: &Screen, name: &str) {
    if let Some(folder) = std::env::var_os("WORDS_SCREEN_PICTURES") {
        let path = PathBuf::from(folder).join(format!("{name}.png"));
        fs::write(path, h.image().encode_png().unwrap()).unwrap();
    }
}

#[test]
fn the_table_has_what_every_language_says() {
    let folder = Folder::with_texts("table");
    let mut h = open(&folder);
    let keys = ["coins", "door.locked", "door.open", "long"];
    let asked: Vec<&String> = h.state.found().undefined.keys().collect();
    assert!(!asked.is_empty(), "the example asks for its own texts");
    assert!(
        keys.iter()
            .all(|key| h.state.listed().iter().any(|k| k == key))
    );
    for cell in [
        "The door is locked.",
        "Die Tür ist zu.",
        "First line ↵ Second line",
    ] {
        h.find(Role::GridCell, cell);
    }
    assert!(h.unnamed_controls().is_empty());
    let found = &h.state.found().languages[&language("de")];
    assert_eq!((found.missing, found.outdated, found.wrong), (2, 1, 0));

    // A cell says why it has a mark.
    let locked = h.find(Role::GridCell, "Die Tür ist zu.");
    assert!(format!("{locked:?}").contains("was translated from an older text"));

    // A text and what is known about it.
    h.click(Role::GridCell, "coins");
    assert_eq!(h.state.chosen(), &Chosen::Text("coins".into()));
    let tree = h.tree_text();
    assert!(tree.contains("For example: 1 coin  ·  2 coins"), "{tree}");
    assert!(tree.contains("In the bag"), "{tree}");
    assert!(h.unnamed_controls().is_empty());
    assert!(!h.state.is_dirty(), "looking changes nothing");
}

#[test]
fn texts_are_translated_in_the_table() {
    let folder = Folder::with_texts("translate");
    let mut h = open(&folder);
    choose(&mut h, "Show", "Outdated");
    assert_eq!(h.state.listed(), ["door.locked"]);
    write_in(&mut h, "Die Tür ist zu.", "Die Tür ist verschlossen.");
    assert_eq!(
        text(&h, "de", "door.locked").as_deref(),
        Some("Die Tür ist verschlossen.")
    );
    let entry = h.state.book().table(&language("de")).unwrap();
    assert_eq!(entry.texts["door.locked"].from, "The door is locked.");
    assert_eq!(h.state.found().languages[&language("de")].outdated, 0);
    // It stays until somebody asks for another list.
    assert_eq!(h.state.listed(), ["door.locked"]);
    choose(&mut h, "Show", "All Texts");
    choose(&mut h, "Show", "Outdated");
    assert!(h.state.listed().is_empty());

    // A mistake is not taken, and the cell says why.
    choose(&mut h, "Show", "All Texts");
    let at = h.find(Role::GridCell, "It opens.").rect.center();
    h.click_at(at);
    h.key(Key::F2);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("It {opens");
    h.key(Key::Enter);
    assert_eq!(text(&h, "en", "door.open").as_deref(), Some("It opens."));
    h.key(Key::Escape);

    // Another text in the source makes the translation old.
    write_in(&mut h, "It opens.", "It swings open.");
    let found = &h.state.found().languages[&language("de")];
    assert_eq!(found.outdated, 1);
    h.click(Role::GridCell, "door.open");
    h.click(Role::Button, "Still Right");
    checked(&mut h);
    assert_eq!(h.state.found().languages[&language("de")].outdated, 0);
    assert_eq!(h.state.undo_label(), Some("Still Right"));

    // Nothing is written before somebody saves.
    assert!(h.state.is_dirty());
    assert_eq!(folder.table("en").texts["door.open"].text, "It opens.");
    let before = fs::read(folder.0.join("words/en.bswords")).unwrap();
    h.state.save().unwrap();
    assert!(!h.state.is_dirty());
    assert_ne!(fs::read(folder.0.join("words/en.bswords")).unwrap(), before);
    assert_eq!(
        folder.table("en").texts["door.open"].text,
        "It swings open."
    );
    assert_eq!(
        folder.table("de").texts["door.locked"].text,
        "Die Tür ist verschlossen."
    );
    for _ in 0..3 {
        h.state.command("undo");
    }
    h.frame();
    assert_eq!(
        text(&h, "de", "door.locked").as_deref(),
        Some("Die Tür ist zu.")
    );
    assert_eq!(h.state.undo_label(), None);
    for _ in 0..3 {
        h.state.command("redo");
    }
    assert!(!h.state.is_dirty());
}

#[test]
fn several_lines_are_written_beside_the_table() {
    let folder = Folder::with_texts("lines");
    let mut h = open(&folder);
    h.click(Role::GridCell, "long");
    fill(
        &mut h,
        Role::MultilineTextInput,
        "Text in de",
        "Erste Zeile",
    );
    h.key(Key::Enter);
    h.type_text("Zweite");
    h.click(Role::GridCell, "door.open");
    assert_eq!(
        text(&h, "de", "long").as_deref(),
        Some("Erste Zeile\nZweite")
    );
    assert_eq!(h.state.undo_label(), Some("Text"));
    h.state.command("undo");
    assert_eq!(text(&h, "de", "long"), None, "typing was one step");

    // The note is for translators, and the key can change everywhere.
    h.click(Role::GridCell, "door.open");
    fill(&mut h, Role::TextInput, "Note", "After the key turned");
    h.key(Key::Enter);
    fill(&mut h, Role::TextInput, "Key", "door.opens");
    h.key(Key::Enter);
    h.frame();
    assert_eq!(h.state.chosen(), &Chosen::Text("door.opens".into()));
    let source = h.state.book().table(&language("en")).unwrap();
    assert_eq!(source.texts["door.opens"].note, "After the key turned");
    assert_eq!(
        text(&h, "de", "door.opens").as_deref(),
        Some("Sie geht auf.")
    );
    assert_eq!(text(&h, "de", "door.open"), None);
    // One that is taken is refused.
    fill(&mut h, Role::TextInput, "Key", "coins");
    h.key(Key::Enter);
    assert_eq!(h.state.problem(), Some("there is a text `coins` already"));
}

#[test]
fn a_game_gets_its_first_languages_here() {
    let folder = Folder::new("first");
    let mut h = open(&folder);
    assert!(h.state.book().is_empty());
    h.click(Role::Button, "Choose the First Language");
    h.frame();
    fill(&mut h, Role::TextInput, "Language", "engl");
    h.click(Role::Button, "English (en)");
    checked(&mut h);
    assert_eq!(h.state.book().source(), &language("en"));

    // What the game asks for is there to be written.
    choose(&mut h, "Show", "Missing");
    let asked: Vec<String> = h.state.found().undefined.keys().cloned().collect();
    assert_eq!(h.state.listed(), asked);
    let key = asked[0].clone();
    h.click(Role::GridCell, &key);
    fill(&mut h, Role::MultilineTextInput, "Text in en", "Hello");
    checked(&mut h);
    assert_eq!(text(&h, "en", &key).as_deref(), Some("Hello"));
    assert!(!h.state.found().undefined.contains_key(&key));

    // A region by its code, and it can go again.
    h.click(Role::Button, "Add Language");
    h.frame();
    fill(&mut h, Role::TextInput, "Language", "de-AT");
    h.key(Key::Enter);
    checked(&mut h);
    assert_eq!(h.state.chosen(), &Chosen::Language(language("de-AT")));
    h.state.save().unwrap();
    assert!(folder.table("en").source);
    assert!(folder.0.join("words/de-AT.bswords").exists());
    h.click(Role::Button, "Remove Language");
    h.state.save().unwrap();
    assert!(!folder.0.join("words/de-AT.bswords").exists());
    h.state.command("undo");
    h.state.save().unwrap();
    assert!(folder.0.join("words/de-AT.bswords").exists());
}

#[test]
fn texts_are_added_found_and_deleted() {
    let folder = Folder::with_texts("add");
    let mut h = open(&folder);
    h.click(Role::Button, "Add Text");
    h.frame();
    fill(&mut h, Role::TextInput, "Key", "coins");
    h.key(Key::Enter);
    h.frame();
    assert!(h.tree_text().contains("there is a text `coins` already"));
    fill(&mut h, Role::TextInput, "Key", "bag");
    fill(&mut h, Role::TextInput, "Text in en", "Your bag");
    h.key(Key::Enter);
    checked(&mut h);
    assert_eq!(text(&h, "en", "bag").as_deref(), Some("Your bag"));
    assert_eq!(h.state.chosen(), &Chosen::Text("bag".into()));

    picture(&h, "text");
    // By what any language says.
    fill(&mut h, Role::TextInput, "Find", "geht");
    h.frame();
    assert_eq!(h.state.listed(), ["door.open"]);
    h.click(Role::GridCell, "door.open");
    h.key(Key::Delete);
    h.frame();
    assert_eq!(text(&h, "en", "door.open"), None);
    assert_eq!(text(&h, "de", "door.open"), None);
    assert!(text(&h, "en", "bag").is_some());

    picture(&h, "language");
    // A language without a column is still there.
    h.click(Role::Button, "Hide de");
    h.frame();
    assert!(h.try_find(Role::ColumnHeader, "Deutsch (de)").is_none());
    h.click(Role::Button, "Show de");
    h.frame();
    h.find(Role::ColumnHeader, "Deutsch (de)");
}

#[test]
fn files_go_to_translators_and_come_back() {
    let folder = Folder::with_texts("exchange");
    let mut h = open(&folder);
    h.click(Role::Button, "Export…");
    h.frame();
    choose(&mut h, "What", "Deutsch (de), PO");
    h.click(Role::Button, "Export");
    h.frame();
    let file = folder.0.join("translations/de.po");
    let po = fs::read_to_string(&file).unwrap();
    let open_text = "msgid \"\"\n\"First line\\n\"\n\"Second line\"\nmsgstr \"\"";
    assert!(po.contains(open_text), "{po}");
    fs::write(
        &file,
        po.replace(open_text, &format!("{open_text}\n\"Eins\\n\"\n\"Zwei\"")),
    )
    .unwrap();

    h.click(Role::Button, "Import…");
    h.frame();
    fill(&mut h, Role::TextInput, "File", "translations/nothing.po");
    h.key(Key::Enter);
    h.frame();
    assert!(
        h.tree_text().contains("nothing.po"),
        "it says what is wrong"
    );
    fill(&mut h, Role::TextInput, "File", "translations/de.po");
    h.key(Key::Enter);
    h.frame();
    assert_eq!(text(&h, "de", "long").as_deref(), Some("Eins\nZwei"));
    assert!(h.tree_text().contains("de: 1 new or different"));
    // All of it is one step.
    h.state.command("undo");
    assert_eq!(text(&h, "de", "long"), None);
    assert!(!h.state.is_dirty());
}

#[test]
fn another_program_can_change_the_files() {
    let folder = Folder::with_texts("outside");
    let mut h = open(&folder);
    let path = folder.0.join("words/de.bswords");
    fs::write(&path, DE.replace("Sie geht auf.", "Offen.")).unwrap();
    h.state.refresh();
    h.wait(0.1);
    h.click(Role::Button, "Read Again");
    h.frame();
    assert_eq!(text(&h, "de", "door.open").as_deref(), Some("Offen."));
    assert!(!h.state.is_dirty());

    // A language that came from elsewhere is not lost when this one is saved over it.
    let french = DE.replace("\"de\"", "\"fr\"");
    fs::write(folder.0.join("words/fr.bswords"), &french).unwrap();
    write_in(&mut h, "Offen.", "Auf.");
    h.state.save().unwrap();
    assert_eq!(
        fs::read_to_string(folder.0.join("words/fr.bswords")).unwrap(),
        french
    );
    assert_eq!(folder.table("de").texts["door.open"].text, "Auf.");
}

#[test]
fn a_large_game_stays_quick() {
    let folder = Folder::with_texts("large");
    let mut tables = [Table::new(language("en")), Table::new(language("de"))];
    tables[0].source = true;
    for number in 0..20_000 {
        let key = format!("item.{number:05}");
        tables[0]
            .set(&key, &format!("Item {number}"), None)
            .unwrap();
        if number % 10 > 0 {
            let from = format!("Item {number}");
            let text = format!("Ding {number}");
            tables[1].set(&key, &text, Some(&from)).unwrap();
        }
    }
    for table in &tables {
        let path = folder.0.join(format!("words/{}.bswords", table.language));
        fs::write(path, table.to_json().unwrap()).unwrap();
    }
    let mut h = open(&folder);
    assert_eq!(h.state.found().languages[&language("de")].missing, 2000);
    // The thread may still be at work. These frames do not wait for it.
    let mut longest = Duration::ZERO;
    for number in 0..20 {
        let key = format!("item.{number:05}");
        h.state.choose(Chosen::Text(key));
        let start = Instant::now();
        h.frame();
        longest = longest.max(start.elapsed());
    }
    println!("longest frame with 20 000 texts: {longest:?}");
    assert!(longest < Duration::from_millis(500), "{longest:?}");
}

/// In the middle of the level editor there is not much more room.
#[test]
fn little_room_is_enough_for_the_bar() {
    let folder = Folder::with_texts("narrow");
    let mut h = open(&folder);
    h.resize([860.0, 500.0]);
    h.settle();
    let find = h.find(Role::TextInput, "Find").rect;
    for button in ["Add Text", "Export…", "Import…"] {
        let at = h.find(Role::Button, button).rect;
        assert_eq!(
            at.center().y,
            find.center().y,
            "{button} is in the same line"
        );
    }
    let count = format!("{} texts", h.state.listed().len());
    let below = h.find(Role::Label, &count).rect;
    assert!(below.top() > 460.0 && below.height() < 20.0, "{below}");
}
