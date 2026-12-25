//! Menus and displays of scripts, used like a player uses them, and what they look like.

use std::fs;
use std::path::Path;

use game_runtime::world::{Game, GameOptions, Overlay, Project, Show};
use game_script::{GameHost as _, ScriptValue};
use gpu::scene::SceneCapture;
use live_link::level_document::{Asset, AssetKind};
use window_input::desktop::DesktopEvent;
use window_input::events::{GamepadButton, MouseButton};

use crate::support::{Folder, copy_folder, key, key_and_door, start, step, stick, tap, wait};

/// A game with one script on one entity, and a picture and a font for it.
fn game(name: &str, script: &str) -> (Folder, Game) {
    let folder = Folder::new(name);
    folder.write("ui.luau", script.as_bytes());
    folder.write("gem.png", &gem(16));
    let font = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../platform/text/assets/fonts/Inter-SemiBold.ttf"
    );
    folder.write("title.ttf", &fs::read(font).unwrap());
    let level = folder.level(
        name,
        &[
            ("gem", "gem.png"),
            ("title", "title.ttf"),
            ("ui", "ui.luau"),
        ],
        "entity 1 \"Camera\"\n  position 0 0 10\n  camera fov 60 near 0.1 far 100\n\
         entity 2 \"Thing\"\n  script ui\n",
    );
    let mut game = start(&level);
    game.set_window(1280, 720);
    (folder, game)
}

/// A green gem on nothing.
fn gem(side: u32) -> Vec<u8> {
    let half = side as f32 / 2.0;
    let mut rgba = Vec::new();
    for y in 0..side {
        for x in 0..side {
            let [x, y] = [x, y].map(|v| (v as f32 + 0.5 - half).abs() / half);
            let light = (255.0 * (1.0 - 0.6 * x)) as u8;
            let inside = x + y <= 1.0;
            rgba.extend(if inside {
                [light / 4, light, light / 2, 255]
            } else {
                [0; 4]
            });
        }
    }
    mediaio::png::export_rgba_png_bytes(side, side, &rgba).unwrap()
}

fn saved(game: &Game, key: &str) -> Option<ScriptValue> {
    let thing = game.world().find_by_name("Thing").unwrap();
    game.world().property(thing, key)
}

fn click(game: &mut Game, [x, y]: [f32; 2]) {
    for down in [true, false] {
        game.event(&DesktopEvent::MouseButton {
            button: MouseButton::Left,
            down,
            x: x as i32,
            y: y as i32,
            shift: false,
            t0_us: 0,
        });
    }
}

fn middle(game: &Game, screen: &str, part: &str) -> [f32; 2] {
    let rect = game.world().screen().ui().rect(screen, part);
    let [x, y, width, height] = rect.unwrap_or_else(|| panic!("no {part}"));
    [x + width / 2.0, y + height / 2.0]
}

const MENU: &str = r#"
    function start() entity:set("jumps", 0) end
    local function menu()
        ui.show("menu", ui.column { align = "center", justify = "center", gap = 10,
            ui.button { key = "go", "Go on", on_press = function() entity:set("picked", "go"); ui.close("menu") end },
            ui.slider { key = "volume", value = 0.5, step = 0.1, on_change = function(v) entity:set("volume", v) end },
            ui.toggle { key = "sound", on = true, on_change = function(on) entity:set("sound", on) end },
        }, { modal = true })
        -- The way back works only here.
    end
    function fixed_update()
        if input.pressed("jump") then entity:set("jumps", entity:get("jumps") + 1) end
        if input.pressed("pause") then menu() end
        entity:set("move", input.value("move_x"))
    end
"#;

#[test]
fn a_menu_works_with_mouse_keys_and_gamepad() {
    let (_folder, mut game) = game("menu", MENU);
    let number = |v: f64| Some(ScriptValue::Number(v));
    step(&mut game);
    tap(&mut game, GamepadButton::Start);
    wait(&mut game, 2);
    let open = |game: &Game| game.world().screen().is_open("menu");
    assert!(open(&game));

    // The slider: with the mouse to its end, and back by two steps.
    let ui = game.world().screen().ui();
    let [x, y, width, height] = ui.rect("menu", "volume").unwrap();
    click(&mut game, [x + width - 2.0, y + height / 2.0]);
    step(&mut game);
    assert_eq!(saved(&game, "volume"), number(1.0));
    for _ in 0..2 {
        tap(&mut game, GamepadButton::DPadLeft);
        wait(&mut game, 2);
    }
    assert_eq!(saved(&game, "volume"), number(0.8));
    // The switch below it, by keys.
    for code in [0x28, 0x0D] {
        game.event(&key(code, true));
        step(&mut game);
        game.event(&key(code, false));
        wait(&mut game, 2);
    }
    assert_eq!(saved(&game, "sound"), Some(ScriptValue::Bool(false)));

    // The character stays where it is, and the button that closes the menu is not its jump.
    stick(&mut game, 1.0, 0.0);
    step(&mut game);
    assert_eq!(saved(&game, "move"), number(0.0));
    stick(&mut game, 0.0, 0.0);
    let go = middle(&game, "menu", "go");
    game.event(&key(0x26, true));
    game.event(&key(0x26, false));
    wait(&mut game, 2);
    game.event(&key(0x26, true));
    game.event(&key(0x26, false));
    wait(&mut game, 2);
    game.event(&key(0x20, true));
    wait(&mut game, 5);
    game.event(&key(0x20, false));
    wait(&mut game, 2);
    assert!(!open(&game));
    assert_eq!(saved(&game, "picked"), Some(ScriptValue::Text("go".into())));
    assert_eq!(saved(&game, "jumps"), number(0.0));
    game.event(&key(0x20, true));
    step(&mut game);
    assert_eq!(saved(&game, "jumps"), number(1.0));
    // Where the button was is nothing now.
    click(&mut game, go);
    step(&mut game);
}

#[test]
fn the_way_back_ends_a_menu_and_not_the_game() {
    let script = r#"
        function start()
            ui.show("menu", ui.column { on_back = function() ui.close("menu") end, ui.button "Hm" }, { modal = true })
        end"#;
    let (_folder, mut game) = game("back", script);
    step(&mut game);
    let escape = |game: &mut Game| {
        game.event(&key(0x1B, true));
        step(game);
        game.event(&key(0x1B, false));
        step(game);
    };
    escape(&mut game);
    assert!(!game.world().screen().is_open("menu") && !game.wants_to_quit());
    escape(&mut game);
    assert!(game.wants_to_quit());
}

#[test]
fn a_game_holds_the_mouse_except_for_menus() {
    let script = r#"
        local way = 0
        function start()
            input.hold_mouse(true)
            ui.show("hud", ui.stack { width = "100%", height = "100%", ui.button { "Hm", width = "100%",
                height = "100%", on_press = function() entity:set("pressed", true) end } })
        end
        function fixed_update()
            way += input.value("look_x")
            entity:set("way", way)
            if input.pressed("jump") then
                ui.show("menu", ui.column { on_back = function() ui.close("menu") end, ui.button "Go" }, { modal = true })
            end
            if input.pressed("use") then input.hold_mouse(false) end
        end"#;
    let (_folder, mut game) = game("mouse", script);
    assert!(!game.holds_mouse());
    step(&mut game);
    assert!(game.holds_mouse());
    game.event(&DesktopEvent::MouseMotion { dx: 250.0, dy: 0.0 });
    step(&mut game);
    assert_eq!(saved(&game, "way"), Some(ScriptValue::Number(2.5)));
    // There is no pointer, so a shot does not press what happens to be on the screen.
    click(&mut game, [640.0, 360.0]);
    step(&mut game);
    assert_eq!(saved(&game, "pressed"), None);

    tap(&mut game, GamepadButton::South);
    wait(&mut game, 2);
    assert!(!game.holds_mouse(), "the menu needs it");
    tap(&mut game, GamepadButton::East);
    wait(&mut game, 2);
    assert!(game.holds_mouse());
    tap(&mut game, GamepadButton::West);
    wait(&mut game, 2);
    assert!(!game.holds_mouse());
    click(&mut game, [640.0, 360.0]);
    step(&mut game);
    assert_eq!(saved(&game, "pressed"), Some(ScriptValue::Bool(true)));
}

#[test]
fn typed_text_does_not_steer() {
    let script = r#"
        function start()
            ui.show("name", ui.field { key = "field", limit = 5, left = 100, top = 100,
                on_change = function(text) entity:set("text", text) end,
                on_submit = function(text) entity:set("name", text) end })
        end
        function fixed_update() entity:set("move", input.value("move_x")) end"#;
    let (_folder, mut game) = game("typing", script);
    wait(&mut game, 2);
    // Without a click the keys are the game's.
    game.event(&key(0x44, true));
    step(&mut game);
    assert_eq!(saved(&game, "move"), Some(ScriptValue::Number(1.0)));
    game.event(&key(0x44, false));
    let field = middle(&game, "name", "field");
    click(&mut game, field);
    for letter in "dörädeL".chars() {
        game.event(&key(0x44, true));
        game.event(&DesktopEvent::Char(letter));
        step(&mut game);
        assert_eq!(saved(&game, "move"), Some(ScriptValue::Number(0.0)));
        game.event(&key(0x44, false));
    }
    // Back once, and done.
    for code in [0x08, 0x0D] {
        game.event(&key(code, true));
        step(&mut game);
        game.event(&key(code, false));
    }
    let text = |text: &str| Some(ScriptValue::Text(text.into()));
    assert_eq!(saved(&game, "text"), text("dörä"));
    assert_eq!(saved(&game, "name"), text("dörä"));
}

#[test]
fn a_sign_goes_along_with_its_entity() {
    let script = r#"
        function start()
            ui.show("sign", ui.label { key = "text", "Here" }, { on = entity, at = vector.create(0, 1, 0) })
            entity.position = vector.create(2, 0, 0)
        end"#;
    let (_folder, mut game) = game("sign", script);
    wait(&mut game, 3);
    // Ten metres away the picture is 2 * 10 * tan(30) metres high.
    let metre = 720.0 / (20.0 * 30_f32.to_radians().tan());
    let ui = game.world().screen().ui();
    let [x, y, width, height] = ui.rect("sign", "text").unwrap();
    let foot = [x + width / 2.0, y + height];
    let wanted = [640.0 + 2.0 * metre, 360.0 - metre];
    let off = [foot[0] - wanted[0], foot[1] - wanted[1]].map(f32::abs);
    assert!(off[0] < 1.5 && off[1] < 1.5, "{foot:?} {wanted:?}");
    let shown = |game: &Game| !game.world().screen().paint().0.quads.is_empty();
    assert!(shown(&game));
    // Behind the camera there is nothing to see.
    let thing = game.world().find_by_name("Thing").unwrap();
    let mut at = game.world().transform(thing).unwrap();
    at.translation.z = 20.0;
    game.world_mut().set_transform(thing, at).unwrap();
    wait(&mut game, 2);
    assert!(!shown(&game));
}

#[test]
fn missing_pictures_and_fonts_are_mistakes_of_the_script() {
    for (part, wanted) in [
        ("ui.image 'gen'", "the level has no texture `gen`"),
        (
            "ui.label { 'x', font = 'titel' }",
            "the level has no font `titel`",
        ),
        (
            "ui.button { hover = { font = 'ui' }, 'x' }",
            "the level has no font `ui`",
        ),
    ] {
        let script = format!("function start() ui.show('a', ui.column {{ {part} }}) end");
        let (_folder, mut game) = game("missing", &script);
        game.frame(1.0 / 60.0).unwrap();
        let faults = game.take_faults();
        assert_eq!(faults.len(), 1);
        assert!(faults[0].message.contains(wanted), "{}", faults[0]);
        assert_eq!(faults[0].line, Some(1));
    }
    let fine = "function start() ui.show('a', ui.label { 'x', font = 'title' }) end";
    let (_folder, mut game) = game("missing", fine);
    wait(&mut game, 2);
}

/// Draws a menu over the example on the GPU. `FORGE_WORLD_PICTURE` names a folder to keep the
/// image in.
#[test]
fn the_gpu_draws_a_menu() {
    let folder = Folder::new("sample");
    copy_folder(&key_and_door(), &folder.0);
    folder.write("scripts/sample.luau", include_bytes!("sample.luau"));
    folder.write("gem.png", &gem(64));
    let mut assets = String::new();
    for (name, kind, path) in [
        ("gem", AssetKind::Texture, "gem.png"),
        ("sample", AssetKind::Script, "scripts/sample.luau"),
    ] {
        let asset = Asset::from_file(&folder.0, kind, path).unwrap();
        let (kind, sum, bytes) = (kind.as_str(), asset.sha256, asset.bytes);
        assets += &format!("asset {name} {kind} \"{path}\"\n  sha256 {sum}\n  bytes {bytes}\n");
    }
    let path = folder.0.join("levels/gate.bslevel");
    let level = fs::read_to_string(&path).unwrap();
    let level = level.replacen("asset alarm", &(assets + "asset alarm"), 1);
    fs::write(&path, level + "\nentity 900 \"Sample\"\n  script sample\n").unwrap();

    let mut game = start(&path);
    let (width, height) = (1600, 900);
    game.set_window(width as usize, height as usize);
    wait(&mut game, 60);
    let mut capture = SceneCapture::new().unwrap();
    let (mut show, mut overlay) = (Show::default(), Overlay::default());
    show.sync(&game, capture.renderer_mut()).unwrap();
    let mut draw = |game: &Game, name: &str| {
        let ctx = capture.renderer().context().clone();
        let format = capture.format();
        let image = show
            .frame(&game.picture(), 0.0, |frame| {
                capture.capture_with(frame, width, height, |image, size| {
                    overlay.draw(game, &ctx, format, image, size)
                })
            })
            .unwrap();
        assert_eq!(overlay.take_notes(), [""; 0]);
        if let Some(folder) = std::env::var_os("FORGE_WORLD_PICTURE") {
            let mut data = format!("P6 {width} {height} 255\n").into_bytes();
            data.extend(image.rgba.chunks(4).flat_map(|pixel| &pixel[..3]));
            fs::write(Path::new(&folder).join(format!("{name}.ppm")), data).unwrap();
        }
        image
    };
    let playing = draw(&game, "display");
    let rect = game.world().screen().ui().rect("hud", "gem").unwrap();
    let [x, y, w, h] = rect.map(|v| v as u32);
    let [r, g, b] = playing.pixel(x + w / 2, y + h / 2);
    assert!(g > 200 && r < 90 && b < 160, "{r} {g} {b}");
    tap(&mut game, GamepadButton::Start);
    wait(&mut game, 40);
    let paused = draw(&game, "menu");
    // The level behind the menu is darker.
    let light = |image: &gpu::scene::CapturedImage, x, y| {
        let [r, g, b] = image.pixel(x, y).map(u32::from);
        r + g + b
    };
    assert!(light(&paused, 60, 450) < light(&playing, 60, 450));
}

/// Nothing says before that a picture will be needed, so its file is read when it is shown.
#[test]
fn the_gpu_draws_pictures_that_a_world_in_parts_has_not_read() {
    let folder = Folder::new("parts-gem");
    let script = "function start() ui.show('hud', ui.image { key = 'gem', 'gem' }) end";
    folder.write("ui.luau", script.as_bytes());
    folder.write("gem.png", &gem(64));
    let level = folder.level(
        "gems",
        &[("gem", "gem.png"), ("ui", "ui.luau")],
        "world\n  parts 16 reach 48\n\
         entity 1 \"Camera\"\n  always\n  camera fov 60 near 0.1 far 100\n\
         entity 2 \"Thing\"\n  always\n  script ui\n",
    );
    let mut game = start(&level);
    game.set_window(1080, 1080);
    wait(&mut game, 2);
    let rect = game.world().screen().ui().rect("hud", "gem").unwrap();
    let [x, y, w, h] = rect.map(|v| v as u32);
    assert!(w >= 64 && w == h, "{rect:?}");
    let mut capture = SceneCapture::new().unwrap();
    let (mut show, mut overlay) = (Show::default(), Overlay::default());
    show.sync(&game, capture.renderer_mut()).unwrap();
    for _ in 0..500 {
        let ctx = capture.renderer().context().clone();
        let format = capture.format();
        let image = show.frame(&game.picture(), 0.0, |frame| {
            capture.capture_with(frame, 1080, 1080, |image, size| {
                overlay.draw(&game, &ctx, format, image, size)
            })
        });
        assert_eq!(overlay.take_notes(), [""; 0]);
        let [r, g, b] = image.unwrap().pixel(x + w / 2, y + h / 2);
        if g > 200 && r < 90 && b < 160 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the gem does not show");
}

const SHOP: &str = r##"{
  "format": "game-screen", "version": 1, "modal": true,
  "root": { "kind": "column", "align": "center", "justify": "center", "children": [
    { "kind": "image", "name": "gem", "picture": "../gem.png", "width": 200 },
    { "kind": "button", "name": "buy", "children": [
      { "kind": "label", "name": "price", "text": "?", "font": "../title.ttf" }
    ] }
  ] }
}"##;

/// A game whose script opens a screen file in a folder of its own.
fn shop(name: &str, file: &str) -> (Folder, std::path::PathBuf) {
    let folder = Folder::new(name);
    let script = r#"
        function start()
            ui.open("shop", { price = "12", buy = { on_press = function()
                entity:set("bought", true)
                ui.close("shop")
            end } })
        end"#;
    folder.write("ui.luau", script.as_bytes());
    folder.write("gem.png", &gem(16));
    let font = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../platform/text/assets/fonts/Inter-SemiBold.ttf"
    );
    folder.write("title.ttf", &fs::read(font).unwrap());
    folder.write("menus/shop.bsui", file.as_bytes());
    let level = folder.level(
        name,
        &[
            ("green", "gem.png"),
            ("fat", "title.ttf"),
            ("shop", "menus/shop.bsui"),
            ("ui", "ui.luau"),
        ],
        "entity 1 \"Camera\"\n  position 0 0 10\n  camera fov 60 near 0.1 far 100\n\
         entity 2 \"Thing\"\n  script ui\n",
    );
    (folder, level)
}

#[test]
fn a_screen_from_a_file_works_in_a_game() {
    let (_folder, level) = shop("shop", SHOP);
    let mut game = start(&level);
    game.set_window(1920, 1080);
    wait(&mut game, 2);
    // The picture has its size, so it was found under the name that the level has for it.
    let [_, _, width, height] = game.world().screen().ui().rect("shop", "gem").unwrap();
    assert_eq!((width, height), (200.0, 200.0));
    let at = middle(&game, "shop", "buy");
    click(&mut game, at);
    wait(&mut game, 2);
    assert_eq!(saved(&game, "bought"), Some(ScriptValue::Bool(true)));
    assert!(!game.world().screen().is_open("shop"));
}

#[test]
fn a_screen_file_with_a_mistake_is_named() {
    let project = |file: &str| {
        let (_folder, level) = shop("mistake", file);
        Game::new(Project::open(&level).unwrap(), GameOptions::default())
            .err()
            .unwrap()
    };
    let error = project(&SHOP.replace("../gem.png", "gone.png"));
    assert!(
        error.contains("asset `shop` (menus/shop.bsui): it needs `menus/gone.png`"),
        "{error}"
    );
    let error = project(&SHOP.replace("../gem.png", "../title.ttf"));
    assert!(error.contains("`../title.ttf` is no picture"), "{error}");
    let error = project(&SHOP.replace("\"width\"", "\"wide\""));
    assert!(
        error.contains("in the image `gem`: an image has no `wide`"),
        "{error}"
    );
}
