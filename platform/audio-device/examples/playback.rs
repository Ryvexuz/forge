//! Play a quiet, half-second tone only on explicit request.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use audio_device::backend::Playback;
    use audio_device::config::parse_config_str;
    use audio_device::latency::frames_ns_floor;
    use std::time::{Duration, Instant};

    if std::env::args().nth(1).as_deref() != Some("--play") {
        return Err("pass --play to play a 440 Hz tone on the default output".into());
    }
    let cfg = parse_config_str(include_str!("../broadsword.toml"))?;
    let timeout = Duration::from_secs(cfg.test_timeout_seconds);
    let frames = cfg.sample_rate as usize / 2;
    let channels = usize::from(cfg.channels);
    let mut samples = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let phase = std::f32::consts::TAU * 440.0 * i as f32 / cfg.sample_rate as f32;
        let fade = (i.min(frames - 1 - i) as f32 / (0.01 * cfg.sample_rate as f32)).min(1.0);
        samples.extend(std::iter::repeat_n(0.04 * fade * phase.sin(), channels));
    }

    let mut out = Playback::open(&cfg)?;
    let start = Instant::now();
    let mut remaining = samples.as_slice();
    while !remaining.is_empty() {
        let n = remaining.len().min(out.writable_frames() * channels);
        if n > 0 {
            out.write(&remaining[..n])?;
            remaining = &remaining[n..];
        } else if start.elapsed() >= timeout {
            return Err("device stopped consuming audio".into());
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let ev = out.finish(timeout)?;
    let continuity = ev.transport_continuity();
    println!("tone_hz=440 peak=0.04 requested_frames={frames}");
    println!("measured {ev:#?}");
    println!("callback transport {continuity:?}");
    println!(
        "estimated_device_buffer_ns={}",
        frames_ns_floor(ev.device_buffer_frames.into(), ev.device_rate)?
    );
    println!("physical_round_trip=unmeasured driver_xruns=unknown calibrated=false capture=false");
    if ev.frames_written != frames as u64 || !continuity.is_clean() {
        return Err("incomplete playback or ring fault".into());
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn main() {
    eprintln!("SDL3 playback is available on Linux and Windows");
}
