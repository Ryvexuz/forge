//! One bounded offline stereo conversion using the staged libswresample.
//! Only opaque pointers cross the ABI. Packed PCM uses one plane per buffer.

use super::{FfmpegError, FfmpegNative, c_char, c_int, c_void, null};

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
}
