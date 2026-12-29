//! What a server with many players costs, on a simulated line in one process:
//! `cargo run --release -p game-runtime --example net_bench [--things count] [--resting count] [players ...]`
//!
//! 100 things, or so many, move about without a pause, every player walks and jumps, and all of
//! them are near enough to see everything. Things that rest came into being in the game and stay
//! where they are.

use std::error::Error;
use std::fs;
use std::path::Path;
use std::time::Instant;

use game_runtime::world::{
    Connection, Game, GameOptions, HostOptions, JoinOptions, NetSettings, Project, Role, STEP,
    ServerKey, SimNet,
};
use live_link::level_document::{Asset, AssetKind};
use window_input::desktop::DesktopEvent;
use window_input::events::GamepadAxis;

/// Things that move about, if nobody says another number.
const MOVING: usize = 100;
const LINE: &str = "delay=50,jitter=10,loss=1";
/// Steps before and while it is measured.
const SETTLE: usize = 240;
const MEASURED: usize = 600;

const RULES: &str = r#"
local rest = 0
function fixed_update()
    if not net.is_server() then return end
    for n = rest, math.min(rest + 20, RESTING) - 1 do
        world.spawn("crate", vector.create(n % 50 * 1.6 - 40, 3, n // 50 * 1.6 - 40))
        rest = n + 1
    end
end
function on_player_joined(player)
    local at = vector.create((player % 16) * 5 - 40, 0.95, math.floor(player / 16) * 5 - 20)
    net.set_owner(world.spawn("hero", at), player)
end
"#;

const HERO: &str = r#"
replicate({ health = "all", ammo = "owner" })
function control(dt)
    local way = vector.create(input.value("move_x"), 0, input.value("move_z"))
    entity.velocity = way * 5 + vector.create(0, entity.velocity.y, 0)
    if vector.magnitude(way) > 0.1 then entity:look_at(entity.position + way) end
end
function fixed_update()
    if math.random(60) == 1 then
        entity:set("health", math.random(100))
        entity:set("ammo", math.random(30))
    end
end
"#;

const WANDER: &str = r#"
local angle
function start() angle = math.random() * 6.28 end
function fixed_update(dt)
    angle += dt * 0.5
    local way = vector.create(math.cos(angle), 0, math.sin(angle))
    entity.velocity = way * 2
    entity:look_at(entity.position + way)
end
"#;

fn main() -> Result<(), Box<dyn Error>> {
    let (mut counts, mut moving, mut resting) = (Vec::new(), MOVING, 0);
    let mut words = std::env::args().skip(1);
    while let Some(word) = words.next() {
        match word.as_str() {
            "--things" => moving = words.next().ok_or("how many things?")?.parse()?,
            "--resting" => resting = words.next().ok_or("how many rest?")?.parse()?,
            count => counts.push(count.parse()?),
        }
    }
    if counts.is_empty() {
        counts = vec![0, 1, 16, 64];
    }
    let folder = std::env::temp_dir().join(format!("forge-net-bench-{}", std::process::id()));
    fs::create_dir_all(&folder)?;
    let result = write(&folder, moving, resting).and_then(|()| {
        println!("{moving} moving and {resting} resting things, line {LINE}");
        for snapshots in [20, 30] {
            for &players in &counts {
                run(&folder, (moving + resting, players), snapshots)?;
            }
        }
        Ok(())
    });
    fs::remove_dir_all(&folder)?;
    result
}

fn write(folder: &Path, moving: usize, resting: usize) -> Result<(), Box<dyn Error>> {
    let rules = RULES.replace("RESTING", &resting.to_string());
    let mut text = "BSLEVEL 2\nlevel \"Bench\"\n".to_owned();
    for (name, source) in [("rules", &*rules), ("hero", HERO), ("wander", WANDER)] {
        let file = format!("{name}.luau");
        fs::write(folder.join(&file), source)?;
        let Asset { sha256, bytes, .. } = Asset::from_file(folder, AssetKind::Script, &file)?;
        text += &format!("asset {name} script \"{file}\"\nsha256 {sha256}\nbytes {bytes}\n");
    }
    text += "prefab hero\nnode 1 \"Hero\"\n\
             collider capsule 0.4 1.8 character 70 friction 0 bounce 0\nscript hero\n\
             prefab thing\nnode 1 \"Thing\"\ncollider capsule 0.4 1.8 kinematic\nscript wander\n\
             prefab crate\nnode 1 \"Crate\"\ncollider box 1 1 1 static\n\
             entity 1 \"Floor\"\nposition 0 -0.5 0\ncollider box 400 1 400 static\n\
             entity 2 \"Rules\"\nscript rules\n";
    let wide = (moving as f32).sqrt().ceil().max(10.0) as usize;
    let gap = 90.0 / wide as f32;
    for n in 0..moving {
        let (x, z) = (
            (n % wide) as f32 * gap - 40.0,
            (n / wide) as f32 * gap - 40.0,
        );
        text += &format!(
            "entity {} \"Thing {n}\"\nposition {x} 0.95 {z}\ncopy-of thing\n",
            n + 3
        );
    }
    fs::write(folder.join("bench.bslevel"), text)?;
    Ok(())
}

/// Seconds that this thread has worked, which other programs do not add to. Without it, the clock.
fn worked(start: Instant) -> f64 {
    let spent = fs::read_to_string("/proc/thread-self/schedstat").ok();
    let spent = spent.and_then(|text| text.split(' ').next()?.parse::<f64>().ok());
    spent.map_or_else(|| start.elapsed().as_secs_f64(), |ns| ns / 1e9)
}

fn run(
    folder: &Path,
    (things, players): (usize, usize),
    snapshots: u32,
) -> Result<(), Box<dyn Error>> {
    let level = folder.join("bench.bslevel");
    let net = SimNet::new(1, LINE.parse()?);
    let key = ServerKey::generate()?;
    let public = key.public();
    let open = |role| {
        let options = GameOptions {
            role,
            ..GameOptions::default()
        };
        Game::new(Project::open(&level)?, options)
    };
    let mut server = open(Role::Host(HostOptions {
        link: Box::new(net.link(1)),
        key,
        player: None,
        settings: Some(NetSettings {
            max_players: 256,
            snapshots_per_second: snapshots,
            ..NetSettings::default()
        }),
        seed: Some(1),
    }))?;
    let (address, _) = server.server_address().ok_or("no address")?;
    let mut guests = Vec::new();
    for n in 0..players {
        guests.push(open(Role::Join(JoinOptions {
            link: Box::new(net.link(10 + n as u16)),
            server: address,
            key: Some(public),
            name: format!("Player {n}"),
            secret: [n as u8; 32],
            seed: Some(n as u64),
        }))?);
    }

    let start = Instant::now();
    let (mut times, mut guest_times) = (Vec::new(), Vec::new());
    let mut before = Vec::new();
    for step in 0..SETTLE + MEASURED {
        if step == SETTLE {
            before = guests.iter().filter_map(Game::net_report).collect();
        }
        let begin = worked(start);
        server.frame(STEP)?;
        if step >= SETTLE {
            times.push((worked(start) - begin) * 1000.0);
        }
        for (n, guest) in guests.iter_mut().enumerate() {
            if step % 20 == n % 20 {
                let angle = (step / 20 + n) as f32 * 0.7;
                for (axis, value) in [
                    (GamepadAxis::LeftX, angle.cos()),
                    (GamepadAxis::LeftY, angle.sin()),
                ] {
                    guest.event(&DesktopEvent::GamepadAxis {
                        gamepad: 1,
                        axis,
                        value: (value * 32767.0) as i16,
                        normalized: value,
                        t0_us: 0,
                    });
                }
            }
            let begin = worked(start);
            guest.frame(STEP)?;
            if step >= SETTLE {
                guest_times.push((worked(start) - begin) * 1000.0);
            }
        }
        if let Some(fault) = server.take_faults().first() {
            return Err(fault.to_string().into());
        }
    }
    let playing = guests.iter().filter(|g| {
        let world = g.world();
        g.connection() == Connection::Playing && world.entities().len() >= things + players
    });
    let playing = playing.count();
    let seconds = MEASURED as f64 * STEP;
    let (mut down, mut up, mut fixes, mut behind) = (0.0, 0.0, 0, 0.0);
    for (before, guest) in before.iter().zip(&guests) {
        let now = guest.net_report().ok_or("no report")?;
        down += (now.received - before.received) as f64;
        up += (now.sent - before.sent) as f64;
        fixes += now.corrections - before.corrections;
        behind += now.behind;
    }
    let each = players.max(1) as f64;
    times.sort_by(f64::total_cmp);
    guest_times.sort_by(f64::total_cmp);
    let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
    let guest = guest_times.get(guest_times.len() / 2).unwrap_or(&0.0);
    println!(
        "{players:4} players, {snapshots} snapshots/s: step {:.2} ms median, {:.2} p95, {:.2} max; \
         {:.1} kB/s to and {:.1} kB/s from each; {:.1} steps behind, {fixes} corrections; \
         {playing} playing; {guest:.2} ms for a step of theirs",
        at(0.5),
        at(0.95),
        at(1.0),
        down / seconds / each / 1000.0,
        up / seconds / each / 1000.0,
        behind / each,
    );
    Ok(())
}
