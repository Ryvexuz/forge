use crate::config::EditorConfig;
use crate::error::EditorError;
use crate::json::JsonValue;
use crate::lsp::{LspWireDecoder, encode_lsp_message};
use crate::session::{LspEvent, LspSession};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod platform {
    use super::*;
    use core::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
    const THREAD_SUSPEND_RESUME: u32 = 0x0002;

    #[repr(C)]
    struct ThreadEntry32 {
        dw_size: u32,
        cnt_usage: u32,
        th32_thread_id: u32,
        th32_owner_process_id: u32,
        tp_base_pri: i32,
        tp_delta_pri: i32,
        dw_flags: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<JobObjectExtendedLimitInformation>() == 144);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(lpJobAttributes: *const c_void, lpName: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            hJob: *mut c_void,
            JobObjectInformationClass: u32,
            lpJobObjectInformation: *const c_void,
            cbJobObjectInformationLength: u32,
        ) -> i32;
        fn AssignProcessToJobObject(hJob: *mut c_void, hProcess: *mut c_void) -> i32;
        fn TerminateJobObject(hJob: *mut c_void, uExitCode: u32) -> i32;
        fn CreateToolhelp32Snapshot(dwFlags: u32, th32ProcessID: u32) -> isize;
        fn Thread32First(hSnapshot: isize, lpte: *mut ThreadEntry32) -> i32;
        fn Thread32Next(hSnapshot: isize, lpte: *mut ThreadEntry32) -> i32;
        fn OpenThread(dwDesiredAccess: u32, bInheritHandle: i32, dwThreadId: u32) -> *mut c_void;
        fn ResumeThread(hThread: *mut c_void) -> u32;
        fn CloseHandle(hObject: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    pub fn prepare(cmd: &mut Command) {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_SUSPENDED);
    }

    fn resume_pid(pid: u32) -> Result<usize, EditorError> {
        // SAFETY: `CreateToolhelp32Snapshot` returns either `-1` or an owned snapshot handle closed before return.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == -1 {
                return Err(EditorError::ProcessError(format!(
                    "CreateToolhelp32Snapshot failed (GetLastError={})",
                    GetLastError()
                )));
            }
            let mut entry = ThreadEntry32 {
                dw_size: std::mem::size_of::<ThreadEntry32>() as u32,
                cnt_usage: 0,
                th32_thread_id: 0,
                th32_owner_process_id: 0,
                tp_base_pri: 0,
                tp_delta_pri: 0,
                dw_flags: 0,
            };
            let mut resumed = 0usize;
            let mut err_msg: Option<String> = None;
            let mut more = Thread32First(snap, &mut entry) != 0;
            while more {
                if entry.th32_owner_process_id == pid {
                    let th = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32_thread_id);
                    if th.is_null() {
                        err_msg = Some(format!(
                            "OpenThread {} failed (GetLastError={})",
                            entry.th32_thread_id,
                            GetLastError()
                        ));
                    } else {
                        match ResumeThread(th) {
                            u32::MAX => {
                                err_msg = Some(format!(
                                    "ResumeThread {} failed (GetLastError={})",
                                    entry.th32_thread_id,
                                    GetLastError()
                                ));
                            }
                            0 => {
                                err_msg = Some(format!(
                                    "thread {} was not suspended before Job assignment",
                                    entry.th32_thread_id
                                ));
                            }
                            _ => resumed += 1,
                        }
                        let _ = CloseHandle(th);
                    }
                }
                entry.dw_size = std::mem::size_of::<ThreadEntry32>() as u32;
                more = Thread32Next(snap, &mut entry) != 0;
            }
            let _ = CloseHandle(snap as *mut c_void);
            if let Some(msg) = err_msg {
                return Err(EditorError::ProcessError(msg));
            }
            if resumed == 0 {
                return Err(EditorError::ProcessError(format!(
                    "no suspended threads found for pid {pid}"
                )));
            }
            Ok(resumed)
        }
    }

    pub struct ProcessContainment {
        job_handle: *mut c_void,
    }

    // SAFETY: Win32 Job Object handles can be closed/terminated across threads once owned exclusively.
    unsafe impl Send for ProcessContainment {}

    impl ProcessContainment {
        pub fn attach(child: &Child) -> Result<Self, EditorError> {
            // SAFETY: Null security attributes and unnamed job object per Win32 CreateJobObjectW contract.
            let job = unsafe { CreateJobObjectW(core::ptr::null(), core::ptr::null()) };
            if job.is_null() {
                // SAFETY: `GetLastError` reads the calling thread's Win32 last-error code.
                let err = unsafe { GetLastError() };
                return Err(EditorError::ProcessError(format!(
                    "CreateJobObjectW failed (GetLastError={err})"
                )));
            }

            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let info_size = std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32;
            // SAFETY: `info` is validly initialized and sized to `info_size`.
            let set_ok = unsafe {
                SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                    info_size,
                )
            };
            if set_ok == 0 {
                // SAFETY: `GetLastError` reads the calling thread's Win32 last-error code.
                let err = unsafe { GetLastError() };
                // SAFETY: `job` is a valid open handle from CreateJobObjectW.
                unsafe {
                    CloseHandle(job);
                }
                return Err(EditorError::ProcessError(format!(
                    "SetInformationJobObject failed (GetLastError={err})"
                )));
            }

            let proc_handle = child.as_raw_handle();
            // SAFETY: `job` and `proc_handle` are valid handles for the live suspended child process.
            let assign_ok = unsafe { AssignProcessToJobObject(job, proc_handle) };
            if assign_ok == 0 {
                // SAFETY: `GetLastError` reads the calling thread's Win32 last-error code.
                let err = unsafe { GetLastError() };
                // SAFETY: `job` is a valid open handle.
                unsafe {
                    CloseHandle(job);
                }
                return Err(EditorError::ProcessError(format!(
                    "AssignProcessToJobObject failed (GetLastError={err})"
                )));
            }

            let mut containment = Self { job_handle: job };
            if let Err(err) = resume_pid(child.id()) {
                containment.terminate_and_close();
                return Err(err);
            }

            Ok(containment)
        }

        pub fn terminate_and_close(&mut self) {
            if !self.job_handle.is_null() {
                // SAFETY: `job_handle` is valid and uniquely owned; terminating kills child and all descendants.
                unsafe {
                    let _ = TerminateJobObject(self.job_handle, 1);
                    let _ = CloseHandle(self.job_handle);
                }
                self.job_handle = core::ptr::null_mut();
            }
        }
    }

    impl Drop for ProcessContainment {
        fn drop(&mut self) {
            if !self.job_handle.is_null() {
                // SAFETY: `job_handle` is valid and KILL_ON_JOB_CLOSE is active.
                unsafe {
                    let _ = CloseHandle(self.job_handle);
                }
                self.job_handle = core::ptr::null_mut();
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    use std::os::unix::process::CommandExt;

    const SIGKILL: i32 = 9;
    const ESRCH: i32 = 3;
    #[cfg(target_os = "linux")]
    const PR_SET_PDEATHSIG: i32 = 1;
    /// Upper bound on waiting for a killed process group to be fully reaped.
    const GROUP_EXIT_WAIT: Duration = Duration::from_secs(2);

    // `waitid` constants. `idtype_t` P_PID is 1 on both; WNOWAIT differs.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    mod wait_flags {
        pub const P_PID: i32 = 1;
        pub const WNOHANG: i32 = 0x1;
        pub const WEXITED: i32 = 0x4;
        pub const WNOWAIT: i32 = 0x0100_0000;
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    mod wait_flags {
        pub const P_PID: i32 = 1;
        pub const WNOHANG: i32 = 0x1;
        pub const WEXITED: i32 = 0x4;
        pub const WNOWAIT: i32 = 0x20;
    }

    /// Storage for `siginfo_t` (128 bytes on Linux, smaller on Apple). Only `si_signo`, the first
    /// field on every supported target, is read.
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))]
    #[repr(C, align(8))]
    struct SigInfo {
        si_signo: i32,
        _rest: [u8; 124],
    }

    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
        #[cfg(target_os = "linux")]
        fn getppid() -> i32;
        #[cfg(target_os = "linux")]
        fn prctl(option: i32, ...) -> i32;
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios"
        ))]
        fn waitid(idtype: i32, id: u32, infop: *mut SigInfo, options: i32) -> i32;
    }

    #[cfg(test)]
    thread_local! {
        /// Every `kill(-pgid, sig)` this thread's containments issued, for the unit tests.
        pub static GROUP_SIGNALS: std::cell::RefCell<Vec<(i32, i32)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// `kill(-pgid, sig)`; the only place this module signals a process group.
    fn signal_group(pgid: i32, sig: i32) -> i32 {
        debug_assert!(pgid > 1);
        #[cfg(test)]
        GROUP_SIGNALS.with(|log| log.borrow_mut().push((pgid, sig)));
        // SAFETY: `kill` has no pointer arguments; callers guarantee `pgid > 1`, so this never
        // targets our own group (0) or every process (-1).
        unsafe { kill(-pgid, sig) }
    }

    /// Whether `child` has exited, *without* reaping it: `Some(true)` means it is now a zombie
    /// that still pins its pid (and so its process-group id). `None` on targets without a
    /// non-reaping wait, where the caller must reap and give up the group.
    pub fn leader_exited(child: &Child) -> std::io::Result<Option<bool>> {
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios"
        ))]
        {
            use wait_flags::*;
            let mut info = SigInfo {
                si_signo: 0,
                _rest: [0; 124],
            };
            // SAFETY: `info` is writable storage at least as large as `siginfo_t`; WNOWAIT
            // leaves the child waitable, so `Child::try_wait` still reaps it later.
            let rc = unsafe { waitid(P_PID, child.id(), &mut info, WEXITED | WNOHANG | WNOWAIT) };
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // With WNOHANG and nothing to report, `si_signo` stays zero; otherwise SIGCHLD.
            Ok(Some(info.si_signo != 0))
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios"
        )))]
        {
            let _ = child;
            Ok(None)
        }
    }

    /// Puts the child in a fresh process group (`setpgid(0, 0)`) so the whole tree it spawns can be
    /// killed as one unit, and on Linux asks the kernel to SIGKILL the child if the spawning thread
    /// dies (`PR_SET_PDEATHSIG`), so a crashed or killed editor never leaves the server running.
    ///
    /// `PR_SET_PDEATHSIG` fires when the *thread* that spawned the child exits, not just the
    /// process. Spawn and drop a [`super::ChildSupervisor`] on a thread that outlives it.
    pub fn prepare(cmd: &mut Command) {
        cmd.process_group(0);
        #[cfg(target_os = "linux")]
        {
            // `getpid()` of the parent, captured before fork.
            let parent = std::process::id() as i32;
            // SAFETY: the closure runs in the forked child before exec and only calls the
            // async-signal-safe syscalls `prctl` and `getppid`; it allocates nothing.
            unsafe {
                cmd.pre_exec(move || {
                    // SAFETY: `PR_SET_PDEATHSIG` takes one integer signal argument; the unused
                    // trailing arguments are passed as zero so variadic wrappers read defined values.
                    let zero: std::ffi::c_ulong = 0;
                    if prctl(
                        PR_SET_PDEATHSIG,
                        SIGKILL as std::ffi::c_ulong,
                        zero,
                        zero,
                        zero,
                    ) != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    // The parent may have died between fork and prctl; then no signal would come.
                    // SAFETY: `getppid` has no preconditions.
                    if getppid() != parent {
                        return Err(std::io::Error::from_raw_os_error(ESRCH));
                    }
                    Ok(())
                });
            }
        }
    }

    /// Owns the child's process group. Killing it reaches every descendant that stayed in the
    /// group, including grandchildren that inherited the LSP pipes.
    ///
    /// The pgid is the direct child's pid, so it is only safe to signal while that child is
    /// unreaped (running or a zombie). Once [`Self::leader_reaped`] is called the group is
    /// released and nothing here signals it again, so pid reuse cannot redirect a kill.
    pub struct ProcessContainment {
        pgid: i32,
        killed: bool,
        reaped: bool,
    }

    impl ProcessContainment {
        pub fn attach(child: &Child) -> Result<Self, EditorError> {
            let pgid = i32::try_from(child.id()).map_err(|_| {
                EditorError::ProcessError(format!("child pid {} out of range", child.id()))
            })?;
            if pgid <= 1 {
                return Err(EditorError::ProcessError(format!(
                    "refusing to contain process group {pgid}"
                )));
            }
            Ok(Self {
                pgid,
                killed: false,
                reaped: false,
            })
        }

        /// Sends SIGKILL to the whole process group (`kill(-pgid, SIGKILL)`). Must be called
        /// before the group leader is reaped; afterwards it does nothing.
        pub fn terminate_and_close(&mut self) {
            if !self.killed && !self.reaped {
                self.killed = true;
                let _ = signal_group(self.pgid, SIGKILL);
            }
        }

        /// Records that the group leader (the direct child) has been reaped. Its pid, and so
        /// the pgid, may be reused from now on, so the group is never signalled again.
        pub fn leader_reaped(&mut self) {
            self.reaped = true;
        }

        /// True while any member of the group (including unreaped zombies) still exists.
        fn group_alive(&self) -> bool {
            // Signal 0 only performs the existence/permission check, so even a reused pgid
            // could at worst lengthen the bounded wait below, never hurt another process.
            let rc = signal_group(self.pgid, 0);
            rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
        }

        /// Waits (bounded) until every process of the killed group is gone. Call after the
        /// direct child has been reaped; orphaned grandchildren are reaped by init/subreaper.
        /// Killed members still pin the pgid until they are gone, so this probes our group.
        pub fn wait_group_exit(&self) -> bool {
            if !self.killed {
                return true;
            }
            let deadline = Instant::now() + GROUP_EXIT_WAIT;
            loop {
                if !self.group_alive() {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    impl Drop for ProcessContainment {
        /// Matches Windows `KILL_ON_JOB_CLOSE` while the leader is unreaped. After the leader
        /// was reaped (clean shutdown or forced termination) this is a no-op: the pgid is no
        /// longer pinned and could belong to an unrelated group.
        fn drop(&mut self) {
            // No `wait_group_exit` here: the unreaped leader keeps the group visible until its
            // owner reaps it, so waiting would always run into the timeout.
            if !self.killed && !self.reaped {
                self.terminate_and_close();
            }
        }
    }
}

#[derive(Debug)]
enum StdoutMsg {
    Json(JsonValue),
    Error(EditorError),
    Eof,
}

pub struct ChildSupervisor {
    child: Child,
    containment: platform::ProcessContainment,
    stdin: Option<ChildStdin>,
    stdout_rx: Receiver<StdoutMsg>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<Result<Vec<u8>, EditorError>>>,
    stderr_overflowed: Arc<AtomicBool>,
    terminated: bool,
}

impl ChildSupervisor {
    /// Spawns `cmd` as a contained LSP child.
    ///
    /// On Linux the child gets `PR_SET_PDEATHSIG(SIGKILL)`, which fires when the *thread* that
    /// called `spawn` exits, not only when the process does. Spawn (and drop) the supervisor
    /// on a thread that outlives it, or the server is killed when that thread finishes.
    pub fn spawn(mut cmd: Command, config: &EditorConfig) -> Result<Self, EditorError> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        platform::prepare(&mut cmd);

        let mut child = cmd.spawn().map_err(|e| {
            EditorError::ProcessError(format!("failed to spawn child process: {e}"))
        })?;

        let containment = match platform::ProcessContainment::attach(&child) {
            Ok(c) => c,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or_else(|| {
            EditorError::ProcessError("child stdout pipe unavailable".to_string())
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            EditorError::ProcessError("child stderr pipe unavailable".to_string())
        })?;

        let (tx, rx) = mpsc::channel();
        let header_max = config.header_bytes;
        let msg_max = config.message_bytes;
        let depth_max = config.json_depth;

        let stderr_cap = config.stderr_bytes;
        let stderr_overflowed = Arc::new(AtomicBool::new(false));
        let stderr_flag = Arc::clone(&stderr_overflowed);
        let stdout_tx = tx.clone();
        let stderr_tx = tx;
        let stdout_thread = std::thread::spawn(move || {
            let mut reader = stdout;
            let mut decoder = LspWireDecoder::new(header_max, msg_max);
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        if let Err(err) = decoder.finish() {
                            let _ = stdout_tx.send(StdoutMsg::Error(err));
                        } else {
                            let _ = stdout_tx.send(StdoutMsg::Eof);
                        }
                        break;
                    }
                    Ok(n) => match decoder.feed_json(&buf[..n], depth_max) {
                        Ok(msgs) => {
                            for msg in msgs {
                                if stdout_tx.send(StdoutMsg::Json(msg)).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = stdout_tx.send(StdoutMsg::Error(err));
                            break;
                        }
                    },
                    Err(e) => {
                        let _ =
                            stdout_tx.send(StdoutMsg::Error(EditorError::IoError(e.to_string())));
                        break;
                    }
                }
            }
        });

        let stderr_thread = std::thread::spawn(move || {
            let mut reader = stderr;
            let mut captured = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => return Ok(captured),
                    Ok(n) => {
                        if captured.len() + n > stderr_cap {
                            stderr_flag.store(true, Ordering::SeqCst);
                            let err = EditorError::ProcessError(format!(
                                "child stderr exceeded cap of {stderr_cap} bytes"
                            ));
                            let _ = stderr_tx.send(StdoutMsg::Error(err.clone()));
                            return Err(err);
                        }
                        captured.extend_from_slice(&buf[..n]);
                    }
                    Err(e) => return Err(EditorError::IoError(e.to_string())),
                }
            }
        });

        Ok(Self {
            child,
            containment,
            stdin,
            stdout_rx: rx,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            stderr_overflowed,
            terminated: false,
        })
    }

    /// OS process id of the direct child (on Unix also its process-group id).
    #[must_use]
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn send_message(&mut self, msg: &JsonValue) -> Result<(), EditorError> {
        if self.stderr_overflowed.load(Ordering::SeqCst) {
            self.force_terminate();
            return Err(EditorError::ProcessError(
                "child stderr exceeded configured byte cap".to_string(),
            ));
        }
        let encoded = encode_lsp_message(msg)?;
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| EditorError::ProcessError("child stdin already closed".to_string()))?;
        stdin.write_all(&encoded)?;
        stdin.flush()?;
        Ok(())
    }

    pub fn recv_message(&mut self, timeout: Duration) -> Result<JsonValue, EditorError> {
        if let Some(message) = self.poll_message(timeout)? {
            return Ok(message);
        }
        self.force_terminate();
        Err(EditorError::Timeout(format!(
            "timed out waiting for child message after {} ms",
            timeout.as_millis()
        )))
    }

    /// Like [`Self::recv_message`], but returns `None` and leaves the child
    /// running when nothing arrives within `wait`, so a caller can check for
    /// cancellation between waits.
    pub fn poll_message(&mut self, wait: Duration) -> Result<Option<JsonValue>, EditorError> {
        if self.stderr_overflowed.load(Ordering::SeqCst) {
            self.force_terminate();
            return Err(EditorError::ProcessError(
                "child stderr exceeded configured byte cap".to_string(),
            ));
        }
        match self.stdout_rx.recv_timeout(wait) {
            Ok(StdoutMsg::Json(val)) => {
                if self.stderr_overflowed.load(Ordering::SeqCst) {
                    self.force_terminate();
                    return Err(EditorError::ProcessError(
                        "child stderr exceeded configured byte cap".to_string(),
                    ));
                }
                Ok(Some(val))
            }
            Ok(StdoutMsg::Error(err)) => {
                self.force_terminate();
                Err(err)
            }
            Ok(StdoutMsg::Eof) => {
                if self.stderr_overflowed.load(Ordering::SeqCst) {
                    self.force_terminate();
                    return Err(EditorError::ProcessError(
                        "child stderr exceeded configured byte cap".to_string(),
                    ));
                }
                Err(EditorError::ProcessError(
                    "child stdout reached EOF before reply".to_string(),
                ))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                if self.stderr_overflowed.load(Ordering::SeqCst) {
                    self.force_terminate();
                    return Err(EditorError::ProcessError(
                        "child stderr exceeded configured byte cap".to_string(),
                    ));
                }
                Err(EditorError::ProcessError(
                    "child stdout reader disconnected".to_string(),
                ))
            }
        }
    }

    pub fn recv_response(
        &mut self,
        session: &mut LspSession,
        expected_id: i64,
        timeout: Duration,
    ) -> Result<JsonValue, EditorError> {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                self.force_terminate();
                return Err(EditorError::Timeout(format!(
                    "timed out waiting for response id={expected_id}"
                )));
            }
            let msg = self.recv_message(rem)?;
            match session.handle_message(&msg)? {
                LspEvent::Notification { .. } | LspEvent::CancelledIgnored { .. } => continue,
                LspEvent::Response { id, result, .. } => {
                    if id != expected_id {
                        return Err(EditorError::ProtocolError(format!(
                            "expected response id={expected_id}, got id={id}"
                        )));
                    }
                    return Ok(result);
                }
            }
        }
    }

    pub fn shutdown_and_wait(
        &mut self,
        session: &mut LspSession,
        timeout: Duration,
    ) -> Result<(), EditorError> {
        let (shut_id, shut_req) = session.begin_shutdown();
        self.send_message(&shut_req)?;
        let _ = self.recv_response(session, shut_id, timeout)?;
        self.send_message(&session.exit_notification())?;
        drop(self.stdin.take());

        let deadline = Instant::now() + timeout;
        loop {
            match self.poll_exit() {
                Ok(Some(status)) => {
                    self.terminated = true;
                    if let Some(h) = self.stdout_thread.take() {
                        let _ = h.join();
                    }
                    if let Some(h) = self.stderr_thread.take() {
                        match h.join() {
                            Ok(Ok(_)) => {}
                            Ok(Err(e)) => return Err(e),
                            Err(_) => {
                                return Err(EditorError::ProcessError(
                                    "stderr reader thread panicked".to_string(),
                                ));
                            }
                        }
                    }
                    if !status.success() {
                        return Err(EditorError::ProcessError(format!(
                            "child exited with non-zero status: {status}"
                        )));
                    }
                    return Ok(());
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        self.force_terminate();
                        return Err(EditorError::Timeout(format!(
                            "child did not exit within {} ms after shutdown",
                            timeout.as_millis()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    self.force_terminate();
                    return Err(EditorError::IoError(e.to_string()));
                }
            }
        }
    }

    /// Non-blocking exit check that reaps the child once it has exited.
    ///
    /// On Unix the exit is first detected without reaping, then leftover members of the
    /// process group (detached helpers, pipe-holding grandchildren) are killed while the zombie
    /// leader still pins the pgid, and only then is the leader reaped. This matches Windows
    /// `KILL_ON_JOB_CLOSE`, keeps the reader-thread joins from hanging on a helper that holds
    /// stdout, and means the group is never signalled after its pid could be reused.
    #[cfg(not(windows))]
    fn poll_exit(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match platform::leader_exited(&self.child)? {
            Some(false) => return Ok(None),
            Some(true) => self.containment.terminate_and_close(),
            // No non-reaping wait on this target: reap below and give the group up unkilled.
            None => {}
        }
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.containment.leader_reaped();
            let _ = self.containment.wait_group_exit();
        }
        Ok(status)
    }

    /// Non-blocking exit check that reaps the child once it has exited. The job handle is
    /// immune to pid reuse, so the job (and leftover descendants) is closed on drop.
    #[cfg(windows)]
    fn poll_exit(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    /// Terminates child and all descendant processes BEFORE joining stdout/stderr reader threads
    /// so pipe-holding descendants unblock immediately without hanging.
    pub fn force_terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        drop(self.stdin.take());
        // Kill process tree FIRST so pipe handles in child & descendants close immediately.
        self.containment.terminate_and_close();
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The group leader is reaped now; wait (bounded) for killed grandchildren to disappear.
        #[cfg(not(windows))]
        {
            self.containment.leader_reaped();
            let _ = self.containment.wait_group_exit();
        }

        if let Some(h) = self.stdout_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ChildSupervisor {
    fn drop(&mut self) {
        self.force_terminate();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::platform::{GROUP_SIGNALS, ProcessContainment};
    use super::*;

    const SIGKILL: i32 = 9;

    fn take_signals() -> Vec<(i32, i32)> {
        GROUP_SIGNALS.with(|log| std::mem::take(&mut *log.borrow_mut()))
    }

    /// Minimal LSP server in `sh`: answers `initialize` (id 1) and `shutdown` (id 2), then exits
    /// cleanly once stdin closes.
    fn clean_server() -> Command {
        let script = concat!(
            "b1='{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{}}}'\n",
            "b2='{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":null}'\n",
            "printf 'Content-Length: %d\\r\\n\\r\\n%s' ${#b1} \"$b1\"\n",
            "printf 'Content-Length: %d\\r\\n\\r\\n%s' ${#b2} \"$b2\"\n",
            "cat >/dev/null\n",
        );
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    /// After a clean shutdown has reaped the group leader, dropping the supervisor must not
    /// signal the (now reusable) pgid at all; the only SIGKILL went out while the zombie leader
    /// still pinned it.
    #[test]
    fn drop_after_clean_shutdown_never_signals_reaped_pgid() {
        let _ = take_signals();
        let mut sup = ChildSupervisor::spawn(clean_server(), &EditorConfig::default()).unwrap();
        let pgid = sup.id() as i32;
        let mut sess = LspSession::new();
        let (init_id, init_req) = sess.begin_initialize(None);
        sup.send_message(&init_req).unwrap();
        sup.recv_response(&mut sess, init_id, Duration::from_secs(15))
            .unwrap();
        sup.shutdown_and_wait(&mut sess, Duration::from_secs(10))
            .expect("clean shutdown");

        let during = take_signals();
        assert_eq!(
            during.iter().filter(|s| **s == (pgid, SIGKILL)).count(),
            1,
            "leftover group killed exactly once, before the leader was reaped: {during:?}"
        );

        drop(sup);
        assert_eq!(
            take_signals(),
            Vec::<(i32, i32)>::new(),
            "drop must not signal pgid {pgid} after its leader was reaped"
        );
    }

    /// `ProcessContainment::drop` kills the group while the leader is unreaped and is a no-op
    /// once `leader_reaped` has been recorded.
    #[test]
    fn containment_drop_signals_only_while_leader_unreaped() {
        let _ = take_signals();

        let mut live = Command::new("/bin/sh");
        live.args(["-c", "sleep 300"]);
        platform::prepare(&mut live);
        let mut child = live.spawn().unwrap();
        let pgid = child.id() as i32;
        drop(ProcessContainment::attach(&child).unwrap());
        let signals = take_signals();
        assert!(
            signals.contains(&(pgid, SIGKILL)),
            "drop with an unreaped leader kills the group: {signals:?}"
        );
        assert!(!child.wait().unwrap().success());

        let mut quick = Command::new("/bin/sh");
        quick.args(["-c", "exit 0"]);
        platform::prepare(&mut quick);
        let mut child = quick.spawn().unwrap();
        let mut containment = ProcessContainment::attach(&child).unwrap();
        assert!(child.wait().unwrap().success());
        containment.leader_reaped();
        containment.terminate_and_close();
        drop(containment);
        assert_eq!(
            take_signals(),
            Vec::<(i32, i32)>::new(),
            "nothing may signal a group whose leader was reaped"
        );
    }
}
