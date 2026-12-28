//! Players at different computers who read different languages.

use game_runtime::world::LanguageChoice;

use super::*;

const WORDS: [(&str, &str); 2] = [
    (
        "en",
        r#"{ "format": "game-words", "version": 1, "language": "en", "source": true, "texts": {
            "found": "{who} found {count, plural, one {# key} other {# keys}}" } }"#,
    ),
    (
        "de",
        r#"{ "format": "game-words", "version": 1, "language": "de", "texts": {
            "found": "{who} hat {count, plural, one {# Schlüssel} other {# Schlüssel}} gefunden" } }"#,
    ),
];

/// Says what somebody found, once to everybody and once as a property that is replicated.
const NEWS: &str = r#"
replicate({ news = "all" })
calls({ tell = { to = "all", args = { "string" }, run = function(news) ui.text("told", news) end } })
function start() entity:set("news", "") end
function on_event(name)
    if name == "found" then
        local news = text.get("found", { who = "Ada", count = 3 })
        entity:set("news", news)
        entity:call("tell", news)
    end
end
function frame_update() ui.text("news", entity:get("news") or "") end
"#;

fn table(name: &str) -> Table {
    Table::build(
        name,
        no_line(),
        NetSettings::default(),
        Some("Host"),
        |folder| {
            for (language, text) in WORDS {
                folder.write(&format!("words/{language}.bswords"), text.as_bytes());
            }
            let assets = write_scripts(folder, &[("rules", RULES), ("hero", HERO), ("news", NEWS)]);
            let body = arena("entity 1 \"News\"\n  position 0 4 0\n  script news\n");
            folder.level("arena", &pairs(&assets), &body)
        },
    )
}

fn read(game: &Game) -> Vec<String> {
    let shown = game.world().screen().ui().shown();
    let texts = shown.into_iter().map(|shown| shown.text);
    texts.filter(|text| !text.is_empty()).collect()
}

#[test]
fn everybody_reads_their_own_language() {
    let mut table = table("languages");
    let german = table.join(1);
    let english = table.join(2);
    table.guests[german].set_language(Some("de")).unwrap();
    table.all_playing();
    let event = game_script::Event {
        name: "found".to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    table.server.send_event(Some(1), event);
    table.wait(30);
    let words = ["Ada found 3 keys"; 2];
    assert_eq!(read(&table.server), words);
    assert_eq!(read(&table.guests[english]), words);
    assert_eq!(
        read(&table.guests[german]),
        ["Ada hat 3 Schlüssel gefunden"; 2]
    );
    // The game itself is the same for all of them.
    same_world(&table.server, &table.guests[german]);
    // What was said before follows too.
    table.guests[german].set_language(Some("en")).unwrap();
    table.guests[english].set_language(Some("de")).unwrap();
    assert_eq!(read(&table.guests[german]), words);
    assert_eq!(
        read(&table.guests[english]),
        ["Ada hat 3 Schlüssel gefunden"; 2]
    );
}

#[test]
fn what_the_engine_says_about_the_line_is_in_the_language() {
    let mut table = table("engine-words");
    let role = join_role(&table.net, 20, 1);
    let options = GameOptions {
        language: LanguageChoice::just("de").unwrap(),
        ..options(role)
    };
    let mut guest = Game::new(Project::open(&table.level).unwrap(), options).unwrap();
    guest.frame(STEP).unwrap();
    assert_eq!(
        guest.notice().as_deref(),
        Some("Verbindung wird hergestellt …")
    );
    table.guests.push(guest);
    table.all_playing();
    assert_eq!(table.guests[0].notice(), None);
    table.server.leave();
    table.until(300, "the end", |table| {
        matches!(table.guests[0].connection(), Connection::Ended(_))
    });
    let last = table.guests[0].notice().unwrap();
    assert_eq!(
        last,
        "Die Verbindung wurde beendet: der Server wurde angehalten"
    );
    assert!(read(&table.guests[0]).contains(&last));
}
