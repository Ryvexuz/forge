//! Ownership of one directly launched child. The worker never holds the child
//! lock during a pipe read, so closing Studio can stop and reap it immediately.
use std::{
    io::{self, Read},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Mutex, mpsc},
    thread,
    time::Duration,
};

#[derive(Debug, Default)]
pub(super) struct Process(Mutex<State>);

#[derive(Debug, Default)]
enum State {
    #[default]
    Pending,
    Running(Child),
    Exited(ExitStatus),
    Stopped,
}

#[derive(Clone, Copy)]
pub(super) enum Stream {
    Stdout,
    Stderr,
}

type Chunk = io::Result<(Stream, Vec<u8>)>;

fn reader(
    mut pipe: impl Read + Send + 'static,
    stream: Stream,
    tx: mpsc::SyncSender<Chunk>,
) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("dev-command-pipe".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(Ok((stream, buf[..n].to_vec()))).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        })
}

fn reap(state: &mut State) {
    if let State::Running(child) = state {
        // Even if the child exits just before kill, wait must reap it.
        let _ = child.kill();
        let _ = child.wait();
    }
}

struct Cleanup<'a>(&'a Process);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        // Also covers a drainer spawn failure, a broken pipe and a worker panic.
        self.0.release();
    }
}

impl Process {
    /// Kills any child and refuses every later run.
    pub(super) fn stop(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        reap(&mut state);
        *state = State::Stopped;
    }

    /// Ends one run. A job may then run its next command, unless stopped.
    fn release(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        reap(&mut state);
        if !matches!(*state, State::Stopped) {
            *state = State::Pending;
        }
    }

    fn poll(&self) -> Result<Option<ExitStatus>, String> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *state {
            State::Running(child) => {
                let status = child
                    .try_wait()
                    .map_err(|e| format!("waiting for child: {e}"))?;
                if let Some(exit) = status {
                    *state = State::Exited(exit);
                }
                Ok(status)
            }
            State::Exited(exit) => Ok(Some(*exit)),
            State::Stopped => Err("command cancelled".into()),
            State::Pending => Err("command not started".into()),
        }
    }

    pub(super) fn run(
        &self,
        command: &mut Command,
        cancelled: impl Fn() -> bool,
        mut consume: impl FnMut(Stream, &[u8]) -> Result<(), String>,
    ) -> Result<ExitStatus, String> {
        let _cleanup = Cleanup(self);
        let (stdout, stderr) = {
            // Serialize spawn with stop, including teardown while still queued.
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if cancelled() || !matches!(*state, State::Pending) {
                return Err("command cancelled".into());
            }
            *state = State::Running(
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| {
                        format!(
                            "failed to launch {}: {e}",
                            command.get_program().to_string_lossy()
                        )
                    })?,
            );
            let State::Running(child) = &mut *state else {
                unreachable!()
            };
            (
                child.stdout.take().ok_or("missing child stdout")?,
                child.stderr.take().ok_or("missing child stderr")?,
            )
        };

        // A rendezvous, never an unbounded queue. Drain both pipes even past
        // the retained history. On cancellation, dropping rx wakes senders.
        // Descendants are not owned: if one keeps an inherited pipe open, its
        // blocked reader can finish only when that pipe is written or closed.
        let (tx, rx) = mpsc::sync_channel(0);
        let spawn_err = |e| format!("opening child output: {e}");
        let out = reader(stdout, Stream::Stdout, tx.clone()).map_err(spawn_err)?;
        let err = reader(stderr, Stream::Stderr, tx).map_err(spawn_err)?;
        let interval = Duration::from_millis(10);
        let mut eof = false;
        let status = loop {
            if cancelled() {
                return Err("command cancelled".into());
            }
            let status = self.poll()?;
            if eof {
                if let Some(exit) = status {
                    break exit;
                }
                thread::sleep(interval);
                continue;
            }
            match rx.recv_timeout(interval) {
                Ok(Ok((stream, bytes))) => consume(stream, &bytes)?,
                Ok(Err(e)) => return Err(format!("reading child output: {e}")),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => eof = true,
            }
        };
        for reader in [out, err] {
            reader.join().map_err(|_| "child output reader panicked")?;
        }
        Ok(status)
    }
}
