//! Offline qualification driver for two 16-frame tagged 4K shots A.mp4,
//! B.mp4. Usage: movie_check SOURCE_DIR OUTPUT_DIR FRAMES
use nle::{MovieQueue, NleTimeline};
use std::{env, path::PathBuf, time::Instant};
use timeline::time::{Rate, Time};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [inputs, out, count] = args.as_slice() else {
        return Err("expected SOURCE_DIR OUTPUT_DIR FRAMES".into());
    };
    let count: u64 = count.to_str().ok_or("expected integer")?.parse()?;
    if !(24..=18_000).contains(&count) || !count.is_multiple_of(24) {
        return Err("expected a multiple of 24 up to 18000".into());
    }
    let begin = Instant::now();
    let mut queue = MovieQueue::new(3840, 2160, 30)?;
    for (id, name) in [(1, "A.mp4"), (2, "B.mp4")] {
        queue.bind_video(id, &PathBuf::from(inputs).join(name))?;
    }
    // Source clock and cue tone vary independently in the two channels.
    let pcm = (0..count * 1600)
        .map(|i| {
            let triangle = |phase: u64| ((phase % 64).abs_diff(32) as i16 - 16) * 700;
            [triangle(i), triangle(i * 3 + i / 1600)]
        })
        .collect();
    queue.bind_pcm(3, pcm)?;
    let mut edit = NleTimeline::new(60_000, 30, 2, 1600);
    let v = edit.add_track("V1")?;
    let a = edit.add_track("A1")?;
    const F: u64 = 2000;
    let half = count * F / 2;
    edit.add_clip(a, 3, 0, half, half, count * F)?;
    edit.add_clip(a, 3, half, half, 0, count * F)?;
    for shot in 0..count / 12 {
        let start = shot * 12 * F;
        let id = edit.add_clip(v, 1 + (shot % 2) as u32, start, 12 * F, F, 16 * F)?;
        if shot == 0 {
            let (left, right) = edit.razor_split(id, 5 * F)?;
            edit.roll_edit(left, right, F as i64)?;
            edit.undo()?;
            edit.redo()?;
        } else if shot % 5 == 1 {
            edit.set_dissolve(id, 3)?;
        }
    }
    let ready = begin.elapsed().as_micros();
    let mut expected = 0i64;
    let rate = Rate::new(30, 1).map_err(|_| "rate")?;
    let report = queue.render(&edit, &PathBuf::from(out).join("movie.mov"), |at, pic| {
        if at != Time::from_frames(expected, rate).map_err(|_| "time")? || pic.pts != expected {
            return Err("unexpected timeline position".into());
        }
        // Only mark output ordinals. Shot ID and source frame are encoded
        // on the INPUTS, independently of this callback and its ordinal.
        for row in pic.y.as_chunks_mut::<3840>().0.iter_mut().take(32) {
            for bit in 0..15 {
                row[bit * 16..bit * 16 + 16].fill(if expected & (1 << bit) == 0 {
                    32
                } else {
                    220
                });
            }
        }
        expected += 1;
        Ok(())
    })?;
    assert_eq!(expected, count as i64);
    assert_eq!(report.frames, count as usize);
    assert_eq!(report.samples_per_channel, count as usize * 1600);
    println!(
        "CONTROL PASS delivery frames={} samples={} bytes={} prepare_us={} total_us={} flush_us={} verification_us={}",
        report.frames,
        report.samples_per_channel,
        report.output_bytes,
        ready,
        begin.elapsed().as_micros(),
        report.flush_us,
        report.verification_us
    );
    println!("write_us={:?}", report.write_us);
    Ok(())
}
