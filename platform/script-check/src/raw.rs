//! The C interface of `shim.cpp` and how its answers are read.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::NonNull;

use crate::{Place, Range};

#[repr(C)]
struct Text<'a> {
    data: *const u8,
    size: usize,
    lives: PhantomData<&'a str>,
}

impl<'a> From<&'a str> for Text<'a> {
    fn from(text: &'a str) -> Self {
        Self {
            data: text.as_ptr(),
            size: text.len(),
            lives: PhantomData,
        }
    }
}

type Put = unsafe extern "C" fn(to: *mut c_void, text: *const u8, size: usize);
type Resolve = unsafe extern "C" fn(
    from: *const u8,
    from_size: usize,
    path: *const u8,
    path_size: usize,
    to: *mut c_void,
    put: Put,
);

unsafe extern "C" {
    fn script_check_new(
        api: Text<'_>,
        removed: Text<'_>,
        hooks: Text<'_>,
        resolve: Resolve,
        to: *mut c_void,
        put: Put,
    ) -> *mut c_void;
    fn script_check_free(checker: *mut c_void);
    fn script_check_token(checker: *mut c_void) -> *mut c_void;
    fn script_check_cancel(token: *mut c_void);
    fn script_check_token_free(token: *mut c_void);
    fn script_check_file(
        checker: *mut c_void,
        kind: u32,
        name: Text<'_>,
        text: Text<'_>,
        there: bool,
        to: *mut c_void,
        put: Put,
    );
    fn script_check_dirty(checker: *mut c_void, to: *mut c_void, put: Put);
    fn script_check_run(
        checker: *mut c_void,
        name: Text<'_>,
        seconds: f64,
        to: *mut c_void,
        put: Put,
    );
    fn script_check_ask(
        checker: *mut c_void,
        question: u32,
        name: Text<'_>,
        line: u32,
        column: u32,
        more: Text<'_>,
        to: *mut c_void,
        put: Put,
    );
    fn script_check_globals(checker: *mut c_void, to: *mut c_void, put: Put);
}

/// What can be asked about a place in a script.
#[derive(Clone, Copy)]
#[repr(u32)]
pub enum Question {
    Complete = 0,
    Hover = 1,
    Signature = 2,
    Definition = 3,
    Uses = 4,
    Rename = 5,
}

/// SAFETY of calling it: `text` has to be readable for `size` bytes, and `to` a `Vec<u8>`.
unsafe extern "C" fn put_bytes(to: *mut c_void, text: *const u8, size: usize) {
    if size > 0 {
        // SAFETY: the caller says so, and `call` below hands in nothing else than its own vector.
        unsafe { (*to.cast::<Vec<u8>>()).extend_from_slice(std::slice::from_raw_parts(text, size)) }
    }
}

/// SAFETY of calling it: both texts have to be readable for their sizes, and `put` has to accept `to`.
unsafe extern "C" fn resolve(
    from: *const u8,
    from_size: usize,
    path: *const u8,
    path_size: usize,
    to: *mut c_void,
    put: Put,
) {
    let text = |data: *const u8, size: usize| {
        if size == 0 {
            return String::new();
        }
        // SAFETY: the caller says that they are readable.
        let bytes = unsafe { std::slice::from_raw_parts(data, size) };
        String::from_utf8_lossy(bytes).into_owned()
    };
    let (from, path) = (text(from, from_size), text(path, path_size));
    if let Some(found) = game_script::required_path(&from, &path) {
        // SAFETY: the caller says that `put` accepts `to`, and it copies the text.
        unsafe { put(to, found.as_ptr(), found.len()) }
    }
}

/// Collects the answer of a call. An error is an exception of the checker.
fn call(run: impl FnOnce(*mut c_void, Put)) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    run((&raw mut bytes).cast(), put_bytes);
    let mut read = Reader::new(&bytes);
    match read.number() {
        1 => Ok(bytes.split_off(4)),
        _ => Err(read.text()),
    }
}

/// Stops a check that is running, from another thread.
pub struct Token(NonNull<c_void>);

// SAFETY: it is a shared pointer of its own to an atomic value.
unsafe impl Send for Token {}
// SAFETY: as above, `cancel` only stores into the atomic value.
unsafe impl Sync for Token {}

impl Token {
    pub fn cancel(&self) {
        // SAFETY: the pointer came from `script_check_token` and is freed only in `drop`.
        unsafe { script_check_cancel(self.0.as_ptr()) }
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: as above, and nobody can use it after this.
        unsafe { script_check_token_free(self.0.as_ptr()) }
    }
}

/// The type checker with its scripts. It stays on the thread that made it.
pub struct Raw(NonNull<c_void>);

impl Raw {
    pub fn new(api: &str, removed: &str, hooks: &str) -> Result<Self, String> {
        let mut made = std::ptr::null_mut();
        call(|to, put| {
            // SAFETY: the texts live for the whole call, which keeps none of them.
            made = unsafe {
                script_check_new(api.into(), removed.into(), hooks.into(), resolve, to, put)
            };
        })?;
        NonNull::new(made)
            .map(Self)
            .ok_or_else(|| "the script checker did not start".to_owned())
    }

    pub fn token(&self) -> Token {
        // SAFETY: the checker lives as long as `self`.
        let token = unsafe { script_check_token(self.0.as_ptr()) };
        Token(NonNull::new(token).expect("`new` never returns null"))
    }

    /// Adds, changes or removes a script, or the settings of a folder. Returns what is wrong with
    /// settings.
    pub fn file(
        &mut self,
        settings: bool,
        name: &str,
        text: Option<&str>,
    ) -> Result<Option<String>, String> {
        let bytes = call(|to, put| {
            let there = text.is_some();
            let text = text.unwrap_or_default().into();
            let kind = u32::from(settings);
            // SAFETY: the checker lives as long as `self`, and copies the texts.
            unsafe { script_check_file(self.0.as_ptr(), kind, name.into(), text, there, to, put) }
        })?;
        let mut read = Reader::new(&bytes);
        Ok((!read.is_empty()).then(|| read.text()))
    }

    pub fn dirty(&self) -> Result<Vec<String>, String> {
        let bytes = call(|to, put| {
            // SAFETY: the checker lives as long as `self`.
            unsafe { script_check_dirty(self.0.as_ptr(), to, put) }
        })?;
        let mut read = Reader::new(&bytes);
        Ok(read.list(Reader::text))
    }

    pub fn run(&mut self, name: &str, seconds: f64) -> Result<Vec<u8>, String> {
        call(|to, put| {
            // SAFETY: the checker lives as long as `self`, and copies the name.
            unsafe { script_check_run(self.0.as_ptr(), name.into(), seconds, to, put) }
        })
    }

    pub fn ask(
        &mut self,
        question: Question,
        name: &str,
        at: Place,
        more: &str,
    ) -> Result<Vec<u8>, String> {
        call(|to, put| {
            let (line, column) = (at.line, at.column);
            let checker = self.0.as_ptr();
            // SAFETY: the checker lives as long as `self`, and copies the texts.
            unsafe {
                script_check_ask(
                    checker,
                    question as u32,
                    name.into(),
                    line,
                    column,
                    more.into(),
                    to,
                    put,
                );
            }
        })
    }

    pub fn globals(&self) -> Result<Vec<String>, String> {
        let bytes = call(|to, put| {
            // SAFETY: the checker lives as long as `self`.
            unsafe { script_check_globals(self.0.as_ptr(), to, put) }
        })?;
        Ok(Reader::new(&bytes).list(Reader::text))
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: it came from `script_check_new`, and nobody can use it after this.
        unsafe { script_check_free(self.0.as_ptr()) }
    }
}

/// Reads an answer. Where it ends too early, numbers are 0 and texts empty.
pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn number(&mut self) -> u32 {
        match self.0.split_first_chunk::<4>() {
            Some((number, rest)) => {
                self.0 = rest;
                u32::from_ne_bytes(*number)
            }
            None => {
                self.0 = &[];
                0
            }
        }
    }

    pub fn text(&mut self) -> String {
        let size = (self.number() as usize).min(self.0.len());
        let (text, rest) = self.0.split_at(size);
        self.0 = rest;
        String::from_utf8_lossy(text).into_owned()
    }

    pub fn range(&mut self) -> Range {
        let mut place = || Place {
            line: self.number(),
            column: self.number(),
        };
        Range {
            start: place(),
            end: place(),
        }
    }

    pub fn list<T>(&mut self, mut one: impl FnMut(&mut Self) -> T) -> Vec<T> {
        let count = self.number();
        let mut list = Vec::new();
        for _ in 0..count {
            if self.is_empty() {
                break;
            }
            list.push(one(self));
        }
        list
    }
}
