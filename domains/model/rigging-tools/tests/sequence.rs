use rigging_tools::{RigSequence, Vec3};
use timeline::time::{Rate, TICKS_PER_SECOND, Time};

#[test]
fn fractional_export_and_random_access_keep_both_feet_on_the_grade() {
    let mut s = RigSequence::biped().unwrap();
    let rate = Rate::new(30000, 1001).unwrap();
    for grade in [-0.16, 0., 0.12] {
        s.grade = grade;
        let frames = s.export_frames(0, 120, rate).unwrap();
        let mut last = [None, None];
        let mut contacts = [0; 2];
        let mut air = 0;
        for (i, frame) in frames.iter().enumerate().rev() {
            let time = Time(i as i64 * 8_475_667_200);
            assert_eq!(frame.time, time);
            assert_eq!(s.sample(time).unwrap(), *frame);
            let up = Vec3::new(0., 1., -grade).try_normalize(1e-12).unwrap();
            if !frame.planted.contains(&true) {
                air += 1;
            }
            for (side, bone) in [10, 13].into_iter().enumerate() {
                let foot = frame.world[bone];
                let clearance = foot.pos.y - grade * foot.pos.z;
                assert!((foot.rot.rotate_vec(Vec3::new(0., 1., 0.)) - up).length() < 1e-8);
                if frame.planted[side] {
                    contacts[side] += 1;
                    assert!(clearance.abs() < 1e-6, "{i} {side} {clearance}");
                    if let Some(old) = last[side] {
                        let delta: Vec3 = foot.pos - old;
                        assert!(delta.length() < 1e-6, "plant slipped at {i}");
                    }
                    last[side] = Some(foot.pos);
                } else {
                    assert!(clearance >= -1e-6);
                    last[side] = None;
                }
            }
        }
        assert!(contacts.iter().all(|&n| n > 40));
        assert!(air >= 8);
    }
}

#[test]
fn edited_controls_weights_and_run_keys_survive_disk() {
    let mut seq = RigSequence::biped().unwrap();
    let before = seq.sample(Time(0)).unwrap();
    seq.timeline.tracks[0].channels[1].keys[0].value = 0.5;
    seq.timeline.tracks[0].channels[3].keys[0].value = 0.125;
    seq.rig.weights.assign_vertex(0, &[(4, 1.)]).unwrap();
    for i in [0, 64] {
        seq.run.keys[i].arm_swing_l = -0.85;
    }
    let after = seq.sample(Time(0)).unwrap();
    // Shoulder angle is halfway from -0.35 to -0.85. The parent twists about Y.
    let hand = after.world[5].pos - after.world[4].pos;
    assert!((hand.y + 0.28 * 0.60_f64.cos()).abs() < 1e-10);
    // The keyed offset adds to the blended 0.14 and 0.196 rad gait twists.
    let twist = 0.125_f64 + (0.14 + 0.196) * 0.5;
    assert!((hand.x - 0.28 * 0.60_f64.sin() * twist.sin()).abs() < 1e-10);
    assert!((before.vertices[0] - after.vertices[0]).length() > 0.1);
    let folder = std::env::temp_dir().join(format!("rig-motion-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("motion.rig");
    seq.save(&path).unwrap();
    let opened = RigSequence::load(&path).unwrap();
    assert_eq!(opened, seq);
    assert_eq!(opened.sample(Time(0)).unwrap(), after);
    std::fs::write(folder.join("motion.rig.partial"), "occupied").unwrap();
    assert!(RigSequence::biped().unwrap().save(&path).is_err());
    assert_eq!(RigSequence::load(&path).unwrap(), seq);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn invalid_joints_tracks_or_intervals_fail_before_export() {
    let s = RigSequence::biped().unwrap();
    let text = s.write().unwrap();
    for (a, b) in [
        ("BONE foot_l 9 ", "BONE foot_l 8 "),
        ("gait.run", "gait.typo"),
        ("spine.twist", "gait.run"),
        ("SURFACE 0.12", "SURFACE NaN"),
        ("timeline\t1", "timeline\t99"),
    ] {
        assert!(text.contains(a));
        assert!(RigSequence::parse(&text.replacen(a, b, 1)).is_err(), "{b}");
    }
    let mut wrong = s.clone();
    wrong.timeline.tracks[0].channels[0].keys.swap(0, 1);
    assert!(wrong.write().is_err());
    let mut broken = s.clone();
    broken.run.keys[64].arm_swing_l += 0.1;
    assert!(broken.sample(Time(0)).is_err());
    let mut reach = s.clone();
    reach.timeline.tracks[0].channels[2].keys[0].value = 0.1;
    assert!(reach.sample(Time(0)).unwrap_err().contains("unreachable"));
    assert!(s.sample(Time(4 * TICKS_PER_SECOND + 1)).is_err());
    assert!(s.export_frames(119, 4, Rate::new(30, 1).unwrap()).is_err());
    assert!(
        s.export_frames(0, usize::MAX, Rate::new(24, 1).unwrap())
            .is_err()
    );
}
