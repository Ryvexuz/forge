//! Pausing, slow motion, the end of the program, and what a player has in front of them.

use game_runtime::world::{Game, STEP, rehearse, smoke};
use game_script::{GameHost as _, LogLevel};
use live_link::level_document::Finish;
use window_input::desktop::DesktopEvent;
use window_input::gamepad::GamepadModel;

use crate::support::{Folder, key, position, start, step, stick, wait};

/// A camera ten metres in front of the script, and a ball that falls.
fn level(folder: &Folder, script: &str) -> std::path::PathBuf {
    folder.write("rules.luau", script.as_bytes());
    folder.level(
        "yard",
        &[("rules", "rules.luau")],
        "entity 1 \"Camera\"\n  position 0 0 10\n  camera fov 60 near 0.1 far 100\n\
         entity 2 \"Rules\"\n  script rules\n\
         entity 3 \"Ball\"\n  position 5 50 0\n  collider sphere 0.5 dynamic 5\n",
    )
}

fn game(name: &str, script: &str) -> (Folder, Game) {
    let folder = Folder::new(name);
    let level = level(&folder, script);
    let mut game = start(&level);
    game.set_window(1600, 800);
    (folder, game)
}

fn printed(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    let lines = log.filter(|(level, _)| *level == LogLevel::Info);
    let text = |line: String| line.split_once(": ").map(|(_, text)| text.to_owned());
    lines.filter_map(|(_, line)| text(line)).collect()
}

/// Frames in which no script may fail. Returns the steps they took.
fn frames(game: &mut Game, count: usize, seconds: f64) -> u32 {
    let mut steps = 0;
    for _ in 0..count {
        steps += game.frame(seconds).unwrap();
        let faults = game.take_faults();
        assert!(faults.is_empty(), "{}", faults[0]);
    }
    steps
}

const PAUSE: &str = r#"
    local moved = 0
    local function menu()
        print("pause", game.pause())
        ui.show("menu", ui.column {
            ui.button { key = "on", "Go on", focus = true, on_press = function()
                ui.close("menu")
                print("on", game.pause(false), game.speed())
            end },
        }, { modal = true, on_back = nil })
    end
    function start()
        task.delay(0.5, function() print("timer") end)
        entity:set("steps", 0)
        entity:set("moved", 0)
    end
    function fixed_update() entity:set("steps", entity:get("steps") + 1) end
    function on_quit() if game.is_paused() then game.quit() else menu() end end
    local was
    function frame_update(dt, real)
        local is = game.is_paused()
        assert(real > 0 and (is ~= was or (dt == 0) == is))
        was = is
    end
"#;

#[test]
fn a_pause_menu_stops_everything_but_itself() {
    let (_folder, mut game) = game("time-pause", PAUSE);
    wait(&mut game, 10);
    game.event(&key(0x1B, true));
    game.event(&key(0x1B, false));
    wait(&mut game, 1);
    assert!(!game.wants_to_quit());
    assert_eq!(printed(&mut game), ["pause true"]);
    let ball = position(&game, "Ball");
    let picture = |game: &Game| {
        let models = game.picture().view;
        (models.eye, game.world().property(2, "steps"))
    };
    let before = picture(&game);
    // A second and a half, in frames that do not fit the steps.
    assert_eq!(frames(&mut game, 100, 0.015), 0);
    assert_eq!(position(&game, "Ball"), ball);
    assert_eq!(picture(&game), before);
    assert!(printed(&mut game).is_empty());

    // The button is pressed with a key that also makes characters jump.
    game.event(&key(0x20, true));
    frames(&mut game, 3, STEP);
    game.event(&key(0x20, false));
    frames(&mut game, 3, STEP);
    assert_eq!(printed(&mut game), ["on false 1"]);
    wait(&mut game, 40);
    assert_eq!(printed(&mut game), ["timer"]);
    assert!(position(&game, "Ball").y < ball.y);

    // Escape in the pause ends the program.
    for ends in [false, true] {
        game.event(&key(0x1B, true));
        frames(&mut game, 2, STEP);
        game.event(&key(0x1B, false));
        frames(&mut game, 2, STEP);
        assert_eq!(game.wants_to_quit(), ends);
    }
}

#[test]
fn slow_time_has_fewer_steps_and_moves_smoothly() {
    let script = r#"
        function start()
            entity:set("jumps", 0)
            print(game.set_speed(0.25), game.speed())
        end
        local last = nil
        function fixed_update()
            if input.pressed("jump") then entity:set("jumps", entity:get("jumps") + 1) end
        end
        function frame_update(dt, real)
            -- A change holds from the next frame on.
            local speed = game.speed()
            assert(speed ~= last or math.abs(dt / real - speed) < 1e-6)
            last = speed
        end
        function on_event(name, speed)
            if name == "speed" then game.set_speed(2) end
        end
    "#;
    let (_folder, mut game) = game("time-slow", script);
    wait(&mut game, 1);
    assert_eq!(printed(&mut game), ["true 0.25"]);
    // One tap in a frame without a step.
    game.event(&key(0x20, true));
    game.event(&key(0x20, false));
    let mut heights = vec![game.world().transform(3).unwrap().translation.y];
    assert_eq!(frames(&mut game, 1, STEP), 0);
    assert_eq!(frames(&mut game, 39, STEP), 10);
    let jumps = game.world().property(2, "jumps").unwrap();
    assert_eq!(jumps, game_script::ScriptValue::Number(1.0));
    heights.push(game.world().transform(3).unwrap().translation.y);
    assert!(heights[1] < heights[0]);

    let event = game_script::Event {
        name: "speed".to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(None, event);
    frames(&mut game, 4, STEP);
    assert_eq!(frames(&mut game, 10, STEP), 20);
    // Another level starts at the usual speed.
    game.start_level("yard").unwrap();
    assert_eq!(game.frame(STEP).unwrap(), 1);
}

#[test]
fn a_script_ends_the_program() {
    let folder = Folder::new("time-quit");
    let level = level(
        &folder,
        "function start() task.delay(0.5, game.quit) end\nfunction on_quit() print('no') end",
    );
    let source = || game_runtime::world::Source::Level(&level);
    let report = smoke(source(), 600).unwrap();
    assert!((30..33).contains(&report.frames), "{}", report.frames);

    folder.write(
        "quit.txt",
        b"tap escape\nwait 3\nexpect playing\nuntil 40 quit\n",
    );
    rehearse(source(), &folder.0.join("quit.txt")).unwrap();
    folder.write("early.txt", b"wait 3\nexpect quit\n");
    let error = rehearse(source(), &folder.0.join("early.txt")).unwrap_err();
    assert!(
        error.contains("line 2") && error.ends_with("the game goes on"),
        "{error}"
    );
}

fn mouse(x: i32, y: i32) -> DesktopEvent {
    DesktopEvent::MouseMove {
        x,
        y,
        lbutton: false,
        rbutton: false,
        mbutton: false,
        shift: false,
        t0_us: 0,
    }
}

#[test]
fn the_pointer_reaches_into_the_level_and_the_device_is_known() {
    let script = r#"
        local held = false
        function on_event() held = not held; input.hold_mouse(held) end
        function frame_update()
            local x, y = input.mouse()
            local use = input.controls("use")[1]
            local line = `{input.device()} {use.label} {use.control}`
            if input.gamepad() == "nintendo" then line ..= " nintendo" end
            if x then
                local from, way = world.screen_ray(x, y)
                -- On the plane where the script is.
                local at = from + way * ((entity.position.z - from.z) / way.z)
                local back, down = world.on_screen(at)
                assert(math.abs(back - x) < 1e-4 and math.abs(down - y) < 1e-4)
                line ..= string.format(" %.2f %.2f", at.x, at.y)
            end
            if line ~= last then print(line) end
            last = line
        end
        function start()
            assert(world.on_screen(vector.create(0, 0, 20)) == nil)
            print(world.on_screen(entity.position))
        end
    "#;
    let (_folder, mut game) = game("time-pointer", script);
    step(&mut game);
    assert_eq!(printed(&mut game), ["0.5 0.5", "keyboard E e"]);
    // The middle, then the upper right corner of a picture twice as wide as high.
    for (x, y) in [(800, 400), (1600, 0)] {
        game.event(&mouse(x, y));
        step(&mut game);
    }
    let high = 10.0 * 30_f32.to_radians().tan();
    let corner = format!("keyboard E e {:.2} {high:.2}", 2.0 * high);
    let middle = printed(&mut game);
    assert_eq!(middle.len(), 2, "{middle:?}");
    assert_eq!(middle[0].replace('-', ""), "keyboard E e 0.00 0.00");
    assert_eq!(middle[1], corner);
    // Outside, and while the game holds it.
    game.event(&mouse(1700, 0));
    stick(&mut game, 1.0, 0.0);
    step(&mut game);
    assert_eq!(printed(&mut game), ["gamepad X pad:west"]);
    // The player takes another gamepad.
    for event in [
        DesktopEvent::GamepadConnected {
            gamepad: 2,
            kind: GamepadModel::Switch.into(),
        },
        DesktopEvent::GamepadRemoved { gamepad: 1 },
    ] {
        game.event(&event);
        step(&mut game);
    }
    assert_eq!(printed(&mut game), ["gamepad Y pad:west nintendo"]);
    game.event(&mouse(800, 400));
    let event = |name: &str| game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(None, event("hold"));
    wait(&mut game, 2);
    assert_eq!(printed(&mut game).last().unwrap(), "keyboard E e nintendo");
}

/// What a script does not say is as the level has it, also what it goes back to.
#[test]
fn a_level_says_how_its_picture_is_finished() {
    let folder = Folder::new("time-finish");
    folder.write("fade.luau", b"function start() world.picture({ exposure = 0 }, 0) end\nfunction on_event() world.picture() end");
    folder.write(
        "dusk.cube",
        b"LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n",
    );
    let world = "world\n  finish colors dusk exposure 2 grain 0.25 shutter 0.5 dark 1 1 1.5\n\
                 entity 1 \"Hall\"\n  script fade\n";
    let level = folder.level(
        "finish",
        &[("fade", "fade.luau"), ("dusk", "dusk.cube")],
        world,
    );
    let mut game = start(&level);
    let own = Finish {
        exposure: 2.0,
        grain: 0.25,
        shutter: 0.5,
        dark: [1.0, 1.0, 1.5],
        ..Finish::default()
    };
    wait(&mut game, 2);
    let dark = Finish {
        exposure: 0.0,
        ..own
    };
    assert_eq!(game.picture().finish, dark);
    let event = game_script::Event {
        name: "back".to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(None, event);
    wait(&mut game, 2);
    assert_eq!(game.picture().finish, own);
    // The renderer takes the table.
    let mut capture = gpu::scene::SceneCapture::new().unwrap();
    let mut show = game_runtime::world::Show::default();
    show.sync(&game, capture.renderer_mut()).unwrap();
}

/// The sun goes along an arc, and what a script does not say is as the level has it.
#[test]
fn a_script_moves_the_sun() {
    let folder = Folder::new("time-day");
    folder.write(
        "day.luau",
        b"function start() world.daylight({ from = vector.create(0, 0, 5), sky = 0.5, stars = 3, ice = 0.75 }, 1) end\n\
          function on_event(name)\n\
          if name == 'night' then world.daylight({ strength = 0, clouds = 1 }) else world.daylight() end end",
    );
    let world = "world\n  sky-ambient 0.25\n  sky-air 1 clouds 0.5 ice 0.25\n  sun 0 -2 0 intensity 4\n\
                 entity 1 \"Hall\"\n  script day\n";
    let level = folder.level("day", &[("day", "day.luau")], world);
    let mut game = start(&level);
    let own = (game.picture().sky, game.picture().sun);
    wait(&mut game, 31);
    let half = game.picture();
    let sun = half.sun.unwrap();
    // Halfway it is halfway around, as strong as before.
    let [x, y, z] = sun.direction;
    let near = |a: f32, b: f32| (a - b).abs() < 0.02;
    assert!(
        near(x, 0.0) && near(y, -0.707) && near(z, -0.707),
        "{:?}",
        sun.direction
    );
    assert!(near(sun.intensity, 4.0));
    assert!(near(half.sky.ambient, 0.375), "{}", half.sky.ambient);
    assert!(near(half.sky.air.unwrap().clouds, 0.5));
    assert!(near(half.sky.air.unwrap().ice, 0.5));
    let event = |name: &str| game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(None, event("night"));
    wait(&mut game, 2);
    let night = game.picture();
    assert_eq!(night.sun.unwrap().intensity, 0.0);
    assert_eq!(night.sky.ambient, 0.25);
    assert_eq!(night.sky.air.unwrap().clouds, 1.0);
    assert_eq!(night.sky.air.unwrap().ice, 0.25);
    game.send_event(None, event("day"));
    wait(&mut game, 2);
    let day = game.picture();
    assert_eq!((day.sky, day.sun), own);
}

/// Days have no moon unless they say so, nights have a full one, and scripts another one.
#[test]
fn the_moon_shines_at_night() {
    let folder = Folder::new("time-moon");
    folder.write(
        "moon.luau",
        b"local all = {
              night = { from = vector.create(0, -1, 0.2) },
              half = { from = vector.create(-1, 0, 0), moon = 7.4 },
              none = { from = vector.create(0, -1, 0.2), moonlight = 0 },
              own = { from = vector.create(0, -1, 0.2), moonlight = 2, moon_from = vector.create(0, 2, 0) },
          }
          function on_event(name) world.daylight(all[name]) end",
    );
    // One level begins at noon, and the other one at night.
    let script = "entity 1 \"Hall\"\n  script moon\n";
    for (sun, name) in [
        ("  sun 0 -2 0 intensity 4\n", "moon"),
        ("  sun 0 1 -0.2 intensity 4\n", "moon-night"),
    ] {
        let world = format!("world\n  sky-air 1\n{sun}{script}");
        let level = folder.level(name, &[("moon", "moon.luau")], &world);
        let mut game = start(&level);
        let mut show = game_runtime::world::Show::default();
        let mut now = |game: &mut Game, name: &str| {
            let event = game_script::Event {
                name: name.to_owned(),
                data: None,
                sender: None,
                everywhere: false,
            };
            game.send_event(None, event);
            wait(game, 2);
            show.frame(&game.picture(), 0.0, |frame| frame.environment.sky.moon)
        };
        let near = |moon: gpu::scene::Moon, [x, y, z]: [f32; 3]| {
            let d = moon.direction;
            (d[0] - x).abs() < 0.01 && (d[1] - y).abs() < 0.01 && (d[2] - z).abs() < 0.01
        };
        let usual = gpu::scene::Moon::default();
        let level = now(&mut game, "as the level has it");
        assert_eq!(level.is_some(), name == "moon-night");
        let night = now(&mut game, "night").unwrap();
        assert!(near(night, [0.0, 0.98, -0.196]), "{night:?}");
        for (one, two) in night.color.iter().zip(usual.color) {
            assert!((one - two).abs() < 1e-4, "{night:?}");
        }
        assert!((night.size - usual.size).abs() < 2e-4 && !night.full);
        let half = now(&mut game, "half").unwrap();
        assert!(near(half, [0.0, 0.707, 0.707]), "{half:?}");
        assert_eq!(now(&mut game, "none"), None);
        let own = now(&mut game, "own").unwrap();
        assert!(near(own, [0.0, 1.0, 0.0]), "{own:?}");
        assert!((own.color[2] - 0.11).abs() < 1e-4);
    }
    // A light of an entity can be the sun, and without any there is nothing to light a moon.
    let moon = |name: &str, body: &str| {
        let level = folder.level(name, &[], &format!("world\n  sky-air 1\n{body}"));
        let game = start(&level);
        game_runtime::world::Show::default()
            .frame(&game.picture(), 0.0, |frame| frame.environment.sky.moon)
    };
    let up = "entity 1 \"Sun\"\n  rotation 0.70710677 0 0 0.70710677\n  light directional color 1 1 1 intensity 3\n";
    assert!(moon("moon-lamp", up).is_some());
    assert_eq!(moon("moon-dark", ""), None);
}

#[test]
fn a_place_in_a_level_finishes_pictures_in_its_own_way() {
    let folder = Folder::new("time-zone");
    let script = b"local t = 0
function fixed_update()
        entity.position = vector.create(t, 0, 0) t += 1
        if t == 12 then world.picture({ exposure = 4 }) end
        if t == 14 then world.picture() end
end";
    folder.write("walk.luau", script);
    // A turned box from -2 to 2 with a fade of two metres, and a ball in it that counts more.
    let world = "world
  finish exposure 2
entity 1 \"Eye\"
  camera active
  script walk
                 entity 2 \"Hall\"
  rotation 0 0.70710677 0 0.70710677
  scale 2 1 1
                 finish box 5 4 4 fade 2 exposure 1 warmth 0.5
                 entity 3 \"Lamp\"
  finish sphere 0.5 fade 0 priority 1 exposure 0.5
";
    let level = folder.level("zone", &[("walk", "walk.luau")], world);
    let mut game = start(&level);
    let mut seen = Vec::new();
    for _ in 0..16 {
        wait(&mut game, 1);
        let (eye, finish) = (game.picture().view.eye, game.picture().finish);
        seen.push((eye.x, finish.exposure, finish.warmth));
    }
    for (x, exposure, warmth) in [
        (0.0, 0.5, 0.0),
        (1.0, 1.0, 0.5),
        (2.0, 1.0, 0.5),
        (3.0, 1.5, 0.25),
        (4.0, 2.0, 0.0),
    ] {
        let now = seen.iter().find(|(at, ..)| *at == x).expect("place");
        let off = (now.1 - exposure).abs() + (now.2 - warmth).abs();
        assert!(off < 1e-5, "{now:?} and not {exposure} {warmth}");
    }
    assert!(seen.iter().any(|(_, exposure, _)| *exposure == 4.0));
    assert_eq!(seen.last().unwrap().1, 2.0);
}

#[test]
fn a_script_finishes_the_picture() {
    let script = r#"
        function start() world.picture({ exposure = 3, saturation = 0 }, 0.5) end
        function on_event() world.picture() end
    "#;
    let (_folder, mut game) = game("time-picture", script);
    assert_eq!(game.picture().finish, Finish::default());
    wait(&mut game, 15);
    let half = game.picture().finish;
    assert!((half.exposure - 2.0).abs() < 0.05, "{half:?}");
    assert!((half.saturation - 0.5).abs() < 0.05, "{half:?}");
    assert_eq!(half.contrast, 1.0);
    wait(&mut game, 20);
    assert_eq!(game.picture().finish.exposure, 3.0);
    game.send_event(
        None,
        game_script::Event {
            name: "back".to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        },
    );
    wait(&mut game, 2);
    assert_eq!(game.picture().finish, Finish::default());
}
