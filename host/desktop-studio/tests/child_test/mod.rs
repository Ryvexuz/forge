//! The name libtest gives a test, for a test that runs one of its own in a child.

/// `test`, a name inside one test file, as `--exact` must be given it. `module`
/// is `module_path!()` from anywhere in that file: the group, the file, then any
/// modules inside it.
pub fn exact(module: &str, test: &str) -> String {
    let file = module
        .split("::")
        .nth(1)
        .expect("a test file is a module of its group");
    format!("{file}::{test}")
}
