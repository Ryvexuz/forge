//! Files that go to translators and come back.

use words::{Book, Entry, Language, Table, check, read_csv, read_po, write_csv, write_po};

fn language(tag: &str) -> Language {
    Language::new(tag).unwrap()
}

fn english() -> Table {
    let mut table = Table::new(language("en"));
    table.source = true;
    table
        .set("door", "The \"door\"\nis shut.\\\t", None)
        .unwrap();
    table
        .set("keys", "{n, plural, one {# key} other {# keys}}", None)
        .unwrap();
    table.set("start", "Start", None).unwrap();
    let quit = Entry {
        note: "On a button,\nso be short".into(),
        most: 8,
        ..Entry::new("Quit")
    };
    table.texts.insert("quit".into(), quit);
    table
}

fn german() -> Table {
    let mut table = Table::new(language("de"));
    let source = english();
    let from = |key: &str| source.texts[key].text.clone();
    table
        .set("door", "Die \"Tür\"\nist zu.\\\t", Some(&from("door")))
        .unwrap();
    table.set("quit", "Ende", Some("Exit")).unwrap();
    table
}

#[test]
fn a_po_file_has_everything_a_translator_needs() {
    let po = write_po("my_game", &english(), &german());
    let expected = r##"msgid ""
msgstr ""
"Project-Id-Version: my_game\n"
"Language: de\n"
"MIME-Version: 1.0\n"
"Content-Type: text/plain; charset=UTF-8\n"
"Content-Transfer-Encoding: 8bit\n"
"X-Source-Language: en\n"

#: door
msgctxt "door"
msgid ""
"The \"door\"\n"
"is shut.\\\t"
msgstr ""
"Die \"Tür\"\n"
"ist zu.\\\t"

#: keys
#, icu-message-format
msgctxt "keys"
msgid "{n, plural, one {# key} other {# keys}}"
msgstr ""

#. On a button,
#. so be short
#. At most 8 letters.
#: quit
#, fuzzy
#| msgid "Exit"
msgctxt "quit"
msgid "Quit"
msgstr "Ende"

#: start
msgctxt "start"
msgid "Start"
msgstr ""
"##;
    assert_eq!(po, expected);

    // Nothing changes when it comes back as it was.
    let mut back = german();
    let received = read_po(&po, &english(), &mut back).unwrap();
    assert_eq!(back, german());
    assert_eq!((received.changed, received.same, received.empty), (0, 2, 2));
    assert_eq!(received.problems, [""; 0]);
}

#[test]
fn translations_come_in() {
    let po = write_po("my_game", &english(), &german());
    let filled = po
        .replace("other {# keys}}\"\nmsgstr \"\"", "other {# keys}}\"\nmsgstr \"{n, plural, one {# Schlüssel} \"\n\"other {# Schlüssel}}\"")
        .replace("#, fuzzy\n#| msgid \"Exit\"\n", "")
        .replace("\"Ende\"", "\"Beenden\"")
        .replace('\n', "\r\n");
    let mut table = german();
    let received = read_po(&filled, &english(), &mut table).unwrap();
    assert_eq!(
        (received.changed, received.same, received.empty),
        (2, 1, 1),
        "{received:?}"
    );
    assert_eq!(
        table.texts["keys"].text,
        "{n, plural, one {# Schlüssel} other {# Schlüssel}}"
    );
    assert_eq!(table.texts["quit"].text, "Beenden");
    let mut source = english();
    let book = |source: &Table| Book::new([source.clone(), table.clone()]).unwrap();
    let left: Vec<_> = check(&book(&source), None)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(left, ["de: `start` is not translated"]);

    // The source changed while the file was away: the translation is there, but somebody should
    // look at it.
    source.set("quit", "Leave", None).unwrap();
    let mut late = german();
    read_po(&filled, &source, &mut late).unwrap();
    assert_eq!(late.texts["quit"].text, "Beenden");
    assert_eq!(late.texts["quit"].from, "Quit");
}

#[test]
fn what_cannot_be_taken_is_said() {
    let mut table = german();
    let po = "msgid \"\"\nmsgstr \"Language: de\\n\"\n\n\
        msgid \"Start\"\nmsgstr \"Los\"\n\n\
        msgctxt \"gone\"\nmsgid \"x\"\nmsgstr \"y\"\n\n\
        msgctxt \"keys\"\nmsgid \"x\"\nmsgstr \"{n, plural\"\n\n\
        msgctxt \"door\"\nmsgid \"a\"\nmsgid_plural \"b\"\nmsgstr[0] \"c\"\nmsgstr[1] \"d\"\n\n\
        #~ msgctxt \"older\"\n#~ msgid \"x\"\n#~ msgstr \"y\"\n\n\
        msgid \"nobody\"\nmsgstr \"knows\"\n";
    let received = read_po(po, &english(), &mut table).unwrap();
    // A text without a key is known by its words.
    assert_eq!(
        (received.changed, table.texts["start"].text.as_str()),
        (1, "Los")
    );
    let parts = [
        "`gone`: the source does not have",
        "`keys`: `,` is missing after the kind",
        "plurals of gettext",
        "no `msgctxt`",
    ];
    assert_eq!(received.problems.len(), parts.len(), "{received:?}");
    for (problem, part) in received.problems.iter().zip(parts) {
        assert!(problem.contains(part), "{problem}");
    }
    for (po, part) in [
        (
            "msgid \"\"\nmsgstr \"Language: fr\\n\"\n",
            "it is for fr, not for de",
        ),
        ("msgid \"a", "line 1: the text in quotes has no end"),
        ("msgid", "line 1: there is nothing in quotes"),
        ("\n\"a\"", "line 2: a text stands alone"),
        ("msgfoo \"a\"", "`msgfoo` is not known"),
    ] {
        let error = read_po(po, &english(), &mut table).unwrap_err();
        assert!(error.contains(part), "{po}: {error}");
    }
}

#[test]
fn a_table_for_everybody() {
    let mut french = Table::new(language("fr"));
    french.set("start", " Début; fin", Some("Start")).unwrap();
    let mut book = Book::new([english(), german(), french.clone()]).unwrap();
    let csv = write_csv(&book);
    assert!(csv.starts_with("\u{feff}key,note,en,de,fr\r\n"));
    assert!(csv.contains("start,,Start,,\" Début; fin\"\r\n"), "{csv}");
    let back = read_csv(&csv, &mut book).unwrap();
    assert_eq!(back.len(), 2);
    assert_eq!(book.table(&language("fr")), Some(&french));
    // An old translation counts as new after somebody saw it next to the text that is there now.
    assert_eq!(
        (back[0].1.changed, back[0].1.same, back[0].1.empty),
        (1, 1, 2)
    );
    assert_eq!(
        book.table(&language("de")).unwrap().texts["quit"].from,
        "Quit"
    );

    // As a program in German writes it.
    let other = "Key;en;fr\n\"start\";Start;Démarrer\nquit;Quit;\"Quit\"\"ter\"\n";
    let back = read_csv(other, &mut book).unwrap();
    assert_eq!(back[0].1.changed, 2);
    assert_eq!(
        book.table(&language("fr")).unwrap().texts["quit"].text,
        "Quit\"ter"
    );
    for (csv, part) in [
        ("", "empty"),
        ("a,b\n", "no column `key`"),
        ("key,Deutsch\n", "no language is called"),
        ("key,ja\n", "the game has no language ja"),
        ("key,de\na,\"b", "no end"),
    ] {
        let error = read_csv(csv, &mut book).unwrap_err();
        assert!(error.contains(part), "{csv}: {error}");
    }
}
