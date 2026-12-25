use daw::{
    decode_pcm16_wav,
    project::{Point, Project, Strip},
};
use desktop_studio::studio_shell::{StudioMode, StudioWorkspace, mix::Recording};
use timeline::time::Time;

fn at(n: i64) -> Time {
    Time::from_samples(n, 48000).unwrap()
}
fn tracks() -> [Recording<'static>; 4] {
    std::array::from_fn(|_| Recording {
        frames: &[[30000, 30000], [400, -800], [0, 0], [0, 0], [-999, 998]],
        start: at(1),
        source_in: at(1),
        length: at(3),
        strip: Strip::default(),
    })
}
fn echo() -> Strip {
    Strip {
        delay_samples: 2,
        feedback: 0.5,
        send: vec![Point {
            tick: 0,
            value: 0.25,
        }],
        ..Strip::default()
    }
}
#[test]
fn audio_mixer_prints_direct_gain_trim_and_pre_fader_echo_with_real_mutes() {
    let mut studio = StudioWorkspace::new(StudioMode::Audio);
    let mixer = &mut studio.interactive.audio;
    mixer.adjust_track_gain(0, -0.5);
    mixer.adjust_track_gain(1, -1.0);
    mixer.toggle_track_mute(2);
    let mut takes = tracks();
    takes[0].strip = echo();
    takes[1].strip = echo();
    takes[2].strip = echo();
    takes[3].strip.mute = true;
    let project = studio.record_mix(at(6), takes).unwrap();
    let out = Project::load(&project.save().unwrap())
        .unwrap()
        .bounce(None)
        .unwrap();
    let pcm = |w: &[u8]| decode_pcm16_wav(w).unwrap().1;
    assert_eq!(
        out.stems.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
        ["KCK", "SNR", "BAS", "LED"]
    );
    assert_eq!(
        pcm(&out.stems[0].1),
        [[0, 0], [200, -400], [0, 0], [100, -200], [0, 0], [50, -100]]
    );
    assert_eq!(
        pcm(&out.stems[1].1),
        [[0, 0], [0, 0], [0, 0], [100, -200], [0, 0], [50, -100]]
    );
    for s in &out.stems[2..] {
        assert_eq!(pcm(&s.1), [[0, 0]; 6]);
    }
    assert_eq!(
        pcm(&out.master),
        [
            [0, 0],
            [200, -400],
            [0, 0],
            [200, -400],
            [0, 0],
            [100, -200]
        ]
    );
}
#[test]
fn punch_stays_inside_visible_time_and_scales_with_automation() {
    let mut studio = StudioWorkspace::new(StudioMode::Audio);
    studio.interactive.audio.adjust_track_gain(3, 0.25);
    let mut takes = tracks();
    for t in &mut takes[..3] {
        t.strip.mute = true;
    }
    takes[3].strip.gain = vec![
        Point {
            tick: 0,
            value: 0.0,
        },
        Point {
            tick: at(4).0,
            value: 1.0,
        },
    ];
    let mut p = studio.record_mix(at(6), takes).unwrap();
    p.punch("LED", at(2), &[[800, 1600], [80, 160]]).unwrap();
    let saved = p.save().unwrap();
    assert!(p.punch("LED", at(3), &[[1, 2]; 2]).is_err());
    assert_eq!(p.save().unwrap(), saved);
    let out = Project::load(&saved).unwrap().bounce(None).unwrap();
    assert_eq!(
        decode_pcm16_wav(&out.master).unwrap().1,
        [[0, 0], [125, -250], [500, 1000], [75, 150], [0, 0], [0, 0]]
    );
}
#[test]
fn refuses_unrepresentable_state_and_bad_placements() {
    let mut s = StudioWorkspace::new(StudioMode::Audio);
    let mut t = tracks();
    t[1].start = Time(1);
    assert!(s.record_mix(at(6), t).is_err());
    let mut t = tracks();
    t[3].source_in = at(3);
    assert!(s.record_mix(at(6), t).is_err());
    s.interactive.audio.track_gain[1] = f32::NAN;
    assert!(s.record_mix(at(6), tracks()).is_err());
    s.interactive.audio.track_gain[1] = 0.;
    let mut t = tracks();
    t[1].strip.gain.push(Point {
        tick: 0,
        value: -1.,
    });
    assert!(s.record_mix(at(6), t).is_err());
    s.interactive.audio.toggle_stereo_export();
    assert!(s.record_mix(at(6), tracks()).is_err());
    s.interactive.audio.toggle_stereo_export();
    s.interactive.audio.cycle_master_fx();
    assert!(s.record_mix(at(6), tracks()).is_err());
    assert!(
        StudioWorkspace::new(StudioMode::Cad)
            .record_mix(at(6), tracks())
            .is_err()
    );
}
