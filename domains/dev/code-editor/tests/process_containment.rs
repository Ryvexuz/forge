//! Linux process containment for `ChildSupervisor`: the child runs in its own process group,
//! terminating or dropping the supervisor kills the whole group (child and grandchildren), and
//! `PR_SET_PDEATHSIG` kills the child if the spawning thread dies without cleaning up.
#![cfg(target_os = "linux")]

use code_editor::{ChildSupervisor, EditorConfig, EditorError, LspSession, PositionEncoding};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const ESRCH: i32 = 3;
const SIGKILL: i32 = 9;

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// `kill(pid, 0)` result: `None` when the pid exists, `Some(errno)` otherwise.
fn probe(pid: i32) -> Option<i32> {
    // SAFETY: signal 0 only checks existence and permission; no pointers involved.
    let rc = unsafe { kill(pid, 0) };
    if rc == 0 {
        None
    } else {
        std::io::Error::last_os_error().raw_os_error()
    }
}

/// Per-test scratch directory holding the grandchild pid file; removed when dropped.
struct Scratch {
    dir: PathBuf,
    file: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn scratch_file(tag: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "code-editor-containment-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("grandchild.pid");
    let _ = std::fs::remove_file(&file);
    Scratch { dir, file }
}

/// Reads the grandchild pid the shell wrote, waiting up to 10 s for it to appear.
fn read_pid(path: &Path) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.ends_with('\n')
        {
            return text.trim().parse().expect("grandchild pid");
        }
        assert!(
            Instant::now() < deadline,
            "grandchild pid never written to {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn process_group(pid: i32) -> i32 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read /proc stat");
    // Fields after the parenthesised comm: state ppid pgrp ...
    let rest = &stat[stat.rfind(')').expect("comm") + 2..];
    rest.split_whitespace().nth(2).unwrap().parse().unwrap()
}

/// `sh` child that starts a sleeping grandchild still holding the LSP stdout/stderr pipes.
fn pipe_holding_tree(pid_file: &Path) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 300 & echo $! > \"$0\"; wait"])
        .arg(pid_file);
    cmd
}

fn assert_gone(pid: i32, what: &str) {
    assert_eq!(
        probe(pid),
        Some(ESRCH),
        "{what} pid {pid} must be gone (ESRCH)"
    );
}

#[test]
fn force_terminate_on_timeout_kills_child_and_grandchild() {
    let scratch = scratch_file("timeout");
    let pid_file = &scratch.file;
    let start = Instant::now();
    let mut sup = ChildSupervisor::spawn(pipe_holding_tree(pid_file), &EditorConfig::default())
        .expect("spawn sh");
    let child = sup.id() as i32;
    let grandchild = read_pid(pid_file);
    assert_eq!(probe(child), None, "child alive before termination");
    assert_eq!(
        probe(grandchild),
        None,
        "grandchild alive before termination"
    );
    assert_eq!(
        process_group(child),
        child,
        "child leads its own process group"
    );
    assert_eq!(
        process_group(grandchild),
        child,
        "grandchild stays in the child's group"
    );

    let res = sup.recv_message(Duration::from_millis(150));
    assert!(
        matches!(res, Err(EditorError::Timeout(_))),
        "expected Timeout, got {res:?}"
    );
    // The timeout already force-terminated the tree; dropping is then a no-op.
    assert_gone(child, "child");
    assert_gone(grandchild, "grandchild");
    drop(sup);
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "group kill must not wait for the 300 s grandchild (took {elapsed:?})"
    );
}

#[test]
fn dropping_supervisor_kills_child_and_grandchild() {
    let scratch = scratch_file("drop");
    let pid_file = &scratch.file;
    let sup = ChildSupervisor::spawn(pipe_holding_tree(pid_file), &EditorConfig::default())
        .expect("spawn sh");
    let child = sup.id() as i32;
    let grandchild = read_pid(pid_file);
    assert_eq!(probe(grandchild), None, "grandchild alive before drop");
    drop(sup);
    assert_gone(child, "child");
    assert_gone(grandchild, "grandchild");
}

/// `sh` LSP server that answers `initialize` and `shutdown`, exits cleanly when stdin closes,
/// and first starts a 300 s helper (`helper_redirect` decides whether it keeps the LSP pipes).
fn clean_server_with_helper(pid_file: &Path, helper_redirect: &str) -> Command {
    let script = format!(
        concat!(
            "sleep 300 {} & echo $! > \"$0\"\n",
            "b1='{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"capabilities\":{{\"positionEncoding\":\"utf-8\"}}}}}}'\n",
            "b2='{{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":null}}'\n",
            "printf 'Content-Length: %d\\r\\n\\r\\n%s' ${{#b1}} \"$b1\"\n",
            "printf 'Content-Length: %d\\r\\n\\r\\n%s' ${{#b2}} \"$b2\"\n",
            "cat >/dev/null\n",
        ),
        helper_redirect
    );
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", &script]).arg(pid_file);
    cmd
}

/// Runs initialize + clean shutdown; returns the supervisor, child pid, helper pid and how long
/// `shutdown_and_wait` took.
fn run_clean_shutdown(cmd: Command, pid_file: &Path) -> (ChildSupervisor, i32, i32, Duration) {
    let mut sup = ChildSupervisor::spawn(cmd, &EditorConfig::default()).expect("spawn sh");
    let child = sup.id() as i32;
    let grandchild = read_pid(pid_file);
    assert_eq!(
        process_group(grandchild),
        child,
        "helper stays in the child's group"
    );

    let mut sess = LspSession::new();
    let (init_id, init_req) = sess.begin_initialize(None);
    sup.send_message(&init_req).unwrap();
    sup.recv_response(&mut sess, init_id, Duration::from_secs(15))
        .unwrap();
    assert_eq!(sess.encoding(), PositionEncoding::Utf8);
    let start = Instant::now();
    sup.shutdown_and_wait(&mut sess, Duration::from_secs(10))
        .expect("clean shutdown");
    (sup, child, grandchild, start.elapsed())
}

/// A server that exits cleanly after `shutdown`/`exit` but left a detached helper running: the
/// helper is killed while the exited server is still an unreaped zombie pinning the process
/// group id, then the server is reaped (Windows does the same via KILL_ON_JOB_CLOSE). Nothing
/// is signalled after the reap, so dropping the supervisor afterwards is harmless.
#[test]
fn clean_shutdown_kills_leftover_grandchild_while_leader_is_zombie() {
    let scratch = scratch_file("clean");
    let cmd = clean_server_with_helper(&scratch.file, "</dev/null >/dev/null 2>&1");
    let (sup, child, grandchild, _) = run_clean_shutdown(cmd, &scratch.file);
    assert_gone(child, "child after clean exit");
    assert_gone(grandchild, "detached helper after clean shutdown");
    drop(sup);
}

/// A helper that still holds the LSP stdout/stderr pipes after the server exits cleanly used to
/// block the reader-thread joins until it exited on its own; it is now killed before the joins.
#[test]
fn clean_shutdown_does_not_hang_on_pipe_holding_grandchild() {
    let scratch = scratch_file("clean-pipes");
    let cmd = clean_server_with_helper(&scratch.file, "");
    let (sup, child, grandchild, took) = run_clean_shutdown(cmd, &scratch.file);
    assert_gone(child, "child after clean exit");
    assert_gone(grandchild, "pipe-holding helper after clean shutdown");
    assert!(
        took < Duration::from_secs(5),
        "shutdown must not wait for the 300 s helper (took {took:?})"
    );
    drop(sup);
}

/// `/proc/<pid>/stat` state, or `None` once the pid is fully gone.
fn proc_state(pid: i32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat[stat.rfind(')')? + 2..].chars().next()
}

/// If the thread that spawned the server dies without dropping the supervisor (as when the
/// editor crashes), `PR_SET_PDEATHSIG` makes the kernel SIGKILL the server.
#[test]
fn spawning_thread_death_kills_child_via_pdeathsig() {
    let scratch = scratch_file("pdeathsig");
    let pid_file = &scratch.file;
    let (child, grandchild) = std::thread::spawn({
        let pid_file = pid_file.clone();
        move || {
            let pid_file = &pid_file;
            let sup = ChildSupervisor::spawn(pipe_holding_tree(pid_file), &EditorConfig::default())
                .expect("spawn sh");
            let child = sup.id() as i32;
            // Wait until the shell is fully running before this thread "crashes".
            let grandchild = read_pid(pid_file);
            // Simulate a crash: no Drop, no termination.
            std::mem::forget(sup);
            (child, grandchild)
        }
    })
    .join()
    .unwrap();

    // The child stays our (unreaped) child, so dead means zombie.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(proc_state(child), Some('Z') | None) {
        assert!(
            Instant::now() < deadline,
            "child {child} still running ({:?}) after spawning thread exited",
            proc_state(child)
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // The death signal is per-process and not inherited; clean up the grandchild's group.
    // SAFETY: `child > 1` is the process-group id this test's supervisor created.
    unsafe {
        kill(-child, SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(proc_state(grandchild), Some('Z') | None) {
        assert!(Instant::now() < deadline, "grandchild cleanup failed");
        std::thread::sleep(Duration::from_millis(10));
    }
}
