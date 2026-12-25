//! Builds the wrapper around the Animation Compression Library.

fn main() {
    println!("cargo::rerun-if-changed=src/pack.cpp");
    println!("cargo::rerun-if-changed=vendor");
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file("src/pack.cpp")
        .include("vendor/acl/includes")
        .include("vendor/rtm/includes")
        // Templates that are as slow as interpreted code otherwise, also while Forge is developed.
        .opt_level(2)
        .define("NDEBUG", None)
        .warnings(false)
        .compile("clip_pack");
}
