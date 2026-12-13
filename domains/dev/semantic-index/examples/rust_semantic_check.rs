//! Explicit offline acceptance check. Only builds and runs these fixed synthetic sources.
use code_editor::{Document, EditorConfig};
use semantic_index::{RustDocuments, RustLibrary, RustSite};
use std::{env, fs, path::Path, process::Command};

const LIB: &str = r##"mod wheel;
mod archive;
use wheel::offset;

fn indirect(v:i32)->i32 { v + 10 }
fn check_only() -> i32 { 25 }
fn forgotten() -> i32 { 200 }

pub fn apply(input:i32) -> (i32,i32,i32,i32,i32) {
    // offset participates here, but these names do not.
    let marker = r#"offset 🌱"#; let primary = offset(input);
    let direct = wheel::offset(input+1);
    let indirect_ptr:fn(i32)->i32 = indirect;
    let offset = |v:i32| v*9;
    (primary, direct, archive::offset(input), offset(input), indirect_ptr(input))
}

#[test]
fn example(){
    assert_eq!(apply(3),(14,15,91,27,13));
    assert_eq!(wheel::offset(14),check_only());
}
"##;
const EXPECTED: &str = r##"mod wheel;
mod archive;
use wheel::translate;

fn indirect(v:i32)->i32 { v + 10 }
fn check_only() -> i32 { 25 }
fn forgotten() -> i32 { 200 }

pub fn apply(input:i32) -> (i32,i32,i32,i32,i32) {
    // offset participates here, but these names do not.
    let marker = r#"offset 🌱"#; let primary = translate(input);
    let direct = wheel::translate(input+1);
    let indirect_ptr:fn(i32)->i32 = indirect;
    let offset = |v:i32| v*9;
    (primary, direct, archive::offset(input), offset(input), indirect_ptr(input))
}

#[test]
fn example(){
    assert_eq!(apply(3),(14,15,91,27,13));
    assert_eq!(wheel::translate(14),check_only());
}
"##;
const WHEEL: &str = "pub(crate) fn offset(input:i32)->i32 {\r\n    input + 11\r\n}\r\n\r\nfn unreachable_wheel()->i32 { 12 }\r\n";
const ARCHIVE: &str = "pub(crate) fn offset(input:i32)->i32 { input + 88 }\nfn indirect(input:i32)->i32 { input + 32 }\n";

fn document(src: &str) -> Document {
    Document::from_str_with_config(src, &EditorConfig::default())
}

fn contents(files: &RustDocuments, name: &str) -> String {
    files[name].buffer().to_text()
}

fn harness(root: &Path, name: &str, files: &RustDocuments, pass: bool) {
    let dir = root.join(name);
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("src")).unwrap();
    for (name, doc) in files {
        fs::write(dir.join(name), doc.buffer().to_text()).unwrap();
    }
    let exe = dir.join(format!("check{}", env::consts::EXE_SUFFIX));
    let out = Command::new("rustup")
        .current_dir(&dir)
        .args([
            "run",
            "stable",
            "rustc",
            "--edition=2024",
            "--test",
            "src/lib.rs",
            "-o",
        ])
        .arg(&exe)
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(&exe)
        .current_dir(&dir)
        .arg("--test-threads=1")
        .output()
        .unwrap();
    let output = String::from_utf8(run.stdout).unwrap();
    println!("harness {name}\n{output}");
    assert_eq!(run.status.success(), pass);
    if pass {
        assert!(output.contains("1 passed; 0 failed; 0 ignored"));
    } else {
        assert!(
            output.contains("0 passed; 1 failed; 0 ignored")
                && output.contains("(0, 15, 91, 27, 13)")
        );
    }
}

fn main() -> Result<(), String> {
    let scratch = env::var_os("FORGE_SCRATCH_DIR").ok_or("set FORGE_SCRATCH_DIR")?;
    let root = Path::new(&scratch).join(format!("semantics-{}", std::process::id()));
    fs::create_dir(&root).map_err(|e| e.to_string())?;
    for tool in ["rust-analyzer", "rustc"] {
        let out = Command::new("rustup")
            .args(["run", "stable", tool, "--version"])
            .env("RUSTUP_AUTO_INSTALL", "0")
            .output()
            .map_err(|e| e.to_string())?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        println!("{}", String::from_utf8_lossy(&out.stdout));
    }
    let files = RustDocuments::from([
        ("src/lib.rs".into(), document(LIB)),
        ("src/wheel.rs".into(), document(WHEEL)),
        ("src/archive.rs".into(), document(ARCHIVE)),
    ]);
    harness(&root, "before", &files, true);
    let project = RustLibrary::trusted(&files, &root, "stable");
    let dead = project.dead_functions()?;
    let names: Vec<_> = dead
        .iter()
        .map(|s| {
            (
                s.file.clone(),
                contents(&files, &s.file)[s.start..s.end].to_owned(),
            )
        })
        .collect();
    println!("dead {names:?}");
    assert_eq!(
        names,
        [
            ("src/archive.rs".into(), "indirect".into()),
            ("src/lib.rs".into(), "forgotten".into()),
            ("src/wheel.rs".into(), "unreachable_wheel".into())
        ]
    );
    let symbol = project.resolve("src/lib.rs", 297)?;
    let expected = std::collections::BTreeSet::from([
        RustSite {
            file: "src/lib.rs".into(),
            start: 35,
            end: 41,
        },
        RustSite {
            file: "src/lib.rs".into(),
            start: 297,
            end: 303,
        },
        RustSite {
            file: "src/lib.rs".into(),
            start: 336,
            end: 342,
        },
        RustSite {
            file: "src/lib.rs".into(),
            start: 601,
            end: 607,
        },
        RustSite {
            file: "src/wheel.rs".into(),
            start: 14,
            end: 20,
        },
    ]);
    assert_eq!(symbol.sites, expected);
    assert_eq!(
        (symbol.definition.file.as_str(), symbol.definition.start),
        ("src/wheel.rs", 14)
    );
    println!("resolved {symbol:?}");
    let mut changed = files.clone();
    changed.insert(
        "src/archive.rs".into(),
        document(&ARCHIVE.replace("88", "89")),
    );
    let stale = project.plan_rename("src/wheel.rs", 14, "translate")?;
    assert!(
        stale
            .apply(&mut changed)
            .unwrap_err()
            .contains("project changed")
    );
    assert_eq!(contents(&changed, "src/lib.rs"), LIB);
    assert_eq!(contents(&changed, "src/wheel.rs"), WHEEL);
    assert_eq!(
        contents(&changed, "src/archive.rs"),
        ARCHIVE.replace("88", "89")
    );
    assert!(
        changed
            .values()
            .all(|doc| doc.revision() == 0 && doc.undo_depth() == 0)
    );
    let plan = project.plan_rename("src/lib.rs", 336, "translate")?;
    assert_eq!(plan.symbol.sites, expected);
    let mut result = files.clone();
    plan.apply(&mut result)?;
    assert_eq!(contents(&result, "src/lib.rs"), EXPECTED);
    assert_eq!(
        contents(&result, "src/wheel.rs"),
        WHEEL.replace("offset", "translate")
    );
    assert_eq!(contents(&result, "src/archive.rs"), ARCHIVE);
    assert_eq!(result["src/archive.rs"].revision(), 0);
    harness(&root, "after", &result, true);
    for file in ["src/lib.rs", "src/wheel.rs"] {
        assert_eq!(result[file].undo_depth(), 1);
        result.get_mut(file).unwrap().undo().unwrap();
        assert_eq!(contents(&result, file), contents(&files, file));
    }
    let mut capture = files.clone();
    let insert = |s: &str| {
        s.replace(
            "let marker",
            "let translate = |arg:i32| arg - 3;\n    let marker",
        )
    };
    capture.insert("src/lib.rs".into(), document(&insert(LIB)));
    harness(&root, "capture", &capture, true);
    assert!(
        RustLibrary::trusted(&capture, &root, "stable")
            .plan_rename("src/wheel.rs", 14, "translate")
            .unwrap_err()
            .contains("already present")
    );
    capture.insert("src/lib.rs".into(), document(&insert(EXPECTED)));
    capture.insert(
        "src/wheel.rs".into(),
        document(&WHEEL.replace("offset", "translate")),
    );
    harness(&root, "mutant", &capture, false);
    let mut broken = files.clone();
    broken.insert(
        "src/lib.rs".into(),
        document(&format!("{LIB}\nfn broken()->u32{{missing()}}")),
    );
    let err = RustLibrary::trusted(&broken, &root, "stable")
        .dead_functions()
        .unwrap_err();
    assert!(err.contains("rustc lib failed"), "{err}");
    println!(
        "semantic checks passed: 5 exact sites, 3 dead, 3 positive harnesses, stale and capture rejected, nonbuilding rejected, compiling mutant failed its behavior test"
    );
    Ok(())
}
