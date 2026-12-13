//! A three-second two-shot edit with scripted titles. Supply the font, a
//! 640x360, 24 fps, 84-frame Studio SDR movie and a new output folder.
use motion_graphics::title::{Title, TitleKey};
use nle::{MovieQueue, NleTimeline, TrackKind};
use std::{fs, path::PathBuf};
use timeline::time::{Rate, Time};

fn frame(i: i64) -> Time {
    Time::from_frames(i, Rate::new(24, 1).unwrap()).unwrap()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [font, source, output] = args.as_slice() else {
        return Err("expected FONT.ttf SOURCE.mp4 NEW_DIRECTORY".into());
    };
    let bytes = fs::read(font)?;
    let keys = [(0, 0.), (8, 1.), (32, 1.), (40, 0.)].map(|(i, amount)| TitleKey {
        tick: frame(i).0,
        amount,
    });
    let mut title = Title::new(&bytes, "LUMEN", "FIELD NOTES", frame(20), keys.to_vec())?;
    title.script(
        "set title.caption \"FIELD NOTES   01\"\nset title.orbit \"cos(2*pi*t/duration)\"",
    )?;

    let mut queue = MovieQueue::new(640, 360, 24)?;
    queue.bind_video(1, source)?;
    // Two soft, independently panned tones with smooth attacks and releases.
    let audio = (0..144000)
        .map(|i| {
            let t = i as f64 / 48000.;
            let tone = |hz: f64| {
                ((std::f64::consts::TAU * hz * t).sin()
                    * (std::f64::consts::PI * t / 3.).sin().powi(2)
                    * 1800.) as i16
            };
            [tone(220.0), tone(330.0)]
        })
        .collect();
    queue.bind_pcm(2, audio)?;
    let mut edit = NleTimeline::new(60000, 24, 2, 3);
    let v = edit.add_track_kind("Daybreak", TrackKind::Video)?;
    let a = edit.add_track_kind("Score", TrackKind::Audio)?;
    let step = 2500;
    edit.add_clip(v, 1, 0, 36 * step, 0, 84 * step)?;
    let incoming = edit.add_clip(v, 1, 36 * step, 36 * step, 48 * step, 84 * step)?;
    edit.set_dissolve(incoming, 4)?;
    edit.add_clip(a, 2, 0, 72 * step, 0, 72 * step)?;

    fs::create_dir(output)?;
    for stage in ["original", "retimed"] {
        if stage == "retimed" {
            title.retime(frame(6), frame(60))?;
        }
        let record = output.join(format!("{stage}.title"));
        fs::write(&record, title.save()?)?;
        title = Title::load(&fs::read_to_string(record)?, &bytes)?;
        let movie = output.join(format!("{stage}.mov"));
        let report = queue.render(&edit, &movie, |t, image| title.paint(t, image))?;
        println!(
            "{stage} frames={} samples={} bytes={} start={} keys={:?}",
            report.frames,
            report.samples_per_channel,
            report.output_bytes,
            title.spec().start_tick,
            title.spec().keys
        );
    }
    Ok(())
}
