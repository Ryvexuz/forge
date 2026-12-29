//! Games of several players on a network in memory, step by step and with the same result each time.

mod aim;
mod breaking;
mod calls;
mod carry;
mod coop;
mod driving;
mod grips;
mod joints;
mod land;
mod languages;
mod limp;
mod lives;
mod looks;
mod menus;
mod moving;
mod paint;
mod parts;
mod party;
mod paths;
mod plants;
mod processes;
mod pushing;
mod rounds;
mod sequences;
mod shots;
mod snapshots;
mod tags;
mod time;
mod water;

use std::net::SocketAddr;
use std::path::PathBuf;

use foundation::vec::Vec3;
use game_runtime::world::{
    Conditions, Connection, Game, GameOptions, HostOptions, JoinOptions, NetSettings, Project,
    Role, STEP, ServerKey, SimNet,
};
use game_script::{EntityId, GameHost as _, LogLevel, PlayerId, ScriptValue};

use crate::support::Folder;

/// The address of host 1 in the simulated network.
pub fn server_address() -> SocketAddr {
    SocketAddr::from(([10, 0, 0, 1], 7777))
}

/// 100 ms there and back twice as long as that, give or take 20, and every twentieth packet lost.
pub fn bad_line() -> Conditions {
    "delay=100,jitter=20,loss=5".parse().unwrap()
}

pub fn no_line() -> Conditions {
    Conditions::default()
}

pub struct Table {
    // Dropped last.
    pub level: PathBuf,
    pub net: SimNet,
    pub server: Game,
    pub guests: Vec<Game>,
    /// Computers that took part so far.
    hosts: u16,
    _folder: Folder,
}

pub fn options(role: Role) -> GameOptions {
    GameOptions {
        role,
        ..GameOptions::default()
    }
}

impl Table {
    /// A level called "arena" from scripts and entities, with a server. `host` plays there.
    pub fn new(
        name: &str,
        conditions: Conditions,
        settings: NetSettings,
        host: Option<&str>,
        scripts: &[(&str, &str)],
        body: &str,
    ) -> Self {
        Self::build(name, conditions, settings, host, |folder| {
            let assets = write_scripts(folder, scripts);
            folder.level("arena", &pairs(&assets), body)
        })
    }

    /// The same with a project that `make` puts into the folder. It returns the first level.
    pub fn build(
        name: &str,
        conditions: Conditions,
        settings: NetSettings,
        host: Option<&str>,
        make: impl FnOnce(&Folder) -> PathBuf,
    ) -> Self {
        let folder = Folder::new(&format!("net-{name}"));
        let level = make(&folder);
        let net = SimNet::new(7, conditions);
        let server = host_game(&level, &net, settings, host);
        Self {
            level,
            net,
            server,
            guests: Vec::new(),
            hosts: 0,
            _folder: folder,
        }
    }

    /// Lets somebody join. `who` decides whether it is the same person as somebody before.
    pub fn join(&mut self, who: u8) -> usize {
        self.hosts += 1;
        let host = 10 + self.hosts;
        let game = join_game(&self.level, &self.net, host, who);
        self.guests.push(game);
        self.guests.len() - 1
    }

    /// One frame for everybody, in which no script may fail.
    pub fn frame(&mut self) {
        self.frame_of(STEP);
    }

    /// A frame of everybody that lasts this many seconds.
    pub fn frame_of(&mut self, seconds: f64) {
        for game in std::iter::once(&mut self.server).chain(&mut self.guests) {
            game.frame(seconds).unwrap();
            let faults = game.take_faults();
            assert!(faults.is_empty(), "{}", faults[0]);
        }
    }

    pub fn wait(&mut self, frames: usize) {
        for _ in 0..frames {
            self.frame();
        }
    }

    /// Goes on until something is true for everybody, for `frames` at most.
    #[track_caller]
    pub fn until(&mut self, frames: usize, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..frames {
            if done(self) {
                return;
            }
            self.frame();
        }
        for guest in &mut self.guests {
            let log = guest.world_mut().take_log();
            println!("{:?} {:?} {log:?}", guest.connection(), guest.net_report());
        }
        println!("server: {:?}", self.server.world_mut().take_log());
        panic!("not after {frames} frames: {what}");
    }

    #[track_caller]
    pub fn all_playing(&mut self) {
        self.until(900, "everybody plays", |table| {
            table.guests.iter().all(|game| {
                let me = game.world().local_player();
                game.connection() == Connection::Playing
                    && me.is_some_and(|me| own(game, me).is_some())
            })
        });
    }
}

/// Writes scripts and lists them as assets.
pub fn write_scripts(folder: &Folder, scripts: &[(&str, &str)]) -> Vec<(String, String)> {
    let write = |(name, text): &(&str, &str)| {
        let path = format!("{name}.luau");
        folder.write(&path, text.as_bytes());
        ((*name).to_owned(), path)
    };
    scripts.iter().map(write).collect()
}

pub fn pairs(assets: &[(String, String)]) -> Vec<(&str, &str)> {
    let assets = assets.iter();
    assets.map(|(n, p)| (n.as_str(), p.as_str())).collect()
}

/// What scripts printed since the last call, without the names of the scripts.
pub fn printed(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    let lines = log.filter(|(level, _)| *level == LogLevel::Info);
    let text = |line: String| line.split_once(": ").map(|(_, text)| text.to_owned());
    lines.filter_map(|(_, line)| text(line)).collect()
}

pub fn host_game(
    level: &std::path::Path,
    net: &SimNet,
    settings: NetSettings,
    host: Option<&str>,
) -> Game {
    let role = host_role(net, settings, host);
    Game::new(Project::open(level).unwrap(), options(role)).unwrap()
}

pub fn host_role(net: &SimNet, settings: NetSettings, host: Option<&str>) -> Role {
    Role::Host(HostOptions {
        link: Box::new(net.link(1)),
        key: ServerKey::from_secret(&key_bytes()).unwrap(),
        player: host.map(str::to_owned),
        settings: Some(settings),
        seed: Some(1),
    })
}

/// Always the same key, for the same game every time.
fn key_bytes() -> Vec<u8> {
    use std::sync::OnceLock;
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| ServerKey::generate().unwrap().secret().to_vec())
        .clone()
}

pub fn join_game(level: &std::path::Path, net: &SimNet, host: u16, who: u8) -> Game {
    let role = join_role(net, host, who);
    Game::new(Project::open(level).unwrap(), options(role)).unwrap()
}

pub fn join_role(net: &SimNet, host: u16, who: u8) -> Role {
    Role::Join(JoinOptions {
        link: Box::new(net.link(host)),
        server: server_address(),
        key: Some(ServerKey::from_secret(&key_bytes()).unwrap().public()),
        name: format!("Guest {who}"),
        secret: [who; 32],
        seed: Some(u64::from(host)),
    })
}

/// The hero of a player in some game.
pub fn own(game: &Game, player: PlayerId) -> Option<EntityId> {
    let world = game.world();
    let heroes = world.find_by_tag("hero").into_iter();
    heroes.filter(|id| world.owner(*id) == Some(player)).min()
}

pub fn at(game: &Game, id: EntityId) -> Vec3 {
    let place = game.world().transform(id);
    place.unwrap_or_else(|| panic!("no {id}")).translation
}

pub fn number(game: &Game, id: EntityId, key: &str) -> Option<f64> {
    match game.world().property(id, key) {
        Some(ScriptValue::Number(value)) => Some(value),
        None => None,
        other => panic!("{key}: {other:?}"),
    }
}

/// What every client shows of the server's things has to be right once everybody stands still.
#[track_caller]
pub fn same_world(server: &Game, guest: &Game) {
    let ids = |game: &Game| -> Vec<EntityId> {
        let all = game.world().entities().iter();
        all.map(|(id, _)| id)
            .filter(|id| !game.world().is_local(*id))
            .collect()
    };
    assert_eq!(ids(server), ids(guest));
    for id in ids(server) {
        let (a, b) = (
            server.world().entities().get(id),
            guest.world().entities().get(id),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        let (here, there) = (a.world(), b.world());
        let off = (here.translation - there.translation).length();
        assert!(off < 0.008, "{} is {off} m off: {here:?} {there:?}", a.name);
        let turned = here.rotation.angular_distance(there.rotation).to_degrees();
        assert!(turned < 0.6, "{} is turned by {turned}", a.name);
        assert_eq!(
            server.world().owner(id),
            guest.world().owner(id),
            "{}",
            a.name
        );
    }
}

pub const FLOOR: &str =
    "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 200 1 200 static\n";

/// Gives everybody a hero and takes it away when they leave.
pub const RULES: &str = r#"
function on_player_joined(player)
    local hero = world.spawn("hero", vector.create(player * 2 - 6, 0.95, 0))
    net.set_owner(hero, player)
end
function on_player_left(player)
    for _, hero in world.find_all("hero") do
        if net.owner(hero) == player then
            hero:destroy()
        end
    end
end
"#;

pub const HERO: &str = r#"
replicate({ steps = "all", secret = "owner" })
function start()
    entity:set("steps", 0)
    entity:set("secret", 100 + entity.id % 100)
end
function control(dt)
    local way = vector.create(input.value("move_x"), 0, input.value("move_z"))
    local up = entity.velocity.y
    if input.pressed("jump") then
        up = 5
        entity:set("steps", entity:get("steps") + 1)
    end
    entity.velocity = way * 5 + vector.create(0, up, 0)
    if vector.magnitude(way) > 0.1 then
        entity:look_at(entity.position + way)
    end
end
"#;

pub const HERO_PREFAB: &str = "prefab hero\n  node 1 \"Hero\"\n    collider capsule 0.4 1.8 character 70 friction 0 bounce 0\n    script hero\n    tags hero\n  node 2 \"Hat\"\n    parent 1\n    position 0 1 0\n    light point 3 color 1 1 1 intensity 1\n";

pub fn arena(rest: &str) -> String {
    format!("{HERO_PREFAB}{FLOOR}entity 99 \"Rules\"\n  script rules\n{rest}")
}
