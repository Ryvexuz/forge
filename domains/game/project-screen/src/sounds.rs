//! Pictures of sounds: how loud they are from the beginning to the end.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use game_audio::{AudioLimits, load_file};

use crate::shrink::Small;

/// Enough for music of a quarter of an hour, which is read one at a time.
const LIMITS: AudioLimits = AudioLimits {
    max_file_bytes: 256 << 20,
    max_decoded_bytes: 384 << 20,
    max_duration_secs: 3600.0,
    max_frames: 192_000 * 3600,
    ..AudioLimits::for_memory()
};
/// Files with more bytes than this are read one at a time.
const LARGE: u64 = 2 << 20;
/// Clear on dark and on light ground.
const COLOR: [u8; 3] = [74, 158, 214];

/// Draws the sound file at `path`, half as high as wide.
pub fn small(path: &Path, edge: usize) -> Result<Small, String> {
    static ONE: Mutex<()> = Mutex::new(());
    let bytes = path.metadata().map_err(|e| e.to_string())?.len();
    let _alone = (bytes > LARGE).then(|| ONE.lock().unwrap_or_else(PoisonError::into_inner));
    let sound = load_file(path, &LIMITS).map_err(|e| e.to_string())?;
    let channels = usize::from(sound.channels()).max(1);
    Ok(draw(sound.samples(), channels, edge))
}

/// Every column covers all samples of its time, so that a short click shows as well.
fn draw(samples: &[f32], channels: usize, edge: usize) -> Small {
    let size = [edge, edge / 2];
    let frames = samples.len() / channels;
    let mut rgba = vec![0; size[0] * size[1] * 4];
    for x in 0..size[0] {
        let start = x * frames / size[0];
        let end = ((x + 1) * frames).div_ceil(size[0]).max(start);
        let piece = &samples[start * channels..(end * channels).min(samples.len())];
        let (low, high) = (piece.iter()).fold((0.0_f32, 0.0_f32), |(low, high), &sample| {
            (low.min(sample), high.max(sample))
        });
        // From the top. Even silence has a line of one pixel.
        let middle = size[1] as f32 / 2.0;
        let top = middle - (high.min(1.0) * middle).max(0.5);
        let bottom = middle + (-low.max(-1.0) * middle).max(0.5);
        for y in 0..size[1] {
            let covered = (bottom.min(y as f32 + 1.0) - top.max(y as f32)).clamp(0.0, 1.0);
            let at = (y * size[0] + x) * 4;
            rgba[at..at + 3].copy_from_slice(&COLOR);
            rgba[at + 3] = (covered * 255.0).round() as u8;
        }
    }
    Small { size, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How high it is there. A row that is half covered is not exactly half in eight bits.
    fn column(small: &Small, x: usize) -> f32 {
        let rows = 0..small.size[1];
        let alpha = rows.map(|y| f32::from(small.rgba[(y * small.size[0] + x) * 4 + 3]));
        (alpha.sum::<f32>() / 255.0 * 100.0).round() / 100.0
    }

    #[test]
    fn it_is_as_high_as_the_sound_is_loud() {
        // Silence, then half as loud as possible, then as loud as possible, on the right only.
        let mut samples = Vec::new();
        for level in [0.0, 0.5, 1.0] {
            for n in 0..1000 {
                samples.extend([0.0, if n % 2 == 0 { level } else { -level }]);
            }
        }
        let small = draw(&samples, 2, 96);
        assert_eq!(small.size, [96, 48]);
        assert_eq!([10, 50, 90].map(|x| column(&small, x)), [1.0, 24.0, 48.0]);
    }

    #[test]
    fn a_click_shows_and_so_does_nothing_at_all() {
        let mut samples = vec![0.0; 480_000];
        samples[240_000] = 1.0;
        let small = draw(&samples, 1, 64);
        let loud: Vec<usize> = (0..64).filter(|&x| column(&small, x) > 2.0).collect();
        assert_eq!(loud, [32]);
        assert_eq!(column(&draw(&[], 2, 64), 5), 1.0);
        // Fewer samples than columns.
        assert_eq!(column(&draw(&[1.0], 1, 64), 63), 16.5);
    }
}
