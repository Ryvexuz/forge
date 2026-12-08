//! Standard-library-only BT.709 limited-range YUV 4:2:0 -> RGBA8 converter.
//!
//! Refuses BT.601 and full-range streams with `YuvError::UnsupportedColorimetry`
//! rather than guessing wrong coefficients.
//!
//! Integer fast path scales coefficients by 2^16 (`65536`) and rounds with `+ 32768`,
//! matching exact `f64` BT.709 within `<= 1` code value per channel.

use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use crate::video::VideoFrame;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvMatrix {
    Bt709,
    Bt601,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YuvRange {
    Limited,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YuvSpec {
    pub matrix: YuvMatrix,
    pub range: YuvRange,
}

impl YuvSpec {
    pub const BT709_LIMITED: Self = Self {
        matrix: YuvMatrix::Bt709,
        range: YuvRange::Limited,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YuvError {
    UnsupportedColorimetry(YuvSpec),
    InvalidFrameLayout { width: u32, height: u32 },
}

impl fmt::Display for YuvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedColorimetry(spec) => {
                write!(f, "YUV colorimetry {:?} is not supported (expected Bt709 Limited)", spec)
            }
            Self::InvalidFrameLayout { width, height } => {
                write!(f, "YUV invalid 4:2:0 plane lengths for {width}x{height}")
            }
        }
    }
}

impl std::error::Error for YuvError {}

#[inline]
const fn clamp_u8(v: i32) -> u8 {
    if v < 0 {
        0
    } else if v > 255 {
        255
    } else {
        v as u8
    }
}

/// Fast integer conversion for one BT.709 limited-range sample (`y, cb, cr` -> `[r, g, b, 255]`).
#[inline]
#[must_use]
pub const fn yuv_bt709_limited_pixel(y: u8, cb: u8, cr: u8) -> [u8; 4] {
    let c = (y as i32) - 16;
    let d = (cb as i32) - 128;
    let e = (cr as i32) - 128;

    let y_term = 76_309 * c + 32_768;
    let r = (y_term + 117_489 * e) >> 16;
    let g = (y_term - 13_975 * d - 34_925 * e) >> 16;
    let b = (y_term + 138_438 * d) >> 16;

    [clamp_u8(r), clamp_u8(g), clamp_u8(b), 255]
}

/// Converts RGBA8 back to limited-range BT.709 YCbCr (`(y, cb, cr)`), used for generated test streams.
#[inline]
#[must_use]
pub const fn rgb_to_yuv_bt709_limited(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let ri = r as i32;
    let gi = g as i32;
    let bi = b as i32;
    let y = ((11_966 * ri + 40_254 * gi + 4_064 * bi + 32_768) >> 16) + 16;
    let cb = ((-6_596 * ri - 22_189 * gi + 28_784 * bi + 32_768) >> 16) + 128;
    let cr = ((28_784 * ri - 26_145 * gi - 2_639 * bi + 32_768) >> 16) + 128;
    (clamp_u8(y), clamp_u8(cb), clamp_u8(cr))
}

#[inline]
fn convert_rows(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    out: &mut [u8],
    w: usize,
    cw: usize,
    rows: std::ops::Range<usize>,
) {
    let row_start = rows.start;
    let row_end = rows.end;
    let row_bytes = w * 4;
    let pairs = w / 2;
    let has_odd_col = !w.is_multiple_of(2);

    let mut py = row_start;
    while py + 1 < row_end {
        let cy = py / 2;
        let y0 = &y_plane[py * w..(py + 1) * w];
        let y1 = &y_plane[(py + 1) * w..(py + 2) * w];
        let ur = &u_plane[cy * cw..(cy + 1) * cw];
        let vr = &v_plane[cy * cw..(cy + 1) * cw];
        let (dst0, dst1) = out[py * row_bytes..(py + 2) * row_bytes].split_at_mut(row_bytes);

        // Compute chroma offsets once per 2x2 pixel quad (exact same arithmetic as yuv_bt709_limited_pixel).
        for px_pair in 0..pairs {
            let x = px_pair * 2;
            let d = (ur[px_pair] as i32) - 128;
            let e = (vr[px_pair] as i32) - 128;
            let r_bias = 117_489 * e + 32_768;
            let g_bias = -13_975 * d - 34_925 * e + 32_768;
            let b_bias = 138_438 * d + 32_768;

            let o = x * 4;
            let yt00 = 76_309 * ((y0[x] as i32) - 16);
            dst0[o] = clamp_u8((yt00 + r_bias) >> 16);
            dst0[o + 1] = clamp_u8((yt00 + g_bias) >> 16);
            dst0[o + 2] = clamp_u8((yt00 + b_bias) >> 16);
            dst0[o + 3] = 255;

            let yt01 = 76_309 * ((y0[x + 1] as i32) - 16);
            dst0[o + 4] = clamp_u8((yt01 + r_bias) >> 16);
            dst0[o + 5] = clamp_u8((yt01 + g_bias) >> 16);
            dst0[o + 6] = clamp_u8((yt01 + b_bias) >> 16);
            dst0[o + 7] = 255;

            let yt10 = 76_309 * ((y1[x] as i32) - 16);
            dst1[o] = clamp_u8((yt10 + r_bias) >> 16);
            dst1[o + 1] = clamp_u8((yt10 + g_bias) >> 16);
            dst1[o + 2] = clamp_u8((yt10 + b_bias) >> 16);
            dst1[o + 3] = 255;

            let yt11 = 76_309 * ((y1[x + 1] as i32) - 16);
            dst1[o + 4] = clamp_u8((yt11 + r_bias) >> 16);
            dst1[o + 5] = clamp_u8((yt11 + g_bias) >> 16);
            dst1[o + 6] = clamp_u8((yt11 + b_bias) >> 16);
            dst1[o + 7] = 255;
        }
        if has_odd_col {
            let x = w - 1;
            let cb = ur[x / 2];
            let cr = vr[x / 2];
            let o = x * 4;
            dst0[o..o + 4].copy_from_slice(&yuv_bt709_limited_pixel(y0[x], cb, cr));
            dst1[o..o + 4].copy_from_slice(&yuv_bt709_limited_pixel(y1[x], cb, cr));
        }
        py += 2;
    }

    if py < row_end {
        let cy = py / 2;
        let y_row = &y_plane[py * w..(py + 1) * w];
        let u_row = &u_plane[cy * cw..(cy + 1) * cw];
        let v_row = &v_plane[cy * cw..(cy + 1) * cw];
        let dst_row = &mut out[py * row_bytes..(py + 1) * row_bytes];
        for px_pair in 0..pairs {
            let x = px_pair * 2;
            let o = x * 4;
            let p0 = yuv_bt709_limited_pixel(y_row[x], u_row[px_pair], v_row[px_pair]);
            let p1 = yuv_bt709_limited_pixel(y_row[x + 1], u_row[px_pair], v_row[px_pair]);
            dst_row[o..o + 4].copy_from_slice(&p0);
            dst_row[o + 4..o + 8].copy_from_slice(&p1);
        }
        if has_odd_col {
            let x = w - 1;
            let o = x * 4;
            dst_row[o..o + 4].copy_from_slice(&yuv_bt709_limited_pixel(
                y_row[x],
                u_row[x / 2],
                v_row[x / 2],
            ));
        }
    }
}

/// Converts a `VideoFrame` (YUV 4:2:0) into tightly packed RGBA8.
pub fn yuv420_to_rgba8(frame: &VideoFrame, spec: YuvSpec) -> Result<Vec<u8>, YuvError> {
    if spec != YuvSpec::BT709_LIMITED {
        return Err(YuvError::UnsupportedColorimetry(spec));
    }
    if !frame.is_valid_layout() {
        return Err(YuvError::InvalidFrameLayout {
            width: frame.width,
            height: frame.height,
        });
    }
    let w = frame.width as usize;
    let h = frame.height as usize;
    let cw = frame.width.div_ceil(2) as usize;
    let mut out = vec![0_u8; w * h * 4];
    yuv420_to_rgba8_into(frame, spec, &mut out, w, h, cw)?;
    Ok(out)
}

/// Converts `frame` directly into caller-provided RGBA buffer (`len >= w * h * 4`).
pub fn yuv420_to_rgba8_into(
    frame: &VideoFrame,
    spec: YuvSpec,
    out: &mut [u8],
    w: usize,
    h: usize,
    cw: usize,
) -> Result<(), YuvError> {
    if spec != YuvSpec::BT709_LIMITED {
        return Err(YuvError::UnsupportedColorimetry(spec));
    }
    if !frame.is_valid_layout() || frame.width as usize != w || frame.height as usize != h || out.len() < w * h * 4 {
        return Err(YuvError::InvalidFrameLayout {
            width: frame.width,
            height: frame.height,
        });
    }
    convert_rows(&frame.y, &frame.u, &frame.v, out, w, cw, 0..h);
    Ok(())
}

#[derive(Clone, Copy)]
struct SharedJobPtrs {
    y_ptr: usize,
    y_len: usize,
    u_ptr: usize,
    u_len: usize,
    v_ptr: usize,
    v_len: usize,
    out_ptr: usize,
    out_len: usize,
    w: usize,
    h: usize,
    cw: usize,
    workers: usize,
}

struct PoolState {
    epoch: u64,
    shutdown: bool,
    remaining: usize,
    job: Option<SharedJobPtrs>,
}

/// Persistent worker pool converting YUV 4:2:0 frames into caller RGBA buffers with zero
/// per-frame thread creation or heap allocation.
pub struct YuvConverter {
    workers: usize,
    shared: Arc<(Mutex<PoolState>, Condvar)>,
    handles: Vec<JoinHandle<()>>,
}

impl Default for YuvConverter {
    fn default() -> Self {
        Self::new()
    }
}

impl YuvConverter {
    #[must_use]
    pub fn new() -> Self {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(4);
        let shared = Arc::new((
            Mutex::new(PoolState {
                epoch: 0,
                shutdown: false,
                remaining: 0,
                job: None,
            }),
            Condvar::new(),
        ));
        let mut handles = Vec::with_capacity(workers);
        for tid in 0..workers {
            let st = Arc::clone(&shared);
            handles.push(std::thread::spawn(move || {
                let mut seen_epoch = 0_u64;
                loop {
                    let job = {
                        let (lock, cv) = &*st;
                        let mut guard = lock.lock().expect("yuv pool mutex poisoned");
                        while !guard.shutdown && guard.epoch == seen_epoch {
                            guard = cv.wait(guard).expect("yuv pool wait failed");
                        }
                        if guard.shutdown {
                            return;
                        }
                        seen_epoch = guard.epoch;
                        guard.job
                    };

                    if let Some(j) = job {
                        // Align split boundaries to even rows so each band sits cleanly on a 2x2 chroma row pair.
                        let pairs_total = j.h.div_ceil(2);
                        let start_pair = (pairs_total * tid) / j.workers;
                        let end_pair = (pairs_total * (tid + 1)) / j.workers;
                        let row_start = (start_pair * 2).min(j.h);
                        let row_end = (end_pair * 2).min(j.h);
                        if row_start < row_end {
                            // SAFETY: Caller waits in `convert_into` on `remaining == 0` before releasing
                            // `y`/`u`/`v`/`out` borrows; each worker mutates only disjoint rows `[row_start..row_end)`
                            // of `out` (`w * 4` bytes per row, so worker ranges never overlap).
                            let y = unsafe { std::slice::from_raw_parts(j.y_ptr as *const u8, j.y_len) };
                            let u = unsafe { std::slice::from_raw_parts(j.u_ptr as *const u8, j.u_len) };
                            let v = unsafe { std::slice::from_raw_parts(j.v_ptr as *const u8, j.v_len) };
                            let out = unsafe { std::slice::from_raw_parts_mut(j.out_ptr as *mut u8, j.out_len) };
                            convert_rows(y, u, v, out, j.w, j.cw, row_start..row_end);
                        }
                    }

                    let (lock, cv) = &*st;
                    let mut guard = lock.lock().expect("yuv pool mutex poisoned");
                    guard.remaining = guard.remaining.saturating_sub(1);
                    if guard.remaining == 0 {
                        guard.job = None;
                        cv.notify_all();
                    }
                }
            }));
        }
        Self {
            workers,
            shared,
            handles,
        }
    }

    pub fn convert_into(&self, frame: &VideoFrame, spec: YuvSpec, out: &mut [u8]) -> Result<(), YuvError> {
        if spec != YuvSpec::BT709_LIMITED {
            return Err(YuvError::UnsupportedColorimetry(spec));
        }
        let w = frame.width as usize;
        let h = frame.height as usize;
        let cw = frame.width.div_ceil(2) as usize;
        if !frame.is_valid_layout() || out.len() < w * h * 4 {
            return Err(YuvError::InvalidFrameLayout {
                width: frame.width,
                height: frame.height,
            });
        }
        if h < 256 || self.workers <= 1 {
            convert_rows(&frame.y, &frame.u, &frame.v, out, w, cw, 0..h);
            return Ok(());
        }

        let job = SharedJobPtrs {
            y_ptr: frame.y.as_ptr() as usize,
            y_len: frame.y.len(),
            u_ptr: frame.u.as_ptr() as usize,
            u_len: frame.u.len(),
            v_ptr: frame.v.as_ptr() as usize,
            v_len: frame.v.len(),
            out_ptr: out.as_mut_ptr() as usize,
            out_len: out.len(),
            w,
            h,
            cw,
            workers: self.workers,
        };

        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().expect("yuv pool mutex poisoned");
        guard.job = Some(job);
        guard.remaining = self.workers;
        guard.epoch += 1;
        cv.notify_all();
        while guard.remaining > 0 {
            guard = cv.wait(guard).expect("yuv pool barrier wait failed");
        }
        Ok(())
    }
}

impl Drop for YuvConverter {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut guard = lock.lock().expect("yuv pool mutex poisoned");
            guard.shutdown = true;
            cv.notify_all();
        }
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}
