//! A game in several languages: what the player reads, sees and hears, and what stays the same.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use game_runtime::world::{
    Cover, CoverScreen, Game, GameOptions, LanguageChoice, Overlay, Package, Player, Project,
    Saves, Show, Source, check_words, export, export_words, import_and_save, rehearse, smoke,
    words_report,
};
use game_script::{GameHost as _, ScriptValue};
use gpu::scene::SceneCapture;
use words::{Book, Language, Table};

use crate::sound::{goertzel_left, offline_speaker, render_steps, wav_sine};
use crate::support::{Folder, step, wait};

const EN: &str = r#"{ "format": "game-words", "version": 1, "language": "en", "source": true, "texts": {
    "keys": "{count, plural, one {# key} other {# keys}}",
    "menu.go": "Go on", "menu.title": "Pause", "sign": "This way",
    "guard": "Guard", "guard.halt": "Halt!"
} }"#;
const DE: &str = r#"{ "format": "game-words", "version": 1, "language": "de", "texts": {
    "keys": "{count, plural, one {# Schlüssel} other {# Schlüssel}}",
    "menu.go": "Weiter", "menu.title": "Pause", "sign": "Hier entlang",
    "guard": "Wache", "guard.halt": "Stehen bleiben!"
} }"#;
const HE: &str = r#"{ "format": "game-words", "version": 1, "language": "he", "texts": {
    "sign": "לכאן"
} }"#;

const SCRIPT: &str = r#"
function start()
    ui.text("keys", text.get("keys", { count = save.get("found") or 3 }))
    ui.open("sign")
    save.set("last", text.get("keys", { count = 2 }))
    entity:set("before", text.plain(save.get("noted") or ""))
end
function on_event(name, data)
    if name == "speak" then text.set_language(data)
    elseif name == "note" then save.set("noted", text.get("sign"))
    elseif name == "menu" then ui.menu("pause", text.get("menu.title"), { text.get("menu.go") })
    elseif name == "tone" then audio.play("tone", { loop = true }) end
end
"#;

const SIGN: &str = r#"{ "format": "game-screen", "version": 1, "root": { "kind": "column", "align": "start",
    "children": [
        { "kind": "label", "name": "label", "text": { "key": "sign" } },
        { "kind": "image", "name": "arrow", "picture": "arrow.png" }
    ] } }"#;

fn png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let rgba = color.repeat((width * height) as usize);
    mediaio::png::export_rgba_png_bytes(width, height, &rgba).unwrap()
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

/// A game with a sign, a picture on it and a sound. German has the last two for itself.
fn project(name: &str) -> (Folder, PathBuf) {
    let folder = Folder::new(&format!("words-{name}"));
    for (language, text) in [("en", EN), ("de", DE), ("he", HE)] {
        folder.write(&format!("words/{language}.bswords"), text.as_bytes());
    }
    folder.write("talk.luau", SCRIPT.as_bytes());
    folder.write("ui/sign.bsui", SIGN.as_bytes());
    folder.write("ui/arrow.png", &png(40, 20, RED));
    folder.write("words/de/ui/arrow.png", &png(90, 20, BLUE));
    folder.write("tone.wav", &wav_sine(440.0, 48_000, 0.5));
    folder.write("words/de/tone.wav", &wav_sine(880.0, 48_000, 0.5));
    let level = folder.level(
        "gate",
        &[
            ("talk", "talk.luau"),
            ("sign", "ui/sign.bsui"),
            ("arrow", "ui/arrow.png"),
            ("tone", "tone.wav"),
        ],
        "entity 1 \"Camera\"\n  position 0 0 10\n  camera fov 60 near 0.1 far 100\n\
         entity 2 \"Talker\"\n  script talk\n",
    );
    (folder, level)
}

fn play(level: &Path, options: GameOptions) -> Game {
    let mut game = Game::new(Project::open(level).unwrap(), options).unwrap();
    game.set_window(1280, 720);
    step(&mut game);
    game.frame(0.0).unwrap();
    game
}

fn in_language(code: &str) -> GameOptions {
    GameOptions {
        language: LanguageChoice::just(code).unwrap(),
        ..GameOptions::default()
    }
}

/// What can be read, without what changes only the look.
fn read(game: &Game) -> Vec<String> {
    let shown = game.world().screen().ui().shown();
    let texts = shown.into_iter().map(|shown| shown.text);
    texts.filter(|text| !text.is_empty()).collect()
}

fn tell(game: &mut Game, name: &str, data: Option<&str>) {
    let event = game_script::Event {
        name: name.to_owned(),
        data: data.map(|text| ScriptValue::Text(text.to_owned())),
        sender: None,
        everywhere: false,
    };
    game.send_event(None, event);
    wait(game, 2);
    game.frame(0.0).unwrap();
}

fn refused(level: &Path) -> String {
    match Project::open(level) {
        Ok(_) => panic!("this project should not open"),
        Err(error) => error,
    }
}

#[test]
fn everything_on_the_screen_follows_the_language() {
    let (_folder, level) = project("follows");
    let mut game = play(&level, GameOptions::default());
    let english = ["This way", "3 keys"];
    assert_eq!(read(&game), english);
    tell(&mut game, "menu", None);
    assert_eq!(read(&game), ["Pause", "Go on", "This way", "3 keys"]);
    // From outside, without a step in between: also what is open follows.
    game.set_language(Some("de")).unwrap();
    assert_eq!(
        read(&game),
        ["Pause", "Weiter", "Hier entlang", "3 Schlüssel"]
    );
    // From a script, to one that lacks most texts and is read from the right.
    let left = game.world().screen().ui().rect("sign", "label").unwrap();
    tell(&mut game, "speak", Some("he"));
    assert_eq!(read(&game), ["Pause", "Go on", "לכאן", "3 keys"]);
    let right = game.world().screen().ui().rect("sign", "label").unwrap();
    assert_eq!(left[0], 0.0, "{left:?}");
    assert!((right[0] + right[2] - 1280.0).abs() < 1.0, "{right:?}");
    let error = game.set_language(Some("fr")).unwrap_err();
    assert!(error.contains("no language `fr`"), "{error}");
    assert!(error.contains("en, de, he"), "{error}");
    assert_eq!(game.world().reader().language().as_str(), "he");
}

#[test]
fn a_language_brings_its_own_pictures() {
    let (_folder, level) = project("pictures");
    let mut game = play(&level, GameOptions::default());
    let size = |game: &Game| game.world().screen().ui().image_size("arrow");
    assert_eq!(size(&game), Some([40, 20]));
    game.set_language(Some("de")).unwrap();
    assert_eq!(
        size(&game),
        Some([90, 20]),
        "an open screen makes room for it"
    );
    game.set_language(Some("he")).unwrap();
    assert_eq!(size(&game), Some([40, 20]));
    // The level is the same for everybody, and starting in German is the same as going there.
    let other = play(&level, in_language("de"));
    assert_eq!(size(&other), Some([90, 20]));
    assert_eq!(other.checksum(), game.checksum());
}

#[test]
fn the_picture_on_the_screen_is_that_of_the_language() {
    let (_folder, level) = project("drawn");
    let mut capture = SceneCapture::new().unwrap();
    let mut game = play(&level, GameOptions::default());
    let mut show = Show::default();
    let mut overlay = Overlay::default();
    let mut color = |game: &Game| {
        let ctx = capture.renderer().context().clone();
        let format = capture.format();
        show.sync(game, capture.renderer_mut()).unwrap();
        let image = show.frame(&game.picture(), 0.0, |frame| {
            capture.capture_with(frame, 1280, 720, |image, size| {
                overlay.draw(game, &ctx, format, image, size)
            })
        });
        assert_eq!(overlay.take_notes(), [""; 0]);
        let rect = game.world().screen().ui().rect("sign", "arrow").unwrap();
        let [x, y, width, height] = rect.map(|v| v as u32);
        image.unwrap().pixel(x + width / 2, y + height / 2)
    };
    let [r, _, b] = color(&game);
    assert!(r > 200 && b < 50, "red {r} blue {b}");
    game.set_language(Some("de")).unwrap();
    let [r, _, b] = color(&game);
    assert!(r < 50 && b > 200, "red {r} blue {b}");
}

#[test]
fn a_language_brings_its_own_sounds_and_what_plays_goes_on() {
    let (_folder, level) = project("sounds");
    let mut game = play(&level, GameOptions::default());
    let mut speaker = offline_speaker(0.0);
    tell(&mut game, "tone", None);
    let heard = |game: &mut Game, speaker: &mut _| {
        let pcm = render_steps(game, speaker, 30);
        [440.0, 880.0].map(|tone| goertzel_left(&pcm, tone) > 0.05)
    };
    assert_eq!(heard(&mut game, &mut speaker), [true, false]);
    game.set_language(Some("de")).unwrap();
    assert_eq!(heard(&mut game, &mut speaker), [true, false]);
    tell(&mut game, "tone", None);
    assert_eq!(heard(&mut game, &mut speaker), [true, true]);
}

#[test]
fn saved_games_keep_the_key_and_not_the_words() {
    let (folder, level) = project("saves");
    let user = folder.0.join("user");
    let options = |code: &str| GameOptions {
        saves: Saves::open(&user, "main").unwrap(),
        ..in_language(code)
    };
    let mut game = play(&level, options("de"));
    tell(&mut game, "note", None);
    game.save().unwrap();
    drop(game);
    let file = fs::read_to_string(user.join("saves/main.bssave")).unwrap();
    assert!(!file.contains("Hier entlang"), "{file}");
    let game = play(&level, options("en"));
    let talker = game.world().find_by_name("Talker").unwrap();
    let before = game.world().property(talker, "before");
    assert_eq!(before, Some(ScriptValue::Text("This way".into())));
}

#[test]
fn the_choice_of_a_player_is_kept_beside_the_saved_games() {
    let (folder, level) = project("choice");
    let user = folder.0.join("user");
    let start = || {
        let options = GameOptions {
            language: LanguageChoice::of_player(&user),
            ..GameOptions::default()
        };
        play(&level, options)
    };
    let language = |game: &Game| game.world().reader().language().to_string();
    let mut game = start();
    // That of the computer, whichever it is here.
    let usual = language(&game);
    tell(&mut game, "speak", Some("he"));
    assert_eq!(
        fs::read_to_string(user.join("language.txt")).unwrap(),
        "he\n"
    );
    assert_eq!(language(&start()), "he");
    // Whoever tries a language does not change what the player chose.
    let mut game = play(&level, in_language("de"));
    tell(&mut game, "speak", Some("en"));
    assert_eq!(language(&start()), "he");
    let mut game = start();
    game.set_language(None).unwrap();
    assert_eq!(language(&game), usual);
    assert!(!user.join("language.txt").exists());
    // A file that somebody broke is no reason not to play.
    fs::write(user.join("language.txt"), "\0?!").unwrap();
    assert_eq!(language(&start()), usual);
}

#[test]
fn lines_of_cutscenes_are_in_the_language() {
    let folder = Folder::new("words-scene");
    for (language, text) in [("en", EN), ("de", DE)] {
        folder.write(&format!("words/{language}.bswords"), text.as_bytes());
    }
    let scene = r#"{ "format": "sequence", "version": 1, "length": 5, "lines": [
        { "at": 0, "length": 4, "who": { "key": "guard" }, "text": { "key": "guard.halt" } },
        { "at": 0, "length": 4, "text": "..." }
    ] }"#;
    folder.write("halt.bsseq", scene.as_bytes());
    folder.write("go.luau", b"function start() entity:play_sequence() end");
    let level = folder.level(
        "gate",
        &[("halt", "halt.bsseq"), ("go", "go.luau")],
        "entity 1 \"Scene\"\n  sequence halt\n  script go\n",
    );
    let mut game = play(&level, GameOptions::default());
    wait(&mut game, 5);
    game.frame(0.0).unwrap();
    assert_eq!(read(&game), ["Guard: Halt!", "..."]);
    game.set_language(Some("de")).unwrap();
    assert_eq!(read(&game), ["Wache: Stehen bleiben!", "..."]);
    // An editor shows the same without a game.
    let table = |json: &str| Table::from_json(json).unwrap();
    let book = Arc::new(Book::new([table(EN), table(DE)]).unwrap());
    let german = Language::new("de").unwrap();
    let live = |key: &str| words::live(key, &Default::default());
    let shown = |who: Option<String>, text: &str| {
        let cover = Cover {
            lines: vec![(who, text.to_owned())],
            ..Cover::default()
        };
        let mut screen = CoverScreen::default();
        assert!(screen.speak(&book, Some(&german)));
        assert!(!screen.speak(&book, Some(&german)), "it speaks it already");
        screen.show(&cover, [1280.0, 720.0]);
        screen.paint().0.clone()
    };
    let expected = shown(None, "Wache: Stehen bleiben!");
    assert!(!expected.quads.is_empty());
    assert_eq!(shown(Some(live("guard")), &live("guard.halt")), expected);

    let project = Project::open(&level).unwrap();
    let (problems, _) = check_words(&project).unwrap();
    let undefined = problems.iter().filter(|p| p.trouble.is_error()).count();
    assert_eq!(undefined, 0, "{problems:?}");
}

#[test]
fn a_rehearsal_can_be_in_another_language() {
    let (folder, level) = project("rehearsal");
    let file = folder.0.join("play.txt");
    let run = |text: &str| {
        fs::write(&file, text).unwrap();
        rehearse(Source::Level(&level), &file)
    };
    run("wait 2\nexpect reads \"This way\"\nlanguage de\nexpect reads \"Hier entlang\"").unwrap();
    let error = run("wait 2\nlanguage fr").unwrap_err();
    assert!(
        error.contains("line 2") && error.contains("`fr`"),
        "{error}"
    );
}

#[test]
fn a_package_takes_the_languages_along() {
    let (folder, level) = project("package");
    let font = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../platform/text/assets/fonts/Inter-SemiBold.ttf"
    );
    folder.write("fonts/hebrew.ttf", &fs::read(font).unwrap());
    let own = HE.replace("\"texts\"", "\"fonts\": [\"fonts/hebrew.ttf\"], \"texts\"");
    folder.write("words/he.bswords", own.as_bytes());
    let player = Player {
        program: PathBuf::from(env!("CARGO_BIN_EXE_broadsword-game")),
        sdl3: None,
        pictures: false,
    };
    let target = folder.0.join("out/game");
    let project = Project::open(&level).unwrap();
    let package = export(&project, &target, "words", &player).unwrap();
    let paths: Vec<&str> = package.paths().collect();
    for path in [
        "words/en.bswords",
        "words/de.bswords",
        "words/he.bswords",
        "words/de/ui/arrow.png",
        "words/de/tone.wav",
        "fonts/hebrew.ttf",
    ] {
        assert!(paths.contains(&path), "{path} is not in {paths:?}");
    }
    let manifest = target.join("export_manifest.json");
    smoke(Source::Package(&manifest), 5).unwrap();
    let game = Game::new(package.project().unwrap(), in_language("de")).unwrap();
    assert_eq!(game.world().screen().ui().image_size("arrow"), None);
    // Texts are looked at when the game starts, like the levels.
    fs::write(
        target.join("words/de.bswords"),
        EN.replace("\"en\"", "\"de\""),
    )
    .unwrap();
    let package = Package::open(&manifest).unwrap();
    let error = package.project().unwrap_err();
    assert!(error.contains("words/de.bswords"), "{error}");
}

#[test]
fn mistakes_in_the_folder_are_named_with_their_file() {
    let (folder, level) = project("wrong");
    let file = |name: &str| folder.0.join("words").join(name);
    let try_it = |name: &str, text: &str, why: &str| {
        let old = fs::read(file(name)).ok();
        folder.write(&format!("words/{name}"), text.as_bytes());
        let error = refused(&level);
        let short = Path::new(name).file_name().unwrap().to_str().unwrap();
        assert!(error.contains(short) && error.contains(why), "{error}");
        match old {
            Some(old) => fs::write(file(name), old).unwrap(),
            None => fs::remove_file(file(name)).unwrap(),
        }
    };
    try_it("de.bswords", "{", "");
    try_it("de.bswords", EN, "belong into en.bswords");
    try_it(
        "fr.bswords",
        &DE.replace("\"de\"", "\"fr\"")
            .replace("\"texts\"", "\"source\": true, \"texts\""),
        "source",
    );
    let font = DE.replace("\"texts\"", "\"fonts\": [\"../a.ttf\"], \"texts\"");
    try_it("de.bswords", &font, "no font `../a.ttf`");
    Project::open(&level).unwrap();

    // A script decides how the game goes, so it cannot be another one for some.
    folder.write("words/de/talk.luau", b"");
    let error = Game::new(Project::open(&level).unwrap(), in_language("de")).unwrap_err();
    assert!(
        error.contains("only pictures, sounds and screens"),
        "{error}"
    );
    let mut game = play(&level, GameOptions::default());
    let error = game.set_language(Some("de")).unwrap_err();
    assert!(error.contains("only pictures"), "{error}");
    assert_eq!(read(&game), ["This way", "3 keys"], "nothing has changed");
    let error = Project::open(&level).unwrap().check("gate").unwrap_err();
    assert!(error.contains("only pictures"), "{error}");
    fs::remove_file(file("de/talk.luau")).unwrap();

    // One that cannot be read changes nothing.
    let mut game = play(&level, GameOptions::default());
    fs::remove_file(file("de/ui/arrow.png")).unwrap();
    let error = game.set_language(Some("de")).unwrap_err();
    assert!(error.contains("words/de/ui/arrow.png"), "{error}");
    assert_eq!(read(&game), ["This way", "3 keys"]);
    fs::create_dir(file("fr")).unwrap();
    assert!(refused(&level).contains("no file fr.bswords"));
}

#[test]
fn texts_go_to_translators_and_come_back() {
    let (folder, level) = project("exchange");
    let open = || Project::open(&level).unwrap();
    let (report, bad) = words_report(&open()).unwrap();
    assert_eq!(bad, 0, "{report}");
    assert!(
        report.contains("en (English): 6 texts, 0 missing"),
        "{report}"
    );
    assert!(
        report.contains("de (Deutsch): 6 texts, 0 missing"),
        "{report}"
    );
    assert!(
        report.contains("he (עברית): 1 texts, 5 missing"),
        "{report}"
    );
    assert!(
        report.contains("en: `guard` is not used anywhere"),
        "{report}"
    );

    // A new language begins with a file for whoever translates.
    let po = folder.0.join("fr.po");
    export_words(&open().languages.book, "words game", &po).unwrap();
    let text = fs::read_to_string(&po).unwrap();
    let text = text.replace(
        "msgid \"This way\"\nmsgstr \"\"",
        "msgid \"This way\"\nmsgstr \"Par ici\"",
    );
    fs::write(&po, text).unwrap();
    let received = import_and_save(&open(), &po).unwrap();
    assert_eq!((received[0].1.changed, received[0].1.empty), (1, 5));
    let mut game = play(&level, in_language("fr"));
    assert_eq!(read(&game)[0], "Par ici");

    // All at once in a spreadsheet.
    let csv = folder.0.join("all.csv");
    export_words(&open().languages.book, "words game", &csv).unwrap();
    let text = fs::read_to_string(&csv)
        .unwrap()
        .replace("Hier entlang", "Da lang");
    fs::write(&csv, text).unwrap();
    import_and_save(&open(), &csv).unwrap();
    game.set_language(Some("de")).unwrap();
    assert_eq!(
        read(&game)[0],
        "Hier entlang",
        "a running game keeps its texts"
    );
    assert_eq!(read(&play(&level, in_language("de")))[0], "Da lang");

    // A changed text of the source makes its translations old.
    folder.write(
        "words/en.bswords",
        EN.replace("This way", "That way").as_bytes(),
    );
    let (report, _) = words_report(&open()).unwrap();
    assert!(
        report.contains("de: `sign` was translated from an older text"),
        "{report}"
    );
    let wrong = export_words(
        &open().languages.book,
        "words game",
        &folder.0.join("en.po"),
    )
    .unwrap_err();
    assert!(wrong.contains("written in en first"), "{wrong}");
}

#[test]
fn the_program_checks_texts() {
    let (folder, level) = project("program");
    let run = || {
        let mut program = Command::new(env!("CARGO_BIN_EXE_broadsword-game"));
        let out = program
            .arg("--level")
            .arg(&level)
            .arg("--check-words")
            .output();
        let out = out.unwrap();
        let said = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8(said).unwrap())
    };
    let (fine, said) = run();
    assert!(fine, "{said}");
    // A value that the script does not give would be seen by players.
    folder.write(
        "words/de.bswords",
        DE.replace("{count,", "{cuont,").as_bytes(),
    );
    let (fine, said) = run();
    assert!(
        !fine && said.contains("`keys`") && said.contains("cuont"),
        "{said}"
    );
}

#[test]
fn keys_and_buttons_are_called_as_in_the_language() {
    let (folder, _) = project("keys");
    folder.write(
        "keys.luau",
        b"function start() for _, c in input.controls('jump', 'keyboard') do entity:set('jump', c.label) end end",
    );
    let level = folder.level(
        "keys",
        &[("keys", "keys.luau")],
        "entity 1 \"Keys\"\n  script keys\n",
    );
    for (code, name) in [("en", "Space"), ("de", "Leertaste")] {
        let game = play(&level, in_language(code));
        let label = game.world().property(1, "jump");
        assert_eq!(label, Some(ScriptValue::Text(name.into())));
    }
}
