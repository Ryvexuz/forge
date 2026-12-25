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
//! Clips bound to a file decode it instead (see [`crate::media_import`]).
//! The Glass Orchard cut editor (`media_cut.rs`) and its MOV delivery are a
//! separate document and are unchanged.

use foundation::path::Canonical as _;
mod playback;
pub use playback::{MediaPlayback, MediaPlaybackReport};

use crate::{
    DesktopStudioApp,
    audio_mix::local,
    background_jobs::BackgroundComputePool,
    media_import::{
        AudioCheckpoint, Footage, FootageError, FootageVideo, MediaAccess, ReadError, load_audio,
    },
    studio_shell::{MediaStudioState, StudioId, StudioMode},
    viewport::{StudioFramebuffer, VIEWPORT_RECT, rgb},
};
use color::{
    ColorPipelineSpec,
    linear::srgb_to_linear_f32,
    ocio::{OcioViewConfig, ViewTransform, WorkingSpace},
};
use compositor::{ColorWheelsGrade, CompGraph, CompOp, ImageRgba, NodeId};
use foundation::hash::fnv1a64;
use mediaio::export_rgba_png_bytes;
use motion_graphics::{MotionComp, alpha_over_rgba8};
use nle::{
    AudioMixer, ClipId, Fade, FadeCurve, FrameSource, MixStats, NleTimeline, ResolutionTier,
    StereoF32, StreamingPreview, TrackKind,
};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::{BufWriter, Write as _},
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

/// [`FrameSource`] of [`GeneratedReel`]s, plus the decoded files of clips that
/// are bound to footage.
#[derive(Debug, Clone, Default)]
pub struct GeneratedSource {
    reels: BTreeMap<u32, GeneratedReel>,
    footage: BTreeMap<u32, FootageVideo>,
}

impl GeneratedSource {
    pub fn insert(&mut self, asset_id: u32, reel: GeneratedReel) {
        self.reels.insert(asset_id, reel);
    }
}

impl FrameSource for GeneratedSource {
    fn frame_count(&self, asset_id: u32) -> Option<u64> {
        match self.footage.get(&asset_id) {
            Some(video) => Some(video.end_frame()),
            None => self.reels.get(&asset_id).map(|r| r.frames),
        }
    }

    fn decode(&mut self, asset_id: u32, frame: u64, w: u32, h: u32) -> Result<Vec<u8>, String> {
        if self.footage.contains_key(&asset_id) {
            // One open decoder at a time: each can hold a lot of video memory.
            for (&id, video) in &mut self.footage {
                if id != asset_id {
                    video.close();
                }
            }
        }
        if let Some(video) = self.footage.get_mut(&asset_id) {
            if !video.contains_frame(frame) {
                return Err("footage frame out of range".into());
            }
            return video.decode(frame, w, h).map_err(err);
        }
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
    origins: BTreeMap<u32, u64>,
    fades: BTreeMap<ClipId, (Fade, Fade)>,
    gains_db: BTreeMap<ClipId, f32>,
    /// Files of bound clips that could not be decoded. Mixing is refused while
    /// there are any, so a missing file never turns into silence.
    offline: Vec<FootageError>,
}

/// Keep the original bindings with cached pictures and decoded audio. A
/// cache hit or a worker snapshot must not silently bypass a revoked grant.
#[derive(Clone, Default)]
struct References {
    access: MediaAccess,
    files: Vec<PathBuf>,
}

impl References {
    fn check(&self) -> Result<(), String> {
        for path in &self.files {
            self.access.check(path)?;
        }
        Ok(())
    }

    fn missing(&self) -> Result<Vec<PathBuf>, String> {
        let mut missing = Vec::new();
        for path in &self.files {
            self.access.check(path)?;
            if !path.is_file() {
                missing.push(path.clone());
            }
        }
        Ok(missing)
    }
}

/// NLE sequence + compositor grade + display transform + motion title + audio mix.
pub struct MediaWorkspace<S: FrameSource + Clone + Send + 'static = GeneratedSource> {
    config: MediaWorkspaceConfig,
    edit: NleTimeline,
    source: S,
    preview: StreamingPreview<S>,
    references: References,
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
            references: References::default(),
            grade,
            display,
            graph,
            nodes: [src, graded, shown],
            title: None,
            audio: Audio {
                sources: BTreeMap::new(),
                origins: BTreeMap::new(),
                fades: BTreeMap::new(),
                gains_db: BTreeMap::new(),
                offline: Vec::new(),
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

    /// Frame source the edit's video clips decode from (cloned for delivery renders).
    #[must_use]
    pub fn source(&self) -> &S {
        &self.source
    }

    #[must_use]
    pub fn preview(&self) -> &StreamingPreview<S> {
        &self.preview
    }

    #[must_use]
    pub fn display(&self) -> &ColorPipelineSpec {
        &self.display
    }

    #[must_use]
    pub fn grade(&self) -> ColorWheelsGrade {
        self.grade
    }

    #[must_use]
    pub fn title_comp(&self) -> Option<&MotionComp> {
        self.title.as_ref().map(|t| &t.comp)
    }

    #[must_use]
    pub fn title_start_sec(&self) -> Option<f64> {
        self.title.as_ref().map(|t| t.start_sec)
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
            origins: BTreeMap::new(),
            fades,
            gains_db,
            offline: Vec::new(),
        };
        self.install_audio(audio)
    }

    fn install_audio(&mut self, audio: Audio) -> Result<(), String> {
        Self::build_mixer(&self.edit, self.config.sample_rate, &audio)?;
        self.audio = audio;
        Ok(())
    }

    fn build_mixer(
        edit: &NleTimeline,
        sample_rate: u32,
        audio: &Audio,
    ) -> Result<AudioMixer, String> {
        AudioMixer::from_timeline_windows(
            edit,
            sample_rate,
            &audio.sources,
            &audio.origins,
            &audio.fades,
            &audio.gains_db,
        )
    }

    pub fn mixer(&self) -> Result<AudioMixer, String> {
        self.references.check()?;
        if let Some(e) = self.audio.offline.first() {
            return Err(e.to_string());
        }
        Self::build_mixer(&self.edit, self.config.sample_rate, &self.audio)
    }

    /// Composite output frame `index`: stream, grade, display transform, title.
    pub fn render_frame(&mut self, index: u64) -> Result<MediaFrame, String> {
        self.references.check()?;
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
            hash: fnv1a64(rgba.as_flattened()),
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
        copy.references = self.references.clone();
        copy.audio = Audio {
            sources: self.audio.sources.clone(),
            origins: self.audio.origins.clone(),
            fades: self.audio.fades.clone(),
            gains_db: self.audio.gains_db.clone(),
            offline: self.audio.offline.clone(),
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
        self.audio_frames(frames)
            .and_then(wav_data_len)
            .ok_or("export audio exceeds the 4 GiB WAV limit")?;
        let mixer = self.mixer()?;
        let mut worker = self.snapshot()?;
        let slot: ExportSlot = Arc::default();
        let out = Arc::clone(&slot);
        let target = dest.clone();
        let job_id = pool.spawn_job(format!("media export {}", dest.display()), move |ctx| {
            let result = worker.export_to(&target, frames, &mixer, |done, msg| {
                if ctx.is_cancelled() {
                    return Err("export cancelled".to_string());
                }
                ctx.set_progress(done, msg);
                Ok(())
            });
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

    fn audio_frames(&self, frames: u64) -> Option<u64> {
        frames.checked_mul(u64::from(self.config.sample_rate / self.config.fps))
    }

    /// Stage the export next to `target`, then publish it by rename. `progress`
    /// is consulted between every unit of work and once more right before the
    /// rename, so a cancel at any point leaves neither `target` nor staging.
    fn export_to(
        &mut self,
        target: &Path,
        frames: u64,
        mixer: &AudioMixer,
        mut progress: impl FnMut(f32, String) -> Result<(), String>,
    ) -> Result<MediaExportReport, String> {
        self.references.check()?;
        let staging = staging_dir(target)?;
        let result = self
            .export_into(&staging, frames, mixer, &mut progress)
            .and_then(|mut report| {
                progress(1.0, "publishing".into())?;
                self.references.check()?;
                ensure_absent(target, "export destination appeared during export")?;
                foundation::path::rename_folder(&staging, target).map_err(err)?;
                report.dir = target.to_path_buf();
                Ok(report)
            });
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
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
            write_new(&dir.join(&name), &png)?;
            let _ = writeln!(manifest, "{name} {:016x}", frame.hash);
            hashes.push(frame.hash);
        }
        let audio_frames = self.audio_frames(frames).ok_or("audio length overflow")?;
        self.references.check()?;
        let (wav_bytes, stats) = write_wav_stream(
            &dir.join("mix.wav"),
            self.config.sample_rate,
            audio_frames,
            mixer,
            |done| progress(0.95 + 0.04 * done, "mixing audio".into()),
        )?;
        progress(0.99, "writing manifest".into())?;
        let header = format!(
            "broadsword media export v1\nsize {}x{}\nfps {}\nframes {frames}\nsample_rate {}\naudio_frames {audio_frames}\naudio_peak {:.6}\naudio_clipped {}\n",
            self.config.width,
            self.config.height,
            self.config.fps,
            self.config.sample_rate,
            stats.peak,
            stats.clipped,
        );
        write_new(&dir.join("manifest.txt"), (header + &manifest).as_bytes())?;
        Ok(MediaExportReport {
            dir: dir.to_path_buf(),
            frames,
            frame_hashes: hashes,
            audio_frames,
            audio: stats,
            wav_bytes,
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
        .canonical()
        .map_err(err)?;
    local(&parent)?;
    let path = parent.join(name);
    ensure_absent(&path, "Choose a new export directory")?;
    Ok(path)
}

/// Fails unless nothing at all, not even a dangling symlink, exists at `path`.
fn ensure_absent(path: &Path, taken: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(taken.into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Create `path` exclusively (never through an existing file or symlink) and write `bytes`.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = fs::File::create_new(path).map_err(err)?;
    file.write_all(bytes).map_err(err)
}

/// Bytes of PCM16 stereo payload for `audio_frames`, if a RIFF/WAVE file can hold it.
fn wav_data_len(audio_frames: u64) -> Option<u32> {
    let len = u32::try_from(audio_frames.checked_mul(4)?).ok()?;
    len.checked_add(36)?;
    Some(len)
}

/// Canonical 44-byte PCM16 stereo RIFF/WAVE header for `data_len` payload bytes.
fn wav_header(sample_rate: u32, byte_rate: u32, data_len: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let fields: [&[u8]; 12] = [
        b"RIFF",
        &(data_len + 36).to_le_bytes(),
        b"WAVEfmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &2u16.to_le_bytes(),
        &sample_rate.to_le_bytes(),
        &byte_rate.to_le_bytes(),
        &4u16.to_le_bytes(),
        &16u16.to_le_bytes(),
        b"data",
        &data_len.to_le_bytes(),
    ];
    let mut at = 0;
    for f in fields {
        h[at..at + f.len()].copy_from_slice(f);
        at += f.len();
    }
    debug_assert_eq!(at, h.len());
    h
}

/// Stream the mix of `0..audio_frames` into a new PCM16 stereo WAV at `path`
/// in 8192-frame blocks, so export memory does not grow with timeline length.
/// `progress` receives the mixed fraction before each block and may abort.
fn write_wav_stream(
    path: &Path,
    sample_rate: u32,
    audio_frames: u64,
    mixer: &AudioMixer,
    mut progress: impl FnMut(f32) -> Result<(), String>,
) -> Result<(usize, MixStats), String> {
    let data_len = wav_data_len(audio_frames).ok_or("audio exceeds the 4 GiB WAV limit")?;
    let byte_rate = sample_rate
        .checked_mul(4)
        .ok_or("sample rate too high for WAV")?;
    let mut out = BufWriter::new(fs::File::create_new(path).map_err(err)?);
    out.write_all(&wav_header(sample_rate, byte_rate, data_len))
        .map_err(err)?;
    let mut stats = MixStats::default();
    let mut bytes = Vec::with_capacity(8192 * 4);
    let mut start = 0;
    while start < audio_frames {
        progress(start as f32 / audio_frames as f32)?;
        let n = (audio_frames - start).min(8192) as usize;
        let (block, s) = mixer.mix_pcm16(start, n);
        if s.non_finite > 0 {
            return Err("audio mix produced non-finite samples".into());
        }
        stats.merge(s);
        bytes.clear();
        bytes.extend(block.iter().flatten().flat_map(|v| v.to_le_bytes()));
        out.write_all(&bytes).map_err(err)?;
        start += n as u64;
    }
    out.into_inner()
        .map_err(|e| e.error().to_string())?
        .sync_all()
        .map_err(err)?;
    Ok((44 + data_len as usize, stats))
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

    /// Polls the export slot together with pool status so terminal jobs
    /// without a published result are reported instead of stalling.
    pub(crate) fn poll(
        &self,
        pool: &BackgroundComputePool,
    ) -> crate::dev_jobs::JobPoll<Result<MediaExportReport, String>> {
        crate::dev_jobs::poll_slot(pool, self.job_id, &self.slot)
    }
}

// ---------------------------------------------------------------------------
// Live Studio wiring: the legacy Media clip list drives a generated NLE sequence.

fn frames_of(sec: f32, fps: u32) -> u64 {
    (f64::from(sec.max(0.0)) * f64::from(fps)).round() as u64
}

/// Start and duration use independent rounding, even at a subframe boundary.
pub(crate) fn clip_frames(clip: &crate::studio_shell::MediaClip, fps: u32) -> (u64, u64) {
    (
        frames_of(clip.start_sec, fps),
        frames_of(clip.duration_sec, fps).max(1),
    )
}

fn tint(name: &str) -> ([u8; 3], [u8; 3]) {
    let h = name.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    let c = |s: u32| 48 + ((h >> s) & 0x7f) as u8;
    ([c(0), c(7), c(14)], [c(21) / 3, c(3) / 3, c(10) / 3])
}

/// The generated sound of an unbound audio clip.
fn tone(clip_id: u32, samples: u64, sample_rate: u32) -> Arc<[StereoF32]> {
    let hz = 110.0 * f32::from(1 + (clip_id % 5) as u8);
    (0..samples)
        .map(|i| {
            let v = (std::f32::consts::TAU * hz * i as f32 / sample_rate as f32).sin() * 0.25;
            [v, v]
        })
        .collect()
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
    workspace_with_footage(
        media,
        config,
        &BTreeMap::new(),
        &MediaAccess::default(),
        None,
    )
}

/// As [`workspace_from_studio`], with the clips in `bound` playing their files.
/// A file that cannot be decoded does not fail the build: its picture fails
/// when it is rendered, and its sound when it is mixed.
pub(crate) fn workspace_with_footage(
    media: &MediaStudioState,
    config: MediaWorkspaceConfig,
    bound: &BTreeMap<u32, Footage>,
    access: &MediaAccess,
    checkpoint: Option<&AudioCheckpoint<'_>>,
) -> Result<MediaWorkspace, String> {
    config.validate()?;
    crate::project_docs::media_ws::validate_live_audio_budget(media, config)?;
    let references = References {
        access: access.clone(),
        files: bound.values().map(|f| f.path.clone()).collect(),
    };
    references.check()?;
    let fps = config.fps;
    let step = config.ticks_per_sec() / u64::from(fps);
    let mut edit = NleTimeline::new(config.ticks_per_sec(), u64::from(fps), 16, 64);
    let mut lanes: [Vec<Lane>; 2] = Default::default();
    let mut source = GeneratedSource::default();
    let mut sources = BTreeMap::new();
    let mut origins = BTreeMap::new();
    let mut fades = BTreeMap::new();
    let mut gains = BTreeMap::new();
    let mut offline = Vec::new();
    let per_frame = u64::from(config.sample_rate / fps);
    for clip in &media.clips {
        let (start, len) = clip_frames(clip, fps);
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
        let footage = bound.get(&clip.id).map(|f| {
            let first = (f.source_in_sec * f64::from(fps)).round() as u64;
            (&f.path, first)
        });
        let first = footage.map_or(0, |(_, first)| first);
        let source_end = first
            .checked_add(len)
            .and_then(|end| end.checked_mul(step))
            .ok_or("media source interval overflow")?;
        let id = edit
            .add_clip(
                *track,
                asset,
                start * step,
                len * step,
                first * step,
                source_end,
            )
            .map_err(err)?;
        if audio {
            // Keep the original in-point on the edit while decoding only
            // the audible window. The mixer addresses samples within it.
            if first != 0 {
                origins.insert(asset, first * step);
            }
            let samples = len * per_frame;
            let sound = match footage {
                Some((path, first)) => {
                    match load_audio(
                        path,
                        first,
                        fps,
                        samples,
                        config.sample_rate,
                        access,
                        checkpoint,
                    ) {
                        Ok(sound) => sound,
                        Err(ReadError::Denied(problem)) => return Err(problem.to_string()),
                        Err(ReadError::Offline(problem)) => {
                            offline.push(problem);
                            Arc::from(vec![[0.0; 2]; samples as usize])
                        }
                    }
                }
                None => tone(clip.id, samples, config.sample_rate),
            };
            sources.insert(asset, sound);
            let edge = Fade::new(
                (u64::from(config.sample_rate) / 100).min(samples / 2),
                FadeCurve::Linear,
            );
            fades.insert(id, (edge, edge));
            gains.insert(id, clip.gain_db.clamp(-96.0, 24.0));
        } else if let Some((path, first)) = footage {
            source.footage.insert(
                asset,
                FootageVideo::new(path.clone(), first, len, fps, access.clone()),
            );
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
    ws.install_audio(Audio {
        sources,
        origins,
        fades,
        gains_db: gains,
        offline,
    })?;
    ws.references = references;
    Ok(ws)
}

/// Persistent snapshot of an open [`LiveMedia`] workspace.
pub(crate) struct LiveMediaSnapshot {
    pub config: MediaWorkspaceConfig,
    pub grade: ColorWheelsGrade,
    pub display: ColorPipelineSpec,
    pub title: Option<(MotionComp, f64)>,
}

/// Live Media Studio workspace state held by the app.
pub(crate) struct LiveMedia {
    ws: MediaWorkspace,
    // An outstanding transport cannot outlive or retain its source mix.
    mix_epoch: Arc<()>,
    // The public seconds field is f32. Keep the exact sample while playing
    // and across pause, including late frames of long projects.
    at_sample: Option<(f32, u64)>,
    clips: Vec<crate::studio_shell::MediaClip>,
    missing: Vec<PathBuf>,
    shown: Option<MediaFrame>,
    export: Option<MediaExportJob>,
}

impl LiveMedia {
    fn new(media: &MediaStudioState, ws: MediaWorkspace) -> Result<Self, String> {
        Ok(Self {
            missing: ws.references.missing()?,
            mix_epoch: Arc::new(()),
            at_sample: None,
            ws,
            clips: media.clips.clone(),
            shown: None,
            export: None,
        })
    }

    pub(crate) fn snapshot_state(&self) -> LiveMediaSnapshot {
        LiveMediaSnapshot {
            config: self.ws.config,
            grade: self.ws.grade,
            display: self.ws.display.clone(),
            title: self
                .ws
                .title
                .as_ref()
                .map(|t| (t.comp.clone(), t.start_sec)),
        }
    }

    pub(crate) fn restore(
        media: &MediaStudioState,
        snapshot: LiveMediaSnapshot,
        bound: &BTreeMap<u32, Footage>,
        access: &MediaAccess,
    ) -> Result<Self, String> {
        let mut ws = workspace_with_footage(media, snapshot.config, bound, access, None)?;
        ws.set_grade(snapshot.grade)?;
        ws.set_display(snapshot.display)?;
        if let Some((comp, start_sec)) = snapshot.title {
            ws.set_title(comp, start_sec)?;
        }
        Self::new(media, ws)
    }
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
        let bound = self.media_import.bindings(&media.clips);
        let ws = workspace_with_footage(media, config, &bound, &self.media_import.access, None)?;
        let prepared = LiveMedia::new(media, ws)?;
        self.media_import.sync(&media.clips);
        self.media_workspace = Some(Box::new(prepared));
        self.mode_status = match self.footage_problem() {
            Some(problem) => format!("{problem}. Media workspace open"),
            None => "Media workspace open".into(),
        };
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

    /// Read-only access to the live workspace (config, edit, grade, display, title).
    #[must_use]
    pub fn media_workspace(&self) -> Option<&MediaWorkspace> {
        self.media_workspace.as_ref().map(|l| &l.ws)
    }

    /// Mutable access to the live workspace (grade, display transform, title, audio).
    /// The cached preview frame is dropped, since any edit may change the picture.
    pub fn media_workspace_mut(&mut self) -> Option<&mut MediaWorkspace> {
        self.media_workspace.as_mut().map(|l| {
            l.shown = None;
            l.mix_epoch = Arc::new(());
            &mut l.ws
        })
    }

    /// First bound file that cannot be used, if any.
    fn footage_problem(&self) -> Option<FootageError> {
        self.media_footage().into_iter().find_map(|f| f.problem)
    }

    pub(crate) fn check_media_preview_budget(&self) -> Result<(), String> {
        let config = if let Some(live) = &self.media_workspace {
            live.ws.config()
        } else if self.media_studio_active() {
            MediaWorkspaceConfig::LIVE
        } else {
            return Ok(());
        };
        crate::project_docs::media_ws::validate_live_audio_budget(
            &self.workspace.interactive.media,
            config,
        )
    }

    /// Prepare against the proposed edit list. Keep the prior frame, grade
    /// and export untouched until the edit and driver can both commit.
    pub(crate) fn prepare_media_preview(
        &self,
        media: &MediaStudioState,
        bound: &BTreeMap<u32, Footage>,
        open: bool,
    ) -> Result<Option<Box<LiveMedia>>, String> {
        let access = &self.media_import.access;
        let preview = if let Some(live) = &self.media_workspace {
            LiveMedia::restore(media, live.snapshot_state(), bound, access)?
        } else if open && self.media_studio_active() {
            let ws =
                workspace_with_footage(media, MediaWorkspaceConfig::LIVE, bound, access, None)?;
            LiveMedia::new(media, ws)?
        } else {
            // A script may attach sources without opening a foreground editor.
            return Ok(None);
        };
        Ok(Some(Box::new(preview)))
    }

    pub(crate) fn install_media_preview(&mut self, prepared: Option<Box<LiveMedia>>) {
        if let Some(mut next) = prepared {
            next.export = self
                .media_workspace
                .as_mut()
                .and_then(|live| live.export.take());
            self.media_workspace = Some(next);
            if let Some(problem) = self.media_preview_problem() {
                self.mode_status = problem.to_string();
            }
        }
    }

    fn media_preview_problem(&self) -> Option<FootageError> {
        let live = self.media_workspace.as_ref()?;
        live.missing
            .first()
            .cloned()
            .map(FootageError::Missing)
            .or_else(|| live.ws.audio.offline.first().cloned())
    }

    pub(crate) fn media_source_status(&mut self, status: String) {
        self.mode_status = match self.media_preview_problem() {
            Some(problem) => format!("{problem}. {status}"),
            None => status,
        };
    }

    fn rebuild_media_workspace(&mut self) -> Result<(), String> {
        let media = &self.workspace.interactive.media;
        let bound = self.media_import.bindings(&media.clips);
        let preview = self.prepare_media_preview(media, &bound, false)?;
        self.media_import.sync(&media.clips);
        self.install_media_preview(preview);
        Ok(())
    }

    // Refresh before advancing either stream. Even a still frame or a
    // previously queued mix must respect revoked access and missing files.
    fn refresh_media_workspace(&mut self) -> Result<(), String> {
        let live = self
            .media_workspace
            .as_ref()
            .ok_or("No media workspace open")?;
        let missing = live.ws.references.missing()?;
        let changed = missing != live.missing;
        let recovered = changed && missing.is_empty();
        if changed || live.clips != self.workspace.interactive.media.clips {
            self.rebuild_media_workspace()?;
            if recovered {
                self.media_source_status("Media sources available".into());
            }
        }
        Ok(())
    }

    /// Composite the playhead frame. Invalidate the decoded picture and mix
    /// on disappearance and return, even at an unchanged playhead.
    pub fn media_workspace_frame(&mut self) -> Result<&MediaFrame, String> {
        self.refresh_media_workspace()?;
        let media = &self.workspace.interactive.media;
        let live = self
            .media_workspace
            .as_mut()
            .ok_or("No media workspace open")?;
        let count = live.ws.frame_count();
        if count == 0 {
            return Err("Media timeline is empty".into());
        }
        let config = live.ws.config();
        let index = match live.at_sample {
            Some((sec, sample)) if sec == media.playhead_sec => {
                sample / u64::from(config.sample_rate / config.fps)
            }
            _ => {
                live.at_sample = None;
                frames_of(media.playhead_sec, config.fps)
            }
        }
        .min(count - 1);
        if live.shown.as_ref().is_none_or(|f| f.index != index) {
            live.shown = Some(live.ws.render_frame(index)?);
        }
        Ok(live.shown.as_ref().expect("rendered"))
    }

    /// Start exporting the live workspace on the background pool. Returns the job id.
    pub fn start_media_workspace_export(&mut self, dest: &Path) -> Result<u64, String> {
        if self.media_workspace.is_some()
            && let Some(problem) = self.footage_problem()
        {
            return Err(problem.to_string());
        }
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

    /// Background-pool id of the export still owned by the workspace, if any.
    /// Becomes `None` once the outcome has been collected and the job reaped.
    pub fn media_workspace_export_job(&self) -> Option<u64> {
        self.media_workspace
            .as_ref()
            .and_then(|l| l.export.as_ref())
            .map(|job| job.job_id)
    }

    /// Collect a finished export, if any. Called every Studio tick.
    pub fn poll_media_workspace_export(&mut self) -> Option<Result<MediaExportReport, String>> {
        // Give the right half of a new split its file before the next edit.
        self.media_import
            .sync(&self.workspace.interactive.media.clips);
        let live = self.media_workspace.as_mut()?;
        let job = live.export.as_ref()?;
        let job_id = job.job_id;
        let outcome = match job.poll(&self.bg_pool) {
            crate::dev_jobs::JobPoll::Pending => return None,
            crate::dev_jobs::JobPoll::Ready(outcome) => outcome,
            crate::dev_jobs::JobPoll::TerminatedWithoutResult(reason) => Err(reason),
        };
        live.export = None;
        // The worker has finished or been cancelled, so joining its thread returns promptly.
        if let Some(handle) = self.bg_pool.take_job(job_id) {
            handle.wait();
        }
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
                // Clip to the viewport and the framebuffer so an oversized
                // workspace never paints over the Studio chrome.
                let (fw, fh) = (fb.width() as i32, fb.height() as i32);
                let xs = vx.max(0)..(vx + vw).min(fw);
                let ys = vy.max(0)..(vy + vh).min(fh);
                let pixels = fb.pixels_mut();
                for (y, row) in rgba.chunks(w as usize).enumerate() {
                    let py = oy + y as i32;
                    if !ys.contains(&py) {
                        continue;
                    }
                    let base = py as usize * fw as usize;
                    for (x, p) in row.iter().enumerate() {
                        let px = ox + x as i32;
                        if xs.contains(&px) {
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

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: MediaWorkspaceConfig = MediaWorkspaceConfig {
        width: 64,
        height: 36,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 1 << 20,
    };

    fn small() -> MediaWorkspace {
        workspace_from_studio(&MediaStudioState::default(), SMALL).unwrap()
    }

    fn scratch(prefix: &str) -> PathBuf {
        crate::scratch::create_dir(foundation::native::resolve_scratch_dir(None), prefix)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn streamed_wav_matches_the_whole_buffer_encoder_bit_for_bit() {
        let ws = small();
        let mixer = ws.mixer().unwrap();
        // Not a multiple of the 8192-frame block, so the tail block is short.
        let audio_frames = 3 * 8192 + 1234;
        let dir = scratch("media-ws-wav");
        let path = dir.join("mix.wav");
        let mut calls = 0;
        let (len, stats) = write_wav_stream(&path, 48_000, audio_frames, &mixer, |_| {
            calls += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, 4);
        let (pcm, whole) = mixer.mix_pcm16(0, audio_frames as usize);
        let flat: Vec<i16> = pcm.into_iter().flatten().collect();
        let expected = mediaio::encode_pcm16_stereo_wav_bytes(48_000, &flat);
        let written = fs::read(&path).unwrap();
        assert_eq!(len, written.len());
        assert_eq!(written, expected);
        assert_eq!(stats.frames, whole.frames);
        assert_eq!(stats.clipped, whole.clipped);
        assert!(stats.peak > 0.0 && stats.peak == whole.peak);
        // Exclusive create: an existing file is never overwritten.
        assert!(write_wav_stream(&path, 48_000, 16, &mixer, |_| Ok(())).is_err());
        assert_eq!(fs::read(&path).unwrap(), expected);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wav_longer_than_riff_limit_is_refused_before_any_write() {
        let max = (u64::from(u32::MAX) - 36) / 4;
        assert_eq!(wav_data_len(max), Some(u32::try_from(max * 4).unwrap()));
        assert_eq!(wav_data_len(max + 1), None);
        assert_eq!(wav_data_len(u64::MAX), None);
        let ws = small();
        let mixer = ws.mixer().unwrap();
        let dir = scratch("media-ws-wav-limit");
        let path = dir.join("mix.wav");
        let e = write_wav_stream(&path, 48_000, max + 1, &mixer, |_| Ok(())).unwrap_err();
        assert!(e.contains("4 GiB"), "{e}");
        assert!(!path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Cancel at each late stage: after the last frame (during the audio mix),
    /// before the manifest, and right before the publishing rename.
    #[test]
    fn late_cancel_never_publishes_and_removes_staging() {
        for stage in ["mixing audio", "writing manifest", "publishing"] {
            let mut ws = small();
            let frames = ws.frame_count();
            let mixer = ws.mixer().unwrap();
            let dir = scratch("media-ws-late-cancel");
            let target = dir.join("out");
            let mut reached = false;
            let e = ws
                .export_to(&target, frames, &mixer, |_, msg| {
                    if msg == stage {
                        reached = true;
                        // Staged work exists at this point and must be cleaned up.
                        let staged = names(&dir);
                        assert_eq!(staged.len(), 1, "{staged:?}");
                        assert!(staged[0].starts_with(".out.partial-"));
                        return Err("export cancelled".into());
                    }
                    Ok(())
                })
                .unwrap_err();
            assert!(reached, "{stage}");
            assert_eq!(e, "export cancelled");
            assert!(!target.exists(), "{stage}");
            assert!(names(&dir).is_empty(), "{stage}: staging left behind");
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn export_files_are_never_written_through_planted_symlinks() {
        use std::os::unix::fs::symlink;
        let mut ws = small();
        let mixer = ws.mixer().unwrap();
        let dir = scratch("media-ws-symlink");
        let staging = dir.join("staging");
        fs::create_dir(&staging).unwrap();
        let victim = dir.join("victim.txt");
        fs::write(&victim, b"keep").unwrap();
        for name in ["frame_00000.png", "mix.wav", "manifest.txt"] {
            fs::remove_file(staging.join("frame_00000.png")).ok();
            fs::remove_file(staging.join("mix.wav")).ok();
            fs::remove_file(staging.join("manifest.txt")).ok();
            symlink(&victim, staging.join(name)).unwrap();
            let e = ws.export_into(&staging, 1, &mixer, |_, _| Ok(()));
            assert!(e.is_err(), "{name} was written through a symlink");
            assert_eq!(fs::read(&victim).unwrap(), b"keep", "{name}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn zero_fps_is_rejected_before_any_division() {
        let config = MediaWorkspaceConfig { fps: 0, ..SMALL };
        assert!(workspace_from_studio(&MediaStudioState::default(), config).is_err());
    }
}
