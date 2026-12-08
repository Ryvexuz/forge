//! Microsecond clocks (`FakeClock`, Win32 `QpcClock`) and `LatencyRecorder`.

use std::sync::atomic::{AtomicU64, Ordering};

pub trait Clock {
    fn now_us(&self) -> u64;
}

pub struct FakeClock {
    us: AtomicU64,
}

impl FakeClock {
    pub fn new(initial_us: u64) -> Self {
        Self {
            us: AtomicU64::new(initial_us),
        }
    }

    pub fn advance(&self, delta_us: u64) {
        self.us.fetch_add(delta_us, Ordering::Relaxed);
    }
}

impl Clock for FakeClock {
    fn now_us(&self) -> u64 {
        self.us.load(Ordering::Relaxed)
    }
}

#[cfg(windows)]
mod qpc {
    #[link(name = "kernel32")]
    extern "system" {
        fn QueryPerformanceFrequency(lpFrequency: *mut i64) -> i32;
        fn QueryPerformanceCounter(lpPerformanceCount: *mut i64) -> i32;
    }

    pub fn qpc_freq() -> i64 {
        let mut f = 0_i64;
        unsafe {
            QueryPerformanceFrequency(&mut f);
        }
        f.max(1)
    }

    pub fn qpc_now() -> i64 {
        let mut c = 0_i64;
        unsafe {
            QueryPerformanceCounter(&mut c);
        }
        c
    }
}

pub struct QpcClock {
    origin_ticks: i64,
    freq_hz: i64,
}

impl Default for QpcClock {
    fn default() -> Self {
        Self::new()
    }
}

impl QpcClock {
    #[cfg(windows)]
    pub fn new() -> Self {
        Self {
            origin_ticks: qpc::qpc_now(),
            freq_hz: qpc::qpc_freq(),
        }
    }

    #[cfg(not(windows))]
    pub fn new() -> Self {
        Self {
            origin_ticks: 0,
            freq_hz: 1_000_000,
        }
    }
}

impl Clock for QpcClock {
    #[cfg(windows)]
    fn now_us(&self) -> u64 {
        let delta = (qpc::qpc_now() - self.origin_ticks).max(0) as u128;
        ((delta * 1_000_000) / (self.freq_hz as u128)) as u64
    }

    #[cfg(not(windows))]
    fn now_us(&self) -> u64 {
        let _ = (self.origin_ticks, self.freq_hz);
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatencySummary {
    pub count: usize,
    pub p50_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

#[derive(Default)]
pub struct LatencyRecorder {
    samples_us: Vec<u64>,
}

impl LatencyRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, t0_us: u64, t1_us: u64) {
        self.samples_us.push(t1_us.saturating_sub(t0_us));
    }

    pub fn samples(&self) -> &[u64] {
        &self.samples_us
    }

    pub fn summary(&self) -> Option<LatencySummary> {
        if self.samples_us.is_empty() {
            return None;
        }
        let mut sorted = self.samples_us.clone();
        sorted.sort_unstable();
        let n = sorted.len();
        let idx_p50 = (n - 1) * 50 / 100;
        let idx_p99 = (n - 1) * 99 / 100;
        Some(LatencySummary {
            count: n,
            p50_us: sorted[idx_p50],
            p99_us: sorted[idx_p99],
            max_us: sorted[n - 1],
        })
    }
}
