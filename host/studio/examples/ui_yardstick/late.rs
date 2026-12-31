//! How long a person waits: from an event to the picture that answers it, and from the start of the
//! program to its first pictures.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use studio::Studio;
use studio_ui::accesskit::Role;
use studio_ui::egui::{Event, MouseWheelUnit};
use studio_ui::harness::Harness;
use studio_ui::{Pos2, Rect, vec2};

use crate::screens::{game, studio_rests, studio_with};
use crate::window::{Window, wheel};

type Screen = Harness<Studio>;

/// The first and the last frame whose picture differs from the one before, counted from the frame
/// that gets the event, which is 1. Nothing that blinks may be in `area`.
fn answer(h: &mut Screen, area: Rect, act: impl FnOnce(&mut Screen)) -> [usize; 2] {
    const LOOK: usize = 40;
    let seen = |h: &Screen| {
        let area = area.intersect(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)));
        let (at, size) = (area.min, area.size());
        h.image().crop(
            at.x as usize,
            at.y as usize,
            size.x as usize,
            size.y as usize,
        )
    };
    let mut before = seen(h);
    act(h);
    let mut found = [0, 0];
    for frame in 1..=LOOK {
        if frame > 1 {
            h.frame();
        }
        let now = seen(h);
        if now.pixels != before.pixels {
            if found[0] == 0 {
                found[0] = frame;
            }
            found[1] = frame;
        }
        before = now;
    }
    h.settle();
    found
}

fn say(what: &str, [first, last]: [usize; 2]) {
    assert!(first > 0, "{what}: nothing changed");
    println!("{what:<30} {first:>5} {last:>5}");
}

pub fn measure(folder: &Path) {
    let root = game(folder, "late");
    let studio = studio_with(Some(&root.join("levels/gate.bslevel")));
    let show = |ui: &mut studio_ui::Ui, studio: &mut Studio| studio.show(ui, None);
    let mut h = Harness::new([1280.0, 800.0], studio, show);
    while !studio_rests(&h.state) {
        h.frame();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    h.settle();
    println!("frames from the event to the picture");
    println!("{:<30} {:>5} {:>5}", "", "first", "last");

    let menu = h.find(Role::MenuItem, "Edit").rect;
    say(
        "pointer on a menu",
        answer(&mut h, menu, |h| h.move_to(menu.center())),
    );
    let everything = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
    h.press();
    say(
        "the menu opens",
        answer(&mut h, everything, Harness::release),
    );
    h.key(studio_ui::Key::Escape);

    let tree = h.find(Role::Tree, "Objects").rect;
    let row = h.find(Role::TreeItem, "Camera").rect;
    say(
        "pointer on a row",
        answer(&mut h, row, |h| h.move_to(row.center())),
    );
    say("press on a row", answer(&mut h, row, Harness::press));
    h.release();
    h.settle();
    let other = h.find(Role::TreeItem, "Player").rect;
    h.move_to(other.center());
    h.settle();
    let inspector = Rect::from_min_max(
        studio_ui::pos2(960.0, 100.0),
        studio_ui::pos2(1280.0, 780.0),
    );
    say(
        "its properties show",
        answer(&mut h, inspector, Harness::press),
    );
    h.release();
    h.settle();
    let files = h.find(Role::ListBox, "Project files").rect;
    h.move_to(files.center());
    h.settle();
    let step = answer(&mut h, files, |h| {
        h.event(wheel(-2.0, studio_ui::Modifiers::NONE).remove(0));
        h.frame();
    });
    say("a step of the wheel", step);
    let fine = answer(&mut h, files, |h| {
        h.event(Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0.0, 12.0),
            phase: studio_ui::egui::TouchPhase::Move,
            source: studio_ui::egui::MouseWheelSource::Trackpad,
            modifiers: studio_ui::Modifiers::NONE,
        });
        h.frame();
    });
    say("12 points on a touchpad", fine);
    let edge = studio_ui::pos2(tree.right() + 3.0, tree.center().y);
    h.move_to(edge);
    h.press();
    h.move_to(edge + vec2(8.0, 0.0));
    let moved = answer(&mut h, tree, |h| h.move_to(edge + vec2(40.0, 0.0)));
    say("an edge is dragged", moved);
    h.release();
    h.settle();

    let path = "scripts/rules.luau";
    h.state.level_mut().expect("open").open_file(path);
    h.settle();
    let text = h.find(Role::MultilineTextInput, path).rect;
    // An empty line, so that the letter comes to a place without a caret.
    h.click_at(studio_ui::pos2(text.left() + 300.0, text.top() + 30.0));
    h.key(studio_ui::Key::End);
    h.key(studio_ui::Key::Enter);
    h.type_text("a");
    let letter = |h: &mut Screen| {
        h.event(Event::Text("b".to_owned()));
        h.frame();
    };
    say("a letter in a script", answer(&mut h, text, letter));
}

/// From the start of the process. The picture is drawn with the graphics card, and it counts when
/// the card is done.
pub fn start(folder: &Path, begun: Instant) {
    let since = |what: &str| {
        println!(
            "{what:<34} {:>7.0} ms",
            begun.elapsed().as_secs_f64() * 1000.0
        );
    };
    let root = game(folder, "start");
    since("the project is copied");
    let ms = |since: Instant| since.elapsed().as_secs_f64() * 1000.0;
    let ready = Instant::now();
    // The window takes the same one. Most of this is the driver.
    let _card = studio_ui::gpu_output::gpu::shared_context().expect("a graphics card");
    println!("{:<34} {:>7.1} ms", "graphics card", ms(ready));
    let fonts = Instant::now();
    let studio = Rc::new(RefCell::new(studio_with(None)));
    let shown = studio.clone();
    let mut window = Window::new(true, move |ui| shown.borrow_mut().show(ui, None));
    println!("{:<34} {:>7.1} ms", "fonts, theme and pipelines", ms(fonts));
    let first = Instant::now();
    window.frame(Vec::new());
    println!(
        "{:<34} {:>7.1} ms",
        "first picture of the start page",
        ms(first)
    );
    let second = Instant::now();
    window.frame(Vec::new());
    println!("{:<34} {:>7.1} ms", "second picture", ms(second));
    window.frames(20);
    let open = Instant::now();
    studio.borrow_mut().open(&root.join("levels/gate.bslevel"));
    println!("{:<34} {:>7.1} ms", "opening the level", ms(open));
    let shows = Instant::now();
    window.frame(Vec::new());
    println!("{:<34} {:>7.1} ms", "first picture of the level", ms(shows));
    println!("{:<34} {:>7.1} ms", "from nothing to there", ms(ready));
}
