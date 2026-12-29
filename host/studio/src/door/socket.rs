//! Doors that are sockets in a folder of the user.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where the doors of this user are: a folder that nobody else can look into.
pub fn folder() -> Option<PathBuf> {
    let own = match cfg!(target_os = "macos") {
        true => std::env::var_os("TMPDIR"),
        false => std::env::var_os("XDG_RUNTIME_DIR"),
    };
    let own = own.map(PathBuf::from).filter(|own| own.is_absolute());
    own.map(|own| own.join("forge-studio"))
}

/// The door with this name.
pub fn place(folder: &Path, name: &str) -> PathBuf {
    folder.join(name)
}

pub struct Listener(UnixListener);

impl Listener {
    /// `None` if another window has this door.
    pub fn open(folder: &Path, place: &Path) -> Result<Option<Self>, String> {
        let shown = |e: std::io::Error| format!("{}: {e}", folder.display());
        let made = std::fs::DirBuilder::new().mode(0o700).create(folder);
        if let Err(problem) = made
            && problem.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(shown(problem));
        }
        let own = folder.symlink_metadata().map_err(shown)?;
        if !own.is_dir() || own.permissions().mode() & 0o077 != 0 {
            return Err(format!("{}: others can get into it", folder.display()));
        }
        if place.symlink_metadata().is_ok() {
            if UnixStream::connect(place).is_ok() {
                return Ok(None);
            }
            // From a window that did not end well.
            std::fs::remove_file(place).map_err(shown)?;
        }
        UnixListener::bind(place).map(Self).map(Some).map_err(shown)
    }

    /// Waits until somebody comes.
    pub fn accept(&self) -> std::io::Result<Stream> {
        self.0.accept().map(|(stream, _)| Stream(stream))
    }
}

/// Wakes up whoever waits in [`Listener::accept`], and takes the door away.
pub fn close(place: &Path) {
    let _ = UnixStream::connect(place);
    let _ = std::fs::remove_file(place);
}

pub struct Stream(UnixStream);

impl Stream {
    pub fn connect(place: &Path) -> std::io::Result<Self> {
        UnixStream::connect(place).map(Self)
    }

    /// The same way once more, for another thread.
    pub fn again(&self) -> std::io::Result<Self> {
        self.0.try_clone().map(Self)
    }

    /// How long reading may take. As long as it needs without a time.
    pub fn set_patience(&self, patience: Option<Duration>) -> std::io::Result<()> {
        self.0.set_read_timeout(patience)
    }

    /// Ends the talk for both sides, on every thread.
    pub fn hang_up(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

impl Read for Stream {
    fn read(&mut self, to: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(to)
    }
}

impl Write for Stream {
    fn write(&mut self, from: &[u8]) -> std::io::Result<usize> {
        self.0.write(from)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
