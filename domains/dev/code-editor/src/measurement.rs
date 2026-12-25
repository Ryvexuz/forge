use crate::error::EditorError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub open_ms: u64,
    pub edit_p99_us: u64,
    pub input_present_p99_us: u64,
    pub max_stall_ms: u64,
    pub peak_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementSample {
    pub label: String,
    pub open_ms: u64,
    pub warmup_edits_us: Vec<u64>,
    pub edit_samples_us: Vec<u64>,
    pub max_stall_us: u64,
    pub peak_bytes: u64,
    pub frame_ack_us: Option<Vec<u64>>,
    pub require_frame_ack: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgment {
    pub label: String,
    pub count: usize,
    pub p99_rank_1_based: usize,
    pub p99_us: u64,
    pub max_stall_us: u64,
    pub open_ms: u64,
    pub peak_bytes: u64,
}

/// Nearest-rank 99th percentile on sorted samples:
/// `rank = ceil(0.99 * n) = (99 * n + 99) / 100` (1-based).
pub fn nearest_rank_p99(samples: &[u64]) -> Result<(u64, usize), EditorError> {
    if samples.is_empty() {
        return Err(EditorError::BudgetExceeded(
            "cannot compute p99 on empty sample stream".to_string(),
        ));
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let n = sorted.len() as u128;
    let rank_1_based = (99u128 * n).div_ceil(100u128) as usize;
    Ok((sorted[rank_1_based - 1], rank_1_based))
}

pub fn judge(sample: &MeasurementSample, budget: &Budget) -> Result<Judgment, EditorError> {
    if sample.edit_samples_us.is_empty() {
        return Err(EditorError::BudgetExceeded(format!(
            "{}: empty edit_samples_us",
            sample.label
        )));
    }

    let max_stall_budget_us = budget.max_stall_ms.checked_mul(1000).ok_or_else(|| {
        EditorError::BudgetExceeded(format!(
            "{}: max_stall_ms {} overflows microsecond conversion",
            sample.label, budget.max_stall_ms
        ))
    })?;

    if sample.open_ms > budget.open_ms {
        return Err(EditorError::BudgetExceeded(format!(
            "{}: open_ms {} > budget {}",
            sample.label, sample.open_ms, budget.open_ms
        )));
    }

    let (p99_us, rank) = nearest_rank_p99(&sample.edit_samples_us)?;
    if p99_us > budget.edit_p99_us {
        return Err(EditorError::BudgetExceeded(format!(
            "{}: edit p99 {} us > budget {} us",
            sample.label, p99_us, budget.edit_p99_us
        )));
    }

    let max_edit_us = sample.edit_samples_us.iter().copied().max().unwrap_or(0);
    let effective_max_stall_us = sample.max_stall_us.max(max_edit_us);
    if effective_max_stall_us > max_stall_budget_us {
        return Err(EditorError::BudgetExceeded(format!(
            "{}: max_stall {} us > budget {} us",
            sample.label, effective_max_stall_us, max_stall_budget_us
        )));
    }

    if sample.peak_bytes == 0 || sample.peak_bytes > budget.peak_bytes {
        return Err(EditorError::BudgetExceeded(format!(
            "{}: peak_bytes {} out of valid range (1..={})",
            sample.label, sample.peak_bytes, budget.peak_bytes
        )));
    }

    if sample.require_frame_ack {
        let acks = sample.frame_ack_us.as_ref().ok_or_else(|| {
            EditorError::BudgetExceeded(format!(
                "{}: missing frame_ack_us when require_frame_ack=true",
                sample.label
            ))
        })?;
        if acks.is_empty() {
            return Err(EditorError::BudgetExceeded(format!(
                "{}: empty frame_ack_us when require_frame_ack=true",
                sample.label
            )));
        }
        let (ack_p99, _) = nearest_rank_p99(acks)?;
        if ack_p99 > budget.input_present_p99_us {
            return Err(EditorError::BudgetExceeded(format!(
                "{}: frame_ack p99 {} us > budget {} us",
                sample.label, ack_p99, budget.input_present_p99_us
            )));
        }
    }

    Ok(Judgment {
        label: sample.label.clone(),
        count: sample.edit_samples_us.len(),
        p99_rank_1_based: rank,
        p99_us,
        max_stall_us: effective_max_stall_us,
        open_ms: sample.open_ms,
        peak_bytes: sample.peak_bytes,
    })
}

/// Physical memory that programs can still use without swapping, or `None`
/// when this platform does not say.
#[cfg(windows)]
pub fn available_memory_bytes() -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatus {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    const _: () = assert!(std::mem::size_of::<MemoryStatus>() == 64);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatus) -> i32;
    }

    let mut status = MemoryStatus {
        length: std::mem::size_of::<MemoryStatus>() as u32,
        ..MemoryStatus::default()
    };
    // SAFETY: `status` is writable and `length` holds its size.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    // The commit limit can run out before physical memory does.
    (ok != 0).then(|| status.avail_phys.min(status.avail_page_file))
}

/// Physical memory that programs can still use without swapping, or `None`
/// when this platform does not say.
#[cfg(not(windows))]
pub fn available_memory_bytes() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?;
    let kb: u64 = line.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb.saturating_mul(1024))
}

#[cfg(windows)]
pub fn current_peak_memory_bytes() -> Result<u64, EditorError> {
    use core::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<ProcessMemoryCounters>() == 72);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
        fn GetLastError() -> u32;
    }

    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..ProcessMemoryCounters::default()
    };
    let cb = counters.cb;
    // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle and `counters` is validly sized.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, cb) };
    if ok == 0 {
        // SAFETY: `GetLastError` reads the calling thread's Win32 last-error code.
        let err = unsafe { GetLastError() };
        return Err(EditorError::IoError(format!(
            "K32GetProcessMemoryInfo failed (GetLastError={err})"
        )));
    }
    Ok(counters.peak_working_set_size as u64)
}

#[cfg(not(windows))]
pub fn current_peak_memory_bytes() -> Result<u64, EditorError> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb_str = rest.trim().trim_end_matches("kB").trim();
            let kb: u64 = kb_str
                .parse()
                .map_err(|_| EditorError::IoError(format!("failed to parse VmHWM '{rest}'")))?;
            return Ok(kb.saturating_mul(1024));
        }
    }
    Err(EditorError::IoError(
        "VmHWM not found in /proc/self/status".to_string(),
    ))
}
