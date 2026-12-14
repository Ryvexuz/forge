//! Glass Orchard project and delivery shared by Studio and the offline example.
pub mod graphic;
pub mod project;
use daw::{decode_pcm16_wav, project::Project};
use motion_graphics::title::Title;
use nle::{MovieQueue, NleTimeline, TrackKind};
use project::{Cut, FONT};
use std::path::Path;
use timeline::time::{Rate, Time};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const N: usize = 672;
fn frame(i: i64) -> Time {
    Time::from_frames(i, Rate::new(24, 1).unwrap()).unwrap()
}

pub fn timeline(dissolve: [u32; 7]) -> Result<NleTimeline> {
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

pub fn deliver(cut: &Cut, dir: &Path, file: &Path) -> Result<nle::MovieReport> {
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
    Ok(report)
}
