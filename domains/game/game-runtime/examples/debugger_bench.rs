//! What it costs a game that somebody could stop its scripts, while nobody does:
//! `cargo run --release -p game-runtime --features debugger --example debugger_bench`

use std::error::Error;
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use game_runtime::world::{Game, GameOptions, Project, STEP};
use game_script::debug::{Breakpoint, Debugger, Go};
use live_link::level_document::LevelDocument;

const FRAMES: usize = 1500;

/// Short calls and loops, which is where a debugger would be felt.
const BUSY: &str = "\
local function add(a, b)
    return a + b
end
function fixed_update(dt)
    local sum = 0
    for i = 1, 2000 do
        sum = add(sum, i % 7)
    end
    entity.position = vector.create(sum % 3, 0, 0)
end
function never()
    return 0
end
";

const WAYS: [(&str, bool, Option<&str>, bool); 5] = [
    ("nobody could stop it", false, None, false),
    ("somebody could", true, None, false),
    ("also at errors", true, None, true),
    ("a breakpoint elsewhere in the file", true, Some(""), false),
    (
        "a condition in each of its passes",
        true,
        Some("i < 0"),
        false,
    ),
];

fn main() -> Result<(), Box<dyn Error>> {
    let foundry = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/foundry");
    println!(
        "{FRAMES} steps each: what nine of ten take at least, and the median\nthe Foundry by day"
    );
    compare(&foundry.join("levels/day.bslevel"), &WAYS[..3], None)?;

    let folder = std::env::temp_dir().join(format!("forge-debugger-bench-{}", std::process::id()));
    fs::create_dir_all(&folder)?;
    let done = busy(&folder);
    fs::remove_dir_all(&folder)?;
    done
}

fn busy(folder: &Path) -> Result<(), Box<dyn Error>> {
    use live_link::level_document::{Asset, AssetKind, Components, Entity, Script};
    fs::write(folder.join("busy.luau"), BUSY)?;
    let mut level = LevelDocument::new("Busy");
    let asset = Asset::from_file(folder, AssetKind::Script, "busy.luau")?;
    level.assets.insert("busy".to_owned(), asset);
    let parts = Components {
        script: Some(Script {
            asset: "busy".to_owned(),
            ..Script::default()
        }),
        ..Components::default()
    };
    level.entities.insert(1, Entity::new("Busy", parts));
    let file = folder.join("busy.bslevel");
    level.save_to_path(&file)?;
    println!("one script with 2,000 calls in a step");
    compare(&file, &WAYS, Some("busy.luau"))
}

fn compare(
    level: &Path,
    ways: &[(&str, bool, Option<&str>, bool)],
    script: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let mut games = Vec::with_capacity(ways.len());
    for &(_, watched, condition, errors) in ways {
        let debugger = watched.then(|| Rc::new(Debugger::default()));
        if let Some(debugger) = &debugger {
            debugger.on_stop(|_| Go::On);
            debugger.stop_at_errors(errors);
            if let Some((condition, script)) = condition.zip(script) {
                let line = if condition.is_empty() { 12 } else { 7 };
                let condition = (!condition.is_empty()).then(|| condition.to_owned());
                debugger.set_breakpoints(
                    script,
                    vec![Breakpoint {
                        line,
                        condition,
                        ..Breakpoint::default()
                    }],
                );
            }
        }
        let options = GameOptions {
            debugger,
            ..GameOptions::default()
        };
        let game = Game::new(Project::open(level)?, options)?;
        games.push((game, Vec::with_capacity(FRAMES)));
    }
    // In turn, so that whatever else the computer does meets all of them.
    for frame in 0..FRAMES {
        for at in 0..games.len() {
            let turn = (at + frame) % games.len();
            let (game, times) = &mut games[turn];
            let start = Instant::now();
            game.frame(STEP)?;
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    for ((name, ..), (_, times)) in ways.iter().zip(&mut games) {
        times.sort_by(f64::total_cmp);
        let (low, middle) = (times[FRAMES / 10], times[FRAMES / 2]);
        println!("  {low:7.3} ms, median {middle:7.3} ms  {name}");
    }
    Ok(())
}
