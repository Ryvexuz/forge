use std::fs;
use std::path::PathBuf;

use daw::{
    decode_pcm16_wav, encode_pcm16_wav, BusSend, DawConfig, DawSession, MidiClip, MidiNote,
};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = DawConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let mut sess = DawSession::new(cfg.sample_rate, cfg.max_tracks, cfg.max_buses, cfg.limiter_ceiling);

    let delay_bus = sess.add_bus("Delay", 0.45, 4800, 0.3).unwrap();
    let drums = sess.add_track("Drums").unwrap();
    sess.tracks.get_mut(&drums).unwrap().armed = true;
    let pulse: Vec<[f64; 2]> = (0..24_000)
        .map(|i| {
            let v = ((-((i % 12000) as f64) / 600.0).exp()) * 0.4 * ((i as f64 * 0.08).sin());
            [v, v]
        })
        .collect();
    sess.record_punch_in(drums, 0, 24_000, &pulse).unwrap();

    let synth = sess.add_track("Lead").unwrap();
    let mut midi = MidiClip::new(cfg.ticks_per_beat);
    for step in 0..4_u64 {
        midi.add_note(MidiNote {
            pitch: 60 + (step as u8) * 2,
            velocity: 108,
            start_tick: step * 480,
            duration_ticks: 420,
        })
        .unwrap();
    }
    sess.tracks.get_mut(&synth).unwrap().midi_clip = Some(midi);
    sess.add_send(synth, BusSend { target_bus: delay_bus, gain: 0.4, pre_fader: false }).unwrap();

    let (mix, stats) = sess.mixdown_stereo(48_000, 120.0).expect("mixdown");
    let wav = encode_pcm16_wav(cfg.sample_rate, &mix);
    let (sr, decoded) = decode_pcm16_wav(&wav).expect("decode wav");
    assert_eq!(sr, cfg.sample_rate);
    assert_eq!(decoded.len(), stats.frames);

    let out_dir = crate_dir.join("..").join("..").join("..").join("..").join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir scratch");
    fs::write(out_dir.join("mixdown.wav"), &wav).expect("write wav");

    println!(
        "daw_check: ok frames={} sr={} peak={:.4} rms={:.4}",
        stats.frames, sr, stats.peak, stats.rms
    );
}
