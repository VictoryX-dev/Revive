//! Keeps the runtime running when whoever reads its output goes away.
//!
//! The launcher (`revive.exe`) starts `revive-runtime.exe` with its stdout and
//! stderr on pipes it reads. When the launcher ends first, the next write to
//! such a pipe fails (`ERROR_NO_DATA`, os error 232), and `println!`,
//! `eprintln!` and the log's writer panic on it ("failed printing to
//! stdout"), which ends the game.
//!
//! [`install`], the first thing `main` does, puts a pipe of ours in front of
//! each standard handle that is a pipe: `SetStdHandle` points stdout and
//! stderr at our pipe's write end, and a thread copies what arrives to the
//! original pipe ([`relay`]). Once a write there fails, the thread reads on and
//! drops what it reads, so writers never see the error. A console or a file
//! (`revive.exe`'s detached start, `> file`) is left as it is.
//!
//! Rust's standard library looks the handle up with `GetStdHandle` on every
//! write to stdout or stderr (`std::sys::stdio::windows::write` calls
//! `get_handle` per write; checked in the source of 1.100 and by a test
//! program built with this repository's 1.98.1, whose `println!` and
//! `eprintln!` went to a pipe set with `SetStdHandle` after their first
//! use), so `print!`, `eprint!`
//! and the tracing writer (`vx_core::logging`, `std::io::stderr`) all go
//! through our pipe once `SetStdHandle` has run, wherever they were set up.
//!
//! When `main` returns, the [`Relay`] guard flushes stdout, points the
//! standard handles back at the originals, closes our write ends and waits
//! (at most [`FINISH_WAIT`]) until each thread has copied the rest, so the
//! last lines of a short command are not lost. A game run ends with
//! `TerminateProcess`, which ends the threads with it: what they had not
//! copied by then (normally nothing, as they copy at once) is lost.
//!
//! `VICTORYX_PIPE_RELAY=0` (or `off`, `false`, `no`) leaves the standard
//! handles as they are. Output, timing and the title are otherwise untouched.

use std::ffi::OsStr;
use std::io::{self, Read, Write};

/// The opt-out switch's name.
pub const SWITCH: &str = "VICTORYX_PIPE_RELAY";

/// Whether the relay is wanted for the switch's raw value: on when unset or
/// empty, off for `0`, `off`, `false` or `no` (any case, surrounding
/// whitespace ignored), on for anything else. Read before the log exists,
/// so an unknown word cannot be warned about; it keeps the default.
pub fn wanted(value: Option<&OsStr>) -> bool {
    let Some(value) = value else {
        return true;
    };
    !matches!(
        value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

/// What one [`relay`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Relayed {
    /// Bytes read from the input.
    pub read: u64,
    /// Bytes of whole reads written to the output before a write failed.
    pub written: u64,
    /// The first write error; everything read after it was dropped.
    pub write_failed: Option<io::ErrorKind>,
    /// A read error (other than an interruption) that ended the loop;
    /// `None` when it ended at the input's end.
    pub read_failed: Option<io::ErrorKind>,
}

/// Copy `input` to `output` until `input` ends. After the first write error
/// it keeps reading and drops what it reads, so whoever writes into `input`
/// never blocks on, or sees, the output's failure. It never panics. It
/// returns at the end of `input` (a read of 0 bytes; a Windows pipe whose
/// write ends are all closed reads so), or at a read error other than an
/// interruption, which is retried.
pub fn relay(input: &mut impl Read, output: &mut impl Write) -> Relayed {
    let mut buf = [0u8; 16 * 1024];
    let mut done = Relayed::default();
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => return done,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                done.read_failed = Some(e.kind());
                return done;
            }
        };
        done.read += n as u64;
        if done.write_failed.is_none() {
            match output.write_all(&buf[..n]) {
                Ok(()) => done.written += n as u64,
                Err(e) => done.write_failed = Some(e.kind()),
            }
        }
    }
}

/// The longest the [`Relay`] guard waits for its threads to copy the rest.
pub const FINISH_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(windows)]
pub use imp::install;

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::io::Write;
    use std::mem::ManuallyDrop;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::mpsc::{Receiver, sync_channel};
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;

    use super::{FINISH_WAIT, SWITCH, relay, wanted};

    /// Our pipe's buffer: room for a burst of lines while the thread copies.
    const PIPE_SIZE: u32 = 64 * 1024;

    /// One standard handle put behind our pipe.
    struct Route {
        std: STD_HANDLE,
        /// The original handle (a pipe), as an address so the guard is `Send`.
        original: usize,
        /// Our pipe's write end, the standard handle while the guard lives.
        ours: Option<OwnedHandle>,
        /// Told when the thread has copied everything (or given up reading).
        done: Receiver<()>,
    }

    /// The installed relays; dropping it puts the original handles back and
    /// lets the threads finish (see the module docs).
    pub struct Relay {
        routes: Vec<Route>,
    }

    /// Put each of stdout and stderr that is a pipe behind a pipe of ours
    /// (see the module docs). `None` when the switch is off or neither is a
    /// pipe. Call it before anything prints.
    pub fn install() -> Option<Relay> {
        if !wanted(std::env::var_os(SWITCH).as_deref()) {
            return None;
        }
        let routes: Vec<Route> = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .into_iter()
            .filter_map(route)
            .collect();
        (!routes.is_empty()).then_some(Relay { routes })
    }

    fn route(std: STD_HANDLE) -> Option<Route> {
        // SAFETY: reads the process's standard handle.
        let original: HANDLE = unsafe { GetStdHandle(std) };
        if original.is_null() || original == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: `original` is the process's standard handle, still open.
        if unsafe { GetFileType(original) } != FILE_TYPE_PIPE {
            return None;
        }
        let mut read: HANDLE = std::ptr::null_mut();
        let mut write: HANDLE = std::ptr::null_mut();
        // SAFETY: out-pointers to locals; no security attributes (the ends
        // are not inheritable).
        if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), PIPE_SIZE) } == 0 {
            return None;
        }
        // SAFETY: both ends were just made and are ours alone.
        let (read, write) = unsafe {
            (
                OwnedHandle::from_raw_handle(read),
                OwnedHandle::from_raw_handle(write),
            )
        };
        let original_addr = original as usize;
        let (tx, done) = sync_channel(1);
        let name = if std == STD_OUTPUT_HANDLE {
            "vx-stdout-relay"
        } else {
            "vx-stderr-relay"
        };
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut input = File::from(read);
                // SAFETY: the original standard handle stays open for the whole
                // process; `ManuallyDrop` keeps this `File` from closing it.
                let mut output =
                    ManuallyDrop::new(unsafe { File::from_raw_handle(original_addr as HANDLE) });
                let end = relay(&mut input, &mut *output);
                if end.read_failed.is_some() {
                    // Keep our read end open, so writers into it block when it
                    // is full rather than fail.
                    std::mem::forget(input);
                }
                let _ = tx.send(());
            });
        // A thread that could not start drops the read end with its closure.
        spawned.ok()?;
        // SAFETY: points the standard handle at our open write end.
        if unsafe { SetStdHandle(std, write.as_raw_handle()) } == 0 {
            // `write` closes here: the thread reads the end and stops.
            return None;
        }
        Some(Route {
            std,
            original: original_addr,
            ours: Some(write),
            done,
        })
    }

    impl Drop for Relay {
        fn drop(&mut self) {
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            for route in &self.routes {
                // SAFETY: puts back the handle the process started with.
                unsafe { SetStdHandle(route.std, route.original as HANDLE) };
            }
            for route in &mut self.routes {
                route.ours = None;
            }
            let until = Instant::now() + FINISH_WAIT;
            for route in &self.routes {
                let _ = route
                    .done
                    .recv_timeout(until.saturating_duration_since(Instant::now()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A writer that takes `room` bytes, then fails every write with `kind`.
    struct Failing {
        room: usize,
        got: Vec<u8>,
        kind: io::ErrorKind,
        fails: usize,
    }

    impl Write for Failing {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let take = buf.len().min(self.room - self.got.len());
            if take == 0 {
                self.fails += 1;
                return Err(io::Error::from(self.kind));
            }
            self.got.extend_from_slice(&buf[..take]);
            Ok(take)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A reader that hands out its bytes in small pieces, with an
    /// interruption between pieces, and counts how far it was read.
    struct Trickle {
        data: Vec<u8>,
        at: usize,
        piece: usize,
        interrupt: bool,
    }

    impl Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.interrupt = !self.interrupt;
            if self.interrupt {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let n = self.piece.min(buf.len()).min(self.data.len() - self.at);
            buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    fn bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn copies_everything_while_the_output_takes_it() {
        let data = bytes(100_000);
        let mut out = Vec::new();
        let end = relay(&mut Cursor::new(data.clone()), &mut out);
        assert_eq!(out, data);
        assert_eq!(
            end,
            Relayed {
                read: 100_000,
                written: 100_000,
                write_failed: None,
                read_failed: None
            }
        );
    }

    /// The launcher went away after `room` bytes: the pipe's `ERROR_NO_DATA`
    /// (`BrokenPipe` in Rust) must not stop the draining.
    #[test]
    fn keeps_draining_after_the_output_breaks() {
        for kind in [io::ErrorKind::BrokenPipe, io::ErrorKind::Other] {
            let data = bytes(200_000);
            let mut input = Trickle {
                data: data.clone(),
                at: 0,
                piece: 3_000,
                interrupt: false,
            };
            let mut out = Failing {
                room: 50_000,
                got: Vec::new(),
                kind,
                fails: 0,
            };
            let end = relay(&mut input, &mut out);
            assert_eq!(input.at, data.len(), "all input read");
            assert_eq!(end.read, data.len() as u64);
            assert_eq!(end.write_failed, Some(kind));
            assert_eq!(end.read_failed, None);
            assert_eq!(out.got, data[..50_000], "what fit came first and in order");
            assert_eq!(out.fails, 1, "no write is tried after the first failure");
            assert!(end.written <= 50_000);
        }
    }

    #[test]
    fn a_read_error_ends_the_loop_without_panicking() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            }
        }
        let end = relay(&mut Broken, &mut Vec::new());
        assert_eq!(end.read_failed, Some(io::ErrorKind::PermissionDenied));
        assert_eq!(end.read, 0);
    }

    #[test]
    fn switch_words() {
        assert!(wanted(None));
        for on in ["", " ", "1", "on", "yes", "TRUE", "auto"] {
            assert!(wanted(Some(OsStr::new(on))), "{on:?}");
        }
        for off in ["0", "off", "OFF", " no ", "false", "0 "] {
            assert!(!wanted(Some(OsStr::new(off))), "{off:?}");
        }
    }

    /// The real failure: a write to a Windows pipe whose reader is gone
    /// fails with `ERROR_NO_DATA` (232); the relay reads on to the end.
    #[cfg(windows)]
    #[test]
    fn drains_into_a_pipe_whose_reader_is_gone() {
        use std::fs::File;
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::{ERROR_NO_DATA, HANDLE};
        use windows_sys::Win32::System::Pipes::CreatePipe;

        let mut read: HANDLE = std::ptr::null_mut();
        let mut write: HANDLE = std::ptr::null_mut();
        // SAFETY: out-pointers to locals.
        assert_ne!(
            unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) },
            0
        );
        // SAFETY: both ends were just made and are ours alone.
        let (read, write) = unsafe {
            (
                OwnedHandle::from_raw_handle(read),
                OwnedHandle::from_raw_handle(write),
            )
        };
        drop(read);
        let mut gone = File::from(write);
        let err = gone.write(b"x").unwrap_err();
        assert_eq!(err.raw_os_error(), Some(ERROR_NO_DATA as i32));
        let data = bytes(300_000);
        let mut input = Cursor::new(data.clone());
        let end = relay(&mut input, &mut gone);
        assert_eq!(input.position(), data.len() as u64);
        assert_eq!(end.read, data.len() as u64);
        assert_eq!(end.written, 0);
        assert!(end.write_failed.is_some());
    }
}
