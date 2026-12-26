//! Builds Luau's type checker and the wrapper around it.

use std::path::{Path, PathBuf};

/// The parts of Luau that the type checker needs, with the folders they include from.
const PARTS: [&str; 7] = [
    "Common", "Ast", "Bytecode", "Compiler", "VM", "Config", "Analysis",
];

fn main() {
    println!("cargo::rerun-if-changed=src/shim.cpp");
    println!("cargo::rerun-if-changed=src/isolate.h");
    println!("cargo::rerun-if-changed=vendor");
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let luau = here.join("vendor/luau");

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        // Slow to use otherwise, also while Forge is developed.
        .opt_level(2)
        // Nobody steps through Luau, and it would be 440 MB.
        .debug(false)
        .define("NDEBUG", None)
        .define("_CRT_SECURE_NO_WARNINGS", None)
        .warnings(false);
    // Every file sees this first, so that nothing here has the name of something in the copy of Luau
    // that runs the scripts.
    let isolate = here.join("src/isolate.h");
    let isolate = isolate.to_str().expect("a path in UTF-8");
    match build.get_compiler().is_like_msvc() {
        true => build.flag(format!("/FI{isolate}")),
        false => build.flag("-include").flag(isolate),
    };
    for part in PARTS {
        let part = luau.join(part);
        build.include(part.join("include"));
        for file in sources(&part.join("src")) {
            build.file(file);
        }
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    let flags = analysis_flags(&luau.join("Analysis/src"));
    std::fs::write(out.join("analysis_flags.inc"), flags).expect("the build folder is writable");
    build
        .include(out)
        .file("src/shim.cpp")
        .compile("script_check");
}

/// The names of the switches that the type checker itself has, each as a C text with a comma.
fn analysis_flags(folder: &Path) -> String {
    let mut flags = String::new();
    for file in sources(folder) {
        let text = std::fs::read_to_string(file).expect("a readable source file");
        for line in text.lines() {
            let rest = line.strip_prefix("LUAU_FASTFLAGVARIABLE(");
            let name = rest.and_then(|rest| rest.split_once(')'));
            if let Some((name, _)) = name.filter(|(name, _)| !name.starts_with("Debug")) {
                flags += &format!("\"{name}\",\n");
            }
        }
    }
    flags
}

/// The C++ files of a folder, always in the same order.
fn sources(folder: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder)
        .expect("the folder is in the repository")
        .map(|entry| entry.expect("a readable entry").path())
        .filter(|path| path.extension().is_some_and(|end| end == "cpp"))
        .collect();
    files.sort();
    files
}
