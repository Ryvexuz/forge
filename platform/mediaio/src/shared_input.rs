//! Reading a file for FFmpeg without holding it against the user.
//!
//! FFmpeg's own file access on Windows lets others read and write an open file
//! but not rename or delete it, so a decoder that stays open would keep people
//! from moving their own media. [`File`] shares all three.

use std::ffi::{CStr, c_int, c_void};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::ptr::{null, null_mut};

use crate::ffmpeg_native::{FfmpegNative, ffi};

const BUFFER: usize = 32 * 1024;
// libavformat/avio.h and libavutil/error.h.
const AVSEEK_SIZE: c_int = 0x1_0000;
const AVSEEK_FORCE: c_int = 0x2_0000;
const AVERROR_EIO: c_int = -5;

/// The I/O context FFmpeg reads through. It must outlive the format context.
pub(crate) struct SharedInput {
    ff: &'static FfmpegNative,
    io: *mut ffi::AVIOContext,
    // Boxed so that the callbacks' pointer stays valid when this value moves.
    _file: Box<File>,
}

impl SharedInput {
    /// Opens `path` and a demuxer reading from it. `name` is `path` as FFmpeg
    /// takes it, for guessing the format. The caller closes the demuxer with
    /// `avformat_close_input` before dropping the input.
    pub(crate) fn open(
        ff: &'static FfmpegNative,
        path: &Path,
        name: &CStr,
    ) -> Result<(Self, *mut ffi::AVFormatContext), String> {
        let mut file = Box::new(File::open(path).map_err(|e| format!("open failed: {e}"))?);
        // SAFETY: Allocates the I/O buffer the context takes over.
        let buffer = unsafe { (ff.api().av_mallocz)(BUFFER) }.cast::<u8>();
        if buffer.is_null() {
            return Err("av_mallocz returned null".into());
        }
        let opaque = (&raw mut *file).cast::<c_void>();
        // SAFETY: `buffer` has BUFFER bytes and `opaque` points into the box
        // that lives as long as the context.
        let io = unsafe {
            (ff.api().avio_alloc_context)(
                buffer,
                BUFFER as c_int,
                0,
                opaque,
                Some(read),
                None,
                Some(seek),
            )
        };
        if io.is_null() {
            // SAFETY: The context did not take the buffer over.
            unsafe { (ff.api().av_free)(buffer.cast()) };
            return Err("avio_alloc_context returned null".into());
        }
        let input = Self {
            ff,
            io,
            _file: file,
        };

        // SAFETY: Allocates an empty format context.
        let mut context = unsafe { (ff.api().avformat_alloc_context)() };
        if context.is_null() {
            return Err("avformat_alloc_context returned null".into());
        }
        // SAFETY: Sets `pb` of the new context before opening, then opens it.
        // A failed open frees the context and leaves `pb` to us.
        let rc = unsafe {
            ffi::write_at(context.cast::<u8>(), ffi::AVFORMATCTX_PB_OFFSET, io);
            (ff.api().avformat_open_input)(&mut context, name.as_ptr(), null(), null_mut())
        };
        if rc < 0 || context.is_null() {
            return Err(format!(
                "avformat_open_input failed ({rc}): {}",
                ff.strerror(rc)
            ));
        }
        Ok((input, context))
    }
}

impl Drop for SharedInput {
    fn drop(&mut self) {
        // SAFETY: `io` is ours. FFmpeg may have replaced its buffer, so the
        // current one is read from the context.
        unsafe {
            let buffer: *mut c_void =
                ffi::read_at(self.io.cast::<u8>(), ffi::AVIOCONTEXT_BUFFER_OFFSET);
            (self.ff.api().av_free)(buffer);
            (self.ff.api().avio_context_free)(&mut self.io);
        }
    }
}

unsafe extern "C" fn read(opaque: *mut c_void, buf: *mut u8, size: c_int) -> c_int {
    // SAFETY: `opaque` is the boxed file, `buf` has `size` writable bytes.
    let (file, buf) = unsafe {
        (
            &mut *opaque.cast::<File>(),
            std::slice::from_raw_parts_mut(buf, usize::try_from(size).unwrap_or(0)),
        )
    };
    loop {
        match file.read(buf) {
            Ok(0) => return ffi::AVERROR_EOF,
            Ok(n) => return n as c_int,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return AVERROR_EIO,
        }
    }
}

unsafe extern "C" fn seek(opaque: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY: `opaque` is the boxed file.
    let file = unsafe { &mut *opaque.cast::<File>() };
    if whence & AVSEEK_SIZE != 0 {
        return file.metadata().map_or(-1, |m| m.len() as i64);
    }
    let from = match whence & !AVSEEK_FORCE {
        0 => u64::try_from(offset).ok().map(SeekFrom::Start),
        1 => Some(SeekFrom::Current(offset)),
        2 => Some(SeekFrom::End(offset)),
        _ => None,
    };
    from.and_then(|from| file.seek(from).ok())
        .map_or(-1, |at| at as i64)
}

#[cfg(test)]
mod tests {
    use crate::container::{Demuxer, DemuxerOptions, OwnedPacket};
    use crate::limits::DecodeLimits;

    fn open(path: &std::path::Path, own_handle: bool) -> Demuxer {
        Demuxer::open_reading(
            path,
            &DecodeLimits::standard_4k(),
            DemuxerOptions::default(),
            own_handle,
        )
        .expect("open")
    }

    fn rest(demuxer: &mut Demuxer) -> Vec<OwnedPacket> {
        std::iter::from_fn(|| demuxer.next_packet().expect("packet")).collect()
    }

    /// Runs on every platform, so the handle Windows needs is tried everywhere.
    #[test]
    fn reads_and_seeks_like_ffmpeg_while_the_file_moves() {
        let root = std::env::temp_dir().join(format!("forge-shared-input-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let (path, moved) = (root.join("tone.wav"), root.join("moved.wav"));
        let samples: Vec<i16> = (0..96_000).map(|n| (n % 3_000) as i16).collect();
        std::fs::write(
            &path,
            crate::encode_pcm16_stereo_wav_bytes(48_000, &samples),
        )
        .unwrap();

        let expected = rest(&mut open(&path, false));
        assert!(expected.len() > 1);
        let mut demuxer = open(&path, true);
        std::fs::rename(&path, &moved).unwrap();
        assert_eq!(rest(&mut demuxer), expected);
        demuxer.seek_to_timestamp_us(0).unwrap();
        assert_eq!(rest(&mut demuxer), expected);
        drop(demuxer);
        std::fs::remove_dir_all(root).unwrap();
    }
}
