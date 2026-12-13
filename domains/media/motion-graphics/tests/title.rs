use mediaio::video::VideoFrame;
use motion_graphics::title::{Title, TitleKey};
use timeline::time::{Rate, Time};

const FONT: &[u8] = include_bytes!("../../../../platform/text/tests/fonts/latin_bold.ttf");
fn keys() -> Vec<TitleKey> {
    [(0, 0.), (4, 1.), (12, 1.), (16, 0.)]
        .into_iter()
        .map(|(i, amount)| TitleKey {
            tick: frame(i).0,
            amount,
        })
        .collect()
}
fn frame(i: i64) -> Time {
    Time::from_frames(i, Rate::new(30, 1).unwrap()).unwrap()
}
fn title() -> Title {
    Title::new(FONT, "LUMEN", "FIELD NOTES", frame(2), keys()).unwrap()
}

#[test]
fn retime_preserves_normalized_curves_and_glyph_motion() {
    let mut t = title();
    let render = |t: &Title, i| t.frame(frame(i), 320, 180).unwrap();
    let opacity = |i| {
        render(&t, i)
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[3])
            .max()
            .unwrap()
    };
    // Uniform Hermite fade with flat tangents: 3u² - 2u³.
    assert_eq!(
        [1, 2, 3, 4, 5, 6, 10, 16, 18].map(opacity),
        [0, 0, 40, 128, 215, 255, 255, 128, 0]
    );
    let record = t.save().unwrap();
    let mut loaded = Title::load(&record, FONT).unwrap();
    assert_eq!(loaded.spec(), t.spec());
    assert_eq!(render(&loaded, 7), render(&t, 7));
    loaded.retime(frame(5), frame(32)).unwrap();
    assert_eq!(
        loaded
            .spec()
            .keys
            .iter()
            .map(|k| k.tick)
            .collect::<Vec<_>>(),
        [0, 8, 24, 32].map(|i| frame(i).0)
    );
    for i in 0..=16 {
        assert_eq!(render(&loaded, 5 + 2 * i), render(&t, 2 + i), "local {i}");
    }
    assert_ne!(render(&t, 6), render(&loaded, 6));
    let before = render(&t, 6);
    let report = t
        .script("set title.orbit \"0.0\"\nget title.heading")
        .unwrap();
    assert_eq!(report.ok, 2);
    let after = render(&t, 6);
    let region = |image: &[u8], x0, x1| {
        image
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, _)| (x0..x1).contains(&(i % 320)))
            .map(|(_, p)| *p)
            .collect::<Vec<_>>()
    };
    assert_ne!(region(&before, 20, 58), region(&after, 20, 58));
    assert_eq!(region(&before, 70, 190), region(&after, 70, 190));
    t.script("set title.heading \"SOLAR\"").unwrap();
    let edited = render(&t, 6);
    assert_eq!(region(&edited, 20, 58), region(&after, 20, 58));
    assert_ne!(region(&edited, 70, 190), region(&after, 70, 190));
}

#[test]
fn bad_scripts_and_nonintegral_edits_do_not_commit() {
    let mut t = title();
    let old = t.save().unwrap();
    let other = include_bytes!("../../../../platform/text/tests/fonts/latin_regular.ttf");
    assert!(Title::load(&old, other).is_err());
    assert!(Title::load(&(old.clone() + "extra\n"), FONT).is_err());
    for action in [
        "set title.heading \"X\"\nset title.orbit \"1/0\"",
        "set title.keys[1].tick 0",
        "set title.keys[1].amount 2.0",
        "set title.orbit \"unknown\"",
        "set title.caption \"\"",
        "set title.heading \"X\"\nremove title.missing",
    ] {
        assert!(t.script(action).is_err(), "{action}");
        assert_eq!(old, t.save().unwrap());
    }
    assert!(t.retime(Time(0), Time(17)).is_err());
    assert!(t.retime(Time(i64::MAX), frame(8)).is_err());
    assert_eq!(old, t.save().unwrap());
    assert!(t.frame(frame(3), u32::MAX, 400).is_err());
    assert!(t.frame(frame(4), 319, 180).is_err());
    // The orbit is zero on every key but exceeds one between them.
    t.script("set title.orbit \"2*sin(4*pi*t/duration)\"")
        .unwrap();
    assert!(t.frame(frame(4), 320, 180).is_err());
}

#[test]
fn paint_updates_only_the_title_and_preserves_time() {
    let t = title();
    let mut image = VideoFrame {
        width: 320,
        height: 180,
        y: vec![96; 320 * 180],
        u: vec![128; 160 * 90],
        v: vec![128; 160 * 90],
        pts: 9,
    };
    let bg = image.clone();
    t.paint(frame(1), &mut image).unwrap();
    assert_eq!(bg, image);
    t.paint(frame(6), &mut image).unwrap();
    assert_eq!(image.pts, 9);
    // h = 44, x = 20, y = 112. Interior ink is [11,27,46].
    let cell = 58 * 160 + 11;
    assert!(image.y[116 * 320 + 22].abs_diff(38) <= 1);
    assert!(image.u[cell].abs_diff(138) <= 1);
    assert!(image.v[cell].abs_diff(120) <= 1);
    assert_eq!(image.y[115 * 320 + 19], 96);
    assert_eq!(image.u[58 * 160 + 9], 128);
    assert_eq!(image.v[58 * 160 + 9], 128);
    assert_eq!(image.y[158 * 320 + 22], 96);
    image.y.pop();
    let before = image.clone();
    assert!(t.paint(frame(6), &mut image).is_err());
    assert_eq!(image, before);
}
