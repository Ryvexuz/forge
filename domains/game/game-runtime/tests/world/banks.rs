//! Sound banks as files that an editor reads, changes and writes.

use std::sync::Arc;

use game_audio::{AudioLimits, SoundData};
use game_runtime::world::{BankPart, SoundBank};

/// Everything that a bank can say.
const ALL: &str = r#"{
  "format": "sound-bank", "version": 1,
  "params": [
    { "name": "speed", "min": 0, "max": 12.5, "default": 3.1 },
    { "name": "tension" }
  ],
  "concurrency": [{ "name": "steps", "max": 3, "rule": "stop_quietest" }],
  "events": {
    "door": { "sound": "sounds/door.wav" },
    "engine": {
      "bus": "effects", "priority": 200, "loop": true, "reverb_send": 0.3,
      "virtual": "play_when_silent",
      "attenuation": { "type": "curve", "points": [[0, 1], [7.7, 0.4], [30, 0]] },
      "cone": { "inner": 45, "outer": 133.7, "outer_gain": 0.2, "outer_lpf": 900 },
      "bindings": [
        { "param": "speed", "target": "pitch_st", "curve": [[0, -5], [12.5, 7.3]] },
        { "param": "speed", "target": "layer_blend", "layer": "high", "curve": [[0, 0], [12, 1]] }
      ],
      "container": { "type": "layered", "layers": [
        { "name": "low", "sound": "low.wav", "gain_db": -2.4 },
        { "name": "high", "child": { "type": "clip", "sound": "high.wav", "weight": 2, "stream": true } }
      ] }
    },
    "step": {
      "concurrency": "steps", "volume_db": [-3.3, 0], "pitch_st": 1.7, "delay_ms": [0, 20],
      "loop": [100, 4800],
      "attenuation": { "type": "linear", "ref": 2, "max": 18.6 },
      "container": { "type": "switch", "state": "ground", "cases": {
        "grass": { "type": "random", "avoid_repeat": false, "children": [
          { "type": "clip", "sound": "g1.wav", "gain_db": -1.1, "pitch_st": 0.5 },
          { "type": "clip", "sound": "g2.wav" }
        ] },
        "wood": { "type": "sequence", "children": [{ "type": "clip", "sound": "w1.wav" }] }
      }, "default": { "type": "clip", "sound": "g1.wav" } }
    }
  },
  "music": {
    "segments": {
      "calm": { "bpm": 92.5, "time_signature": [3, 4], "sound": "calm.ogg" },
      "fight": { "bpm": 140, "length_frames": 96000,
        "layers": [
          { "name": "base", "sound": "fight.ogg", "gain": 0.8 },
          { "name": "drums", "sound": "drums.ogg", "param": "tension", "curve": [[0.3, 0], [1, 1]] }
        ],
        "markers": [{ "id": 4, "frame": 48000 }] }
    },
    "transitions": [
      { "from": "calm", "to": "fight", "sync": "grid", "grid": 3, "fade": 0.35,
        "stinger": "hit.wav", "bridge": { "sound": "fill.wav", "gain": 0.7 } },
      { "to": "calm", "marker": 4, "match_position": true },
      { "sync": "immediate" }
    ],
    "playlists": { "all": { "mode": "random", "segments": ["calm", "fight"] } },
    "states": {
      "danger": { "segment": "fight", "params": { "tension": 0.9 } },
      "peace": { "playlist": "all" }
    }
  },
  "snapshots": {
    "cave": { "fade": 1.2, "buses": {
      "effects": { "volume": 0.6, "low_pass": 1200, "reverb_send": 0.4 },
      "music": { "mute": true, "low_pass": null }
    } }
  }
}"#;

fn bank() -> SoundBank {
    SoundBank::read(ALL).unwrap()
}

/// The document is the only description of the format, so its example has to be a bank.
#[test]
fn the_example_in_the_document_is_a_bank() {
    let document = include_str!("../../docs/SOUND_BANKS.md");
    let example = document.split("```json").nth(1).unwrap();
    let example = example.split("```").next().unwrap();
    let bank = SoundBank::read(example).unwrap();
    // Written and read again it says the same, so nothing of it was passed over.
    let again = bank.to_json().unwrap();
    assert_eq!(SoundBank::read(&again).unwrap().to_json().unwrap(), again);
    for word in ["fuse", "layer_blend", "bridge", "evening", "low_pass"] {
        assert!(again.contains(word), "{word}");
    }
}

#[test]
fn a_bank_reads_back_as_it_was_written() {
    let first = bank();
    let text = first.to_json().unwrap();
    assert_eq!(SoundBank::read(&text).unwrap(), first);
    // Numbers stay as people typed them.
    for number in ["3.1", "7.7", "133.7", "-2.4", "92.5", "0.35", "18.6"] {
        assert!(text.contains(number), "no {number} in\n{text}");
    }
    assert!(!text.contains("00000"), "{text}");
    // Writing it again changes nothing.
    assert_eq!(SoundBank::read(&text).unwrap().to_json().unwrap(), text);
    let empty = SoundBank::read(r#"{ "format": "sound-bank", "version": 1 }"#).unwrap();
    let text = empty.to_json().unwrap();
    assert_eq!(SoundBank::read(&text).unwrap(), empty);
}

#[test]
fn slips_of_the_pen_are_refused() {
    for (right, wrong) in [
        ("\"reverb_send\": 0.3", "\"reverb_sent\": 0.3"),
        ("\"avoid_repeat\"", "\"avoid_repeats\""),
        ("\"rule\"", "\"rules\""),
        ("\"bpm\": 140", "\"tempo\": 140"),
        ("\"mute\"", "\"muted\""),
        ("\"snapshots\"", "\"snapshot\""),
    ] {
        let error = SoundBank::read(&ALL.replace(right, wrong)).unwrap_err();
        assert!(error.contains("unknown field"), "{wrong}: {error}");
    }
}

#[test]
fn a_new_name_reaches_everything_that_uses_the_part() {
    let mut bank = bank();
    for (part, to) in [
        (BankPart::Parameter("speed"), "revs"),
        (BankPart::Parameter("tension"), "danger_level"),
        (BankPart::Limit("steps"), "feet"),
        (BankPart::Segment("calm"), "quiet"),
        (BankPart::Playlist("all"), "walk"),
        (BankPart::State("peace"), "rest"),
        (BankPart::Event("engine"), "motor"),
        (BankPart::Snapshot("cave"), "cavern"),
    ] {
        bank.rename(part, to).unwrap();
        assert!(!bank.has(part), "{part:?}");
    }
    let motor = bank.event("motor").unwrap();
    assert!(motor.bindings.iter().all(|binding| binding.param == "revs"));
    assert_eq!(motor.name, "motor");
    assert!(bank.loop_whole_events.contains("motor"));
    let step = bank.event("step").unwrap();
    assert_eq!(step.concurrency_group.as_deref(), Some("feet"));
    let music = &bank.music;
    assert_eq!(music.segments["quiet"].id, "quiet");
    assert_eq!(music.transitions[0].from.as_deref(), Some("quiet"));
    assert_eq!(music.transitions[1].to.as_deref(), Some("quiet"));
    assert_eq!(music.playlists["walk"].segments, ["quiet", "fight"]);
    assert_eq!(music.states["rest"].playlist.as_deref(), Some("walk"));
    assert!(music.states["danger"].params.contains_key("danger_level"));
    let drums = &music.segments["fight"].layers[1];
    assert_eq!(drums.param_curve.as_ref().unwrap().0, "danger_level");
    bank.check().unwrap();
}

#[test]
fn names_stay_apart_and_used_parts_stay() {
    let mut bank = bank();
    let taken = bank.rename(BankPart::Event("door"), "step").unwrap_err();
    assert!(taken.contains("there already"), "{taken}");
    // Scripts ask for all kinds of music by the name alone.
    let taken = bank.rename(BankPart::Segment("calm"), "peace").unwrap_err();
    assert!(taken.contains("there already"), "{taken}");
    assert!(bank.rename(BankPart::Event("door"), "").is_err());
    assert_eq!(bank.free_name(BankPart::Event("door")), "door_2");
    assert_eq!(bank.free_name(BankPart::Playlist("calm")), "calm_2");
    assert_eq!(bank.free_name(BankPart::Snapshot("door")), "door");

    for (part, user) in [
        (BankPart::Parameter("speed"), "event `engine`"),
        (BankPart::Parameter("tension"), "music segment `fight`"),
        (BankPart::Limit("steps"), "event `step`"),
        (BankPart::Segment("calm"), "a transition"),
        (BankPart::Playlist("all"), "music state `peace`"),
    ] {
        let error = bank.remove(part).unwrap_err();
        assert!(error.contains(user), "{part:?}: {error}");
        assert!(bank.has(part));
    }
    for part in [
        BankPart::State("peace"),
        BankPart::Playlist("all"),
        BankPart::Event("engine"),
        BankPart::Parameter("speed"),
        BankPart::Snapshot("cave"),
    ] {
        bank.remove(part).unwrap();
        assert!(!bank.has(part));
    }
    assert!(!bank.loop_whole_events.contains("engine"));
    bank.check().unwrap();
}

#[test]
fn every_sound_is_found() {
    let mut bank = bank();
    let sounds = bank.sounds();
    let all = [
        "calm.ogg",
        "drums.ogg",
        "fight.ogg",
        "fill.wav",
        "g1.wav",
        "g2.wav",
        "high.wav",
        "hit.wav",
        "low.wav",
        "sounds/door.wav",
        "w1.wav",
    ];
    assert!(sounds.iter().eq(all), "{sounds:?}");
    bank.each_sound(&mut |_, sound| {
        sound.insert_str(0, "new/");
        Ok(())
    })
    .unwrap();
    assert!(bank.sounds().iter().all(|sound| sound.starts_with("new/")));
    assert_eq!(bank.sounds().len(), all.len());
}

#[test]
fn music_keeps_its_bars_whatever_rate_its_file_has() {
    let limits = AudioLimits::for_memory();
    let clip = |rate: u32| {
        let samples = vec![0.25; rate as usize * 2];
        Arc::new(SoundData::from_interleaved_f32(samples, rate, 1, &limits).unwrap())
    };
    let bank = bank();
    let calm = &bank.music.segments["calm"];
    for rate in [22_050, 44_100, 48_000] {
        let piece = calm.piece(48_000, |_| Some(clip(rate))).unwrap();
        assert_eq!(piece.length_frames, 96_000, "from {rate}");
        assert_eq!(piece.layers[0].clip.frames(), 96_000);
    }
    assert!(
        calm.piece(48_000, |_| None).is_none(),
        "nothing to play yet"
    );
    let rule = bank.music.transitions[0].rule(48_000, |_| Some(clip(44_100)));
    assert_eq!(rule.bridge.unwrap().length_frames, 96_000);
}

#[test]
fn music_and_mixer_states_do_what_the_bank_says() {
    use game_audio::{AudioEngine, BusId, EngineConfig, MusicSystem};
    use game_runtime::world::MusicStart;

    const SR: u32 = 48_000;
    let bank = bank();
    let music = &bank.music;
    assert_eq!(music.segments_of("danger"), ["fight"]);
    assert_eq!(music.segments_of("peace"), ["calm", "fight"]);
    assert_eq!(music.segments_of("all"), ["calm", "fight"]);
    assert_eq!(music.segments_of("calm"), ["calm"]);
    assert!(music.segments_of("no such music").is_empty());

    let mut config = EngineConfig::default();
    config.mixer.reverb.wet_level = 0.0;
    config.mixer.limiter.enabled = false;
    config.mixer.ducking.enabled = false;
    let mut engine = AudioEngine::new_offline(config);
    let loudness = |engine: &mut AudioEngine| {
        engine.render_frames(1_000).unwrap();
        engine.take_peak();
        engine.render_frames(1_000).unwrap();
        engine.take_peak()
    };
    let mut system = MusicSystem::new(SR, 1);
    let limits = AudioLimits::for_memory();
    let clip = SoundData::from_interleaved_f32(vec![0.1; 4 * SR as usize], SR, 2, &limits);
    let clip = clip.unwrap().into_shared();
    for segment in music.segments.values() {
        let piece = segment.piece(SR, |_| Some(clip.clone()));
        system.add_segment(piece.expect("all its sounds are there"));
    }
    let play = |name, system: &mut MusicSystem, engine: &mut AudioEngine| {
        let how = MusicStart::default();
        music.play(name, how, system, engine).unwrap();
        system.update(engine.frame(), 960, engine).unwrap();
    };
    play("danger", &mut system, &mut engine);
    assert_eq!(system.current_segment_id(), Some("fight"));
    // The drums come in with the tension: 0.9 is six sevenths between 0.3 and 1.
    let heard = loudness(&mut engine);
    assert!((heard - 0.1 * (0.8 + 6.0 / 7.0)).abs() < 1e-3, "{heard}");
    // It goes on where it is, and does not begin again.
    play("danger", &mut system, &mut engine);
    assert_eq!(system.position(engine.frame()), Some(("fight", 2_000)));
    assert_eq!(system.next(), None);

    bank.snapshots["cave"]
        .apply(Some(0.0), &mut engine)
        .unwrap();
    assert_eq!(loudness(&mut engine), 0.0, "the music is mute");
    engine.play_memory(clip, BusId::Effects, 1.0).unwrap();
    let heard = loudness(&mut engine);
    assert!((heard - 0.06).abs() < 1e-3, "{heard}");
}
