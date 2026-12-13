use super::{Arrangement, Project, Result};
use foundation::sha256::sha256;
use reflect::{
    desc::Reflect,
    limits::Limits,
    macros::Field,
    text::{load_text, save_text},
};

const MAGIC: &[u8; 8] = b"BSDAW1LE";
const LIMITS: Limits = Limits {
    max_text_file_bytes: 1024 * 1024,
    max_list_length: 256,
    max_nesting_depth: 8,
    max_path_length: 128,
};

impl Project {
    /// Versioned reflection metadata, opaque CLAP state, then signed stereo
    /// pairs in take order. The trailing SHA-256 detects accidental changes.
    pub fn save(&self) -> Result<Vec<u8>> {
        let text = save_text(&Arrangement::desc(), &self.data.to_value(), &LIMITS)
            .map_err(|e| e.to_string())?;
        let mut out = MAGIC.to_vec();
        out.extend((text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(&self.state);
        for s in self.audio.iter().flatten().flatten() {
            out.extend(s.to_le_bytes());
        }
        out.extend(sha256(&out));
        Ok(out)
    }

    pub fn load(bytes: &[u8]) -> Result<Self> {
        if !(44..=34 * 1024 * 1024).contains(&bytes.len()) || !bytes.starts_with(MAGIC) {
            return Err("invalid project header or size".into());
        }
        let (payload, digest) = bytes.split_at(bytes.len() - 32);
        if sha256(payload) != digest {
            return Err("project checksum mismatch".into());
        }
        let size = u32::from_le_bytes(payload[8..12].try_into().unwrap()) as usize;
        let (meta, mut audio) = payload[12..]
            .split_at_checked(size)
            .ok_or("missing metadata")?;
        let text = std::str::from_utf8(meta).map_err(|_| "invalid metadata encoding")?;
        let doc = load_text(&Arrangement::desc(), text, &LIMITS).map_err(|e| e.to_string())?;
        if !doc.notes.is_empty() {
            return Err("unsupported metadata fields".into());
        }
        let data = Arrangement::from_value(doc.value).ok_or("invalid arrangement")?;
        data.validate()?;
        let state_len = data.insert.as_ref().map_or(0, |fx| fx.state_bytes as usize);
        let state = audio
            .split_off(..state_len)
            .ok_or("missing insert state")?
            .to_vec();
        let mut takes = Vec::new();
        for take in &data.takes {
            let pcm = audio
                .split_off(..take.frames as usize * 4)
                .ok_or("truncated take")?;
            takes.push(
                pcm.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
                    .collect(),
            );
        }
        if !audio.is_empty() {
            return Err("unexpected audio payload".into());
        }
        Ok(Self {
            data,
            audio: takes,
            state,
        })
    }
}
