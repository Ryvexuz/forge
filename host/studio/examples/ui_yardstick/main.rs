//! Judges the interface from outside: Studio's own screens, driven by the same input every time.
//!
//! ```text
//! cargo build --release -p studio --example ui_yardstick
//! ui_yardstick time FOLDER [screen [part of a case]]   processor time, allocations, memory
//! ui_yardstick card FOLDER [screen [part of a case]]   the same, and drawn with the graphics card
//! ui_yardstick late FOLDER                             frames from an event to the picture
//! ui_yardstick start FOLDER                            from the start to the first pictures
//! ui_yardstick ink FOLDER                              text and lines against a very fine picture
//! ui_yardstick pictures FOLDER TO                      every screen, light and dark
//! ui_yardstick compare FROM TO [WHERE]                 two such folders, picture by picture
//! ```
//!
//! FOLDER keeps the made-up projects between runs. The first run writes 100,000 small files there.
//!
//! It uses nothing but `studio_ui` and the screens, so it judges whatever toolkit is under them.
//! The numbers of `time` are for the thread of the window alone. Frames follow each other without a
//! pause, so the processor runs at full speed; what other threads do beside it is not counted.
//! `SIZE=3840x2160 SCALE=2` measures another window. The usual one has 1920 by 1080 pixels at 100%.

use std::path::{Path, PathBuf};

mod ink;
mod late;
mod memory;
mod pictures;
mod screens;
mod window;

const USE: &str = "ui_yardstick time|card|late|start|ink|pictures|compare FOLDER …";

fn main() {
    let begun = std::time::Instant::now();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let word = |at: usize| arguments.get(at).map(String::as_str);
    let (what, folder) = (word(0).expect(USE), Path::new(word(1).expect(USE)));
    match what {
        "time" | "card" => match word(2) {
            Some(screen) => screens::measure(folder, screen, word(3), what == "card"),
            // Each in a process of its own, so that the memory is that of one screen.
            None => {
                for screen in screens::NAMES {
                    let this = std::env::current_exe().expect("this program");
                    let mut again = std::process::Command::new(this);
                    let done = again.arg(what).arg(folder).arg(screen).status();
                    assert!(done.expect("it starts").success(), "{screen} failed");
                }
            }
        },
        "late" => late::measure(folder),
        "start" => late::start(folder, begun),
        "ink" => ink::measure(folder),
        "pictures" => pictures::make(folder, &PathBuf::from(word(2).expect(USE))),
        "compare" => {
            let to = Path::new(word(2).expect(USE));
            pictures::compare(folder, to, word(3).map(Path::new));
        }
        _ => panic!("{USE}"),
    }
}
