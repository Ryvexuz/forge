//! Players and servers that say wrong things on purpose, or whose messages are damaged.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use foundation::rng::Rng;
use game_net::{BitWriter, Channel, Config, Endpoint, Event, PeerId, ServerKey, SimLink, SimNet};
use game_script::{Call, GameHost as _, ScriptValue};
use live_link::level_document::{Asset, AssetKind, FIRST_RUNTIME_ENTITY_ID};

use super::super::game::{Game, GameOptions};
use super::super::project::Project;
use super::super::state::STEP;
use super::wire::{Command, Commands, FromPlayer, FromServer, Loose, VERSION, start_loose};
use super::{Connection, HostOptions, JoinOptions, NetSettings, Role};

const RULES: &str = r#"
function on_player_joined(player)
    for i = 0, 1 do
        local hero = world.spawn("hero", vector.create(player * 3, 0.95, i * 3))
        net.set_owner(hero, player)
    end
end
function on_player_left(player)
    for _, hero in world.find_all("hero") do
        if net.owner(hero) == player then hero:destroy() end
    end
end
"#;

const HERO: &str = r#"
replicate({ note = "all", bag = "owner" })
calls({
    own = { to = "server", args = { "string" }, run = function(_, text) entity:set("taken", text) end },
    any = { to = "server", from = "anyone", args = { "table", "entity?" }, max_bytes = 32768,
        run = function(from, list) entity:set("bag", list) end },
    say = { to = "all", args = { "vector" }, reliable = false, run = function() end },
})
function control(dt)
    entity.velocity = vector.create(input.value("move_x") * 5, entity.velocity.y, 0)
end
function fixed_update()
    if world.time() % 0.5 < 0.02 then
        entity:set("note", "t" .. world.time())
        entity:call("say", entity.position)
    end
end
"#;

const MOVER: &str = r#"
function fixed_update()
    entity.position = vector.create(math.sin(world.time()) * 4, 3, 0)
    entity.rotation = vector.create(world.time() * 50, 10, 0)
    if world.time() % 1 < 0.02 then
        local spark = world.spawn("spark", entity.position)
        task.delay(0.3, function() spark:destroy() end)
    end
end
"#;

const LEVEL: &str = "prefab hero\n  node 1 \"Hero\"\n    collider capsule 0.4 1.8 character 70 friction 0 bounce 0\n    script hero\n    tags hero\nprefab spark\n  node 1 \"Spark\"\n    light point 3 color 1 1 1 intensity 1\nentity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 200 1 200 static\nentity 99 \"Rules\"\n  script rules\nentity 1 \"Mover\"\n  script mover\nentity 2 \"Mast\"\n  parent 1\n  position 0 1 0\n";

/// Of a computer in the simulated network.
fn address(host: u8) -> SocketAddr {
    SocketAddr::from(([10, 0, 0, host], 7777))
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("forge-hostile-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("levels")).unwrap();
        let mut text = "BSLEVEL 2\nlevel \"yard\"\n".to_owned();
        for (script, source) in [("rules", RULES), ("hero", HERO), ("mover", MOVER)] {
            let file = format!("{script}.luau");
            fs::write(path.join(&file), source).unwrap();
            let Asset { sha256, bytes, .. } =
                Asset::from_file(&path, AssetKind::Script, &file).unwrap();
            text += &format!("asset {script} script \"{file}\"\nsha256 {sha256}\nbytes {bytes}\n");
        }
        fs::write(path.join("levels/yard.bslevel"), text + LEVEL).unwrap();
        Self(path)
    }

    fn game(&self, role: Role) -> Game {
        let project = Project::open(&self.0.join("levels/yard.bslevel")).unwrap();
        let options = GameOptions {
            role,
            ..GameOptions::default()
        };
        Game::new(project, options).unwrap()
    }

    fn host(&self, net: &SimNet) -> Game {
        self.game(Role::Host(HostOptions {
            link: Box::new(net.link(1)),
            key: ServerKey::generate().unwrap(),
            player: None,
            settings: Some(NetSettings {
                rejoin: Duration::from_secs(1),
                ..NetSettings::default()
            }),
            seed: Some(1),
        }))
    }

    fn join(&self, net: &SimNet, host: u16) -> Game {
        self.game(Role::Join(JoinOptions {
            link: Box::new(net.link(host)),
            server: address(1),
            key: None,
            name: "Good".to_owned(),
            secret: [host as u8; 32],
            seed: Some(u64::from(host)),
        }))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Speaks the protocol by itself, without a game.
struct Stranger {
    endpoint: Endpoint<SimLink>,
    server: PeerId,
    identity: [u8; 32],
    open: bool,
    actions: usize,
    /// What the server said, in order.
    heard: Vec<(Channel, Vec<u8>)>,
}

impl Stranger {
    fn new(net: &SimNet, now: Duration, host: u16) -> Self {
        let config = Config {
            seed: Some(u64::from(host)),
            max_receive_rate: 4e6,
            ..Config::default()
        };
        let mut endpoint = Endpoint::dial(net.link(host), config).unwrap();
        let server = endpoint.connect(now, address(1), None).unwrap();
        endpoint.flush(now);
        Self {
            endpoint,
            server,
            identity: [host as u8; 32],
            open: true,
            actions: 0,
            heard: Vec::new(),
        }
    }

    fn say(&mut self, channel: Channel, data: &[u8]) {
        let _ = self.endpoint.send(self.server, channel, data);
    }

    /// Behaves until it is in the level, and then only listens.
    fn listen(&mut self, now: Duration) {
        for event in self.endpoint.update(now) {
            match event {
                Event::Connected { .. } => {
                    let hello = FromPlayer::Hello {
                        version: VERSION,
                        name: "Stranger\u{202e}\n".to_owned(),
                        identity: self.identity,
                    };
                    self.say(Channel::Reliable(0), &hello.write());
                }
                Event::Message { channel, data, .. } => {
                    if let Channel::Reliable(_) = channel {
                        match FromServer::read(&data) {
                            Ok(FromServer::Welcome { actions, .. }) => {
                                self.actions = actions.len();
                            }
                            Ok(FromServer::Level { round, .. }) => {
                                let ready = FromPlayer::Ready { round }.write();
                                self.say(Channel::Reliable(0), &ready);
                            }
                            _ => {}
                        }
                    }
                    self.heard.push((channel, data.to_vec()));
                }
                Event::Disconnected { .. } => self.open = false,
            }
        }
    }
}

fn damage(rng: &mut Rng, data: &mut Vec<u8>) {
    for _ in 0..1 + rng.next_u64() % 3 {
        if data.is_empty() {
            return;
        }
        let at = rng.next_u64() as usize % data.len();
        match rng.next_u64() % 6 {
            0 => data.truncate(at),
            1 => data[at] = 0xff,
            2 => data[at] = 0,
            _ => data[at] ^= 1 << (rng.next_u64() % 8),
        }
    }
}

/// Something that a player could say, more or less, and mostly about an entity of somebody else.
fn nonsense(rng: &mut Rng, server_step: u32, actions: usize, victim: u64) -> (Channel, Vec<u8>) {
    let any = |rng: &mut Rng, list: &[u32]| list[rng.next_u64() as usize % list.len()];
    let reliable = Channel::Reliable(0);
    let near = server_step + rng.next_u64() as u32 % 200;
    let step = any(rng, &[0, 1, server_step, near, u32::MAX]);
    let (channel, mut data) = match rng.next_u64() % 8 {
        0 => {
            let length = rng.next_u64() as usize % 900;
            let data = (0..length).map(|_| rng.next_u64() as u8).collect();
            (Channel::Unreliable, data)
        }
        1 | 2 => {
            let value = |rng: &mut Rng| [0.0, 1.0, -31.0, 31.0][rng.next_u64() as usize % 4];
            let list = (0..rng.next_u64() % 20)
                .map(|_| Command::new((0..actions).map(|_| value(rng))))
                .collect();
            let commands = Commands {
                round: 1,
                seen: any(rng, &[0, 5, server_step / 2, u32::MAX]),
                mask: rng.next_u64() as u32,
                newest: step,
                behind: rng.next_u64() as f32,
                list,
            };
            (Channel::Unreliable, commands.write(actions))
        }
        3 => (reliable, FromPlayer::Ready { round: step }.write()),
        kind => {
            let long = "x".repeat(rng.next_u64() as usize % 40_000);
            let mut deep = ScriptValue::Text(long);
            for _ in 0..rng.next_u64() % 40 {
                deep = ScriptValue::List(vec![deep]);
            }
            let list = ScriptValue::List(vec![ScriptValue::Number(f64::NAN); 5]);
            let args = match rng.next_u64() % 5 {
                0 => vec![Some(deep)],
                1 => vec![Some(list), Some(ScriptValue::Entity(u64::MAX))],
                2 => vec![None; 12],
                3 => vec![Some(ScriptValue::Text("mine".to_owned()))],
                _ => vec![Some(ScriptValue::List(Vec::new()))],
            };
            let first = FIRST_RUNTIME_ENTITY_ID;
            let ids = [1, 99, first, victim, victim, victim + 1, u64::MAX];
            let names = ["own", "any", "say", "", "none"];
            let call = FromPlayer::Call {
                round: 1,
                step,
                call: Call {
                    entity: ids[rng.next_u64() as usize % ids.len()],
                    name: names[rng.next_u64() as usize % names.len()].to_owned(),
                    args,
                    from: Some(2),
                    late: 0,
                },
            };
            if kind == 4 {
                let mut out: BitWriter = start_loose(Loose::Message);
                out.raw(&call.write());
                (Channel::Unreliable, out.as_bytes().to_vec())
            } else {
                (reliable, call.write())
            }
        }
    };
    if rng.next_u64().is_multiple_of(3) {
        damage(rng, &mut data);
    }
    (channel, data)
}

#[test]
fn a_hostile_player_harms_nobody() {
    let folder = Folder::new("player");
    let net = SimNet::new(3, "delay=20,jitter=5".parse().unwrap());
    let mut server = folder.host(&net);
    let mut good = folder.join(&net, 10);
    let mut now = Duration::ZERO;
    let step = Duration::from_secs_f64(STEP);
    let mut rng = Rng::from_seed(21);
    let mut frame = |server: &mut Game, good: &mut Game| {
        now += step;
        for game in [server, good] {
            game.frame(STEP).unwrap();
            let faults = game.take_faults();
            assert!(faults.is_empty(), "{}", faults[0]);
        }
        now
    };
    for _ in 0..90 {
        frame(&mut server, &mut good);
    }
    let hero = good.world().find_by_tag("hero")[0];
    let place = server.world().transform(hero).unwrap();

    let mut kicked = 0;
    let mut most = [0; 5];
    let mut stranger: Option<Stranger> = None;
    for tick in 0..1500_u32 {
        let now = frame(&mut server, &mut good);
        let strange = stranger.get_or_insert_with(|| Stranger::new(&net, now, 100 + kicked));
        strange.listen(now);
        if !strange.open {
            kicked += 1;
            stranger = None;
            continue;
        }
        if strange.actions > 0 {
            for _ in 0..rng.next_u64() % 8 {
                let (channel, data) = nonsense(&mut rng, 90 + tick, strange.actions, hero);
                strange.say(channel, &data);
            }
        }
        strange.endpoint.flush(now);
        // Packets that never belonged to a connection, with somebody else's address on them.
        let data: Vec<u8> = (0..rng.next_u64() % 1300)
            .map(|_| rng.next_u64() as u8)
            .collect();
        net.forge(now, address(10), address(1), &data);
        for (most, held) in most.iter_mut().zip(server.server().held()) {
            *most = (*most).max(held);
        }
    }
    println!("{kicked} times thrown out, at most {most:?} held");
    assert!(kicked >= 3, "{kicked}");
    let [commands, calls, bytes, packets, seats] = most;
    assert!(commands <= 3 * 130 && calls <= 600, "{most:?}");
    assert!(bytes <= 2 * 128 * 1024 && packets <= 3 * 257, "{most:?}");
    assert!(seats <= 16, "{most:?}");

    assert_eq!(good.connection(), Connection::Playing);
    let after = server.world().transform(hero).unwrap();
    assert!((after.translation - place.translation).length() < 0.01);
    // This one is for the owner only.
    assert_eq!(server.world().property(hero, "taken"), None);
    // Not because nothing got through: everybody may call this.
    assert!(server.world().property(hero, "bag").is_some());
}

#[test]
fn nobody_runs_faster_by_sending_more_than_a_stick_can_say() {
    let folder = Folder::new("runner");
    let net = SimNet::new(3, "delay=0".parse().unwrap());
    let mut server = folder.host(&net);
    let mut now = Duration::ZERO;
    let mut runner = Stranger::new(&net, now, 9);
    let places = server
        .project()
        .input
        .actions()
        .map(|(name, _)| name == "move_x");
    let forward: Vec<f32> = places.map(|yes| if yes { 31.0 } else { 0.0 }).collect();
    let mut start = 0.0;
    for step in 1..=120_u32 {
        now += Duration::from_secs_f64(STEP);
        runner.listen(now);
        let commands = Commands {
            round: 1,
            seen: 0,
            mask: 0,
            newest: step + 3,
            behind: 3.0,
            list: vec![Command::new(forward.iter().copied())],
        };
        if runner.actions > 0 {
            runner.say(Channel::Unreliable, &commands.write(runner.actions));
        }
        runner.endpoint.flush(now);
        server.frame(STEP).unwrap();
        if step == 60 {
            let hero = server.world().find_by_tag("hero")[0];
            start = server.world().transform(hero).unwrap().translation.x;
        }
    }
    let hero = server.world().find_by_tag("hero")[0];
    let way = server.world().transform(hero).unwrap().translation.x - start;
    assert!((way - 5.0).abs() < 0.1, "{way} m in a second");
}

const RUNS: u64 = 120;

#[test]
fn a_damaged_server_ends_the_game_at_most() {
    let folder = Folder::new("server");
    // What a real server says.
    let net = SimNet::new(3, "delay=0".parse().unwrap());
    let mut server = folder.host(&net);
    let mut now = Duration::ZERO;
    let mut ear = Stranger::new(&net, now, 9);
    let mut script: Vec<Vec<(Channel, Vec<u8>)>> = Vec::new();
    for _ in 0..100 {
        now += Duration::from_secs_f64(STEP);
        server.frame(STEP).unwrap();
        ear.listen(now);
        ear.endpoint.flush(now);
        script.push(std::mem::take(&mut ear.heard));
    }
    assert!(script.iter().flatten().count() > 50);

    let mut rng = Rng::from_seed(8);
    let (mut ended, mut lines) = (0, 0);
    for run in 0..RUNS {
        let net = SimNet::new(run, "delay=0".parse().unwrap());
        let key = ServerKey::generate().unwrap();
        let mut fake = Endpoint::listen(net.link(1), &key, Config::default()).unwrap();
        let mut game = folder.join(&net, 10);
        let mut now = Duration::ZERO;
        let mut player = None;
        let mut said = script.iter();
        // Every message is damaged with a chance between none and 1 in 4.
        let often = 4 + run / 3;
        for _ in 0..120 {
            now += Duration::from_secs_f64(STEP);
            for event in fake.update(now) {
                if let Event::Connected { peer, .. } = event {
                    player = Some(peer);
                }
            }
            if let Some(player) = player {
                for (channel, data) in said.next().into_iter().flatten() {
                    let mut data = data.clone();
                    if rng.next_u64().is_multiple_of(often) {
                        damage(&mut rng, &mut data);
                        lines += 1;
                    }
                    let _ = fake.send(player, *channel, &data);
                }
            }
            fake.flush(now);
            game.frame(STEP).unwrap();
            // Scripts may stumble over values that no server would send.
            game.take_faults();
        }
        ended += usize::from(matches!(game.connection(), Connection::Ended(_)));
    }
    println!("{lines} damaged messages, {ended} of {RUNS} games ended");
    assert!(lines > 300 && ended > 5);
}
