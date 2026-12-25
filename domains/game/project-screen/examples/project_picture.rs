//! Keeps what the screen looks like: `project_picture <project folder> <file in it> <picture.png>`.
//!
//! The file is selected, and the picture is taken when all previews are made. For looking at a
//! project without opening a window, and for trying out very large files.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use project_screen::ProjectScreen;
use studio_ui::harness::Harness;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut next = |what: &str| args.next().unwrap_or_else(|| panic!("name {what}"));
    let root = PathBuf::from(next("a project folder"));
    let file = next("a file in it");
    let picture = next("the picture to write");

    let mut h = Harness::new([1280.0, 720.0], ProjectScreen::default(), |ui, files| {
        files.update(ui.ctx());
        let _ = files.show(ui);
    });
    let ctx = h.ctx.clone();
    h.state.rescan(&ctx, &root);
    match gpu::shared_context() {
        Ok(card) => h.state.set_card(&card),
        Err(error) => println!("models have no pictures: {error}"),
    }
    let start = Instant::now();
    let mut wait =
        |h: &mut Harness<ProjectScreen>, what: &str, busy: fn(&ProjectScreen) -> bool| {
            loop {
                // A few frames, so that the screen has asked for what it needs.
                h.settle();
                if !busy(&h.state) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            println!("{what} after {:.2} s", start.elapsed().as_secs_f64());
        };
    wait(&mut h, "all files are there", ProjectScreen::scanning);
    h.state.reveal(&file);
    std::thread::sleep(Duration::from_millis(100));
    wait(&mut h, "all pictures are there", ProjectScreen::drawing);
    let image = h.image().encode_png().expect("a picture");
    std::fs::write(picture, image).expect("the picture is written");
}
