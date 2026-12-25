//! The scripts that come with the engine are examples, so the editor must have nothing against them.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use script_screen::Scripts;
use studio_ui::Context;

fn scripts(root: &Path, folder: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scripts(root, &path, found);
        } else if path.extension().is_some_and(|ending| ending == "luau") {
            let path = path.strip_prefix(root).unwrap().to_str().unwrap();
            found.push(path.replace('\\', "/"));
        }
    }
}

fn check(project: &str) {
    let forge = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let root: PathBuf = forge.join(project).canonicalize().unwrap();
    let mut paths = Vec::new();
    scripts(&root, &root, &mut paths);
    assert!(!paths.is_empty());
    let ctx = Context::default();
    let mut all = Scripts::new(&root);
    let end = Instant::now() + Duration::from_secs(40);
    while all.problems().len() < paths.len() || all.is_busy() {
        assert!(Instant::now() < end, "{:?}", all.problems().keys());
        assert_eq!(all.failed(), None);
        all.update(&ctx, &paths);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(all.settings_problems().next(), None);
    let mut wrong = String::new();
    for (path, problems) in all.problems() {
        for problem in problems {
            let line = problem.range.start.line + 1;
            wrong += &format!("{path}:{line}: {}\n", problem.text);
        }
    }
    assert!(wrong.is_empty(), "{project}\n{wrong}");
}

#[test]
fn key_and_door() {
    check("platform/game-script/examples/key_and_door");
}

#[test]
fn foundry() {
    check("domains/game/game-runtime/examples/foundry");
}

#[test]
fn every_other_example() {
    let forge = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut found = Vec::new();
    for folder in [
        "domains/game/game-runtime/examples",
        "host/studio/templates",
    ] {
        for project in std::fs::read_dir(forge.join(folder)).unwrap() {
            let path = project.unwrap().path();
            let mut paths = Vec::new();
            if path.is_dir() && !path.ends_with("foundry") {
                scripts(&path, &path, &mut paths);
            }
            if !paths.is_empty() {
                let name = path.file_name().unwrap().to_str().unwrap();
                check(&format!("{folder}/{name}"));
                found.push(name.to_owned());
            }
        }
    }
    for name in ["first_level", "night_watch", "skid_yard", "wood"] {
        assert!(found.iter().any(|found| found == name), "{found:?}");
    }
}
