//! Draws the level editor without a window and writes pictures of it.
//!
//! ```text
//! cargo run -p level-screen --example screen_pictures -- <level> <folder>
//! ```

use std::path::PathBuf;
use std::time::Duration;

use game_editor::session::Session;
use level_screen::LevelScreen;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Theme};

fn main() {
    let mut arguments = std::env::args().skip(1).map(PathBuf::from);
    let (Some(level), Some(folder)) = (arguments.next(), arguments.next()) else {
        eprintln!("give a level file and a folder for the pictures");
        std::process::exit(2);
    };
    std::fs::create_dir_all(&folder).expect("the folder can be made");
    for theme in Theme::ALL {
        for scale in [1.0, 2.0] {
            let session = Session::open(&level).expect("a level");
            let screen = LevelScreen::new(session);
            let mut h = Harness::with([1440.0, 860.0], scale, theme, screen, |ui, screen| {
                screen.show(ui, None);
            });
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(10));
                h.frame();
            }
            let save = |h: &Harness<LevelScreen>, what: &str| {
                let percent = scale * 100.0;
                let name = format!("{what}_{}_{percent:.0}.png", theme.name().to_lowercase());
                let png = h.image().encode_png().expect("a picture");
                std::fs::write(folder.join(&name), png).expect("the picture can be written");
                println!("{name}");
            };
            save(&h, "level");
            let ids = h.state.session().editor.level().entities.keys();
            let first = ids.copied().take(1).collect::<Vec<_>>();
            h.state.session_mut().editor.select(first);
            h.settle();
            save(&h, "object");
            h.key_with(Modifiers::NONE, Key::B);
            save(&h, "ground");
        }
    }
}
