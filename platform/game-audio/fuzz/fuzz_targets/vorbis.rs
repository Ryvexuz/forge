#![no_main]

use std::io::Write;

use game_audio::{load_file, AudioLimits};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let dir = std::env::temp_dir();
    let path = dir.join(format!("game_audio_fuzz_vorbis_{}", std::process::id()));
    if let Ok(mut file) = std::fs::File::create(&path) {
        let _ = file.write_all(data);
        let _ = load_file(&path, &AudioLimits::for_memory());
    }
    let _ = std::fs::remove_file(&path);
});
