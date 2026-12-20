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
//! `finish` flushes stdout, points the standard handles back at the
//! originals, closes our write ends and waits until each thread has copied
//! the rest, so the last lines are not lost. It runs when `main` returns (the
//! `Guard`, waiting at most [`FINISH_WAIT`]), before clap prints and ends
//! the process (`--version`, `--help`, a wrong argument), and, through
//! `vx_core::stdio::finish` (at most `vx_core::stdio::EXIT_WAIT`), before
//! the library crates end the process themselves. It holds stdout's and
//! stderr's locks while it swaps the handles, so no writer of the standard
//! library is between looking our handle up and writing to it. Where the
//! original's reader has gone (a write there failed), it leaves that handle
//! on our pipe, which the thread keeps draining: a later print must not
//! panic on the dead original. A game run otherwise ends with
//! `TerminateProcess`, which ends the threads with it.
//!
//! A child started while the relay is in place would inherit our pipe, which
//! nobody reads once this process has ended; `vx_core::stdio::give_originals`
//! gives it the original handles instead (the F10 restart, the relaunch).
//!
//! `VICTORYX_PIPE_RELAY=0` (or `off`, `false`, `no`) leaves the standard
//! handles as they are. Output, timing and the title are otherwise untouched.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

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
/// it sets `broken` and keeps reading, dropping what it reads, so whoever
/// writes into `input` never blocks on, or sees, the output's failure. It
/// never panics. It returns at the end of `input` (a read of 0 bytes; a
/// Windows pipe whose write ends are all closed reads so), or at a read error
/// other than an interruption, which is retried.
pub fn relay(input: &mut impl Read, output: &mut impl Write, broken: &AtomicBool) -> Relayed {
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
                Err(e) => {
                    done.write_failed = Some(e.kind());
                    broken.store(true, Ordering::Release);
                }
            }
        }
    }
}

/// The longest the guard `install` returns waits for the threads to copy the rest.
pub const FINISH_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a thread whose read failed waits before it reads again.
pub const READ_RETRY: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(windows)]
pub use imp::install;

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::io::Write;
    use std::mem::ManuallyDrop;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, sync_channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;

    use super::{FINISH_WAIT, READ_RETRY, SWITCH, relay, wanted};

    /// Our pipe's buffer: room for a burst of lines while the thread copies.
    const PIPE_SIZE: u32 = 64 * 1024;

    /// One standard handle put behind our pipe.
    struct Route {
        std: STD_HANDLE,
        /// The original handle (a pipe), as an address so the routes are `Send`.
        original: usize,
        /// Our pipe's write end, the standard handle while the relay is on.
        ours: Option<OwnedHandle>,
        /// Told when the thread has copied everything.
        done: Receiver<()>,
        /// Set by the thread when a write to the original failed: its reader
        /// has gone.
        broken: Arc<AtomicBool>,
    }

    /// The installed routes, until [`finish`] takes them.
    static ROUTES: Mutex<Vec<Route>> = Mutex::new(Vec::new());

    /// Ends the relay when `main` returns (see [`finish`]).
    pub struct Guard(());

    impl Drop for Guard {
        fn drop(&mut self) {
            finish(FINISH_WAIT);
        }
    }

    /// Put each of stdout and stderr that is a pipe behind a pipe of ours
    /// (see the module docs). `None` when the switch is off or neither is a
    /// pipe. Call it before anything prints.
    pub fn install() -> Option<Guard> {
        if !wanted(std::env::var_os(SWITCH).as_deref()) {
            return None;
        }
        let routes: Vec<Route> = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .into_iter()
            .filter_map(route)
            .collect();
        if routes.is_empty() {
            return None;
        }
        let original = |std: STD_HANDLE| routes.iter().find(|r| r.std == std).map(|r| r.original);
        vx_core::stdio::set_relay(
            original(STD_OUTPUT_HANDLE),
            original(STD_ERROR_HANDLE),
            finish,
        );
        *ROUTES.lock().unwrap_or_else(|e| e.into_inner()) = routes;
        Some(Guard(()))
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
        let broken = Arc::new(AtomicBool::new(false));
        let thread_broken = Arc::clone(&broken);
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
                loop {
                    let end = if thread_broken.load(Ordering::Acquire) {
                        relay(&mut input, &mut std::io::sink(), &thread_broken)
                    } else {
                        relay(&mut input, &mut *output, &thread_broken)
                    };
                    if end.read_failed.is_none() {
                        break;
                    }
                    // A failed read (not seen in practice: a pipe whose
                    // writers are gone reads as its end) must not leave
                    // writers blocked on a full pipe: read again.
                    std::thread::sleep(READ_RETRY);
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
            broken,
        })
    }

    /// Ends the relay (see the module docs); waits at most `wait` for the
    /// threads. The first call does the work, later ones (and calls without
    /// a relay) return at once; a call made while another runs waits for it.
    pub fn finish(wait: Duration) {
        let mut routes = ROUTES.lock().unwrap_or_else(|e| e.into_inner());
        if routes.is_empty() {
            return;
        }
        let routes = std::mem::take(&mut *routes);
        // Held to the end: no writer of the standard library is between
        // looking up our handle and writing to it while it is swapped and
        // closed, and later lines come after the copied ones.
        let stdout = std::io::stdout();
        let mut stdout = stdout.lock();
        let _ = stdout.flush();
        let stderr = std::io::stderr();
        let mut stderr = stderr.lock();
        let _ = stderr.flush();
        let until = Instant::now() + wait;
        let mut waiting = Vec::new();
        for mut route in routes {
            if route.broken.load(Ordering::Acquire) {
                // The original's reader has gone: writers stay on our pipe,
                // which the thread keeps draining, so none panics on it.
                std::mem::forget(route.ours.take());
                continue;
            }
            // SAFETY: puts back the handle the process started with.
            unsafe { SetStdHandle(route.std, route.original as HANDLE) };
            route.ours = None;
            waiting.push(route.done);
        }
        for done in waiting {
            let _ = done.recv_timeout(until.saturating_duration_since(Instant::now()));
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
        let broken = AtomicBool::new(false);
        let end = relay(&mut Cursor::new(data.clone()), &mut out, &broken);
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
        assert!(!broken.load(Ordering::Acquire));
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
            let broken = AtomicBool::new(false);
            let end = relay(&mut input, &mut out, &broken);
            assert_eq!(input.at, data.len(), "all input read");
            assert_eq!(end.read, data.len() as u64);
            assert_eq!(end.write_failed, Some(kind));
            assert_eq!(end.read_failed, None);
            assert_eq!(out.got, data[..50_000], "what fit came first and in order");
            assert_eq!(out.fails, 1, "no write is tried after the first failure");
            assert!(end.written <= 50_000);
            assert!(broken.load(Ordering::Acquire), "the failure is told");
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
        let broken = AtomicBool::new(false);
        let end = relay(&mut Broken, &mut Vec::new(), &broken);
        assert_eq!(end.read_failed, Some(io::ErrorKind::PermissionDenied));
        assert_eq!(end.read, 0);
        assert!(
            !broken.load(Ordering::Acquire),
            "a read error is not a broken output"
        );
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
        let broken = AtomicBool::new(false);
        let end = relay(&mut input, &mut gone, &broken);
        assert_eq!(input.position(), data.len() as u64);
        assert_eq!(end.read, data.len() as u64);
        assert_eq!(end.written, 0);
        assert!(end.write_failed.is_some());
        assert!(broken.load(Ordering::Acquire));
    }

    /// Set in the child processes of [`a_line_before_an_exit_and_a_child_outliving_us_arrive`]:
    /// which part to play.
    #[cfg(windows)]
    const PROBE: &str = "VICTORYX_PIPE_RELAY_PROBE";

    /// This test binary run as a child of the test, playing `part`, with its
    /// stdout and stderr on pipes the test reads to their end.
    #[cfg(windows)]
    fn run_probe(part: &str) -> std::process::Output {
        std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "pipe_relay::tests::a_line_before_an_exit_and_a_child_outliving_us_arrive",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(PROBE, part)
            .env_remove(SWITCH)
            .output()
            .expect("the probe starts")
    }

    /// End to end, in child processes: with the relay installed, a line
    /// written just before `std::process::exit` arrives (the relay is
    /// finished first, as the runtime's own exits do), and so does the line
    /// of a child started with `give_originals` that writes after we have
    /// ended (the F10 restart, the relaunch).
    #[cfg(windows)]
    #[test]
    fn a_line_before_an_exit_and_a_child_outliving_us_arrive() {
        match std::env::var(PROBE).as_deref() {
            Ok("parent") => {
                let guard = install();
                assert!(guard.is_some(), "stdout and stderr are pipes here");
                let mut child =
                    std::process::Command::new(std::env::current_exe().expect("this test binary"));
                child
                    .args([
                        "--exact",
                        "pipe_relay::tests::a_line_before_an_exit_and_a_child_outliving_us_arrive",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env(PROBE, "child")
                    .env(SWITCH, "0");
                vx_core::stdio::give_originals(&mut child);
                child.spawn().expect("the grandchild starts");
                println!("probe: parent's last line");
                eprintln!("probe: parent's last error line");
                vx_core::stdio::finish();
                std::process::exit(0);
            }
            Ok("child") => {
                // Writes once the parent has surely ended.
                std::thread::sleep(std::time::Duration::from_millis(300));
                println!("probe: child's line");
                eprintln!("probe: child's error line");
                std::process::exit(0);
            }
            _ => {}
        }
        for _ in 0..5 {
            let out = run_probe("parent");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{stdout}\n{stderr}");
            for line in ["probe: parent's last line", "probe: child's line"] {
                assert!(
                    stdout.contains(line),
                    "{line:?} missing:\n{stdout}\n{stderr}"
                );
            }
            for line in [
                "probe: parent's last error line",
                "probe: child's error line",
            ] {
                assert!(
                    stderr.contains(line),
                    "{line:?} missing:\n{stdout}\n{stderr}"
                );
            }
        }
    }
}
