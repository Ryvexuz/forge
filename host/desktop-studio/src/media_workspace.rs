//! Streaming Media Studio workspace (Nodes 3.16, 4.6).
//!
//! Wires an [`NleTimeline`] through the bounded [`StreamingPreview`] cache, a
//! [`CompGraph`] colour grade plus OCIO/LUT display transform, a
//! [`MotionComp`] title overlay and the multi-track [`AudioMixer`]. Export runs
//! on the shared [`BackgroundComputePool`], so the Studio keeps ticking while
//! a PNG sequence, WAV mix and manifest are written and published.
//!
//! The workspace is decoder agnostic: any [`FrameSource`] can feed it. The live
//! Studio uses [`GeneratedSource`] reels derived from the legacy Media clip list.
//! The Glass Orchard cut editor (`media_cut.rs`) and its MOV delivery are a
//! separate document and are unchanged.

use crate::{
    DesktopStudioApp,
    audio_mix::local,
    background_jobs::BackgroundComputePool,
    studio_shell::{MediaStudioState, StudioId, StudioMode},
    viewport::{StudioFramebuffer, VIEWPORT_RECT, rgb},
};
use color::{
    ColorPipelineSpec,
    linear::srgb_to_linear_f32,
    ocio::{OcioViewConfig, ViewTransform, WorkingSpace},
};
use compositor::{ColorWheelsGrade, CompGraph, CompOp, ImageRgba, NodeId};
use mediaio::{encode_pcm16_stereo_wav_bytes, export_rgba_png_bytes};
use motion_graphics::{MotionComp, alpha_over_rgba8};
use nle::{
    AudioMixer, ClipId, Fade, FadeCurve, FrameSource, MixStats, NleTimeline, ResolutionTier,
    StereoF32, StreamingPreview, TrackKind,
};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

/// Output format of a [`MediaWorkspace`]. The sample rate must be a whole
/// number of samples per frame so audio and picture stay locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaWorkspaceConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub sample_rate: u32,
    /// Decoded picture budget of the streaming frame cache.
    pub cache_bytes: usize,
}

impl MediaWorkspaceConfig {
    /// Live Studio preview: 768x432 fits the 922x568 viewport, 24 fps, 48 kHz, 64 MiB cache.
    pub const LIVE: Self = Self {
        width: 768,
        height: 432,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 64 << 20,
    };

    /// Timeline ticks per second: one tick per audio sample.
    #[must_use]
    pub const fn ticks_per_sec(&self) -> u64 {
        self.sample_rate as u64
    }

    fn validate(&self) -> Result<(), String> {
        if self.fps == 0 || !self.sample_rate.is_multiple_of(self.fps) {
            return Err("sample rate must be a whole number of samples per frame".into());
        }
        if !self.width.is_multiple_of(4) || !self.height.is_multiple_of(4) {
            return Err("workspace dimensions must be multiples of 4".into());
        }
        Ok(())
    }
}

/// A procedural picture reel (gradient with a moving sweep bar), like an NLE generator clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeneratedReel {
    pub frames: u64,
    pub top: [u8; 3],
    pub bottom: [u8; 3],
}

/// Decoder-free [`FrameSource`] of [`GeneratedReel`]s.
#[derive(Debug, Clone, Default)]
pub struct GeneratedSource {
    reels: BTreeMap<u32, GeneratedReel>,
}

impl GeneratedSource {
    pub fn insert(&mut self, asset_id: u32, reel: GeneratedReel) {
        self.reels.insert(asset_id, reel);
    }
}

impl FrameSource for GeneratedSource {
    fn frame_count(&self, asset_id: u32) -> Option<u64> {
        self.reels.get(&asset_id).map(|r| r.frames)
    }

    fn decode(&mut self, asset_id: u32, frame: u64, w: u32, h: u32) -> Result<Vec<u8>, String> {
        let reel = self.reels.get(&asset_id).ok_or("unbound generated reel")?;
        if frame >= reel.frames {
            return Err("generated frame out of range".into());
        }
        let (w, h) = (w as usize, h as usize);
        let bar = (frame as usize * 8) % w;
        let bar_w = (w / 24).max(2);
        let mut px = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let t = y as f32 / (h - 1).max(1) as f32;
            let c: [u8; 3] = std::array::from_fn(|i| {
                (f32::from(reel.top[i]) * (1.0 - t) + f32::from(reel.bottom[i]) * t).round() as u8
            });
            let row = [c[0], c[1], c[2], 255].repeat(w);
            px.extend_from_slice(&row);
            let start = (y * w + bar) * 4;
            let end = (y * w + (bar + bar_w).min(w)) * 4;
            for p in px[start..end].as_chunks_mut::<4>().0 {
                p[..3].copy_from_slice(&[240, 240, 232]);
            }
        }
        Ok(px)
    }
}

/// One composited output frame: straight sRGB8 RGBA plus an FNV-1a hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFrame {
    pub index: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<[u8; 4]>,
    pub hash: u64,
}

fn fnv1a(pixels: &[[u8; 4]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in pixels.iter().flatten() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Pure-Rust sRGB display view. Works without the native OCIO bridge.
#[must_use]
pub fn srgb_display() -> ColorPipelineSpec {
    ColorPipelineSpec::rust_view(OcioViewConfig {
        config_id: "media-workspace-srgb".into(),
        working_space: WorkingSpace::LinearSrgb,
        view: ViewTransform::IdentityDisplaySrgb,
        exposure_stops: 0.0,
        look_lut: None,
    })
}

struct Title {
    comp: MotionComp,
    start_sec: f64,
}

struct Audio {
    sources: BTreeMap<u32, Arc<[StereoF32]>>,
    fades: BTreeMap<ClipId, (Fade, Fade)>,
    gains_db: BTreeMap<ClipId, f32>,
}

/// NLE sequence + compositor grade + display transform + motion title + audio mix.
pub struct MediaWorkspace<S: FrameSource + Clone + Send + 'static = GeneratedSource> {
    config: MediaWorkspaceConfig,
    edit: NleTimeline,
    source: S,
    preview: StreamingPreview<S>,
    grade: ColorWheelsGrade,
    display: ColorPipelineSpec,
    graph: CompGraph,
    nodes: [NodeId; 3],
    title: Option<Title>,
    audio: Audio,
    srgb_lut: Vec<f32>,
}

impl<S: FrameSource + Clone + Send + 'static> MediaWorkspace<S> {
    /// The edit clock must be `config.sample_rate` ticks per second at `config.fps`.
    pub fn new(config: MediaWorkspaceConfig, edit: NleTimeline, source: S) -> Result<Self, String> {
        config.validate()?;
        let state = edit.state();
        if state.fps != u64::from(config.fps) || state.ticks_per_sec != config.ticks_per_sec() {
            return Err("edit clock differs from the workspace clock".into());
        }
        let size = (config.width, config.height);
        let preview = StreamingPreview::new(
            source.clone(),
            config.fps,
            size,
            (config.width / 2, config.height / 2),
            config.cache_bytes,
        )?;
        let (w, h) = (config.width as usize, config.height as usize);
        let mut graph = CompGraph::new(8);
        let black = ImageRgba::filled(w, h, w.max(h), [0.0, 0.0, 0.0, 1.0]).map_err(err)?;
        let src = graph.add_node(CompOp::Source(black)).map_err(err)?;
        let grade = ColorWheelsGrade::default();
        let graded = graph
            .add_node(CompOp::ColorGrade { input: src, grade })
            .map_err(err)?;
        let display = srgb_display();
        let shown = graph
            .add_node(CompOp::OcioTransform {
                input: graded,
                spec: display.clone(),
            })
            .map_err(err)?;
        Ok(Self {
            config,
            edit,
            source,
            preview,
            grade,
            display,
            graph,
            nodes: [src, graded, shown],
            title: None,
            audio: Audio {
                sources: BTreeMap::new(),
                fades: BTreeMap::new(),
                gains_db: BTreeMap::new(),
            },
            srgb_lut: (0..=255u8)
                .map(|v| srgb_to_linear_f32(f32::from(v) / 255.0))
                .collect(),
        })
    }

    #[must_use]
    pub fn config(&self) -> MediaWorkspaceConfig {
        self.config
    }

    #[must_use]
    pub fn edit(&self) -> &NleTimeline {
        &self.edit
    }

    #[must_use]
    pub fn preview(&self) -> &StreamingPreview<S> {
        &self.preview
    }

    #[must_use]
    pub fn display(&self) -> &ColorPipelineSpec {
        &self.display
    }

    /// Whole output frames in the edit.
    #[must_use]
    pub fn frame_count(&self) -> u64 {
        self.edit.total_duration_ticks()
            / (self.config.ticks_per_sec() / u64::from(self.config.fps))
    }

    /// Lift/gamma/gain grade applied in scene-linear light before the display transform.
    pub fn set_grade(&mut self, grade: ColorWheelsGrade) -> Result<(), String> {
        self.graph
            .set_op(
                self.nodes[1],
                CompOp::ColorGrade {
                    input: self.nodes[0],
                    grade,
                },
            )
            .map_err(err)?;
        self.grade = grade;
        Ok(())
    }

    /// Display transform: native OCIO, pure-Rust view, or LUT. Built once here so
    /// a missing native bridge fails at selection, never mid-playback.
    pub fn set_display(&mut self, spec: ColorPipelineSpec) -> Result<(), String> {
        spec.build().map_err(err)?;
        self.graph
            .set_op(
                self.nodes[2],
                CompOp::OcioTransform {
                    input: self.nodes[1],
                    spec: spec.clone(),
                },
            )
            .map_err(err)?;
        self.display = spec;
        Ok(())
    }

    /// Overlay a motion-graphics title from `start_sec` for `comp.duration` seconds.
    /// The composition must match the workspace size.
    pub fn set_title(&mut self, comp: MotionComp, start_sec: f64) -> Result<(), String> {
        if (comp.width, comp.height) != (self.config.width as usize, self.config.height as usize) {
            return Err("title size differs from the workspace".into());
        }
        if !start_sec.is_finite()
            || start_sec < 0.0
            || !comp.duration.is_finite()
            || comp.duration <= 0.0
        {
            return Err("invalid title timing".into());
        }
        comp.render_overlay_premultiplied(0.0).map_err(err)?;
        self.title = Some(Title { comp, start_sec });
        Ok(())
    }

    /// Bind audio buffers to asset ids with per-clip fades and gains. Validated by building the mix.
    pub fn set_audio(
        &mut self,
        sources: BTreeMap<u32, Arc<[StereoF32]>>,
        fades: BTreeMap<ClipId, (Fade, Fade)>,
        gains_db: BTreeMap<ClipId, f32>,
    ) -> Result<(), String> {
        let audio = Audio {
            sources,
            fades,
            gains_db,
        };
        Self::build_mixer(&self.edit, self.config.sample_rate, &audio)?;
        self.audio = audio;
        Ok(())
    }

    fn build_mixer(
        edit: &NleTimeline,
        sample_rate: u32,
        audio: &Audio,
    ) -> Result<AudioMixer, String> {
        AudioMixer::from_timeline(
            edit,
            sample_rate,
            &audio.sources,
            &audio.fades,
            &audio.gains_db,
        )
    }

    pub fn mixer(&self) -> Result<AudioMixer, String> {
        Self::build_mixer(&self.edit, self.config.sample_rate, &self.audio)
    }

    /// Composite output frame `index`: stream, grade, display transform, title.
    pub fn render_frame(&mut self, index: u64) -> Result<MediaFrame, String> {
        if index >= self.frame_count() {
            return Err("frame past the end of the edit".into());
        }
        let (w, h) = (self.config.width as usize, self.config.height as usize);
        let step = self.config.ticks_per_sec() / u64::from(self.config.fps);
        // Gaps in the edit (for example audio running past the last shot) show black.
        let gap = self
            .edit
            .resolve_at_tick(index * step, ResolutionTier::Full4K, w, h, w, h)
            .is_none();
        let picture: Arc<[u8]> = if gap {
            Arc::from([0, 0, 0, 255].repeat(w * h))
        } else {
            self.preview
                .seek_frame(&self.edit, index, ResolutionTier::Full4K)?
                .rgba
        };
        let lut = &self.srgb_lut;
        let linear: Vec<[f32; 4]> = picture
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                [
                    lut[usize::from(p[0])],
                    lut[usize::from(p[1])],
                    lut[usize::from(p[2])],
                    f32::from(p[3]) / 255.0,
                ]
            })
            .collect();
        let image = ImageRgba::from_pixels(w, h, w.max(h), linear).map_err(err)?;
        self.graph
            .set_op(self.nodes[0], CompOp::Source(image))
            .map_err(err)?;
        let mut rgba = self.graph.eval(self.nodes[2]).map_err(err)?.to_rgba8();
        if let Some(title) = &self.title {
            let t = index as f64 / f64::from(self.config.fps) - title.start_sec;
            if (0.0..=title.comp.duration).contains(&t) {
                let overlay = title.comp.render_overlay_premultiplied(t).map_err(err)?;
                rgba = alpha_over_rgba8(&rgba, &overlay).map_err(err)?;
            }
        }
        Ok(MediaFrame {
            index,
            width: self.config.width,
            height: self.config.height,
            hash: fnv1a(&rgba),
            rgba,
        })
    }

    /// Independent copy for a worker thread: same edit, media, grade, display, title and audio.
    fn snapshot(&self) -> Result<Self, String> {
        let mut copy = Self::new(self.config, self.edit.clone(), self.source.clone())?;
        copy.set_grade(self.grade)?;
        copy.set_display(self.display.clone())?;
        if let Some(title) = &self.title {
            copy.set_title(title.comp.clone(), title.start_sec)?;
        }
        copy.audio = Audio {
            sources: self.audio.sources.clone(),
            fades: self.audio.fades.clone(),
            gains_db: self.audio.gains_db.clone(),
        };
        Ok(copy)
    }

    /// Start a non-blocking export to the new directory `dest` on `pool`. The
    /// worker writes `frame_NNNNN.png`, `mix.wav` and `manifest.txt` into a
    /// hidden staging directory and renames it into place only after every
    /// file is written. Cancelling or failing removes the staging directory.
    pub fn spawn_export(
        &self,
        pool: &mut BackgroundComputePool,
        dest: &Path,
    ) -> Result<MediaExportJob, String> {
        let dest = export_destination(dest)?;
        let frames = self.frame_count();
        if frames == 0 {
            return Err("nothing to export".into());
        }
        let mixer = self.mixer()?;
        let mut worker = self.snapshot()?;
        let slot: ExportSlot = Arc::default();
        let out = Arc::clone(&slot);
        let target = dest.clone();
        let job_id = pool.spawn_job(format!("media export {}", dest.display()), move |ctx| {
            let staging = staging_dir(&target)?;
            let result = worker.export_into(&staging, frames, &mixer, |done, msg| {
                if ctx.is_cancelled() {
                    return Err("export cancelled".to_string());
                }
                ctx.set_progress(done, msg);
                Ok(())
            });
            let result = result.and_then(|mut report| {
                if target.try_exists().map_err(err)? {
                    return Err("export destination appeared during export".into());
                }
                fs::rename(&staging, &target).map_err(err)?;
                report.dir = target.clone();
                Ok(report)
            });
            if result.is_err() {
                let _ = fs::remove_dir_all(&staging);
            }
            let summary = match &result {
                Ok(r) => Ok(format!(
                    "exported {} frames to {}",
                    r.frames,
                    r.dir.display()
                )),
                Err(e) => Err(e.clone()),
            };
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            summary
        })?;
        Ok(MediaExportJob {
            job_id,
            dest,
            frames,
            slot,
        })
    }

    fn export_into(
        &mut self,
        dir: &Path,
        frames: u64,
        mixer: &AudioMixer,
        mut progress: impl FnMut(f32, String) -> Result<(), String>,
    ) -> Result<MediaExportReport, String> {
        let mut manifest = String::new();
        let mut hashes = Vec::with_capacity(frames as usize);
        for i in 0..frames {
            progress(
                i as f32 / frames as f32 * 0.95,
                format!("frame {i}/{frames}"),
            )?;
            let frame = self.render_frame(i)?;
            let png = export_rgba_png_bytes(frame.width, frame.height, frame.rgba.as_flattened())?;
            let name = format!("frame_{i:05}.png");
            fs::write(dir.join(&name), png).map_err(err)?;
            let _ = writeln!(manifest, "{name} {:016x}", frame.hash);
            hashes.push(frame.hash);
        }
        progress(0.95, "mixing audio".into())?;
        let per_frame = u64::from(self.config.sample_rate / self.config.fps);
        let audio_frames = frames * per_frame;
        let mut stats = MixStats::default();
        let mut pcm = Vec::with_capacity(audio_frames as usize * 2);
        let mut start = 0;
        while start < audio_frames {
            let n = (audio_frames - start).min(8192) as usize;
            let (block, s) = mixer.mix_pcm16(start, n);
            stats.merge(s);
            pcm.extend(block.into_iter().flatten());
            start += n as u64;
        }
        if stats.non_finite > 0 {
            return Err("audio mix produced non-finite samples".into());
        }
        let wav = encode_pcm16_stereo_wav_bytes(self.config.sample_rate, &pcm);
        fs::write(dir.join("mix.wav"), &wav).map_err(err)?;
        let header = format!(
            "broadsword media export v1\nsize {}x{}\nfps {}\nframes {frames}\nsample_rate {}\naudio_frames {audio_frames}\naudio_peak {:.6}\naudio_clipped {}\n",
            self.config.width,
            self.config.height,
            self.config.fps,
            self.config.sample_rate,
            stats.peak,
            stats.clipped,
        );
        fs::write(dir.join("manifest.txt"), header + &manifest).map_err(err)?;
        Ok(MediaExportReport {
            dir: dir.to_path_buf(),
            frames,
            frame_hashes: hashes,
            audio_frames,
            audio: stats,
            wav_bytes: wav.len(),
        })
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn export_destination(path: &Path) -> Result<PathBuf, String> {
    local(path)?;
    let path = std::path::absolute(path).map_err(err)?;
    let name = path.file_name().ok_or("Missing export directory name")?;
    let parent = path
        .parent()
        .ok_or("Missing output directory")?
        .canonicalize()
        .map_err(err)?;
    local(&parent)?;
    let path = parent.join(name);
    if path.try_exists().map_err(err)? {
        return Err("Choose a new export directory".into());
    }
    Ok(path)
}

fn staging_dir(dest: &Path) -> Result<PathBuf, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(err)?
        .as_nanos();
    let name = dest.file_name().ok_or("Missing export directory name")?;
    let staging = dest.with_file_name(format!(
        ".{}.partial-{}-{stamp}",
        name.to_string_lossy(),
        std::process::id()
    ));
    fs::create_dir(&staging).map_err(err)?;
    Ok(staging)
}

/// Result of a finished export.
#[derive(Debug, Clone)]
pub struct MediaExportReport {
    pub dir: PathBuf,
    pub frames: u64,
    pub frame_hashes: Vec<u64>,
    pub audio_frames: u64,
    pub audio: MixStats,
    pub wav_bytes: usize,
}

type ExportSlot = Arc<Mutex<Option<Result<MediaExportReport, String>>>>;

/// A pending export registered with the [`BackgroundComputePool`].
#[derive(Debug)]
pub struct MediaExportJob {
    pub job_id: u64,
    pub dest: PathBuf,
    pub frames: u64,
    slot: ExportSlot,
}

impl MediaExportJob {
    /// Returns the outcome once the worker has published it.
    pub fn try_take(&self) -> Option<Result<MediaExportReport, String>> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

// ---------------------------------------------------------------------------
// Live Studio wiring: the legacy Media clip list drives a generated NLE sequence.

fn frames_of(sec: f32, fps: u32) -> u64 {
    (f64::from(sec.max(0.0)) * f64::from(fps)).round() as u64
}

fn tint(name: &str) -> ([u8; 3], [u8; 3]) {
    let h = name.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    let c = |s: u32| 48 + ((h >> s) & 0x7f) as u8;
    ([c(0), c(7), c(14)], [c(21) / 3, c(3) / 3, c(10) / 3])
}

/// A track and the frame ranges already placed on it.
type Lane = (nle::TrackId, Vec<(u64, u64)>);

/// Build a workspace from the legacy Media clip list. Track 0 clips become
/// generated video reels, track 1 clips become tones on audio tracks, with
/// each clip's gain and 10 ms linear edge fades. Clips that overlap on a track
/// stack onto the next free track (topmost video wins), so no clip is dropped.
pub fn workspace_from_studio(
    media: &MediaStudioState,
    config: MediaWorkspaceConfig,
) -> Result<MediaWorkspace, String> {
    let fps = config.fps;
    let step = config.ticks_per_sec() / u64::from(fps);
    let mut edit = NleTimeline::new(config.ticks_per_sec(), u64::from(fps), 16, 64);
    let mut lanes: [Vec<Lane>; 2] = Default::default();
    let mut source = GeneratedSource::default();
    let mut sources = BTreeMap::new();
    let mut fades = BTreeMap::new();
    let mut gains = BTreeMap::new();
    let per_frame = u64::from(config.sample_rate / fps);
    for clip in &media.clips {
        let start = frames_of(clip.start_sec, fps);
        let len = frames_of(clip.duration_sec, fps).max(1);
        let audio = clip.track != 0;
        let kind = usize::from(audio);
        let free = lanes[kind]
            .iter()
            .position(|(_, used)| used.iter().all(|&(s, e)| start >= e || start + len <= s));
        let lane = match free {
            Some(i) => i,
            None => {
                let n = lanes[kind].len() + 1;
                let (name, k) = if audio {
                    (format!("A{n}"), TrackKind::Audio)
                } else {
                    (format!("V{n}"), TrackKind::Video)
                };
                lanes[kind].push((edit.add_track_kind(&name, k).map_err(err)?, Vec::new()));
                lanes[kind].len() - 1
            }
        };
        let (track, used) = &mut lanes[kind][lane];
        used.push((start, start + len));
        let asset = clip.id;
        let id = edit
            .add_clip(*track, asset, start * step, len * step, 0, len * step)
            .map_err(err)?;
        if audio {
            let samples = len * per_frame;
            let hz = 110.0 * f32::from(1 + (clip.id % 5) as u8);
            let tone: Vec<StereoF32> = (0..samples)
                .map(|i| {
                    let v = (std::f32::consts::TAU * hz * i as f32 / config.sample_rate as f32)
                        .sin()
                        * 0.25;
                    [v, v]
                })
                .collect();
            sources.insert(asset, Arc::from(tone));
            let edge = Fade::new(
                (u64::from(config.sample_rate) / 100).min(samples / 2),
                FadeCurve::Linear,
            );
            fades.insert(id, (edge, edge));
            gains.insert(id, clip.gain_db.clamp(-96.0, 24.0));
        } else {
            let (top, bottom) = tint(&clip.name);
            source.insert(
                asset,
                GeneratedReel {
                    frames: len,
                    top,
                    bottom,
                },
            );
        }
    }
    let mut ws = MediaWorkspace::new(config, edit, source)?;
    ws.set_audio(sources, fades, gains)?;
    Ok(ws)
}

/// Live Media Studio workspace state held by the app.
pub(crate) struct LiveMedia {
    ws: MediaWorkspace,
    clips: Vec<crate::studio_shell::MediaClip>,
    shown: Option<MediaFrame>,
    export: Option<MediaExportJob>,
}

impl DesktopStudioApp {
    fn media_studio_active(&self) -> bool {
        self.active_studio == StudioId::Media
            && matches!(
                self.workspace.active_mode,
                StudioMode::Media | StudioMode::Edit
            )
            && self.playtest.is_none()
    }

    /// True while the streaming NLE preview replaces the Media viewport picture.
    pub(crate) fn showing_media_workspace(&self) -> bool {
        self.media_workspace.is_some() && self.media_studio_active() && !self.showing_cut()
    }

    /// Open the streaming NLE workspace over the current Media clip list.
    pub fn open_media_workspace(&mut self) -> Result<(), String> {
        self.open_media_workspace_with(MediaWorkspaceConfig::LIVE)
    }

    /// As [`Self::open_media_workspace`] with an explicit output format.
    pub fn open_media_workspace_with(
        &mut self,
        config: MediaWorkspaceConfig,
    ) -> Result<(), String> {
        if !self.media_studio_active() {
            return Err("Switch to Media first".into());
        }
        if self
            .media_workspace
            .as_ref()
            .is_some_and(|l| l.export.is_some())
        {
            return Err("Wait for the media export to finish".into());
        }
        let media = &self.workspace.interactive.media;
        let ws = workspace_from_studio(media, config)?;
        self.media_workspace = Some(Box::new(LiveMedia {
            ws,
            clips: media.clips.clone(),
            shown: None,
            export: None,
        }));
        self.mode_status = "Media workspace open".into();
        Ok(())
    }

    /// Close the workspace. A running export keeps going on the pool and is not lost.
    pub fn close_media_workspace(&mut self) -> Result<(), String> {
        let live = self
            .media_workspace
            .as_ref()
            .ok_or("No media workspace open")?;
        if live.export.is_some() {
            return Err("Wait for the media export to finish".into());
        }
        self.media_workspace = None;
        Ok(())
    }

    /// Mutable access to the live workspace (grade, display transform, title, audio).
    pub fn media_workspace_mut(&mut self) -> Option<&mut MediaWorkspace> {
        self.media_workspace.as_mut().map(|l| &mut l.ws)
    }

    /// Composite the frame at the Media playhead, rebuilding the sequence if
    /// the clip list changed. Unchanged frames are served from the last result.
    pub fn media_workspace_frame(&mut self) -> Result<&MediaFrame, String> {
        let media = &self.workspace.interactive.media;
        let live = self
            .media_workspace
            .as_mut()
            .ok_or("No media workspace open")?;
        if live.clips != media.clips {
            let mut ws = workspace_from_studio(media, live.ws.config())?;
            ws.set_grade(live.ws.grade)?;
            ws.set_display(live.ws.display.clone())?;
            if let Some(title) = live.ws.title.take() {
                ws.set_title(title.comp, title.start_sec)?;
            }
            live.ws = ws;
            live.clips = media.clips.clone();
            live.shown = None;
        }
        let count = live.ws.frame_count();
        if count == 0 {
            return Err("Media timeline is empty".into());
        }
        let index = frames_of(media.playhead_sec, live.ws.config().fps).min(count - 1);
        if live.shown.as_ref().is_none_or(|f| f.index != index) {
            live.shown = Some(live.ws.render_frame(index)?);
        }
        Ok(live.shown.as_ref().expect("rendered"))
    }

    /// Start exporting the live workspace on the background pool. Returns the job id.
    pub fn start_media_workspace_export(&mut self, dest: &Path) -> Result<u64, String> {
        let live = self
            .media_workspace
            .as_mut()
            .ok_or("No media workspace open")?;
        if live.export.is_some() {
            return Err("A media export is already running".into());
        }
        let job = live.ws.spawn_export(&mut self.bg_pool, dest)?;
        let id = job.job_id;
        self.mode_status = format!("Exporting {} frames in the background", job.frames);
        live.export = Some(job);
        Ok(id)
    }

    /// Collect a finished export, if any. Called every Studio tick.
    pub fn poll_media_workspace_export(&mut self) -> Option<Result<MediaExportReport, String>> {
        let live = self.media_workspace.as_mut()?;
        let outcome = live.export.as_ref()?.try_take()?;
        live.export = None;
        self.mode_status = match &outcome {
            Ok(r) => format!("Exported {} frames to {}", r.frames, r.dir.display()),
            Err(e) => format!("Media export failed: {e}"),
        };
        Some(outcome)
    }

    /// Draw the streaming preview centred in the viewport with export progress.
    pub(crate) fn present_media_workspace(&mut self) {
        let progress = self
            .media_workspace
            .as_ref()
            .and_then(|l| l.export.as_ref())
            .and_then(|job| self.bg_pool.job_info(job.job_id))
            .map(|info| format!("EXPORT {:3.0}%  {}", info.progress * 100.0, info.summary));
        let (vx, vy, vw, vh) = VIEWPORT_RECT;
        let frame = self
            .media_workspace_frame()
            .map(|f| (f.width, f.height, f.rgba.clone()));
        let fb: &mut StudioFramebuffer = &mut self.framebuffer;
        fb.fill_rect(vx, vy, vw, vh, rgb(10, 12, 18));
        match frame {
            Ok((w, h, rgba)) => {
                let (w, h) = (w as i32, h as i32);
                let ox = vx + (vw - w) / 2;
                let oy = vy + (vh - h) / 2;
                let (fw, fh) = (fb.width(), fb.height());
                let pixels = fb.pixels_mut();
                for (y, row) in rgba.chunks(w as usize).enumerate() {
                    let py = oy + y as i32;
                    if py < 0 || py as usize >= fh {
                        continue;
                    }
                    let base = py as usize * fw;
                    for (x, p) in row.iter().enumerate() {
                        let px = ox + x as i32;
                        if (0..fw as i32).contains(&px) {
                            pixels[base + px as usize] = rgb(p[0], p[1], p[2]);
                        }
                    }
                }
            }
            Err(e) => fb.draw_text(
                vx + 16,
                vy + 16,
                1,
                &format!("Media preview: {e}"),
                rgb(249, 190, 97),
            ),
        }
        if let Some(text) = progress {
            fb.draw_text(vx + 16, vy + vh - 20, 1, &text, rgb(235, 240, 247));
        }
    }
}
