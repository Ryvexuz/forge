//! Small projects on disk and a gamepad to play them with.

use std::fs;
use std::path::{Path, PathBuf};

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, STEP};
use game_script::GameHost as _;
use live_link::level_document::{Asset, AssetKind};
use window_input::desktop::DesktopEvent;
use window_input::events::{GamepadAxis, GamepadButton};

/// A folder that is gone when the test is over.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("forge-world-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn write(&self, path: &str, data: &[u8]) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    /// Adds a level with the files that `assets` names, which have to be there already.
    pub fn level(&self, name: &str, assets: &[(&str, &str)], body: &str) -> PathBuf {
        let mut text = format!("BSLEVEL 2\nlevel \"{name}\"\n");
        for (asset, path) in assets {
            let ending = path.rsplit_once('.').unwrap().1;
            let kind = AssetKind::ALL
                .into_iter()
                .find(|k| k.extensions().contains(&ending));
            let kind = kind.unwrap();
            let Asset { sha256, bytes, .. } = Asset::from_file(&self.0, kind, path).unwrap();
            text += &format!(
                "asset {asset} {} \"{path}\"\nsha256 {sha256}\nbytes {bytes}\n",
                kind.as_str()
            );
        }
        self.write(&format!("levels/{name}.bslevel"), (text + body).as_bytes());
        self.0.join(format!("levels/{name}.bslevel"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A model file of its description and its numbers.
pub fn glb(json: &str, data: &[u8]) -> Vec<u8> {
    let mut json = json.to_owned();
    while !json.len().is_multiple_of(4) {
        json.push(' ');
    }
    let word = |value: usize| (value as u32).to_le_bytes();
    let mut out = b"glTF".to_vec();
    out.extend(word(2));
    out.extend(word(28 + json.len() + data.len()));
    out.extend(word(json.len()));
    out.extend(b"JSON");
    out.extend(json.as_bytes());
    out.extend(word(data.len()));
    out.extend(b"BIN\0");
    out.extend(data);
    out
}

/// A cube one metre wide around its origin, each face with its own corners and the whole picture.
/// The faces along x are red, along y green and along z blue. `faces` of the six are there.
pub fn cube(faces: usize) -> Vec<u8> {
    let (mut positions, mut normals, mut uvs) = (Vec::new(), Vec::new(), Vec::new());
    let (mut colors, mut indices) = (Vec::new(), Vec::new());
    for face in 0..faces {
        let (axis, side) = (face / 2, if face % 2 == 0 { 1.0 } else { -1.0_f32 });
        let base = positions.len() as u16;
        for (u, v) in [(0.0_f32, 0.0_f32), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let mut at = [0.0; 3];
            at[axis] = side * 0.5;
            at[(axis + 1) % 3] = (u - 0.5) * side;
            at[(axis + 2) % 3] = v - 0.5;
            let (mut normal, mut color) = ([0.0; 3], [0.0; 3]);
            (normal[axis], color[axis]) = (side, 1.0);
            positions.push(at);
            normals.push(normal);
            colors.push(color);
            uvs.push([u, v]);
        }
        indices.extend([0, 1, 2, 0, 2, 3].map(|i| base + i));
    }
    let count = positions.len();
    let floats = |list: &[[f32; 3]]| -> Vec<u8> {
        let all = list.iter().flatten();
        all.flat_map(|v| v.to_le_bytes()).collect()
    };
    let mut data = floats(&positions);
    data.extend(floats(&normals));
    data.extend(floats(&colors));
    data.extend(uvs.iter().flatten().flat_map(|v: &f32| v.to_le_bytes()));
    data.extend(indices.iter().flat_map(|v| v.to_le_bytes()));
    let (threes, twos) = (count * 12, count * 8);
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"COLOR_0":2,"TEXCOORD_0":3}},"indices":4}}]}}],
"accessors":[{{"bufferView":0,"componentType":5126,"count":{count},"type":"VEC3","min":[-0.5,-0.5,-0.5],"max":[0.5,0.5,0.5]}},
{{"bufferView":1,"componentType":5126,"count":{count},"type":"VEC3"}},{{"bufferView":2,"componentType":5126,"count":{count},"type":"VEC3"}},
{{"bufferView":3,"componentType":5126,"count":{count},"type":"VEC2"}},{{"bufferView":4,"componentType":5123,"count":{},"type":"SCALAR"}}],
"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{threes}}},{{"buffer":0,"byteOffset":{threes},"byteLength":{threes}}},
{{"buffer":0,"byteOffset":{},"byteLength":{threes}}},{{"buffer":0,"byteOffset":{},"byteLength":{twos}}},
{{"buffer":0,"byteOffset":{},"byteLength":{}}}],"buffers":[{{"byteLength":{}}}]}}"#,
        indices.len(),
        threes * 2,
        threes * 3,
        threes * 3 + twos,
        indices.len() * 2,
        data.len(),
    );
    glb(&json, &data)
}

pub fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

pub fn key_and_door() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../platform/game-script/examples/key_and_door")
}

pub fn start(level: &Path) -> Game {
    Game::new(Project::open(level).unwrap(), GameOptions::default()).unwrap()
}

pub fn position(game: &Game, name: &str) -> Vec3 {
    let world = game.world();
    let id = world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no {name}"));
    world.transform(id).unwrap().translation
}

/// One step and one frame, in which no script may fail.
pub fn step(game: &mut Game) {
    assert_eq!(game.frame(STEP).unwrap(), 1);
    let faults = game.take_faults();
    assert!(faults.is_empty(), "{}", faults[0]);
}

pub fn wait(game: &mut Game, steps: usize) {
    for _ in 0..steps {
        step(game);
    }
}

pub fn stick(game: &mut Game, x: f32, y: f32) {
    for (axis, value) in [(GamepadAxis::LeftX, x), (GamepadAxis::LeftY, y)] {
        game.event(&DesktopEvent::GamepadAxis {
            gamepad: 1,
            axis,
            value: (value * 32767.0) as i16,
            normalized: value,
            t0_us: 0,
        });
    }
}

pub fn tap(game: &mut Game, button: GamepadButton) {
    for down in [true, false] {
        game.event(&DesktopEvent::GamepadButton {
            gamepad: 1,
            button,
            down,
            t0_us: 0,
        });
    }
}

pub fn key(vk: usize, down: bool) -> DesktopEvent {
    if down {
        DesktopEvent::KeyDown {
            vk,
            is_repeat: false,
            ctrl: false,
            shift: false,
            t0_us: 0,
        }
    } else {
        DesktopEvent::KeyUp { vk }
    }
}
