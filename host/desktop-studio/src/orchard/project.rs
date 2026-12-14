//! Portable, fixed seven-shot cut. Persist exact take order, dissolves,
//! title keys and source fingerprints alongside the unmodified media.
use super::{Result, frame};
use foundation::sha256::sha256_hex;
use motion_graphics::title::{Title, TitleKey};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

pub(crate) const FONT: &[u8] = include_bytes!("../../assets/studio-bold.ttf");
const MB: u64 = 1024 * 1024;
pub struct Cut {
    pub(crate) reels: [Vec<u8>; 7],
    pub(crate) dissolve: [u32; 7],
    pub(crate) song: Vec<u8>,
    pub(crate) title: String,
}

pub(super) fn read(file: &Path, limit: u64) -> Result<Vec<u8>> {
    let f = fs::File::open(file)?;
    if !f.metadata()?.is_file() {
        return Err("expected a regular file".into());
    }
    let mut data = Vec::new();
    f.take(limit + 1).read_to_end(&mut data)?;
    if data.is_empty() || data.len() as u64 > limit {
        return Err("bad media size".into());
    }
    Ok(data)
}
pub(super) fn reel(dir: &Path, index: usize) -> std::path::PathBuf {
    dir.join(format!("{:02}.mp4", index + 1))
}
fn movie(file: &Path) -> Result<Vec<u8>> {
    let b = read(file, 16 * MB)?;
    if b.get(4..8) != Some(b"ftyp") {
        return Err("expected MP4".into());
    }
    Ok(b)
}
fn reels(dir: &Path) -> Result<[Vec<u8>; 7]> {
    let mut all = std::array::from_fn(|_| Vec::new());
    for (i, bytes) in all.iter_mut().enumerate() {
        *bytes = movie(&reel(dir, i))?;
    }
    Ok(all)
}

impl Cut {
    pub fn new(dir: &Path, song: &Path) -> Result<Self> {
        let keys = [(0, 0.), (12, 1.), (60, 1.), (72, 0.)].map(|(i, amount)| TitleKey {
            tick: frame(i).0,
            amount,
        });
        let title = Title::new(
            FONT,
            "Glass Orchard",
            "NOCTURNE   01",
            frame(6),
            keys.to_vec(),
        )?;
        Ok(Self {
            reels: reels(dir)?,
            song: read(song, 34 * MB)?,
            title: title.save()?,
            dissolve: [0, 8, 8, 8, 8, 8, 8],
        })
    }

    fn manifest(&self) -> String {
        let mut text = format!(
            "Orchard 1 768 432 24 48000\nscore {}\ntitle {}\n",
            sha256_hex(&self.song),
            sha256_hex(self.title.as_bytes())
        );
        for (i, data) in self.reels.iter().enumerate() {
            text.push_str(&format!(
                "shot {} 96 {} {}\n",
                i + 1,
                self.dissolve[i],
                sha256_hex(data)
            ));
        }
        text
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        self.save_manifest(dir).map(|_| ())
    }

    pub(crate) fn save_manifest(&self, dir: &Path) -> Result<String> {
        super::timeline(self.dissolve)?;
        let manifest = self.manifest();
        fs::create_dir(dir)?;
        let write = |file: &Path, bytes: &[u8]| -> std::io::Result<()> {
            let mut file = fs::File::create_new(file)?;
            file.write_all(bytes)?;
            file.sync_all()
        };
        for (i, data) in self.reels.iter().enumerate() {
            write(&reel(dir, i), data)?;
        }
        write(&dir.join("score.daw"), &self.song)?;
        write(&dir.join("opening.title"), self.title.as_bytes())?;
        write(&dir.join("cut.txt"), manifest.as_bytes())?;
        Ok(manifest)
    }

    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_manifest(dir).map(|(cut, _)| cut)
    }

    pub(crate) fn open_manifest(dir: &Path) -> Result<(Self, String)> {
        let text = String::from_utf8(read(&dir.join("cut.txt"), 2048)?)?;
        let mut dissolve = [0; 7];
        for (i, line) in text.lines().skip(3).enumerate() {
            let frames: u32 = line
                .split_whitespace()
                .nth(3)
                .ok_or("missing dissolve")?
                .parse()?;
            if frames > 8 || i == 0 && frames != 0 {
                return Err("bad media handle".into());
            }
            *dissolve.get_mut(i).ok_or("too many cuts")? = frames;
        }
        let cut = Self {
            reels: reels(dir)?,
            song: read(&dir.join("score.daw"), 34 * MB)?,
            title: String::from_utf8(read(&dir.join("opening.title"), MB)?)?,
            dissolve,
        };
        if cut.manifest() != text {
            return Err("changed cut or source".into());
        }
        Ok((cut, text))
    }

    pub fn replace(&mut self, number: usize, path: &Path) -> Result<()> {
        let index = number.checked_sub(1).ok_or("shot numbers start at one")?;
        let reel = self.reels.get_mut(index).ok_or("shot outside edit")?;
        let bytes = movie(path)?;
        if *reel == bytes {
            return Err("reel unchanged".into());
        }
        *reel = bytes;
        Ok(())
    }
}
