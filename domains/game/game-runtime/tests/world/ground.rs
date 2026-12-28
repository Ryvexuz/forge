//! What the ground of a level looks like.
use crate::support::{Folder, start, wait};
use game_runtime::world::Show;
use gpu::scene::SceneCapture;

/// Pixels in the middle of the left and the right half, seen from above.
fn halves(capture: &mut SceneCapture, folder: &Folder, light: &str, layers: &str) -> [[f32; 3]; 2] {
    let (halves, notes) = noted(capture, folder, light, layers);
    assert_eq!(notes, [""; 0]);
    halves
}

/// The same with what the level has to say about it.
fn noted(
    capture: &mut SceneCapture,
    folder: &Folder,
    light: &str,
    layers: &str,
) -> ([[f32; 3]; 2], Vec<String>) {
    let files = [
        ("paint", "paint.png"),
        ("leaning", "leaning.png"),
        ("even", "even.png"),
    ];
    let level = folder.level(
        "ground",
        &files,
        &format!(
            "world\n  {light}\nterrain\n  size 40\n{layers}  mix 2 2\n  \
             mix-row 0 ff0000ff\n  mix-row 1 ff0000ff\n  heights 2 2\n  row 0 0 0\n  row 1 0 0\n\
             entity 1 \"Camera\"\n  position 0 10 0\n  rotation-degrees -90 0 0\n  \
             camera fov 90 near 0.1 far 100\n"
        ),
    );
    let mut game = start(&level);
    wait(&mut game, 2);
    let mut show = Show::default();
    show.sync(&game, capture.renderer_mut()).unwrap();
    let image = show.frame(&game.picture(), 0.0, |frame| capture.capture(frame, 96, 64));
    let image = image.unwrap();
    let halves = [2, 93].map(|x| image.pixel(x, 32).map(f32::from));
    (halves, show.take_notes())
}

#[test]
fn layers_of_ground_show_their_own_pictures_and_colours() {
    let folder = Folder::new("ground-layers");
    let picture = |name: &str, texel: [u8; 4]| {
        let png = mediaio::png::export_rgba_png_bytes(4, 4, &texel.repeat(16)).unwrap();
        folder.write(name, &png);
    };
    picture("paint.png", [220, 30, 30, 255]);
    picture("leaning.png", [215, 128, 215, 255]);
    picture("even.png", [128, 128, 255, 255]);
    let mut capture = SceneCapture::new().unwrap();
    let mut look = |light: &str, layers: &str| halves(&mut capture, &folder, light, layers);
    let sky = "sky-ambient 0.3";

    let blue = "  layer Sand tile 3 color 0.05 0.05 0.7\n";
    let plain = format!("  layer Clay tile 2 texture paint\n{blue}");
    let [left, right] = look(sky, &plain);
    assert_eq!(
        look(sky, &plain),
        [left, right],
        "the first picture is like the next"
    );
    // The mix goes evenly from one side of the level to the other. Here one side has 4.5 times as
    // much red as the other and the other 5.7 times as much blue, which is about twice in the
    // numbers of a picture. The sky is blue, so red and blue of one place say less.
    let both = format!("{left:?} {right:?}");
    assert!(left[0] > 1.7 * right[0], "{both}");
    assert!(right[2] > 1.7 * left[2], "{both}");

    // Relief that is even changes nothing. One that leans by 45 degrees to the right turns away from
    // a sun that stands on the left, 53 degrees high: 0.14 of its light arrives, not 0.8.
    let relief =
        |normal: &str| format!("  layer Clay tile 2 texture paint normal {normal}\n{blue}");
    let sun = "sky-ambient 0.02\n  sun 0.6 -0.8 0 color 1 1 1 intensity 2";
    let [plain, even, leaning] =
        [plain, relief("even"), relief("leaning")].map(|layers| look(sun, &layers)[0]);
    let gap = |k: usize| (even[k] - plain[k]).abs();
    assert!((0..3).all(|k| gap(k) <= 1.0), "{even:?} {plain:?}");
    // The share of light is 5.7 times as large, which is about twice in the numbers of a picture.
    assert!(even[0] > 1.7 * leaning[0], "{even:?} {leaning:?}");
}

/// It may only show when the picture is unpacked, for its size can still be read.
#[test]
fn a_layer_with_a_damaged_picture_is_named_and_shows_the_rest() {
    let folder = Folder::new("ground-damaged");
    let png = |texel: [u8; 4]| {
        mediaio::png::export_rgba_png_bytes(64, 64, &texel.repeat(64 * 64)).unwrap()
    };
    folder.write("paint.png", &png([220, 30, 30, 255]));
    folder.write("even.png", &png([128, 128, 255, 255]));
    let mut damaged = png([128, 128, 255, 255]);
    damaged[40..].fill(7);
    folder.write("leaning.png", &damaged);
    let mut capture = SceneCapture::new().unwrap();
    let mut look = |normal: &str| {
        let layers = format!(
            "  layer Clay tile 2 texture paint{normal}\n  layer Sand tile 3 color 0.05 0.05 0.7\n"
        );
        noted(&mut capture, &folder, "sky-ambient 0.3", &layers)
    };
    let (plain, notes) = look("");
    assert_eq!(notes, [""; 0]);
    let (rest, notes) = look(" normal leaning");
    assert_eq!(rest, plain);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("the ground `Clay`"), "{notes:?}");
}
