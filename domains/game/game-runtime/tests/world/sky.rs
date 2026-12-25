//! Pictures around a level.
use crate::support::{Folder, start, wait};
use game_runtime::world::Show;
use gpu::scene::SceneCapture;

#[test]
fn an_hdr_sky_gives_more_light_than_white() {
    let folder = Folder::new("hdr-sky");
    // Four in each channel, everywhere.
    let mut hdr = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 8 +X 16\n".to_vec();
    hdr.extend([128, 128, 128, 131].repeat(8 * 16));
    folder.write("bright.hdr", &hdr);
    let white = mediaio::png::export_rgba_png_bytes(16, 8, &[255; 16 * 8 * 4]).unwrap();
    folder.write("white.png", &white);
    let mut capture = SceneCapture::new().unwrap();
    let mut show = Show::default();
    let [bright, white] = ["bright.hdr", "white.png"].map(|picture| {
        let level = folder.level(
            "sky",
            &[("around", picture)],
            "world\n  sky-ambient 0.3\n  sky-texture around\n\
             terrain\n  size 40\n  heights 2 2\n  row 0 0 0\n  row 1 0 0\n\
             entity 1 \"Camera\"\n  position 0 4 0\n  rotation-degrees -90 0 0\n  camera fov 60 near 0.1 far 100\n",
        );
        let mut game = start(&level);
        wait(&mut game, 2);
        show.sync(&game, capture.renderer_mut()).unwrap();
        let image = show.frame(&game.picture(), 0.0, |frame| capture.capture(frame, 64, 64));
        assert_eq!(show.take_notes(), [""; 0]);
        // From what a screen shows back to light.
        let [_, green, _] = image.unwrap().pixel(32, 32);
        (f32::from(green) / 255.0).powf(2.2)
    });
    assert!((2.5..5.0).contains(&(bright / white)), "{bright} {white}");
}
