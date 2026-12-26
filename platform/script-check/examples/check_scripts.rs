//! Checks every script below some folders and says how long that takes.
//!
//! ```text
//! cargo run --release -p script-check --example check_scripts -- <project folder>…
//! ```

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use script_check::{Checker, Place};

fn read(root: &Path, folder: &Path, files: &mut BTreeMap<String, String>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            read(root, &path, files);
        } else if path.extension().is_some_and(|end| end == "luau") || path.ends_with(".luaurc") {
            let name = path.strip_prefix(root).unwrap_or(&path);
            let name = name.to_string_lossy().replace('\\', "/");
            if let Ok(text) = std::fs::read_to_string(&path) {
                files.insert(name, text);
            }
        }
    }
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

/// The middle and the slowest of several runs.
fn repeat(times: usize, mut run: impl FnMut(usize)) -> (f64, f64) {
    let mut all: Vec<f64> = (0..times)
        .map(|round| {
            let start = Instant::now();
            run(round);
            ms(start.elapsed())
        })
        .collect();
    all.sort_by(f64::total_cmp);
    (all[times / 2], all[times - 1])
}

fn main() {
    let mut wrong = 0;
    for root in std::env::args().skip(1) {
        let mut files = BTreeMap::new();
        read(Path::new(&root), Path::new(&root), &mut files);
        let start = Instant::now();
        let mut checker = Checker::new().expect("the script API is right");
        let made = start.elapsed();
        for (name, text) in &files {
            if let Some(folder) = name.strip_suffix(".luaurc") {
                checker.set_settings(folder, Some(text)).expect(name);
            } else {
                checker.set(name, Some(text));
            }
        }
        let start = Instant::now();
        let problems = checker.check_all();
        let cold = start.elapsed();
        for (script, list) in &problems {
            for problem in list {
                let at = problem.range.start;
                println!(
                    "{script}:{}:{}: {:?} {}: {}",
                    at.line + 1,
                    at.column + 1,
                    problem.severity,
                    problem.code,
                    problem.text
                );
                wrong += usize::from(problem.severity <= script_check::Severity::Type);
            }
        }
        let lines: usize = problems
            .keys()
            .map(|name| files[name].lines().count())
            .sum();
        println!(
            "{root}: {} scripts, {lines} lines. The script API took {:.0} ms, all scripts {:.0} ms",
            problems.len(),
            ms(made),
            ms(cold)
        );

        // One more letter, as while typing, in the longest script and in the most used module.
        let longest = problems.keys().max_by_key(|name| files[*name].len());
        let module = problems.keys().max_by_key(|name| {
            let stem = name.trim_end_matches(".luau").rsplit('/').next();
            let word = format!("/{}\")", stem.unwrap_or_default());
            files.values().filter(|text| text.contains(&word)).count()
        });
        for (what, name) in [("longest", longest), ("most used", module)] {
            let Some(name) = name else { continue };
            // A module ends with what it returns.
            let text = files[name].trim_end();
            let (text, rest) = text.split_at(text.rfind("\nreturn").unwrap_or(text.len()));
            let mut again = 0;
            let (middle, most) = repeat(21, |round| {
                checker.set(
                    name,
                    Some(&format!("{text}\nlocal x{round} = {round}{rest}")),
                );
                checker.check(name);
                again = checker.check_all().len();
            });
            println!(
                "  a keystroke in {name} ({what}): {middle:.1} ms, at most {most:.1} ms, with {again} other scripts"
            );
            let line = text.matches('\n').count() as u32 + 1;
            let (middle, most) = repeat(21, |round| {
                checker.set(
                    name,
                    Some(&format!("{text}\nlocal x{round} = world.{rest}")),
                );
                let end = format!("local x{round} = world.").len() as u32;
                let list = checker.complete(name, Place::new(line, end));
                assert!(
                    list.list.iter().any(|entry| entry.label == "raycast"),
                    "{list:?}"
                );
            });
            println!("    with completion after `world.`: {middle:.1} ms, at most {most:.1} ms");
        }
    }
    std::process::exit(i32::from(wrong > 0));
}
