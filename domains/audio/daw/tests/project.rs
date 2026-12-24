use daw::decode_pcm16_wav;
use daw::project::{Point, Project, Strip};
use timeline::time::Time;

fn t(i: i64) -> Time {
    Time::from_samples(i, 48000).unwrap()
}
fn point(i: i64, value: f64) -> Point {
    Point {
        tick: t(i).0,
        value,
    }
}
fn wav(x: &[i16]) -> Vec<u8> {
    mediaio::encode_pcm16_stereo_wav_bytes(48000, x)
}

#[test]
fn reopened_take_has_the_correct_handles_and_signed_sample_codes() {
    let mut p = Project::new(t(10)).unwrap();
    p.import(
        "Tape",
        t(2),
        &wav(&[-32768, 32767, 20, -10, 30, -15, 40, -20, 50, -25]),
    )
    .unwrap();
    p.place("Tape", t(1), t(2), t(2)).unwrap();
    p.punch("Tape", t(2), &[[-520, 405]]).unwrap();
    let doc = p.save().unwrap();
    let mut p = Project::load(&doc).unwrap();
    assert_eq!(doc, p.save().unwrap());
    let mix = p.bounce(None).unwrap();
    let mut expected = [[0, 0]; 10];
    expected[1] = [30, -15];
    expected[2] = [-520, 405];
    assert_eq!(
        decode_pcm16_wav(&mix.master).unwrap(),
        (48000, expected.to_vec())
    );
    p.place("Tape", t(3), t(0), t(5)).unwrap();
    let out = p.bounce(None).unwrap();
    let stem = decode_pcm16_wav(&out.stems[0].1).unwrap().1;
    assert_eq!(
        &stem[3..8],
        &[
            [-32768, 32767],
            [20, -10],
            [30, -15],
            [-520, 405],
            [50, -25]
        ]
    );
}

#[test]
fn automated_fader_and_pre_fader_delay_reopen_in_track_order() {
    let mut p = Project::new(t(11)).unwrap();
    p.record("Z", t(2), &[[4000, -2000], [800, -400], [2000, -1000]])
        .unwrap();
    p.import("A", t(4), &wav(&[-1000, 500])).unwrap();
    p.set_master(0.5, false).unwrap();
    p.set_strip(
        "Z",
        Strip {
            gain: vec![point(2, 0.), point(4, 1.)],
            send: vec![point(2, 0.5), point(4, 0.)],
            delay_samples: 2,
            feedback: 0.5,
            ..Strip::default()
        },
    )
    .unwrap();
    let mut q = Project::load(&p.save().unwrap()).unwrap();
    let out = q.bounce(None).unwrap();
    assert_eq!(
        out.stems
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["Z", "A"]
    );
    let expect = [
        [0, 0],
        [0, 0],
        [0, 0],
        [400, -200],
        [4000, -2000],
        [200, -100],
        [1000, -500],
        [100, -50],
        [500, -250],
        [50, -25],
        [250, -125],
    ];
    assert_eq!(decode_pcm16_wav(&out.stems[0].1).unwrap().1, expect);
    let mix = decode_pcm16_wav(&out.master).unwrap().1;
    assert_eq!(mix[4], [1500, -750]);
    assert_eq!(mix[5], [100, -50]);
    assert_eq!(mix[10], [125, -63]);
    q.set_master(1., true).unwrap();
    let muted = q.bounce(None).unwrap();
    assert_eq!(muted.stems, out.stems);
    assert_eq!(decode_pcm16_wav(&muted.master).unwrap().1, [[0, 0]; 11]);
}

#[test]
fn invalid_edits_are_transactional_and_incomplete_or_modified_archives_fail() {
    assert!(Project::new(Time(1)).is_err());
    assert!(Project::new(t(48000 * 30 + 1)).is_err());
    let mut p = Project::new(t(8)).unwrap();
    assert!(p.bounce(None).is_err());
    p.record("Take", t(2), &[[100, 200]; 4]).unwrap();
    let saved = p.save().unwrap();
    assert!(p.import("Take", t(0), &wav(&[0, 0])).is_err());
    assert!(
        p.import(
            "Rate",
            t(1),
            &mediaio::encode_pcm16_stereo_wav_bytes(44100, &[0, 0])
        )
        .is_err()
    );
    assert!(p.import("Trunc", t(0), &wav(&[1, 2])[..45]).is_err());
    assert!(p.punch("Take", t(5), &[[9, 9]; 2]).is_err());
    assert!(p.punch("Take", t(1), &[[9, 9]]).is_err());
    assert!(p.place("Take", t(7), t(0), t(2)).is_err());
    assert!(p.place("Take", t(0), t(3), t(2)).is_err());
    assert!(p.place("Take", Time(t(1).0 + 1), t(0), t(1)).is_err());
    assert!(
        p.set_strip(
            "Take",
            Strip {
                gain: vec![point(2, 1.), point(2, 0.)],
                ..Strip::default()
            }
        )
        .is_err()
    );
    assert!(
        p.set_strip(
            "Take",
            Strip {
                send: vec![point(0, 1.)],
                ..Strip::default()
            }
        )
        .is_err()
    );
    assert!(p.set_master(f64::NAN, false).is_err());
    assert_eq!(p.save().unwrap(), saved);
    for n in [0, 8, 13, saved.len() - 1] {
        assert!(Project::load(&saved[..n]).is_err())
    }
    for i in [0, 8, 28, saved.len() - 36, saved.len() - 1] {
        let mut bad = saved.clone();
        bad[i] ^= 1;
        assert!(Project::load(&bad).is_err());
    }
    let mut bad = saved[..saved.len() - 33].to_vec();
    bad.extend(foundation::sha256::sha256(&bad));
    assert!(Project::load(&bad).is_err());
    let mut bad = saved[..saved.len() - 32].to_vec();
    bad.push(0);
    bad.extend(foundation::sha256::sha256(&bad));
    assert!(Project::load(&bad).is_err());
}

#[test]
fn mute_covers_the_return_and_overload_does_not_clip_stems() {
    let mut p = Project::new(t(5)).unwrap();
    p.record("Hot", t(0), &[[24000, 8400]]).unwrap();
    let mut level = Strip {
        gain: vec![point(0, 2.)],
        delay_samples: 1,
        send: vec![point(0, 0.5)],
        ..Strip::default()
    };
    p.set_strip("Hot", level.clone()).unwrap();
    assert!(p.bounce(None).is_err());
    level.mute = true;
    p.set_strip("Hot", level).unwrap();
    let out = p.bounce(None).unwrap();
    assert_eq!(decode_pcm16_wav(&out.stems[0].1).unwrap().1, [[0, 0]; 5]);
}

#[test]
fn revision_changes_with_every_edit_and_only_then() {
    let mut p = Project::new_v2(t(10)).unwrap();
    let mut seen = vec![p.revision()];
    let mut edited = |p: &Project| {
        assert!(!seen.contains(&p.revision()), "revision did not change");
        seen.push(p.revision());
    };
    p.record("Tape", t(0), &[[1, -1], [2, -2]]).unwrap();
    edited(&p);
    p.place("Tape", t(1), t(0), t(2)).unwrap();
    edited(&p);
    p.punch("Tape", t(1), &[[3, -3]]).unwrap();
    edited(&p);
    p.set_strip("Tape", Strip::default()).unwrap();
    edited(&p);
    p.set_master(0.5, false).unwrap();
    edited(&p);
    p.set_duration(t(20)).unwrap();
    edited(&p);

    let before = p.revision();
    let bytes = p.save().unwrap();
    p.bounce(None).unwrap();
    assert_eq!(p.revision(), before);
    // Equal content in another project is still another revision.
    let reopened = Project::load(&bytes).unwrap();
    assert_ne!(reopened.revision(), before);
}
