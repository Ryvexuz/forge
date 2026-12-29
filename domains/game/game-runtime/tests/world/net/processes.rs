//! Key and door for two over real sockets: the server is `broadsword-game --server`, one player is
//! this process, and the other one is a second copy of it.

use std::io::{BufRead as _, BufReader, Lines, Write as _};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use game_runtime::world::{
    Connection, JoinOptions, Online, Outcome, PublicKey, Role, Source, UdpLink, attend,
};
use game_script::GameHost as _;
use window_input::events::GamepadButton;

use super::*;
use crate::support::{key_and_door, position, stick, tap};

/// Tells the second copy where to go.
const INVITATION: &str = "FORGE_TEST_INVITATION";
/// Both levels take less than half of this.
const PATIENCE: Duration = Duration::from_secs(120);
/// A frame that took longer than this did so because the computer halted, not the game. Nobody
/// answers within a halt either, so more of it does not count.
const HALT: Duration = Duration::from_secs(1);

/// Ends the process if the test fails.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn join(invitation: &str, who: u8) -> Game {
    let (address, key) = invitation.split_once('#').unwrap();
    let role = Role::Join(JoinOptions {
        link: Box::new(UdpLink::bind(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap()),
        server: address.parse().unwrap(),
        key: Some(key.parse::<PublicKey>().unwrap()),
        name: format!("Player {who}"),
        secret: [who; 32],
        seed: None,
    });
    let level = key_and_door().join("levels/gate.bslevel");
    Game::new(Project::open(&level).unwrap(), options(role)).unwrap()
}

/// Lets real time pass for a game until something is true. Returns how much passed for the game.
fn until(game: &mut Game, what: &str, mut done: impl FnMut(&mut Game) -> bool) -> Duration {
    let mut last = Instant::now();
    let mut passed = Duration::ZERO;
    while !done(game) {
        assert!(
            passed < PATIENCE,
            "still not: {what}. {:?}",
            game.connection()
        );
        std::thread::sleep(Duration::from_millis(10));
        let now = Instant::now();
        let frame = (now - last).min(HALT);
        game.frame(frame.as_secs_f64()).unwrap();
        passed += frame;
        last = now;
        let faults = game.take_faults();
        assert!(faults.is_empty(), "{}", faults[0]);
    }
    passed
}

/// Walks the own figure towards a place. Returns whether it is there.
fn walk(game: &mut Game, figure: EntityId, x: f32, z: f32) -> bool {
    let at = at(game, figure);
    let way = Vec3::new(x - at.x, 0.0, z - at.z);
    let there = way.length() < 0.2;
    let way = if there { Vec3::ZERO } else { way.normalize() };
    stick(game, way.x, way.z);
    there
}

/// One of the two brings the key, or each brings one, and then one of them opens the door when the
/// guard is far away. Whoever is caught tries again.
fn play(game: &mut Game) {
    if game.world().screen().menu().is_some() {
        tap(game, GamepadButton::South);
        return;
    }
    let world = game.world();
    let me = world.local_player().unwrap();
    let players = world.players();
    let figures = world.find_by_tag("player").into_iter();
    let mine = figures.into_iter().find(|id| world.owner(*id) == Some(me));
    let Some(figure) = mine.filter(|_| players.len() == 2) else {
        return;
    };
    let first = players[0] == me;
    let left: Vec<String> = (world.find_by_tag("pickup").into_iter())
        .filter_map(|id| world.name(id))
        .collect();
    let (key, runner) = match (game.level_name(), first) {
        ("gate", true) => (Some(("Key", -9.0, 2.0)), false),
        ("gate", false) => (None, true),
        (_, true) => (Some(("Red key", -9.0, 2.0)), true),
        (_, false) => (Some(("Blue key", 9.0, 9.0)), false),
    };
    if let Some((_, x, z)) = key.filter(|(name, ..)| left.iter().any(|left| left == name)) {
        walk(game, figure, x, z);
    } else if !runner {
        stick(game, 0.0, 0.0);
    } else if position(game, "Door").y > 3.9 {
        walk(game, figure, 0.0, -10.0);
    } else {
        let at = at(game, figure);
        let near = at.x.abs() < 1.0;
        let safe = position(game, "Guard").x > 7.5;
        if !left.is_empty() || (at.x < -2.5 && !safe) {
            walk(game, figure, -3.0, -2.0);
        } else if near {
            stick(game, 0.0, -1.0);
        } else {
            walk(game, figure, 0.0, -2.0);
        }
    }
}

fn play_to_the_end(game: &mut Game) {
    until(game, "the victory", |game| {
        assert_eq!(game.connection(), Connection::Playing);
        play(game);
        matches!(game.outcome(), Outcome::Won(_))
    });
    assert_eq!(game.level_name(), "vault");
}

/// Not a test by itself: the second copy runs this.
#[test]
fn the_second_player() {
    let Ok(invitation) = std::env::var(INVITATION) else {
        return;
    };
    let mut game = join(&invitation, 2);
    until(&mut game, "the level", |game| {
        !matches!(game.connection(), Connection::Joining)
    });
    play_to_the_end(&mut game);
    // Stays until the other one has seen it, too.
    until(&mut game, "the end", |game| {
        matches!(game.connection(), Connection::Ended(_))
    });
}

fn second_player(invitation: &str) -> Running {
    let child = Command::new(std::env::current_exe().unwrap())
        // So that a failure there says why.
        .args([
            "net::processes::the_second_player",
            "--exact",
            "--nocapture",
        ])
        .env(INVITATION, invitation)
        .stdout(Stdio::null())
        .spawn();
    Running(child.unwrap())
}

/// Whoever plays there does not have to wait for ten seconds.
#[test]
fn a_server_that_breaks_down_is_missed_soon() {
    let folder = Folder::new("net-killed");
    let (mut server, _said, invitation) = start_server(&folder);
    let mut game = join(&invitation, 1);
    until(&mut game, "the game", |game| {
        game.connection() == Connection::Playing
    });
    server.0.kill().unwrap();
    server.0.wait().unwrap();
    let passed = until(&mut game, "the end", |game| {
        matches!(game.connection(), Connection::Ended(_))
    });
    let end = Connection::Ended("the server is not running any more".to_owned());
    // Not every system says that nobody listens. This one does.
    if cfg!(target_os = "linux") {
        assert_eq!(game.connection(), end);
        assert!(passed < Duration::from_secs(5), "{passed:?}");
    }
}

fn start_server(folder: &Folder) -> (Running, Lines<BufReader<ChildStdout>>, String) {
    let server = Command::new(env!("CARGO_BIN_EXE_broadsword-game"))
        .arg("--level")
        .arg(key_and_door().join("levels/gate.bslevel"))
        .args(["--server", "--listen", "127.0.0.1:0"])
        .args(["--net-sim", "delay=15,jitter=5,loss=2"])
        .env("XDG_DATA_HOME", &folder.0)
        .env("APPDATA", &folder.0)
        .env("HOME", &folder.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn();
    let mut server = Running(server.unwrap());
    let mut said = BufReader::new(server.0.stdout.take().unwrap()).lines();
    let line = said.next().unwrap().unwrap();
    let invitation = line.strip_prefix("listening: ").unwrap().to_owned();
    (server, said, invitation)
}

#[test]
fn two_players_and_a_server_in_processes_of_their_own() {
    let folder = Folder::new("net-processes");
    let (mut server, said, invitation) = start_server(&folder);

    let mut game = join(&invitation, 1);
    until(&mut game, "a figure", |game| {
        let me = game.world().local_player();
        me.is_some_and(|me| own_figure(game, me).is_some())
    });

    // The second player's computer breaks down, and comes back as the same player.
    let mut second = second_player(&invitation);
    // The figure and the list of players come in messages of their own, in any order.
    until(&mut game, "company", |game| {
        own_figure(game, 3).is_some() && game.world().players() == [2, 3]
    });
    second.0.kill().unwrap();
    second.0.wait().unwrap();
    let figure = own_figure(&game, 3);
    let mut second = second_player(&invitation);
    let mut moved = false;
    let before = at(&game, figure.unwrap());
    until(&mut game, "the second player again", |game| {
        assert_eq!(game.world().players(), [2, 3]);
        assert_eq!(own_figure(game, 3), figure);
        moved |= (at(game, figure.unwrap()) - before).length() > 1.0;
        moved
    });

    play_to_the_end(&mut game);
    // The word of the victory is still on its way to the other one.
    let won = Instant::now();
    until(&mut game, "a moment", |_| {
        won.elapsed() > Duration::from_secs(1)
    });
    writeln!(server.0.stdin.as_mut().unwrap(), "stop").unwrap();
    until(&mut game, "the end", |game| {
        matches!(game.connection(), Connection::Ended(_))
    });
    let end = Connection::Ended("the server has stopped".to_owned());
    assert_eq!(game.connection(), end);
    assert!(second.0.wait().unwrap().success());
    assert!(server.0.wait().unwrap().success());
    let said: Vec<String> = said.map_while(Result::ok).collect();
    let came = |name: &str| said.iter().filter(|line| line.ends_with(name)).count();
    assert!(came("is here: Player 1") == 1, "{said:?}");
    assert!(came("is here: Player 2") >= 1, "{said:?}");
    // The server keeps the score.
    let saved = folder
        .0
        .join("broadsword-games/key_and_door/saves/main.bssave");
    if cfg!(target_os = "linux") {
        let saved = std::fs::read_to_string(saved).unwrap();
        assert!(saved.contains("\"wins\" 1"), "{saved}");
    }
}

/// A title that hosts, or joins the address that it was given.
const TITLE: &str = r#"
    local settings = parameters({ address = "" })
    function client_start()
        local ok, why
        if settings.address == "" then
            ok, why = net.host({ level = "arena", name = "Ada", port = 0, hidden = true })
        else
            ok, why = net.join(settings.address, { name = "Bo" })
        end
        assert(ok, why)
    end
"#;
/// An arena that says who is there.
const ARENA: &str = r#"
    local told
    function frame_update()
        local names = {}
        for _, player in net.players() do table.insert(names, net.player_name(player)) end
        local now = net.state() .. " " .. table.concat(names, ",")
        if now ~= told then
            told = now
            print(now)
            local address, key = net.address()
            if address then print("open " .. address .. '#' .. key) end
        end
    end
"#;

/// Runs the game program for a number of frames, without a window.
fn program(level: &std::path::Path, frames: u32, more: &[&str]) -> Command {
    let mut out = Command::new(env!("CARGO_BIN_EXE_broadsword-game"));
    out.arg("--level").arg(level);
    out.args(["--smoke-frames", &frames.to_string()]);
    out.args(more).stdout(Stdio::piped()).stderr(Stdio::piped());
    out
}

/// The title and the arena.
fn both_levels(folder: &Folder, address: &str) -> [PathBuf; 2] {
    let assets = write_scripts(folder, &[("title", TITLE), ("arena", ARENA)]);
    let title = format!("entity 1 \"Menu\"\n  script title\n  param address text \"{address}\"\n");
    let arena = "entity 1 \"Rules\"\n  script arena\n";
    [
        folder.level("title", &pairs(&assets), &title),
        folder.level("arena", &pairs(&assets), arena),
    ]
}

/// The first line with these words, without what comes before them.
fn hear(said: &mut Lines<BufReader<ChildStdout>>, words: &str) -> String {
    let mut before = Vec::new();
    for line in said.map_while(Result::ok) {
        if let Some((_, rest)) = line.split_once(words) {
            return rest.to_owned();
        }
        before.push(line);
    }
    panic!("no `{words}` in {before:?}");
}

/// `--host` and `--join` play without a window, for tests that nobody watches.
#[test]
fn two_game_programs_play_together_without_windows() {
    let folder = Folder::new("net-headless");
    let [_, arena] = both_levels(&folder, "");
    let hosts = ["--host", "--listen", "127.0.0.1:0", "--name", "Ada"];
    let mut host = Running(program(&arena, 100_000, &hosts).spawn().unwrap());
    let mut said = BufReader::new(host.0.stdout.take().unwrap()).lines();
    let invitation = &hear(&mut said, "listening: ");
    hear(&mut said, "hosting Ada");
    // Without the key it works as well.
    for address in [invitation, invitation.split('#').next().unwrap()] {
        let guest = program(&arena, 60, &["--join", address, "--name", "Bo"]).output();
        let guest = guest.unwrap();
        let text = String::from_utf8_lossy(&guest.stdout);
        let wrong = String::from_utf8_lossy(&guest.stderr);
        assert!(guest.status.success(), "{text}{wrong}");
        assert!(text.contains("playing Ada,Bo"), "{text}");
        assert!(text.contains("level=arena frames=60 players=2"), "{text}");
    }
    hear(&mut said, "hosting Ada,Bo");
    host.0.kill().unwrap();
    host.0.wait().unwrap();
    // Nobody is there any more.
    let late = program(&arena, 60, &["--join", invitation])
        .output()
        .unwrap();
    let wrong = String::from_utf8_lossy(&late.stderr);
    assert!(!late.status.success());
    assert!(wrong.contains("the connection has ended"), "{wrong}");
}

/// Tells the second copy which level to play.
const HOSTS: &str = "FORGE_TEST_HOSTS";

/// Not a test by itself: the second copy runs this.
#[test]
fn the_player_who_hosts() {
    if let Some(level) = std::env::var_os(HOSTS) {
        let source = Source::Level(std::path::Path::new(&level));
        // Until the other process ends this one.
        attend(source, 1_000_000, &Online::default()).unwrap();
    }
}

#[test]
fn a_script_hosts_and_a_script_joins_in_two_processes() {
    let (folder, other) = (Folder::new("net-script-a"), Folder::new("net-script-b"));
    let [title, _] = both_levels(&folder, "");
    let host = Command::new(std::env::current_exe().unwrap())
        .args(["net::processes::the_player_who_hosts", "--exact"])
        .arg("--nocapture")
        .env(HOSTS, title)
        .stdout(Stdio::piped())
        .spawn();
    let mut host = Running(host.unwrap());
    let mut said = BufReader::new(host.0.stdout.take().unwrap()).lines();
    let invitation = hear(&mut said, "open ");
    let [title, _] = both_levels(&other, &invitation);
    let report = attend(Source::Level(&title), 240, &Online::default()).unwrap();
    assert_eq!((report.level.as_str(), report.players), ("arena", 2));
    hear(&mut said, "hosting Ada,Bo");
}

fn own_figure(game: &Game, player: PlayerId) -> Option<EntityId> {
    let world = game.world();
    let mut figures = world.find_by_tag("player").into_iter();
    figures.find(|id| world.owner(*id) == Some(player))
}
