//! A project of 100,000 files. The folder is on the disk with the build, because files in memory
//! would say little.

use std::time::Instant;

use studio_ui::accesskit::Role;
use studio_ui::{Key, Modifiers, vec2};

mod common;
#[path = "common/large.rs"]
mod large;

use common::*;

/// The middle one of many frames, in milliseconds.
fn frames(h: &mut Screen, mut each: impl FnMut(&mut Screen, usize)) -> f64 {
    let mut times: Vec<f64> = (0..121)
        .map(|i| {
            each(h, i);
            let start = Instant::now();
            h.frame();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    times.sort_by(f64::total_cmp);
    times[60]
}

/// At rest, while scrolling, and as a list.
fn measure(count: usize) -> [f64; 3] {
    let folder = Folder::empty(&format!("large-{count}"));
    large::write(&folder.0, count);
    let start = Instant::now();
    let mut h = open(&folder);
    println!(
        "{count} files are there after {:.0} ms",
        start.elapsed().as_secs_f64() * 1e3
    );
    // Everything in one list.
    search(&mut h, "_");
    assert!(h.tree_text().contains("files"));
    until(&mut h, "pictures", |h| !h.state.files.drawing());
    let rest = frames(&mut h, |_, _| ());
    let middle = h.find(Role::ListBox, "Project files").rect.center();
    h.move_to(middle);
    let scroll = frames(&mut h, |h, i| {
        h.wheel(vec2(0.0, if i % 40 < 30 { -3.0 } else { 3.0 }))
    });
    h.click(Role::Button, "List");
    let list = frames(&mut h, |h, _| h.wheel(vec2(0.0, -3.0)));

    if count == 100_000 {
        // All of them at once, which is the most a person can select.
        h.click_at(middle);
        h.key_with(Modifiers::CTRL, Key::A);
        let label = h.tree_text();
        assert!(label.contains("100000 selected") || label.contains("100,000 selected"));
        let selected = frames(&mut h, |_, _| ());
        println!("all selected: {selected:.2} ms");
        assert!(selected < 100.0, "{selected} ms with everything selected");
    }
    [rest, scroll, list]
}

/// Whatever the computer is doing otherwise, 100,000 files take no longer to show than a few.
/// The time itself is measured by the example `project_bench`.
#[test]
fn a_hundred_thousand_files_show_as_fast_as_a_thousand() {
    let few = measure(1_000);
    let many = measure(100_000);
    println!("1,000 files: {few:.2?} ms; 100,000 files: {many:.2?} ms");
    for (few, many) in few.into_iter().zip(many) {
        assert!(many < few * 2.0 + 1.0, "{many} ms instead of {few} ms");
    }
}
