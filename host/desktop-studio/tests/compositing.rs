use compositor::{ChromaKeyParams, ColorWheelsGrade, TrackBox};
use desktop_studio::{compositing::CompositeProject, resolve_studio_ffmpeg};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use timeline::time::{Rate, Time};

const W: usize = 96;
const H: usize = 64;
const MOTION: [(f64, f64); 5] = [(0., 0.), (3., 2.), (-5., 3.), (6., -4.), (2.25, -1.5)];
const ROI: TrackBox = TrackBox {
    x0: 28,
    y0: 19,
    width: 29,
    height: 23,
};

// Generate an original moving textured surface and encode it in Studio's SDR profile.
fn fixture() -> PathBuf {
    let scratch = std::env::var_os("FORGE_SCRATCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(4)
                .unwrap()
                .join("scratch")
        });
    let dir = scratch.join(format!(
        "composite-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    println!("tracked composite fixture {}", dir.display());
    let mut yuv = Vec::new();
    for (dx, dy) in MOTION {
        for i in 0..W * H {
            let x = (i % W) as f64 - dx - 42.;
            let y = (i / W) as f64 - dy - 30.;
            let v = 105.
                + 31. * (x * 0.43 + y * 0.19).cos()
                + 22. * (y * 0.71 - x * 0.17).sin()
                + 15. * (0.54 * x - 0.49 * y).cos()
                + 52. * (-((x - 2.).powi(2) + (y + 4.).powi(2)) / 27.).exp();
            yuv.push(v.round() as u8);
        }
        yuv.extend([142; W * H / 4]);
        yuv.extend([116; W * H / 4]);
    }
    fs::write(dir.join("surface.yuv"), yuv).unwrap();
    let tags = concat!(
        "h264_metadata=colour_primaries=1:transfer_characteristics=13:",
        "matrix_coefficients=1:video_full_range_flag=0"
    );
    let encoder = Command::new(resolve_studio_ffmpeg().unwrap())
        .current_dir(&dir)
        .args([
            "-v",
            "error",
            "-n",
            "-f",
            "rawvideo",
            "-pixel_format",
            "yuv420p",
            "-video_size",
            "96x64",
            "-framerate",
            "30000/1001",
            "-i",
            "surface.yuv",
            "-c:v",
            "libopenh264",
            "-rc_mode",
            "bitrate",
            "-b:v",
            "2M",
            "-pix_fmt",
            "yuv420p",
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "iec61966-2-1",
            "-color_range",
            "tv",
            "-bsf:v",
            tags,
            "surface.mp4",
        ])
        .output()
        .unwrap();
    assert!(
        encoder.status.success(),
        "{}",
        String::from_utf8_lossy(&encoder.stderr)
    );
    let mut plate = Vec::new();
    let mut mask = Vec::new();
    for i in 0..W * H {
        let (x, y) = ((i % W) as i32, (i / W) as i32);
        let p = if (x - 42).abs() > 11 || (y - 30).abs() > 8 {
            [0, 255, 0, 255]
        } else if x == 31 {
            [96, 230, 106, 210]
        } else {
            [
                224,
                (72 + (y * 3) % 70) as u8,
                40,
                if x > 43 { 165 } else { 255 },
            ]
        };
        plate.extend(p);
        let alpha = if (x - 42).pow(2) + (y - 30).pow(2) < 10 || x > 50 {
            0
        } else if y <= 32 {
            255
        } else {
            112
        };
        mask.extend([255, 255, 255, alpha]);
    }
    for (name, rgba) in [("plate.png", plate), ("mask.png", mask)] {
        fs::write(
            dir.join(name),
            mediaio::export_rgba_png_bytes(W as u32, H as u32, &rgba).unwrap(),
        )
        .unwrap();
    }
    dir
}

#[test]
fn tracked_shot_can_be_edited_and_reopened() {
    let dir = fixture();
    let mut shot =
        CompositeProject::create(&dir, "surface.mp4", "plate.png", "mask.png", ROI, 8).unwrap();
    let path = dir.join("shot.comp");
    let rate = Rate::new(30000, 1001).unwrap();
    assert_eq!(shot.rate(), rate);
    assert_eq!(shot.frame_count(), MOTION.len());
    shot.set_key(Some(ChromaKeyParams {
        screen_rgb: [0., 1., 0.],
        tolerance_low: 0.1,
        tolerance_high: 0.45,
        spill_suppress: 0.4,
    }))
    .unwrap();
    let grade = ColorWheelsGrade {
        lift: [0.01, -0.01, 0.02],
        gamma: [1.1, 0.9, 1.05],
        gain: [0.9, 1.1, 0.95],
        saturation: 0.85,
        exposure_stops: 0.25,
    };
    shot.set_grade(Some(grade)).unwrap();
    shot.save(&path).unwrap();
    fs::copy(&path, dir.join("original.comp")).unwrap();
    let reopened = CompositeProject::load(&path).unwrap();
    for (i, (x, y)) in MOTION.into_iter().enumerate().rev() {
        let t = Time::from_frames(i as i64, rate).unwrap();
        let frame = shot.render(t).unwrap();
        let actual = reopened.render(t).unwrap();
        assert!(frame == actual, "reopen changed frame {i}");
        let hit = actual.track;
        assert!(
            (hit.dx - x).hypot(hit.dy - y) <= 0.25 && hit.score > 0.95,
            "{i} {hit:?}"
        );
        assert_eq!((actual.width, actual.height), (W as u32, H as u32));
        let index = |x0: f64, y0: f64| (y0 + y).round() as usize * W + (x0 + x).round() as usize;
        assert_eq!(actual.matte[index(42., 30.)], 0.);
        assert_eq!(actual.matte[index(36., 26.)], 1.);
        assert!((actual.matte[index(37., 35.)] - 112. / 255.).abs() < 1e-6);
        assert_eq!(actual.matte[index(10., 10.)], 0.);
        fs::write(
            dir.join(format!("{i}.txt")),
            format!("{} {} {}\n", hit.dx, hit.dy, hit.score),
        )
        .unwrap();
        fs::write(dir.join(format!("{i}.rgba")), &actual.rgba).unwrap();
        fs::write(
            dir.join(format!("{i}.f32")),
            actual
                .matte
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
    }
    let first = shot.render(Time(0)).unwrap();
    let p = (26 * W + 36) * 4;
    // Scalar sRGB decode -> linear wheels -> sRGB for the opaque plate at (36,26).
    assert_eq!(first.rgba[p..p + 4], [223, 88, 79, 255]);
    assert!((first.matte[30 * W + 31] - 0.426_958_4).abs() < 1e-6);
    assert!(
        first
            == shot
                .render(Time(Time::from_frames(1, rate).unwrap().0 - 1))
                .unwrap()
    );
    assert!(shot.render(Time(-1)).is_err());
    assert!(shot.render(Time::from_frames(5, rate).unwrap()).is_err());
    assert!(shot.set_offset(f64::NAN, 0.).is_err());
    assert!(shot.set_tracker(ROI, -1).is_err());
    assert!(
        shot.set_grade(Some(ColorWheelsGrade {
            gamma: [1., 0., 1.],
            ..grade
        }))
        .is_err()
    );
    assert!(first == shot.render(Time(0)).unwrap());

    shot.set_grade_first(true);
    assert_ne!(
        first.matte[30 * W + 31],
        shot.render(Time(0)).unwrap().matte[30 * W + 31]
    );
    shot.set_grade(None).unwrap();
    shot.set_key(None).unwrap();
    shot.set_offset(0.5, 0.).unwrap();
    let edited = shot.render(Time(0)).unwrap();
    assert_eq!(edited.rgba[p..p + 4], [224, 80, 40, 255]);
    assert_eq!(edited.matte[10 * W + 10], 1.);
    assert_eq!(edited.matte[30 * W + 39], 0.5);
    shot.save(&path).unwrap();
    assert!(
        edited
            == CompositeProject::load(&path)
                .unwrap()
                .render(Time(0))
                .unwrap()
    );

    let record = fs::read_to_string(&path).unwrap();
    let bad = dir.join("bad.comp");
    for input in [
        record.replace("plate.png", "../plate.png"),
        record.replace("plate.png", "nul.png"),
        record.replace("surface.mp4", "missing.mp4"),
        record.replace("grade-key", "unsupported"),
        record.replace("key=off", "key=NaN 0 0 0.1 0.4 1"),
        format!("{record}grade=off\n"),
    ] {
        fs::write(&bad, input).unwrap();
        assert!(CompositeProject::load(&bad).is_err());
    }
    let bad_transfer = Command::new(resolve_studio_ffmpeg().unwrap())
        .current_dir(&dir)
        .args([
            "-v",
            "error",
            "-n",
            "-i",
            "surface.mp4",
            "-c:v",
            "copy",
            "-bsf:v",
            "h264_metadata=transfer_characteristics=1",
            "-color_trc",
            "bt709",
            "bad-transfer.mp4",
        ])
        .status()
        .unwrap();
    assert!(bad_transfer.success());
    assert!(
        CompositeProject::create(&dir, "bad-transfer.mp4", "plate.png", "mask.png", ROI, 8)
            .err()
            .unwrap()
            .contains("color_transfer")
    );
    // A valid gAMA=1.0 chunk before the first IDAT declares linear RGB.
    let mut png = fs::read(dir.join("plate.png")).unwrap();
    png.splice(33..33, *b"\0\0\0\x04gAMA\0\x01\x86\xa0\x31\xe8\x96\x5f");
    fs::write(dir.join("linear.png"), png).unwrap();
    assert!(
        CompositeProject::create(&dir, "surface.mp4", "linear.png", "mask.png", ROI, 8)
            .unwrap_err()
            .contains("sRGB PNG")
    );
    let changed = dir.join("changed");
    fs::create_dir(&changed).unwrap();
    for name in ["surface.mp4", "mask.png", "shot.comp"] {
        fs::copy(dir.join(name), changed.join(name)).unwrap();
    }
    fs::copy(dir.join("mask.png"), changed.join("plate.png")).unwrap();
    assert!(
        CompositeProject::load(&changed.join("shot.comp"))
            .err()
            .unwrap()
            .contains("media changed")
    );
    assert!(shot.save(&changed.join("shot.comp")).is_err());
    fs::write(dir.join("shot.comp.partial"), b"interrupted").unwrap();
    assert!(shot.save(&path).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), record);
}

#[test]
fn display_patches_survive_linear_compositing_and_reopen() {
    use color::reference::PATCHES;

    fn linear(code: u8) -> f64 {
        let s = f64::from(code) / 255.;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    fn encode(light: f64) -> u8 {
        let s = if light <= 0.0031308 {
            12.92 * light
        } else {
            1.055 * light.powf(1. / 2.4) - 0.055
        };
        (s * 255.).round() as u8
    }

    let dir = fixture();
    // Top to bottom: opaque display codes, straight patch alpha and masked alpha.
    // A zero-coverage pass isolates the decoded plate background from codec loss.
    let mut plate = Vec::new();
    let mut mask = Vec::<u8>::new();
    for y in 0..H {
        for x in 0..W {
            let patch = PATCHES[x / 8];
            plate.extend(patch.display_codes());
            plate.push(if y < 16 {
                255
            } else {
                (patch.alpha * 255.).round() as u8
            });
            mask.extend([255, 255, 255, if y < 32 { 255 } else { 107 }]);
        }
    }
    for (name, data) in [
        ("chart.png", &plate),
        ("coverage.png", &mask),
        ("zero.png", &vec![0; W * H * 4]),
    ] {
        fs::write(
            dir.join(name),
            mediaio::export_rgba_png_bytes(W as u32, H as u32, data).unwrap(),
        )
        .unwrap();
    }
    let make = |coverage: &str| {
        let mut p =
            CompositeProject::create(&dir, "surface.mp4", "chart.png", coverage, ROI, 8).unwrap();
        p.set_key(None).unwrap();
        p.set_grade(None).unwrap();
        p
    };
    let background = make("zero.png").render(Time(0)).unwrap();
    let shot = make("coverage.png");
    let saved = dir.join("chart.comp");
    shot.save(&saved).unwrap();
    let frame = CompositeProject::load(&saved)
        .unwrap()
        .render(Time(0))
        .unwrap();
    assert_eq!(frame, shot.render(Time(0)).unwrap());
    assert_eq!((frame.track.dx, frame.track.dy), (0., 0.));
    assert_eq!(frame.rgba.len(), W * H * 4);
    assert_eq!(frame.matte.len(), W * H);
    fs::write(dir.join("chart.rgba"), &frame.rgba).unwrap();
    fs::write(dir.join("background.rgba"), &background.rgba).unwrap();
    fs::write(
        dir.join("chart.matte"),
        frame
            .matte
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let mut nonlinear_misses = 0;
    for i in 0..W * H {
        let j = i * 4;
        let a = f64::from(plate[j + 3]) * f64::from(mask[j + 3]) / (255. * 255.);
        assert!((f64::from(frame.matte[i]) - a).abs() < 1e-6, "matte {i}");
        assert_eq!(frame.rgba[j + 3], 255);
        for c in j..j + 3 {
            let p = plate[c];
            let b = background.rgba[c];
            let expected = encode(linear(p) * a + linear(b) * (1. - a));
            let wrong = (f64::from(p) * a + f64::from(b) * (1. - a)).round() as u8;
            nonlinear_misses += usize::from(wrong.abs_diff(expected) > 2);
            let tolerance = u8::from(a > 0. && a < 1.);
            assert!(frame.rgba[c].abs_diff(expected) <= tolerance, "channel {c}");
        }
    }
    assert!(
        nonlinear_misses > 1000,
        "chart should distinguish display-space blending"
    );
}
