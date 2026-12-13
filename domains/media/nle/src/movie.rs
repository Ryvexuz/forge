//! Frame-aligned offline delivery. Decode bounded source reels once, then stream
//! the edit to a single local H.264/PCM MOV without buffering the rendered movie.
mod mux;

use crate::{
    NleTimeline, ResolutionTier, ResolvedSample, TrackKind, VideoMix, preview::media::Source,
};
use ::timeline::time::{Rate, Time};
use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use mediaio::{
    video::VideoFrame,
    yuv::{rgb_to_yuv_bt709_limited, yuv_bt709_limited_pixel},
};
use std::{collections::BTreeMap, path::Path, time::Instant};

const MAX_VIDEO: usize = 512 * 1024 * 1024;
const MAX_AUDIO: usize = 48_000 * 600;
const MAX_OUTPUT: usize = 18_000;

/// Bounded local movie sources. IDs are unique within each media kind.
pub struct MovieQueue {
    width: u32,
    height: u32,
    fps: u32,
    sources: BTreeMap<u32, (Source, Vec<VideoFrame>)>,
    pcm: BTreeMap<u32, Vec<[i16; 2]>>,
}

/// Timings are offline wall times in microseconds, including encoder backpressure.
#[derive(Debug)]
pub struct MovieReport {
    pub frames: usize,
    pub samples_per_channel: usize,
    pub output_bytes: u64,
    /// Per-frame preparation, callback and pipe write. Excludes final flush.
    pub write_us: Vec<u64>,
    pub flush_us: u64,
    pub verification_us: u64,
}

struct Schedule<'a> {
    pictures: Vec<VideoMix>,
    audio: Vec<&'a [[i16; 2]]>,
}

impl MovieQueue {
    /// Even dimensions 16x16 through 3840x2160 at 24, 25, 30, 50 or 60 Hz.
    pub fn new(width: u32, height: u32, fps: u32) -> Result<Self, String> {
        if !(16..=3840).contains(&width)
            || !(16..=2160).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || !matches!(fps, 24 | 25 | 30 | 50 | 60)
        {
            return Err("unsupported movie size or frame rate".into());
        }
        Ok(Self {
            width,
            height,
            fps,
            sources: BTreeMap::new(),
            pcm: BTreeMap::new(),
        })
    }

    /// Short tagged CFR MP4 as for Preview, up to 512 MiB total decoded YUV.
    pub fn bind_video(&mut self, id: u32, path: &Path) -> Result<(), String> {
        if self.sources.contains_key(&id) {
            return Err("duplicate video asset".into());
        }
        let (width, height) = (self.width, self.height);
        let source = Source::open(path, (width, height), self.fps)?;
        let area = (width * height) as usize;
        let size = area * 3 / 2;
        let total = self.sources.values().map(|(_, v)| v.len()).sum::<usize>() + source.frames;
        if total > MAX_VIDEO / size {
            return Err("decoded video budget exceeded".into());
        }
        let bytes = source.decode("null", source.frames, size * source.frames)?;
        let frames = bytes
            .chunks_exact(size)
            .enumerate()
            .map(|(i, b)| VideoFrame {
                width,
                height,
                pts: i as i64,
                y: b[..area].to_vec(),
                u: b[area..area + area / 4].to_vec(),
                v: b[area + area / 4..].to_vec(),
            })
            .collect();
        self.sources.insert(id, (source, frames));
        Ok(())
    }

    fn stride(&self) -> usize {
        48_000 / self.fps as usize
    }

    /// Stereo signed PCM at 48 kHz. Whole video frames, up to 600 s total.
    pub fn bind_pcm(&mut self, id: u32, frames: Vec<[i16; 2]>) -> Result<(), String> {
        if self.pcm.contains_key(&id)
            || frames.is_empty()
            || !frames.len().is_multiple_of(self.stride())
            || frames.len() > MAX_AUDIO - self.pcm.values().map(Vec::len).sum::<usize>()
        {
            return Err("duplicate, empty, unaligned or oversized PCM source".into());
        }
        self.pcm.insert(id, frames);
        Ok(())
    }

    fn schedule(&self, edit: &NleTimeline) -> Result<Schedule<'_>, String> {
        let state = edit.state();
        let step = state.frame_ticks().ok_or("invalid edit clock")?;
        let count = edit.total_duration_ticks() / step;
        if state.fps != u64::from(self.fps)
            || count == 0
            || count > MAX_OUTPUT as u64
            || count > 600 * state.fps
        {
            return Err("movie rate or duration outside limits".into());
        }
        let mut audio = vec![None; count as usize];
        for c in state.clips.values() {
            if ![
                c.start_tick,
                c.duration_ticks,
                c.source_in_tick,
                c.source_total_ticks,
            ]
            .iter()
            .all(|v| v.is_multiple_of(step))
            {
                return Err("unaligned clip".into());
            }
            let total = c.source_total_ticks / step;
            match state.track_kind(c.track_id).ok_or("missing track")? {
                TrackKind::Video => {
                    let (src, _) = self.sources.get(&c.asset_id).ok_or("unbound picture")?;
                    if src.frames as u64 != total {
                        return Err("video length mismatch".into());
                    }
                }
                TrackKind::Audio => {
                    let pcm = self.pcm.get(&c.asset_id).ok_or("unbound audio")?;
                    if (pcm.len() / self.stride()) as u64 != total {
                        return Err("audio length mismatch".into());
                    }
                    let slots =
                        &mut audio[(c.start_tick / step) as usize..(c.end_tick() / step) as usize];
                    let start = (c.source_in_tick / step) as usize * self.stride();
                    for (slot, data) in slots
                        .iter_mut()
                        .zip(pcm[start..].chunks_exact(self.stride()))
                    {
                        if slot.replace(data).is_some() {
                            return Err("overlapping audio".into());
                        }
                    }
                }
            }
        }
        let audio = audio
            .into_iter()
            .collect::<Option<_>>()
            .ok_or("audio gap")?;
        let size = (self.width as usize, self.height as usize);
        let pictures = (0..count)
            .map(|i| edit.resolve_mix_at_tick(i * step, ResolutionTier::Full4K, size, size))
            .collect::<Option<_>>()
            .ok_or("video gap")?;
        for (src, _) in self.sources.values() {
            src.verify()?
        }
        Ok(Schedule { pictures, audio })
    }

    fn picture(&self, s: &ResolvedSample) -> &VideoFrame {
        &self.sources[&s.asset_id].1[s.source_frame as usize]
    }

    /// Stream up to 18,000 frames and 600 seconds to a new .mov file.
    /// Paint receives the exact timeline time and a private limited BT.709,
    /// sRGB-transfer YUV420p picture with zero-based frame PTS. Return Err to
    /// cancel. Only publish after checking both packet clocks and decoding.
    pub fn render(
        &self,
        edit: &NleTimeline,
        dest: &Path,
        mut paint: impl FnMut(Time, &mut VideoFrame) -> Result<(), String>,
    ) -> Result<MovieReport, String> {
        let plan = self.schedule(edit)?;
        let frames = plan.pictures.len();
        let rate = Rate::new(i64::from(self.fps), 1).map_err(|_| "invalid rate")?;
        let stage = mux::Stage::new(dest, &plan.audio)?;
        let mut encoder = stage.encoder(self)?;
        let mut cache = BTreeMap::new();
        let mut write_us = Vec::with_capacity(frames);
        let mut frame = self.picture(&plan.pictures[0].incoming).clone();
        for (i, mix) in plan.pictures.iter().enumerate() {
            let begin = Instant::now();
            let new = &mix.incoming;
            let src = if let Some(old) = &mix.outgoing {
                let key = (
                    old.asset_id,
                    old.source_frame,
                    new.asset_id,
                    new.source_frame,
                    mix.incoming_weight.to_bits(),
                );
                if cache.len() == 8 && !cache.contains_key(&key) {
                    cache.pop_first();
                }
                cache.entry(key).or_insert_with(|| {
                    dissolve(
                        self.picture(old),
                        self.picture(new),
                        mix.incoming_weight as f32,
                    )
                })
            } else {
                self.picture(new)
            };
            frame.y.copy_from_slice(&src.y);
            frame.u.copy_from_slice(&src.u);
            frame.v.copy_from_slice(&src.v);
            frame.pts = i as i64;
            paint(
                Time::from_frames(i as i64, rate).map_err(|_| "bad time")?,
                &mut frame,
            )?;
            if (frame.width, frame.height, frame.pts) != (self.width, self.height, i as i64)
                || !frame.is_valid_layout()
            {
                return Err("paint altered layout or timestamp".into());
            }
            encoder.push(&frame)?;
            write_us.push(begin.elapsed().as_micros() as u64);
        }
        let begin = Instant::now();
        encoder.finish()?;
        let flush_us = begin.elapsed().as_micros() as u64;
        let begin = Instant::now();
        let output_bytes = stage.verify_and_publish(self, frames)?;
        Ok(MovieReport {
            frames,
            samples_per_channel: frames * self.stride(),
            output_bytes,
            write_us,
            flush_us,
            verification_us: begin.elapsed().as_micros() as u64,
        })
    }
}

// Match the preview's linear-light blend. Re-encode the chroma once for
// every 2x2 block. Cache code pairs for this weight instead of powf per pixel.
fn dissolve(a: &VideoFrame, b: &VideoFrame, w: f32) -> VideoFrame {
    let mut out = a.clone();
    let decode = |v: u8| srgb_to_linear_f32(f32::from(v) / 255.);
    let mut codes = vec![0u8; 65536];
    for (key, value) in codes.iter_mut().enumerate() {
        *value = linear_to_srgb_u8(decode((key >> 8) as u8) * (1. - w) + decode(key as u8) * w);
    }
    let width = a.width as usize;
    for ci in 0..out.u.len() {
        let base = ci / (width / 2) * width * 2 + ci % (width / 2) * 2;
        let (mut cb, mut cr) = (0u16, 0u16);
        for yi in [base, base + 1, base + width, base + width + 1] {
            let pixel = |f: &VideoFrame| yuv_bt709_limited_pixel(f.y[yi], f.u[ci], f.v[ci]);
            let (p, q) = (pixel(a), pixel(b));
            let blend = |k: usize| codes[usize::from(p[k]) * 256 + usize::from(q[k])];
            let (y, u, v) = rgb_to_yuv_bt709_limited(blend(0), blend(1), blend(2));
            out.y[yi] = y;
            cb += u16::from(u);
            cr += u16::from(v);
        }
        out.u[ci] = ((cb + 2) / 4) as u8;
        out.v[ci] = ((cr + 2) / 4) as u8;
    }
    out
}
