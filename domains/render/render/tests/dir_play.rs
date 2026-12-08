//! The directory player reads `manifest.txt` and only the frames it names.

use render::{
    frame_name, parse_gltf_manifest, play_gltf_directory, AntiAlias, Camera, DirPlayError,
    GltfPlay, ImageLight, PbrLight, Vec3, GLTF_REPLAY_HEADER, GLTF_REPLAY_MAX_FRAMES,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

struct Temp {
    path: PathBuf,
}

impl Temp {
    fn new() -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir()
            .join(format!("bsw-dir-play-{n}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Temp { path }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn triangle() -> Vec<u8> {
    fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/triangle.gltf"
    ))
    .unwrap()
}

fn blue_triangle() -> Vec<u8> {
    let text = String::from_utf8(triangle()).unwrap();
    let next = text.replace(
        "\"baseColorFactor\": [0.8, 0.1, 0.1, 1]",
        "\"baseColorFactor\": [0.05, 0.05, 0.9, 1]",
    );
    assert_ne!(text, next, "the fixture colour was not replaced");
    next.into_bytes()
}

fn manifest(frames: u32, structure: &str) -> String {
    format!("{GLTF_REPLAY_HEADER}\ndt 0.01\nframes {frames}\nnodes 8\nstructure {structure}\n")
}

fn write_dir(dir: &Path, frames: &[(u32, &[u8])], text: &str) {
    fs::write(dir.join("manifest.txt"), text).unwrap();
    for (index, bytes) in frames {
        fs::write(dir.join(frame_name(*index)), bytes).unwrap();
    }
}

fn play_of() -> GltfPlay<'static> {
    // The fixture triangle sits near (1.5, 2.5, 0) with a +Z normal. This camera looks at it
    // from +Z. The static lives for the whole test process.
    use std::sync::OnceLock;
    static CAM: OnceLock<Camera> = OnceLock::new();
    let camera = CAM.get_or_init(|| {
        let position = Vec3::new(1.5, 2.5, 4.0);
        let target = Vec3::new(1.5, 2.5, 0.0);
        let f = (target - position).normalize_recip();
        Camera {
            position,
            yaw: f.x.atan2(-f.z),
            pitch: f.y.asin(),
            fov_y: 50f32.to_radians(),
            aspect: 1.0,
            near: 0.1,
            far: 50.0,
            move_speed: 1.0,
            turn_speed: 1.0,
        }
    });
    GltfPlay {
        camera,
        width: 64,
        height: 64,
        light: PbrLight {
            to_light: Vec3::new(0.0, 0.2, 1.0),
            color: [6.0, 6.0, 6.0],
        },
        image: ImageLight::constant([0.2, 0.2, 0.2]),
        shadow: None,
        pcf_radius: 0,
        background_srgb: 0x0020_2430,
        exposure: 1.0,
        aa: AntiAlias::None,
    }
}

fn painted(fb: &render::Framebuffer, background: u32) -> usize {
    fb.pixels().iter().filter(|p| **p != background).count()
}

#[test]
fn manifest_accepts_the_exporter_shape() {
    let m = parse_gltf_manifest(&manifest(3, "cube")).unwrap();
    assert_eq!(m.frames, 3);
    assert_eq!(m.nodes, 8);
    assert_eq!(m.structure, "cube");
    assert!((m.dt - 0.01).abs() < 1e-12);
}

#[test]
fn manifest_rejects_a_bad_file() {
    let cases = [
        ("", "empty"),
        (
            "gltf-replay 1\r\ndt 0.01\nframes 1\nnodes 8\nstructure cube\n",
            "carriage",
        ),
        (
            "gltf-replay 2\ndt 0.01\nframes 1\nnodes 8\nstructure cube\n",
            "first record",
        ),
        (
            "gltf-replay 1\nframes 1\ndt 0.01\nnodes 8\nstructure cube\n",
            "expected `dt`",
        ),
        (
            "gltf-replay 1\ndt 0\nframes 1\nnodes 8\nstructure cube\n",
            "greater than 0",
        ),
        (
            "gltf-replay 1\ndt 0.01\nframes 0\nnodes 8\nstructure cube\n",
            "at least 1",
        ),
        (
            &format!(
                "{GLTF_REPLAY_HEADER}\ndt 0.01\nframes {}\nnodes 8\nstructure cube\n",
                GLTF_REPLAY_MAX_FRAMES + 1
            ),
            "above",
        ),
        (
            "gltf-replay 1\ndt 0.01\nframes 1\nnodes 0\nstructure cube\n",
            "nodes",
        ),
        (
            "gltf-replay 1\ndt 0.01\nframes 1\nnodes 8\nstructure ../cube\n",
            "token",
        ),
        (
            "gltf-replay 1\ndt 0.01\nframes 1\nnodes 8\nstructure cube\nextra\n",
            "5 records",
        ),
        (
            "gltf-replay 1\ndt 0.01\nframes 1\nnodes 8\nstructure cube\n\n",
            "blank",
        ),
    ];
    for (text, needle) in cases {
        let err = parse_gltf_manifest(text).unwrap_err();
        let shown = err.to_string();
        assert!(shown.contains(needle), "{shown} does not contain {needle}");
    }
}

#[test]
fn player_draws_listed_frames_and_ignores_a_later_file() {
    let dir = Temp::new();
    let red = triangle();
    let blue = blue_triangle();
    write_dir(
        &dir.path,
        &[(0, red.as_slice()), (1, blue.as_slice())],
        &manifest(1, "skin"),
    );
    // A longer run's leftover. Opening it would fail the parse, or change the picture.
    fs::write(dir.path.join(frame_name(1)), b"this is not glTF").unwrap();
    let played = play_gltf_directory(&dir.path, &play_of()).unwrap();
    assert_eq!(played.frames.len(), 1);
    assert_eq!(
        played.manifest.nodes, 8,
        "nodes is the manifest's count, not the mesh's"
    );
    assert_eq!(played.manifest.structure, "skin");
    let painted_n = painted(&played.frames[0], 0x0020_2430);
    assert!(painted_n > 0, "the triangle did not land on any pixel");

    let alone = Temp::new();
    write_dir(&alone.path, &[(0, red.as_slice())], &manifest(1, "skin"));
    let other = play_gltf_directory(&alone.path, &play_of()).unwrap();
    assert_eq!(played.frames[0].pixels(), other.frames[0].pixels());
}

#[test]
fn two_listed_frames_are_different_pictures() {
    let dir = Temp::new();
    let red = triangle();
    let blue = blue_triangle();
    write_dir(
        &dir.path,
        &[(0, red.as_slice()), (1, blue.as_slice())],
        &manifest(2, "beams"),
    );
    let played = play_gltf_directory(&dir.path, &play_of()).unwrap();
    assert_eq!(played.frames.len(), 2);
    assert_ne!(played.frames[0].pixels(), played.frames[1].pixels());
    assert!(painted(&played.frames[1], 0x0020_2430) > 0);
}

#[test]
fn a_missing_listed_frame_is_an_error_and_not_a_partial_play() {
    let dir = Temp::new();
    let red = triangle();
    write_dir(&dir.path, &[(0, red.as_slice())], &manifest(2, "cube"));
    let err = play_gltf_directory(&dir.path, &play_of()).unwrap_err();
    assert_eq!(err, DirPlayError::MissingFrame { index: 1 });
    assert!(err.to_string().contains("frame_000001.gltf"));
}

#[test]
fn a_bad_listed_frame_names_its_index() {
    let dir = Temp::new();
    write_dir(
        &dir.path,
        &[(0, b"not json".as_slice())],
        &manifest(1, "mesh"),
    );
    let err = play_gltf_directory(&dir.path, &play_of()).unwrap_err();
    match err {
        DirPlayError::Frame { index, reason } => {
            assert_eq!(index, 0);
            assert!(!reason.is_empty());
        }
        other => panic!("expected a frame error, got {other}"),
    }
}

#[test]
fn a_file_path_is_not_a_directory() {
    let dir = Temp::new();
    let file = dir.path.join("not-a-dir");
    fs::write(&file, b"x").unwrap();
    let err = play_gltf_directory(&file, &play_of()).unwrap_err();
    assert!(matches!(err, DirPlayError::Io(_)), "{err}");
}

#[test]
fn a_render_refusal_is_render_not_a_frame_load_error() {
    let dir = Temp::new();
    let red = triangle();
    write_dir(&dir.path, &[(0, red.as_slice())], &manifest(1, "cube"));
    let mut play = play_of();
    play.pcf_radius = 5;
    let err = play_gltf_directory(&dir.path, &play).unwrap_err();
    match err {
        DirPlayError::Render(reason) => {
            assert!(reason.contains("frame 0"), "{reason}");
            assert!(reason.contains("above 4"), "{reason}");
        }
        other => panic!("expected Render, got {other}"),
    }
}
