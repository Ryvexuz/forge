//! What a step and a picture cost the processor in levels with ten times as much in them as usual,
//! without drawing: `cargo run --release -p game-runtime --example scale_bench -- [CASE…]`
//!
//! - `--count N` instead of the number of things each case has by itself
//! - `--steps 300`, `--costs` for the parts of a step
//! - `--remember` for a saved game that keeps what the level is like, which it takes in every 600
//!   steps
//!
//! The checksum tells whether two versions of the engine play the same game.

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Instant;

use game_runtime::world::{Game, GameOptions, Project};
use live_link::level_document::{Asset, AssetKind};

/// Things that only wait for something to happen, as most of a level does.
const WAITS: &str = r#"
local P = parameters({ health = 100 })
function on_event(name, data)
    if name == "hurt" then P.health -= data.by end
end
"#;

/// Looks around for its target now and then, and remembers how it is.
const LIVES: &str = r#"
local state = persist({ anger = 0, seen = 0 })
local home = vector.zero
function start()
    home = entity.position
    task.spawn(function()
        while true do
            task.wait(0.5)
            entity:set("mood", if state.anger > 3 then "angry" else "calm")
        end
    end)
end
function fixed_update(dt)
    state.anger = math.max(0, state.anger - dt)
    local other = world.find("Thing 7")
    if other and other.valid then
        local far = vector.magnitude(other.position - entity.position)
        if far < 20 and math.random(60) == 1 then
            state.seen += 1
            entity:send("hurt", { by = 1, from = entity })
        end
    end
    local at = entity.position
    entity.position = vector.create(at.x, home.y + math.sin(world.time() + home.x) * 0.1, at.z)
end
function on_event(name, data)
    if name == "hurt" then state.anger += data.by end
end
"#;

/// Walks about and tells its figure how fast.
const FIGURE: &str = r#"
local turn = math.random() * 6.28
function fixed_update(dt)
    turn += dt * 0.5
    local pace = 1.5 + math.sin(turn * 0.7) * 1.5
    entity:animate("ahead", pace)
    entity:animate("side", 0)
    entity:animate("working", pace < 0.2)
    local way = vector.create(math.sin(turn), 0, math.cos(turn)) * -pace
    entity.rotation = vector.create(0, math.deg(turn), 0)
    entity.velocity = vector.create(way.x, entity.velocity.y, way.z)
end
"#;

/// Throws a crate in every step, and each is gone after two seconds.
const THROWS: &str = r#"
function fixed_update(dt)
    local way = vector.create(math.random() - 0.5, 1, math.random() - 0.5)
    local crate = world.spawn("crate", entity.position + vector.create(0, 1, 0), { lifetime = 2 })
    crate.velocity = way * 6
end
"#;

/// Counts what hits it.
const CRATE: &str = r#"
local hits = 0
function on_collision(other)
    hits += 1
end
"#;

/// Two sides look out for each other, and else stand and wait.
const GUARD: &str = r#"{ "format": "mind", "version": 1, "root": { "do": "first", "children": [
    { "do": "wait", "name": "Far", "seconds": 1, "when": ["target", "distance target > 5"] },
    { "do": "wait", "name": "Near", "seconds": 1, "when": ["target", "sees target"] },
    { "do": "wait", "seconds": 1 } ] } }"#;

/// What a case has, how many of them, and how far they are apart.
const CASES: [(&str, usize, f32); 8] = [
    ("still", 20_000, 3.0),
    ("waiting", 5_000, 3.0),
    ("living", 2_000, 3.0),
    ("figures", 300, 2.5),
    ("far-figures", 300, 2.5),
    ("minds", 400, 1.9),
    ("effects", 200, 5.0),
    ("throwing", 10, 6.0),
];

struct How {
    steps: usize,
    costs: bool,
    remember: bool,
}

impl Default for How {
    fn default() -> Self {
        Self {
            steps: 300,
            costs: false,
            remember: false,
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    threads::for_frames();
    let (mut count, mut how) = (None, How::default());
    let mut only = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a number"));
        match arg.as_str() {
            "--count" => count = Some(value()?.parse()?),
            "--steps" => how.steps = value()?.parse()?,
            "--costs" => how.costs = true,
            "--remember" => how.remember = true,
            name if CASES.iter().any(|case| case.0 == name) => only.push(name.to_owned()),
            _ => return Err(format!("`{arg}` is not known").into()),
        }
    }
    let folder = std::env::temp_dir().join(format!("forge-scale-bench-{}", std::process::id()));
    let mut result = Ok(());
    for (name, usual, apart) in CASES {
        if result.is_ok() && (only.is_empty() || only.iter().any(|only| only == name)) {
            fs::create_dir_all(&folder)?;
            result = run(&folder, name, count.unwrap_or(usual), apart, &how);
            fs::remove_dir_all(&folder)?;
        }
    }
    result
}

/// The entity number `n` of a case, without its first lines.
fn thing(name: &str, n: usize) -> String {
    match name {
        "still" => "  model barrel\n  collider box 0.6 0.9 0.6 static\n".to_owned(),
        "waiting" => "  model barrel\n  script waits\n".to_owned(),
        "living" => "  model barrel\n  script lives\n".to_owned(),
        "figures" | "far-figures" => "  model figure graph moves\n  \
             collider capsule 0.34 1.8 character 75 friction 0 bounce 0 offset 0 0.9 0\n  \
             script figure_script\n"
            .to_owned(),
        "minds" => {
            let [own, other] = if n.is_multiple_of(2) {
                ["red", "blue"]
            } else {
                ["blue", "red"]
            };
            format!(
                "  collider capsule 0.3 1.8 character 70 offset 0 0.9 0\n  walker speed 4\n  \
                 mind guard\n  senses sight 14 angle 120 of {other}\n  tags {own}\n"
            )
        }
        "throwing" => "  script throws\n".to_owned(),
        _ => "  effect smoke\n".to_owned(),
    }
}

fn level(folder: &Path, name: &str, count: usize, apart: f32) -> Result<String, Box<dyn Error>> {
    let foundry = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/foundry");
    let written = [
        ("waits", AssetKind::Script, "waits.luau", WAITS),
        ("lives", AssetKind::Script, "lives.luau", LIVES),
        ("figure_script", AssetKind::Script, "figure.luau", FIGURE),
        ("throws", AssetKind::Script, "throws.luau", THROWS),
        ("crate_script", AssetKind::Script, "crate.luau", CRATE),
        ("guard", AssetKind::Mind, "guard.bsmind", GUARD),
    ];
    let copied = [
        ("barrel", AssetKind::Model, "models/barrel.glb"),
        ("figure", AssetKind::Model, "models/worker_1.glb"),
        ("moves", AssetKind::Animation, "models/worker.bsanim"),
        ("smoke", AssetKind::Effect, "effects/chimney.bsfx"),
    ];
    for (_, _, path, text) in written {
        fs::write(folder.join(path), text)?;
    }
    for name in ["models", "effects", "textures"] {
        fs::create_dir_all(folder.join(name))?;
    }
    for (_, _, path) in copied {
        fs::copy(foundry.join(path), folder.join(path))?;
    }
    let mut pictures = Vec::new();
    for file in fs::read_dir(foundry.join("textures"))? {
        let name = file?
            .file_name()
            .into_string()
            .map_err(|_| "a strange name")?;
        let path = format!("textures/{name}");
        fs::copy(foundry.join(&path), folder.join(&path))?;
        let id = name.replace('.', "_");
        pictures.push((format!("{id}_texture"), AssetKind::Texture, path));
    }
    let mut out = "BSLEVEL 2\nlevel \"Scale\"\n".to_owned();
    let files = written.map(|(id, kind, path, _)| (id, kind, path));
    let files = files.into_iter().chain(copied);
    let files = files.map(|(id, kind, path)| (id.to_owned(), kind, path.to_owned()));
    for (id, kind, path) in files.chain(pictures) {
        let asset = Asset::from_file(folder, kind, &path)?;
        let (sha256, bytes) = (&asset.sha256, asset.bytes);
        writeln!(
            out,
            "asset {id} {} \"{path}\"\n  sha256 {sha256}\n  bytes {bytes}",
            kind.as_str()
        )?;
    }
    out += "prefab crate\n  node 1 \"Crate\"\n    model barrel\n    \
            collider box 0.6 0.9 0.6 dynamic 20\n    script crate_script\n";
    let side = (count as f32).sqrt().ceil() as usize;
    let half = side as f32 * apart / 2.0;
    let wide = half * 2.0 + 60.0;
    writeln!(
        out,
        "world\n  size {} 60 {}\n  navigation radius 0.4 height 1.8 climb 0.35 slope 50",
        wide + 20.0,
        wide + 20.0
    )?;
    writeln!(
        out,
        "entity 1 \"Floor\"\n  position 0 -0.5 0\n  collider box {wide} 1 {wide} static"
    )?;
    // Far figures are behind the camera, and a long way off.
    let eye = if name == "far-figures" {
        half + 25.0
    } else {
        0.0
    };
    writeln!(out, "entity 2 \"Eye\"\n  position 0 2 {}", half + 4.0 + eye)?;
    if name == "far-figures" {
        out += "  rotation 0 1 0 0\n";
    }
    out += "  camera\n";
    for n in 0..count {
        let x = (n % side) as f32 * apart - half;
        let z = (n / side) as f32 * apart - half;
        writeln!(out, "entity {} \"Thing {n}\"\n  position {x} 0 {z}", n + 10)?;
        out += &thing(name, n);
    }
    Ok(out)
}

fn run(
    folder: &Path,
    name: &str,
    count: usize,
    apart: f32,
    how: &How,
) -> Result<(), Box<dyn Error>> {
    let path = folder.join("scale.bslevel");
    let steps = how.steps;
    let mut text = level(folder, name, count, apart)?;
    if how.remember {
        text = text.replacen("world\n", "world\n  remember\n", 1);
    }
    fs::write(&path, text)?;
    let begin = Instant::now();
    let mut game = Game::new(Project::open(&path)?, GameOptions::default())?;
    for _ in 0..60 {
        game.step()?;
    }
    let load = begin.elapsed();
    game.count_costs(how.costs);
    let mut times = [Vec::new(), Vec::new()];
    for _ in 0..steps {
        let begin = Instant::now();
        game.step()?;
        let stepped = Instant::now();
        std::hint::black_box(game.picture());
        times[0].push((stepped - begin).as_secs_f64() * 1e3);
        times[1].push(stepped.elapsed().as_secs_f64() * 1e3);
    }
    if let Some(fault) = game.take_faults().first() {
        return Err(fault.to_string().into());
    }
    for times in &mut times {
        times.sort_by(f64::total_cmp);
    }
    let [step, picture] = &times;
    println!(
        "{name:>12} {count:>6}: step median {:.3} ms, 99% {:.3} ms, longest {:.3} ms; picture median {:.3} ms; \
         first second {:.0} ms, checksum {:016x}",
        step[steps / 2],
        step[steps * 99 / 100],
        step[steps - 1],
        picture[steps / 2],
        load.as_secs_f64() * 1e3,
        game.checksum()
    );
    if how.costs {
        println!("{}", game.take_costs());
    }
    Ok(())
}
