use super::{Arrangement, Format, Project, Result, Routing, Song};
use foundation::sha256::sha256;
use reflect::{
    desc::Reflect,
    limits::Limits,
    macros::Field,
    text::{load_text, save_text},
};

const MAGIC: &[u8; 8] = b"BSDAW1LE";
const MAGIC_V2: &[u8; 8] = b"BSDAW2LE";
/// Optional v2 trailing section: this tag, a little-endian `u32` length and
/// the routing metadata text, between the audio and the checksum. Written
/// only when a project has aux buses or sends.
const MAGIC_AUX: &[u8; 8] = b"BSDAWAUX";
const LIMITS: Limits = Limits {
    max_text_file_bytes: 1024 * 1024,
    max_list_length: 256,
    max_nesting_depth: 8,
    max_path_length: 128,
};
/// V2 metadata holds up to 64 tracks of 256 notes and 64 inserts.
const LIMITS_V2: Limits = Limits {
    max_text_file_bytes: 8 * 1024 * 1024,
    max_list_length: 256,
    max_nesting_depth: 8,
    max_path_length: 128,
};
const MAX_V1_BYTES: usize = 34 * 1024 * 1024;
/// Metadata, 64 states of 64 KiB and 32 M source frames, with headroom.
const MAX_V2_BYTES: usize = 160 * 1024 * 1024;

fn frame(
    out: &mut Vec<u8>,
    header: &[u8; 8],
    text: &str,
    state: &[u8],
    audio: &[Vec<[i16; 2]>],
    aux: Option<&str>,
) {
    out.extend_from_slice(header);
    out.extend((text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(state);
    for s in audio.iter().flatten().flatten() {
        out.extend(s.to_le_bytes());
    }
    if let Some(aux) = aux {
        out.extend_from_slice(MAGIC_AUX);
        out.extend((aux.len() as u32).to_le_bytes());
        out.extend_from_slice(aux.as_bytes());
    }
    out.extend(sha256(out));
}

/// Parses the optional trailing routing section that follows the audio.
fn routing(rest: &[u8]) -> Result<Routing> {
    let body = rest
        .strip_prefix(MAGIC_AUX)
        .ok_or("unexpected audio payload")?;
    let (size, text) = body.split_at_checked(4).ok_or("truncated aux section")?;
    let size = u32::from_le_bytes(size.try_into().unwrap()) as usize;
    if text.len() != size {
        return Err("invalid aux section size".into());
    }
    let text = std::str::from_utf8(text).map_err(|_| "invalid aux metadata encoding")?;
    let doc = load_text(&Routing::desc(), text, &LIMITS_V2).map_err(|e| e.to_string())?;
    if !doc.notes.is_empty() {
        return Err("unsupported metadata fields".into());
    }
    Routing::from_value(doc.value).ok_or_else(|| "invalid aux routing".into())
}

impl Project {
    /// Versioned reflection metadata, opaque CLAP state, then signed stereo
    /// pairs in take order. The trailing SHA-256 detects accidental changes.
    /// A v1 project writes `BSDAW1LE` exactly as before; a v2 project writes
    /// the same layout under `BSDAW2LE` with the v2 song metadata, followed
    /// by the aux routing section only when there are aux buses or sends.
    pub fn save(&self) -> Result<Vec<u8>> {
        let mut out = vec![];
        match self.format {
            Format::V1 => {
                let text = save_text(
                    &Arrangement::desc(),
                    &self.data.to_v1()?.to_value(),
                    &LIMITS,
                )
                .map_err(|e| e.to_string())?;
                if !self.routing.is_empty() {
                    return Err("aux buses need a v2 project".into());
                }
                frame(&mut out, MAGIC, &text, &self.state, &self.audio, None);
            }
            Format::V2 => {
                let text = save_text(&Song::desc(), &self.data.to_value(), &LIMITS_V2)
                    .map_err(|e| e.to_string())?;
                let aux = if self.routing.is_empty() {
                    None
                } else {
                    Some(
                        save_text(&Routing::desc(), &self.routing.to_value(), &LIMITS_V2)
                            .map_err(|e| e.to_string())?,
                    )
                };
                frame(
                    &mut out,
                    MAGIC_V2,
                    &text,
                    &self.state,
                    &self.audio,
                    aux.as_deref(),
                );
            }
        }
        Ok(out)
    }

    /// Reads either format. Never opens a plugin or follows a path.
    pub fn load(bytes: &[u8]) -> Result<Self> {
        let format = if bytes.starts_with(MAGIC) {
            Format::V1
        } else if bytes.starts_with(MAGIC_V2) {
            Format::V2
        } else {
            return Err("invalid project header or size".into());
        };
        let max = match format {
            Format::V1 => MAX_V1_BYTES,
            Format::V2 => MAX_V2_BYTES,
        };
        if !(44..=max).contains(&bytes.len()) {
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
        let data = match format {
            Format::V1 => {
                let doc =
                    load_text(&Arrangement::desc(), text, &LIMITS).map_err(|e| e.to_string())?;
                if !doc.notes.is_empty() {
                    return Err("unsupported metadata fields".into());
                }
                Song::from_v1(Arrangement::from_value(doc.value).ok_or("invalid arrangement")?)
            }
            Format::V2 => {
                let doc = load_text(&Song::desc(), text, &LIMITS_V2).map_err(|e| e.to_string())?;
                if !doc.notes.is_empty() {
                    return Err("unsupported metadata fields".into());
                }
                Song::from_value(doc.value).ok_or("invalid song")?
            }
        };
        data.validate(format)?;
        let state_len = data.inserts.iter().map(|fx| fx.state_bytes as usize).sum();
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
        let routing = match format {
            _ if audio.is_empty() => Routing::empty(),
            Format::V2 => routing(audio)?,
            Format::V1 => return Err("unexpected audio payload".into()),
        };
        routing.validate(&data, format)?;
        Ok(Self {
            data,
            format,
            audio: takes,
            state,
            routing,
            revision: super::next_revision(),
        })
    }
}
