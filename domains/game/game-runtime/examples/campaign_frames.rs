//! Render the same three game routes for visual inspection and frame timing.
//! Pass a new output directory. Rendering excludes setup, simulation and PNG I/O.
use game_runtime::play::{FIXED_DT, PlayableGame, builtin_campaign_levels};
use game_runtime::win32_game::InputState;
use mediaio::png::export_rgba_png_bytes;
use std::{env, fs, io::Write, path::PathBuf, time::Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(
        env::args_os()
            .nth(1)
            .ok_or("expected a new output directory")?,
    );
    fs::create_dir(&dir)?;
    let (w, h) = (1280, 720);
    let mut pixels = vec![0; w * h * 4];
    for (stage, level) in builtin_campaign_levels().iter().enumerate() {
        let mut game = PlayableGame::from_level(Some(level), false);
        game.render_frame(&mut pixels, w, h);
        let mut samples = Vec::new();
        for frame in 0..60 {
            if frame != 0 {
                let input = InputState {
                    forward: true,
                    cam_right: frame > 30,
                    jump: frame == 18,
                    ..Default::default()
                };
                game.step(&input, FIXED_DT);
            }
            let start = Instant::now();
            game.render_frame(&mut pixels, w, h);
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
            if matches!(frame, 0 | 30 | 59) {
                let mut rgba = pixels.clone();
                for pixel in rgba.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                let png = export_rgba_png_bytes(w as u32, h as u32, &rgba)?;
                fs::File::create_new(dir.join(format!("stage-{}-{frame:02}.png", stage + 1)))?
                    .write_all(&png)?;
            }
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "stage {} | 1280x720 | 60 renders | median {:.2} ms | p95 {:.2} ms | max {:.2} ms",
            stage + 1,
            (samples[29] + samples[30]) * 0.5,
            samples[56],
            samples[59]
        );
    }
    Ok(())
}
