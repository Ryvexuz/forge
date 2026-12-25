//! Live audio output bridge built on `platform/audio-device`.
//!
//! On Linux and Windows, opens `audio_device::backend::Playback` (SDL3) directly on the dedicated
//! `game-audio-output` owner thread (satisfying SDL3's single-owner-thread contract) and feeds
//! it fixed-size blocks rendered by [`Mixer`]. Dropping [`LiveOutput`] signals shutdown and
//! joins the thread cleanly without leaking audio resources or panicking.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

use crate::error::AudioError;
use crate::mixer::Mixer;

/// Live real-time output stream driving a [`Mixer`] through `platform/audio-device`.
pub struct LiveOutput {
    stop_flag: Arc<AtomicBool>,
    device_lost: Arc<AtomicBool>,
    /// How far the mixer has come.
    frame: Arc<AtomicU64>,
    /// The loudest sample since someone asked, as the bits of a number that is not negative. Those
    /// are in the same order as the numbers.
    peak: Arc<AtomicU32>,
    handle: Option<JoinHandle<()>>,
}

impl LiveOutput {
    /// Starts live playback using `platform/audio-device` (`SDL3` on Linux and Windows).
    ///
    /// Note: Never call this from automated tests unless `SDL_AUDIO_DRIVER=dummy` is intentionally
    /// configured; use offline [`crate::engine::AudioEngine::new_offline`] for deterministic tests.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub fn start(mut mixer: Mixer, block_frames: usize) -> Result<Self, AudioError> {
        use std::sync::mpsc;
        use std::time::Duration;

        let sr = mixer.sample_rate();
        let ch = u16::try_from(mixer.channels())
            .map_err(|_| AudioError::InvalidConfig("channel count overflow".into()))?;
        let block = block_frames.clamp(64, 2_048);

        let mut cfg = audio_device::config::default_profile()
            .map_err(|e| AudioError::OutputDevice(e.to_string()))?;
        cfg.sample_rate = sr;
        cfg.channels = ch;
        cfg.buffer_frames = block as u32;
        cfg.ring_capacity_frames = (block * 8).max(4_096);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let device_lost = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let lost_clone = Arc::clone(&device_lost);
        let frame = Arc::new(AtomicU64::new(mixer.mixer_frame()));
        let frame_clone = Arc::clone(&frame);
        let peak = Arc::new(AtomicU32::new(0));
        let peak_clone = Arc::clone(&peak);

        // Pre-allocate render scratch buffer before starting the audio output loop.
        let mut scratch = vec![0.0_f32; block * usize::from(ch)];
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let handle = thread::Builder::new()
            .name("game-audio-output".into())
            .spawn(move || {
                // Open and drop `Playback` on this dedicated owner thread.
                let mut playback = match audio_device::backend::Playback::open(&cfg) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };
                // Prime two blocks paused so playback starts with zero initial underrun.
                for _ in 0..2 {
                    mixer.render_block(&mut scratch);
                    if let Err(e) = playback.write_paused(&scratch) {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                }
                if let Err(e) = playback.start() {
                    let _ = init_tx.send(Err(e));
                    return;
                }
                frame_clone.store(mixer.mixer_frame(), Ordering::Release);
                let _ = init_tx.send(Ok(()));

                while !stop_clone.load(Ordering::Acquire) {
                    if playback.is_device_lost() {
                        lost_clone.store(true, Ordering::Release);
                        break;
                    }
                    if playback.writable_frames() >= block {
                        mixer.render_block(&mut scratch);
                        frame_clone.store(mixer.mixer_frame(), Ordering::Release);
                        peak_clone.fetch_max(mixer.take_peak().to_bits(), Ordering::AcqRel);
                        if playback.write(&scratch).is_err() {
                            if playback.is_device_lost() {
                                lost_clone.store(true, Ordering::Release);
                                break;
                            }
                            thread::sleep(Duration::from_millis(1));
                        }
                    } else {
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                drop(playback);
            })
            .map_err(|e| AudioError::OutputDevice(format!("failed to spawn output thread: {e}")))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                device_lost,
                frame,
                peak,
                handle: Some(handle),
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(AudioError::OutputDevice(e))
            }
            Err(_) => {
                let _ = handle.join();
                Err(AudioError::OutputDevice(
                    "audio output thread exited before initialization".into(),
                ))
            }
        }
    }

    /// Unsupported platform stub for non-Linux/Windows targets (matching `platform/audio-device`).
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub fn start(_mixer: Mixer, _block_frames: usize) -> Result<Self, AudioError> {
        Err(AudioError::OutputDevice(
            "live audio playback via audio-device is currently supported on Linux and Windows only"
                .into(),
        ))
    }

    /// The frame that the mixer renders next.
    #[must_use]
    pub fn frame(&self) -> u64 {
        self.frame.load(Ordering::Acquire)
    }

    /// The loudest sample since the last time someone asked.
    #[must_use]
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::AcqRel))
    }

    /// Returns `true` if the underlying audio device reported a disconnect/loss event.
    #[must_use]
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    /// Stops live playback and joins the render thread cleanly.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LiveOutput {
    fn drop(&mut self) {
        self.stop();
    }
}
