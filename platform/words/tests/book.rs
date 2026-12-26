//! Reading the texts of a game in one language and in another.

use std::collections::BTreeMap;
use std::sync::Arc;

use words::{
    Book, Entry, Language, Message, Problem, Reader, Table, Trouble, Value, check, live,
    uses_in_code,
};

fn language(tag: &str) -> Language {
    Language::new(tag).unwrap()
}

fn table(tag: &str, texts: &[(&str, &str)]) -> Table {
    let mut table = Table::new(language(tag));
    for (key, text) in texts {
        table.set(key, text, None).unwrap();
    }
    table
}

fn source(tag: &str, texts: &[(&str, &str)]) -> Table {
    Table {
        source: true,
        ..table(tag, texts)
    }
}

fn values(values: &[(&str, Value)]) -> BTreeMap<String, Value> {
    let values = values
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()));
    values.collect()
}

fn book() -> Book {
    Book::new([
        source(
            "en",
            &[
                ("hello", "Hello, {name}!"),
                ("keys", "{count, plural, one {# key} other {# keys}}"),
                ("found", "{who} found {what}."),
                ("price", "{coins, number}"),
                ("only", "Only here"),
            ],
        ),
        table(
            "de",
            &[
                ("hello", "Hallo, {name}!"),
                (
                    "keys",
                    "{count, plural, one {# Schlüssel} other {# Schlüssel}}",
                ),
                ("found", "{who} hat {what} gefunden."),
                ("price", "{coins, number}"),
                ("only", ""),
            ],
        ),
        table("de-AT", &[("hello", "Servus, {name}!")]),
    ])
    .unwrap()
}

fn reader(book: &Book, tag: &str) -> Reader {
    Reader::new(Arc::new(book.clone()), Some(language(tag)))
}

#[test]
fn a_text_on_its_way_is_read_by_everybody_in_their_own_language() {
    let keys = live("keys", &values(&[("count", 3.0.into())]));
    let text = live(
        "found",
        &values(&[("who", "Ann".into()), ("what", (&*keys).into())]),
    );
    let line = format!(
        "> {text} {}",
        live("hello", &values(&[("name", "Bo".into())]))
    );
    let book = book();
    assert_eq!(
        reader(&book, "en").show(&line),
        "> Ann found 3 keys. Hello, Bo!"
    );
    assert_eq!(
        reader(&book, "de-AT").show(&line),
        "> Ann hat 3 Schlüssel gefunden. Servus, Bo!"
    );
    assert_eq!(reader(&book, "de").show("plain {x} it's"), "plain {x} it's");
}

#[test]
fn what_is_missing_comes_from_nearby() {
    let book = book();
    let price = live("price", &values(&[("coins", 12345.6.into())]));
    // The words are German, and the number is as in Austria.
    assert_eq!(reader(&book, "de").show(&price), "12.345,6");
    assert_eq!(reader(&book, "de-AT").show(&price), "12\u{a0}345,6");
    // An empty text is none, and an English number is in an English text.
    assert_eq!(
        reader(&book, "de-AT").show(&live("only", &values(&[]))),
        "Only here"
    );
    assert_eq!(reader(&book, "fr").show(&price), "12,345.6");
    let fr = reader(&book, "fr");
    assert_eq!(fr.show(&live("what.is.this", &values(&[]))), "what.is.this");
    assert_eq!(fr.take_missing(), ["what.is.this"]);
    assert!(fr.take_missing().is_empty());

    let mut catalan = table("ca", &[]);
    catalan.falls_back_to = Some(language("es"));
    let spanish = table("es", &[("a", "uno")]);
    let book = Book::new([source("en", &[("a", "one")]), catalan, spanish]).unwrap();
    assert_eq!(reader(&book, "ca-ES").show(&live("a", &values(&[]))), "uno");
    let line: Vec<_> = book
        .line(&language("ca"))
        .iter()
        .map(Language::to_string)
        .collect();
    assert_eq!(line, ["ca", "es", "en"]);
    // Two that send each other around end at the source.
    let circle = |tag, to| Table {
        falls_back_to: Some(language(to)),
        ..table(tag, &[])
    };
    let book = Book::new([source("en", &[]), circle("fr", "it"), circle("it", "fr")]).unwrap();
    assert_eq!(book.line(&language("fr")).len(), 3);
}

#[test]
fn one_language_is_the_source() {
    assert_eq!(
        Book::new([table("ja", &[])]).unwrap().source().as_str(),
        "ja"
    );
    let none = Book::new([table("ja", &[]), table("de", &[])]);
    assert!(none.unwrap_err().contains("\"source\": true"));
    let two = Book::new([source("ja", &[]), source("de", &[])]);
    assert!(two.unwrap_err().contains("both de.bswords and ja.bswords"));
    let twice = Book::new([source("de", &[]), table("de", &[])]);
    assert!(twice.unwrap_err().contains("two files for the language de"));
    let book = book();
    let names: Vec<_> = book.languages().iter().map(|l| book.name(l)).collect();
    assert_eq!(names, ["English", "Deutsch", "Österreichisches Deutsch"]);
    // Without any files there is still a language, and keys can be seen.
    let empty = Reader::default();
    assert_eq!(empty.language().as_str(), "en");
    assert_eq!(empty.show(&live("a", &values(&[]))), "a");
}

#[test]
fn texts_of_the_engine_are_below_those_of_the_game() {
    let base = [
        table("en", &[("engine.wait", "Wait"), ("hello", "no")]),
        table("de", &[("engine.wait", "Warte")]),
        table("fr", &[("engine.wait", "Attends")]),
    ];
    let book = book().with_base(base).unwrap();
    let wait = live("engine.wait", &values(&[]));
    assert_eq!(reader(&book, "de-AT").show(&wait), "Warte");
    assert_eq!(reader(&book, "fr").show(&wait), "Attends");
    assert_eq!(reader(&book, "ja").show(&wait), "Wait");
    assert_eq!(
        reader(&book, "en").show(&live("hello", &values(&[("name", "x".into())]))),
        "Hello, x!"
    );
    // They do not make languages of the game, and nobody has to translate them.
    assert_eq!(book.languages().len(), 3);
    assert!(
        check(&book, None)
            .iter()
            .all(|p| !p.key.starts_with("engine"))
    );
    let japanese = Book::new([table("ja", &[("a", "あ")])]).unwrap();
    let japanese = japanese
        .with_base([table("en", &[("engine.wait", "Wait")])])
        .unwrap();
    assert_eq!(reader(&japanese, "ja").show(&wait), "Wait");
}

#[test]
fn others_cannot_make_a_text_endless() {
    let ten = "{a}{a}{a}{a}{a}{a}{a}{a}{a}{a}";
    let book = Book::new([source("en", &[("ten", ten)])]).unwrap();
    let mut text = "x".to_owned();
    for _ in 0..40 {
        text = live("ten", &values(&[("a", Value::Text(text))]));
    }
    let begun = std::time::Instant::now();
    let shown = Reader::new(Arc::new(book), None).show(&text).into_owned();
    assert!(shown.len() < 1 << 20, "{}", shown.len());
    assert!(begun.elapsed().as_secs() < 5, "{:?}", begun.elapsed());
}

#[test]
fn languages_for_finding_mistakes() {
    let book = book();
    assert!(book.has(&language("en-XA")) && !book.has(&language("fr")));
    let keys = live("keys", &values(&[("count", 2.0.into())]));
    let long = reader(&book, "en-XA").show(&keys).into_owned();
    assert!(
        long.starts_with("[2 ķéýš ") && long.ends_with("~]"),
        "{long}"
    );
    let turned = reader(&book, "ar-XB").show(&keys).into_owned();
    assert_eq!(turned, "2 \u{202e}keys\u{202c}");
}

fn found(problems: &[Problem]) -> Vec<String> {
    problems.iter().map(ToString::to_string).collect()
}

#[test]
fn the_check_finds_what_is_wrong() {
    let mut english = source(
        "en",
        &[
            ("a.good", "{n, plural, =1 {one} other {#}} {who}"),
            ("a.new", "New"),
            ("a.old", "Now"),
            ("a.values", "{who} and {what}"),
            ("b.forms", "{n, plural, other {# things}}"),
            ("b.short", "Go"),
            ("item.sword", "Sword"),
            ("nowhere", "Nowhere"),
        ],
    );
    let short = Entry {
        most: 6,
        ..Entry::new("Go")
    };
    english.texts.insert("b.short".into(), short);
    let mut german = table(
        "de",
        &[
            ("a.good", "{n, plural, =1 {eins} other {#}} {who}"),
            ("a.values", "{who} und {wen}"),
            (
                "b.forms",
                "{n, plural, one {# Ding} two {# Dinge} other {# Dinge}}",
            ),
            ("b.short", "Losgehen"),
            ("item.sword", "Schwert}"),
            ("nowhere", "Nirgends"),
            ("gone", "Weg"),
        ],
    );
    german.set("a.old", "Früher", Some("Then")).unwrap();
    let polish = table(
        "pl",
        &[("b.forms", "{n, plural, one {# rzecz} other {# rzeczy}}")],
    );
    let british = table("en-GB", &[("a.new", "Newish")]);
    let austrian = table(
        "de-AT",
        &[("a.good", "{n, plural, =1 {ans} other {#}} {who}")],
    );
    let book = Book::new([english, german, polish, british, austrian]).unwrap();
    let code = "text.get(\"a.good\") text.get(\"a.new\") text.get(\"a.undefined\")\n\
                local x = { \"a.old\", \"a.values\", \"b.forms\", \"b.short\" } text.get(\"item.\" .. x)";
    let uses = [("scripts/a.luau".to_owned(), uses_in_code(code))];
    let problems = check(&book, Some(&uses));
    let of = |tag: &str| {
        let of = problems.iter().filter(|p| p.language == language(tag));
        found(&of.cloned().collect::<Vec<_>>())
    };
    assert_eq!(
        of("en"),
        [
            "en: `b.forms` lacks the form `one` of {n} that en has",
            "en: `a.undefined` is asked for in scripts/a.luau:1, but has no text",
            "en: `nowhere` is not used anywhere",
        ]
    );
    assert_eq!(
        of("de"),
        [
            "de: `a.new` is not translated",
            "de: `a.old` was translated from an older text",
            "de: `a.values` has {wen}, which the source does not have",
            "de: `b.forms` has the form `two`, which de never uses",
            "de: `b.short` has 8 letters, and there is room for 6",
            "de: `gone` is not in the source",
            "de: `item.sword` there is a `}` without its `{`; write '}' to show it (at letter 8)",
        ]
    );
    assert_eq!(of("pl").len(), 8);
    assert!(
        of("pl")[7].contains("lacks the form `few`, `many` of {n} that pl has"),
        "{:?}",
        of("pl")
    );
    assert_eq!(of("en-GB"), [""; 0]);
    assert_eq!(of("de-AT"), ["de-AT: `a.new` is not translated"]);
    let errors = problems.iter().filter(|p| p.trouble.is_error()).count();
    assert_eq!(errors, 3);
    let was = problems.iter().find_map(|p| match &p.trouble {
        Trouble::Outdated { was } => Some(was.as_str()),
        _ => None,
    });
    assert_eq!(was, Some("Then"));
}

#[test]
fn a_text_can_be_tried_with_values_that_matter() {
    let shown = |code: &str, text: &str| {
        let language = Language::new(code).unwrap();
        let mut table = Table::new(language.clone());
        table.source = true;
        table.set("a", text, None).unwrap();
        let reader = Reader::new(Arc::new(Book::new([table]).unwrap()), None);
        let examples = Message::read(text).unwrap().examples(&language, 6);
        let shown = examples.iter().map(|values| reader.get("a", values));
        shown.collect::<Vec<_>>()
    };
    let coins = "{n, plural, =0 {none} one {# coin} other {# coins}} for {who}";
    assert_eq!(
        shown("en", coins),
        ["none for who", "1 coin for who", "2 coins for who"]
    );
    let polish = "{n, plural, one {# moneta} few {# monety} many {# monet} other {# monety}}";
    assert_eq!(shown("pl", polish), ["1 moneta", "2 monety", "5 monet"]);
    let select = "{who, select, female {her} other {their}} {n, plural, other {# coins}}";
    assert_eq!(shown("en", select), ["her 5 coins", "their 5 coins"]);
    assert_eq!(shown("en", "{day, date, long}"), ["July 3, 2026"]);
    assert_eq!(shown("en", "plain"), ["plain"]);
}

#[test]
fn a_book_changes_in_an_editor() {
    let language = |code: &str| Language::new(code).unwrap();
    let mut book = Book::default();
    book.add(Table::new(language("fr"))).unwrap();
    assert_eq!(book.source(), &language("fr"));
    book.add(Table::new(language("de"))).unwrap();
    assert!(book.add(Table::new(language("de"))).is_err());
    for code in ["fr", "de"] {
        let table = book.table_mut(&language(code)).unwrap();
        assert_eq!(table.source, code == "fr");
        table.set("a", code, None).unwrap();
    }
    let before = book.clone();
    book.rename("a", "b").unwrap();
    assert_eq!(book.table(&language("de")).unwrap().texts["b"].text, "de");
    assert!(book.rename("b", "no good key").is_err());
    book.table_mut(&language("de"))
        .unwrap()
        .set("c", "x", None)
        .unwrap();
    assert!(book.rename("b", "c").is_err());
    assert_ne!(book, before);
    assert!(
        book.remove(&language("fr")).is_err(),
        "German comes from it"
    );
    book.remove(&language("de")).unwrap();
    book.remove(&language("fr")).unwrap();
    assert!(book.is_empty());
}
