//! The screen with the real picture in it, drawn with the graphics card. No
//! window is opened.
//!
//! With `LEVEL_SCREEN_PICTURES` set to a folder, the pictures are kept there.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::NewPath;
use game_editor::session::Session;
use gpu::{GpuContext, pollster, shared_context, wgpu};
use level_screen::{Editor, LevelScreen, ScreenOutput, Stage};
use live_link::level::TerrainHeightfield;
use live_link::level_document::{
    Asset, AssetKind, BreakPattern, Breakable, Camera, Components, Content, Entity, Guide, Held,
    InRow, JointKind, LevelDocument, Model, PathRow, Script, Sequence, Terrain,
};
use studio_ui::egui::{Event, RawInput};
use studio_ui::gpu_output::GpuOutput;
use studio_ui::output::Tessellated;
use studio_ui::software::Image;
use studio_ui::{Color32, Context, Key, Modifiers, Rect, Theme, Ui, pos2, vec2};

mod common;

use common::Folder;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SIZE: [u32; 2] = [1440, 860];

/// One GPU job at a time.
fn serial() -> MutexGuard<'static, ()> {
    static GPU: Mutex<()> = Mutex::new(());
    GPU.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The screen as an application shows it, but into a texture.
struct Window {
    ctx: Context,
    output: Rc<RefCell<GpuOutput>>,
    stage: Stage,
    screen: LevelScreen,
    time: f64,
    /// Pressed in the next frame.
    keys: Vec<Key>,
}

impl Window {
    fn open(folder: &Folder) -> Self {
        let gpu = shared_context().expect("a Vulkan or DX12 adapter");
        let ctx = Context::default();
        studio_ui::install(&ctx, Theme::Dark);
        let output = GpuOutput::new(gpu, FORMAT);
        // Other programs may keep the computer busy, which would show in the pictures otherwise.
        let stage = Stage::patient(&output).expect("a renderer");
        let mut screen = LevelScreen::new(Session::open(&folder.level()).unwrap());
        screen.sound = false;
        let mut window = Self {
            ctx,
            output: Rc::new(RefCell::new(output)),
            stage,
            screen,
            time: 0.0,
            keys: Vec::new(),
        };
        window.frame();
        while window.screen.session().loading() > 0 {
            std::thread::sleep(Duration::from_millis(5));
            window.frame();
        }
        window
    }

    fn frame(&mut self) -> Image {
        self.time += 1.0 / 60.0;
        let [width, height] = SIZE.map(|side| side as f32);
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height))),
            time: Some(self.time),
            events: keys(&mut self.keys),
            ..RawInput::default()
        };
        let Self {
            ctx,
            output,
            stage,
            screen,
            ..
        } = self;
        let gpu = output.borrow().context().clone();
        let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut app = |ui: &mut Ui| {
            let ScreenOutput { picture, .. } = screen.show(ui, stage.picture());
            stage
                .draw(&mut output.borrow_mut(), screen, picture)
                .expect("the renderer works");
        };
        let mut out = ctx.run_ui(raw, |ui| app(ui));
        let frame = Tessellated::from_output(ctx, &mut out);
        let image = draw(&mut output.borrow_mut(), frame);
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "{error:?}");
        assert_eq!(stage.take_problems(), Vec::<String>::new());
        image
    }

    fn settled(&mut self) -> Image {
        for _ in 0..12 {
            self.frame();
        }
        // The small pictures in the list of files are made on another thread.
        while self.screen.files().scanning() || self.screen.files().drawing() {
            std::thread::sleep(Duration::from_millis(5));
            self.frame();
        }
        // So are the compressed pictures of models, which look a little different.
        while self.stage.is_sharpening() {
            std::thread::sleep(Duration::from_millis(5));
            self.frame();
        }
        self.frame()
    }
}

fn keys(pressed: &mut Vec<Key>) -> Vec<Event> {
    let event = |key, pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    let all = std::mem::take(pressed).into_iter();
    all.flat_map(|key| [event(key, true), event(key, false)])
        .collect()
}

fn draw(output: &mut GpuOutput, frame: Tessellated) -> Image {
    let ctx = output.context().clone();
    let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("window"),
        size: wgpu::Extent3d {
            width: SIZE[0],
            height: SIZE[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    let view = target.create_view(&Default::default());
    let first = output.draw(frame, &mut encoder, &view, SIZE, Some(Color32::BLACK));
    (ctx.queue).submit(first.into_iter().chain([encoder.finish()]));
    let [width, height] = SIZE.map(|side| side as usize);
    Image {
        width,
        height,
        pixels: read(&ctx, &target),
    }
}

fn read(ctx: &GpuContext, texture: &wgpu::Texture) -> Vec<Color32> {
    let row = (SIZE[0] * 4).next_multiple_of(256);
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * SIZE[1]),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    ctx.queue.submit([encoder.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    (ctx.device)
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let data = buffer.get_mapped_range(..).unwrap();
    data.chunks(row as usize)
        .flat_map(|line| line[..SIZE[0] as usize * 4].as_chunks::<4>().0)
        .map(|&[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a))
        .collect()
}

fn keep(image: &Image, name: &str) {
    if let Some(folder) = std::env::var_os("LEVEL_SCREEN_PICTURES") {
        let path = std::path::Path::new(&folder).join(format!("{name}.png"));
        std::fs::write(path, image.encode_png().unwrap()).unwrap();
    }
}

/// The middle of the window without the panels around it.
fn inside(image: &Image) -> Image {
    let (width, height) = (780, 700);
    let rows = (100..100 + height).map(|y| y * image.width + 310);
    let pixels = rows.flat_map(|row| image.pixels[row..row + width].iter().copied());
    Image {
        width,
        height,
        pixels: pixels.collect(),
    }
}

/// Pixels that clearly differ.
fn changed(a: &Image, b: &Image) -> usize {
    let far = |(a, b): (&Color32, &Color32)| {
        let (a, b) = (a.to_array(), b.to_array());
        (0..3).any(|c| a[c].abs_diff(b[c]) > 12)
    };
    a.pixels
        .iter()
        .zip(&b.pixels)
        .filter(|&pair| far(pair))
        .count()
}

#[test]
fn the_view_shows_the_level_as_it_is_edited_and_played() {
    let _gpu = serial();
    let folder = Folder::new("stage");
    let mut window = Window::open(&folder);
    let first = window.settled();
    keep(&first, "edit");
    assert!(window.stage.picture().is_some());
    assert_eq!(changed(&first, &window.settled()), 0, "nothing moves");

    // An edit shows at once, and undoing it brings the same picture back.
    let editor = &mut window.screen.session_mut().editor;
    let door = 20;
    let mut to = editor.local(door).unwrap();
    to.translation += Vec3::new(0.0, 0.0, 6.0);
    editor.set_local(door, to).unwrap();
    let moved = window.frame();
    keep(&moved, "moved");
    assert!(changed(&first, &moved) > 500);
    window.screen.session_mut().editor.undo();
    let back = window.settled();
    assert!(changed(&first, &back) < 200, "only the menus differ");

    // A second press on F5 stops the game.
    let press = |window: &mut Window| {
        window.keys = vec![Key::F5];
        window.settled()
    };
    let game = press(&mut window);
    keep(&game, "game");
    let (running, _) = window.screen.game().expect("it runs");
    assert!(running.picture().models.len() > 10);
    assert!(
        changed(&back, &game) > 100_000,
        "the game has its own camera"
    );
    let after = press(&mut window);
    assert!(window.screen.game().is_none());
    assert!(changed(&back, &after) < 200, "the level is back");
}

#[test]
fn a_view_without_perspective_shows_as_lines_and_comes_back() {
    let _gpu = serial();
    let folder = Folder::new("stage-flat");
    let mut window = Window::open(&folder);
    window.settled();
    window.screen.viewport_mut().camera.orthographic = true;
    window.settled();
    assert!(window.stage.picture().is_none());
    window.screen.viewport_mut().camera.orthographic = false;
    window.settled();
    assert!(window.stage.picture().is_some());
}

/// As after a driver reset, in the editor and in a running game.
#[test]
fn the_picture_comes_back_with_a_new_graphics_device() {
    let _gpu = serial();
    let folder = Folder::new("stage-lost");
    let mut window = Window::open(&folder);
    let lose = |window: &mut Window| {
        let old = window.output.borrow().context().clone();
        old.give_up("a test");
        // The frames until the interface notices.
        let mut output = window.output.borrow_mut();
        let size = [640, 360];
        for _ in 0..2 {
            let drew = window.stage.draw(&mut output, &mut window.screen, size);
            assert!(drew.is_ok(), "{drew:?}");
            assert!(window.stage.picture().is_none());
        }
        output.renew(shared_context().expect("another device"), FORMAT);
    };
    let before = window.settled();
    let id = window.stage.picture();
    lose(&mut window);
    let after = window.settled();
    keep(&after, "new device");
    assert_eq!(window.stage.picture(), id);
    keep(&before, "old device");
    assert_eq!(changed(&before, &after), 0);

    window.keys = vec![Key::F5];
    window.settled();
    let state = |window: &Window| window.screen.game().expect("it runs").0.checksum();
    let then = state(&window);
    lose(&mut window);
    let game = window.settled();
    keep(&game, "new device, game");
    assert!(state(&window) != then, "the game went on");
    assert!(changed(&after, &game) > 100_000);
}

const GRAPH: &str = r#"{
  "format": "animation-graph", "version": 1,
  "parameters": [{ "name": "speed", "type": "float", "default": 1 }, { "name": "hit", "type": "trigger" }],
  "clips": [{ "name": "idle" }, { "name": "walk" }],
  "machines": [{
    "name": "body", "entry": "stand",
    "states": [
      { "name": "stand", "clip": "idle" },
      { "name": "move", "blend_space": "gait" }
    ],
    "transitions": [
      { "from": "stand", "to": "move", "when": [{ "param": "speed", "op": ">", "value": 0.1 }] },
      { "from": "move", "to": "stand", "when": [{ "param": "speed", "op": "<=", "value": 0.1 }] },
      { "from": "*", "to": "stand", "when": [{ "param": "hit", "op": "triggered" }] }
    ]
  }],
  "blend_spaces": [{
    "name": "gait", "axes": ["speed"],
    "samples": [{ "clip": "idle", "at": [0] }, { "clip": "walk", "at": [1] }]
  }],
  "layers": [{ "name": "base", "machine": "body" }]
}"#;

#[test]
fn a_figure_tries_the_animation_graph() {
    let _gpu = serial();
    let folder = Folder::new("figure");
    std::fs::write(folder.0.join("models/guard.bsanim"), GRAPH).unwrap();
    let mut window = Window::open(&folder);
    window.screen.open_file("models/guard.bsanim");
    let guard = Some("models/guard.glb".to_owned());
    let Some(Editor::Graph(graph)) = window.screen.editor_of("models/guard.bsanim") else {
        panic!("the graph is not open");
    };
    graph.try_on(guard);
    while {
        window.frame();
        let trial = window.screen.graph().unwrap().trial();
        trial.waiting() || trial.model().is_none()
    } {
        std::thread::sleep(Duration::from_millis(5));
    }
    let first = window.settled();
    keep(&first, "graph");
    let trial = window.screen.graph().unwrap().trial();
    assert_eq!(trial.problem, None);
    // The picture of the figure only: the boxes beside it change, too.
    let part = |image: &Image| {
        let rows = (120..300).map(|y| y * image.width);
        let pixels: Vec<Color32> = rows
            .flat_map(|row| image.pixels[row + 300..row + 510].iter().copied())
            .collect();
        Image {
            width: 210,
            height: 180,
            pixels,
        }
    };
    let second = window.settled();
    let moved = changed(&part(&first), &part(&second));
    assert!(moved > 100, "it walks, but only {moved} pixels differ");
}

/// The effect burns in its panel, and the next file that shows takes over its
/// part of the graphics card.
#[test]
fn a_particle_effect_burns_in_its_panel() {
    let _gpu = serial();
    let folder = Folder::new("burning");
    std::fs::write(folder.0.join("models/guard.bsanim"), GRAPH).unwrap();
    let campfire = vfx::ReadyMade::named("Campfire").unwrap();
    campfire.bring(&folder.0).unwrap();
    for name in ["fire", "other"] {
        std::fs::write(folder.0.join(format!("{name}.bsfx")), campfire.text).unwrap();
    }
    let mut window = Window::open(&folder);
    // The middle of the panel in the middle.
    let part = |image: &Image| {
        let rows = (200..600).map(|y| y * image.width);
        let pixels: Vec<Color32> = rows
            .flat_map(|row| image.pixels[row + 560..row + 860].iter().copied())
            .collect();
        Image {
            width: 300,
            height: 400,
            pixels,
        }
    };
    let bright = |image: &Image| {
        let hot = |c: &&Color32| c.r() > 200 && i32::from(c.r()) > i32::from(c.b()) + 60;
        part(image).pixels.iter().filter(hot).count()
    };
    window.screen.open_file("fire.bsfx");
    window.settled();
    let first = window.settled();
    keep(&first, "effect");
    assert!(bright(&first) > 200, "{} pixels burn", bright(&first));
    let second = window.settled();
    let moved = changed(&part(&first), &part(&second));
    keep(&second, "effect later");
    assert!(moved > 1000, "it burns, but only {moved} pixels differ");

    window.screen.open_file("models/guard.bsanim");
    let graph = window.settled();
    keep(&graph, "graph after effect");
    assert!(bright(&graph) < 50, "{} pixels burn", bright(&graph));
    window.screen.open_file("other.bsfx");
    window.settled();
    let again = window.settled();
    keep(&again, "effect after graph");
    assert!(bright(&again) > 200, "{} pixels burn", bright(&again));
}

/// A fire in the level burns while the level is edited, and lights it.
#[test]
fn effects_burn_in_the_level_while_it_is_edited() {
    let _gpu = serial();
    let folder = Folder::new("burning-level");
    let campfire = vfx::ReadyMade::named("Campfire").unwrap();
    campfire.bring(&folder.0).unwrap();
    std::fs::write(folder.0.join("fire.bsfx"), campfire.text).unwrap();
    let mut window = Window::open(&folder);
    let at = DVec3::new(0.0, 0.1, 2.0);
    let camera = &mut window.screen.viewport_mut().camera;
    camera.frame(at + DVec3::Y * 0.8, 1.2, [800.0, 750.0]);
    let cold = window.settled();
    let session = window.screen.session_mut();
    let fire = session.place("fire.bsfx", at).unwrap();
    session.editor.select([]);
    while window.screen.burning().count() < 20 || !window.screen.burning().ready() {
        std::thread::sleep(Duration::from_millis(1));
        window.frame();
    }
    let first = window.settled();
    keep(&first, "level burns");
    let moved = changed(&cold, &first);
    assert!(moved > 2000, "it burns, but only {moved} pixels differ");
    let second = window.settled();
    let moved = changed(&first, &second);
    assert!(moved > 50, "it goes on, but only {moved} pixels differ");

    // Time can stand still. The particles stay, and nothing is drawn again.
    window.keys = vec![Key::V];
    let still = window.settled();
    assert_eq!(changed(&still, &window.settled()), 0);
    assert!(window.screen.burning().count() > 20);
    let session = window.screen.session_mut();
    session.editor.select([fire]);
    session.editor.delete_selected().unwrap();
    let after = window.settled();
    assert_eq!(window.screen.burning().count(), 0);
    keep(&cold, "level before it burns");
    keep(&after, "level after it burned");
    // The file stays in the level, and its properties list it now.
    let moved = changed(&inside(&cold), &inside(&after));
    assert!(moved < 200, "as cold as before, but {moved} pixels differ");
}

/// Every ready-made screen shows in its panel as a game draws it.
#[test]
fn a_menu_shows_in_its_panel() {
    let _gpu = serial();
    let folder = Folder::new("menus");
    for (at, (_, text)) in game_ui::READY_MADE.iter().enumerate() {
        std::fs::write(folder.0.join(format!("menu{at}.bsui")), text).unwrap();
    }
    menu_screen::create(&folder.0, "empty.bsui").unwrap();
    let mut window = Window::open(&folder);
    window.screen.open_file("empty.bsui");
    window.settled();
    let empty = window.settled();
    keep(&empty, "menu empty");
    for (at, (name, _)) in game_ui::READY_MADE.iter().enumerate() {
        window.screen.open_file(&format!("menu{at}.bsui"));
        window.settled();
        let shown = window.settled();
        keep(&shown, &format!("menu {name}"));
        let drawn = changed(&empty, &shown);
        assert!(drawn > 5000, "{name}: only {drawn} pixels differ");
        assert_eq!(changed(&shown, &window.settled()), 0, "{name} stands still");
    }
}

#[test]
fn the_walkable_surfaces_show_over_the_picture() {
    let _gpu = serial();
    let folder = Folder::new("stage-navigation");
    let mut window = Window::open(&folder);
    let editor = &mut window.screen.session_mut().editor;
    let volume = editor.add_volume(Vec3::new(-3.0, 0.0, 4.0)).unwrap();
    editor
        .edit("Area", |tx| {
            tx.world().nav_areas.insert("mud".to_owned(), 4.0);
            Ok(())
        })
        .unwrap();
    editor
        .change_components("Area", None, &[volume], |_, parts| {
            if let Some(volume) = &mut parts.nav_volume {
                volume.area = Some("mud".to_owned());
            }
        })
        .unwrap();
    editor.add_volume(Vec3::new(3.0, 0.0, 4.0)).unwrap();
    let link = editor.add_link(Vec3::new(-2.0, 0.0, 7.0)).unwrap();
    let end = editor.link_end(link).unwrap() + DVec3::new(2.0, 0.0, 0.0);
    editor.set_link_end(link, end, 1).unwrap();
    let plain = window.settled();

    window.keys = vec![Key::P];
    window.frame();
    while !matches!(window.screen.navigation(), Some((_, false))) {
        std::thread::sleep(Duration::from_millis(5));
        window.frame();
    }
    let shown = window.settled();
    keep(&shown, "navigation");
    let (surfaces, _) = window.screen.navigation().expect("surfaces show");
    assert_eq!(surfaces.problem, None);
    assert!(!surfaces.drawing.triangles.is_empty());
    assert!(changed(&plain, &shown) > 5_000);

    window.keys = vec![Key::P];
    let gone = window.settled();
    assert!(changed(&plain, &gone) < 200, "only the menus differ");
}

#[test]
fn a_road_with_a_fence_shows_on_its_ground_as_it_is_changed() {
    let _gpu = serial();
    let folder = Folder::new("stage-paths");
    let mut window = Window::open(&folder);
    let session = window.screen.session_mut();
    let name = session.use_file("models/wall.glb", "Wall", 1).unwrap();
    let editor = &mut session.editor;
    // Hills far from the example game.
    let side = 81;
    let hill = |i: usize| {
        let [x, z] = [i % side, i / side].map(|n| n as f32 * 0.2);
        x.sin() * z.cos() * 1.5
    };
    let ground = Terrain {
        heightfield: Some(TerrainHeightfield {
            ncols: side,
            nrows: side,
            heights: (0..side * side).map(hill).collect(),
        }),
        ..Terrain::flat(160.0)
    };
    editor
        .edit("Ground", |tx| {
            *tx.terrain() = Some(ground);
            Ok(())
        })
        .unwrap();
    let places = [[-60.0, 45.0], [-35.0, 60.0], [-10.0, 45.0], [20.0, 55.0]];
    let places = editor.ground_at(places);
    let road = editor.add_path(NewPath::Road, &places).unwrap();
    window.screen.viewport_mut().camera.orbit([0.0, 30.0]);
    window.keys = vec![Key::F];
    window.frame();
    let made = |window: &mut Window| {
        window.frame();
        while window.screen.session().laying() {
            std::thread::sleep(Duration::from_millis(5));
            window.frame();
        }
        window.settled()
    };
    let plain = made(&mut window);
    keep(&plain, "road");
    let editor = &mut window.screen.session_mut().editor;
    editor
        .change_components("Fence", None, &[road], |_, parts| {
            let path = parts.path.as_mut().unwrap();
            path.width = 6.0;
            let mut fence = PathRow::new(InRow::Model(name.clone()), 3.0);
            (fence.side, fence.bend, fence.fit) = (4.0, true, true);
            (fence.size, fence.turn) = (0.5, 90.0);
            path.rows.push(fence);
        })
        .unwrap();
    let fence = made(&mut window);
    keep(&fence, "road with fence");
    assert!(changed(&plain, &fence) > 5_000);
    let screen = &window.screen;
    assert_eq!(screen.session().path_problems(), Vec::<String>::new());

    let editor = &mut window.screen.session_mut().editor;
    editor.undo();
    editor.undo();
    let bare = made(&mut window);
    keep(&bare, "without road");
    assert!(window.screen.session().editor.laid().things.is_empty());
    assert!(changed(&plain, &bare) > 5_000);
}

#[test]
fn the_cuts_of_a_wall_show_over_the_picture() {
    let _gpu = serial();
    let folder = Folder::new("stage-cuts");
    let mut window = Window::open(&folder);
    let editor = &mut window.screen.session_mut().editor;
    let wall = editor
        .objects()
        .find(|&id| editor.name(id) == Some("North wall"));
    let wall = wall.unwrap();
    editor.select([wall]);
    window.keys = vec![Key::F];
    window.frame();
    let plain = window.settled();
    let editor = &mut window.screen.session_mut().editor;
    editor
        .change_components("Breaks", None, &[wall], |_, parts| {
            let mut breakable = Breakable::new(BreakPattern::Chunks(30));
            (breakable.held, breakable.again) = (Held::Bottom, 4);
            parts.breakable = Some(breakable);
        })
        .unwrap();
    window.frame();
    while window.screen.cuts().is_none() {
        std::thread::sleep(Duration::from_millis(5));
        window.frame();
    }
    let shown = window.settled();
    keep(&shown, "cuts");
    let found = window.screen.cuts().unwrap().as_ref().unwrap();
    assert!(found.lines.len() > 100, "{} lines", found.lines.len());
    assert!(changed(&inside(&plain), &inside(&shown)) > 2_000);
}

#[test]
fn a_door_shows_how_far_it_opens_and_a_car_its_wheels() {
    let _gpu = serial();
    let folder = Folder::new("stage-moving");
    let mut window = Window::open(&folder);
    window.keys = vec![Key::F];
    let shapes = window.screen.session().shapes().clone();
    let editor = &mut window.screen.session_mut().editor;
    let door = 20;
    let mut body = Entity::new("Car", Components::default());
    // As long, wide and high as a car, whatever the model is.
    body.transform.translation = Vec3::new(4.0, 0.85, 1.0);
    body.transform.scale = Vec3::new(0.9, 0.2, 10.0);
    let Content::Own(parts) = &mut body.content else {
        unreachable!()
    };
    parts.model = Some(Model::new("door_model"));
    let car = editor.add(body).unwrap();
    editor.select([car]);
    let plain = window.settled();
    let editor = &mut window.screen.session_mut().editor;
    editor.make_vehicles(&shapes).unwrap();
    let shown = window.settled();
    keep(&shown, "car");
    assert!(changed(&inside(&plain), &inside(&shown)) > 1_000);

    let editor = &mut window.screen.session_mut().editor;
    let hinge = Guide {
        limits: Some([-100.0, 0.0]),
        ..Guide::new([0.0, 1.0, 0.0])
    };
    editor.select([door]);
    window.keys = vec![Key::F];
    let plain = window.settled();
    let editor = &mut window.screen.session_mut().editor;
    editor.join_selected(&shapes).unwrap();
    editor
        .change_components("Hinge", None, &[door], |_, parts| {
            if let Some(joint) = &mut parts.joint {
                joint.kind = JointKind::Hinge(hinge);
                joint.at = [-1.0, 0.0, 0.0];
            }
        })
        .unwrap();
    let shown = window.settled();
    keep(&shown, "hinge");
    assert!(changed(&inside(&plain), &inside(&shown)) > 500);
}

/// Green comes from its node, and without that it is red. No light falls on it.
const PAINT: &str = r#"{ "format": "material", "version": 1, "unlit": true,
    "nodes": [{ "id": 1, "kind": "color", "at": [-240, 0], "set": { "value": [0, 0.8, 0.02] } }],
    "output": { "at": [0, 0], "set": { "color": [0.8, 0, 0.02] }, "in": { "color": "1" } } }"#;

/// Things wear a material in the level and in the running game, and what its panel says counts in
/// both before it is saved.
#[test]
fn a_material_shows_in_the_level_and_changes_while_the_game_runs() {
    let _gpu = serial();
    let folder = Folder::new("material");
    std::fs::write(folder.0.join("paint.bsmat"), PAINT).unwrap();
    let mut window = Window::open(&folder);
    let count = |image: &Image| {
        let clear = |a: u8, b: u8, c: u8| a > 100 && b < a / 2 && c < a / 2;
        let all = inside(image).pixels;
        let green = all.iter().filter(|c| clear(c.g(), c.r(), c.b())).count();
        let red = all.iter().filter(|c| clear(c.r(), c.g(), c.b())).count();
        [green, red]
    };
    let [green, red] = count(&window.settled());
    let session = window.screen.session_mut();
    let asset = session.use_file("paint.bsmat", "Material", 1).unwrap();
    let ids: Vec<u64> = (session.editor.objects())
        .filter(|&id| session.editor.model(id).is_some())
        .collect();
    (session.editor)
        .change_components("Material", None, &ids, |_, parts| {
            if let Some(model) = &mut parts.model {
                // It is for all parts that have none of their own.
                model.materials.clear();
                model.materials.insert(String::new(), asset.clone());
            }
        })
        .unwrap();
    // Shaders are made on other threads. Until then things look as they did.
    let until = |window: &mut Window, what: &str, done: &dyn Fn([usize; 2]) -> bool| {
        let begin = std::time::Instant::now();
        loop {
            let image = window.frame();
            if done(count(&image)) {
                keep(&image, what);
                return;
            }
            let late = begin.elapsed() > Duration::from_secs(60);
            if late {
                keep(&image, "late");
            }
            assert!(!late, "{what}: {:?} pixels", count(&image));
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let is_green = move |[g, r]: [usize; 2]| g > green + 20_000 && r < red + 2_000;
    let is_red = move |[g, r]: [usize; 2]| r > red + 20_000 && g < green + 2_000;
    until(&mut window, "material in the level", &is_green);
    let still = window.settled();
    assert_eq!(changed(&still, &window.settled()), 0, "nothing moves");

    // Changed in its panel and not saved. The game begins with the file and gets this at once.
    window.screen.open_file("paint.bsmat");
    let command = |window: &mut Window, id: &str| {
        let Some(Editor::Material(panel)) = window.screen.editor_of("paint.bsmat") else {
            panic!("the material is open");
        };
        if id == "delete" {
            panel.choose(material_screen::Chosen::Nodes([1].into()));
        }
        panel.command(id);
        assert_eq!(panel.problem(), None);
    };
    window.settled();
    command(&mut window, "delete");
    keep(&window.settled(), "material panel");
    window.keys = vec![Key::F5];
    window.frame();
    until(&mut window, "material in the game", &is_red);
    let (game, _) = window.screen.game().expect("it runs");
    assert!(game.picture().models.iter().all(|m| m.dresses.len() == 1));
    command(&mut window, "undo");
    until(&mut window, "changed in the game", &is_green);
    command(&mut window, "redo");
    until(&mut window, "changed again in the game", &is_red);
    window.keys = vec![Key::F5];
    window.frame();
    assert!(window.screen.game().is_none());
    until(&mut window, "changed in the level", &is_red);
    command(&mut window, "undo");
    until(&mut window, "changed back in the level", &is_green);
}

/// The player walks aside, all red, and the door is gone.
const SCENE: &str = r#"{
  "format": "sequence", "version": 1, "length": 4,
  "roles": [
    {
      "name": "Player", "position": [3, 0.91, 6], "turn": [0, 90, 0],
      "clips": [{ "at": 0, "length": 4, "clip": "walk", "looping": true }]
    },
    { "name": "Door", "values": [{ "of": "visible", "parts": [0] }] }
  ]
}"#;

/// Where the 3D view is above an open cutscene: left, top, width and height.
const VIEW: [usize; 4] = [330, 110, 760, 300];

/// That part of the window.
fn view(image: &Image) -> Image {
    let [left, top, width, height] = VIEW;
    let rows = (top..top + height).map(|y| y * image.width + left);
    let pixels = rows.flat_map(|row| image.pixels[row..row + width].iter().copied());
    Image {
        width,
        height,
        pixels: pixels.collect(),
    }
}

/// What a cutscene says shows in the 3D view, and the level stays as it is.
#[test]
fn a_cutscene_shows_in_the_view() {
    let _gpu = serial();
    let folder = Folder::new("stage-cutscene");
    let mut level = LevelDocument::load_from_path(&folder.level()).unwrap();
    let nothing = r#"{ "format": "sequence", "version": 1, "length": 4 }"#;
    let painted = |look: &str, color: &str| {
        let values = format!(r#""values": [{{ "of": "{look}", "parts": {color} }}]"#);
        let roles = format!(r#""roles": [{{ "name": "Door", {values} }}]"#);
        format!(r#"{{ "format": "sequence", "version": 1, "length": 4, {roles} }}"#)
    };
    let (tint, glow) = (painted("tint", "[1, 0, 0]"), painted("glow", "[0, 4, 0]"));
    for (id, name, text) in [
        (90, "nothing", nothing),
        (91, "scene", SCENE),
        (92, "tint", &tint),
        (93, "glow", &glow),
    ] {
        let file = format!("{name}.bsseq");
        std::fs::write(folder.0.join(&file), text).unwrap();
        let asset = Asset::from_file(&folder.0, AssetKind::Sequence, &file).unwrap();
        level.assets.insert(name.to_owned(), asset);
        let mut scene = Sequence::new(name);
        scene.roles = [("Player".to_owned(), 3), ("Door".to_owned(), 20)].into();
        let parts = Components {
            sequence: Some(scene),
            ..Components::default()
        };
        level.entities.insert(id, Entity::new(name, parts));
    }
    level.save_to_path(&folder.level()).unwrap();
    let mut window = Window::open(&folder);
    window.settled();
    window.screen.open_file("nothing.bsseq");
    let before = window.settled();
    keep(&before, "cutscene with nothing");
    window.screen.open_file("scene.bsseq");
    let after = window.settled();
    keep(&after, "cutscene");
    let other = changed(&view(&before), &view(&after));
    assert!(other > 300, "somebody walks and the door is open: {other}");
    let editor = &window.screen.session().editor;
    assert!(!editor.is_dirty(), "the level is as it was");

    window.screen.open_file("nothing.bsseq");
    let back = window.settled();
    let other = changed(&view(&before), &view(&back));
    assert!(other < 20, "nothing is left of the other one: {other}");

    // Pixels in which one of red, green and blue is far above the others.
    let full_of = |image: &Image, one: usize| {
        let above = |pixel: &&Color32| {
            let parts = pixel.to_array();
            (0..3).all(|c| c == one || parts[one] > parts[c].saturating_add(60))
        };
        view(image).pixels.iter().filter(above).count()
    };
    for (look, color) in [("tint", 0), ("glow", 1)] {
        window.screen.open_file(&format!("{look}.bsseq"));
        let after = window.settled();
        keep(&after, &format!("cutscene with {look}"));
        let (was, is) = (full_of(&before, color), full_of(&after, color));
        assert!(is > was + 100, "{look} shows on the door: {was}, {is}");
    }
}

/// Halfway from one camera to another, with everything that covers the picture.
const FILM: &str = r#"{
  "format": "sequence", "version": 1, "length": 4,
  "roles": [
    {
      "name": "Player", "position": [[[0, -2], [1, 2]], 0.91, 6], "turn": [0, 90, 0],
      "clips": [{ "at": 0, "length": 4, "clip": "walk", "looping": true }]
    },
    { "name": "Door", "values": [{ "of": "visible", "parts": [0] }] },
    { "name": "High", "position": [0, 4, 11], "turn": [-15, 0, 0] },
    { "name": "Low", "position": [6, 2, 10], "turn": [0, 40, 0] }
  ],
  "cuts": [{ "at": 0, "camera": "High" }, { "at": 0.3, "camera": "Low", "blend": 0.4 }],
  "lines": [{ "at": 0, "length": 3, "who": "Guard", "text": "Who is there?" }],
  "fade": 0.3, "fade_color": [0, 0, 0.8], "bars": 0.2
}"#;

/// Mean colours of squares in the 3D view, from left to right and top to bottom.
fn squares(image: &Image) -> Vec<[i32; 3]> {
    const SIDE: usize = 8;
    let image = view(image);
    let (across, down) = (image.width / SIDE, image.height / SIDE);
    let mean = |square: usize| {
        let (x, y) = (square % across * SIDE, square / across * SIDE);
        let mut sum = [0; 3];
        for at in 0..SIDE * SIDE {
            let (x, y) = (x + at % SIDE, y + at / SIDE);
            let pixel = image.pixels[y * image.width + x].to_array();
            for (sum, part) in sum.iter_mut().zip(pixel) {
                *sum += i32::from(part);
            }
        }
        sum.map(|sum| sum / (SIDE * SIDE) as i32)
    };
    (0..across * down).map(mean).collect()
}

/// The picture that somebody works with is the one that players see.
#[test]
fn a_cutscene_looks_as_it_does_in_the_game() {
    let _gpu = serial();
    let folder = Folder::new("stage-film");
    // Nothing goes on but the cutscene.
    let level = std::fs::read_to_string(folder.level()).unwrap();
    let runs = |line: &&str| {
        !["script ", "param ", "override "]
            .iter()
            .any(|word| line.trim_start().starts_with(word))
    };
    let level: Vec<&str> = level.lines().filter(runs).collect();
    std::fs::write(folder.level(), level.join("\n") + "\n").unwrap();
    let mut level = LevelDocument::load_from_path(&folder.level()).unwrap();
    std::fs::write(folder.0.join("film.bsseq"), FILM).unwrap();
    let script = "function start() entity:play_sequence({ from = 0.5, speed = 0 }) end";
    std::fs::write(folder.0.join("scripts/film.luau"), script).unwrap();
    for (name, kind, file) in [
        ("film", AssetKind::Sequence, "film.bsseq"),
        ("film_script", AssetKind::Script, "scripts/film.luau"),
    ] {
        let asset = Asset::from_file(&folder.0, kind, file).unwrap();
        level.assets.insert(name.to_owned(), asset);
    }
    for id in [91, 92] {
        let parts = Components {
            camera: Some(Camera {
                fov: 60.0 - (id - 91) as f32 * 20.0,
                near: 0.1,
                far: 500.0,
                active: false,
                ..Camera::default()
            }),
            ..Components::default()
        };
        level
            .entities
            .insert(id, Entity::new(format!("Eye {id}"), parts));
    }
    let mut scene = Sequence::new("film");
    let roles = [("Player", 3), ("Door", 20), ("High", 91), ("Low", 92)];
    scene.roles = roles.map(|(role, id)| (role.to_owned(), id)).into();
    let parts = Components {
        sequence: Some(scene),
        script: Some(Script {
            asset: "film_script".to_owned(),
            params: BTreeMap::new(),
        }),
        ..Components::default()
    };
    level.entities.insert(90, Entity::new("Film", parts));
    level.save_to_path(&folder.level()).unwrap();

    let mut window = Window::open(&folder);
    window.settled();
    window.screen.open_file("film.bsseq");
    window.settled();
    let command = |window: &mut Window, id: &str| {
        let Some(Editor::Sequence(film)) = window.screen.editor_of("film.bsseq") else {
            panic!("the cutscene is open");
        };
        film.command(id);
        window.frame();
    };
    command(&mut window, "camera");
    let early = window.settled();
    for _ in 0..15 {
        command(&mut window, "step_on");
    }
    let mine = window.settled();
    keep(&mine, "film in the editor");
    window.keys = vec![Key::F5];
    let theirs = window.settled();
    keep(&theirs, "film in the game");
    let (game, _) = window.screen.game().expect("it runs");
    assert_eq!(game.world().screen().cover().bars, 0.2);
    let [early, mine, theirs] = [&early, &mine, &theirs].map(squares);
    let other = |a: &[[i32; 3]], b: &[[i32; 3]]| {
        let far = |(a, b): &(&[i32; 3], &[i32; 3])| (0..3).any(|c| (a[c] - b[c]).abs() > 10);
        a.iter().zip(b).filter(far).count() as f64 / a.len() as f64
    };
    let (moment, before) = (other(&mine, &theirs), other(&early, &theirs));
    assert!(
        moment < 0.03 && before > 0.3,
        "{moment} of the picture is not the same, {before} of an earlier one"
    );
}

#[test]
fn the_last_picture_stays_while_a_script_stands_still() {
    let _gpu = serial();
    let folder = Folder::new("stage-halted");
    let mut window = Window::open(&folder);
    let panels = window.screen.arrangement();
    window.keys = vec![Key::F5];
    window.settled();
    let player = "scripts/player.luau";
    window.screen.open_file(player);
    window.frame();
    let Some(Editor::Script(script)) = window.screen.editor_of(player) else {
        panic!("no script");
    };
    script.go_to(script_screen::Place::new(20, 0));
    window.frame();
    window.keys = vec![Key::F9];
    window.frame();
    // The game goes on in front, and stands still in the next step.
    window.screen.arrange(&panels).unwrap();
    let view = |window: &mut Window| {
        let mut image = inside(&window.frame());
        image.height = 380;
        image.pixels.truncate(image.width * image.height);
        image
    };
    view(&mut window);
    assert!(window.screen.stands_still());
    keep(&window.settled(), "halted-script");
    window.screen.arrange(&panels).unwrap();
    let still = view(&mut window);
    keep(&window.settled(), "halted-game");
    assert!(window.stage.picture().is_some());
    assert_eq!(changed(&still, &view(&mut window)), 0, "nothing moves");

    // One step later it looks almost the same, so this was the game and not something else.
    window.keys = vec![Key::F10];
    window.frame();
    window.screen.arrange(&panels).unwrap();
    let next = view(&mut window);
    assert!(window.screen.stands_still());
    assert_eq!(changed(&still, &next), 0, "still in the same step");
    window.keys = vec![Key::F5];
    window.frame();
    window.screen.arrange(&panels).unwrap();
    let next = view(&mut window);
    let differs = changed(&still, &next);
    assert!(differs < 20_000, "{differs}");
}
