//! What scripts say to each other over the line, sounds and animations.

use game_runtime::world::{NetSettings, SoundCommand};
use game_script::{Event, GameHost as _, ScriptValue};

use super::*;
use crate::support::key_and_door;

const BELL: &str = r#"
calls({
    ring = { to = "server", from = "anyone", args = { "number", "entity?" }, per_second = 5,
        run = function(from, count, who)
            print("ring", from, count, who)
            entity:call("rang", from, count)
            entity:call("echo", count + 1)
        end },
    lock = { to = "server", run = function(from) print("lock", from) end },
    rang = { to = "player", args = { "number" }, run = function(count) print("rang", count) end },
    echo = { to = "all", args = { "number" }, run = function(count) print("echo", count) end },
    shake = { to = "all", args = { "vector" }, reliable = false,
        run = function(at) print("shake", at) end },
})
function on_event(name, data)
    if name == "ring" then entity:call("ring", data, entity) end
    if name == "lock" then entity:call("lock") end
    if name == "shake" then for i = 1, 20 do entity:call("shake", vector.create(i, 0, 0)) end end
    if name == "hum" then hum = audio.play("hum", { loop = true }) end
    if name == "hush" then audio.stop(hum) end
    if name == "ping" then audio.play("hum", { at = vector.create(1, 2, 3), volume = 0.5 }) end
end
"#;

fn bell(name: &str, conditions: Conditions) -> Table {
    Table::build(name, conditions, NetSettings::default(), None, |folder| {
        let sound = std::fs::read(key_and_door().join("sounds/pickup.wav")).unwrap();
        folder.write("hum.wav", &sound);
        let mut assets = write_scripts(folder, &[("rules", RULES), ("hero", HERO), ("bell", BELL)]);
        assets.push(("hum".to_owned(), "hum.wav".to_owned()));
        let body = arena("entity 1 \"Bell\"\n  position 0 4 0\n  script bell\n");
        folder.level("arena", &pairs(&assets), &body)
    })
}

fn say(game: &mut Game, name: &str, data: Option<ScriptValue>) {
    let event = Event {
        name: name.to_owned(),
        data,
        sender: None,
        everywhere: false,
    };
    game.send_event(Some(1), event);
}

#[test]
fn calls_arrive_once_and_in_order_over_a_bad_line() {
    let mut table = bell(
        "calls",
        "delay=100,jitter=20,loss=20,duplicate=10".parse().unwrap(),
    );
    table.join(1);
    table.join(2);
    table.all_playing();
    for count in 1..=8 {
        say(
            &mut table.guests[0],
            "ring",
            Some(ScriptValue::Number(f64::from(count))),
        );
        table.wait(20);
    }
    table.wait(200);
    let expect = |line: &dyn Fn(i32) -> String| (1..=8).map(line).collect::<Vec<_>>();
    let at_server = printed(&mut table.server);
    assert_eq!(at_server.len(), 8, "{at_server:?}");
    for (count, line) in (1..).zip(&at_server) {
        assert!(line.starts_with(&format!("ring 2 {count} ")), "{line}");
    }
    let first = printed(&mut table.guests[0]);
    let only = |word: &str| -> Vec<String> {
        let lines = first.iter().filter(|line| line.starts_with(word));
        lines.cloned().collect()
    };
    assert_eq!(only("rang"), expect(&|i| format!("rang {i}")));
    assert_eq!(only("echo"), expect(&|i| format!("echo {}", i + 1)));
    let second = printed(&mut table.guests[1]);
    assert_eq!(second, expect(&|i| format!("echo {}", i + 1)));
}

#[test]
fn a_call_that_may_get_lost_comes_once_or_never() {
    let mut table = bell("loose", "delay=30,loss=30,duplicate=30".parse().unwrap());
    table.join(1);
    table.all_playing();
    for _ in 0..10 {
        say(&mut table.server, "shake", None);
        table.wait(5);
    }
    table.wait(60);
    let heard = printed(&mut table.guests[0]);
    println!("{} of 200", heard.len());
    assert!((60..200).contains(&heard.len()), "{}", heard.len());
    for i in 1..=20 {
        let line = format!("shake {i}, 0, 0");
        assert!(heard.iter().filter(|l| **l == line).count() <= 10);
    }
}

#[test]
fn only_the_owner_may_do_what_is_for_the_owner() {
    let mut table = bell("owner-only", no_line());
    table.join(1);
    table.all_playing();
    say(&mut table.guests[0], "lock", None);
    for _ in 0..10 {
        table.server.frame(STEP).unwrap();
        table.guests[0].frame(STEP).unwrap();
    }
    let fault = table.guests[0].take_faults().remove(0);
    assert!(fault.message.contains("only the owner"), "{fault}");
    assert_eq!(printed(&mut table.server), [""; 0]);
}

/// What starts and stops, by name and handle.
fn heard(game: &mut Game) -> Vec<String> {
    let line = |command| match command {
        SoundCommand::Start(_, voice) => {
            Some(format!("{} {:?} {}", voice.sound, voice.at, voice.looping))
        }
        SoundCommand::Stop(_) | SoundCommand::StopFade(_, _) => Some("stop".to_owned()),
        SoundCommand::Move(..)
        | SoundCommand::Pitch(..)
        | SoundCommand::StopAll
        | SoundCommand::SetParam { .. }
        | SoundCommand::SetState { .. }
        | SoundCommand::Music(_)
        | SoundCommand::StopMusic(_)
        | SoundCommand::Stinger(_)
        | SoundCommand::BusVolume { .. }
        | SoundCommand::Snapshot { .. } => None,
    };
    game.take_sounds().into_iter().filter_map(line).collect()
}

#[test]
fn sounds_are_heard_by_all_and_go_on_for_those_who_come_later() {
    let mut table = bell("sounds", bad_line());
    table.join(1);
    table.all_playing();
    heard(&mut table.guests[0]);
    say(&mut table.server, "hum", None);
    table.wait(60);
    assert_eq!(heard(&mut table.guests[0]), ["hum None true"]);
    table.join(2);
    table.all_playing();
    table.wait(30);
    assert_eq!(heard(&mut table.guests[1]), ["hum None true"]);
    say(&mut table.server, "hush", None);
    table.wait(60);
    for guest in &mut table.guests {
        assert_eq!(heard(guest), ["stop"]);
    }
    table.net.set(no_line());
    table.wait(60);
    say(&mut table.server, "ping", None);
    table.wait(30);
    for guest in &mut table.guests {
        let expected = format!("hum {:?} false", Some(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(heard(guest), [expected]);
    }
    // A dedicated server has no ears.
    assert_eq!(heard(&mut table.server), [""; 0]);
    assert!(table.server.world().players().len() == 2);
}
