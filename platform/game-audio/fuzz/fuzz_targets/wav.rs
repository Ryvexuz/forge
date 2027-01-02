#![no_main]

use game_audio::{load_wav_bytes, AudioLimits};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = load_wav_bytes(data, &AudioLimits::for_memory());
});
