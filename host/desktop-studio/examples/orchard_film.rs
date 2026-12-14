//! Build a self-contained film cut, relink a shot or render in a new process.
//! new REELS SCORE.daw PROJECT | replace PROJECT NUMBER MP4 NEW_PROJECT
//! render PROJECT NEW.mov. Requires the local FFmpeg package.
#[cfg(test)]
#[path = "orchard_film/graphic.rs"]
mod graphic;
#[path = "orchard_film/project.rs"]
mod project;
#[cfg(test)]
use desktop_studio::orchard::timeline;
use desktop_studio::orchard::{self, Result};
use project::Cut;
use std::{
    env,
    path::{Path, PathBuf},
};

fn deliver(dir: &Path, file: &Path) -> Result<()> {
    let report = orchard::deliver(&Cut::open(dir)?, dir, file)?;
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
