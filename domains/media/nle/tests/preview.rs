use mediaio::h264::resolve_ffmpeg;
use nle::{
    CacheStats, NleTimeline, Preview,
    ResolutionTier::{Full4K, Proxy720p},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use timeline::time::{Rate, Time};

const FULL: (u32, u32) = (128, 80);
const PROXY: (u32, u32) = (64, 40);
const STEP: u64 = 2000;

fn time(i: i64) -> Time {
    Time::from_frames(i, Rate::new(30, 1).unwrap()).unwrap()
}

fn fixture() -> PathBuf {
    let scratch = std::env::var_os("FORGE_SCRATCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(5)
                .unwrap()
                .join("scratch")
        });
    let dir = scratch.join(format!(
        "nle-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    println!("NLE fixture {}", dir.display());
    dir
}

// Original changing luma, moving stripe and opposite chroma on two shots.
// The proxy is encoded separately at half the resolution.
fn movie(dir: &Path, second: bool, (w, h): (u32, u32), fps: u32, name: &str) -> PathBuf {
    let mut yuv = Vec::new();
    for frame in 0..14u32 {
        let body = if second { 144 } else { 40 };
        for y in 0..h {
            for x in 0..w {
                let stripe = if y < h / 2 && (x * 16 / w) == frame {
                    24
                } else {
                    0
                };
                yuv.push((body + 4 * frame + stripe) as u8);
            }
        }
        yuv.extend(vec![if second { 138 } else { 118 }; (w * h / 4) as usize]);
        yuv.extend(vec![if second { 116 } else { 140 }; (w * h / 4) as usize]);
    }
    let input = format!("{name}.yuv");
    fs::write(dir.join(&input), yuv).unwrap();
    let tags = concat!(
        "h264_metadata=colour_primaries=1:transfer_characteristics=13:",
        "matrix_coefficients=1:video_full_range_flag=0"
    );
    let result = Command::new(resolve_ffmpeg().unwrap())
        .current_dir(dir)
        .args([
            "-v",
            "error",
            "-n",
            "-f",
            "rawvideo",
            "-pixel_format",
            "yuv420p",
            "-video_size",
            &format!("{w}x{h}"),
            "-framerate",
            &fps.to_string(),
            // The input planes are already Studio SDR. An unspecified input
            // matrix would let FFmpeg convert their samples while tagging.
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "iec61966-2-1",
            "-color_range",
            "tv",
            "-i",
            &input,
            "-c:v",
            "libopenh264",
            "-rc_mode",
            "bitrate",
            "-b:v",
            "2M",
            "-qmin",
            "1",
            "-qmax",
            "6",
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
            name,
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    dir.join(name)
}

#[test]
fn edit_seeks_decode_each_tier_and_relink_only_the_right_proxy() {
    let dir = fixture();
    let a = movie(&dir, false, FULL, 30, "a.mp4");
    let b = movie(&dir, true, FULL, 30, "b.mp4");
    let ap = movie(&dir, false, PROXY, 30, "a-proxy.mp4");
    let bp = movie(&dir, true, PROXY, 30, "b-proxy.mp4");
    let moved = dir.join("moved.mp4");
    fs::copy(&ap, &moved).unwrap();
    let slow = movie(&dir, false, PROXY, 24, "slow.mp4");
    let mut edit = NleTimeline::new(60000, 30, 4, 16);
    let video = edit.add_track("V1").unwrap();
    let overlay = edit.add_track("V2").unwrap();
    let audio = edit.add_track("A1").unwrap();
    let left = edit
        .add_clip(video, 1, 0, 6 * STEP, STEP, 14 * STEP)
        .unwrap();
    let right = edit
        .add_clip(video, 2, 6 * STEP, 7 * STEP, 3 * STEP, 14 * STEP)
        .unwrap();
    edit.add_clip(audio, 200, 0, 14 * STEP, 0, 14 * STEP)
        .unwrap();
    let mut player = Preview::new(30, FULL, PROXY, 2).unwrap();
    assert!(player.seek(&edit, time(0), Full4K).is_err());
    player.bind(1, &a, &ap).unwrap();
    player.bind(2, &b, &bp).unwrap();
    let first = player.seek(&edit, time(0), Full4K).unwrap();
    assert_eq!(
        first,
        player.seek(&edit, Time(time(1).0 - 1), Full4K).unwrap()
    );
    let p = player.seek(&edit, time(0), Proxy720p).unwrap();
    assert_eq!(first.sample.source_frame, p.sample.source_frame);
    assert_eq!(
        (first.rgba.len(), p.rgba.len()),
        (128 * 80 * 4, 64 * 40 * 4)
    );
    assert_eq!(
        player.stats(),
        CacheStats {
            hits: 1,
            misses: 2,
            evictions: 0
        }
    );
    assert_eq!(player.seek(&edit, time(0), Full4K).unwrap(), first);
    let next = player.seek(&edit, time(1), Full4K).unwrap();
    assert_ne!(first.rgba, next.rgba);
    assert_eq!(p, player.seek(&edit, time(0), Proxy720p).unwrap());
    assert_eq!(
        player.stats(),
        CacheStats {
            hits: 2,
            misses: 4,
            evictions: 2
        }
    );

    assert!(
        player
            .bind(1, &a, &bp)
            .unwrap_err()
            .contains("proxy picture mismatch")
    );
    assert!(
        player
            .bind(1, &a, &slow)
            .unwrap_err()
            .contains("frame rate")
    );
    assert!(player.bind(1, &a, &a).is_err());
    assert!(player.relink_proxy(1, &bp).is_err());
    assert_eq!(player.seek(&edit, time(0), Proxy720p).unwrap(), p);
    player.relink_proxy(1, &moved).unwrap();
    fs::copy(&bp, &moved).unwrap();
    assert!(
        player
            .seek(&edit, time(0), Proxy720p)
            .unwrap_err()
            .contains("changed")
    );
    player.relink_proxy(1, &ap).unwrap();
    assert_eq!(player.seek(&edit, time(0), Proxy720p).unwrap(), p);
    // Explicitly replacing a shot at the same ID must never reuse stale pixels.
    player.bind(1, &b, &bp).unwrap();
    assert_ne!(player.seek(&edit, time(0), Proxy720p).unwrap().rgba, p.rgba);
    player.bind(1, &a, &ap).unwrap();

    let before = player.seek(&edit, time(4), Full4K).unwrap();
    edit.ripple_trim_end(left, -2000).unwrap();
    edit.roll_edit(left, right, -2000).unwrap();
    let (_, split) = edit.razor_split(left, 2 * STEP).unwrap();
    let cut = player.seek(&edit, time(4), Full4K).unwrap();
    assert_eq!((cut.sample.asset_id, cut.sample.source_frame), (2, 2));
    assert_ne!(cut.rgba, before.rgba);
    edit.set_dissolve(right, 3).unwrap();
    let transition = player.seek(&edit, time(4), Full4K).unwrap();
    assert_ne!(transition.rgba, cut.rgba);
    assert_ne!(transition.rgba, before.rgba);
    edit.undo().unwrap();
    assert_eq!(player.seek(&edit, time(4), Full4K).unwrap(), cut);
    edit.redo().unwrap();
    assert_eq!(player.seek(&edit, time(4), Full4K).unwrap(), transition);
    edit.add_clip(overlay, 1, 8 * STEP, 2 * STEP, 10 * STEP, 14 * STEP)
        .unwrap();

    let expected = [
        (1, 1),
        (1, 2),
        (1, 3),
        (1, 4),
        (2, 2),
        (2, 3),
        (2, 4),
        (2, 5),
        (1, 10),
        (1, 11),
        (2, 8),
        (2, 9),
    ];
    for (tier, prefix) in [(Full4K, "full"), (Proxy720p, "proxy")] {
        for i in [11usize, 4, 3, 9, 1, 7, 8, 10, 6, 2, 5, 0] {
            let output = player.seek(&edit, time(i as i64), tier).unwrap();
            let sample = &output.sample;
            assert_eq!((sample.asset_id, sample.source_frame), expected[i]);
            if (4..7).contains(&i) {
                let old = output.outgoing.unwrap();
                assert_eq!((old.clip_id, old.source_frame), (split, i as u64 + 1));
            } else {
                assert!(output.outgoing.is_none());
            }
            let r = output.rgba[output.rgba.len() - 4];
            // BT.709 limited range on the unstriped bottom row, then sRGB
            // linear-light interpolation at 1/4, 1/2, 3/4. Allow codec loss.
            let red = [54, 59, 63, 68, 94, 115, 134, 151, 96, 101, 165, 169];
            assert!(r.abs_diff(red[i]) <= 3, "{prefix} {i} red {r}");
            fs::write(dir.join(format!("{prefix}-{i}.rgba")), output.rgba).unwrap();
        }
    }
    assert!(player.seek(&edit, time(12), Full4K).is_err());
    assert!(player.seek(&edit, Time(-1), Full4K).is_err());
    let mut bogus = NleTimeline::new(60000, 30, 1, 1);
    let t = bogus.add_track("V").unwrap();
    bogus.add_clip(t, 1, 0, STEP, 0, STEP).unwrap();
    assert!(player.seek(&bogus, time(0), Full4K).is_err());
    println!("seek statistics {:?}", player.stats());
}

#[test]
fn movie_queue_clocks_handles_and_rollback() {
    use nle::MovieQueue;
    let dir = fixture();
    let a = movie(&dir, false, FULL, 30, "before.mp4");
    let b = movie(&dir, true, FULL, 30, "after.mp4");
    let output = dir.join("edit.mov");
    let pcm: Vec<[i16; 2]> = (0..14 * 1600).map(|i| [i, -i]).collect();
    let mut q = MovieQueue::new(FULL.0, FULL.1, 30).unwrap();
    assert!(MovieQueue::new(127, 80, 30).is_err());
    assert!(MovieQueue::new(128, 80, 29).is_err());
    assert!(q.bind_pcm(7, pcm[..1601].to_vec()).is_err());
    q.bind_pcm(7, pcm.clone()).unwrap();
    q.bind_video(1, &a).unwrap();
    assert!(q.bind_video(1, &b).is_err());
    let mut t = NleTimeline::new(60000, 30, 8, 20);
    let v = t.add_track("V1").unwrap();
    let s = t.add_track("A1").unwrap();
    t.add_clip(v, 1, 0, 6 * STEP, 2 * STEP, 14 * STEP).unwrap();
    let incoming = t.add_clip(v, 2, 6 * STEP, 6 * STEP, 0, 14 * STEP).unwrap();
    t.set_dissolve(incoming, 3).unwrap();
    assert!(
        q.render(&t, &output, |_, _| Ok(()))
            .unwrap_err()
            .contains("unbound")
    );
    q.bind_video(2, &b).unwrap();
    assert!(
        q.render(&t, &output, |_, _| Ok(()))
            .unwrap_err()
            .contains("audio gap")
    );
    t.add_clip(s, 7, 0, 12 * STEP, STEP, 14 * STEP).unwrap();
    let extra = t.add_track("A2").unwrap();
    t.add_clip(extra, 7, STEP, STEP, 0, 14 * STEP).unwrap();
    assert!(
        q.render(&t, &output, |_, _| Ok(()))
            .unwrap_err()
            .contains("overlapping")
    );
    t.undo().unwrap();
    let count = || fs::read_dir(&dir).unwrap().count();
    let original = count();
    assert_eq!(
        q.render(&t, &output, |_, f| if f.pts == 2 {
            Err("cancel".into())
        } else {
            Ok(())
        })
        .unwrap_err(),
        "cancel"
    );
    assert!(!output.exists());
    assert!(
        q.render(&t, &output, |_, f| {
            f.u.pop();
            Ok(())
        })
        .unwrap_err()
        .contains("layout")
    );
    assert_eq!(count(), original);
    // If a second writer wins the destination race, keep its bytes.
    let concurrent = dir.join("concurrent.mov");
    assert!(
        q.render(&t, &concurrent, |_, frame| {
            if frame.pts == 3 {
                fs::write(&concurrent, b"other writer").unwrap();
            }
            Ok(())
        })
        .is_err()
    );
    assert_eq!(fs::read(&concurrent).unwrap(), b"other writer");
    let mut luma = vec![];
    let report = q
        .render(&t, &output, |at, f| {
            assert_eq!(at, time(luma.len() as i64));
            luma.push(f.y[f.y.len() - 1]);
            Ok(())
        })
        .unwrap();
    println!("movie {:?} luma {:?}", report, luma);
    assert_eq!(report.frames, 12);
    assert_eq!(report.samples_per_channel, 19200);
    assert_eq!(report.output_bytes, output.metadata().unwrap().len());
    assert_eq!(report.write_us.len(), 12);
    assert!(luma[5..10].windows(2).all(|s| s[0] < s[1]));
    assert!(luma[0].abs_diff(48) < 5 && luma[9].abs_diff(156) < 5);
    // Independent BT.709 / sRGB oracle at the last pixel. The two clips
    // use different chroma. A hard cut is also monotone on these shots.
    let linear = |y: f64, cb: f64, cr: f64| {
        let y = (y - 16.) / 219.;
        let r = y + 1.5748 * (cr - 128.) / 224.;
        let b = y + 1.8556 * (cb - 128.) / 224.;
        let g = (y - 0.2126 * r - 0.0722 * b) / 0.7152;
        [r, g, b].map(|v| ((v + 0.055) / 1.055).powf(2.4))
    };
    for j in 0..3 {
        let old = linear(72. + 4. * j as f64, 118., 140.);
        let new = linear(144. + 4. * j as f64, 138., 116.);
        let w = (j + 1) as f64 / 4.;
        let band = |i: usize| 1.055 * ((1. - w) * old[i] + w * new[i]).powf(1. / 2.4) - 0.055;
        let y = 16. + 219. * (0.2126 * band(0) + 0.7152 * band(1) + 0.0722 * band(2));
        assert!(
            (f64::from(luma[6 + j]) - y).abs() < 5.,
            "dissolve at {j}, expected {y}"
        );
    }
    let sound = Command::new(resolve_ffmpeg().unwrap())
        .args(["-v", "error", "-i"])
        .arg(&output)
        .args(["-map", "0:a:0", "-f", "s16le", "pipe:1"])
        .output()
        .unwrap();
    assert!(sound.status.success());
    assert_eq!(
        sound.stdout,
        pcm[1600..20800]
            .iter()
            .flatten()
            .flat_map(|i| i.to_le_bytes())
            .collect::<Vec<_>>()
    );
    let original = fs::read(&output).unwrap();
    assert!(q.render(&t, &output, |_, _| Ok(())).is_err());
    assert_eq!(fs::read(&output).unwrap(), original);
    fs::write(&b, [0u8; 1024]).unwrap();
    assert!(q.render(&t, &dir.join("stale.mov"), |_, _| Ok(())).is_err());
}
