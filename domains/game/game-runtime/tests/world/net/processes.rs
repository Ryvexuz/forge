//! Key and door for two over real sockets: the server is `broadsword-game --server`, one player is
//! this process, and the other one is a second copy of it.

use std::io::{BufRead as _, BufReader, Lines, Write as _};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use game_runtime::world::{Connection, JoinOptions, Outcome, PublicKey, Role, UdpLink};
use game_script::GameHost as _;
use window_input::events::GamepadButton;

use super::*;
use crate::support::{key_and_door, position, stick, tap};

/// Tells the second copy where to go.
const INVITATION: &str = "FORGE_TEST_INVITATION";
/// Both levels take less than half of this.
const PATIENCE: Duration = Duration::from_secs(120);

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

/// Lets real time pass for a game until something is true.
fn until(game: &mut Game, what: &str, mut done: impl FnMut(&mut Game) -> bool) {
    let start = Instant::now();
    let mut last = start;
    while !done(game) {
        assert!(
            start.elapsed() < PATIENCE,
            "still not: {what}. {:?}",
            game.connection()
        );
        std::thread::sleep(Duration::from_millis(10));
        let now = Instant::now();
        game.frame((now - last).as_secs_f64()).unwrap();
        last = now;
        let faults = game.take_faults();
        assert!(faults.is_empty(), "{}", faults[0]);
    }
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
    let start = Instant::now();
    until(&mut game, "the end", |game| {
        matches!(game.connection(), Connection::Ended(_))
    });
    let end = Connection::Ended("the server is not running any more".to_owned());
    // Not every system says that nobody listens. This one does.
    if cfg!(target_os = "linux") {
        assert_eq!(game.connection(), end);
        assert!(start.elapsed() < Duration::from_secs(5));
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

fn own_figure(game: &Game, player: PlayerId) -> Option<EntityId> {
    let world = game.world();
    let mut figures = world.find_by_tag("player").into_iter();
    figures.find(|id| world.owner(*id) == Some(player))
}
