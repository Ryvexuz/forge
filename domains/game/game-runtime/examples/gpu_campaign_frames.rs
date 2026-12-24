//! Render the routes of `campaign_frames` through the GPU and write the same stills.
//! Pass a new output directory, and optionally a width, a height and the scale to draw the scene
//! at. Runs at 60 images a second,
//! as the window does, so it also shows what play costs.
use game_runtime::play::gpu::GameCapture;
use game_runtime::play::{FIXED_DT, PlayableGame, builtin_campaign_levels};
use game_runtime::win32_game::InputState;
use mediaio::png::export_rgba_png_bytes;
use std::time::{Duration, Instant};
use std::{env, fs, io::Write, path::PathBuf, thread};

fn middle(samples: &mut [f64]) -> (f64, f64) {
    samples.sort_by(f64::total_cmp);
    let at = |share: usize| {
        samples
            .get(samples.len() * share / 100)
            .copied()
            .unwrap_or(f64::NAN)
    };
    (at(50), at(95))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let dir = PathBuf::from(args.first().ok_or("expected a new output directory")?);
    let side = |i: usize, default: u32| match args.get(i) {
        Some(text) => text.to_string_lossy().parse(),
        None => Ok(default),
    };
    let size = (side(1, 1920)?, side(2, 1080)?);
    fs::create_dir(&dir)?;
    let mut capture = GameCapture::new()?;
    gpu::require_named_adapter(&capture.adapter())?;
    if let Some(scale) = args.get(3) {
        capture.set_scale(scale.to_string_lossy().parse()?);
    }
    println!("{} | {}x{}", capture.adapter(), size.0, size.1);
    for (stage, level) in builtin_campaign_levels().iter().enumerate() {
        let mut game = PlayableGame::from_level(Some(level), false);
        let start = Instant::now();
        capture.draw(&mut game, size, true)?;
        let load = start.elapsed().as_secs_f64() * 1000.0;
        let (mut cpu, mut gpu, mut parts) = (Vec::new(), Vec::new(), [0.0; 4]);
        let mut next = Instant::now();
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
            next += Duration::from_secs_f64(1.0 / 60.0);
            if matches!(frame, 0 | 30 | 59) {
                let image = capture.capture(&mut game, size, true)?;
                let png = export_rgba_png_bytes(image.width, image.height, &image.rgba)?;
                fs::File::create_new(dir.join(format!("stage-{}-{frame:02}.png", stage + 1)))?
                    .write_all(&png)?;
                next = Instant::now();
            } else {
                let start = Instant::now();
                capture.draw(&mut game, size, true)?;
                cpu.push(start.elapsed().as_secs_f64() * 1000.0);
            }
            if let Some(times) = capture.take_gpu_times() {
                gpu.push(times.total_ms);
                let each = [
                    times.shadow_ms,
                    times.depth_ms,
                    times.scene_ms,
                    times.post_ms,
                ];
                for (sum, ms) in parts.iter_mut().zip(each) {
                    *sum += ms;
                }
            }
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        let [shadow, depth, scene, post] = parts.map(|sum| sum / gpu.len().max(1) as f64);
        let ((cpu_mid, cpu_high), (gpu_mid, gpu_high)) = (middle(&mut cpu), middle(&mut gpu));
        println!(
            "stage {} | load {load:.0} ms | CPU median {cpu_mid:.2} p95 {cpu_high:.2} ms | GPU median {gpu_mid:.2} p95 {gpu_high:.2} ms (shadow {shadow:.2}, depth {depth:.2}, scene {scene:.2}, post {post:.2}) | {:?}",
            stage + 1,
            capture.stats()
        );
    }
    Ok(())
}
