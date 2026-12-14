//! Build a self-contained film cut, relink a shot or render in a new process.
//! new REELS SCORE.daw PROJECT | replace PROJECT NUMBER MP4 NEW_PROJECT
//! render PROJECT NEW.mov. Requires the local FFmpeg package.
#[path = "orchard_film/graphic.rs"]
mod graphic;
#[path = "orchard_film/project.rs"]
mod project;
use daw::{decode_pcm16_wav, project::Project};
use motion_graphics::title::Title;
use nle::{MovieQueue, NleTimeline, TrackKind};
use project::{Cut, FONT};
use std::{
    env,
    path::{Path, PathBuf},
};
use timeline::time::{Rate, Time};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const N: usize = 672;
fn frame(i: i64) -> Time {
    Time::from_frames(i, Rate::new(24, 1).unwrap()).unwrap()
}

fn timeline(dissolve: [u32; 7]) -> Result<NleTimeline> {
    let mut edit = NleTimeline::new(60000, 24, 2, 8);
    let video = edit.add_track_kind("Orchard", TrackKind::Video)?;
    let audio = edit.add_track_kind("Score", TrackKind::Audio)?;
    let step = 2500;
    for (i, frames) in dissolve.into_iter().enumerate() {
        let id = edit.add_clip(
            video,
            i as u32 + 1,
            i as u64 * 96 * step,
            96 * step,
            0,
            104 * step,
        )?;
        if frames > 0 {
            edit.set_dissolve(id, frames)?;
        }
    }
    edit.add_clip(audio, 9, 0, N as u64 * step, 0, N as u64 * step)?;
    Ok(edit)
}

fn deliver(dir: &Path, file: &Path) -> Result<()> {
    let cut = Cut::open(dir)?;
    let edit = timeline(cut.dissolve)?;
    let title = Title::load(&cut.title, FONT)?;
    let mix = Project::load(&cut.song)?.bounce(None)?;
    let (rate, pcm) = decode_pcm16_wav(&mix.master)?;
    if rate != 48000 || pcm.len() != N * 2000 {
        return Err("expected 28 seconds at 48 kHz".into());
    }
    let mut queue = MovieQueue::new(768, 432, 24)?;
    for (i, bytes) in cut.reels.iter().enumerate() {
        let path = project::reel(dir, i);
        queue.bind_video(i as u32 + 1, &path)?;
        if project::read(&path, 16 * 1024 * 1024)? != *bytes {
            return Err("source changed while binding".into());
        }
    }
    queue.bind_pcm(9, pcm.clone())?;
    let report = queue.render(&edit, file, |at, image| {
        let i = image.pts as usize;
        title.paint(at, image)?;
        if i < N - 36 {
            graphic::paint(image, &pcm[i * 2000..(i + 1) * 2000])?;
        } else {
            graphic::fade(image, N - 1 - i);
        }
        Ok(())
    })?;
    println!(
        "frames={} samples={} bytes={} max_write_us={} flush_us={} verification_us={}",
        report.frames,
        report.samples_per_channel,
        report.output_bytes,
        report.write_us.iter().max().ok_or("no frames")?,
        report.flush_us,
        report.verification_us
    );
    Ok(())
}
fn main() -> Result<()> {
    let args = env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    match args.as_slice(){
    [op,reels,song,dir] if op==Path::new("new")=>Cut::new(reels,song)?.save(dir),
    [op,dir,number,clip,dest] if op==Path::new("replace")=>{
        let mut cut=Cut::open(dir)?;
        cut.replace(number.to_str().ok_or("invalid shot")?.parse()?,clip)?;
        cut.save(dest)
    }
    [op,dir,file] if op==Path::new("render")=>deliver(dir,file),
    _=>Err("expected new REELS SCORE.daw PROJECT | replace PROJECT NUMBER MP4 NEW_PROJECT | render PROJECT NEW.mov".into())
 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediaio::video::VideoFrame;
    #[test]
    fn dissolves_need_eight_frames_of_outgoing_handle() {
        let cut = timeline([0, 8, 8, 8, 8, 8, 8]).unwrap();
        assert_eq!(cut.total_duration_ticks(), 28 * 60000);
        assert!(timeline([0, 8, 8, 8, 9, 8, 8]).is_err());
        assert!(timeline([1, 8, 8, 8, 8, 8, 8]).is_err());
    }
    #[test]
    fn peak_window_keeps_signed_minimum_and_both_channels() {
        let mut pcm = [[0; 2]; 2000];
        pcm[79][1] = i16::MIN;
        pcm[80][0] = 11000;
        let mut f = VideoFrame {
            width: 768,
            height: 432,
            pts: 0,
            y: vec![16; 768 * 432],
            u: vec![128; 384 * 216],
            v: vec![128; 384 * 216],
        };
        assert!(graphic::paint(&mut f, &pcm[1..]).is_err());
        graphic::paint(&mut f, &pcm).unwrap();
        let sample = |x, y| f.y[(352usize + y) * 768 + 576 + x];
        assert!(sample(6usize, 3usize) > 155);
        assert_eq!(sample(6, 2), 16);
        assert!(sample(12, 13) > 155);
        assert_eq!(sample(12, 12), 16);
        assert_eq!(sample(18, 13), 16);
        graphic::fade(&mut f, 0);
        assert!(f.y.iter().all(|y| *y == 16) && f.u.iter().chain(&f.v).all(|v| *v == 128));
    }
}
