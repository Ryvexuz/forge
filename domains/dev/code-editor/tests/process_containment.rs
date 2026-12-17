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

fn scratch_file(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "code-editor-containment-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("grandchild.pid");
    let _ = std::fs::remove_file(&path);
    path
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
    let pid_file = scratch_file("timeout");
    let start = Instant::now();
    let mut sup = ChildSupervisor::spawn(pipe_holding_tree(&pid_file), &EditorConfig::default())
        .expect("spawn sh");
    let child = sup.id() as i32;
    let grandchild = read_pid(&pid_file);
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
    let pid_file = scratch_file("drop");
    let sup = ChildSupervisor::spawn(pipe_holding_tree(&pid_file), &EditorConfig::default())
        .expect("spawn sh");
    let child = sup.id() as i32;
    let grandchild = read_pid(&pid_file);
    assert_eq!(probe(grandchild), None, "grandchild alive before drop");
    drop(sup);
    assert_gone(child, "child");
    assert_gone(grandchild, "grandchild");
}

/// A server that exits cleanly after `shutdown`/`exit` but left a detached helper running: the
/// helper is still killed when the supervisor goes away (Windows does this via KILL_ON_JOB_CLOSE).
#[test]
fn clean_shutdown_then_drop_kills_leftover_grandchild() {
    let pid_file = scratch_file("clean");
    let script = concat!(
        "sleep 300 </dev/null >/dev/null 2>&1 & echo $! > \"$0\"\n",
        "b1='{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"capabilities\":{\"positionEncoding\":\"utf-8\"}}}'\n",
        "b2='{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":null}'\n",
        "printf 'Content-Length: %d\\r\\n\\r\\n%s' ${#b1} \"$b1\"\n",
        "printf 'Content-Length: %d\\r\\n\\r\\n%s' ${#b2} \"$b2\"\n",
        "cat >/dev/null\n",
    );
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script]).arg(&pid_file);
    let mut sup = ChildSupervisor::spawn(cmd, &EditorConfig::default()).expect("spawn sh");
    let child = sup.id() as i32;
    let grandchild = read_pid(&pid_file);

    let mut sess = LspSession::new();
    let (init_id, init_req) = sess.begin_initialize(None);
    sup.send_message(&init_req).unwrap();
    sup.recv_response(&mut sess, init_id, Duration::from_secs(15))
        .unwrap();
    assert_eq!(sess.encoding(), PositionEncoding::Utf8);
    sup.shutdown_and_wait(&mut sess, Duration::from_secs(10))
        .expect("clean shutdown");
    assert_gone(child, "child after clean exit");
    assert_eq!(
        probe(grandchild),
        None,
        "detached helper outlives the clean exit"
    );

    drop(sup);
    assert_gone(grandchild, "detached helper after drop");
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
    let pid_file = scratch_file("pdeathsig");
    let (child, grandchild) = std::thread::spawn({
        let pid_file = pid_file.clone();
        move || {
            let sup =
                ChildSupervisor::spawn(pipe_holding_tree(&pid_file), &EditorConfig::default())
                    .expect("spawn sh");
            let child = sup.id() as i32;
            // Wait until the shell is fully running before this thread "crashes".
            let grandchild = read_pid(&pid_file);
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
