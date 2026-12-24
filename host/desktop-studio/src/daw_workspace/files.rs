//! Song persistence, WAV import and the workspace's direct and background bounces.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetKind};
use daw::project::{Bounce, Format, Project};
use daw::transport::Transport;
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::limits::DecodeLimits;
use timeline::time::Time;

use super::{DAW_SAMPLE_RATE, DawWorkspace, MAX_TAKE_FRAMES, render_song};
use crate::{
    background_jobs::BackgroundComputePool,
    daw_io::{self, BounceJob, BounceSource, BounceState, ExportTarget, ResampledImportReport},
};

/// Maximum `.daw` v2 file size accepted from disk (matching `daw::project::storage`).
const MAX_DAW_V2_BYTES: u64 = 160 * 1024 * 1024;

/// Largest WAV file read from disk: a full-length 32-bit stereo take plus metadata.
const MAX_WAV_BYTES: u64 = MAX_TAKE_FRAMES as u64 * 8 + 1024 * 1024;

static SAFE_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// What a WAV import placed on the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavImportReport {
    pub track: String,
    pub frames: usize,
    pub source_channels: u16,
    pub source_format: AudioSampleFormat,
    /// True when the song was lengthened so the whole take fits.
    pub extended_song: bool,
}

/// Summary of WAV stems, master WAV, and optional `.daw` v2 project written to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BounceExportSummary {
    pub dir: PathBuf,
    pub master_path: PathBuf,
    pub stem_paths: Vec<(String, PathBuf)>,
    pub daw_path: Option<PathBuf>,
    pub master_bytes: usize,
}

impl DawWorkspace {
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub fn last_bounce(&self) -> Option<&Bounce> {
        self.last_bounce.as_deref()
    }

    /// Imports a 48 kHz mono or stereo WAV (8/16/24/32-bit PCM or 32-bit float)
    /// as an audio take. Mono plays on both channels, and samples are stored as
    /// PCM16, with float peaks past full scale clipped. The song is lengthened
    /// when the take runs past its end. A failed import changes nothing.
    pub fn import_wav_take(
        &mut self,
        name: &str,
        start: Time,
        wav: &[u8],
    ) -> Result<WavImportReport, String> {
        let decoded = decode_take_wav(wav)?;
        let frames = wav_take_frames(&decoded)?;
        self.place_import(name, start, &decoded, frames)
    }

    /// Imports a WAV like [`Self::import_wav_take`], at any sample rate up to
    /// 384 kHz. Other rates are converted to 48 kHz, keeping pitch and length.
    pub fn import_wav_take_resampled(
        &mut self,
        name: &str,
        start: Time,
        wav: &[u8],
    ) -> Result<ResampledImportReport, String> {
        let decoded = decode_take_wav(wav)?;
        let source_rate = decoded.sample_rate;
        let frames = if source_rate == DAW_SAMPLE_RATE {
            wav_take_frames(&decoded)?
        } else {
            let source = stereo_frames(&decoded, sample_to_f64)?;
            daw_io::resample_to_project_rate(&source, source_rate)
        };
        let take = self.place_import(name, start, &decoded, frames)?;
        Ok(ResampledImportReport { take, source_rate })
    }

    fn place_import(
        &mut self,
        name: &str,
        start: Time,
        source: &AudioBuffer,
        frames: Vec<[i16; 2]>,
    ) -> Result<WavImportReport, String> {
        let frame_count = frames.len();
        let extended_song = self.place_new_take_owned(name, start, frames)?;
        Ok(WavImportReport {
            track: name.to_string(),
            frames: frame_count,
            source_channels: source.channels,
            source_format: source.format,
            extended_song,
        })
    }

    /// Imports the WAV file at `path`. See [`Self::import_wav_take`].
    pub fn import_wav_file(
        &mut self,
        name: &str,
        start: Time,
        path: &Path,
    ) -> Result<WavImportReport, String> {
        let bytes = read_wav_file(path)?;
        self.import_wav_take(name, start, &bytes)
            .map_err(|e| format!("cannot import WAV {}: {e}", path.display()))
    }

    /// Imports the WAV file at `path`. See [`Self::import_wav_take_resampled`].
    pub fn import_wav_file_resampled(
        &mut self,
        name: &str,
        start: Time,
        path: &Path,
    ) -> Result<ResampledImportReport, String> {
        let bytes = read_wav_file(path)?;
        self.import_wav_take_resampled(name, start, &bytes)
            .map_err(|e| format!("cannot import WAV {}: {e}", path.display()))
    }

    /// Instantiates fresh CLAP instances in `Project::inserts()` order and bounces
    /// all stems + master WAV.
    ///
    /// Blocks until the render is done. See [`Self::start_bounce`].
    pub fn bounce(&mut self) -> Result<&Bounce, String> {
        let bounce = render_song(&self.project, self.capture_inserts()?)?;
        let transport = Transport::from_bounce(&bounce, self.transport_block_frames)?;
        self.transport = Some(transport);
        self.bounce_error = None;
        // This render replaces a background one of the same song.
        self.bounce_job = self.bounce_job.take().filter(|job| job.exporting);
        Ok(self.last_bounce.insert(Arc::new(bounce)))
    }

    /// Starts bouncing the song on `pool` and returns the job id at once.
    ///
    /// [`Self::bounce_state`] reports progress. [`Self::poll_bounce`] makes the
    /// result available through [`Self::last_bounce`]. Editing the song
    /// abandons the bounce.
    pub fn start_bounce(&mut self, pool: &mut BackgroundComputePool) -> Result<u64, String> {
        self.require_no_bounce_job()?;
        let source = BounceSource::Render(Arc::clone(&self.project), self.capture_inserts()?);
        self.spawn_bounce(pool, source, None)
    }

    /// Starts writing the files of [`Self::export_bounce_wavs`] on `pool`,
    /// rendering first if needed, and returns the job id at once.
    ///
    /// The files hold the song as it is now, even if it is edited meanwhile.
    /// [`Self::last_export`] lists them once [`Self::poll_bounce`] has seen the
    /// job finish.
    pub fn start_export(
        &mut self,
        pool: &mut BackgroundComputePool,
        dir: &Path,
        include_daw_file: bool,
    ) -> Result<u64, String> {
        self.require_no_bounce_job()?;
        let source = match &self.last_bounce {
            Some(bounce) => BounceSource::Bounced(Arc::clone(bounce)),
            None => BounceSource::Render(Arc::clone(&self.project), self.capture_inserts()?),
        };
        let target = ExportTarget {
            dir: dir.to_path_buf(),
            song: include_daw_file.then(|| self.project.save()).transpose()?,
        };
        self.last_export = None;
        self.spawn_bounce(pool, source, Some(target))
    }

    fn require_no_bounce_job(&mut self) -> Result<(), String> {
        self.poll_bounce();
        if self.bounce_job.is_some() {
            return Err("a bounce or export is already running".into());
        }
        if self.project.strips().next().is_none() {
            return Err("nothing to bounce: add an audio take or MIDI clip first".into());
        }
        Ok(())
    }

    fn spawn_bounce(
        &mut self,
        pool: &mut BackgroundComputePool,
        source: BounceSource,
        export: Option<ExportTarget>,
    ) -> Result<u64, String> {
        let (job, id) = BounceJob::spawn(pool, source, export)?;
        self.bounce_job = Some(job);
        self.bounce_error = None;
        Ok(id)
    }

    /// State of the background bounce or export, or of the last bounce.
    #[must_use]
    pub fn bounce_state(&self) -> BounceState {
        if let Some(job) = &self.bounce_job {
            return job.state();
        }
        match (&self.bounce_error, &self.last_bounce) {
            (Some(error), _) => BounceState::Failed(error.clone()),
            (None, Some(_)) => BounceState::Finished,
            (None, None) => BounceState::Idle,
        }
    }

    /// Collects a finished background bounce or export. Never waits.
    pub fn poll_bounce(&mut self) -> BounceState {
        if let Some(job) = &self.bounce_job
            && let Some(result) = job.take()
        {
            let stale = job.stale;
            self.bounce_job = None;
            match result {
                Ok(output) => {
                    if !stale {
                        self.last_bounce = Some(output.bounce);
                    }
                    if output.export.is_some() {
                        self.last_export = output.export;
                    }
                }
                Err(error) => self.bounce_error = Some(error),
            }
        }
        self.bounce_state()
    }

    /// Files written by the last finished background export.
    #[must_use]
    pub fn last_export(&self) -> Option<&BounceExportSummary> {
        self.last_export.as_ref()
    }

    /// Publishes the latest bounced master WAV (bouncing first if needed) into `AssetDb`.
    pub fn publish_master_to_asset_db(&mut self, db: &mut AssetDb) -> Result<String, String> {
        self.poll_bounce();
        let master = match &self.last_bounce {
            Some(bounce) => bounce.master.clone(),
            None => self.bounce()?.master.clone(),
        };
        let uri = "audio://daw/v2_master.wav".to_string();
        let mut meta = BTreeMap::new();
        meta.insert("format".into(), "wav_pcm16_stereo".into());
        meta.insert("sample_rate".into(), DAW_SAMPLE_RATE.to_string());
        meta.insert("bytes".into(), master.len().to_string());
        meta.insert("tracks".into(), self.project.strips().count().to_string());
        db.upsert(&uri, AssetKind::Audio, master, meta);
        Ok(uri)
    }

    /// Writes `master.wav`, `stem-<track>.wav` for every stem, and optionally `song.daw`
    /// into `dir` using symlink-safe atomic file creation.
    pub fn export_bounce_wavs(
        &mut self,
        dir: &Path,
        include_daw_file: bool,
    ) -> Result<BounceExportSummary, String> {
        ensure_safe_dir(dir, "DAW bounce output")?;
        self.poll_bounce();
        if self.last_bounce.is_none() {
            let _ = self.bounce()?;
        }
        let bounce = self.last_bounce.as_ref().ok_or("missing bounced audio")?;
        let song = include_daw_file.then(|| self.project.save()).transpose()?;
        write_bounce_wavs(bounce, song.as_deref(), dir)
    }

    /// Serializes the v2 project to canonical `BSDAW2LE` bytes.
    pub fn save_daw_bytes(&self) -> Result<Vec<u8>, String> {
        self.project.save()
    }

    /// Loads a `.daw` (`BSDAW1LE` or `BSDAW2LE`) byte buffer while preserving the plugin catalog.
    pub fn load_daw_bytes(&mut self, bytes: &[u8]) -> Result<Format, String> {
        let project = Project::load(bytes)?;
        let arrangement = daw_wire::decode(bytes)?;
        let fmt = project.format();
        self.drop_renders();
        self.discard_recording();
        self.master_gain = arrangement.master_gain;
        self.master_mute = arrangement.master_mute;
        self.project = Arc::new(project);
        self.arrangement = arrangement;
        self.history.clear(true);
        self.selected_track = 0;
        Ok(fmt)
    }

    /// Saves the v2 project to `path` using a symlink-safe atomic rename.
    pub fn save_daw_file(&mut self, path: &Path) -> Result<usize, String> {
        let bytes = self.project.save()?;
        if let Some(parent) = path.parent() {
            ensure_safe_dir(parent, "DAW project parent")?;
        }
        write_bytes_atomic_safe(path, &bytes, "DAW v2 project")?;
        self.path = Some(path.to_path_buf());
        self.history.mark_saved();
        Ok(bytes.len())
    }

    /// Loads a `.daw` file from `path` (refusing symlinks and files exceeding 160 MiB).
    pub fn load_daw_file(&mut self, path: &Path) -> Result<Format, String> {
        let meta =
            fs::symlink_metadata(path).map_err(|e| format!("inspect {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("refusing non-regular DAW file {}", path.display()));
        }
        if meta.len() > MAX_DAW_V2_BYTES {
            return Err(format!(
                "DAW project {} exceeds 160 MiB limit",
                path.display()
            ));
        }
        let file = fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        let opened_meta = file
            .metadata()
            .map_err(|e| format!("stat {}: {e}", path.display()))?;
        if !opened_meta.is_file() {
            return Err(format!("refusing non-regular DAW file {}", path.display()));
        }
        let mut bytes = Vec::new();
        file.take(MAX_DAW_V2_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if bytes.len() as u64 > MAX_DAW_V2_BYTES {
            return Err("DAW project exceeds 160 MiB limit".into());
        }
        let fmt = self.load_daw_bytes(&bytes)?;
        self.path = Some(path.to_path_buf());
        Ok(fmt)
    }
}

/// Writes `master.wav`, one `stem-<track>.wav` per stem and, with the saved
/// `song`, `song.daw` into `dir`.
pub(crate) fn write_bounce_wavs(
    bounce: &Bounce,
    song: Option<&[u8]>,
    dir: &Path,
) -> Result<BounceExportSummary, String> {
    ensure_safe_dir(dir, "DAW bounce output")?;
    let master_path = dir.join("master.wav");
    write_bytes_atomic_safe(&master_path, &bounce.master, "master WAV")?;

    let mut stem_paths = Vec::with_capacity(bounce.stems.len());
    let mut used_names = HashSet::new();
    for (idx, (track_name, wav)) in bounce.stems.iter().enumerate() {
        let safe = sanitize_stem_filename(track_name, idx);
        let filename = if used_names.insert(safe.clone()) {
            format!("stem-{safe}.wav")
        } else {
            format!("stem-{safe}-{idx}.wav")
        };
        let stem_path = dir.join(filename);
        write_bytes_atomic_safe(&stem_path, wav, "stem WAV")?;
        stem_paths.push((track_name.clone(), stem_path));
    }

    let daw_path = match song {
        Some(bytes) => {
            let p = dir.join("song.daw");
            write_bytes_atomic_safe(&p, bytes, "DAW v2 project")?;
            Some(p)
        }
        None => None,
    };

    Ok(BounceExportSummary {
        dir: dir.to_path_buf(),
        master_path,
        stem_paths,
        daw_path,
        master_bytes: bounce.master.len(),
    })
}

/// Reads a regular file of bounded size.
fn read_wav_file(path: &Path) -> Result<Vec<u8>, String> {
    let fail = |e: std::io::Error| format!("cannot read WAV {}: {e}", path.display());
    let too_large = || {
        format!(
            "WAV {} exceeds the {} MiB import limit",
            path.display(),
            MAX_WAV_BYTES / (1024 * 1024)
        )
    };
    let meta = fs::metadata(path).map_err(fail)?;
    if !meta.is_file() {
        return Err(format!("WAV path {} is not a file", path.display()));
    }
    if meta.len() > MAX_WAV_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_WAV_BYTES + 1).read_to_end(&mut bytes))
        .map_err(fail)?;
    if bytes.len() as u64 > MAX_WAV_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

fn decode_take_wav(wav: &[u8]) -> Result<AudioBuffer, String> {
    mediaio::wav::decode_wav(wav, &DecodeLimits::standard_4k()).map_err(|e| e.to_string())
}

/// Converts decoded 48 kHz WAV audio to the project's stereo PCM16 frames.
fn wav_take_frames(wav: &AudioBuffer) -> Result<Vec<[i16; 2]>, String> {
    if wav.sample_rate != DAW_SAMPLE_RATE {
        return Err(format!(
            "unsupported sample rate {} Hz (convert the file to {DAW_SAMPLE_RATE} Hz)",
            wav.sample_rate
        ));
    }
    stereo_frames(wav, sample_to_pcm16)
}

/// Splits mono or stereo audio into stereo frames, converting each sample.
fn stereo_frames<T: Copy>(
    wav: &AudioBuffer,
    convert: fn(AudioSampleFormat, &[u8]) -> Result<T, String>,
) -> Result<Vec<[T; 2]>, String> {
    let channels = usize::from(wav.channels);
    if !(1..=2).contains(&channels) {
        return Err(format!(
            "unsupported channel count {channels} (expected mono or stereo)"
        ));
    }
    let width = wav.format.bytes_per_sample();
    let count = wav.data.len() / (width * channels);
    if count == 0 {
        return Err("the file contains no audio".into());
    }
    if count as u64 * u64::from(DAW_SAMPLE_RATE)
        > MAX_TAKE_FRAMES as u64 * u64::from(wav.sample_rate)
    {
        return Err("the audio is longer than the 10 minute song limit".into());
    }
    wav.data
        .chunks_exact(width * channels)
        .map(|frame| {
            let left = convert(wav.format, &frame[..width])?;
            let right = if channels == 2 {
                convert(wav.format, &frame[width..])?
            } else {
                left
            };
            Ok([left, right])
        })
        .collect()
}

/// Converts one little-endian sample to full scale ±1 without rounding.
fn sample_to_f64(format: AudioSampleFormat, bytes: &[u8]) -> Result<f64, String> {
    Ok(match (format, bytes) {
        (AudioSampleFormat::U8, &[a]) => (f64::from(a) - 128.0) / 128.0,
        (AudioSampleFormat::I16, &[a, b]) => f64::from(i16::from_le_bytes([a, b])) / 32_768.0,
        // The three bytes fill the top of an `i32`, so both share its scale.
        (AudioSampleFormat::I24, &[a, b, c]) => {
            f64::from(i32::from_le_bytes([0, a, b, c])) / 2_147_483_648.0
        }
        (AudioSampleFormat::I32, &[a, b, c, d]) => {
            f64::from(i32::from_le_bytes([a, b, c, d])) / 2_147_483_648.0
        }
        (AudioSampleFormat::F32, &[a, b, c, d]) => {
            let v = f32::from_le_bytes([a, b, c, d]);
            if !v.is_finite() {
                return Err("the file contains non-finite float samples".into());
            }
            f64::from(v)
        }
        _ => return Err("sample size does not match the WAV format".into()),
    })
}

/// Converts one little-endian sample to PCM16, rounding to nearest.
fn sample_to_pcm16(format: AudioSampleFormat, bytes: &[u8]) -> Result<i16, String> {
    let narrow = |v: i64, shift: u32| ((v + (1 << (shift - 1))) >> shift).min(32_767) as i16;
    Ok(match (format, bytes) {
        (AudioSampleFormat::U8, &[a]) => (i16::from(a) - 128) << 8,
        (AudioSampleFormat::I16, &[a, b]) => i16::from_le_bytes([a, b]),
        (AudioSampleFormat::I24, &[a, b, c]) => {
            narrow(i64::from(i32::from_le_bytes([0, a, b, c]) >> 8), 8)
        }
        (AudioSampleFormat::I32, &[a, b, c, d]) => {
            narrow(i64::from(i32::from_le_bytes([a, b, c, d])), 16)
        }
        (AudioSampleFormat::F32, &[a, b, c, d]) => {
            let v = f32::from_le_bytes([a, b, c, d]);
            if !v.is_finite() {
                return Err("the file contains non-finite float samples".into());
            }
            (f64::from(v) * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
        }
        _ => return Err("sample size does not match the WAV format".into()),
    })
}

fn sanitize_stem_filename(name: &str, idx: usize) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        format!("track_{idx}")
    } else {
        cleaned
    }
}

fn ensure_safe_dir(dir: &Path, label: &str) -> Result<(), String> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let mut cur = PathBuf::new();
    for comp in dir.components() {
        cur.push(comp);
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => continue,
            Component::ParentDir | Component::Normal(_) => {}
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "refusing symlinked {label} directory {}",
                    cur.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(format!("{label} path {} is not a directory", cur.display()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(create_err) = fs::create_dir(&cur)
                    && create_err.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(format!(
                        "failed to create {label} dir {}: {create_err}",
                        cur.display()
                    ));
                }
            }
            Err(e) => {
                return Err(format!(
                    "failed to inspect {label} dir {}: {e}",
                    cur.display()
                ));
            }
        }
    }
    Ok(())
}

fn write_bytes_atomic_safe(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("missing file name for {label}"))?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || meta.is_dir())
    {
        return Err(format!("refusing unsafe {label} target {}", path.display()));
    }
    let seq = SAFE_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(
        ".{}.{}.{seq}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let mut file =
        fs::File::create_new(&tmp).map_err(|e| format!("stage {label} {}: {e}", tmp.display()))?;
    let res = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(e) = res.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write {label} {}: {e}", path.display()));
    }
    Ok(())
}

/// Canonical `BSDAW1LE` / `BSDAW2LE` wire codec mirroring `daw::project::storage`
/// so `DawWorkspace` can decode loaded `.daw` files into shared `AudioSampleBuffer`s
/// and materialize exact `daw::Project` instances when undoing/redoing structural
/// track additions or removals.
pub(super) mod daw_wire {
    use std::sync::Arc;

    use daw::project::{Bus, Event, Format, Note, Strip, TrackSend};
    use foundation::sha256::sha256;
    use reflect::{
        desc::Reflect,
        limits::Limits,
        macros::Field,
        text::{load_text, save_text},
    };
    use timeline::time::Time;

    use super::super::{
        AudioSampleBuffer, DawArrangement, DawInsertRecord, DawMidiRecord, DawTakeRecord,
        LayeredTakeAudio,
    };

    const MAGIC_V1: &[u8; 8] = b"BSDAW1LE";
    const MAGIC_V2: &[u8; 8] = b"BSDAW2LE";
    const MAGIC_AUX: &[u8; 8] = b"BSDAWAUX";
    const LIMITS_V1: Limits = Limits {
        max_text_file_bytes: 1024 * 1024,
        max_list_length: 256,
        max_nesting_depth: 8,
        max_path_length: 128,
    };
    const LIMITS_V2: Limits = Limits {
        max_text_file_bytes: 8 * 1024 * 1024,
        max_list_length: 256,
        max_nesting_depth: 8,
        max_path_length: 128,
    };

    reflect::reflect! {
        #[reflect(version = 1)]
        struct Take {
            name: String,
            start: i64,
            source_in: i64,
            length: i64,
            frames: u64,
            strip: Strip,
        }
    }
    reflect::reflect! {
        #[reflect(version = 1)]
        struct Insert {
            track: String,
            id: String,
            version: String,
            events: Vec<Event>,
            state_bytes: u64,
        }
    }
    reflect::reflect! {
        #[reflect(version = 1)]
        struct Arrangement {
            duration: i64,
            master_gain: f64,
            master_mute: bool,
            takes: Vec<Take>,
            insert: Option<Insert>,
        }
    }
    reflect::reflect! {
        #[reflect(version = 1)]
        struct MidiTrack {
            name: String,
            strip: Strip,
            notes: Vec<Note>,
        }
    }
    reflect::reflect! {
        #[reflect(version = 2)]
        struct Song {
            duration: i64,
            master_gain: f64,
            master_mute: bool,
            takes: Vec<Take>,
            inserts: Vec<Insert>,
            midi: Vec<MidiTrack>,
        }
    }
    reflect::reflect! {
        #[reflect(version = 1)]
        struct Routing {
            buses: Vec<Bus>,
            sends: Vec<TrackSend>,
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<DawArrangement, String> {
        let format = if bytes.starts_with(MAGIC_V1) {
            Format::V1
        } else if bytes.starts_with(MAGIC_V2) {
            Format::V2
        } else {
            return Err("invalid project header or size".into());
        };
        if bytes.len() < 44 {
            return Err("invalid project header or size".into());
        }
        let (payload, digest) = bytes.split_at(bytes.len() - 32);
        if sha256(payload) != digest {
            return Err("project checksum mismatch".into());
        }
        let size = u32::from_le_bytes(payload[8..12].try_into().unwrap()) as usize;
        let (meta, mut rest) = payload[12..]
            .split_at_checked(size)
            .ok_or("missing metadata")?;
        let text = std::str::from_utf8(meta).map_err(|_| "invalid metadata encoding")?;
        let song = match format {
            Format::V1 => {
                let doc =
                    load_text(&Arrangement::desc(), text, &LIMITS_V1).map_err(|e| e.to_string())?;
                let arr = Arrangement::from_value(doc.value).ok_or("invalid arrangement")?;
                Song {
                    duration: arr.duration,
                    master_gain: arr.master_gain,
                    master_mute: arr.master_mute,
                    takes: arr.takes,
                    inserts: arr.insert.into_iter().collect(),
                    midi: Vec::new(),
                }
            }
            Format::V2 => {
                let doc = load_text(&Song::desc(), text, &LIMITS_V2).map_err(|e| e.to_string())?;
                Song::from_value(doc.value).ok_or("invalid song")?
            }
        };

        let mut inserts = Vec::with_capacity(song.inserts.len());
        for fx in song.inserts {
            let len = fx.state_bytes as usize;
            let state_slice = rest.split_off(..len).ok_or("missing insert state")?;
            inserts.push(DawInsertRecord {
                track: fx.track,
                id: fx.id,
                version: fx.version,
                events: fx.events,
                state: Arc::<[u8]>::from(state_slice),
            });
        }

        let mut takes = Vec::with_capacity(song.takes.len());
        for t in song.takes {
            let pcm_bytes = rest
                .split_off(..t.frames as usize * 4)
                .ok_or("truncated take")?;
            let frames: Vec<[i16; 2]> = pcm_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
                .collect();
            takes.push(DawTakeRecord {
                name: t.name,
                start: Time(t.start),
                source_in: Time(t.source_in),
                length: Time(t.length),
                strip: t.strip,
                audio: LayeredTakeAudio::new(AudioSampleBuffer::from_frames(frames)),
            });
        }

        let midi_tracks = song
            .midi
            .into_iter()
            .map(|m| DawMidiRecord {
                name: m.name,
                strip: m.strip,
                notes: m.notes,
            })
            .collect();

        let (aux_buses, track_sends) = if rest.is_empty() {
            (Vec::new(), Vec::new())
        } else if format == Format::V2 {
            let body = rest
                .strip_prefix(MAGIC_AUX)
                .ok_or("unexpected audio payload")?;
            let (aux_size, aux_text) = body.split_at_checked(4).ok_or("truncated aux section")?;
            let aux_size = u32::from_le_bytes(aux_size.try_into().unwrap()) as usize;
            if aux_text.len() != aux_size {
                return Err("invalid aux section size".into());
            }
            let aux_str =
                std::str::from_utf8(aux_text).map_err(|_| "invalid aux metadata encoding")?;
            let doc =
                load_text(&Routing::desc(), aux_str, &LIMITS_V2).map_err(|e| e.to_string())?;
            let routing = Routing::from_value(doc.value).ok_or("invalid aux routing")?;
            (routing.buses, routing.sends)
        } else {
            return Err("unexpected audio payload".into());
        };

        Ok(DawArrangement {
            format,
            duration: Time(song.duration),
            master_gain: song.master_gain,
            master_mute: song.master_mute,
            takes,
            midi_tracks,
            inserts,
            aux_buses,
            track_sends,
        })
    }

    pub(in crate::daw_workspace) fn encode(arr: &DawArrangement) -> Result<Vec<u8>, String> {
        let takes: Vec<Take> = arr
            .takes
            .iter()
            .map(|t| Take {
                name: t.name.clone(),
                start: t.start.0,
                source_in: t.source_in.0,
                length: t.length.0,
                frames: t.audio.frame_count() as u64,
                strip: t.strip.clone(),
            })
            .collect();
        let inserts: Vec<Insert> = arr
            .inserts
            .iter()
            .map(|fx| Insert {
                track: fx.track.clone(),
                id: fx.id.clone(),
                version: fx.version.clone(),
                events: fx.events.clone(),
                state_bytes: fx.state.len() as u64,
            })
            .collect();
        let midi: Vec<MidiTrack> = arr
            .midi_tracks
            .iter()
            .map(|m| MidiTrack {
                name: m.name.clone(),
                strip: m.strip.clone(),
                notes: m.notes.clone(),
            })
            .collect();

        let (header, text, aux) = match arr.format {
            Format::V1 => {
                if inserts.len() > 1 || !midi.is_empty() {
                    return Err("a v1 document holds one insert and no MIDI tracks".into());
                }
                if !arr.aux_buses.is_empty() || !arr.track_sends.is_empty() {
                    return Err("aux buses need a v2 project".into());
                }
                let wire = Arrangement {
                    duration: arr.duration.0,
                    master_gain: arr.master_gain,
                    master_mute: arr.master_mute,
                    takes,
                    insert: inserts.into_iter().next(),
                };
                let text = save_text(&Arrangement::desc(), &wire.to_value(), &LIMITS_V1)
                    .map_err(|e| e.to_string())?;
                (MAGIC_V1, text, None)
            }
            Format::V2 => {
                let song = Song {
                    duration: arr.duration.0,
                    master_gain: arr.master_gain,
                    master_mute: arr.master_mute,
                    takes,
                    inserts,
                    midi,
                };
                let text = save_text(&Song::desc(), &song.to_value(), &LIMITS_V2)
                    .map_err(|e| e.to_string())?;
                let aux = if arr.aux_buses.is_empty() && arr.track_sends.is_empty() {
                    None
                } else {
                    let routing = Routing {
                        buses: arr.aux_buses.clone(),
                        sends: arr.track_sends.clone(),
                    };
                    Some(
                        save_text(&Routing::desc(), &routing.to_value(), &LIMITS_V2)
                            .map_err(|e| e.to_string())?,
                    )
                };
                (MAGIC_V2, text, aux)
            }
        };

        let audio_bytes: usize = arr.takes.iter().map(|t| t.audio.frame_count() * 4).sum();
        let state_bytes: usize = arr.inserts.iter().map(|fx| fx.state.len()).sum();
        let aux_bytes = aux.as_ref().map_or(0, |a| 12 + a.len());
        let mut out =
            Vec::with_capacity(12 + text.len() + state_bytes + audio_bytes + aux_bytes + 32);
        out.extend_from_slice(header);
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
        for fx in &arr.inserts {
            out.extend_from_slice(&fx.state);
        }
        for take in &arr.takes {
            take.audio.write_le_bytes(&mut out);
        }
        if let Some(aux) = aux {
            out.extend_from_slice(MAGIC_AUX);
            out.extend_from_slice(&(aux.len() as u32).to_le_bytes());
            out.extend_from_slice(aux.as_bytes());
        }
        out.extend_from_slice(&sha256(&out));
        Ok(out)
    }
}
