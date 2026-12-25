//! What the ground of a level looks like.
use crate::support::{Folder, start, wait};
use game_runtime::world::Show;
use gpu::scene::SceneCapture;

/// Pixels in the middle of the left and the right half, seen from above.
fn halves(capture: &mut SceneCapture, folder: &Folder, layers: &str) -> [[f32; 3]; 2] {
    let files = [
        ("paint", "paint.png"),
        ("leaning", "leaning.png"),
        ("even", "even.png"),
    ];
    let level = folder.level(
        "ground",
        &files,
        &format!(
            "world\n  sky-ambient 0.3\nterrain\n  size 40\n{layers}  mix 2 2\n  \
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
    assert_eq!(show.take_notes(), [""; 0]);
    let image = image.unwrap();
    [2, 93].map(|x| image.pixel(x, 32).map(f32::from))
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
    let mut look = |layers: &str| halves(&mut capture, &folder, layers);

    let blue = "  layer Sand tile 3 color 0.05 0.05 0.7\n";
    let [left, right] = look(&format!("  layer Clay tile 2 texture paint\n{blue}"));
    // The mix goes evenly from one side of the level to the other. Here one side has 4.5 times as
    // much red as the other and the other 5.7 times as much blue, which is about twice in the
    // numbers of a picture. The sky is blue, so red and blue of one place say less.
    let both = format!("{left:?} {right:?}");
    assert!(left[0] > 1.7 * right[0], "{both}");
    assert!(right[2] > 1.7 * left[2], "{both}");

    // Relief that leans to one side catches another share of the sun.
    let relief =
        |normal: &str| format!("  layer Clay tile 2 texture paint normal {normal}\n{blue}");
    let [even, leaning] = ["even", "leaning"].map(|normal| look(&relief(normal))[0]);
    assert!((even[0] - left[0]).abs() < 2.0, "{even:?} {left:?}");
    assert!((leaning[0] - even[0]).abs() > 8.0, "{leaning:?} {even:?}");
}
