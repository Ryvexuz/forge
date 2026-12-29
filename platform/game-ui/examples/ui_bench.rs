//! What a frame of the screens of a game costs the processor:
//! `cargo run --release -p game-ui --example ui_bench -- [--frames 300] [CASE…]`
//!
//! The checksum of all that is drawn tells whether two versions show the same.

use std::error::Error;
use std::hash::{DefaultHasher, Hasher as _};
use std::time::Instant;

use game_ui::{Kind, Node, Options, Prop, ScreenDef, Size, Ui};

/// Whether something is shown anew in every frame, and how many cells a bag has.
const CASES: [(&str, bool, usize); 5] = [
    ("display", false, 0),
    ("display-counts", true, 0),
    ("bag", false, 240),
    ("bag-counts", true, 240),
    ("bag-and-display", true, 0),
];
const SIZE: [f32; 2] = [1920.0, 1080.0];

fn display(points: usize) -> Result<Node, Box<dyn Error>> {
    let text = include_str!("screens/display.bsui");
    let text = text.replace("Find the key", &format!("{points} times: find the key"));
    Ok(ScreenDef::from_json(&text)?.node()?)
}

fn bag(cells: usize, points: usize) -> Node {
    let cell = |n: usize| {
        let count = if n == 0 { points } else { n * 7 % 100 };
        Node::new(Kind::Column)
            .with([Prop::Padding([6.0; 4]), Prop::Width(Size::Units(90.0))])
            .holding([
                Node::text(format!("Thing {n}")).with([Prop::TextSize(14.0)]),
                Node::text(count.to_string()),
            ])
    };
    Node::new(Kind::Grid(20)).holding((0..cells).map(cell))
}

fn main() -> Result<(), Box<dyn Error>> {
    let (mut frames, mut only) = (300, Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--frames" => frames = args.next().ok_or("--frames needs a number")?.parse()?,
            name => only.push(name.to_owned()),
        }
    }
    for (name, changes, cells) in CASES {
        if !only.is_empty() && !only.iter().any(|only| only == name) {
            continue;
        }
        let both = name == "bag-and-display";
        let mut ui = Ui::default();
        let show = |ui: &mut Ui, points: usize| -> Result<Node, Box<dyn Error>> {
            if both && points == 0 {
                ui.show("bag", bag(240, 0), Options::default());
            }
            match cells {
                0 => display(points),
                cells => Ok(bag(cells, points)),
            }
        };
        let first = show(&mut ui, 0)?;
        ui.show("it", first, Options::default());
        for _ in 0..60 {
            ui.frame(1.0 / 60.0, SIZE);
            ui.paint();
        }
        let mut times = Vec::new();
        let (mut sum, mut quads) = (DefaultHasher::new(), 0);
        for points in 1..=frames {
            let new = changes.then(|| show(&mut ui, points)).transpose()?;
            let begin = Instant::now();
            if let Some(new) = new {
                ui.show("it", new, Options::default());
            }
            ui.frame(1.0 / 60.0, SIZE);
            let paint = ui.paint();
            times.push(begin.elapsed().as_secs_f64() * 1e3);
            quads = paint.quads.len();
            if points % 10 == 0 {
                sum.write(format!("{paint:?}").as_bytes());
            }
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{name:>16}: median {:.4} ms, 99% {:.4} ms, {quads} quads, checksum {:016x}",
            times[frames / 2],
            times[frames * 99 / 100],
            sum.finish()
        );
    }
    Ok(())
}
