//! Builds Jolt and the C interface to it.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=src/shim.cpp");
    println!("cargo::rerun-if-changed=vendor");
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let jolt = here.join("vendor/jolt");
    let target = |name: &str| std::env::var(format!("CARGO_CFG_TARGET_{name}")).unwrap_or_default();

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        // Far too slow to use otherwise, also while Forge is developed.
        .opt_level(3)
        .debug(false)
        .define("NDEBUG", None)
        .warnings(false)
        .include(&jolt);
    // Positions in double precision, which worlds of many kilometres need. The interface is in
    // single precision either way.
    if std::env::var_os("CARGO_FEATURE_SINGLE_PRECISION").is_none() {
        build.define("JPH_DOUBLE_PRECISION", None);
    }
    let msvc = build.get_compiler().is_like_msvc();
    if msvc {
        build.flag("/GR-").define("_CRT_SECURE_NO_WARNINGS", None);
    } else {
        build.flag("-fno-rtti").flag("-fno-exceptions");
        // A note about code that all gets the same flags.
        build.flag_if_supported("-Wno-psabi");
    }
    // As far as any x86-64 processor of the last fifteen years goes, and no further: the rest of
    // Forge is built for no more either.
    if target("ARCH") == "x86_64" {
        build
            .define("JPH_USE_SSE4_1", None)
            .define("JPH_USE_SSE4_2", None);
        if !msvc {
            build.flag("-msse4.2").flag("-mpopcnt");
        }
        if std::env::var_os("CARGO_FEATURE_AVX2").is_some() {
            build
                .define("JPH_USE_AVX", None)
                .define("JPH_USE_AVX2", None)
                .define("JPH_USE_LZCNT", None)
                .define("JPH_USE_TZCNT", None)
                .define("JPH_USE_F16C", None)
                .define("JPH_USE_FMADD", None);
            if msvc {
                build.flag("/arch:AVX2");
            } else {
                for flag in ["-mavx2", "-mbmi", "-mlzcnt", "-mf16c", "-mfma"] {
                    build.flag(flag);
                }
            }
        }
    }
    if std::env::var_os("CARGO_FEATURE_CROSS_PLATFORM_DETERMINISM").is_some() {
        build.define("JPH_CROSS_PLATFORM_DETERMINISTIC", None);
        match msvc {
            true => build.flag("/fp:precise"),
            false => build.flag("-ffp-contract=off"),
        };
    }
    for file in sources(&jolt.join("Jolt")) {
        build.file(file);
    }
    build.file("src/shim.cpp").compile("jolt_bridge");
}

/// The C++ files of a folder and those in it, always in the same order.
fn sources(folder: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(folder)
        .expect("the folder is in the repository")
        .map(|entry| entry.expect("a readable entry").path())
        .collect();
    entries.sort();
    let mut files = Vec::new();
    for entry in entries {
        if entry.is_dir() {
            files.extend(sources(&entry));
        } else if entry.extension().is_some_and(|end| end == "cpp") {
            files.push(entry);
        }
    }
    files
}
