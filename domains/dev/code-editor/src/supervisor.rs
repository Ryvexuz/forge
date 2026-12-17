use crate::config::EditorConfig;
use crate::error::EditorError;
use crate::json::JsonValue;
use crate::lsp::{encode_lsp_message, LspWireDecoder};
use crate::session::{LspEvent, LspSession};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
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

    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
        fn getppid() -> i32;
        #[cfg(target_os = "linux")]
        fn prctl(option: i32, ...) -> i32;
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
                    // SAFETY: `PR_SET_PDEATHSIG` takes one integer signal argument.
                    if prctl(PR_SET_PDEATHSIG, SIGKILL as std::ffi::c_ulong) != 0 {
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
    pub struct ProcessContainment {
        pgid: i32,
        killed: bool,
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
            })
        }

        /// Sends SIGKILL to the whole process group (`kill(-pgid, SIGKILL)`).
        pub fn terminate_and_close(&mut self) {
            if !self.killed {
                self.killed = true;
                // SAFETY: `kill` has no pointer arguments; `pgid > 1` so this never targets
                // our own group (0) or every process (-1).
                let _ = unsafe { kill(-self.pgid, SIGKILL) };
            }
        }

        /// True while any member of the group (including unreaped zombies) still exists.
        fn group_alive(&self) -> bool {
            // SAFETY: signal 0 only performs the existence/permission check.
            let rc = unsafe { kill(-self.pgid, 0) };
            rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
        }

        /// Waits (bounded) until every process of the killed group is gone. Call after the
        /// direct child has been reaped; orphaned grandchildren are reaped by init/subreaper.
        pub fn wait_group_exit(&self) -> bool {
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
        /// Matches Windows `KILL_ON_JOB_CLOSE`: descendants still running when the supervisor
        /// goes away (e.g. after a clean LSP `exit`) are killed with the group.
        fn drop(&mut self) {
            if !self.killed {
                self.terminate_and_close();
                let _ = self.wait_group_exit();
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
                        let _ = stdout_tx.send(StdoutMsg::Error(EditorError::IoError(e.to_string())));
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
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            EditorError::ProcessError("child stdin already closed".to_string())
        })?;
        stdin.write_all(&encoded)?;
        stdin.flush()?;
        Ok(())
    }

    pub fn recv_message(&mut self, timeout: Duration) -> Result<JsonValue, EditorError> {
        if self.stderr_overflowed.load(Ordering::SeqCst) {
            self.force_terminate();
            return Err(EditorError::ProcessError(
                "child stderr exceeded configured byte cap".to_string(),
            ));
        }
        match self.stdout_rx.recv_timeout(timeout) {
            Ok(StdoutMsg::Json(val)) => {
                if self.stderr_overflowed.load(Ordering::SeqCst) {
                    self.force_terminate();
                    return Err(EditorError::ProcessError(
                        "child stderr exceeded configured byte cap".to_string(),
                    ));
                }
                Ok(val)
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
            Err(RecvTimeoutError::Timeout) => {
                self.force_terminate();
                Err(EditorError::Timeout(format!(
                    "timed out waiting for child message after {} ms",
                    timeout.as_millis()
                )))
            }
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
            match self.child.try_wait() {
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
        let _ = self.containment.wait_group_exit();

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
