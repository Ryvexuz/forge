//! Ogg page and packet reader for Vorbis and Opus streams.
//!
//! Pages are checked with the Ogg CRC. Packets that span pages are joined.
//! Seeking uses granule positions: the reader lands on a page at or before
//! the target and the codec then decodes forward.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use super::bits::crc32_ogg;
use crate::error::AudioError;

fn damaged(msg: &str) -> AudioError {
    AudioError::DamagedFile(msg.into())
}

#[derive(Clone, Debug)]
pub struct Packet {
    pub data: Vec<u8>,
    /// Granule of the page that completed this packet, or `None` if unknown.
    pub granule: Option<u64>,
}

pub struct OggReader {
    file: File,
    serial: Option<u32>,
    next_seq: u32,
    /// False until the first page after open, rewind, or seek sets `next_seq`.
    synced: bool,
    partial: Vec<u8>,
    pending: Vec<Packet>,
    ended: bool,
    last_granule: Option<u64>,
}

impl OggReader {
    pub fn open(file: File) -> Result<Self, AudioError> {
        let mut reader = Self {
            file,
            serial: None,
            next_seq: 0,
            synced: false,
            partial: Vec::new(),
            pending: Vec::new(),
            ended: false,
            last_granule: None,
        };
        reader
            .file
            .seek(SeekFrom::Start(0))
            .map_err(|e| AudioError::Io(e.to_string()))?;
        Ok(reader)
    }

    pub fn last_granule(&self) -> Option<u64> {
        self.last_granule
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>, AudioError> {
        loop {
            if let Some(p) = self.pending.pop() {
                // pending is filled in reverse so pop gives the next packet
                return Ok(Some(p));
            }
            if self.ended {
                if !self.partial.is_empty() {
                    return Err(damaged("an Ogg packet is cut off"));
                }
                return Ok(None);
            }
            self.read_page()?;
        }
    }

    /// Lands two pages before the last page whose granule is at most `target`,
    /// so Vorbis can rebuild overlap. Returns the granule at the start of the
    /// landing page. A linear scan is enough for game-length files.
    pub fn seek_granule(&mut self, target: u64) -> Result<u64, AudioError> {
        self.partial.clear();
        self.pending.clear();
        self.ended = false;
        let end = self
            .file
            .seek(SeekFrom::End(0))
            .map_err(|e| AudioError::Io(e.to_string()))?;
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|e| AudioError::Io(e.to_string()))?;
        let mut pages: Vec<(u64, u64)> = Vec::new();
        let mut pos = 0u64;
        while pos + 27 <= end {
            self.file
                .seek(SeekFrom::Start(pos))
                .map_err(|e| AudioError::Io(e.to_string()))?;
            let mut hdr = [0u8; 27];
            if self.file.read_exact(&mut hdr).is_err() {
                break;
            }
            if &hdr[0..4] != b"OggS" {
                pos += 1;
                continue;
            }
            let nseg = hdr[26] as usize;
            let mut segs = vec![0u8; nseg];
            if self.file.read_exact(&mut segs).is_err() {
                break;
            }
            let body: u64 = segs.iter().map(|&s| u64::from(s)).sum();
            let granule = u64::from_le_bytes(hdr[6..14].try_into().unwrap());
            pages.push((pos, granule));
            pos += 27 + nseg as u64 + body;
            if granule != u64::MAX && granule > target {
                break;
            }
        }
        let mut hit = 0usize;
        for (i, &(_, granule)) in pages.iter().enumerate() {
            if granule != u64::MAX && granule <= target {
                hit = i;
            }
        }
        let land = hit.saturating_sub(2);
        let start_granule = if land == 0 {
            0
        } else {
            pages[..land]
                .iter()
                .rev()
                .map(|&(_, g)| g)
                .find(|&g| g != u64::MAX)
                .unwrap_or(0)
        };
        let best = pages.get(land).map(|&(p, _)| p).unwrap_or(0);
        self.file
            .seek(SeekFrom::Start(best))
            .map_err(|e| AudioError::Io(e.to_string()))?;
        self.next_seq = 0;
        self.serial = None;
        self.synced = false;
        Ok(start_granule)
    }

    pub fn rewind(&mut self) -> Result<(), AudioError> {
        self.partial.clear();
        self.pending.clear();
        self.ended = false;
        self.serial = None;
        self.next_seq = 0;
        self.synced = false;
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|e| AudioError::Io(e.to_string()))?;
        Ok(())
    }

    fn read_page(&mut self) -> Result<(), AudioError> {
        let mut hdr = [0u8; 27];
        match self.file.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                self.ended = true;
                return Ok(());
            }
            Err(e) => return Err(AudioError::Io(e.to_string())),
        }
        if &hdr[0..4] != b"OggS" {
            return Err(damaged("Ogg page sync was lost"));
        }
        if hdr[4] != 0 {
            return Err(damaged("Ogg page version is not 0"));
        }
        let flags = hdr[5];
        let granule = u64::from_le_bytes(hdr[6..14].try_into().unwrap());
        let serial = u32::from_le_bytes(hdr[14..18].try_into().unwrap());
        let seq = u32::from_le_bytes(hdr[18..22].try_into().unwrap());
        let crc = u32::from_le_bytes(hdr[22..26].try_into().unwrap());
        let nseg = hdr[26] as usize;
        let mut segs = vec![0u8; nseg];
        self.file
            .read_exact(&mut segs)
            .map_err(|_| damaged("the sound file ends too early"))?;
        let body_len: usize = segs.iter().map(|&s| usize::from(s)).sum();
        let mut body = vec![0u8; body_len];
        self.file
            .read_exact(&mut body)
            .map_err(|_| damaged("the sound file ends too early"))?;

        let mut page = Vec::with_capacity(27 + nseg + body_len);
        page.extend_from_slice(&hdr);
        page[22..26].copy_from_slice(&[0, 0, 0, 0]);
        page.extend_from_slice(&segs);
        page.extend_from_slice(&body);
        if crc32_ogg(&page) != crc {
            return Err(damaged("Ogg page CRC does not match"));
        }

        if let Some(want) = self.serial {
            if serial != want {
                // Skip a foreign logical stream.
                return Ok(());
            }
        } else {
            self.serial = Some(serial);
        }
        if !self.synced {
            self.next_seq = seq;
            self.synced = true;
        } else if seq != self.next_seq {
            return Err(damaged("Ogg page sequence skipped"));
        }
        self.next_seq = seq.wrapping_add(1);

        if granule != u64::MAX {
            self.last_granule = Some(granule);
        }

        let continued = flags & 0x01 != 0;
        // The tail of a packet whose start was never read, as after a seek.
        let mut skipping = continued && self.partial.is_empty();
        if !continued {
            self.partial.clear();
        }

        let mut packets = Vec::new();
        let mut at = 0usize;
        for &seg in &segs {
            let n = usize::from(seg);
            if skipping {
                at += n;
                skipping = seg == 255;
                continue;
            }
            self.partial.extend_from_slice(&body[at..at + n]);
            at += n;
            if seg < 255 {
                packets.push(Packet {
                    data: std::mem::take(&mut self.partial),
                    granule: None,
                });
            }
        }
        if let Some(last) = packets.last_mut() {
            if granule != u64::MAX {
                last.granule = Some(granule);
            }
        } else if flags & 0x04 != 0 {
            self.ended = true;
        }
        if flags & 0x04 != 0 {
            self.ended = true;
        }
        // Store reverse so next_packet can pop.
        packets.reverse();
        self.pending = packets;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(flags: u8, seq: u32, segs: &[u8]) -> Vec<u8> {
        let mut page = b"OggS\0".to_vec();
        page.push(flags);
        page.extend_from_slice(&u64::MAX.to_le_bytes());
        page.extend_from_slice(&1u32.to_le_bytes());
        page.extend_from_slice(&seq.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push(segs.len() as u8);
        page.extend_from_slice(segs);
        for &n in segs {
            page.extend(std::iter::repeat_n(n, usize::from(n)));
        }
        let crc = crc32_ogg(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        page
    }

    #[test]
    fn orphaned_continuation_is_not_a_packet() {
        let path =
            std::env::temp_dir().join(format!("game_audio_ogg_orphan_{}", std::process::id()));
        // The orphan tail runs over two pages before a whole packet starts.
        let mut bytes = page(0x01, 7, &[255]);
        bytes.extend(page(0x01, 8, &[5, 3]));
        std::fs::write(&path, bytes).unwrap();
        let mut ogg = OggReader::open(File::open(&path).unwrap()).unwrap();
        assert_eq!(ogg.next_packet().unwrap().unwrap().data, [3, 3, 3]);
        assert!(ogg.next_packet().unwrap().is_none());
        std::fs::remove_file(&path).unwrap();
    }
}
