//! Doors that are named pipes of Windows, which only the same user can open.
//!
//! Any program can make a pipe with any name. So a pipe says whose it is, and whoever comes looks at
//! that before they say anything. Nobody can come over the network.
//!
//! Windows lets a plain pipe either read or write, so that whoever waits for a line cannot answer
//! meanwhile. These pipes are overlapped: every read and write has an event of its own.

use std::cell::Cell;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE,
    HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, SetEvent, WaitForMultipleObjects,
};

/// What the system keeps for whoever is slow to read.
const ROOM: u32 = 64 * 1024;
/// How long somebody waits while others are just coming in, in milliseconds.
const QUEUE: u32 = 2_000;

/// It is in the names of the pipes, so that each user has their own. Nothing is put there.
pub fn folder() -> Option<PathBuf> {
    let own = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let own = own.filter(|own| own.is_absolute());
    own.map(|own| own.join("forge-studio"))
}

/// The pipe with this name.
pub fn place(folder: &Path, name: &str) -> PathBuf {
    let folder = foundation::sha256::sha256_hex(folder.as_os_str().as_encoded_bytes());
    format!(r"\\.\pipe\forge-studio-{}-{name}", &folder[..16]).into()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn name_of(place: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    place.as_os_str().encode_wide().chain([0]).collect()
}

/// `made` is what a function gave that makes a handle.
fn owned(made: HANDLE) -> Result<OwnedHandle> {
    if made.is_null() || made == INVALID_HANDLE_VALUE {
        return Err(Error::last_os_error());
    }
    // SAFETY: It was just made, and nobody else has it.
    Ok(unsafe { OwnedHandle::from_raw_handle(made) })
}

/// One that stays set until something sets it back.
fn event() -> Result<OwnedHandle> {
    // SAFETY: It takes no pointers but null ones, which it allows.
    owned(unsafe { CreateEventW(null(), 1, 0, null()) })
}

fn is(problem: &Error, code: u32) -> bool {
    problem.raw_os_error() == Some(code as i32)
}

// --- Whose it is ---------------------------------------------------------------

/// Memory that Windows has made for us.
struct Local(*mut core::ffi::c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: It came from a function that says to free it so, and only this has it.
        unsafe { LocalFree(self.0) };
    }
}

/// The user that this program runs for, as Windows keeps it.
struct User(Vec<u64>);

impl User {
    fn own() -> Result<Self> {
        let mut token = null_mut();
        // SAFETY: `token` is a place for one handle.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(Error::last_os_error());
        }
        let token = owned(token)?;
        let mut bytes = 0;
        // SAFETY: Without room it only says how much it needs.
        unsafe {
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut bytes);
        }
        // Of `u64`, because there are pointers in it.
        let mut user = vec![0_u64; (bytes as usize).div_ceil(8).max(size_of::<TOKEN_USER>())];
        let room = (user.len() * 8) as u32;
        // SAFETY: `user` has `room` bytes.
        let done = unsafe {
            let to = user.as_mut_ptr().cast();
            GetTokenInformation(token.as_raw_handle(), TokenUser, to, room, &mut bytes)
        };
        match done {
            0 => Err(Error::last_os_error()),
            _ => Ok(Self(user)),
        }
    }

    /// Points into this.
    fn sid(&self) -> PSID {
        // SAFETY: `own` has filled it with one, and it is aligned for it.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    /// Everything for this user, whose it is, and nothing for anybody else.
    fn alone(&self) -> Result<Local> {
        let mut text = null_mut();
        // SAFETY: The user is there as long as `self`, and `text` is a place for one pointer.
        if unsafe { ConvertSidToStringSidW(self.sid(), &mut text) } == 0 {
            return Err(Error::last_os_error());
        }
        let text = Local(text.cast());
        let first = text.0.cast::<u16>().cast_const();
        // SAFETY: It ends with a zero.
        let sid = unsafe {
            let length = (0..).take_while(|&at| *first.add(at) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(first, length))
        };
        let words = wide(&format!("O:{sid}D:P(A;;GA;;;{sid})"));
        let mut made: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `words` ends with a zero, and `made` is a place for one pointer.
        let done = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                words.as_ptr(),
                SDDL_REVISION_1,
                &mut made,
                null_mut(),
            )
        };
        match done {
            0 => Err(Error::last_os_error()),
            _ => Ok(Local(made)),
        }
    }

    fn owns(&self, pipe: &OwnedHandle) -> bool {
        let (mut owner, mut all): (PSID, PSECURITY_DESCRIPTOR) = (null_mut(), null_mut());
        // SAFETY: Both are places for one pointer. `owner` points into `all`.
        let failed = unsafe {
            GetSecurityInfo(
                pipe.as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut all,
            )
        };
        if failed != 0 {
            return false;
        }
        let _all = Local(all);
        // SAFETY: Both are there until the end of this.
        !owner.is_null() && unsafe { EqualSid(owner, self.sid()) } != 0
    }
}

// --- In the window -------------------------------------------------------------

pub struct Listener {
    name: Vec<u16>,
    alone: Local,
    /// The one that the next guest comes to. There is always one, or the pipe would be gone.
    next: Mutex<OwnedHandle>,
}

// SAFETY: What Windows has made is only read, and can be read from every thread.
unsafe impl Send for Listener {}
// SAFETY: As above.
unsafe impl Sync for Listener {}

fn make(name: &[u16], alone: &Local, first: bool) -> Result<OwnedHandle> {
    let safety = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: alone.0,
        bInheritHandle: 0,
    };
    let first = if first {
        FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        0
    };
    // SAFETY: `name` ends with a zero, and `safety` is there until the end of this.
    owned(unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            ROOM,
            ROOM,
            0,
            &safety,
        )
    })
}

impl Listener {
    /// `None` if another window has this door.
    pub fn open(_: &Path, place: &Path) -> std::result::Result<Option<Self>, String> {
        let shown = |e: Error| format!("{}: {e}", place.display());
        let name = name_of(place);
        let alone = User::own().and_then(|user| user.alone()).map_err(shown)?;
        match make(&name, &alone, true) {
            Ok(next) => Ok(Some(Self {
                name,
                alone,
                next: Mutex::new(next),
            })),
            // Of this user or of somebody else, who may not know.
            Err(problem) if is(&problem, ERROR_ACCESS_DENIED) || is(&problem, ERROR_PIPE_BUSY) => {
                Ok(None)
            }
            Err(problem) => Err(shown(problem)),
        }
    }

    /// Waits until somebody comes.
    pub fn accept(&self) -> Result<Stream> {
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        let came = overlapped(&next, None, None, |to| {
            // SAFETY: `to` is there until it is over, see `overlapped`.
            unsafe { ConnectNamedPipe(next.as_raw_handle(), to) }
        });
        match came {
            // Somebody who has come and is gone again hangs up at the first word.
            Ok(_) => {}
            Err(problem) if is(&problem, ERROR_PIPE_CONNECTED) || is(&problem, ERROR_NO_DATA) => {}
            Err(problem) => return Err(problem),
        }
        let new = make(&self.name, &self.alone, false)?;
        Stream::new(std::mem::replace(&mut *next, new))
    }
}

/// Wakes up whoever waits in [`Listener::accept`]. The pipe is gone when nobody has it open.
pub fn close(place: &Path) {
    let _ = Stream::connect(place);
}

// --- Both sides ----------------------------------------------------------------

/// Starts something with an event of its own and waits until it is over. Gives how many bytes went.
/// It gives up when `gone` is set or the time is over.
fn overlapped(
    pipe: &OwnedHandle,
    gone: Option<&OwnedHandle>,
    patience: Option<Duration>,
    start: impl FnOnce(*mut OVERLAPPED) -> i32,
) -> Result<usize> {
    let done = event()?;
    let mut state = OVERLAPPED {
        hEvent: done.as_raw_handle(),
        ..OVERLAPPED::default()
    };
    // Windows writes to it until it is over, so this function does not return before that.
    let state: *mut OVERLAPPED = &mut state;
    if start(state) == 0 {
        let problem = Error::last_os_error();
        if !is(&problem, ERROR_IO_PENDING) {
            return Err(problem);
        }
    }
    let wait = patience.map_or(INFINITE, |time| {
        u32::try_from(time.as_millis()).unwrap_or(INFINITE - 1)
    });
    let events = [
        done.as_raw_handle(),
        gone.map_or(null_mut(), |gone| gone.as_raw_handle()),
    ];
    let count = if gone.is_some() { 2 } else { 1 };
    // SAFETY: The first `count` of `events` are events.
    let what = unsafe { WaitForMultipleObjects(count, events.as_ptr(), 0, wait) };
    let mut bytes = 0;
    if what != WAIT_OBJECT_0 {
        // SAFETY: `state` is of this pipe. After the second call nothing writes to it any more. It
        // may have been over in the meantime, and that is as good.
        unsafe {
            CancelIoEx(pipe.as_raw_handle(), state);
            GetOverlappedResult(pipe.as_raw_handle(), state, &mut bytes, 1);
        }
        return Err(match what {
            WAIT_TIMEOUT => ErrorKind::TimedOut.into(),
            _ => ErrorKind::ConnectionAborted.into(),
        });
    }
    // SAFETY: As above.
    match unsafe { GetOverlappedResult(pipe.as_raw_handle(), state, &mut bytes, 1) } {
        0 => Err(Error::last_os_error()),
        _ => Ok(bytes as usize),
    }
}

pub struct Stream {
    pipe: Arc<OwnedHandle>,
    /// Set when somebody here has hung up.
    gone: Arc<OwnedHandle>,
    patience: Cell<Option<Duration>>,
}

impl Stream {
    fn new(pipe: OwnedHandle) -> Result<Self> {
        Ok(Self {
            pipe: Arc::new(pipe),
            gone: Arc::new(event()?),
            patience: Cell::new(None),
        })
    }

    pub fn connect(place: &Path) -> Result<Self> {
        let name = name_of(place);
        let open = || {
            // SAFETY: `name` ends with a zero. Whoever made the pipe may ask who we are, but not act
            // in our name.
            owned(unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            })
        };
        let mut pipe = open();
        for _ in 0..5 {
            if !pipe.as_ref().is_err_and(|e| is(e, ERROR_PIPE_BUSY)) {
                break;
            }
            // SAFETY: `name` ends with a zero.
            unsafe { WaitNamedPipeW(name.as_ptr(), QUEUE) };
            pipe = open();
        }
        let pipe = pipe?;
        if !User::own()?.owns(&pipe) {
            let why = "the pipe belongs to somebody else";
            return Err(Error::new(ErrorKind::PermissionDenied, why));
        }
        Self::new(pipe)
    }

    /// The same way once more, for another thread.
    pub fn again(&self) -> Result<Self> {
        Ok(Self {
            pipe: Arc::clone(&self.pipe),
            gone: Arc::clone(&self.gone),
            patience: self.patience.clone(),
        })
    }

    /// How long reading may take. As long as it needs without a time.
    pub fn set_patience(&self, patience: Option<Duration>) -> Result<()> {
        self.patience.set(patience);
        Ok(())
    }

    /// Ends the talk on every thread here. The other side can read what it was told, and nothing
    /// after that.
    pub fn hang_up(&self) {
        // SAFETY: It is an event.
        unsafe { SetEvent(self.gone.as_raw_handle()) };
    }
}

impl Read for Stream {
    fn read(&mut self, to: &mut [u8]) -> Result<usize> {
        let room = u32::try_from(to.len()).unwrap_or(u32::MAX);
        let gone = Some(&*self.gone);
        let read = overlapped(&self.pipe, gone, self.patience.get(), |state| {
            // SAFETY: `to` has `room` bytes, and it and `state` are there until it is over.
            unsafe {
                let to = to.as_mut_ptr();
                ReadFile(self.pipe.as_raw_handle(), to, room, null_mut(), state)
            }
        });
        let over = |problem: &Error| {
            let ends = [
                ERROR_BROKEN_PIPE,
                ERROR_PIPE_NOT_CONNECTED,
                ERROR_HANDLE_EOF,
                ERROR_NO_DATA,
            ];
            problem.kind() == ErrorKind::ConnectionAborted || ends.iter().any(|&e| is(problem, e))
        };
        match read {
            Err(problem) if over(&problem) => Ok(0),
            read => read,
        }
    }
}

impl Write for Stream {
    fn write(&mut self, from: &[u8]) -> Result<usize> {
        let room = u32::try_from(from.len()).unwrap_or(u32::MAX);
        overlapped(&self.pipe, Some(&*self.gone), None, |state| {
            // SAFETY: `from` has `room` bytes, and it and `state` are there until it is over.
            unsafe {
                let from = from.as_ptr();
                WriteFile(self.pipe.as_raw_handle(), from, room, null_mut(), state)
            }
        })
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
