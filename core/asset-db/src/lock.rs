//! Advisory `.lock` file coordination for concurrent `AssetDb` and `DerivedCache` access.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::AssetDbError;

static LOCK_NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Policy controlling advisory lock acquisition and stale-lock recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockPolicy {
    /// Maximum time to wait for an active lock before failing with `LockContention`.
    pub timeout_ms: u64,
    /// Polling sleep interval while waiting for lock release.
    pub poll_interval_ms: u64,
    /// Optional age threshold after which an abandoned `.lock` file may be reclaimed.
    pub stale_after_ms: Option<u64>,
}

impl Default for LockPolicy {
    fn default() -> Self {
        Self {
            // The system opens the guard when its holder ends or crashes, so whoever has it is at work. On a
            // busy disk that takes many seconds, and whoever gives up loses what they wanted to save.
            timeout_ms: 60_000,
            poll_interval_ms: 10,
            stale_after_ms: Some(60_000),
        }
    }
}

impl LockPolicy {
    /// Non-blocking policy that fails immediately if another holder owns the lock.
    pub fn try_once() -> Self {
        Self {
            timeout_ms: 0,
            poll_interval_ms: 1,
            stale_after_ms: None,
        }
    }
}

/// Exclusive advisory filesystem lock backed by an atomically created `.lock` file.
#[derive(Debug)]
pub struct AdvisoryFileLock {
    lock_path: PathBuf,
    // Keep a stable inode locked until the disposable marker is fully released.
    _guard: File,
    token: String,
    released: bool,
}

impl AdvisoryFileLock {
    /// Acquire an exclusive advisory lock at `lock_path` using `policy`.
    pub fn acquire(
        lock_path: impl AsRef<Path>,
        label: &str,
        policy: LockPolicy,
    ) -> Result<Self, AssetDbError> {
        let lock_path = lock_path.as_ref().to_path_buf();
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| AssetDbError::Io {
                path: parent.to_path_buf(),
                message: e.to_string(),
            })?;
        }

        let seq = LOCK_NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
        let token = format!("{}-{seq}", std::process::id());
        let start = Instant::now();
        let timeout = Duration::from_millis(policy.timeout_ms);
        let poll = Duration::from_millis(policy.poll_interval_ms.max(1));

        // Never unlink the guard. Competing openers must all lock the same file,
        // even if the holder spends longer writing an artifact than stale_after_ms.
        let mut name = lock_path.as_os_str().to_owned();
        name.push(".guard");
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&name)
            .map_err(|err| crate::store::io_err(Path::new(&name), err))?;

        let wait = || -> Result<(), AssetDbError> {
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                let holder = fs::read_to_string(&lock_path)
                    .unwrap_or_else(|_| "unknown".to_string())
                    .lines()
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(AssetDbError::LockContention {
                    path: lock_path.clone(),
                    holder,
                });
            }
            thread::sleep(poll.min(remaining));
            Ok(())
        };
        loop {
            match guard.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => wait()?,
                Err(TryLockError::Error(e)) => {
                    return Err(crate::store::io_err(Path::new(&name), e));
                }
            }
        }

        loop {
            let now_ms = current_unix_ms();
            let contents = format!(
                "pid={}\ntoken={token}\ntime_ms={now_ms}\nlabel={label}\n",
                std::process::id()
            );

            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    // Only the guard keeps others out. The marker says who holds it, and is of no use after a
                    // loss of power, so nobody waits here until a busy disk has written it.
                    if let Err(err) = file.write_all(contents.as_bytes()) {
                        drop(file);
                        let _ = fs::remove_file(&lock_path);
                        return Err(AssetDbError::Io {
                            path: lock_path,
                            message: err.to_string(),
                        });
                    }
                    return Ok(Self {
                        lock_path,
                        _guard: guard,
                        token,
                        released: false,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Some(stale_ms) = policy.stale_after_ms
                        && is_lock_stale(&lock_path, now_ms, stale_ms)
                    {
                        match fs::remove_file(&lock_path) {
                            Ok(()) => continue,
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                            Err(e) if transient_delete(&e) => wait()?,
                            Err(e) => return Err(crate::store::io_err(&lock_path, e)),
                        }
                    } else {
                        wait()?;
                    }
                }
                // Windows can briefly report ACCESS_DENIED / SHARING_VIOLATION
                // while the previous marker is pending deletion.
                Err(err) if transient_delete(&err) && start.elapsed() < timeout => wait()?,
                Err(err) => {
                    return Err(AssetDbError::Io {
                        path: lock_path,
                        message: err.to_string(),
                    });
                }
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.lock_path
    }

    /// Release the advisory lock explicitly.
    pub fn release(mut self) -> Result<(), AssetDbError> {
        self.release_inner()
    }

    fn release_inner(&mut self) -> Result<(), AssetDbError> {
        if self.released {
            return Ok(());
        }
        self.released = true;
        if let Ok(contents) = fs::read_to_string(&self.lock_path) {
            let owned = contents
                .lines()
                .any(|line| line.strip_prefix("token=") == Some(self.token.as_str()));
            if owned {
                match fs::remove_file(&self.lock_path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(AssetDbError::Io {
                            path: self.lock_path.clone(),
                            message: e.to_string(),
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

impl Drop for AdvisoryFileLock {
    fn drop(&mut self) {
        let _ = self.release_inner();
    }
}

pub(crate) fn current_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn transient_delete(err: &std::io::Error) -> bool {
    cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32))
}

fn is_lock_stale(lock_path: &Path, now_ms: u128, stale_after_ms: u64) -> bool {
    if let Ok(contents) = fs::read_to_string(lock_path) {
        for line in contents.lines() {
            if let Some(raw_ts) = line.strip_prefix("time_ms=")
                && let Ok(ts) = raw_ts.trim().parse::<u128>()
            {
                return now_ms.saturating_sub(ts) >= u128::from(stale_after_ms);
            }
        }
    }
    if let Ok(meta) = fs::metadata(lock_path)
        && let Ok(modified) = meta.modified()
        && let Ok(mod_ms) = modified.duration_since(UNIX_EPOCH).map(|d| d.as_millis())
    {
        return now_ms.saturating_sub(mod_ms) >= u128::from(stale_after_ms);
    }
    false
}
