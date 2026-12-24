//! Song persistence, WAV import and the workspace's direct and background bounces.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use asset_db::{AssetDb, AssetKind};
use daw::project::{Bounce, Format, Project};
use daw::transport::Transport;
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::limits::DecodeLimits;
use timeline::time::Time;

use super::{DAW_SAMPLE_RATE, DawWorkspace, MAX_TAKE_FRAMES, render_song};
use crate::{
    background_jobs::BackgroundComputePool,
    bridge_support::{self, BridgeSupportError, PublishFailure, PublishStep},
    daw_io::{self, BounceJob, BounceSource, BounceState, ResampledImportReport},
    path_requests,
};

/// Maximum `.daw` v2 file size accepted from disk (matching `daw::project::storage`).
const MAX_DAW_V2_BYTES: u64 = 160 * 1024 * 1024;

/// Largest WAV file read from disk: a full-length 32-bit stereo take plus metadata.
const MAX_WAV_BYTES: u64 = MAX_TAKE_FRAMES as u64 * 8 + 1024 * 1024;

/// Different workspaces can export to the same directory. The bridge's
/// backup/install sequence needs exclusive access through commit or rollback.
/// Render and stage in parallel, then recheck the destination under this lock.
fn commit_lock() -> MutexGuard<'static, ()> {
    static DAW_COMMIT: Mutex<()> = Mutex::new(());
    DAW_COMMIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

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
        self.start_export_with_sources(pool, dir, include_daw_file, None)
    }

    pub(super) fn start_export_with_sources(
        &mut self,
        pool: &mut BackgroundComputePool,
        dir: &Path,
        include_daw_file: bool,
        sources: Option<daw_io::SharedSources>,
    ) -> Result<u64, String> {
        self.require_no_bounce_job()?;
        let source = match &self.last_bounce {
            Some(bounce) => BounceSource::Bounced(Arc::clone(bounce)),
            None => BounceSource::Render(Arc::clone(&self.project), self.capture_inserts()?),
        };
        let mut target = ExportTarget::capture(&self.project, dir, include_daw_file)?;
        target.sources = sources;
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
    /// into `dir` as a staged set. An existing directory retains unrelated files.
    pub fn export_bounce_wavs(
        &mut self,
        dir: &Path,
        include_daw_file: bool,
    ) -> Result<BounceExportSummary, String> {
        let target = ExportTarget::capture(&self.project, dir, include_daw_file)?;
        target.destination.as_ref().map_err(Clone::clone)?;
        self.poll_bounce();
        if self.last_bounce.is_none() {
            let _ = self.bounce()?;
        }
        let bounce = self.last_bounce.as_ref().ok_or("missing bounced audio")?;
        target.write(bounce, |_| false)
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
        self.save_song_to(path, true, true)
    }

    pub(crate) fn save_song_to(
        &mut self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<usize, String> {
        self.publish_song(
            path,
            create_missing_parents,
            allow_overwrite,
            |_| {},
            |_| {},
        )
    }

    /// Serialize the exclusively borrowed song once. Only a verified write
    /// moves the save point. Undo and redo keep their original entries.
    fn publish_song(
        &mut self,
        path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
        after_sync: impl FnOnce(&Path),
        after_publish: impl FnOnce(&Path),
    ) -> Result<usize, String> {
        let leaf = path.file_name().ok_or("Missing DAW file name")?;
        let parent = path.parent().unwrap_or(Path::new("."));
        let mut folder = OutputFolder::inspect(parent)?;
        let target = folder.path.join(leaf);
        let original = output_file(&target)?;
        let bytes = self.save_daw_bytes()?;
        if create_missing_parents {
            folder.create_missing()?;
        }
        folder.check()?;
        check_file(&target, original.as_ref())?;
        let mut commit = None;
        path_requests::write_bytes_atomic_checked(
            &target,
            &bytes,
            false,
            allow_overwrite && original.is_some(),
            |staged, file| {
                let owner = FileEntry::from_file(file)
                    .map_err(|e| format!("stat staged song {}: {e}", staged.display()))?;
                after_sync(staged);
                commit = Some(commit_lock());
                folder.check()?;
                check_file(staged, Some(&owner))?;
                check_file(&target, original.as_ref())
            },
        )?;
        after_publish(&target);
        folder.check()?;
        verify_saved_song(&target, &bytes)?;
        folder.check()?;
        self.path = Some(path.to_path_buf());
        self.mark_saved();
        drop(commit);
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

/// A promised export outlives the editable song. Capture the filenames and
/// destination revisions before queuing or rendering either kind of bounce.
pub(crate) struct ExportTarget {
    dir: PathBuf,
    stems: Vec<(String, PathBuf)>,
    song: Option<Vec<u8>>,
    // Invalid destinations, like other I/O failures, are reported by the
    // background job. The direct caller checks this before rendering.
    destination: Result<ExportDestination, String>,
    sources: Option<daw_io::SharedSources>,
}

struct ExportDestination {
    folder: OutputFolder,
    incumbents: Vec<Option<FileEntry>>,
}

impl ExportTarget {
    fn capture(project: &Project, dir: &Path, include_song: bool) -> Result<Self, String> {
        let names = project
            .strips()
            .map(|(name, _)| name)
            .chain(project.aux_buses().iter().map(|bus| bus.name.as_str()));
        let stems = stem_names(names);
        let destination = OutputFolder::inspect(dir).and_then(|folder| {
            let incumbents = std::iter::once(Path::new("master.wav"))
                .chain(stems.iter().map(|(_, name)| name.as_path()))
                .chain(include_song.then_some(Path::new("song.daw")))
                .map(|name| output_file(&folder.path.join(name)))
                .collect::<Result<_, _>>()?;
            Ok(ExportDestination { folder, incumbents })
        });
        Ok(Self {
            dir: dir.to_owned(),
            stems,
            song: include_song.then(|| project.save()).transpose()?,
            destination,
            sources: None,
        })
    }

    pub(crate) fn write(
        self,
        bounce: &Bounce,
        mut cancelled: impl FnMut(&PublishStep) -> bool,
    ) -> Result<BounceExportSummary, String> {
        let mut dest = self.destination?;
        if self
            .stems
            .iter()
            .map(|(track, _)| track)
            .ne(bounce.stems.iter().map(|(track, _)| track))
        {
            return Err("rendered stems do not match the captured song".into());
        }
        let mut files = vec![(Path::new("master.wav"), bounce.master.as_slice())];
        for ((_, name), (_, wav)) in self.stems.iter().zip(&bounce.stems) {
            files.push((name.as_path(), wav));
        }
        if let Some(song) = &self.song {
            files.push((Path::new("song.daw"), song));
        }
        dest.check_all(&files)?;
        let output = dest.folder.path.clone();
        let mut creating = None;
        let mut commit = None;
        let mut current = None;
        let outcome = bridge_support::publish_with_commit_hook(
            &output,
            &files,
            |step| {
                if matches!(
                    step,
                    PublishStep::RenameFreshTarget(_) | PublishStep::CreateBackupDir(_)
                ) {
                    commit = Some(commit_lock());
                    current = self.sources.as_ref().map(daw_io::SharedSources::current);
                    if let Some(inputs) = &current {
                        let paths: Vec<_> =
                            files.iter().map(|(leaf, _)| output.join(leaf)).collect();
                        inputs
                            .check_outputs(paths.iter().map(|p| p.as_path()))
                            .map_err(BridgeSupportError::Io)?;
                    }
                }
                if cancelled(&step) {
                    return Err(BridgeSupportError::Io("DAW export cancelled".into()));
                }
                dest.before_step(&files, step, &mut creating)
                    .map_err(BridgeSupportError::Io)
            },
            |_| {},
        );
        drop(current);
        drop(commit);
        match outcome {
            Err(PublishFailure::Rejected(error) | PublishFailure::Restored(error)) => {
                return Err(error.to_string());
            }
            Err(PublishFailure::Retained { error, backups }) => {
                return Err(format!("{error} (retained DAW backups: {backups:?})"));
            }
            Ok(publication) => {
                // A cleanup problem after commit cannot turn a completed
                // export into a failure or discard its summary.
                if let Some(error) = publication.cleanup_warning {
                    let _ = writeln!(std::io::stderr().lock(), "DAW export: {error}");
                }
            }
        }
        Ok(BounceExportSummary {
            master_path: self.dir.join("master.wav"),
            stem_paths: self
                .stems
                .into_iter()
                .map(|(track, file)| (track, self.dir.join(file)))
                .collect(),
            daw_path: self.song.map(|_| self.dir.join("song.daw")),
            dir: self.dir,
            master_bytes: bounce.master.len(),
        })
    }
}

impl ExportDestination {
    fn check_all(&self, files: &[(&Path, &[u8])]) -> Result<(), String> {
        self.folder.check()?;
        for ((name, _), old) in files.iter().zip(&self.incumbents) {
            check_file(&self.folder.path.join(name), old.as_ref())?;
        }
        Ok(())
    }

    fn before_step(
        &mut self,
        files: &[(&Path, &[u8])],
        step: PublishStep,
        creating: &mut Option<PathBuf>,
    ) -> Result<(), String> {
        if let Some(parent) = creating.take() {
            self.folder.record_created(&parent)?;
        }
        match step {
            // A fresh folder commits by rename. In an existing folder check
            // the complete set after staging, then each incumbent again just
            // before moving it into backup. Earlier names have changed by then.
            PublishStep::RenameFreshTarget(_) | PublishStep::CreateBackupDir(_) => {
                self.check_all(files)
            }
            PublishStep::BackupTarget { index, rel_path } => {
                self.folder.check()?;
                check_file(
                    &self.folder.path.join(rel_path),
                    self.incumbents[index].as_ref(),
                )
            }
            PublishStep::CreateParentDir(parent) => {
                self.folder.check()?;
                *creating = Some(parent);
                Ok(())
            }
            _ => self.folder.check(),
        }
    }
}

/// The sanitized leaves are ASCII. Reserve portable, case-insensitive keys
/// for all literal leaves first, including those resembling a generated suffix.
pub(crate) fn stem_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<(String, PathBuf)> {
    let stems: Vec<_> = names
        .enumerate()
        .map(|(i, name)| (name, sanitize_stem_filename(name, i)))
        .collect();
    let mut reserved: HashSet<_> = stems
        .iter()
        .map(|(_, name)| name.to_ascii_lowercase())
        .collect();
    let mut seen = HashSet::new();
    stems
        .into_iter()
        .enumerate()
        .map(|(i, (track, mut name))| {
            let key = name.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                let mut suffix = i;
                while !reserved.insert(format!("{key}-{suffix}")) {
                    suffix += 1;
                }
                name = format!("{name}-{suffix}");
            }
            (track.to_owned(), PathBuf::from(format!("stem-{name}.wav")))
        })
        .collect()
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

/// All existing components must still be the selected directories, and all
/// missing components must stay absent until the publisher creates them.
struct OutputFolder {
    path: PathBuf,
    components: Vec<(PathBuf, Option<foundation::file_id::FileId>)>,
}

impl OutputFolder {
    fn inspect(dir: &Path) -> Result<Self, String> {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        let absolute = std::path::absolute(dir)
            .map_err(|e| format!("resolve DAW output {}: {e}", dir.display()))?;
        let mut path = PathBuf::new();
        let mut components = Vec::new();
        for part in absolute.components() {
            match part {
                Component::CurDir => continue,
                Component::ParentDir => {
                    // Inspect before collapsing '..' so a link never escapes
                    // validation through lexical path normalization.
                    if path.pop() {
                        components.pop();
                    }
                    continue;
                }
                Component::Prefix(_) => {
                    path.push(part);
                    continue;
                }
                _ => path.push(part),
            }
            components.push((path.clone(), output_folder(&path)?));
        }
        Ok(Self { path, components })
    }

    fn check(&self) -> Result<(), String> {
        for (path, old) in &self.components {
            match (old, output_folder(path)?) {
                (None, None) => {}
                (Some(old), Some(now)) if old == &now => {}
                _ => return Err(format!("DAW output directory changed: {}", path.display())),
            }
        }
        Ok(())
    }

    fn record_created(&mut self, path: &Path) -> Result<(), String> {
        let (_, owner) = self
            .components
            .iter_mut()
            .find(|(part, old)| part == path && old.is_none())
            .ok_or_else(|| format!("unexpected DAW output directory {}", path.display()))?;
        *owner = Some(
            output_folder(path)?
                .ok_or_else(|| format!("new DAW directory disappeared: {}", path.display()))?,
        );
        Ok(())
    }

    fn create_missing(&mut self) -> Result<(), String> {
        for (path, owner) in &mut self.components {
            match owner {
                Some(old) if output_folder(path)?.is_some_and(|now| *old == now) => {}
                Some(_) => return Err(format!("DAW output directory changed: {}", path.display())),
                None => {
                    fs::create_dir(&*path)
                        .map_err(|e| format!("create DAW directory {}: {e}", path.display()))?;
                    *owner = Some(output_folder(path)?.ok_or_else(|| {
                        format!("new DAW directory disappeared: {}", path.display())
                    })?);
                }
            }
        }
        Ok(())
    }
}

fn output_metadata(path: &Path) -> Result<Option<fs::Metadata>, String> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("inspect DAW output {}: {e}", path.display())),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!("refusing reparse point at {}", path.display()));
        }
    }
    if meta.is_symlink() {
        return Err(format!("refusing symlink at {}", path.display()));
    }
    Ok(Some(meta))
}

fn output_folder(path: &Path) -> Result<Option<foundation::file_id::FileId>, String> {
    let meta = output_metadata(path)?;
    match meta {
        None => Ok(None),
        Some(m) if m.is_dir() => Ok(Some(
            foundation::file_id::FileId::from_path(path)
                .map_err(|e| format!("inspect DAW output {}: {e}", path.display()))?,
        )),
        Some(_) => Err(format!("DAW output {} is not a directory", path.display())),
    }
}

struct FileEntry {
    id: foundation::file_id::FileId,
    meta: fs::Metadata,
}

impl FileEntry {
    fn from_file(file: &fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self { id, meta })
    }
}

fn output_file(path: &Path) -> Result<Option<FileEntry>, String> {
    let meta = output_metadata(path)?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(format!(
            "DAW output {} is not a regular file",
            path.display()
        ));
    }
    if meta.permissions().readonly() {
        return Err(format!("DAW output {} is read-only", path.display()));
    }
    let id = foundation::file_id::FileId::from_path(path)
        .map_err(|e| format!("inspect DAW output {}: {e}", path.display()))?;
    Ok(Some(FileEntry { id, meta }))
}

fn same_revision(old: &FileEntry, now: &FileEntry) -> bool {
    if old.id != now.id {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (old.meta.ctime(), old.meta.ctime_nsec()) != (now.meta.ctime(), now.meta.ctime_nsec()) {
            return false;
        }
    }
    old.meta.len() == now.meta.len()
        && matches!((old.meta.modified(), now.meta.modified()), (Ok(a), Ok(b)) if a == b)
}

fn check_file(path: &Path, old: Option<&FileEntry>) -> Result<(), String> {
    match (old, output_file(path)?) {
        (None, None) => Ok(()),
        (Some(old), Some(now)) if same_revision(old, &now) => Ok(()),
        _ => Err(format!("DAW output file changed: {}", path.display())),
    }
}

/// Compare every byte with the serialization already in memory, without
/// allocating a second copy. Verify the opened file and its named revision.
fn verify_saved_song(path: &Path, expected: &[u8]) -> Result<(), String> {
    let changed = || format!("saved DAW song changed before adoption: {}", path.display());
    let current = output_file(path)?.ok_or_else(changed)?;
    if current.meta.len() != expected.len() as u64 {
        return Err(changed());
    }
    let mut file = fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let opened = FileEntry::from_file(&file).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if !opened.meta.is_file() || !same_revision(&current, &opened) {
        return Err(changed());
    }
    let mut buf = [0u8; 8192];
    for chunk in expected.chunks(buf.len()) {
        let part = &mut buf[..chunk.len()];
        file.read_exact(part)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if part != chunk {
            return Err(changed());
        }
    }
    check_file(path, Some(&current))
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

#[cfg(test)]
mod stem_commit {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    const WAV: &[u8] =
        include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
    const MEMBERS: [&str; 3] = ["master.wav", "stem-first.wav", "stem-last.wav"];

    struct Output(PathBuf);

    impl Output {
        fn new() -> Self {
            let dir = crate::scratch::create_dir(std::env::temp_dir(), "daw-publish");
            for name in MEMBERS {
                fs::write(dir.join(name), name).unwrap();
            }
            Self(dir)
        }

        fn original(&self) {
            for name in MEMBERS {
                assert_eq!(fs::read(self.0.join(name)).unwrap(), name.as_bytes());
            }
            assert_eq!(fs::read_dir(&self.0).unwrap().count(), MEMBERS.len());
        }
    }

    impl Drop for Output {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn song() -> DawWorkspace {
        let mut ws = DawWorkspace::new(0.02).unwrap();
        for name in ["first", "last"] {
            ws.import_wav_take(name, Time(0), WAV).unwrap();
            ws.set_strip_gain(name, 0.25).unwrap();
        }
        ws
    }

    #[test]
    fn cancel_between_last_backup_and_install_restores_the_entire_set() {
        let out = Output::new();
        let mut ws = song();
        let target = ExportTarget::capture(&ws.project, &out.0, false).unwrap();
        ws.bounce().unwrap();
        let bounce = ws.last_bounce.take().unwrap();
        let mut pool = BackgroundComputePool::new();
        let (ready, held) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let id = pool
            .spawn_job("DAW commit", move |ctx| {
                target.write(&bounce, |step| {
                    if matches!(step, PublishStep::SwapTarget { index: 2, .. }) {
                        ready.send(()).unwrap();
                        wait.recv_timeout(Duration::from_secs(60)).unwrap();
                    }
                    ctx.is_cancelled()
                })?;
                Ok(String::new())
            })
            .unwrap();
        let job = pool.take_job(id).unwrap();
        held.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(
            fs::read(out.0.join(MEMBERS[0]))
                .unwrap()
                .starts_with(b"RIFF")
        );
        assert!(
            fs::read(out.0.join(MEMBERS[1]))
                .unwrap()
                .starts_with(b"RIFF")
        );
        assert!(!out.0.join(MEMBERS[2]).exists());
        job.request_cancel();
        resume.send(()).unwrap();
        let result = job.wait();
        assert!(
            !result.succeeded && result.summary.contains("cancelled"),
            "{result:?}"
        );
        out.original();
    }

    #[test]
    fn blocked_restore_reports_the_only_original_and_leaves_the_competitor() {
        let out = Output::new();
        let mut ws = song();
        let target = ExportTarget::capture(&ws.project, &out.0, false).unwrap();
        let mut backup = None;
        let error = target
            .write(ws.bounce().unwrap(), |step| {
                match step {
                    PublishStep::CreateBackupDir(dir) => backup = Some(dir.clone()),
                    PublishStep::SwapTarget { index: 2, rel_path } => {
                        // The original is in backup and an outside writer claims the name.
                        fs::write(out.0.join(rel_path), b"another writer").unwrap();
                    }
                    _ => {}
                }
                false
            })
            .unwrap_err();
        let retained = backup.unwrap().join(MEMBERS[2]);
        assert!(error.contains(&retained.display().to_string()), "{error}");
        assert_eq!(fs::read(retained).unwrap(), MEMBERS[2].as_bytes());
        assert_eq!(fs::read(out.0.join(MEMBERS[2])).unwrap(), b"another writer");
        for name in &MEMBERS[..2] {
            assert_eq!(fs::read(out.0.join(name)).unwrap(), name.as_bytes());
        }
    }

    #[test]
    fn late_incumbent_edit_rolls_back_earlier_swaps() {
        let out = Output::new();
        let mut ws = song();
        let target = ExportTarget::capture(&ws.project, &out.0, false).unwrap();
        let error = target
            .write(ws.bounce().unwrap(), |step| {
                if let PublishStep::BackupTarget { index: 2, rel_path } = step {
                    fs::write(out.0.join(rel_path), b"edited during publication").unwrap();
                }
                false
            })
            .unwrap_err();
        assert!(error.contains(MEMBERS[2]), "{error}");
        assert_eq!(
            fs::read(out.0.join(MEMBERS[2])).unwrap(),
            b"edited during publication"
        );
        for name in &MEMBERS[..2] {
            assert_eq!(fs::read(out.0.join(name)).unwrap(), name.as_bytes());
        }
        assert_eq!(fs::read_dir(&out.0).unwrap().count(), MEMBERS.len());
    }

    #[test]
    fn cancelling_before_a_fresh_directory_rename_removes_staged_files_and_parents() {
        let out = Output::new();
        let mut ws = song();
        let nested = out.0.join("one/two/mix");
        let target = ExportTarget::capture(&ws.project, &nested, true).unwrap();
        let error = target
            .write(ws.bounce().unwrap(), |step| {
                matches!(step, PublishStep::RenameFreshTarget(_))
            })
            .unwrap_err();
        assert!(error.contains("cancelled"), "{error}");
        out.original();
        let export = ws.export_bounce_wavs(&nested, true).unwrap();
        assert_eq!(
            fs::read(export.daw_path.unwrap()).unwrap(),
            ws.save_daw_bytes().unwrap()
        );
        assert_eq!(fs::read_dir(nested).unwrap().count(), 4);
    }

    #[test]
    fn editing_the_incumbent_during_save_blocks_the_final_swap() {
        let out = Output::new();
        let mut ws = song();
        let saved = out.0.join("saved.daw");
        ws.save_daw_file(&saved).unwrap();
        let previous = fs::read(&saved).unwrap();
        ws.set_strip_mute("first", true).unwrap();
        let expected = ws.save_daw_bytes().unwrap();
        let history = ws.undo_len();
        let target = out.0.join("target.daw");
        fs::write(&target, b"incumbent").unwrap();
        let error = ws
            .publish_song(
                &target,
                false,
                true,
                |staged| {
                    assert_eq!(fs::read(staged).unwrap(), expected);
                    assert_eq!(fs::read(&target).unwrap(), b"incumbent");
                    fs::write(&target, b"outside edit during staging").unwrap();
                },
                |_| panic!("published over an external edit"),
            )
            .unwrap_err();
        assert!(error.contains("output file changed"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), b"outside edit during staging");
        assert_eq!(fs::read(&saved).unwrap(), previous);
        assert_eq!(fs::read_dir(&out.0).unwrap().count(), MEMBERS.len() + 2);
        assert_eq!(ws.path(), Some(saved.as_path()));
        assert!(ws.dirty());
        assert_eq!(ws.undo_len(), history);
        ws.save_daw_file(&target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), expected);
        assert_eq!(ws.path(), Some(target.as_path()));
        assert!(!ws.dirty());
    }

    #[test]
    fn replaced_staging_file_is_neither_published_nor_removed() {
        let out = Output::new();
        let mut ws = song();
        let destination = out.0.join("current.daw");
        fs::write(&destination, b"incumbent").unwrap();
        let moved = out.0.join("moved.daw");
        let mut occupied = PathBuf::new();
        let error = ws
            .publish_song(
                &destination,
                false,
                true,
                |staged| {
                    fs::rename(staged, &moved).unwrap();
                    fs::write(staged, b"outside staging occupant").unwrap();
                    occupied = staged.to_owned();
                },
                |_| panic!("published a different staging file"),
            )
            .unwrap_err();
        assert!(error.contains("output file changed"), "{error}");
        assert_eq!(fs::read(occupied).unwrap(), b"outside staging occupant");
        assert_eq!(fs::read(moved).unwrap(), ws.save_daw_bytes().unwrap());
        assert_eq!(fs::read(destination).unwrap(), b"incumbent");
        assert_eq!(ws.path(), None);
        assert!(ws.dirty());
    }

    #[test]
    fn same_length_substitution_prevents_adoption_and_keeps_the_last_save_point() {
        let out = Output::new();
        let mut ws = song();
        let saved = out.0.join("saved.daw");
        ws.save_daw_file(&saved).unwrap();
        let previous = fs::read(&saved).unwrap();
        ws.set_strip_mute("first", true).unwrap();
        let undo = ws.undo_len();
        let target = out.0.join("other.daw");
        let error = ws
            .publish_song(
                &target,
                false,
                false,
                |_| {},
                |path| {
                    let mut changed = fs::read(path).unwrap();
                    *changed.last_mut().unwrap() ^= 1;
                    fs::write(path, changed).unwrap();
                },
            )
            .unwrap_err();
        assert!(error.contains("changed before adoption"), "{error}");
        assert_eq!(ws.path(), Some(saved.as_path()));
        assert!(ws.dirty());
        assert_eq!(ws.undo_len(), undo);
        assert!(ws.undo().unwrap());
        assert!(!ws.dirty());
        assert_eq!(ws.save_daw_bytes().unwrap(), previous);
        assert_eq!(fs::read(saved).unwrap(), previous);
    }
}
