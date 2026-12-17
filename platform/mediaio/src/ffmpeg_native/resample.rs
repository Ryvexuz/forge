//! One bounded offline stereo conversion using the staged libswresample.
//! Only opaque pointers cross the ABI. Packed PCM uses one plane per buffer.

use super::{
    AudioBuffer, AudioSampleFormat, FfmpegError, FfmpegNative, c_char, c_int, c_void, ffi, null,
    null_mut,
};

type Context = *mut c_void;
type Free = unsafe extern "C" fn(*mut Context);
type Opt = unsafe extern "C" fn(Context, *const c_char, *const c_char, c_int) -> c_int;
type Convert =
    unsafe extern "C" fn(Context, *const *mut u8, c_int, *const *const u8, c_int) -> c_int;

struct Resampler(Context, Free);

impl Drop for Resampler {
    fn drop(&mut self) {
        // SAFETY: owned swr_alloc context, freed before the borrowed libraries.
        unsafe { (self.1)(&mut self.0) }
    }
}

struct SwrGuard<'a> {
    api: &'a super::FfmpegApi,
    ptr: *mut ffi::SwrContext,
}

impl Drop for SwrGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated by `swr_alloc_set_opts2`.
            unsafe {
                (self.api.swr_free)(&mut self.ptr);
            }
        }
    }
}

fn sample_format_to_av(fmt: AudioSampleFormat) -> Result<c_int, FfmpegError> {
    match fmt {
        AudioSampleFormat::U8 => Ok(ffi::AV_SAMPLE_FMT_U8),
        AudioSampleFormat::I16 => Ok(ffi::AV_SAMPLE_FMT_S16),
        AudioSampleFormat::I32 => Ok(ffi::AV_SAMPLE_FMT_S32),
        AudioSampleFormat::F32 => Ok(ffi::AV_SAMPLE_FMT_FLT),
        AudioSampleFormat::I24 => Err(FfmpegError::InvalidInput(
            "24-bit packed PCM is not directly supported by swresample; convert to I32/I16/F32 first".into(),
        )),
    }
}

impl FfmpegNative {
    /// Convert up to one minute of 48 kHz interleaved stereo PCM16 to 44.1 kHz.
    /// Reject clips shorter than one 160-frame polyphase period.
    pub fn stereo_48k_to_44100(&self, frames: &[[i16; 2]]) -> Result<Vec<[i16; 2]>, FfmpegError> {
        if !(160..=48_000 * 60).contains(&frames.len()) {
            return Err(FfmpegError::InvalidInput(
                "Expected 160 to 2880000 stereo frames".into(),
            ));
        }
        // SAFETY: signatures from libswresample/swresample.h and libavutil/opt.h.
        // The handles stay loaded through self, including during cleanup.
        let (alloc, free, set, init, convert) = unsafe {
            (
                self._swresample
                    .symbol::<unsafe extern "C" fn() -> Context>("swr_alloc")?,
                self._swresample.symbol::<Free>("swr_free")?,
                self._avutil.symbol::<Opt>("av_opt_set")?,
                self._swresample
                    .symbol::<unsafe extern "C" fn(Context) -> c_int>("swr_init")?,
                self._swresample.symbol::<Convert>("swr_convert")?,
            )
        };
        // SAFETY: allocation has no preconditions. swr_free accepts a null context.
        let ctx = Resampler(unsafe { alloc() }, free);
        if ctx.0.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "swr_alloc",
                code: -12,
                detail: "allocation failed".into(),
            });
        }
        for (key, value) in [
            (c"in_chlayout", c"stereo"),
            (c"out_chlayout", c"stereo"),
            (c"in_sample_fmt", c"s16"),
            (c"out_sample_fmt", c"s16"),
            (c"in_sample_rate", c"48000"),
            (c"out_sample_rate", c"44100"),
        ] {
            // SAFETY: live AVOptions object and static terminated strings.
            self.check_rc("av_opt_set", unsafe {
                set(ctx.0, key.as_ptr(), value.as_ptr(), 0)
            })?;
        }
        // SAFETY: all input and output properties have been checked.
        self.check_rc("swr_init", unsafe { init(ctx.0) })?;
        let expected = (frames.len() * 147).div_ceil(160);
        let mut output = vec![[0i16; 2]; expected + 1];
        let src = frames.as_ptr().cast::<u8>();
        let mut written = 0;
        let mut first = true;
        loop {
            let remaining = &mut output[written..];
            let dst = remaining.as_mut_ptr().cast::<u8>();
            let (input, count) = if first {
                (std::ptr::from_ref(&src), frames.len())
            } else {
                (null(), 0)
            };
            // SAFETY: packed stereo plane lengths are in frames and both fit
            // c_int. A null input flushes delay after the single input block.
            let n =
                unsafe { convert(ctx.0, &dst, remaining.len() as c_int, input, count as c_int) };
            self.check_rc("swr_convert", n)?;
            if !first && n == 0 {
                break;
            }
            first = false;
            written += n as usize;
            if written > expected {
                return Err(FfmpegError::InvalidInput("Extra resampled audio".into()));
            }
        }
        if written != expected {
            return Err(FfmpegError::InvalidInput(
                "Incomplete resampled audio".into(),
            ));
        }
        output.truncate(written);
        Ok(output)
    }

    /// Resamples and/or converts interleaved PCM audio (`U8`/`I16`/`I32`/`F32`) to the target
    /// sample rate, channel count, and packed sample format using staged `libswresample`.
    ///
    /// Useful for converting e.g. 22,050 Hz Studio audio to 48,000 Hz for Opus encoding.
    pub fn resample_audio_buffer(
        &self,
        src: &AudioBuffer,
        out_sample_rate: u32,
        out_channels: u16,
        out_format: AudioSampleFormat,
    ) -> Result<AudioBuffer, FfmpegError> {
        if src.sample_rate == 0 || src.channels == 0 || out_sample_rate == 0 || out_channels == 0 {
            return Err(FfmpegError::InvalidInput(
                "audio sample_rate and channels must be > 0".into(),
            ));
        }
        let in_frame_bytes = usize::from(src.channels) * src.format.bytes_per_sample();
        if in_frame_bytes == 0 || !src.data.len().is_multiple_of(in_frame_bytes) {
            return Err(FfmpegError::InvalidInput(
                "input AudioBuffer byte length is not a multiple of frame size".into(),
            ));
        }
        if src.data.is_empty() {
            return Ok(AudioBuffer {
                sample_rate: out_sample_rate,
                channels: out_channels,
                format: out_format,
                data: Vec::new(),
            });
        }
        if src.sample_rate == out_sample_rate
            && src.channels == out_channels
            && src.format == out_format
        {
            return Ok(src.clone());
        }

        let in_av_fmt = sample_format_to_av(src.format)?;
        let out_av_fmt = sample_format_to_av(out_format)?;
        let in_rate_i32 = i32::try_from(src.sample_rate)
            .map_err(|_| FfmpegError::InvalidInput("input sample_rate exceeds i32::MAX".into()))?;
        let out_rate_i32 = i32::try_from(out_sample_rate)
            .map_err(|_| FfmpegError::InvalidInput("output sample_rate exceeds i32::MAX".into()))?;
        let in_frames = src.data.len() / in_frame_bytes;
        let in_frames_i32 = i32::try_from(in_frames)
            .map_err(|_| FfmpegError::InvalidInput("input frame count exceeds i32::MAX".into()))?;

        let mut in_layout = ffi::AVChannelLayout::zeroed();
        let mut out_layout = ffi::AVChannelLayout::zeroed();
        // SAFETY: Initializes default layouts for valid positive channel counts.
        unsafe {
            (self.api.av_channel_layout_default)(&mut in_layout, c_int::from(src.channels));
            (self.api.av_channel_layout_default)(&mut out_layout, c_int::from(out_channels));
        }

        let mut swr_ptr: *mut ffi::SwrContext = null_mut();
        // SAFETY: Configures SwrContext with initialized channel layouts and valid sample formats/rates.
        let alloc_rc = unsafe {
            (self.api.swr_alloc_set_opts2)(
                &mut swr_ptr,
                &out_layout,
                out_av_fmt,
                out_rate_i32,
                &in_layout,
                in_av_fmt,
                in_rate_i32,
                0,
                null_mut(),
            )
        };
        // SAFETY: Always uninit stack layouts after `swr_alloc_set_opts2` copied them.
        unsafe {
            (self.api.av_channel_layout_uninit)(&mut in_layout);
            (self.api.av_channel_layout_uninit)(&mut out_layout);
        }
        self.check_rc("swr_alloc_set_opts2", alloc_rc)?;
        let swr = SwrGuard {
            api: &self.api,
            ptr: swr_ptr,
        };

        // SAFETY: `swr.ptr` is configured and non-null.
        self.check_rc("swr_init", unsafe { (self.api.swr_init)(swr.ptr) })?;

        // SAFETY: Queries upper-bound output sample count for `in_frames_i32`.
        let upper = unsafe { (self.api.swr_get_out_samples)(swr.ptr, in_frames_i32) };
        self.check_rc("swr_get_out_samples", upper)?;
        let out_frame_bytes = usize::from(out_channels) * out_format.bytes_per_sample();
        let cap_frames = (upper as usize).saturating_add(64);
        let mut out_data = vec![0_u8; cap_frames.saturating_mul(out_frame_bytes)];

        let src_ptr = src.data.as_ptr();
        let mut written_frames = 0_usize;
        let mut first = true;
        loop {
            let avail_frames = (out_data.len() / out_frame_bytes).saturating_sub(written_frames);
            if avail_frames == 0 {
                let extra = 1024_usize.saturating_mul(out_frame_bytes);
                out_data.resize(out_data.len().saturating_add(extra), 0);
            }
            let remaining_frames = (out_data.len() / out_frame_bytes) - written_frames;
            let dst_ptr = out_data[written_frames * out_frame_bytes..].as_mut_ptr();
            let (in_arg, in_cnt) = if first {
                (std::ptr::from_ref(&src_ptr), in_frames_i32)
            } else {
                (null(), 0)
            };
            // SAFETY: `dst_ptr` points to `remaining_frames * out_frame_bytes` writable bytes;
            // `src_ptr` points to `in_frames_i32 * in_frame_bytes` readable bytes on the first call.
            let n = unsafe {
                (self.api.swr_convert)(
                    swr.ptr,
                    &dst_ptr,
                    remaining_frames.min(i32::MAX as usize) as c_int,
                    in_arg,
                    in_cnt,
                )
            };
            self.check_rc("swr_convert", n)?;
            if !first && n == 0 {
                break;
            }
            first = false;
            written_frames += n as usize;
        }
        out_data.truncate(written_frames * out_frame_bytes);
        Ok(AudioBuffer {
            sample_rate: out_sample_rate,
            channels: out_channels,
            format: out_format,
            data: out_data,
        })
    }
}

/// Bytes in one packed PCM16 stereo frame.
const PCM16_STEREO_FRAME: usize = 4;

/// One persistent libswresample context converting packed PCM16 stereo between two rates.
///
/// Filter history and phase survive between [`Self::convert`] calls, so a stream fed in
/// chunks produces the same samples as one uninterrupted conversion. The context borrows the
/// loaded libraries and is freed before they can be unloaded.
pub(crate) struct Pcm16StereoContext<'a> {
    native: &'a FfmpegNative,
    swr: SwrGuard<'a>,
}

impl FfmpegNative {
    /// Opens an initialized PCM16 stereo context. Rates must already be validated as positive.
    pub(crate) fn open_pcm16_stereo_context(
        &self,
        in_rate: c_int,
        out_rate: c_int,
    ) -> Result<Pcm16StereoContext<'_>, FfmpegError> {
        let mut layout = ffi::AVChannelLayout::zeroed();
        // SAFETY: initializes the default layout for two channels.
        unsafe { (self.api.av_channel_layout_default)(&mut layout, 2) };
        let mut ptr: *mut ffi::SwrContext = null_mut();
        // SAFETY: `layout` is initialized; the sample formats and positive rates are valid.
        let rc = unsafe {
            (self.api.swr_alloc_set_opts2)(
                &mut ptr,
                &layout,
                ffi::AV_SAMPLE_FMT_S16,
                out_rate,
                &layout,
                ffi::AV_SAMPLE_FMT_S16,
                in_rate,
                0,
                null_mut(),
            )
        };
        // SAFETY: `swr_alloc_set_opts2` copied the layout; release the stack copy.
        unsafe { (self.api.av_channel_layout_uninit)(&mut layout) };
        let swr = SwrGuard {
            api: &self.api,
            ptr,
        };
        self.check_rc("swr_alloc_set_opts2", rc)?;
        if swr.ptr.is_null() {
            return Err(FfmpegError::FfmpegCall {
                op: "swr_alloc_set_opts2",
                code: -12,
                detail: "allocation failed".into(),
            });
        }
        // SAFETY: `swr.ptr` is a configured, non-null context.
        self.check_rc("swr_init", unsafe { (self.api.swr_init)(swr.ptr) })?;
        Ok(Pcm16StereoContext { native: self, swr })
    }
}

impl Pcm16StereoContext<'_> {
    /// Upper bound on the frames the next conversion of `in_frames` input frames can return,
    /// including delayed samples (`in_frames == 0` bounds the drain).
    pub(crate) fn output_bound(&self, in_frames: c_int) -> Result<usize, FfmpegError> {
        // SAFETY: live initialized context; the query does not change its state.
        let n = unsafe { (self.native.api.swr_get_out_samples)(self.swr.ptr, in_frames) };
        self.native.check_rc("swr_get_out_samples", n)?;
        Ok(n as usize)
    }

    /// Converts whole packed frames, or drains delayed samples when `input` is `None`, into
    /// `out`. Both buffers must hold whole frames whose packed byte counts fit `c_int`, because
    /// `libswresample` computes packed copy sizes in signed `int` bytes. Returns frames written.
    pub(crate) fn convert(
        &mut self,
        input: Option<&[u8]>,
        out: &mut [u8],
    ) -> Result<usize, FfmpegError> {
        let frames = |bytes: usize, what: &str| {
            c_int::try_from(bytes)
                .map(|b| b / PCM16_STEREO_FRAME as c_int)
                .map_err(|_| {
                    FfmpegError::InvalidInput(format!("{what} of {bytes} bytes exceeds i32"))
                })
        };
        let out_frames = frames(out.len(), "output")?;
        let dst = out.as_mut_ptr();
        let (src, in_frames) = match input {
            Some(data) => (data.as_ptr(), frames(data.len(), "input")?),
            None => (null(), 0),
        };
        let src_planes = if input.is_some() {
            std::ptr::from_ref(&src)
        } else {
            null()
        };
        // SAFETY: packed stereo uses one plane; `dst` holds `out_frames` frames and `src` holds
        // `in_frames` frames. A null input plane flushes the delayed samples.
        let n = unsafe {
            (self.native.api.swr_convert)(self.swr.ptr, &dst, out_frames, src_planes, in_frames)
        };
        self.native.check_rc("swr_convert", n)?;
        Ok(n as usize)
    }
}
