//! H.264 movie sink for streamed NLE renders, encoded by the staged LGPL ffmpeg.
//!
//! [`MovieSink`] implements [`nle::FrameAudioSink`]. Frames go straight to the
//! stdin of an `ffmpeg` child (`libopenh264`), so no more than one picture is
//! held at a time however long the render is. The aligned stereo audio of every
//! frame is converted to PCM16 and spooled to disk. [`MovieSink::finish`] muxes
//! the encoded video with the audio (AAC in MP4, or PCM16 in QuickTime MOV)
//! without re-encoding the picture.
//!
//! Every intermediate file is a hidden sibling of the deliverable ending in
//! [`MOVIE_STAGING_SUFFIX`], reserved with `create_new` and pinned by an open
//! handle alongside the parent directory's identity so concurrent sinks never
//! share one and substituted paths are never overwritten, published or removed.
//! FFmpeg writes only through owned file handles (`fd:`) and reads the PCM
//! spool through one (`pipe:0`), without `-y`. The mux pass has a single stdin,
//! so it reopens the encoded video by path: a path substituted at that moment
//! can be read, and the revision check after the mux then refuses to publish.
//! The deliverable appears only through one atomic rename at the end of
//! [`MovieSink::finish`]. [`MovieSink::abort`], dropping an unfinished sink or
//! any error closes ffmpeg's stdin, kills and reaps the child, and removes only
//! still-owned staging files inside the unchanged parent directory. A file
//! already at the output path is never opened, truncated or removed unless a
//! finished movie replaces it.

use nle::{FrameAudioSink, RenderedFrame, StereoF32};
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{BufWriter, ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::{Child, ChildStderr, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::JoinHandle,
};

/// Suffix of every staging file a [`MovieSink`] creates next to its output.
pub const MOVIE_STAGING_SUFFIX: &str = ".tmp";

const MAX_FPS: u32 = 240;
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
/// OpenH264 level 5.2 tops out at 4096x2304.
const MAX_WIDTH: u32 = 4096;
const MAX_HEIGHT: u32 = 2304;
const STAGING_ATTEMPTS: u64 = 64;
/// Space reserved for the movie index: a fixed part plus this much per video or
/// audio packet. The per-packet MP4/MOV sample tables need under 48 bytes.
const MOOV_BASE_BYTES: u64 = 64 * 1024;
const MOOV_BYTES_PER_PACKET: u64 = 64;
/// Fewest samples in an audio packet: PCM at the lowest rate (AAC uses 1024).
const MIN_AUDIO_PACKET_SAMPLES: u64 = 512;
/// Bytes of ffmpeg diagnostics kept for error messages.
const STDERR_TAIL: usize = 8 * 1024;

static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);

/// Audio track encoding of a [`MovieSink`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovieAudioCodec {
    /// FFmpeg's native LGPL AAC encoder in an MP4 container.
    Aac { bitrate_kbps: u32 },
    /// Lossless little-endian PCM16 in a QuickTime MOV container.
    Pcm16,
}

impl MovieAudioCodec {
    /// Container format passed to ffmpeg's `-f`.
    #[must_use]
    pub fn container(self) -> &'static str {
        match self {
            Self::Aac { .. } => "mp4",
            Self::Pcm16 => "mov",
        }
    }
}

/// Settings of a [`MovieSink`]. Pictures are straight sRGB8 RGBA from
/// [`RenderedFrame::rgba`]; they are encoded as limited-range BT.709 4:2:0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovieSinkConfig {
    pub width: u32,
    pub height: u32,
    /// Must equal the timeline rate: [`RenderedFrame`] carries no clock.
    pub fps: u32,
    pub video_bitrate_kbps: u32,
    /// Stereo rate of the frames' audio. `None` writes a video-only movie and
    /// rejects frames that carry audio.
    pub audio_sample_rate: Option<u32>,
    pub audio_codec: MovieAudioCodec,
}

impl MovieSinkConfig {
    /// UHD 3840x2160 H.264 at 40 Mbit/s with 256 kbit/s AAC.
    #[must_use]
    pub const fn uhd_4k(fps: u32, audio_sample_rate: Option<u32>) -> Self {
        Self {
            width: 3840,
            height: 2160,
            fps,
            video_bitrate_kbps: 40_000,
            audio_sample_rate,
            audio_codec: MovieAudioCodec::Aac { bitrate_kbps: 256 },
        }
    }

    #[must_use]
    pub const fn with_audio_codec(mut self, codec: MovieAudioCodec) -> Self {
        self.audio_codec = codec;
        self
    }

    #[must_use]
    pub const fn with_video_bitrate_kbps(mut self, kbps: u32) -> Self {
        self.video_bitrate_kbps = kbps;
        self
    }

    /// Bytes of one RGBA input picture.
    #[must_use]
    pub fn frame_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(16..=MAX_WIDTH).contains(&self.width)
            || !(16..=MAX_HEIGHT).contains(&self.height)
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
        {
            return Err(format!(
                "movie size {}x{} must be even and within 16x16..={MAX_WIDTH}x{MAX_HEIGHT}",
                self.width, self.height
            ));
        }
        if !(1..=MAX_FPS).contains(&self.fps) {
            return Err(format!(
                "movie frame rate {} outside 1..={MAX_FPS}",
                self.fps
            ));
        }
        if !(100..=400_000).contains(&self.video_bitrate_kbps) {
            return Err("video bitrate outside 100..=400000 kbit/s".into());
        }
        if let Some(rate) = self.audio_sample_rate
            && !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&rate)
        {
            return Err(format!(
                "audio sample rate {rate} outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}"
            ));
        }
        if let MovieAudioCodec::Aac { bitrate_kbps } = self.audio_codec
            && !(32..=512).contains(&bitrate_kbps)
        {
            return Err("AAC bitrate outside 32..=512 kbit/s".into());
        }
        Ok(())
    }

    /// Stereo samples that cover frames `0..frames`: `floor(frames * rate / fps)`.
    #[must_use]
    pub fn audio_samples_for(&self, frames: u64) -> u64 {
        self.audio_samples_bounds(frames).0
    }

    /// Accepted stereo sample counts for `frames` consecutive frames starting at
    /// any timeline frame: `floor(frames * rate / fps)..=ceil(frames * rate / fps)`.
    ///
    /// A render of timeline frames `s..s + frames` carries
    /// `floor((s + frames) * rate / fps) - floor(s * rate / fps)` samples, which
    /// always lies in these bounds, so ranged renders that do not start at frame
    /// zero are accepted while any other rate is still refused.
    #[must_use]
    pub fn audio_samples_bounds(&self, frames: u64) -> (u64, u64) {
        self.audio_sample_rate.map_or((0, 0), |rate| {
            let num = u128::from(frames) * u128::from(rate);
            let fps = u128::from(self.fps.max(1));
            let clamp = |n: u128| u64::try_from(n).unwrap_or(u64::MAX);
            (clamp(num / fps), clamp(num.div_ceil(fps)))
        })
    }
}

/// Result of a published movie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieSinkReport {
    pub path: PathBuf,
    pub bytes: u64,
    pub frames: u64,
    pub audio_samples: u64,
    pub container: &'static str,
}

/// Why a movie could not be staged or published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MovieSinkError {
    /// No staged LGPL ffmpeg could be resolved.
    FfmpegUnavailable(String),
    Config(String),
    Io(String),
    /// ffmpeg exited with an error; carries the tail of its diagnostics.
    Encoder(String),
    /// Frames or audio arrived out of order or with the wrong shape.
    Stream(String),
}

impl fmt::Display for MovieSinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FfmpegUnavailable(e) => write!(f, "staged ffmpeg unavailable: {e}"),
            Self::Config(e) => write!(f, "movie sink config: {e}"),
            Self::Io(e) => write!(f, "movie sink I/O: {e}"),
            Self::Encoder(e) => write!(f, "movie encoder: {e}"),
            Self::Stream(e) => write!(f, "movie stream: {e}"),
        }
    }
}

impl std::error::Error for MovieSinkError {}

impl From<MovieSinkError> for String {
    fn from(e: MovieSinkError) -> Self {
        e.to_string()
    }
}

/// Streams rendered frames into an H.264 movie published atomically at `output`.
pub struct MovieSink {
    config: MovieSinkConfig,
    ffmpeg: PathBuf,
    output: PathBuf,
    /// Pinned identity of the output directory captured before staging.
    parent: DirectoryIdentity,
    /// Encoded video of the first pass. The final staged file when video-only.
    video_stage: Option<StagedFile>,
    /// PCM16 spool, when the movie has audio.
    audio_stage: Option<StagedFile>,
    /// Muxed movie, when the movie has audio.
    mux_stage: Option<StagedFile>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stderr: Option<JoinHandle<String>>,
    audio: Option<BufWriter<File>>,
    pcm: Vec<u8>,
    audio_bytes: u64,
    frames: u64,
    audio_samples: u64,
    bytes: Arc<AtomicU64>,
    published: bool,
}

impl fmt::Debug for MovieSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MovieSink")
            .field("output", &self.output)
            .field("frames", &self.frames)
            .field("audio_samples", &self.audio_samples)
            .field("published", &self.published)
            .finish_non_exhaustive()
    }
}

impl MovieSink {
    /// Stage a movie with the Studio's validated LGPL ffmpeg
    /// (`crate::resolve_studio_ffmpeg`).
    pub fn create(output: &Path, config: MovieSinkConfig) -> Result<Self, MovieSinkError> {
        let ffmpeg = crate::resolve_studio_ffmpeg().map_err(MovieSinkError::FfmpegUnavailable)?;
        Self::create_with_ffmpeg(&ffmpeg, output, config)
    }

    /// Stage a movie with an explicit, already validated ffmpeg executable.
    pub fn create_with_ffmpeg(
        ffmpeg: &Path,
        output: &Path,
        config: MovieSinkConfig,
    ) -> Result<Self, MovieSinkError> {
        config.validate().map_err(MovieSinkError::Config)?;
        if !ffmpeg.is_file() {
            return Err(MovieSinkError::FfmpegUnavailable(format!(
                "{} is not a file",
                ffmpeg.display()
            )));
        }
        let (output, parent_identity) = validate_output(output)?;
        let name = output
            .file_name()
            .ok_or_else(|| MovieSinkError::Config("output path has no file name".into()))?
            .to_string_lossy()
            .into_owned();
        let parent = parent_identity.path.clone();
        let has_audio = config.audio_sample_rate.is_some();
        let mut sink = Self {
            config,
            ffmpeg: ffmpeg.to_path_buf(),
            output,
            parent: parent_identity,
            video_stage: None,
            audio_stage: None,
            mux_stage: None,
            child: None,
            stdin: None,
            stderr: None,
            audio: None,
            pcm: Vec::new(),
            audio_bytes: 0,
            frames: 0,
            audio_samples: 0,
            bytes: Arc::new(AtomicU64::new(0)),
            published: false,
        };
        // From here on `Drop` removes whatever was reserved and is still owned.
        sink.video_stage = Some(reserve(&parent, &name, "video")?);
        if has_audio {
            let audio_stage = reserve(&parent, &name, "audio")?;
            let spool_file = audio_stage
                .file
                .try_clone()
                .map_err(|e| MovieSinkError::Io(format!("clone audio spool handle: {e}")))?;
            sink.audio_stage = Some(audio_stage);
            sink.audio = Some(BufWriter::with_capacity(1 << 16, spool_file));
            sink.mux_stage = Some(reserve(&parent, &name, "movie")?);
        }
        sink.spawn_encoder()?;
        Ok(sink)
    }

    fn spawn_encoder(&mut self) -> Result<(), MovieSinkError> {
        self.parent.check()?;
        let video_stage = self
            .video_stage
            .as_ref()
            .ok_or_else(|| MovieSinkError::Io("missing video staging file".into()))?;
        video_stage.check_owned("video", None)?;
        let encoded = video_stage
            .file
            .try_clone()
            .map_err(|e| MovieSinkError::Io(format!("clone video stage handle: {e}")))?;
        let c = self.config;
        // Video-only movies are published straight from the first pass.
        let format = if self.config.audio_sample_rate.is_some() {
            "mp4"
        } else {
            c.audio_codec.container()
        };
        // Pass ffmpeg the exact handle created with `create_new` so it never
        // reopens or overwrites a replacement by name.
        let mut child = Command::new(&self.ffmpeg)
            .args(["-hide_banner", "-nostats", "-v", "error"])
            .args(["-f", "rawvideo", "-pix_fmt", "rgba"])
            .args(["-s", &format!("{}x{}", c.width, c.height)])
            .args(["-framerate", &c.fps.to_string(), "-i", "pipe:0", "-an"])
            .args(["-c:v", "libopenh264", "-rc_mode", "bitrate"])
            .args(["-b:v", &format!("{}k", c.video_bitrate_kbps)])
            .args(["-pix_fmt", "yuv420p"])
            // Same transfer handling as the Studio MP4 export: sRGB pictures,
            // limited-range BT.709 matrix, declared in the container and SPS.
            .args(["-vf", "scale=out_color_matrix=bt709:out_range=tv"])
            .args(["-colorspace", "bt709", "-color_primaries", "bt709"])
            .args(["-color_trc", "iec61966-2-1", "-color_range", "tv"])
            .args([
                "-bsf:v",
                "h264_metadata=colour_primaries=1:transfer_characteristics=13:matrix_coefficients=1:video_full_range_flag=0",
            ])
            .args(["-f", format, "fd:"])
            .stdin(Stdio::piped())
            .stdout(encoded)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                MovieSinkError::Encoder(format!("spawn {}: {e}", self.ffmpeg.display()))
            })?;
        self.stdin = child.stdin.take();
        self.stderr = child.stderr.take().map(spawn_stderr_tail);
        self.child = Some(child);
        Ok(())
    }

    #[must_use]
    pub fn config(&self) -> &MovieSinkConfig {
        &self.config
    }

    #[must_use]
    pub fn output(&self) -> &Path {
        &self.output
    }

    /// Staging files currently reserved next to the output.
    #[must_use]
    pub fn staging_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(stage) = &self.video_stage {
            paths.push(stage.path.clone());
        }
        if let Some(stage) = &self.audio_stage {
            paths.push(stage.path.clone());
        }
        if let Some(stage) = &self.mux_stage {
            paths.push(stage.path.clone());
        }
        paths
    }

    #[must_use]
    pub fn frames_written(&self) -> u64 {
        self.frames
    }

    #[must_use]
    pub fn audio_samples_written(&self) -> u64 {
        self.audio_samples
    }

    /// Bytes staged on disk so far: encoded video plus spooled PCM, then the
    /// published movie size after [`MovieSink::finish`]. Shared so a render
    /// job can report it without owning the sink.
    #[must_use]
    pub fn byte_meter(&self) -> Arc<AtomicU64> {
        self.bytes.clone()
    }

    /// Stop the encoder and remove every still-owned staging file. The output
    /// path and any substituted files are untouched.
    pub fn abort(self) {
        drop(self);
    }

    fn update_meter(&self) {
        let video = self
            .video_stage
            .as_ref()
            .and_then(|stage| stage.file.metadata().ok())
            .map_or(0, |m| m.len());
        self.bytes
            .store(video + self.audio_bytes, Ordering::Relaxed);
    }

    /// Close the encoder's stdin and wait for it. Returns its diagnostics on failure.
    fn close_encoder(&mut self) -> Result<(), MovieSinkError> {
        drop(self.stdin.take());
        let status = match self.child.take() {
            Some(mut child) => child.wait(),
            None => return Err(MovieSinkError::Encoder("encoder already closed".into())),
        };
        let diag = self.join_stderr();
        let status =
            status.map_err(|e| MovieSinkError::Encoder(format!("wait for ffmpeg: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(MovieSinkError::Encoder(format!(
                "ffmpeg exited with {status}: {diag}"
            )))
        }
    }

    fn join_stderr(&mut self) -> String {
        self.stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }

    /// Diagnostics after a failed pipe write: the encoder most likely died.
    fn encoder_failure(&mut self, what: &str, e: &std::io::Error) -> MovieSinkError {
        drop(self.stdin.take());
        let status = self.child.as_mut().and_then(|c| c.wait().ok());
        self.child = None;
        let diag = self.join_stderr();
        MovieSinkError::Encoder(match status {
            Some(s) => format!("{what}: {e}; ffmpeg exited with {s}: {diag}"),
            None => format!("{what}: {e}; {diag}"),
        })
    }

    fn write_audio(&mut self, first: u64, audio: &[StereoF32]) -> Result<(), MovieSinkError> {
        let Some(spool) = self.audio.as_mut() else {
            if audio.is_empty() {
                return Ok(());
            }
            return Err(MovieSinkError::Stream(
                "frame carries audio but the movie is video-only".into(),
            ));
        };
        if first != self.audio_samples {
            return Err(MovieSinkError::Stream(format!(
                "audio block starts at sample {first}, expected {}",
                self.audio_samples
            )));
        }
        // Bounds rather than exact counts: a ranged render's frame `i` is timeline
        // frame `start + i`, whose block length depends on the unknown `start`.
        let (min_len, max_len) = self.config.audio_samples_bounds(1);
        let (min_total, max_total) = self.config.audio_samples_bounds(self.frames + 1);
        let total = self.audio_samples.checked_add(audio.len() as u64);
        if !(min_len..=max_len).contains(&(audio.len() as u64))
            || !total.is_some_and(|t| (min_total..=max_total).contains(&t))
        {
            return Err(MovieSinkError::Stream(format!(
                "frame {} carries {} audio samples ({} so far), expected {min_len}..={max_len} \
                 per frame and {min_total}..={max_total} in total: render audio rate must \
                 match the movie's",
                self.frames,
                audio.len(),
                self.audio_samples
            )));
        }
        self.pcm.clear();
        for &[l, r] in audio {
            for s in [l, r] {
                if !s.is_finite() {
                    return Err(MovieSinkError::Stream("non-finite audio sample".into()));
                }
                let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                self.pcm.extend_from_slice(&v.to_le_bytes());
            }
        }
        spool
            .write_all(&self.pcm)
            .map_err(|e| MovieSinkError::Io(format!("spool audio: {e}")))?;
        self.audio_bytes += self.pcm.len() as u64;
        self.audio_samples += audio.len() as u64;
        Ok(())
    }

    /// Feed one frame. Errors leave the sink unfinished; drop or abort it.
    pub fn push_frame(&mut self, frame: &RenderedFrame<'_>) -> Result<(), MovieSinkError> {
        if self.published {
            return Err(MovieSinkError::Stream("movie already published".into()));
        }
        let c = self.config;
        if (frame.width, frame.height) != (c.width, c.height) || frame.rgba.len() != c.frame_bytes()
        {
            return Err(MovieSinkError::Stream(format!(
                "frame {}x{} ({} bytes) does not match the {}x{} movie",
                frame.width,
                frame.height,
                frame.rgba.len(),
                c.width,
                c.height
            )));
        }
        if frame.index != self.frames {
            return Err(MovieSinkError::Stream(format!(
                "frame {} arrived, expected {}",
                frame.index, self.frames
            )));
        }
        self.write_audio(frame.audio_first_sample, frame.audio)?;
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(MovieSinkError::Encoder("encoder is closed".into()));
        };
        if let Err(e) = stdin.write_all(frame.rgba) {
            return Err(self.encoder_failure("write frame to ffmpeg", &e));
        }
        self.frames += 1;
        self.update_meter();
        Ok(())
    }

    /// Finish encoding, mux the audio and publish the movie with one atomic
    /// rename. On error every still-owned staging file is removed and the
    /// output and any substituted files are untouched.
    pub fn finish(mut self) -> Result<MovieSinkReport, MovieSinkError> {
        if self.frames == 0 {
            return Err(MovieSinkError::Stream("no frames were written".into()));
        }
        if let Some(mut spool) = self.audio.take() {
            spool
                .flush()
                .and_then(|()| spool.get_ref().sync_all())
                .map_err(|e| MovieSinkError::Io(format!("flush audio spool: {e}")))?;
        }
        let (min_total, max_total) = self.config.audio_samples_bounds(self.frames);
        if !(min_total..=max_total).contains(&self.audio_samples) {
            return Err(MovieSinkError::Stream(format!(
                "{} audio samples for {} frames, expected {min_total}..={max_total}",
                self.audio_samples, self.frames
            )));
        }
        self.close_encoder()?;
        self.parent.check()?;
        let video_stage = self
            .video_stage
            .as_ref()
            .ok_or_else(|| MovieSinkError::Io("missing video staging file".into()))?;
        // Flush before capturing: Windows may report a stale size and write
        // time for data ffmpeg wrote until the handle is flushed. This is also
        // the durability sync of a video-only movie.
        video_stage
            .file
            .sync_all()
            .map_err(|e| MovieSinkError::Io(format!("sync staged video: {e}")))?;
        let video_rev = video_stage.check_owned("video", None)?;

        let (bytes, staged_path, published_mux) =
            if let (Some(audio_stage), Some(mux_stage), Some(rate)) = (
                self.audio_stage.as_ref(),
                self.mux_stage.as_ref(),
                self.config.audio_sample_rate,
            ) {
                let audio_rev = audio_stage.check_owned("audio", None)?;
                if audio_rev.len != self.audio_bytes {
                    return Err(MovieSinkError::Io(format!(
                        "staged audio {} changed size ({} vs {} bytes)",
                        audio_stage.path.display(),
                        audio_rev.len,
                        self.audio_bytes
                    )));
                }
                mux_stage.check_owned("mux", None)?;
                self.mux(video_stage, audio_stage, mux_stage, rate)?;
                self.parent.check()?;
                video_stage.check_owned("video", Some(&video_rev))?;
                audio_stage.check_owned("audio", Some(&audio_rev))?;
                mux_stage
                    .file
                    .sync_all()
                    .map_err(|e| MovieSinkError::Io(format!("sync staged movie: {e}")))?;
                let mux_rev = mux_stage.check_owned("mux", None)?;
                self.parent.check()?;
                (mux_rev.len, mux_stage.path.clone(), true)
            } else {
                self.parent.check()?;
                (video_rev.len, video_stage.path.clone(), false)
            };

        fs::rename(&staged_path, &self.output).map_err(|e| {
            MovieSinkError::Io(format!("publish movie {}: {e}", self.output.display()))
        })?;
        self.published = true;
        self.bytes.store(bytes, Ordering::Relaxed);
        // The published file now lives at `self.output`; drop our handle to it
        // without trying to remove its old staging path.
        if published_mux {
            self.mux_stage = None;
        } else {
            self.video_stage = None;
        }
        self.remove_all_owned();
        Ok(MovieSinkReport {
            path: self.output.clone(),
            bytes,
            frames: self.frames,
            audio_samples: self.audio_samples,
            container: self.config.audio_codec.container(),
        })
    }

    /// Copy the encoded H.264 stream and encode the spooled PCM into `mux_stage`.
    ///
    /// The PCM spool (`pipe:0`) and the muxed output (`fd:`) are passed as owned
    /// handles without `-y`; the video input is opened by path.
    ///
    /// The index goes in front of the media through `-moov_size`, which ffmpeg
    /// fills by seeking within its open output. `-movflags +faststart` must not
    /// be used here: it reopens the output URL for reading, and reopening `fd:`
    /// reads stdin, which silently corrupts the movie with a zero exit status.
    /// The cost is unused reserved space left in the file as a `free` box.
    fn mux(
        &self,
        video_stage: &StagedFile,
        audio_stage: &StagedFile,
        mux_stage: &StagedFile,
        rate: u32,
    ) -> Result<(), MovieSinkError> {
        let mut audio_file = &audio_stage.file;
        audio_file
            .seek(SeekFrom::Start(0))
            .map_err(|e| MovieSinkError::Io(format!("rewind audio spool: {e}")))?;
        let audio_in = audio_stage
            .file
            .try_clone()
            .map_err(|e| MovieSinkError::Io(format!("clone audio spool handle: {e}")))?;
        let mux_out = mux_stage
            .file
            .try_clone()
            .map_err(|e| MovieSinkError::Io(format!("clone mux stage handle: {e}")))?;
        let codec = self.config.audio_codec;
        let mut cmd = Command::new(&self.ffmpeg);
        cmd.args(["-hide_banner", "-nostats", "-v", "error"])
            .arg("-i")
            .arg(&video_stage.path)
            .args([
                "-f",
                "s16le",
                "-ar",
                &rate.to_string(),
                "-ac",
                "2",
                "-i",
                "pipe:0",
            ])
            .args(["-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy"]);
        match codec {
            MovieAudioCodec::Aac { bitrate_kbps } => {
                cmd.args(["-c:a", "aac", "-b:a", &format!("{bitrate_kbps}k")])
            }
            MovieAudioCodec::Pcm16 => cmd.args(["-c:a", "pcm_s16le"]),
        };
        let audio_packets = self.audio_samples / MIN_AUDIO_PACKET_SAMPLES + 1;
        let moov_size = self
            .frames
            .saturating_add(audio_packets)
            .saturating_mul(MOOV_BYTES_PER_PACKET)
            .saturating_add(MOOV_BASE_BYTES)
            .min(i32::MAX as u64);
        let mut child = cmd
            .args(["-moov_size", &moov_size.to_string()])
            .args(["-f", codec.container(), "fd:"])
            .stdin(audio_in)
            .stdout(mux_out)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| MovieSinkError::Encoder(format!("spawn ffmpeg mux: {e}")))?;
        let stderr = child.stderr.take().map(spawn_stderr_tail);
        let status = child.wait();
        let diag = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
        let status =
            status.map_err(|e| MovieSinkError::Encoder(format!("wait for ffmpeg mux: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(MovieSinkError::Encoder(format!(
                "ffmpeg mux exited with {status}: {diag}"
            )))
        }
    }

    fn remove_all_owned(&mut self) {
        if self.parent.check().is_ok() {
            for stage in [
                self.video_stage.as_ref(),
                self.audio_stage.as_ref(),
                self.mux_stage.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                stage.remove_if_owned();
            }
        }
        self.video_stage = None;
        self.audio_stage = None;
        self.mux_stage = None;
    }
}

impl FrameAudioSink for MovieSink {
    fn write_frame(&mut self, frame: &RenderedFrame<'_>) -> Result<(), String> {
        self.push_frame(frame).map_err(String::from)
    }
}

impl Drop for MovieSink {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        // EOF first so a healthy encoder can stop, then make sure it does.
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = self.join_stderr();
        drop(self.audio.take());
        self.remove_all_owned();
    }
}

/// Read a child's stderr to EOF on a thread, keeping only the last
/// [`STDERR_TAIL`] bytes. The tail is cut on raw bytes and decoded lossily, so
/// a multi-byte character split at the cut cannot panic.
fn spawn_stderr_tail(mut err: ChildStderr) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut tail = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = err.read(&mut buf) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > STDERR_TAIL {
                tail.drain(..tail.len() - STDERR_TAIL);
            }
        }
        String::from_utf8_lossy(&tail).trim().to_string()
    })
}

/// Pinned identity of the output directory where staging files live.
#[derive(Debug)]
struct DirectoryIdentity {
    path: PathBuf,
    id: foundation::file_id::FileId,
    // Keep creation time alongside FileId to detect reuse if the directory
    // cannot be pinned open.
    created: Option<std::time::SystemTime>,
    // Keep the directory inode from being recycled on unlink where permissions
    // allow opening it.
    #[cfg(unix)]
    _pin: Option<fs::ReadDir>,
}

impl DirectoryIdentity {
    fn capture(path: &Path, metadata: &fs::Metadata) -> Result<Self, MovieSinkError> {
        let id = foundation::file_id::FileId::from_path(path).map_err(|e| {
            MovieSinkError::Io(format!("inspect output directory {}: {e}", path.display()))
        })?;
        Ok(Self {
            path: path.to_owned(),
            id,
            created: metadata.created().ok(),
            #[cfg(unix)]
            _pin: fs::read_dir(path).ok(),
        })
    }

    fn matches(&self, current: &fs::Metadata) -> bool {
        let Ok(id) = foundation::file_id::FileId::from_path(&self.path) else {
            return false;
        };
        if self.id != id {
            return false;
        }
        #[cfg(unix)]
        {
            self.created == current.created().ok()
        }
        #[cfg(not(unix))]
        {
            self.created
                .is_some_and(|time| current.created().ok() == Some(time))
        }
    }

    fn check(&self) -> Result<(), MovieSinkError> {
        let current = check_directory_ancestors(&self.path).map_err(|e| match e {
            MovieSinkError::Config(msg) => MovieSinkError::Io(msg),
            other => other,
        })?;
        if !self.matches(&current) {
            return Err(MovieSinkError::Io(format!(
                "output directory {} was replaced",
                self.path.display()
            )));
        }
        Ok(())
    }
}

/// File revision captured from metadata and OS file identity without following symlinks.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileRevision {
    id: foundation::file_id::FileId,
    len: u64,
    modified: Option<std::time::SystemTime>,
    permissions: fs::Permissions,
    #[cfg(unix)]
    ctime: (i64, i64),
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl FileRevision {
    fn capture(id: foundation::file_id::FileId, meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            id,
            len: meta.len(),
            modified: meta.modified().ok(),
            permissions: meta.permissions(),
            #[cfg(unix)]
            ctime: (meta.ctime(), meta.ctime_nsec()),
            #[cfg(not(unix))]
            created: meta.created().ok(),
        }
    }

    fn from_file(file: &File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self::capture(id, &meta))
    }

    fn from_path(path: &Path, meta: &fs::Metadata) -> std::io::Result<Self> {
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self::capture(id, meta))
    }
}

/// Staging file pinned by the exclusive handle returned from `create_new`.
struct StagedFile {
    path: PathBuf,
    file: File,
}

impl StagedFile {
    fn check_owned(
        &self,
        role: &str,
        expected: Option<&FileRevision>,
    ) -> Result<FileRevision, MovieSinkError> {
        let owned = FileRevision::from_file(&self.file).map_err(|e| {
            MovieSinkError::Io(format!("stat staged {role} {}: {e}", self.path.display()))
        })?;
        if let Some(expected) = expected
            && owned != *expected
        {
            return Err(MovieSinkError::Io(format!(
                "staged {role} {} changed",
                self.path.display()
            )));
        }
        let current = fs::symlink_metadata(&self.path).map_err(|e| {
            MovieSinkError::Io(format!(
                "staged {role} {} missing or changed: {e}",
                self.path.display()
            ))
        })?;
        let current_rev = FileRevision::from_path(&self.path, &current).map_err(|e| {
            MovieSinkError::Io(format!(
                "staged {role} {} missing or changed: {e}",
                self.path.display()
            ))
        })?;
        if !current.is_file() || is_link(&current) || current_rev != owned {
            return Err(MovieSinkError::Io(format!(
                "staged {role} {} was replaced",
                self.path.display()
            )));
        }
        Ok(owned)
    }

    /// Remove `self.path` only if it still names this exact owned file.
    /// Caller must have checked the parent directory's identity.
    fn remove_if_owned(&self) {
        let Ok(owned) = FileRevision::from_file(&self.file) else {
            return;
        };
        let Ok(current) = fs::symlink_metadata(&self.path) else {
            return;
        };
        let Ok(current_rev) = FileRevision::from_path(&self.path, &current) else {
            return;
        };
        if current.is_file() && !is_link(&current) && current_rev == owned {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Ensure `parent` and every ancestor above it are real non-symlink directories,
/// returning `parent`'s metadata.
fn check_directory_ancestors(parent: &Path) -> Result<fs::Metadata, MovieSinkError> {
    let mut parent_meta = None;
    for ancestor in parent.ancestors() {
        if ancestor.parent().is_none() {
            break;
        }
        let meta = match fs::symlink_metadata(ancestor) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(MovieSinkError::Config(format!(
                    "output directory {} does not exist",
                    parent.display()
                )));
            }
            Err(e) => {
                return Err(MovieSinkError::Io(format!(
                    "inspect {}: {e}",
                    ancestor.display()
                )));
            }
        };
        if is_link(&meta) {
            return Err(MovieSinkError::Config(format!(
                "unsafe output directory {}: {} is a symbolic link or reparse point",
                parent.display(),
                ancestor.display()
            )));
        }
        if !meta.is_dir() {
            return Err(MovieSinkError::Config(format!(
                "unsafe output directory {}: {} is not a directory",
                parent.display(),
                ancestor.display()
            )));
        }
        if parent_meta.is_none() {
            parent_meta = Some(meta);
        }
    }
    if let Some(meta) = parent_meta {
        return Ok(meta);
    }
    let meta = fs::symlink_metadata(parent).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            MovieSinkError::Config(format!(
                "output directory {} does not exist",
                parent.display()
            ))
        } else {
            MovieSinkError::Io(format!("inspect {}: {e}", parent.display()))
        }
    })?;
    if is_link(&meta) || !meta.is_dir() {
        return Err(MovieSinkError::Config(format!(
            "unsafe output directory {}: not a real directory",
            parent.display()
        )));
    }
    Ok(meta)
}

/// Absolute output path whose parent is an existing real directory.
///
/// Refuses `..` components, a missing file name, a directory at the output
/// path, and a parent that is, or has an ancestor that is, a symbolic link
/// (or Windows reparse point), so staging files and the published movie can
/// only land in the directory the caller named. A symlink at the output path
/// itself is replaced by the final rename, never followed.
fn validate_output(output: &Path) -> Result<(PathBuf, DirectoryIdentity), MovieSinkError> {
    let unsafe_path = |detail: String| {
        MovieSinkError::Config(format!("unsafe output {}: {detail}", output.display()))
    };
    if output.as_os_str().is_empty() {
        return Err(unsafe_path("path is empty".into()));
    }
    if output.components().any(|c| c == Component::ParentDir) {
        return Err(unsafe_path("path contains a `..` component".into()));
    }
    if output.file_name().is_none() {
        return Err(unsafe_path("path has no file name".into()));
    }
    let abs = std::path::absolute(output)
        .map_err(|e| MovieSinkError::Io(format!("resolve output {}: {e}", output.display())))?;
    let parent = abs
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| unsafe_path("path has no parent directory".into()))?;
    let parent_meta = check_directory_ancestors(parent)?;
    let parent_identity = DirectoryIdentity::capture(parent, &parent_meta)?;
    match fs::symlink_metadata(&abs) {
        Ok(meta) if meta.is_dir() => Err(MovieSinkError::Config(format!(
            "output {} is a directory",
            output.display()
        ))),
        Ok(_) => Ok((abs, parent_identity)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok((abs, parent_identity)),
        Err(e) => Err(MovieSinkError::Io(format!(
            "inspect {}: {e}",
            abs.display()
        ))),
    }
}

#[cfg(windows)]
fn is_link(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Reserve a fresh hidden sibling `.<name>.<pid>-<n>.<role>.tmp` with `create_new`
/// and keep its read/write handle open to pin identity.
fn reserve(parent: &Path, name: &str, role: &str) -> Result<StagedFile, MovieSinkError> {
    for _ in 0..STAGING_ATTEMPTS {
        let n = NEXT_STAGING.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".{name}.{}-{n}.{role}{MOVIE_STAGING_SUFFIX}",
            std::process::id()
        ));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok(StagedFile { path, file }),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(MovieSinkError::Io(format!(
                    "reserve staging file {}: {e}",
                    path.display()
                )));
            }
        }
    }
    Err(MovieSinkError::Io("no free staging file name".into()))
}
