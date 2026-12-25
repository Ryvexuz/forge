//! A large generated world that is loaded in parts, crossed at 50 m/s:
//! `cargo run --release -p game-runtime --example stream_bench -- [OPTIONS]`
//!
//! - `--entities 100000`, `--size 10000` (metres), `--models 200`
//! - `--seconds 200` of the game; `--paced` lets as much real time pass, as in a game that is
//!   played. Otherwise frames follow one another at once, which leaves less time for reading.
//! - `--whole` loads the level without parts, for comparison
//! - `--far 2000` draws stand-ins up to so many metres
//! - `--ground` adds hills
//! - `--land` adds hills with a point for each metre, in a file of their own. The size becomes a
//!   multiple of 128 metres
//! - `--gpu` draws every frame, 1280 by 720; `--picture FILE` writes the last one as PPM

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use game_runtime::world::{Game, GameOptions, Project, STEP};
use game_script::GameHost as _;
use live_link::land::{Land, TILE};
use live_link::level_document::{Asset, AssetKind};

const RUNNER: &str = "
function control(dt)
    entity.velocity = vector.create(50, entity.velocity.y, 0)
end
";

/// Remembers something and does something, as a lamp or an animal would.
const THING: &str = "
local state = persist({ seen = 0 })
function start() entity:set('mood', math.random(5)) end
function on_return() state.seen += 1 end
function fixed_update(dt)
    if math.random(60) == 1 then entity:set('mood', math.random(5)) end
end
";

struct Options {
    entities: usize,
    size: f32,
    models: usize,
    seconds: f64,
    far: f32,
    paced: bool,
    whole: bool,
    ground: bool,
    land: bool,
    gpu: bool,
    picture: Option<PathBuf>,
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut options = Options {
        entities: 100_000,
        size: 10_000.0,
        models: 200,
        seconds: 200.0,
        far: 0.0,
        paced: false,
        whole: false,
        ground: false,
        land: false,
        gpu: false,
        picture: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a number"));
        match arg.as_str() {
            "--entities" => options.entities = value()?.parse()?,
            "--size" => options.size = value()?.parse()?,
            "--models" => options.models = value()?.parse()?,
            "--seconds" => options.seconds = value()?.parse()?,
            "--far" => options.far = value()?.parse()?,
            "--paced" => options.paced = true,
            "--whole" => options.whole = true,
            "--ground" => options.ground = true,
            "--land" => options.land = true,
            "--gpu" => options.gpu = true,
            "--picture" => options.picture = Some(value()?.into()),
            _ => return Err(format!("`{arg}` is not known").into()),
        }
    }
    if options.land {
        let tiles = (options.size / TILE as f32).round().clamp(1.0, 256.0);
        options.size = tiles * TILE as f32;
    }
    let folder = std::env::temp_dir().join(format!("forge-stream-bench-{}", std::process::id()));
    let result = make(&folder, &options).and_then(|level| cross(&level, &options));
    fs::remove_dir_all(&folder)?;
    result
}

// ---------------------------------------------------------------- the crossing

fn cross(level: &Path, options: &Options) -> Result<(), Box<dyn Error>> {
    let before = memory();
    let start = Instant::now();
    let project = Project::open(level)?;
    println!("open the project: {:.2} s", start.elapsed().as_secs_f64());
    let smooth = GameOptions {
        smooth: true,
        ..GameOptions::default()
    };
    let mut game = Game::new(project, smooth)?;
    println!("level is there:   {:.2} s", start.elapsed().as_secs_f64());
    let mut painter = options.gpu.then(painter::Painter::new).transpose()?;
    // Until everything around the start is there.
    let mut frames = 0;
    let mut shown = None;
    loop {
        let steps = game.frame(STEP)?;
        if let Some(painter) = &mut painter {
            painter.draw(&game)?;
        }
        frames += 1;
        if steps > 0 && shown.is_none() {
            shown = Some(start.elapsed());
        }
        if steps > 0 && game.world().parts_report().coming == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    println!(
        "first step:       {:.2} s, all around the start: {:.2} s, {frames} frames",
        shown.unwrap_or_default().as_secs_f64(),
        start.elapsed().as_secs_f64()
    );
    println!("memory:           {} MiB", memory() - before);

    game.world_mut().reset_parts_report();
    let count = (options.seconds / STEP) as usize;
    let mut times = Vec::with_capacity(count);
    let mut drawing = Vec::new();
    let mut frames = Vec::with_capacity(count);
    let (mut most_memory, mut most_bytes, mut most_entities, mut still) = (0, 0, 0, 0);
    let begin = Instant::now();
    for n in 0..count {
        let frame = Instant::now();
        let before = Thread::now();
        still += usize::from(game.frame(STEP)? == 0);
        let mut spent = Spent {
            game: frame.elapsed().as_secs_f64() * 1000.0,
            groups: game.world().parts_report().last.as_secs_f64() * 1000.0,
            ..Spent::default()
        };
        times.push(spent.game);
        if let Some(painter) = &mut painter {
            let frame = Instant::now();
            painter.draw(&game)?;
            let time = frame.elapsed().as_secs_f64() * 1000.0;
            (spent.drawing, spent.models) = (time, painter.models);
            spent.waiting = painter.waiting;
            drawing.push(time);
        } else {
            std::hint::black_box(game.picture());
        }
        let (after, all) = (Thread::now(), frame.elapsed().as_secs_f64() * 1000.0);
        spent.queued = after.queued - before.queued;
        spent.blocked = (all - spent.queued - (after.ran - before.ran)).max(0.0);
        spent.pages = after.pages - before.pages;
        frames.push(spent);
        if n % 60 == 0 {
            most_memory = most_memory.max(memory());
            let report = game.world().parts_report();
            most_bytes = most_bytes.max(report.bytes);
            most_entities = most_entities.max(game.world().entities().len());
        }
        if options.paced {
            let due = Duration::from_secs_f64((n + 1) as f64 * STEP);
            std::thread::sleep(due.saturating_sub(begin.elapsed()));
        }
    }
    if let Some(fault) = game.take_faults().first() {
        return Err(fault.to_string().into());
    }
    let runner = game.world().find_by_name("Runner").ok_or("no runner")?;
    let at = game
        .world()
        .transform(runner)
        .ok_or("no runner")?
        .translation;
    println!("after {} s:      the runner is at {at:?}", options.seconds);
    tell("frame", &mut times);
    if !drawing.is_empty() {
        tell("drawing", &mut drawing);
    }
    compare(&frames);
    if let (Some(painter), Some(file)) = (&mut painter, &options.picture) {
        painter.write(&game, file)?;
    }
    println!("frames without a step: {still}");
    println!(
        "most: {} MiB of memory, {} MiB of models, {most_entities} entities",
        most_memory - before,
        most_bytes / (1024 * 1024)
    );
    println!("{:?}", game.world().parts_report());
    for (level, line) in game.world_mut().take_log().iter().take(5) {
        println!("{level:?}: {line}");
    }
    Ok(())
}

/// Milliseconds of the main thread in one frame.
#[derive(Clone, Copy, Debug, Default)]
struct Spent {
    game: f64,
    /// Of these, for groups of entities that come and go.
    groups: f64,
    drawing: f64,
    /// Of these, for models that come and go.
    models: f64,
    /// Of these, until the graphics card was done with the frame before the last.
    waiting: f64,
    /// Of all this, while other programs had the processor.
    queued: f64,
    /// Of all this, until something else was done, the waiting for the card among it. The system
    /// counts in steps, so this is a few milliseconds off.
    blocked: f64,
    /// Pages of memory that had to be read from the disk.
    pages: u64,
}

/// Says how much longer frames are than those around them, a second to each side, and whether that
/// is because something was loaded. What there is to draw changes on the way, so one median for all
/// of it would say little.
fn compare(frames: &[Spent]) {
    const AROUND: usize = 60;
    const MUCH: f64 = 4.0;
    let whole = |f: &Spent| f.game + f.drawing;
    let loading = |f: &Spent| f.groups + f.models;
    let median = |values: &mut Vec<f64>| {
        values.sort_by(f64::total_cmp);
        values[values.len() / 2]
    };
    let mut over: Vec<(f64, usize)> = (0..frames.len())
        .map(|n| {
            let near = &frames[n.saturating_sub(AROUND)..(n + AROUND + 1).min(frames.len())];
            let usual = median(&mut near.iter().map(whole).collect());
            (whole(&frames[n]) - usual, n)
        })
        .collect();
    over.sort_by(|a, b| b.0.total_cmp(&a.0));
    let much: Vec<_> = over.iter().filter(|(more, _)| *more > MUCH).collect();
    // Without what it spent on loading, it would not be one of them.
    let to_blame = |(more, n): &&&(f64, usize)| more - loading(&frames[*n]) <= MUCH;
    println!(
        "{} of {} frames took over {MUCH} ms more than those around them, {} of them because of \
         loading",
        much.len(),
        frames.len(),
        much.iter().filter(to_blame).count()
    );
    let mut loads: Vec<f64> = frames.iter().map(loading).collect();
    tell("loading", &mut loads);
    for (more, n) in over.iter().take(8) {
        let Spent {
            game,
            groups,
            drawing,
            models,
            waiting,
            queued,
            blocked,
            pages,
        } = frames[*n];
        println!(
            "  frame {n:>5}: {more:>5.1} ms more. Game {game:.1} with {groups:.1} for groups, \
             drawing {drawing:.1} with {models:.1} for models and {waiting:.1} of waiting, \
             {queued:.1} without a processor, {blocked:.1} blocked, {pages} pages from the disk"
        );
    }
}

fn tell(what: &str, times: &mut [f64]) {
    let slow = times.iter().filter(|ms| **ms > 16.7).count();
    times.sort_by(f64::total_cmp);
    let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
    println!(
        "{what:>8}: median {:.2} ms, 99% {:.2} ms, 99.9% {:.2} ms, longest {:.2} ms, {slow} over 16.7 ms",
        at(0.5),
        at(0.99),
        at(0.999),
        at(1.0)
    );
}

/// What the system says of this thread so far, or nothing where it does not.
struct Thread {
    /// Milliseconds on a processor.
    ran: f64,
    /// Milliseconds that it waited for one.
    queued: f64,
    /// Pages that had to be read from the disk.
    pages: u64,
}

impl Thread {
    fn now() -> Self {
        let read = |file| fs::read_to_string(file).unwrap_or_default();
        let times = read("/proc/thread-self/schedstat");
        let mut times = times.split(' ').map(|n| n.parse().unwrap_or(0.0) / 1e6);
        let stat = read("/proc/thread-self/stat");
        // The name before this may have spaces. Then come the state and eight more numbers.
        let numbers = stat.rsplit(')').next().unwrap_or_default();
        let pages = numbers.split_whitespace().nth(9);
        Self {
            ran: times.next().unwrap_or(0.0),
            queued: times.next().unwrap_or(0.0),
            pages: pages.and_then(|n| n.parse().ok()).unwrap_or(0),
        }
    }
}

/// What this process has in memory, in MiB, as far as the system says.
fn memory() -> usize {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("RssAnon:"));
    let number = line.and_then(|line| line.trim().split(' ').next()?.parse::<usize>().ok());
    number.unwrap_or(0) / 1024
}

// ---------------------------------------------------------------- the world

fn make(folder: &Path, options: &Options) -> Result<PathBuf, Box<dyn Error>> {
    let start = Instant::now();
    fs::create_dir_all(folder.join("levels"))?;
    let mut random = Random(7);
    let mut text = "BSLEVEL 2\nlevel \"Large\"\n".to_owned();
    let size = options.size;
    let _ = write!(text, "world\n  size {size} 200 {size}\n");
    if !options.whole {
        let _ = writeln!(text, "  parts 128 far {}", options.far);
    }
    for (name, code) in [("runner", RUNNER), ("thing", THING)] {
        fs::write(folder.join(format!("{name}.luau")), code)?;
        add(
            &mut text,
            folder,
            name,
            AssetKind::Script,
            &format!("{name}.luau"),
        )?;
    }
    for n in 0..options.models {
        let name = format!("model{n}");
        let file = format!("{name}.glb");
        fs::write(folder.join(&file), rock(&mut random)?)?;
        add(&mut text, folder, &name, AssetKind::Model, &file)?;
    }
    if options.land {
        let start = Instant::now();
        let tiles = (size / TILE as f32) as usize;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(6));
        let place = |point: usize| point as f32 - size / 2.0;
        Land::build(&folder.join("hills.land"), tiles, 3, threads, |x, z, to| {
            let height = hill(place(x), place(z));
            *to.height = height;
            // Rock on the heights, earth in the valleys, and grass between them.
            let rock = ((height - 12.0) * 16.0).clamp(0.0, 255.0) as u8;
            let earth = ((-height - 12.0) * 16.0).clamp(0.0, 255.0) as u8;
            to.shares
                .copy_from_slice(&[255 - rock - earth, rock, earth]);
        })?;
        let made = start.elapsed().as_secs_f64();
        let start = Instant::now();
        add(&mut text, folder, "hills", AssetKind::Ground, "hills.land")?;
        println!(
            "{0} by {0} points of ground, {1} MiB, made in {made:.1} s, hashed in {2:.2} s",
            tiles * TILE + 1,
            fs::metadata(folder.join("hills.land"))?.len() / (1024 * 1024),
            start.elapsed().as_secs_f64()
        );
        let _ = write!(
            text,
            "terrain\n  size {size}\n  file hills\n  layer Grass color 0.20 0.28 0.10\n  \
             layer Rock color 0.35 0.33 0.30\n  layer Earth color 0.30 0.20 0.12\n"
        );
    } else if options.ground {
        let _ = write!(text, "terrain\n  size {size}\n  heights 1025 1025\n");
        for z in 0..1025 {
            let _ = write!(text, "  row {z}");
            for x in 0..1025 {
                let hill = |scale: f32| (x as f32 / scale).sin() * (z as f32 / scale).cos();
                let height = 6.0 * hill(23.0) + 1.5 * hill(5.0);
                let _ = write!(text, " {height:.2}");
            }
            text += "\n";
        }
    } else {
        let _ = write!(
            text,
            "entity 5 \"Floor\"\n  position 0 -0.5 0\n  always\n  collider box {size} 1 {size} static\n"
        );
    }
    let ground = |x: f32, z: f32| if options.land { hill(x, z) } else { 0.0 };
    let edge = size / 2.0;
    let from = -edge + 20.0;
    let height = ground(from, 0.0) + 10.0;
    let _ = write!(
        text,
        "entity 1 \"Runner\"\n  position {from} {height} 0\n  always\n  script runner\n  \
         collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n\
         entity 2 \"Eye\"\n  parent 1\n  position 0 1.7 0\n  rotation 0 -0.7071068 0 0.7071068\n  \
         camera fov 60 near 0.1 far 2000 active\n"
    );
    // Every region of 1 km has models of its own, eight at a time.
    for n in 0..options.entities {
        let (mut x, mut z) = (random.within(edge), random.within(edge));
        // The runner needs a way.
        if z.abs() < 6.0 {
            z += 12.0;
        }
        x = x.clamp(-edge, edge);
        let region = ((x + edge) / 1000.0) as usize * 7 + ((z + edge) / 1000.0) as usize * 13;
        let model = (region * 8 + random.below(8)) % options.models;
        let (turn, rest_of_turn) = (random.within(std::f32::consts::PI)).sin_cos();
        // One in twenty is large, so that there is something to be seen from far away.
        let scale = if n % 20 == 7 { 8 } else { 1 };
        let rest = match n % 50 {
            0 => "script thing\n  collider sphere 1 sensor".to_owned(),
            1 => "collider box 1 1 1 dynamic 20".to_owned(),
            n if n % 4 == 0 => format!("collider mesh model{model} static"),
            _ => "collider box 1.5 2 1.5 static".to_owned(),
        };
        let y = ground(x, z) + 1.0;
        let _ = write!(
            text,
            "entity {} \"Thing {n}\"\n  position {x:.2} {y:.2} {z:.2}\n  rotation 0 {turn} 0 {rest_of_turn}\n  \
             scale {scale} {scale} {scale}\n  model model{model}\n  {rest}\n",
            n + 10
        );
    }
    let level = folder.join("levels/large.bslevel");
    println!(
        "{} entities on {size} by {size} m, {} models, level file {} MiB, made in {:.1} s",
        options.entities,
        options.models,
        text.len() / (1024 * 1024),
        start.elapsed().as_secs_f64()
    );
    fs::write(&level, text)?;
    Ok(level)
}

/// Metres above zero of hills up to 40 m high, with small bumps.
fn hill(x: f32, z: f32) -> f32 {
    let wave =
        |wide: f32, turn: f32| ((x + z * turn) / wide).sin() * ((z - x * turn) / wide + turn).cos();
    26.0 * wave(210.0, 0.3) + 9.0 * wave(61.0, -0.7) + 0.6 * wave(9.0, 1.3)
}

fn add(
    text: &mut String,
    folder: &Path,
    name: &str,
    kind: AssetKind,
    path: &str,
) -> Result<(), Box<dyn Error>> {
    let asset = Asset::from_file(folder, kind, path)?;
    let _ = write!(
        text,
        "asset {name} {} \"{path}\"\n  sha256 {}\n  bytes {}\n",
        kind.as_str(),
        asset.sha256,
        asset.bytes
    );
    Ok(())
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, count: usize) -> usize {
        (self.next() % count as u64) as usize
    }

    /// Between minus and plus this much.
    fn within(&mut self, most: f32) -> f32 {
        ((self.next() % 2_000_001) as f32 / 1_000_000.0 - 1.0) * most
    }
}

/// A rock of 6,000 triangles with a picture of 512 by 512 pixels, as a binary glTF file.
fn rock(random: &mut Random) -> Result<Vec<u8>, String> {
    const RINGS: usize = 50;
    const AROUND: usize = 60;
    let bumps: [f32; 6] = std::array::from_fn(|_| 2.0 + random.below(9) as f32);
    let mut data = Vec::new();
    let mut put = |values: &[f32]| values.iter().for_each(|v| data.extend(v.to_le_bytes()));
    let mut points = Vec::new();
    for ring in 0..=RINGS {
        for side in 0..=AROUND {
            let down = ring as f32 / RINGS as f32 * std::f32::consts::PI;
            let round = side as f32 / AROUND as f32 * std::f32::consts::TAU;
            let radius = 1.0
                + 0.1 * (bumps[0] * down).sin() * (bumps[1].round() * round).cos()
                + 0.05 * (bumps[2] * down).cos();
            let way = [
                down.sin() * round.cos(),
                down.cos(),
                down.sin() * round.sin(),
            ];
            points.push((way.map(|v| v * radius), way, [round / 6.3, down / 3.2]));
        }
    }
    let count = points.len();
    points.iter().for_each(|(at, _, _)| put(at));
    points.iter().for_each(|(_, way, _)| put(way));
    points.iter().for_each(|(_, _, uv)| put(uv));
    let mut indices = 0;
    for ring in 0..RINGS {
        for side in 0..AROUND {
            let a = (ring * (AROUND + 1) + side) as u32;
            let below = a + AROUND as u32 + 1;
            for index in [a, a + 1, below, a + 1, below + 1, below] {
                data.extend(index.to_le_bytes());
                indices += 1;
            }
        }
    }
    let [red, green, blue] = [0, 1, 2].map(|_| 90 + random.below(120));
    let mut pixels = Vec::with_capacity(512 * 512 * 4);
    for _ in 0..512 * 512 {
        let shade = random.below(40);
        pixels.extend([red, green, blue].map(|v| (v + shade) as u8));
        pixels.push(255);
    }
    let picture = mediaio::png::export_rgba_png_bytes(512, 512, &pixels)?;
    let geometry = data.len();
    data.extend(&picture);
    data.resize(data.len().next_multiple_of(4), 0);
    let (normals, uvs, faces) = (count * 12, count * 24, count * 32);
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}},"indices":3,"material":0}}]}}],
"materials":[{{"pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}},"metallicFactor":0}}}}],
"textures":[{{"source":0}}],"images":[{{"bufferView":4,"mimeType":"image/png"}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":{count},"type":"VEC3","min":[-1.2,-1.2,-1.2],"max":[1.2,1.2,1.2]}},
{{"bufferView":1,"componentType":5126,"count":{count},"type":"VEC3"}},
{{"bufferView":2,"componentType":5126,"count":{count},"type":"VEC2"}},
{{"bufferView":3,"componentType":5125,"count":{indices},"type":"SCALAR"}}],
"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{normals}}},
{{"buffer":0,"byteOffset":{normals},"byteLength":{normals}}},
{{"buffer":0,"byteOffset":{uvs},"byteLength":{}}},
{{"buffer":0,"byteOffset":{faces},"byteLength":{}}},
{{"buffer":0,"byteOffset":{geometry},"byteLength":{}}}],
"buffers":[{{"byteLength":{}}}]}}"#,
        count * 8,
        indices * 4,
        picture.len(),
        data.len()
    );
    let mut json = json.into_bytes();
    json.resize(json.len().next_multiple_of(4), b' ');
    let mut out = b"glTF".to_vec();
    out.extend(2_u32.to_le_bytes());
    out.extend((28 + json.len() as u32 + data.len() as u32).to_le_bytes());
    out.extend((json.len() as u32).to_le_bytes());
    out.extend(b"JSON");
    out.extend(json);
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(b"BIN\0");
    out.extend(data);
    Ok(out)
}

mod painter {
    //! Draws without a window, on the adapter that `WGPU_ADAPTER_NAME` names.

    use std::collections::VecDeque;
    use std::path::Path;
    use std::time::Instant;

    use game_runtime::world::{Game, Show};
    use gpu::scene::SceneCapture;

    pub struct Painter {
        capture: SceneCapture,
        show: Show,
        /// Milliseconds for new models in the last frame.
        pub models: f64,
        /// Milliseconds that the last frame waited for the graphics card.
        pub waiting: f64,
        /// The frames that the card may not have finished. As with a window, there are never more
        /// than two of them. Without a limit, any small thing the card is given would wait for all
        /// that is in its queue.
        under_way: VecDeque<gpu::wgpu::SubmissionIndex>,
    }

    impl Painter {
        pub fn new() -> Result<Self, String> {
            let capture = SceneCapture::new().map_err(|e| e.to_string())?;
            let adapter = &capture.renderer().context().adapter_info.name;
            gpu::require_named_adapter(adapter).map_err(|e| e.to_string())?;
            println!("drawing on {adapter}");
            Ok(Self {
                capture,
                show: Show::default(),
                models: 0.0,
                waiting: 0.0,
                under_way: VecDeque::new(),
            })
        }

        pub fn draw(&mut self, game: &Game) -> Result<(), String> {
            let start = Instant::now();
            self.show.sync(game, self.capture.renderer_mut())?;
            self.models = start.elapsed().as_secs_f64() * 1000.0;
            let capture = &mut self.capture;
            let size = (1280, 720);
            let shown = self.show.frame(&game.picture(), 0.0, |frame| {
                capture.draw(frame, size.0, size.1)
            });
            shown.map_err(|e| e.to_string())?;
            let ctx = self.capture.renderer().context();
            self.under_way.push_back(gpu::submit(&ctx.queue, []));
            self.waiting = 0.0;
            if self.under_way.len() > 2 {
                let start = Instant::now();
                let wait = gpu::wgpu::PollType::Wait {
                    submission_index: self.under_way.pop_front(),
                    timeout: None,
                };
                ctx.device.poll(wait).map_err(|e| e.to_string())?;
                self.waiting = start.elapsed().as_secs_f64() * 1000.0;
            }
            Ok(())
        }

        pub fn write(&mut self, game: &Game, file: &Path) -> Result<(), String> {
            let capture = &mut self.capture;
            let size = (1280, 720);
            let image = self.show.frame(&game.picture(), 0.0, |frame| {
                capture.capture(frame, size.0, size.1)
            });
            let image = image.map_err(|e| e.to_string())?;
            let mut data = format!("P6 {} {} 255\n", size.0, size.1).into_bytes();
            let pixels = image.rgba.as_chunks::<4>().0.iter();
            data.extend(pixels.flat_map(|pixel| &pixel[..3]));
            std::fs::write(file, data).map_err(|e| e.to_string())
        }
    }
}
