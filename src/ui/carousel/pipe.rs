//! The named pipe `magnolia_client.dll` talks to Magnolia through: one question and one answer at a time.
//!
//! There is one instance of it for as long as the [`Server`] lives: the DLL takes the pipe for a sign that Magnolia
//! is open, so it is never gone in between.

use crate::log;
use anyhow::{Context, Result};
use std::ffi::c_void;
use std::io::Error;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const LONGEST_QUESTION: usize = 64 * 1024;
/// How long the other side may take for its part.
const ANSWERS_IN_MS: u32 = 2_000;

const ERROR_BROKEN_PIPE: i32 = 109;
const ERROR_NO_DATA: i32 = 232;
const ERROR_MORE_DATA: i32 = 234;
const ERROR_PIPE_CONNECTED: i32 = 535;
const ERROR_IO_PENDING: i32 = 997;
const INFINITE: u32 = u32::MAX;

/// `OVERLAPPED`
#[repr(C)]
struct Overlapped {
    internal: [usize; 2],
    offset: [u32; 2],
    event: isize,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        open: u32,
        mode: u32,
        instances: u32,
        out_size: u32,
        in_size: u32,
        timeout: u32,
        security: *const c_void,
    ) -> isize;
    fn ConnectNamedPipe(pipe: isize, overlapped: *mut Overlapped) -> i32;
    fn DisconnectNamedPipe(pipe: isize) -> i32;
    fn CreateEventW(security: *const c_void, manual: i32, set: i32, name: *const u16) -> isize;
    fn SetEvent(event: isize) -> i32;
    fn WaitForMultipleObjects(count: u32, handles: *const isize, all: i32, ms: u32) -> u32;
    fn CancelIo(file: isize) -> i32;
    fn GetOverlappedResult(file: isize, overlapped: *mut Overlapped, done: *mut u32, wait: i32) -> i32;
    fn ReadFile(file: isize, data: *mut u8, size: u32, done: *mut u32, overlapped: *mut Overlapped) -> i32;
    fn WriteFile(file: isize, data: *const u8, size: u32, done: *mut u32, overlapped: *mut Overlapped) -> i32;
}

fn raw(handle: &OwnedHandle) -> isize {
    handle.as_raw_handle() as isize
}

fn last_error() -> i32 {
    Error::last_os_error().raw_os_error().unwrap_or_default()
}

fn new_event() -> Result<OwnedHandle> {
    // SAFETY: the handle is ours when there is one.
    unsafe {
        let event = CreateEventW(null(), 1, 0, null());
        if event == 0 {
            return Err(Error::last_os_error()).context("no event for the pipe");
        }
        Ok(OwnedHandle::from_raw_handle(event as _))
    }
}

/// Answers on the pipe until it is dropped.
pub(in crate::ui) struct Server {
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// The pipe `name` is there when this returns. `answer` gets each question.
    pub(super) fn start(name: &str, answer: impl Fn(&[u8]) -> Vec<u8> + Send + 'static) -> Result<Server> {
        let stop = Arc::new(new_event()?);
        let pipe = Pipe { handle: create(name)?, done: new_event()?, stop: stop.clone() };
        let thread = thread::spawn(move || pipe.serve(answer));
        Ok(Server { stop, thread: Some(thread) })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: the handle is open.
        unsafe { SetEvent(raw(&self.stop)) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn create(name: &str) -> Result<OwnedHandle> {
    /// In both directions, overlapped, and nobody else has a pipe of this name.
    const OPEN: u32 = 0x3 | 0x4000_0000 | 0x0008_0000;
    /// Whole messages, from this PC only.
    const MODE: u32 = 0x4 | 0x2 | 0x8;
    const INVALID: isize = -1;
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // One that was just closed is there for as long as a client has it open.
    let mut tries = 0;
    loop {
        // SAFETY: the name ends with a zero, and the handle is ours when there is one.
        unsafe {
            let pipe = CreateNamedPipeW(wide.as_ptr(), OPEN, MODE, 1, 4096, 4096, 0, null());
            if pipe != INVALID {
                return Ok(OwnedHandle::from_raw_handle(pipe as _));
            }
        }
        let e = Error::last_os_error();
        tries += 1;
        if tries == 20 {
            return Err(e).context("the pipe to the League client could not be opened");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Why nothing more was read or written.
#[derive(Debug)]
enum End {
    Stopped,
    /// With the error of Windows; 0 when the other side took too long.
    Failed(i32),
}

struct Pipe {
    handle: OwnedHandle,
    /// Set by Windows when what was started is done.
    done: OwnedHandle,
    stop: Arc<OwnedHandle>,
}

impl Pipe {
    fn serve(&self, answer: impl Fn(&[u8]) -> Vec<u8>) {
        loop {
            match self.connect() {
                Ok(()) => {
                    if self.read().and_then(|question| self.write(&answer(&question))).is_ok() {
                        // It closes its end once it has the answer; disconnected before, it would lose it.
                        let _ = self.read();
                    }
                }
                Err(End::Stopped) => return,
                // It was gone again already.
                Err(End::Failed(ERROR_NO_DATA)) => {}
                Err(End::Failed(e)) => {
                    log::warn(format!("pipe to the League client: {}", Error::from_raw_os_error(e)));
                    thread::sleep(Duration::from_millis(200));
                }
            }
            // SAFETY: the handle is open.
            unsafe { DisconnectNamedPipe(raw(&self.handle)) };
        }
    }

    fn connect(&self) -> Result<(), End> {
        // SAFETY: as `run` wants it.
        match self.run(INFINITE, |o| unsafe { ConnectNamedPipe(raw(&self.handle), o) }) {
            Ok(_) | Err(End::Failed(ERROR_PIPE_CONNECTED)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// One whole message.
    fn read(&self) -> Result<Vec<u8>, End> {
        let (mut message, mut part) = (Vec::new(), [0u8; 4096]);
        while message.len() < LONGEST_QUESTION {
            let (data, size) = (part.as_mut_ptr(), part.len() as u32);
            // SAFETY: as `run` wants it: `part` outlives the call.
            let (read, more) =
                self.run(ANSWERS_IN_MS, |o| unsafe { ReadFile(raw(&self.handle), data, size, null_mut(), o) })?;
            message.extend_from_slice(&part[..read]);
            if !more {
                return Ok(message);
            }
        }
        Err(End::Failed(ERROR_MORE_DATA))
    }

    fn write(&self, message: &[u8]) -> Result<(), End> {
        let (data, size) = (message.as_ptr(), message.len() as u32);
        // SAFETY: as `run` wants it: `message` outlives the call.
        self.run(ANSWERS_IN_MS, |o| unsafe { WriteFile(raw(&self.handle), data, size, null_mut(), o) }).map(|_| ())
    }

    /// Start something on the pipe and wait for it: how many bytes it moved, and whether the message has more.
    /// When it has not to be waited for any more it is cancelled, and over, before this returns: Windows writes
    /// into what it was given until then.
    fn run(&self, ms: u32, start: impl FnOnce(*mut Overlapped) -> i32) -> Result<(usize, bool), End> {
        let mut overlapped = Overlapped { internal: [0; 2], offset: [0; 2], event: raw(&self.done) };
        let o = &raw mut overlapped;
        let (mut moved, mut why) = (0, None);
        // SAFETY: the handles are open; `overlapped` lives until the operation is over.
        unsafe {
            if start(o) == 0 {
                match last_error() {
                    ERROR_IO_PENDING => {
                        // The stop first: with both set, the lower one is returned.
                        let either = [raw(&self.stop), raw(&self.done)];
                        why = match WaitForMultipleObjects(2, either.as_ptr(), 0, ms) {
                            0 => Some(End::Stopped),
                            1 => None,
                            _ => Some(End::Failed(0)),
                        };
                        if why.is_some() {
                            CancelIo(raw(&self.handle));
                        }
                    }
                    ERROR_MORE_DATA => {}
                    e => return Err(End::Failed(e)),
                }
            }
            let ok = GetOverlappedResult(raw(&self.handle), o, &mut moved, 1) != 0;
            let e = if ok { 0 } else { last_error() };
            match why {
                Some(end) => Err(end),
                None if ok || e == ERROR_MORE_DATA => Ok((moved as usize, !ok)),
                None => Err(End::Failed(if e == ERROR_BROKEN_PIPE { ERROR_NO_DATA } else { e })),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::time::Instant;

    fn name(what: &str) -> String {
        format!(r"\\.\pipe\MagnoliaTest_{what}_{}", std::process::id())
    }

    /// Open the pipe as the DLL does: it waits while another question is answered.
    fn open(name: &str) -> File {
        for _ in 0..500 {
            match OpenOptions::new().read(true).write(true).open(name) {
                Ok(pipe) => return pipe,
                // Busy. Missing, it would be taken for a Magnolia that was closed.
                Err(e) => assert_eq!(e.raw_os_error(), Some(231), "{e}"),
            }
            thread::sleep(Duration::from_millis(1));
        }
        panic!("the pipe stays busy");
    }

    fn ask(name: &str, question: &[u8]) -> Vec<u8> {
        let mut pipe = open(name);
        pipe.write_all(question).unwrap();
        let mut answer = vec![0; 32 * 1024];
        let n = pipe.read(&mut answer).unwrap();
        answer.truncate(n);
        answer
    }

    #[test]
    fn answers_and_is_never_gone() {
        let name = name("answers");
        let server = Server::start(&name, |q| q.iter().rev().copied().collect()).unwrap();
        for _ in 0..200 {
            assert_eq!(ask(&name, b"abc"), b"cba");
        }
        let long: Vec<u8> = (0..20_000u32).map(|n| n as u8).collect();
        assert_eq!(ask(&name, &long).len(), long.len());
        drop(server);
        assert!(OpenOptions::new().read(true).write(true).open(&name).is_err());
    }

    #[test]
    fn clients_that_misbehave_do_not_end_it() {
        let name = name("rude");
        let server = Server::start(&name, |q| q.to_vec()).unwrap();
        for _ in 0..50 {
            drop(open(&name)); // gone without a word
        }
        let mut unread = open(&name);
        unread.write_all(b"no interest in the answer").unwrap();
        drop(unread);
        open(&name).write_all(&vec![1; LONGEST_QUESTION + 1]).ok();
        assert_eq!(ask(&name, b"still there"), b"still there");
        // One that says nothing and does not go holds nobody up when it stops.
        let silent = open(&name);
        let since = Instant::now();
        drop(server);
        assert!(since.elapsed() < Duration::from_millis(500));
        drop(silent);
        Server::start(&name, |q| q.to_vec()).unwrap();
    }

    #[test]
    fn a_name_somebody_else_has_is_refused() {
        let name = name("taken");
        let _first = Server::start(&name, |q| q.to_vec()).unwrap();
        assert!(Server::start(&name, |q| q.to_vec()).is_err());
    }
}
