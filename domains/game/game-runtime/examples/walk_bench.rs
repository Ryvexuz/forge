//! Walkers in a generated level of rooms and doorways, each going from one place to another:
//! `cargo run --release -p game-runtime --example walk_bench -- [OPTIONS]`
//!
//! - `--walkers 200`, `--size 128` (metres), `--seconds 30` of the game
//! - `--ground` stands the rooms on hills made as terrain
//! - `--land` stands them on hills in a file of their own, with a point for each metre. The size
//!   becomes 128 times a power of two, rooms are only along the way of the runner, and somebody is
//!   locked up in the first one and told to get out
//! - `--parts 64` loads the world in parts of so many metres, crossed by a runner at 8 m/s
//! - `--played` runs as a played game does: real time passes and surfaces are built beside it.
//!   Without it steps follow one another and each waits for its surfaces.
//! - `--still` leaves out navigation, which tells what everything else costs
//! - `--driven` leaves out navigation too, and scripts move the characters back and forth, which
//!   tells what moving them costs
//! - `--minds` gives the walkers minds in place of scripts, half of them against the other half: they
//!   look around, chase whom they see, search, and else go about
//! - `--threads 4` for the surfaces and the walkers
//! - `--costs` says what the parts of a step cost, and what the longest steps spent their time on

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use game_runtime::world::{Game, GameOptions, Project, STEP};
use game_script::{GameHost as _, NavHost as _, Walking};
use live_link::land::{Land, TILE};
use live_link::level_document::{Asset, AssetKind};

/// Goes somewhere near, and from there somewhere else.
const WANDERER: &str = "
local function again()
    local to = nav.random_point(entity.position, 30)
    if to then entity:walk_to(to) end
end
function on_arrived() again() end
function on_unreachable() again() end
function fixed_update(dt)
    if entity.walking == 'idle' then again() end
end
";

const RUNNER: &str = "
function control(dt)
    entity.velocity = vector.create(8, entity.velocity.y, 0)
end
";

/// Between four walls.
const LOCKED: &str = "
local steps = 0
function fixed_update(dt)
    steps += 1
    if steps % 97 == 0 then
        entity:stop_walking()
        entity:walk_to(entity.position + vector.create(12, 0, 0))
    end
end
";

/// Walks without looking where it goes.
const DRIVEN: &str = "
local turn = math.random() * 6.28
local way = vector.create(math.cos(turn) * 3, 0, math.sin(turn) * 3)
local steps = 0
function fixed_update(dt)
    steps += 1
    if steps % 120 == 0 then way = -way end
    entity.velocity = vector.create(way.x, entity.velocity.y, way.z)
end
";

/// Two sides look out for each other.
const HUNTER: &str = r#"{ "format": "mind", "version": 1, "root": { "do": "first", "children": [
    { "do": "go", "to": "target", "near": 1.5, "speed": 4, "when": ["target_seen"], "limit": 6, "cooldown": 6 },
    { "do": "all", "when": ["target", "not target_seen"], "children": [
        { "do": "go", "to": "target_at", "limit": 10 },
        { "do": "find", "key": "spot", "around": "target_at", "within": [2, 6] },
        { "do": "go", "to": "spot" } ] },
    { "do": "all", "children": [
        { "do": "find", "key": "spot", "within": [3, 20], "apart": 2 },
        { "do": "go", "to": "spot" },
        { "do": "wait", "seconds": 0.5, "spread": 0.5 } ] } ] } }"#;

const ROOM: f32 = 16.0;
const LOCKED_UP: u64 = 4;

struct Options {
    walkers: usize,
    size: f32,
    seconds: f64,
    parts: Option<f32>,
    ground: bool,
    land: bool,
    played: bool,
    still: bool,
    driven: bool,
    minds: bool,
    threads: Option<usize>,
    costs: bool,
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut options = Options {
        walkers: 200,
        size: 128.0,
        seconds: 30.0,
        parts: None,
        ground: false,
        land: false,
        played: false,
        still: false,
        driven: false,
        minds: false,
        threads: None,
        costs: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a number"));
        match arg.as_str() {
            "--walkers" => options.walkers = value()?.parse()?,
            "--size" => options.size = value()?.parse()?,
            "--seconds" => options.seconds = value()?.parse()?,
            "--parts" => options.parts = Some(value()?.parse()?),
            "--threads" => options.threads = Some(value()?.parse()?),
            "--ground" => options.ground = true,
            "--land" => options.land = true,
            "--played" => options.played = true,
            "--still" => options.still = true,
            "--driven" => options.driven = true,
            "--minds" => options.minds = true,
            "--costs" => options.costs = true,
            _ => return Err(format!("`{arg}` is not known").into()),
        }
    }
    if options.land {
        let tiles = (options.size / TILE as f32).ceil().max(1.0) as usize;
        options.size = (tiles.next_power_of_two() * TILE) as f32;
    }
    let folder = std::env::temp_dir().join(format!("forge-walk-bench-{}", std::process::id()));
    let result = make(&folder, &options).and_then(|level| run(&level, &options));
    fs::remove_dir_all(&folder)?;
    result
}

fn run(level: &Path, options: &Options) -> Result<(), Box<dyn Error>> {
    let mut settings = GameOptions {
        smooth: options.played,
        ..GameOptions::default()
    };
    if let Some(threads) = options.threads {
        settings.walk_threads = threads;
    }
    println!("threads for walking: {}", settings.walk_threads);
    let start = Instant::now();
    let mut game = Game::new(Project::open(level)?, settings)?;
    println!("level is there: {:.2} s", start.elapsed().as_secs_f64());
    game.count_costs(options.costs);

    let count = (options.seconds / STEP).round() as usize;
    let mut times = Vec::with_capacity(count);
    let begin = Instant::now();
    let mut most_walking = 0;
    let (mut told, mut thinks) = (Vec::new(), 0);
    while times.len() < count {
        let frame = Instant::now();
        let steps = if options.played {
            game.frame(STEP)?
        } else {
            game.step()?;
            1
        };
        let time = frame.elapsed().as_secs_f64() * 1000.0;
        if steps > 0 {
            times.push(time);
        }
        if options.played {
            let due = Duration::from_secs_f64(times.len() as f64 * STEP);
            std::thread::sleep(
                due.saturating_sub(begin.elapsed())
                    .max(Duration::from_millis(1)),
            );
        }
        if options.land && steps > 0 {
            match game.world().walking(LOCKED_UP) {
                Walking::Planning => thinks += 1,
                Walking::Unreachable if thinks > 0 => told.push(std::mem::take(&mut thinks)),
                _ => {}
            }
        }
        if times.len() % 60 == 0 {
            most_walking = most_walking.max(walking(&game));
        }
    }
    if let Some(fault) = game.take_faults().first() {
        return Err(fault.to_string().into());
    }
    let slow = times.iter().filter(|ms| **ms > 2.0).count();
    let first = times.first().copied().unwrap_or_default();
    let mean = times.iter().sum::<f64>() / times.len().max(1) as f64;
    times.sort_by(f64::total_cmp);
    let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
    println!(
        "step: mean {mean:.3} ms, median {:.3} ms, 99% {:.3} ms, longest {:.3} ms, \
         first {first:.3} ms, {slow} of {} over 2 ms",
        at(0.5),
        at(0.99),
        at(1.0),
        times.len()
    );
    if options.land {
        println!(
            "steps until the one locked up hears that there is no way: {told:?}, then {thinks}"
        );
    }
    println!(
        "walking at once: {most_walking} of {}, checksum {:016x}",
        options.walkers,
        game.checksum()
    );
    if options.costs {
        println!("{}", game.take_costs());
    }
    Ok(())
}

fn walking(game: &Game) -> usize {
    let world = game.world();
    let walks = |id: &u64| matches!(world.walking(*id), Walking::Walking | Walking::OnLink);
    let walkers = world.find_by_tag("walker");
    walkers.iter().filter(|id| walks(id)).count()
}

// ---------------------------------------------------------------- the world

fn make(folder: &Path, options: &Options) -> Result<PathBuf, Box<dyn Error>> {
    fs::create_dir_all(folder.join("levels"))?;
    let size = options.size;
    let mut text = "BSLEVEL 2\nlevel \"Rooms\"\n".to_owned();
    let _ = writeln!(text, "world\n  size {size} 60 {size}");
    let navigates = !options.still && !options.driven;
    if navigates {
        text += "  navigation radius 0.4 height 1.8 climb 0.35 slope 50\n";
    }
    if let Some(parts) = options.parts {
        let _ = writeln!(text, "  parts {parts} far 0");
    }
    for (name, kind, code) in [
        ("wanderer", AssetKind::Script, WANDERER),
        ("driven", AssetKind::Script, DRIVEN),
        ("runner", AssetKind::Script, RUNNER),
        ("locked", AssetKind::Script, LOCKED),
        ("hunter", AssetKind::Mind, HUNTER),
    ] {
        let ending = if kind == AssetKind::Mind {
            "bsmind"
        } else {
            "luau"
        };
        let file = format!("{name}.{ending}");
        fs::write(folder.join(&file), code)?;
        let asset = Asset::from_file(folder, kind, &file)?;
        let _ = write!(
            text,
            "asset {name} {} \"{file}\"\n  sha256 {}\n  bytes {}\n",
            kind.as_str(),
            asset.sha256,
            asset.bytes
        );
    }
    let edge = size / 2.0;
    let height = |x: f32, z: f32| {
        if options.ground || options.land {
            (x / 9.0).sin() * (z / 9.0).cos()
        } else {
            0.0
        }
    };
    if options.land {
        let file = folder.join("hills.land");
        let place = |point: usize| point as f32 - edge;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        Land::build(&file, size as usize / TILE, 0, threads, |x, z, to| {
            *to.height = height(place(x), place(z));
        })?;
        let asset = Asset::from_file(folder, AssetKind::Ground, "hills.land")?;
        let _ = write!(
            text,
            "asset hills {} \"hills.land\"\n  sha256 {}\n  bytes {}\nterrain\n  size {size}\n  file hills\n",
            AssetKind::Ground.as_str(),
            asset.sha256,
            asset.bytes
        );
    } else if options.ground {
        let along = (size as usize).next_power_of_two() + 1;
        let _ = writeln!(text, "terrain\n  size {size}\n  heights {along} {along}");
        for row in 0..along {
            let z = row as f32 / (along - 1) as f32 * size - edge;
            let _ = write!(text, "  row {row}");
            for column in 0..along {
                let x = column as f32 / (along - 1) as f32 * size - edge;
                let _ = write!(text, " {:.3}", height(x, z));
            }
            text += "\n";
        }
    } else {
        let _ = write!(
            text,
            "entity 1 \"Floor\"\n  position 0 -0.5 0\n  always\n  collider box {size} 1 {size} static\n"
        );
    }
    let mut id = 10;
    let mut add = |text: &mut String, body: String| {
        let _ = write!(text, "entity {id} \"Thing {id}\"\n{body}");
        id += 1;
    };
    // Walls between the rooms, each with a doorway of 3 m in its middle.
    let rooms = (size / ROOM) as usize;
    let half = (ROOM - 3.0) / 2.0;
    for line in 1..rooms {
        let across = line as f32 * ROOM - edge;
        for room in 0..rooms {
            let from = room as f32 * ROOM - edge;
            for middle in [from + half / 2.0, from + ROOM - half / 2.0] {
                for (x, z, wide, deep) in [(across, middle, 0.4, half), (middle, across, half, 0.4)]
                {
                    if options.land && !(-8.0..=40.0).contains(&z) {
                        continue;
                    }
                    let y = height(x, z) + 1.0;
                    add(
                        &mut text,
                        format!(
                            "  position {x} {y:.3} {z}\n  collider box {wide} 4 {deep} static\n"
                        ),
                    );
                }
            }
        }
    }
    // In rows through every room, away from its walls.
    let mut placed = 0;
    for turn in 0.. {
        let row = rooms / 2 * rooms;
        let used = match options.land {
            true => row..row + rooms,
            false => 0..rooms * rooms,
        };
        for room in used {
            if placed == options.walkers {
                break;
            }
            let x = (room % rooms) as f32 * ROOM - edge + 2.0 + (turn % 9) as f32 * 1.5;
            let z = (room / rooms) as f32 * ROOM - edge + 2.0 + (turn / 9) as f32 * 1.5;
            let y = height(x, z) + 0.1;
            let walk = if options.still {
                "\n"
            } else if options.driven {
                "\n  script driven\n"
            } else if options.minds {
                match placed % 2 {
                    0 => " red\n  walker speed 3\n  mind hunter\n  senses of blue\n",
                    _ => " blue\n  walker speed 3\n  mind hunter\n  senses of red\n",
                }
            } else {
                "\n  walker speed 3\n  script wanderer\n"
            };
            add(
                &mut text,
                format!(
                    "  position {x} {y:.3} {z}\n  \
                     collider capsule 0.3 1.8 character 70 offset 0 0.9 0\n  tags walker{walk}"
                ),
            );
            placed += 1;
        }
        if placed == options.walkers {
            break;
        }
    }
    if options.parts.is_some() {
        // The doorways of the middle row are on its way.
        let z = (rooms / 2) as f32 * ROOM - edge + ROOM / 2.0;
        let from = -edge + 4.0;
        let y = height(from, z) + 0.1;
        let _ = write!(
            text,
            "entity 2 \"Runner\"\n  position {from} {y:.3} {z}\n  always\n  script runner\n  \
             collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n\
             entity 3 \"Eye\"\n  parent 2\n  position 0 1.7 0\n  \
             camera fov 60 near 0.1 far 200 active\n"
        );
    }
    if options.land && navigates {
        let (x, z) = (8.0 - edge, (rooms / 2) as f32 * ROOM - edge + 13.0);
        let y = height(x, z);
        let _ = write!(
            text,
            "entity {LOCKED_UP} \"Locked up\"\n  position {x} {:.3} {z}\n  walker speed 3\n  script locked\n  \
             collider capsule 0.3 1.8 character 70 offset 0 0.9 0\n",
            y + 0.1
        );
        for (n, (to_x, to_z)) in [(1.5, 0.0), (-1.5, 0.0), (0.0, 1.5), (0.0, -1.5)]
            .into_iter()
            .enumerate()
        {
            let (wide, deep) = if to_x == 0.0 { (3.4, 0.4) } else { (0.4, 3.4) };
            let _ = write!(
                text,
                "entity {} \"Wall {n}\"\n  position {} {y:.3} {}\n  collider box {wide} 6 {deep} static\n",
                n + 5,
                x + to_x,
                z + to_z
            );
        }
    }
    let level = folder.join("levels/rooms.bslevel");
    fs::write(&level, text)?;
    Ok(level)
}
