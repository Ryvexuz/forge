//! Plain interleaved audio buffer types.

/// Supported WAV/PCM sample formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSampleFormat {
    U8,
    I16,
    I24,
    I32,
    F32,
}

impl AudioSampleFormat {
    #[must_use]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
        }
    }

    #[must_use]
    pub const fn bits_per_sample(self) -> u16 {
        (self.bytes_per_sample() * 8) as u16
    }
}

/// Interleaved sample storage (`data` uses little-endian packed representation matching `format`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: AudioSampleFormat,
    /// Little-endian raw sample bytes (`frame_count * channels * format.bytes_per_sample()`).
    pub data: Vec<u8>,
}

impl AudioBuffer {
    #[must_use]
    pub fn frame_count(&self) -> usize {
        let step = (self.channels as usize) * self.format.bytes_per_sample();
        self.data.len().checked_div(step).unwrap_or(0)
    }
}

/// Bytes in one interleaved PCM16 stereo frame.
const PCM16_STEREO_FRAME: usize = 4;

/// Largest frame count whose packed PCM16 stereo byte count fits `i32`.
///
/// `libswresample` sizes packed copies (such as its equal-rate path) in signed `int` bytes, so a
/// longer chunk overflows there and silently converts to garbage. [`Pcm16StereoResampler`]
/// rejects any input chunk or native output bound above this before allocating or converting.
pub const PCM16_STEREO_MAX_CHUNK_FRAMES: usize = i32::MAX as usize / PCM16_STEREO_FRAME;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamState {
    Open,
    Finished,
    Failed,
}

/// Streaming sample-rate converter for interleaved PCM16 stereo [`AudioBuffer`] chunks.
///
/// One native `libswresample` context lives for the whole take, so filter history and phase
/// carry over between [`push`](Self::push) calls. Any partition of the input followed by one
/// [`finish`](Self::finish) yields exactly the samples of one uninterrupted conversion and drain.
/// Every call takes a caller output budget in frames and is rejected, without touching the
/// stream, when the native upper bound for that call exceeds it.
///
/// The converter borrows the loaded SDK, so the libraries stay loaded while it exists. The
/// chunks it returns match the output rate, two channels and [`AudioSampleFormat::I16`], so
/// they can be passed directly to [`crate::pipeline::MediaStreamWriter::write_audio`].
pub struct Pcm16StereoResampler<'a> {
    ctx: crate::ffmpeg_native::Pcm16StereoContext<'a>,
    input_rate: u32,
    output_rate: u32,
    state: StreamState,
}

impl std::fmt::Debug for Pcm16StereoResampler<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pcm16StereoResampler")
            .field("input_rate", &self.input_rate)
            .field("output_rate", &self.output_rate)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl<'a> Pcm16StereoResampler<'a> {
    /// Opens a converter from `input_rate` to `output_rate` Hz on the loaded SDK.
    ///
    /// Both rates must be positive and fit `i32`.
    pub fn new(
        native: &'a crate::ffmpeg_native::FfmpegNative,
        input_rate: u32,
        output_rate: u32,
    ) -> Result<Self, crate::ffmpeg_native::FfmpegError> {
        let rate = |r: u32, what: &str| {
            i32::try_from(r)
                .ok()
                .filter(|&r| r > 0)
                .ok_or_else(|| invalid(format!("{what} sample rate {r} must be in 1..=i32::MAX")))
        };
        let (in_rate, out_rate) = (rate(input_rate, "input")?, rate(output_rate, "output")?);
        Ok(Self {
            ctx: native.open_pcm16_stereo_context(in_rate, out_rate)?,
            input_rate,
            output_rate,
            state: StreamState::Open,
        })
    }

    #[must_use]
    pub const fn input_rate(&self) -> u32 {
        self.input_rate
    }

    #[must_use]
    pub const fn output_rate(&self) -> u32 {
        self.output_rate
    }

    /// Whether [`finish`](Self::finish) has drained the stream.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.state == StreamState::Finished
    }

    /// Native upper bound on the frames the next [`push`](Self::push) of `input_frames` frames
    /// can return (`0` bounds [`finish`](Self::finish)). Depends on the buffered history.
    ///
    /// Fails when `input_frames` or the bound exceeds [`PCM16_STEREO_MAX_CHUNK_FRAMES`].
    pub fn output_bound(
        &self,
        input_frames: usize,
    ) -> Result<usize, crate::ffmpeg_native::FfmpegError> {
        self.ensure_open()?;
        let n = i32::try_from(input_frames)
            .ok()
            .filter(|_| input_frames <= PCM16_STEREO_MAX_CHUNK_FRAMES)
            .ok_or_else(|| {
                invalid(format!(
                    "{input_frames} input frames exceed the packed byte limit of \
                     {PCM16_STEREO_MAX_CHUNK_FRAMES} frames; split the chunk"
                ))
            })?;
        let bound = self.ctx.output_bound(n)?;
        if bound > PCM16_STEREO_MAX_CHUNK_FRAMES {
            return Err(invalid(format!(
                "up to {bound} output frames exceed the packed byte limit of \
                 {PCM16_STEREO_MAX_CHUNK_FRAMES} frames; split the chunk"
            )));
        }
        Ok(bound)
    }

    /// Converts one chunk and returns every output frame available so far.
    ///
    /// `input` must be interleaved PCM16 stereo at the input rate with whole frames. An empty
    /// chunk is a no-op. The call fails before conversion when the native bound for this chunk
    /// exceeds `max_output_frames`; the stream is then unchanged and can be fed again.
    pub fn push(
        &mut self,
        input: &AudioBuffer,
        max_output_frames: usize,
    ) -> Result<AudioBuffer, crate::ffmpeg_native::FfmpegError> {
        self.ensure_open()?;
        if input.sample_rate != self.input_rate
            || input.channels != 2
            || input.format != AudioSampleFormat::I16
        {
            return Err(invalid(format!(
                "chunk is {} Hz/{} ch/{:?}; the stream expects {} Hz/2 ch/I16",
                input.sample_rate, input.channels, input.format, self.input_rate
            )));
        }
        if !input.data.len().is_multiple_of(PCM16_STEREO_FRAME) {
            return Err(invalid(format!(
                "chunk of {} bytes is not a whole number of PCM16 stereo frames",
                input.data.len()
            )));
        }
        if input.data.is_empty() {
            return Ok(self.output(Vec::new()));
        }
        let bound = self.output_bound(input.data.len() / PCM16_STEREO_FRAME)?;
        let mut out = self.budgeted(bound, max_output_frames)?;
        let n = self.run(Some(&input.data), &mut out)?;
        out.truncate(n * PCM16_STEREO_FRAME);
        Ok(self.output(out))
    }

    /// Drains the delayed samples once and closes the stream.
    ///
    /// Fails before draining when the native drain bound exceeds `max_output_frames`, leaving
    /// the stream open. Later [`push`](Self::push) or `finish` calls are rejected.
    pub fn finish(
        &mut self,
        max_output_frames: usize,
    ) -> Result<AudioBuffer, crate::ffmpeg_native::FfmpegError> {
        let bound = self.output_bound(0)?;
        // One spare frame exposes a drain that would exceed the reported bound.
        let mut out = self.budgeted(bound, max_output_frames)?;
        out.resize(out.len() + PCM16_STEREO_FRAME, 0);
        let mut written = 0;
        loop {
            let n = self.run(None, &mut out[written * PCM16_STEREO_FRAME..])?;
            if n == 0 {
                break;
            }
            written += n;
            if written > bound {
                self.state = StreamState::Failed;
                return Err(invalid(format!(
                    "drain produced more than its bound of {bound} frames"
                )));
            }
        }
        self.state = StreamState::Finished;
        out.truncate(written * PCM16_STEREO_FRAME);
        Ok(self.output(out))
    }

    fn ensure_open(&self) -> Result<(), crate::ffmpeg_native::FfmpegError> {
        match self.state {
            StreamState::Open => Ok(()),
            StreamState::Finished => Err(invalid("resampler stream already finished".into())),
            StreamState::Failed => Err(invalid("resampler stream failed in a native call".into())),
        }
    }

    /// Zeroed output storage for `bound` frames, checked against the caller budget.
    fn budgeted(
        &self,
        bound: usize,
        max_output_frames: usize,
    ) -> Result<Vec<u8>, crate::ffmpeg_native::FfmpegError> {
        if bound > max_output_frames {
            return Err(invalid(format!(
                "up to {bound} output frames exceed the budget of {max_output_frames}"
            )));
        }
        let bytes = bound
            .checked_mul(PCM16_STEREO_FRAME)
            .ok_or_else(|| invalid(format!("{bound} output frames overflow usize")))?;
        Ok(vec![0; bytes])
    }

    /// One native conversion; a native failure leaves the stream unusable.
    fn run(
        &mut self,
        input: Option<&[u8]>,
        out: &mut [u8],
    ) -> Result<usize, crate::ffmpeg_native::FfmpegError> {
        let res = self.ctx.convert(input, out);
        if res.is_err() {
            self.state = StreamState::Failed;
        }
        res
    }

    fn output(&self, data: Vec<u8>) -> AudioBuffer {
        AudioBuffer {
            sample_rate: self.output_rate,
            channels: 2,
            format: AudioSampleFormat::I16,
            data,
        }
    }
}

fn invalid(msg: String) -> crate::ffmpeg_native::FfmpegError {
    crate::ffmpeg_native::FfmpegError::InvalidInput(msg)
}
