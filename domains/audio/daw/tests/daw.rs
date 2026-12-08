use std::path::PathBuf;

use daw::{
    decode_pcm16_wav, encode_pcm16_wav, AutomationLane, BusSend, ConfigError, DawConfig,
    DawSession, MidiClip, MidiNote, SessionError,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn daw_inventory_and_rejections() {
    let cfg = DawConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.sample_rate, 48_000);
    assert_eq!(cfg.ticks_per_beat, 960);
    assert_eq!(DawConfig::parse_toml_str("broken"), Err(ConfigError::MalformedLine(1)));
}

#[test]
fn daw_recording_punch_in_and_midi_edit() {
    let cfg = DawConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut sess = DawSession::new(cfg.sample_rate, cfg.max_tracks, cfg.max_buses, cfg.limiter_ceiling);
    let rec_tr = sess.add_track("Lead").unwrap();

    // Unarmed punch-in fails closed
    assert_eq!(
        sess.record_punch_in(rec_tr, 100, 200, &vec![[0.2, 0.2]; 100]),
        Err(SessionError::TrackNotArmed(rec_tr))
    );

    let t = sess.tracks.get_mut(&rec_tr).unwrap();
    t.armed = true;
    t.audio_clip = vec![[0.1, -0.1]; 300];
    sess.record_punch_in(rec_tr, 100, 200, &vec![[0.6, 0.6]; 100]).unwrap();
    let clip = &sess.tracks[&rec_tr].audio_clip;
    assert_eq!(clip[50], [0.1, -0.1]);
    assert_eq!(clip[150], [0.6, 0.6]);
    assert_eq!(clip[250], [0.1, -0.1]);

    // MIDI quantize & transpose
    let mut midi = MidiClip::new(cfg.ticks_per_beat);
    midi.add_note(MidiNote { pitch: 60, velocity: 100, start_tick: 125, duration_ticks: 480 }).unwrap();
    midi.quantize(240).unwrap();
    assert_eq!(midi.notes[0].start_tick, 240);
    midi.transpose(12);
    assert_eq!(midi.notes[0].pitch, 72);
}

#[test]
fn daw_sample_accurate_automation_reference() {
    let cfg = DawConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut lane = AutomationLane::new(1.0);
    lane.add_point(0, 0.2).unwrap();
    lane.add_point(1000, 0.8).unwrap();
    lane.add_point(3000, 0.4).unwrap();

    for s in [0_u64, 250, 500, 1000, 2000, 3000, 4000] {
        let ref_val = if s <= 1000 {
            0.2 + 0.6 * (s as f64 / 1000.0)
        } else if s >= 3000 {
            0.4
        } else {
            0.8 - 0.4 * ((s - 1000) as f64 / 2000.0)
        };
        assert!((lane.value_at(s) - ref_val).abs() <= cfg.automation_tol);
    }
}

#[test]
fn daw_bus_routing_and_cycle_rejection() {
    let cfg = DawConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut sess = DawSession::new(cfg.sample_rate, cfg.max_tracks, cfg.max_buses, cfg.limiter_ceiling);
    let bus_a = sess.add_bus("Reverb", 0.8, 128, 0.35).unwrap();
    let bus_b = sess.add_bus("Submix", 0.9, 0, 0.0).unwrap();
    sess.set_bus_output(bus_a, bus_b).unwrap();

    // Closing cycle bus_b -> bus_a fails closed
    assert_eq!(sess.set_bus_output(bus_b, bus_a), Err(SessionError::RoutingCycle));

    // Pre-fader send still energizes aux bus even when track gain lane is 0.0
    let tr = sess.add_track("Perc").unwrap();
    sess.tracks.get_mut(&tr).unwrap().gain_lane.add_point(0, 0.0).unwrap();
    sess.tracks.get_mut(&tr).unwrap().audio_clip = vec![[0.5, 0.5]; 512];
    sess.add_send(tr, BusSend { target_bus: bus_a, gain: 0.5, pre_fader: true }).unwrap();

    let (_buf, stats) = sess.mixdown_stereo(512, 120.0).unwrap();
    assert!(stats.peak > 0.1, "pre-fader bus send must reach master");
}

#[test]
fn daw_multitrack_song_mixdown_and_wav_roundtrip() {
    let cfg = DawConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut sess = DawSession::new(cfg.sample_rate, cfg.max_tracks, cfg.max_buses, cfg.limiter_ceiling);
    let verb = sess.add_bus("Room", 0.5, 240, 0.25).unwrap();

    let t_bass = sess.add_track("Bass").unwrap();
    let mut bass_midi = MidiClip::new(cfg.ticks_per_beat);
    bass_midi.add_note(MidiNote { pitch: 36, velocity: 110, start_tick: 0, duration_ticks: 960 }).unwrap();
    bass_midi.add_note(MidiNote { pitch: 43, velocity: 105, start_tick: 960, duration_ticks: 960 }).unwrap();
    sess.tracks.get_mut(&t_bass).unwrap().midi_clip = Some(bass_midi);

    let t_lead = sess.add_track("Synth").unwrap();
    let mut lead_midi = MidiClip::new(cfg.ticks_per_beat);
    lead_midi.add_note(MidiNote { pitch: 64, velocity: 100, start_tick: 480, duration_ticks: 1440 }).unwrap();
    let lead = sess.tracks.get_mut(&t_lead).unwrap();
    lead.pan = 0.25;
    lead.midi_clip = Some(lead_midi);
    lead.gain_lane.add_point(0, 0.3).unwrap();
    lead.gain_lane.add_point(24_000, 0.9).unwrap();
    sess.add_send(t_lead, BusSend { target_bus: verb, gain: 0.35, pre_fader: false }).unwrap();

    let (buf, stats) = sess.mixdown_stereo(48_000, 120.0).unwrap();
    assert_eq!(buf.len(), 48_000);
    assert!(stats.peak > 0.05 && stats.peak <= cfg.limiter_ceiling);

    let wav = encode_pcm16_wav(cfg.sample_rate, &buf);
    let (sr, decoded) = decode_pcm16_wav(&wav).unwrap();
    assert_eq!(sr, cfg.sample_rate);
    assert_eq!(decoded.len(), 48_000);
    let q0 = (buf[1000][0].clamp(-1.0, 1.0) * 32767.0).round() as i16;
    assert_eq!(decoded[1000][0], q0);
}
