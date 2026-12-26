//! Texts in the language of the player, as scripts ask for them.

mod common;

use std::sync::Arc;

use common::*;
use game_script::{ScriptValue, Side, headless::HeadlessGame};
use words::{Book, Language, Reader, Table};

fn reader(language: &str) -> Reader {
    let tables = [
        r#"{ "format": "game-words", "version": 1, "language": "en", "source": true, "texts": {
            "found": "{who} found {count, plural, one {# {what}} other {# {what}s}}.",
            "coin": "coin", "sword": "sword" } }"#,
        r#"{ "format": "game-words", "version": 1, "language": "de", "texts": {
            "found": "{who} hat {count, plural, one {# {what}} other {# {what}n}} gefunden.",
            "coin": "Münze" } }"#,
    ];
    let tables = tables.map(|json| Table::from_json(json).unwrap());
    let book = Arc::new(Book::new(tables).unwrap());
    Reader::new(book, Some(Language::new(language).unwrap()))
}

fn shown(game: &HeadlessGame, id: &str) -> String {
    let world = game.world();
    world.words.show(&world.texts[id].text).into_owned()
}

#[test]
fn a_text_follows_the_language_of_whoever_reads_it() {
    let mut game = single(
        r#"
        function start()
            local coins = text.get("found", { who = "Ada", count = 3, what = text.get("coin") })
            ui.text("coins", "! " .. coins)
            save.set("last", coins)
            print(type(coins), coins)
            print(text.has("found"), text.has("lost"))
        end
        "#,
    );
    game.parts().1.words = reader("en");
    steps(&mut game, 1);
    no_faults(&mut game);
    assert_eq!(shown(&game, "coins"), "! Ada found 3 coins.");
    let expected = ["string Ada found 3 coins.", "true false"];
    assert_eq!(printed(&game), expected, "the log has words, too");
    game.parts().1.words = reader("de");
    assert_eq!(shown(&game, "coins"), "! Ada hat 3 Münzen gefunden.");
}

#[test]
fn a_menu_for_languages_can_be_made() {
    let mut game = single(
        r#"
        function start()
            for _, language in text.languages() do
                print(language.code, language.name, math.round(language.done * 100))
            end
            text.set_language("de")
            print(text.language(), text.plain(text.get("coin")), #text.plain("abc"))
            text.set_language()
            print(text.language(), text.plain(text.get("coin")))
            print(pcall(text.set_language, "fr"))
        end
        "#,
    );
    game.parts().1.words = reader("en");
    steps(&mut game, 1);
    no_faults(&mut game);
    let printed = printed(&game);
    let expected = ["en English 100", "de Deutsch 67", "de Münze 3", "en coin"];
    assert_eq!(printed[..4], expected);
    assert!(printed[4].contains("there is no language `fr` in this game, only en, de"));
}

#[test]
fn a_message_of_its_own_uses_the_numbers_of_the_language() {
    let mut game = single(
        r#"function start() ui.text("n", text.format("{n, number} / {all, list}", { n = 1234.5, all = { "a", "b" } })) end"#,
    );
    game.parts().1.words = reader("en");
    steps(&mut game, 1);
    no_faults(&mut game);
    assert_eq!(shown(&game, "n"), "1,234.5 / a and b");
    game.parts().1.words = reader("de");
    assert_eq!(shown(&game, "n"), "1.234,5 / a und b");
}

#[test]
fn mistakes_are_named() {
    for (source, problem) in [
        (r#"text.get("two words")"#, "a key cannot be `two words`"),
        (r#"text.get("a", { 1, 2 })"#, "the values need names"),
        (
            r#"text.get("a", { who = entity })"#,
            "the value `who` must be a number, a text",
        ),
        (
            r#"text.get("a", { n = 0 / 0 })"#,
            "the value `n` must be a finite number",
        ),
        (
            r#"text.get("a", { n = { { 1 } } })"#,
            "the value `n` must be",
        ),
        (r#"text.format("{n, plural, one {x}}", { n = 1 })"#, "other"),
    ] {
        let mut game = single(&format!("function start() {source} end"));
        steps(&mut game, 1);
        let fault = fault(&mut game).to_string();
        assert!(fault.contains(problem), "{source}: {fault}");
    }
}

/// A text is the same on every computer, and so may decide things. Its words are not.
#[test]
fn a_server_has_keys_and_no_words() {
    let source = r#"
        function start()
            save.set("key", text.get("coin"))
            save.set("words", pcall(text.plain, text.get("coin")))
            save.set("now", pcall(text.language))
        end
    "#;
    let mut game = single(source);
    game.parts().1.side = Side {
        server: true,
        shows: false,
    };
    steps(&mut game, 1);
    no_faults(&mut game);
    let saved = &game.world().saved;
    let live = words::live("coin", &Default::default());
    assert_eq!(saved["key"], ScriptValue::Text(live));
    assert_eq!(saved["words"], ScriptValue::Bool(false));
    assert_eq!(saved["now"], ScriptValue::Bool(false));
}
