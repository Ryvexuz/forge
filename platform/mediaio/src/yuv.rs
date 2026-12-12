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
    out_row_base: usize,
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
        let out_y = py - out_row_base;
        let (dst0, dst1) = out[out_y * row_bytes..(out_y + 2) * row_bytes].split_at_mut(row_bytes);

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
        let out_y = py - out_row_base;
        let dst_row = &mut out[out_y * row_bytes..(out_y + 1) * row_bytes];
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

fn checked_rgba_len(w: usize, h: usize) -> Option<usize> {
    w.checked_mul(h).and_then(|px| px.checked_mul(4))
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
    let Some(out_len) = checked_rgba_len(w, h) else {
        return Err(YuvError::InvalidFrameLayout {
            width: frame.width,
            height: frame.height,
        });
    };
    let mut out = vec![0_u8; out_len];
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
    let expected_cw = frame.width.div_ceil(2) as usize;
    let Some(needed) = checked_rgba_len(w, h) else {
        return Err(YuvError::InvalidFrameLayout {
            width: frame.width,
            height: frame.height,
        });
    };
    if !frame.is_valid_layout()
        || frame.width as usize != w
        || frame.height as usize != h
        || cw != expected_cw
        || out.len() < needed
    {
        return Err(YuvError::InvalidFrameLayout {
            width: frame.width,
            height: frame.height,
        });
    }
    convert_rows(&frame.y, &frame.u, &frame.v, out, 0, w, cw, 0..h);
    Ok(())
}

#[derive(Clone, Copy)]
struct SendConstPtr(*const u8);
// SAFETY: Shared read-only Y/U/V backing memory outlives worker execution (`remaining == 0` barrier).
unsafe impl Send for SendConstPtr {}

#[derive(Clone, Copy)]
struct SendMutPtr(*mut u8);
// SAFETY: Each `WorkerOutSlice` owns a distinct slice split via `split_at_mut` before dispatch.
unsafe impl Send for SendMutPtr {}

#[derive(Clone, Copy)]
struct WorkerOutSlice {
    out_ptr: SendMutPtr,
    out_len: usize,
    row_start: usize,
    row_end: usize,
}

#[derive(Clone, Copy)]
struct SharedJobMeta {
    y_ptr: SendConstPtr,
    y_len: usize,
    u_ptr: SendConstPtr,
    u_len: usize,
    v_ptr: SendConstPtr,
    v_len: usize,
    w: usize,
    cw: usize,
}

struct PoolState {
    epoch: u64,
    shutdown: bool,
    remaining: usize,
    meta: Option<SharedJobMeta>,
    worker_slices: Vec<WorkerOutSlice>,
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
                meta: None,
                worker_slices: Vec::with_capacity(workers),
            }),
            Condvar::new(),
        ));
        let mut handles = Vec::with_capacity(workers);
        for tid in 0..workers {
            let st = Arc::clone(&shared);
            handles.push(std::thread::spawn(move || {
                let mut seen_epoch = 0_u64;
                loop {
                    let work = {
                        let (lock, cv) = &*st;
                        let mut guard = lock.lock().expect("yuv pool mutex poisoned");
                        while !guard.shutdown && guard.epoch == seen_epoch {
                            guard = cv.wait(guard).expect("yuv pool wait failed");
                        }
                        if guard.shutdown {
                            return;
                        }
                        seen_epoch = guard.epoch;
                        guard.meta.map(|m| (m, guard.worker_slices[tid]))
                    };

                    if let Some((j, ws)) = work
                        && ws.row_start < ws.row_end
                    {
                        // SAFETY: `j.y_ptr` stays valid for `j.y_len` bytes while `convert_into` waits on `remaining == 0`.
                        let y = unsafe { std::slice::from_raw_parts(j.y_ptr.0, j.y_len) };
                        // SAFETY: `j.u_ptr` stays valid for `j.u_len` bytes while `convert_into` waits on `remaining == 0`.
                        let u = unsafe { std::slice::from_raw_parts(j.u_ptr.0, j.u_len) };
                        // SAFETY: `j.v_ptr` stays valid for `j.v_len` bytes while `convert_into` waits on `remaining == 0`.
                        let v = unsafe { std::slice::from_raw_parts(j.v_ptr.0, j.v_len) };
                        // SAFETY: Each worker receives a disjoint `out` row slice via `split_at_mut` until `remaining == 0`.
                        let out = unsafe { std::slice::from_raw_parts_mut(ws.out_ptr.0, ws.out_len) };
                        convert_rows(y, u, v, out, ws.row_start, j.w, j.cw, ws.row_start..ws.row_end);
                    }

                    let (lock, cv) = &*st;
                    let mut guard = lock.lock().expect("yuv pool mutex poisoned");
                    guard.remaining = guard.remaining.saturating_sub(1);
                    if guard.remaining == 0 {
                        guard.meta = None;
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
        let Some(needed) = checked_rgba_len(w, h) else {
            return Err(YuvError::InvalidFrameLayout {
                width: frame.width,
                height: frame.height,
            });
        };
        if !frame.is_valid_layout() || out.len() < needed {
            return Err(YuvError::InvalidFrameLayout {
                width: frame.width,
                height: frame.height,
            });
        }
        if h < 256 || self.workers <= 1 {
            convert_rows(&frame.y, &frame.u, &frame.v, out, 0, w, cw, 0..h);
            return Ok(());
        }

        let row_bytes = w * 4;
        let pairs_total = h.div_ceil(2);
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().expect("yuv pool mutex poisoned");
        guard.worker_slices.clear();

        let mut rest = &mut out[..needed];
        let mut cursor_row = 0_usize;
        for tid in 0..self.workers {
            let start_pair = (pairs_total * tid) / self.workers;
            let end_pair = (pairs_total * (tid + 1)) / self.workers;
            let row_start = (start_pair * 2).min(h);
            let row_end = (end_pair * 2).min(h);
            debug_assert_eq!(row_start, cursor_row);
            let chunk_rows = row_end - row_start;
            let (head, tail) = rest.split_at_mut(chunk_rows * row_bytes);
            rest = tail;
            cursor_row = row_end;
            guard.worker_slices.push(WorkerOutSlice {
                out_ptr: SendMutPtr(head.as_mut_ptr()),
                out_len: head.len(),
                row_start,
                row_end,
            });
        }

        guard.meta = Some(SharedJobMeta {
            y_ptr: SendConstPtr(frame.y.as_ptr()),
            y_len: frame.y.len(),
            u_ptr: SendConstPtr(frame.u.as_ptr()),
            u_len: frame.u.len(),
            v_ptr: SendConstPtr(frame.v.as_ptr()),
            v_len: frame.v.len(),
            w,
            cw,
        });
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
