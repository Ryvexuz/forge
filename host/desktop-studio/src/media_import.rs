//! Footage import for the Media studio (W16-C).
//!
//! A clip on the Media timeline can be bound to a video or audio file. Bound
//! clips are decoded through `mediaio`; every other clip keeps its generated
//! picture or tone. Bindings are saved with the project (`project_docs::media_ws`).
//!
//! - Video clips (track 0) show the file's first video track, fitted into the
//!   output frame with black bars. Audio clips play the first audio track.
//! - A clip longer than its file holds the last picture, or falls silent.
//! - Splitting a bound clip gives the right half the same file, starting where
//!   the left half stops.
//! - A file that has moved or cannot be decoded never blocks opening a project.
//!   [`DesktopStudioApp::media_footage`] reports it, its frames fail with the
//!   same message, and exports are refused until it is fixed.

use foundation::path::Canonical as _;
use crate::{DesktopStudioApp, audio_mix::local, studio_shell::MediaClip};
use mediaio::{
    audio::{AudioBuffer, AudioSampleFormat, Pcm16StereoResampler},
    codec::{CodecId, ColorMetadata, Rational, VideoCodec},
    container::{TrackKind, probe_file},
    ffmpeg_native::FfmpegNative,
    limits::DecodeLimits,
    pipeline::{AudioStreamReader, SeekMode, VideoStreamReader},
    video::VideoFrame,
    wav::decode_wav,
};
use nle::StereoF32;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Longest file path a project stores.
pub(crate) const MAX_PATH_BYTES: usize = 4096;
/// Latest start inside a file, in seconds.
pub(crate) const MAX_SOURCE_IN_SEC: f64 = 86_400.0;
/// Largest WAV file read into memory when FFmpeg's demuxer does not list its format.
const MAX_WAV_BYTES: usize = 1 << 30;

/// Footage is streamed, so its file size is not a memory limit. Picture
/// dimensions stay bounded by `max_pixels`.
const LIMITS: DecodeLimits = DecodeLimits {
    max_bytes: usize::MAX,
    ..DecodeLimits::standard_4k()
};

/// The file a clip plays and where in it the clip starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Footage {
    pub path: PathBuf,
    pub source_in_sec: f64,
}

/// What a footage file holds for the clip it is bound to.
#[derive(Debug, Clone, PartialEq)]
pub struct FootageInfo {
    pub codec: &'static str,
    pub duration_sec: Option<f64>,
    /// Picture size, for video.
    pub size: Option<(u32, u32)>,
    /// Sample rate in Hz, for audio.
    pub sample_rate: Option<u32>,
}

/// Why a footage file cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FootageError {
    /// Nothing is at the saved path: the file was moved, renamed or deleted.
    Missing(PathBuf),
    /// The FFmpeg libraries that decode footage could not be loaded.
    FfmpegUnavailable { path: PathBuf, detail: String },
    /// The file is there but cannot be decoded for this clip.
    Unusable { path: PathBuf, detail: String },
}

impl fmt::Display for FootageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(path) => write!(f, "Missing media file: {}", path.display()),
            Self::FfmpegUnavailable { path, detail } => write!(
                f,
                "FFmpeg is unavailable, so {} cannot be decoded: {detail}",
                path.display()
            ),
            Self::Unusable { path, detail } => {
                write!(f, "Cannot use media file {}: {detail}", path.display())
            }
        }
    }
}

impl std::error::Error for FootageError {}

/// One bound clip as reported by [`DesktopStudioApp::media_footage`].
#[derive(Debug, Clone, PartialEq)]
pub struct ClipFootage {
    pub clip_id: u32,
    pub clip_name: String,
    pub footage: Footage,
    /// `None` when the file can be decoded.
    pub problem: Option<FootageError>,
}

// ---------------------------------------------------------------------------
// Bindings

/// A clip as it was when its binding was last checked. `name` and `start_sec`
/// tell a clip apart from a later one that reuses its id after an undo.
#[derive(Debug, Clone)]
struct Known {
    name: String,
    track: u8,
    start_sec: f32,
    footage: Option<Footage>,
}

type CheckPath = dyn Fn(&Path) -> Result<(), String> + Send + Sync;

/// A caller's current authority, shared by the bindings and every decoder or
/// worker snapshot derived from them. It never comes from the project file.
#[derive(Clone, Default)]
pub(crate) struct MediaAccess(Option<Arc<CheckPath>>);

impl fmt::Debug for MediaAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaAccess")
            .field("checked", &self.0.is_some())
            .finish()
    }
}

impl MediaAccess {
    pub(crate) fn new(check: impl Fn(&Path) -> Result<(), String> + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(check)))
    }

    pub(crate) fn check(&self, path: &Path) -> Result<(), String> {
        if let Some(check) = &self.0 {
            if !path.is_absolute() {
                return Err(format!("Unresolved footage path {}", path.display()));
            }
            check(path)?;
        }
        Ok(())
    }

    fn before_read(&self, path: &Path) -> ReadResult<()> {
        self.check(path)
            .map_err(|e| ReadError::Denied(unusable(path, e)))
    }
}

/// A denied or cancelled read must abort preparation. Only ordinary decoding
/// failures can become an offline clip for interactive relinking.
pub(crate) enum ReadError {
    Denied(FootageError),
    Offline(FootageError),
}

impl From<FootageError> for ReadError {
    fn from(value: FootageError) -> Self {
        Self::Offline(value)
    }
}

impl ReadError {
    fn report(self) -> FootageError {
        match self {
            Self::Denied(e) | Self::Offline(e) => e,
        }
    }
}

type ReadResult<T> = Result<T, ReadError>;

/// Footage bindings by clip id. Empty until the first clip is bound.
#[derive(Debug, Default, Clone)]
pub(crate) struct State {
    clips: BTreeMap<u32, Known>,
    pub(crate) access: MediaAccess,
}

impl State {
    /// State of a freshly loaded project.
    pub(crate) fn restored(
        clips: &[MediaClip],
        mut bound: BTreeMap<u32, Footage>,
        access: MediaAccess,
    ) -> Self {
        let mut state = Self {
            access,
            ..Self::default()
        };
        if !bound.is_empty() {
            state.clips = clips
                .iter()
                .map(|c| (c.id, known(c, bound.remove(&c.id))))
                .collect();
        }
        state
    }

    /// Binding of every clip in `clips`, following splits made since the last
    /// [`Self::sync`].
    pub(crate) fn bindings(&self, clips: &[MediaClip]) -> BTreeMap<u32, Footage> {
        self.synced(clips)
            .into_iter()
            .filter_map(|(id, k)| Some((id, k.footage?)))
            .collect()
    }

    /// Remember only present clips. The app's history owns the exact bindings
    /// for redo, including a previous use of the same id at the same time.
    pub(crate) fn sync(&mut self, clips: &[MediaClip]) {
        self.clips = self.synced(clips);
    }

    fn synced(&self, clips: &[MediaClip]) -> BTreeMap<u32, Known> {
        let mut out = BTreeMap::new();
        if self.clips.is_empty() {
            return out;
        }
        let mut order: Vec<&MediaClip> = clips.iter().collect();
        // Left halves first: they start earlier than the halves cut from them.
        order.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));
        for &clip in &order {
            let before = self
                .clips
                .get(&clip.id)
                .filter(|k| k.name == clip.name && k.track == clip.track);
            let footage = match before {
                Some(k) if k.start_sec.to_bits() == clip.start_sec.to_bits() => k.footage.clone(),
                // A new right half, or a clip that was moved.
                _ => match split_parent(clip, &order) {
                    Some(left) => out.get(&left.id).and_then(|k: &Known| {
                        let mut footage = k.footage.clone()?;
                        footage.source_in_sec +=
                            f64::from(clip.start_sec) - f64::from(left.start_sec);
                        Some(footage)
                    }),
                    None => before.and_then(|k| k.footage.clone()),
                },
            };
            out.insert(clip.id, known(clip, footage));
        }
        out
    }

    fn set(&mut self, clips: &[MediaClip], id: u32, footage: Option<Footage>) {
        self.sync(clips);
        // The first binding also records the unbound clips, so that later
        // checks do not mistake them for new halves.
        for clip in clips {
            self.clips
                .entry(clip.id)
                .or_insert_with(|| known(clip, None));
        }
        if let Some(k) = self.clips.get_mut(&id) {
            k.footage = footage;
        }
    }
}

fn known(clip: &MediaClip, footage: Option<Footage>) -> Known {
    Known {
        name: clip.name.clone(),
        track: clip.track,
        start_sec: clip.start_sec,
        footage,
    }
}

/// The clip `right` was split from. A split names the right half `<left>_B`.
fn split_parent<'a>(right: &MediaClip, clips: &[&'a MediaClip]) -> Option<&'a MediaClip> {
    let name = right.name.strip_suffix("_B")?;
    clips
        .iter()
        .copied()
        .filter(|c| c.name == name && c.track == right.track && c.start_sec < right.start_sec)
        .max_by(|a, b| a.start_sec.total_cmp(&b.start_sec))
}

/// A path the project file can hold.
pub(crate) fn storable_path(path: &Path) -> Result<&str, String> {
    let text = path.to_str().ok_or("Media file path is not valid UTF-8")?;
    if text.is_empty() || text.len() > MAX_PATH_BYTES || text.chars().any(char::is_control) {
        return Err("Media file path is empty, too long or has control characters".into());
    }
    Ok(text)
}

/// Names that an export must leave intact, independent of any decoder or
/// cached preview. No export can own the name of the open project or level,
/// even on a timeline that uses no footage files.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExportSources {
    project: Option<PathBuf>,
    level: Option<PathBuf>,
    policy: Option<crate::agent_studio_tools::access::FilePolicy>,
    footage: BTreeSet<PathBuf>,
    access: MediaAccess,
}

impl DesktopStudioApp {
    pub(crate) fn export_sources(&self) -> ExportSources {
        ExportSources {
            project: self.project_path(),
            level: self.level_destination(),
            policy: self.session_files.policy.clone(),
            ..self.bound_footage_sources()
        }
    }

    /// Only the open level, for exports that never replace footage. They stay
    /// usable when a clip's file is not accessible to the caller.
    pub(crate) fn open_level_source(&self) -> ExportSources {
        ExportSources {
            level: self.level_destination(),
            ..ExportSources::default()
        }
    }

    pub(crate) fn bound_footage_sources(&self) -> ExportSources {
        let clips = &self.workspace.interactive.media.clips;
        ExportSources {
            footage: self
                .media_import
                .bindings(clips)
                .into_values()
                .map(|f| f.path)
                .collect(),
            access: self.media_import.access.clone(),
            ..ExportSources::default()
        }
    }
}

impl ExportSources {
    /// Publication uses rename. Follow source links and resolve alternate
    /// spellings, but two distinct hard links retain independent names.
    pub(crate) fn check_outputs<'a>(
        &self,
        outputs: impl IntoIterator<Item = &'a Path>,
    ) -> Result<(), String> {
        if self.project.is_none() && self.level.is_none() && self.footage.is_empty() {
            return Ok(());
        }
        let resolve = |path: &Path| {
            path.canonical()
                .or_else(|err| match err.kind() {
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
                        // An unsaved or removed file may still have a real
                        // parent. Resolve aliases such as dir/../edit.mp4.
                        let absolute = std::path::absolute(path)?;
                        if let (Some(parent), Some(name)) =
                            (absolute.parent(), absolute.file_name())
                            && let Ok(folder) = parent.canonical()
                        {
                            return Ok(folder.join(name));
                        }
                        Ok(absolute)
                    }
                    _ => Err(err),
                })
                .map_err(|e| format!("check media path {}: {e}", path.display()))
        };
        let targets = outputs
            .into_iter()
            .map(|path| Ok((resolve(path)?, path)))
            .collect::<Result<BTreeMap<_, _>, String>>()?;
        if let Some(project) = &self.project {
            if let Some(policy) = &self.policy {
                policy.check(project)?;
            }
            if let Some(target) = targets.get(&resolve(project)?) {
                return Err(format!(
                    "Cannot overwrite the open project at {}. Choose a different output.",
                    target.display()
                ));
            }
        }
        if let Some(level) = &self.level
            && let Some(target) = targets.get(&resolve(level)?)
        {
            return Err(format!(
                "Cannot overwrite the open level at {}. Choose a different output.",
                target.display()
            ));
        }
        for path in &self.footage {
            self.access.check(path)?;
            if let Some(target) = targets.get(&resolve(path)?) {
                return Err(format!(
                    "Cannot overwrite bound footage at {}. Choose a different output.",
                    target.display()
                ));
            }
        }
        Ok(())
    }
}

impl DesktopStudioApp {
    /// Bind the clip `clip_id` to a video or audio file. Video clips need a
    /// video track and audio clips an audio track. The start of the file is
    /// decoded first, so an unusable file is refused and nothing changes.
    pub fn bind_media_clip(&mut self, clip_id: u32, path: &Path) -> Result<FootageInfo, String> {
        let track = self.media_clip(clip_id)?.track;
        local(path)?;
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        storable_path(&path)?;
        self.check_media_preview_budget()?;
        let info = check_decodes(&path, track != 0, &self.media_import.access)
            .map_err(|e| e.report().to_string())?;
        let footage = Footage {
            path,
            source_in_sec: 0.0,
        };
        let status = format!("Bound {}", footage.path.display());
        self.change_media_binding(clip_id, Some(footage))?;
        self.media_source_status(status);
        Ok(info)
    }

    /// Return a clip to its generated picture or tone. `false` if it was not bound.
    pub fn unbind_media_clip(&mut self, clip_id: u32) -> Result<bool, String> {
        self.media_clip(clip_id)?;
        let clips = &self.workspace.interactive.media.clips;
        if !self.media_import.bindings(clips).contains_key(&clip_id) {
            return Ok(false);
        }
        self.change_media_binding(clip_id, None)?;
        self.media_source_status("Clip uses generated content".into());
        Ok(true)
    }

    /// Every bound clip in timeline list order, with its file checked now.
    #[must_use]
    pub fn media_footage(&self) -> Vec<ClipFootage> {
        let clips = &self.workspace.interactive.media.clips;
        let mut bound = self.media_import.bindings(clips);
        clips
            .iter()
            .filter_map(|clip| {
                let footage = bound.remove(&clip.id)?;
                Some(ClipFootage {
                    clip_id: clip.id,
                    clip_name: clip.name.clone(),
                    problem: probe(&footage.path, clip.track != 0, &self.media_import.access)
                        .err()
                        .map(ReadError::report),
                    footage,
                })
            })
            .collect()
    }

    fn media_clip(&self, clip_id: u32) -> Result<&MediaClip, String> {
        let clips = &self.workspace.interactive.media.clips;
        clips
            .iter()
            .find(|c| c.id == clip_id)
            .ok_or_else(|| format!("No media clip with id {clip_id}"))
    }

    fn change_media_binding(
        &mut self,
        clip_id: u32,
        footage: Option<Footage>,
    ) -> Result<(), String> {
        let mut next = self.media_import.clone();
        let open = footage.is_some();
        next.set(&self.workspace.interactive.media.clips, clip_id, footage);
        self.record_media_binding(next, open)
    }
}

// ---------------------------------------------------------------------------
// Opening files

fn unusable(path: &Path, detail: impl fmt::Display) -> FootageError {
    FootageError::Unusable {
        path: path.to_owned(),
        detail: detail.to_string(),
    }
}

/// Snapshot a file only after checking the caller's current authority.
pub(crate) fn footage_metadata(
    path: &Path,
    access: &MediaAccess,
) -> Result<std::fs::Metadata, String> {
    check_present(path, access).map_err(|error| error.report().to_string())
}

fn check_present(path: &Path, access: &MediaAccess) -> ReadResult<std::fs::Metadata> {
    // Checked again here because the path may come from a project file.
    local(path).map_err(|e| unusable(path, e))?;
    access.before_read(path)?;
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(meta),
        Ok(_) => Err(unusable(path, "not a regular file").into()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Err(FootageError::Missing(path.to_owned()).into())
        }
        Err(e) => Err(unusable(path, e).into()),
    }
}

fn ffmpeg(path: &Path) -> Result<&'static FfmpegNative, FootageError> {
    FfmpegNative::global().map_err(|e| FootageError::FfmpegUnavailable {
        path: path.to_owned(),
        detail: e.to_string(),
    })
}

/// Check even video clips that the poster won't need to decode.
pub(crate) fn check_video_header(path: &Path, access: &MediaAccess) -> Result<(), String> {
    probe(path, false, access)
        .map(|_| ())
        .map_err(|error| error.report().to_string())
}

/// Refuses footage that names other files, such as a playlist. A copy of it
/// alone would not play.
pub(crate) fn check_self_contained(path: &Path) -> Result<(), String> {
    const NAMES_OTHER_FILES: [&str; 8] = [
        "applehttp",
        "avisynth",
        "concat",
        "dash",
        "hls",
        "imf",
        "sdp",
        "vapoursynth",
    ];
    local(path)?;
    ffmpeg(path).map_err(|e| e.to_string())?;
    let format = match probe_file(path, &LIMITS) {
        Ok(info) => info.format_name,
        // The WAV files FFmpeg's demuxer refuses are read by `read_wav`.
        Err(e) => match read_wav(path, &MediaAccess::default(), None) {
            Ok(Some(_)) => return Ok(()),
            _ => return Err(unusable(path, e).to_string()),
        },
    };
    let numbered = path.to_string_lossy().contains('%');
    if format
        .split(',')
        .any(|name| NAMES_OTHER_FILES.contains(&name) || (name == "image2" && numbered))
    {
        return Err(format!(
            "it is a {format} list of other files. Bind the clip to the media file itself"
        ));
    }
    Ok(())
}

/// Read the file's header without decoding it.
fn probe(path: &Path, audio: bool, access: &MediaAccess) -> ReadResult<FootageInfo> {
    check_present(path, access)?;
    ffmpeg(path)?;
    access.before_read(path)?;
    let info = probe_file(path, &LIMITS).map_err(|e| unusable(path, e))?;
    let kind = if audio {
        TrackKind::Audio
    } else {
        TrackKind::Video
    };
    let Some(track) = info.tracks.iter().find(|t| t.kind == kind) else {
        if audio && let Some(wav) = read_wav(path, access, None)? {
            return Ok(FootageInfo {
                codec: "wav",
                duration_sec: Some(wav.frame_count() as f64 / f64::from(wav.sample_rate)),
                size: None,
                sample_rate: Some(wav.sample_rate),
            });
        }
        return Err(unusable(
            path,
            if audio {
                "it has no audio track that can be decoded"
            } else {
                "it has no video track that can be decoded"
            },
        )
        .into());
    };
    if !audio {
        yuv_coding(track.codec, track.color).map_err(|e| unusable(path, e))?;
    }
    let tb = track.time_base;
    Ok(FootageInfo {
        codec: track.codec.as_str(),
        duration_sec: track
            .duration
            .filter(|_| tb.num > 0 && tb.den > 0)
            .map(|d| d as f64 * f64::from(tb.num) / f64::from(tb.den))
            .or_else(|| info.duration_us.map(|us| us as f64 / 1e6)),
        size: track.width.zip(track.height),
        sample_rate: track.sample_rate,
    })
}

/// [`probe`], then decode the first frame or samples.
fn check_decodes(path: &Path, audio: bool, access: &MediaAccess) -> ReadResult<FootageInfo> {
    let info = probe(path, audio, access)?;
    if audio {
        load_audio(
            path,
            0,
            1,
            1,
            info.sample_rate.unwrap_or(48_000),
            access,
            None,
        )?;
    } else {
        OpenVideo::open(path, access)?;
    }
    Ok(info)
}

/// Delivery owns this callback for the duration of the read. The live preview
/// and stored workspace retain neither the job nor references into its stack.
pub(crate) type AudioCheckpoint<'a> = dyn Fn(&Path) -> Result<(), String> + 'a;

fn audio_checkpoint(path: &Path, checkpoint: Option<&AudioCheckpoint<'_>>) -> ReadResult<()> {
    if let Some(check) = checkpoint {
        check(path).map_err(|error| ReadError::Denied(unusable(path, error)))?;
    }
    Ok(())
}

/// PCM WAV formats that the FFmpeg codec list leaves out, such as 24-bit.
fn read_wav(
    path: &Path,
    access: &MediaAccess,
    checkpoint: Option<&AudioCheckpoint<'_>>,
) -> ReadResult<Option<AudioBuffer>> {
    access.before_read(path)?;
    let mut file = std::fs::File::open(path).map_err(|e| unusable(path, e))?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(12)
        .read_to_end(&mut bytes)
        .map_err(|e| unusable(path, e))?;
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..] != b"WAVE" {
        return Ok(None);
    }
    let mut body = file.take(MAX_WAV_BYTES as u64);
    // Keep the file bound unchanged. Give the worker an opportunity to stop
    // between chunks instead of reading the full fallback buffer first.
    while body
        .by_ref()
        .take(64 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| unusable(path, e))?
        != 0
    {
        audio_checkpoint(path, checkpoint)?;
    }
    if bytes.len() > MAX_WAV_BYTES {
        return Err(unusable(path, "WAV files in this format can be at most 1 GiB").into());
    }
    let wav = decode_wav(&bytes, &LIMITS).map_err(|e| unusable(path, e))?;
    if wav.sample_rate == 0 || wav.channels == 0 {
        return Err(unusable(path, "the WAV header has no sample rate or channels").into());
    }
    Ok(Some(wav))
}

// ---------------------------------------------------------------------------
// Audio

/// Decode `len` stereo samples at `rate` Hz, starting `first_frame` frames of
/// `1/fps` seconds into the file. Past the end of the file there is silence.
pub(crate) fn load_audio(
    path: &Path,
    first_frame: u64,
    fps: u32,
    len: u64,
    rate: u32,
    access: &MediaAccess,
    checkpoint: Option<&AudioCheckpoint<'_>>,
) -> ReadResult<Arc<[StereoF32]>> {
    let bad = |e: &dyn fmt::Display| unusable(path, e);
    check_present(path, access)?;
    let native = ffmpeg(path)?;
    let len = usize::try_from(len).map_err(|e| bad(&e))?;
    let start_at = |source_rate: u32| first_frame * u64::from(source_rate) / u64::from(fps);
    // Extra input lets the resampler fill the last output samples.
    let needed = |source_rate: u32| {
        (len as u64 * u64::from(source_rate)).div_ceil(u64::from(rate)) as usize + 256
    };

    access.before_read(path)?;
    let info = probe_file(path, &LIMITS).map_err(|e| bad(&e))?;
    let (source_rate, mut pcm) = if info.first_audio().is_none() {
        let wav =
            read_wav(path, access, checkpoint)?.ok_or_else(|| bad(&"it has no audio track"))?;
        let start = usize::try_from(start_at(wav.sample_rate)).unwrap_or(usize::MAX);
        let samples = to_stereo(&wav, start, needed(wav.sample_rate));
        (wav.sample_rate, samples)
    } else {
        access.before_read(path)?;
        let mut reader = AudioStreamReader::open(path, &LIMITS).map_err(|e| bad(&e))?;
        let source_rate = reader.config().sample_rate;
        let want = needed(source_rate);
        let mut chunk = reader.next_audio().map_err(|e| bad(&e))?.cloned();
        let start = start_at(source_rate);
        if start > 0
            && let Some(first) = &chunk
        {
            audio_checkpoint(path, checkpoint)?;
            // Count from the first sample: not every stream starts at time zero.
            let origin = reader.sample_position().unwrap_or(0) - first.frame_count() as i64;
            let at = origin.saturating_add_unsigned(start).max(0);
            reader.seek_to_sample(at).map_err(|e| bad(&e))?;
            chunk = reader.next_audio().map_err(|e| bad(&e))?.cloned();
        }
        let mut samples = Vec::new();
        while let Some(buf) = chunk {
            audio_checkpoint(path, checkpoint)?;
            if buf.sample_rate != source_rate {
                return Err(bad(&"its sample rate changes while playing").into());
            }
            samples.extend(to_stereo(&buf, 0, want - samples.len()));
            if samples.len() >= want {
                break;
            }
            chunk = reader.next_audio().map_err(|e| bad(&e))?.cloned();
        }
        (source_rate, samples)
    };

    if source_rate != rate && !pcm.is_empty() {
        let input = AudioBuffer {
            sample_rate: source_rate,
            channels: 2,
            format: AudioSampleFormat::I16,
            data: pcm
                .iter()
                .flatten()
                .flat_map(|v| ((v * 32_768.0).round() as i16).to_le_bytes())
                .collect(),
        };
        let mut resampler =
            Pcm16StereoResampler::new(native, source_rate, rate).map_err(|e| bad(&e))?;
        let head = resampler.push(&input, usize::MAX).map_err(|e| bad(&e))?;
        let tail = resampler.finish(usize::MAX).map_err(|e| bad(&e))?;
        pcm = to_stereo(&head, 0, len);
        pcm.extend(to_stereo(&tail, 0, len));
    }
    pcm.resize(len, [0.0; 2]);
    Ok(Arc::from(pcm))
}

/// Up to `max` stereo samples of `buf` from sample frame `skip`. Mono plays on
/// both sides. For 5.1 and 7.1 the centre and surrounds are folded in; other
/// layouts keep their first two channels.
fn to_stereo(buf: &AudioBuffer, skip: usize, max: usize) -> Vec<StereoF32> {
    let channels = usize::from(buf.channels);
    let width = buf.format.bytes_per_sample();
    let sample = |b: &[u8]| match buf.format {
        AudioSampleFormat::U8 => (f32::from(b[0]) - 128.0) / 128.0,
        AudioSampleFormat::I16 => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0,
        AudioSampleFormat::I24 => {
            (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0
        }
        AudioSampleFormat::I32 => {
            i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0
        }
        AudioSampleFormat::F32 => {
            let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if v.is_finite() { v } else { 0.0 }
        }
    };
    buf.data
        .chunks_exact((channels * width).max(1))
        .skip(skip)
        .take(max)
        .map(|frame| {
            let c = |i: usize| sample(&frame[i * width..(i + 1) * width]);
            const SIDE: f32 = std::f32::consts::FRAC_1_SQRT_2;
            match channels {
                1 => [c(0); 2],
                // FL FR FC LFE BL BR [SL SR]
                6 | 8 => {
                    let pairs = (channels - 4) / 2;
                    let gain = 1.0 / (1.0 + SIDE * (1 + pairs) as f32);
                    std::array::from_fn(|s| {
                        let back: f32 = (0..pairs).map(|p| c(4 + 2 * p + s)).sum();
                        (c(s) + SIDE * (c(2) + back)) * gain
                    })
                }
                _ => [c(0), c(1)],
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Video

/// Decodes one bound video clip. Clones share the file, not the decoder.
pub(crate) struct FootageVideo {
    path: PathBuf,
    access: MediaAccess,
    /// Output frame of the file that the clip starts at.
    first_frame: u64,
    /// Clip length in output frames.
    frames: u64,
    fps: u32,
    open: Option<OpenVideo>,
    /// A decode failure, kept so that it is not retried on every tick.
    failed: Option<FootageError>,
}

impl Clone for FootageVideo {
    fn clone(&self) -> Self {
        Self::new(
            self.path.clone(),
            self.first_frame,
            self.frames,
            self.fps,
            self.access.clone(),
        )
    }
}

impl fmt::Debug for FootageVideo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FootageVideo")
            .field("path", &self.path)
            .field("first_frame", &self.first_frame)
            .field("frames", &self.frames)
            .field("fps", &self.fps)
            .finish_non_exhaustive()
    }
}

impl FootageVideo {
    pub(crate) fn new(
        path: PathBuf,
        first_frame: u64,
        frames: u64,
        fps: u32,
        access: MediaAccess,
    ) -> Self {
        Self {
            path,
            access,
            first_frame,
            frames,
            fps,
            open: None,
            failed: None,
        }
    }

    /// Free the decoder until the next frame is needed.
    pub(crate) fn close(&mut self) {
        self.open = None;
    }

    /// The NLE passes an absolute source frame, including its own in-point.
    pub(crate) fn end_frame(&self) -> u64 {
        self.first_frame + self.frames
    }

    pub(crate) fn contains_frame(&self, frame: u64) -> bool {
        (self.first_frame..self.end_frame()).contains(&frame)
    }

    /// Source frame `frame` as sRGB8 RGBA, fitted into `w` x `h`.
    pub(crate) fn decode(&mut self, frame: u64, w: u32, h: u32) -> Result<Vec<u8>, FootageError> {
        // Checked every time, so a file that comes back is picked up again.
        if let Err(e) = check_present(&self.path, &self.access) {
            self.open = None;
            self.failed = None;
            return Err(e.report());
        }
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let result = self.decode_open(frame, w, h);
        if let Err(e) = &result {
            self.open = None;
            // Caller authority may change again. Never cache a refusal.
            if let ReadError::Offline(problem) = e {
                self.failed = Some(problem.clone());
            }
        }
        result.map_err(ReadError::report)
    }

    fn decode_open(&mut self, frame: u64, w: u32, h: u32) -> ReadResult<Vec<u8>> {
        let open = match &mut self.open {
            Some(open) => open,
            None => self.open.insert(OpenVideo::open(&self.path, &self.access)?),
        };
        let sec = frame as f64 / f64::from(self.fps);
        open.seek(sec).map_err(|e| unusable(&self.path, e))?;
        fit_rgba(&open.shown, open.coding, w as usize, h as usize)
            .map_err(|e| unusable(&self.path, e).into())
    }
}

fn empty_frame() -> VideoFrame {
    VideoFrame {
        width: 0,
        height: 0,
        y: Vec::new(),
        u: Vec::new(),
        v: Vec::new(),
        pts: 0,
    }
}

/// A decoder holding the picture on screen and the one after it.
struct OpenVideo {
    reader: VideoStreamReader,
    coding: YuvCoding,
    time_base: Rational,
    /// PTS of the first picture, which is second zero of the footage.
    origin: i64,
    shown: VideoFrame,
    next: VideoFrame,
    has_next: bool,
}

impl OpenVideo {
    fn open(path: &Path, access: &MediaAccess) -> ReadResult<Self> {
        ffmpeg(path)?;
        access.before_read(path)?;
        let mut reader = VideoStreamReader::open(path, &LIMITS).map_err(|e| unusable(path, e))?;
        let track = reader.track();
        let coding = yuv_coding(track.codec, track.color).map_err(|e| unusable(path, e))?;
        let time_base = track.time_base;
        let mut shown = empty_frame();
        if !reader
            .read_frame_into(&mut shown)
            .map_err(|e| unusable(path, e))?
        {
            return Err(unusable(path, "it has no pictures").into());
        }
        let mut next = empty_frame();
        let has_next = reader
            .read_frame_into(&mut next)
            .map_err(|e| unusable(path, e))?;
        Ok(Self {
            origin: shown.pts,
            reader,
            coding,
            time_base,
            shown,
            next,
            has_next,
        })
    }

    /// Show the picture on screen `sec` seconds into the footage: the last one
    /// that starts at or before then. The end of the file holds its last picture.
    fn seek(&mut self, sec: f64) -> Result<(), mediaio::codec::CodecError> {
        let per_sec = f64::from(self.time_base.den) / f64::from(self.time_base.num);
        // Containers round timestamps, often to 1 ms. The extra millisecond
        // keeps a picture that starts exactly now from being missed.
        let target = self
            .origin
            .saturating_add(((sec + 0.001) * per_sec).floor() as i64);
        let far = self.shown.pts.saturating_add((2.0 * per_sec) as i64);
        if target < self.shown.pts || (self.has_next && target > far) {
            self.reader.seek_to_pts(target, SeekMode::Keyframe)?;
            // On end of stream the picture already shown stays up.
            if !self.reader.read_frame_into(&mut self.next)? {
                self.has_next = false;
                return Ok(());
            }
            self.advance()?;
        }
        while self.has_next && self.next.pts <= target {
            self.advance()?;
        }
        Ok(())
    }

    fn advance(&mut self) -> Result<(), mediaio::codec::CodecError> {
        std::mem::swap(&mut self.shown, &mut self.next);
        self.has_next = self.reader.read_frame_into(&mut self.next)?;
        Ok(())
    }
}

/// Luma weights and range of a YUV stream.
#[derive(Debug, Clone, Copy, PartialEq)]
struct YuvCoding {
    kr: f32,
    kb: f32,
    full_range: bool,
}

/// Untagged video is read as BT.709 limited range, like the rest of the Studio,
/// except MJPEG, which is BT.601 full range by definition.
fn yuv_coding(codec: CodecId, color: Option<ColorMetadata>) -> Result<YuvCoding, String> {
    const BT709: (f32, f32) = (0.2126, 0.0722);
    const BT601: (f32, f32) = (0.299, 0.114);
    let jpeg = codec == CodecId::Video(VideoCodec::Mjpeg);
    let color = color.unwrap_or_default();
    if matches!(color.transfer, Some(16 | 18)) {
        return Err("HDR video is not supported".into());
    }
    let (kr, kb) = match color.matrix {
        Some(1) => BT709,
        Some(5 | 6) => BT601,
        None | Some(2) if jpeg => BT601,
        None | Some(2) => BT709,
        Some(code) => return Err(format!("colour matrix {code} is not supported")),
    };
    Ok(YuvCoding {
        kr,
        kb,
        full_range: color.full_range.unwrap_or(jpeg),
    })
}

/// Scale a decoded picture into `w` x `h` RGBA, keeping its shape and centring
/// it on black.
fn fit_rgba(frame: &VideoFrame, coding: YuvCoding, w: usize, h: usize) -> Result<Vec<u8>, String> {
    if !frame.is_valid_layout() {
        return Err("the decoder returned a malformed picture".into());
    }
    let (sw, sh) = (frame.width as usize, frame.height as usize);
    let scale = (w as f64 / sw as f64).min(h as f64 / sh as f64);
    let dw = ((sw as f64 * scale).round() as usize).clamp(1, w);
    let dh = ((sh as f64 * scale).round() as usize).clamp(1, h);
    let (cw, ch) = (sw.div_ceil(2), sh.div_ceil(2));
    let luma = scale_plane(&frame.y, (sw, sh), (dw, dh));
    let cb = scale_plane(&frame.u, (cw, ch), (dw, dh));
    let cr = scale_plane(&frame.v, (cw, ch), (dw, dh));

    let (black, luma_span, chroma_span) = if coding.full_range {
        (0.0, 255.0, 255.0)
    } else {
        (16.0, 219.0, 224.0)
    };
    let (kr, kb) = (coding.kr, coding.kb);
    let kg = 1.0 - kr - kb;
    let mut out = [0, 0, 0, 255].repeat(w * h);
    let (ox, oy) = ((w - dw) / 2, (h - dh) / 2);
    for y in 0..dh {
        let row = ((oy + y) * w + ox) * 4;
        let pixels = out[row..row + dw * 4].as_chunks_mut::<4>().0;
        for (x, px) in pixels.iter_mut().enumerate() {
            let i = y * dw + x;
            let l = (luma[i] - black) / luma_span;
            let r = l + 2.0 * (1.0 - kr) * (cr[i] - 128.0) / chroma_span;
            let b = l + 2.0 * (1.0 - kb) * (cb[i] - 128.0) / chroma_span;
            let g = (l - kr * r - kb * b) / kg;
            // Float to integer casts saturate, which clamps to 0..=255.
            *px = [r, g, b, 1.0].map(|v| (v * 255.0).round() as u8);
        }
    }
    Ok(out)
}

/// Resize with a triangle filter: bilinear when enlarging, area-weighted when
/// reducing, and exact at equal size.
fn scale_plane(src: &[u8], (sw, sh): (usize, usize), (dw, dh): (usize, usize)) -> Vec<f32> {
    let columns = filter_taps(sw, dw);
    let mut wide = vec![0.0f32; dw * sh];
    for (row, out) in src.chunks_exact(sw).zip(wide.chunks_exact_mut(dw)) {
        for (px, (start, weights)) in out.iter_mut().zip(&columns) {
            *px = weights
                .iter()
                .zip(&row[*start..])
                .map(|(k, &v)| k * f32::from(v))
                .sum();
        }
    }
    let mut out = vec![0.0f32; dw * dh];
    for (row, (start, weights)) in out.chunks_exact_mut(dw).zip(filter_taps(sh, dh)) {
        for (k, line) in weights.iter().zip(wide[start * dw..].chunks_exact(dw)) {
            for (px, v) in row.iter_mut().zip(line) {
                *px += k * v;
            }
        }
    }
    out
}

/// First source sample and normalised weights of each destination sample.
fn filter_taps(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = src as f64 / dst as f64;
    let radius = ratio.max(1.0);
    (0..dst)
        .map(|i| {
            let centre = (i as f64 + 0.5) * ratio - 0.5;
            let first = (centre - radius).ceil().max(0.0) as usize;
            let last = ((centre + radius).floor().max(0.0) as usize).min(src - 1);
            let first = first.min(last);
            let weights: Vec<f64> = (first..=last)
                .map(|s| (1.0 - (s as f64 - centre).abs() / radius).max(0.0))
                .collect();
            let sum: f64 = weights.iter().sum();
            let weights = weights.iter().map(|k| (k / sum) as f32).collect();
            (first, weights)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio_shell::MediaStudioState;

    const LIMITED_709: YuvCoding = YuvCoding {
        kr: 0.2126,
        kb: 0.0722,
        full_range: false,
    };

    fn bound(source_in_sec: f64) -> Footage {
        Footage {
            path: "/footage/a.mkv".into(),
            source_in_sec,
        }
    }

    #[test]
    fn unscaled_conversion_matches_mediaio() {
        let frame = mediaio::pattern::generate_yuv420_frame(64, 64, 5);
        // Chroma is interpolated here and repeated there, so compare without it.
        let grey = VideoFrame {
            u: vec![128; frame.u.len()],
            v: vec![128; frame.v.len()],
            ..frame
        };
        let want =
            mediaio::yuv::yuv420_to_rgba8(&grey, mediaio::yuv::YuvSpec::BT709_LIMITED).unwrap();
        let got = fit_rgba(&grey, LIMITED_709, 64, 64).unwrap();
        assert_eq!(got.len(), want.len());
        assert!(got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1));
    }

    #[test]
    fn pictures_keep_their_shape_and_scaling_keeps_flat_colour() {
        let frame = VideoFrame {
            width: 30,
            height: 30,
            y: vec![235; 900],
            u: vec![128; 225],
            v: vec![128; 225],
            pts: 0,
        };
        for (w, h) in [(64, 32), (16, 8)] {
            let px = fit_rgba(&frame, LIMITED_709, w, h).unwrap();
            let at = |x: usize, y: usize| px[(y * w + x) * 4];
            for y in 0..h {
                assert_eq!(at(0, y), 0, "left bar");
                assert_eq!(at(w - 1, y), 0, "right bar");
                assert_eq!(at(w / 2, y), 255, "picture");
                assert_eq!(at(w / 4, y), 255, "picture edge");
                assert_eq!(at(w / 4 - 1, y), 0, "bar edge");
            }
        }
    }

    #[test]
    fn colour_tags_choose_the_matrix_and_hdr_is_refused() {
        let h264 = CodecId::Video(VideoCodec::H264);
        let tag = |matrix, transfer| {
            Some(ColorMetadata {
                matrix,
                transfer,
                ..Default::default()
            })
        };
        assert_eq!(yuv_coding(h264, None).unwrap(), LIMITED_709);
        assert_eq!(yuv_coding(h264, tag(Some(6), None)).unwrap().kr, 0.299);
        let jpeg = yuv_coding(CodecId::Video(VideoCodec::Mjpeg), None).unwrap();
        assert!(jpeg.full_range && jpeg.kr == 0.299);
        assert!(yuv_coding(h264, tag(Some(9), None)).is_err());
        assert!(yuv_coding(h264, tag(Some(1), Some(16))).is_err());
    }

    #[test]
    fn stereo_conversion_reads_every_sample_format() {
        let buf = |format, channels, data: Vec<u8>| AudioBuffer {
            sample_rate: 48_000,
            channels,
            format,
            data,
        };
        use AudioSampleFormat as F;
        assert_eq!(to_stereo(&buf(F::U8, 1, vec![192]), 0, 9), [[0.5; 2]]);
        let i24 = buf(F::I24, 2, vec![0, 0, 0x40, 0, 0, 0xc0]);
        assert_eq!(to_stereo(&i24, 0, 9), [[0.5, -0.5]]);
        let i16 = buf(F::I16, 1, [0i16, 16_384, 0].map(i16::to_le_bytes).concat());
        assert_eq!(to_stereo(&i16, 1, 1), [[0.5; 2]]);
        // Full scale on every channel of 5.1 folds down without clipping.
        let full = buf(F::F32, 6, [1.0f32; 6].map(f32::to_le_bytes).concat());
        let folded = to_stereo(&full, 0, 9)[0];
        assert!(folded.iter().all(|v| (v - 1.0).abs() < 1e-6), "{folded:?}");
    }

    #[test]
    fn split_halves_continue_the_same_file() {
        let mut media = MediaStudioState::default();
        let mut state = State::default();
        state.set(&media.clips, 2, Some(bound(1.0)));
        media.selected_clip_idx = 1;
        media.scrub_to(6.0);
        assert!(media.split_selected_at_playhead());
        media.selected_clip_idx = 2;
        media.scrub_to(8.0);
        assert!(media.split_selected_at_playhead());
        // Both splits are followed even when nothing looked in between.
        let b = state.bindings(&media.clips);
        assert_eq!(b.len(), 3);
        assert_eq!((b[&2].source_in_sec, b[&5].source_in_sec), (1.0, 2.5));
        assert_eq!(b[&6].source_in_sec, 4.5);
        // Once seen, a half is independent of the other.
        state.sync(&media.clips);
        state.set(&media.clips, 2, None);
        let b = state.bindings(&media.clips);
        assert_eq!(b.keys().copied().collect::<Vec<_>>(), [5, 6]);
    }

    #[test]
    fn an_id_reused_after_undo_does_not_keep_the_old_file() {
        let before = MediaStudioState::default();
        let mut state = State::default();
        state.set(&before.clips, 1, Some(bound(0.0)));
        let mut split = before.clone();
        assert!(split.split_selected_at_playhead());
        state.sync(&split.clips);
        assert!(state.bindings(&split.clips).contains_key(&5));
        // Undo, then split another, unbound clip. It gets id 5 again.
        let mut other = before;
        other.selected_clip_idx = 1;
        assert!(other.split_selected_at_playhead());
        assert_eq!(other.clips[2].id, 5);
        let b = state.bindings(&other.clips);
        assert_eq!(b.keys().copied().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn clips_split_before_the_bind_stay_generated() {
        let mut media = MediaStudioState::default();
        assert!(media.split_selected_at_playhead());
        let mut state = State::default();
        state.set(&media.clips, 1, Some(bound(0.0)));
        let b = state.bindings(&media.clips);
        assert_eq!(b.keys().copied().collect::<Vec<_>>(), [1]);
    }
}
