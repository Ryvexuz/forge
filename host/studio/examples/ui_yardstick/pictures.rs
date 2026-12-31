//! Pictures of every screen, to compare one toolkit with another.
//!
//! Each screen is opened in the level editor, as in the application, and drawn without a graphics
//! card. Beside each picture lies what a screen reader hears of it.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use studio::Studio;
use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::software::Image;
use studio_ui::{Color32, Key, Theme, Ui};

use crate::screens::{game, large_bank, large_graph, studio_rests, studio_with, tone};

const SIZE: [f32; 2] = [1440.0, 900.0];

/// The example game and one file of each kind that it lacks.
fn project(folder: &Path) -> std::path::PathBuf {
    let root = game(folder, "pictures");
    let write = |path: &str, data: &[u8]| {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("in a folder")).expect("a folder");
        fs::write(full, data).expect("written");
    };
    write("sounds/low.wav", &tone(200.0));
    write("sounds/high.wav", &tone(2000.0));
    write("sounds/large.bsbank", large_bank().as_bytes());
    let graph = large_graph().to_json().expect("a graph");
    write("models/large.bsanim", graph.as_bytes());
    for folder in ["minds", "menus", "decals", "effects", "films"] {
        fs::create_dir_all(root.join(folder)).expect("a folder");
    }
    mind_screen::create(&root, "minds/guard.bsmind").expect("a mind");
    let (menu, _) = game_ui::READY_MADE[0];
    menu_screen::create_ready(&root, "menus/first.bsui", menu).expect("a menu");
    decal_screen::create(&root, "decals/hole.bsdecal").expect("a decal");
    effect_screen::create(&root, "effects/smoke.bsfx").expect("an effect");
    let film = crate::screens::cutscene(12, 1200)
        .to_json()
        .expect("a film");
    write("films/first.bsseq", film.as_bytes());
    root
}

const FILES: [(&str, &str); 11] = [
    ("script", "scripts/rules.luau"),
    ("graph", "models/large.bsanim"),
    ("sound", "sounds/large.bsbank"),
    ("sequence", "films/first.bsseq"),
    ("material", "materials/door.bsmat"),
    ("mind", "minds/guard.bsmind"),
    ("menu", "menus/first.bsui"),
    ("decal", "decals/hole.bsdecal"),
    ("effect", "effects/smoke.bsfx"),
    ("words", "words/en.bswords"),
    ("controls", "levels/input.toml"),
];

fn rest(h: &mut Harness<Studio>) {
    let end = Instant::now() + Duration::from_secs(60);
    while !studio_rests(&h.state) {
        assert!(Instant::now() < end, "never at rest");
        h.frame();
        std::thread::sleep(Duration::from_millis(5));
    }
    // Checkers and previews work beside the window and tell nobody when they are done.
    for _ in 0..40 {
        h.frame();
        std::thread::sleep(Duration::from_millis(5));
    }
    h.settle();
}

pub fn make(folder: &Path, to: &Path) {
    fs::create_dir_all(to).expect("a folder for the pictures");
    let root = project(folder);
    let keep = |h: &Harness<Studio>, name: &str| {
        let name = format!("{name}-{}", h.theme().name().to_lowercase());
        write(&to.join(format!("{name}.png")), h.image());
        fs::write(to.join(format!("{name}.txt")), h.tree_text()).expect("written");
        println!("{name}");
    };
    for theme in Theme::ALL {
        let show = |ui: &mut Ui, studio: &mut Studio| studio.show(ui, None);
        let window = |level: Option<&Path>, scale: f32| {
            let size = SIZE.map(|side| side / scale);
            let mut h = Harness::with(size, scale, theme, studio_with(level), show);
            if level.is_some() {
                rest(&mut h);
            }
            h
        };
        keep(&window(None, 1.0), "start");
        let level = root.join("levels/gate.bslevel");
        let mut h = window(Some(&level), 1.0);
        keep(&h, "level");
        h.click(Role::TreeItem, "Camera");
        h.settle();
        keep(&h, "level-chosen");
        h.click(Role::MenuItem, "View");
        keep(&h, "level-menu");
        h.key(Key::Escape);
        h.settle();
        for (name, file) in FILES {
            h.state.level_mut().expect("open").open_file(file);
            rest(&mut h);
            keep(&h, name);
        }
        // Broken scales are where edges and letters go wrong.
        let mut h = window(Some(&level), 1.25);
        h.state
            .level_mut()
            .expect("open")
            .open_file("scripts/rules.luau");
        rest(&mut h);
        keep(&h, "script-125");
        let mut h = window(Some(&level), 1.5);
        h.state
            .level_mut()
            .expect("open")
            .open_file("sounds/large.bsbank");
        rest(&mut h);
        keep(&h, "sound-150");
    }
}

/// As small as it gets, for these go into the repository.
fn write(path: &Path, image: &Image) {
    let file = std::io::BufWriter::new(fs::File::create(path).expect("a picture"));
    let mut encoder = png::Encoder::new(file, image.width as u32, image.height as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Best);
    encoder.set_adaptive_filter(png::AdaptiveFilterType::Adaptive);
    let colors = image.pixels.iter();
    let bytes: Vec<u8> = colors.flat_map(|c| [c.r(), c.g(), c.b()]).collect();
    let mut writer = encoder.write_header().expect("written");
    writer.write_image_data(&bytes).expect("written");
    writer.finish().expect("written");
}

fn read(path: &Path) -> Image {
    let file = std::io::BufReader::new(fs::File::open(path).expect("the picture"));
    let mut reader = png::Decoder::new(file).read_info().expect("a PNG file");
    let mut bytes = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut bytes).expect("a whole picture");
    assert_eq!(info.color_type, png::ColorType::Rgb, "{}", path.display());
    let colors = bytes[..info.buffer_size()].as_chunks::<3>().0;
    Image {
        width: info.width as usize,
        height: info.height as usize,
        pixels: colors
            .iter()
            .map(|&[r, g, b]| Color32::from_rgb(r, g, b))
            .collect(),
    }
}

/// For each picture: how many of 1,000 pixels differ at all and clearly, by how much at most, and
/// whether a screen reader hears the same. `beside` gets pictures of the differences.
pub fn compare(from: &Path, to: &Path, beside: Option<&Path>) {
    if let Some(beside) = beside {
        fs::create_dir_all(beside).expect("a folder for the differences");
    }
    println!(
        "{:<22} {:>9} {:>9} {:>6} {:>7}   heard",
        "", "at all", "clearly", "most", "mean"
    );
    let mut names: Vec<_> = fs::read_dir(from)
        .expect("the first folder")
        .map(|entry| entry.expect("readable").path())
        .filter(|path| path.extension().is_some_and(|ending| ending == "png"))
        .collect();
    names.sort();
    for path in names {
        let name = path.file_name().expect("a file");
        let stem = path
            .file_stem()
            .expect("a name")
            .to_string_lossy()
            .into_owned();
        if !to.join(name).is_file() {
            println!("{stem:<22} is missing");
            continue;
        }
        let (a, b) = (read(&path), read(&to.join(name)));
        assert_eq!([a.width, a.height], [b.width, b.height], "{stem}");
        let by = |(a, b): (&Color32, &Color32)| {
            let (a, b) = (a.to_array(), b.to_array());
            a.iter()
                .zip(b)
                .map(|(a, b)| a.abs_diff(b))
                .max()
                .unwrap_or(0)
        };
        let all: Vec<u8> = a.pixels.iter().zip(&b.pixels).map(by).collect();
        let share = |over: u8| {
            all.iter().filter(|&&it| it > over).count() as f64 / all.len() as f64 * 1000.0
        };
        let mean = all.iter().map(|&it| f64::from(it)).sum::<f64>() / all.len() as f64;
        let heard = |folder: &Path| fs::read_to_string(folder.join(format!("{stem}.txt")));
        let heard = match (heard(from), heard(to)) {
            (Ok(a), Ok(b)) if a == b => "the same",
            _ => "OTHERS",
        };
        println!(
            "{stem:<22} {:>9.2} {:>9.2} {:>6} {mean:>7.3}   {heard}",
            share(0),
            share(32),
            all.iter().max().unwrap_or(&0),
        );
        if let Some(beside) = beside {
            let pixels = all
                .iter()
                .map(|&it| Color32::from_gray(it.saturating_mul(4)));
            let shown = Image {
                pixels: pixels.collect(),
                ..a
            };
            let png = shown.encode_png().expect("a picture");
            fs::write(beside.join(name), png).expect("written");
        }
    }
}
