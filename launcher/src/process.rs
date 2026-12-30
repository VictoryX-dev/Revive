//! Child processes: started with the plan's environment (every inherited
//! `REVIVE_*` and legacy `VICTORYX_*` cleared, as the reference launch.ps1 does),
//! output streamed line by line, put in a job object so that a cancel ends the whole tree.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use crate::profile::PREFIX;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

pub fn no_wake() -> Wake {
    Arc::new(|| {})
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Line(String),
    /// The child ended with this code; its readers may still be collecting
    /// output held open by descendants it left behind.
    Exit(Option<i32>),
    /// The child ended and its readers finished: all output has been sent.
    OutputDone,
}

pub struct Running {
    pub rx: Receiver<Event>,
    pub discarded: Vec<String>,
    job: Arc<Job>,
    /// The game's process id, for its windows.
    pid: u32,
    /// Set when the process has ended.
    exited: Arc<std::sync::atomic::AtomicBool>,
}

/// How long [`Running::close`] gives the game to end by itself.
const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(8);

impl Running {
    /// Ends the process and everything it started.
    pub fn cancel(&self) {
        self.job.terminate();
    }

    /// Closes the game as its window's close button does (SC_CLOSE to its windows); if it has
    /// not ended after [`CLOSE_GRACE`], ends it and everything it started.
    pub fn close(&self) {
        close_windows_of(self.pid);
        let (job, exited) = (self.job.clone(), self.exited.clone());
        std::thread::spawn(move || {
            let until = std::time::Instant::now() + CLOSE_GRACE;
            while std::time::Instant::now() < until {
                if exited.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            job.terminate();
        });
    }
}

/// Sends what a window's close button sends (WM_SYSCOMMAND, SC_CLOSE) to every visible
/// top-level window of process `pid`. The runtime ends the title on that through the title's
/// own exit path; a bare WM_CLOSE it does not act on.
#[cfg(windows)]
fn close_windows_of(pid: u32) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SC_CLOSE, WM_SYSCOMMAND,
    };
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let mut owner = 0u32;
        // SAFETY: a window handle EnumWindows gave, and a u32 to write to.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner == lparam.0 as u32 && IsWindowVisible(hwnd).as_bool() {
                let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
            }
        }
        true.into()
    }
    // SAFETY: the callback only reads the window's owner and posts to it.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(pid as isize));
    }
}

#[cfg(not(windows))]
fn close_windows_of(_pid: u32) {}

/// Removes ANSI escape sequences (the runtime's log is coloured).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&d) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Legacy runtime variable prefix before the Project ReVIve rename: always cleared from
/// child processes so stale shell variables can never leak into `revive-runtime.exe`.
pub const LEGACY_PREFIX: &str = "VICTORYX_";

fn is_runtime_env_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with(PREFIX) || upper.starts_with(LEGACY_PREFIX)
}

/// Inherited `REVIVE_*` and `VICTORYX_*` names (case-insensitive): a child gets none of them,
/// only the plan's (which set the paths again), as the reference launch.ps1 clears them all.
pub fn inherited_to_clear() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| is_runtime_env_var(k))
        .collect()
}

pub struct Spec<'a> {
    pub program: &'a Path,
    pub args: &'a [String],
    pub workdir: Option<&'a Path>,
    pub env: &'a BTreeMap<String, String>,
    /// End the tree when the launcher exits (pre-build); a game keeps running.
    pub kill_on_close: bool,
    pub log_file: Option<PathBuf>,
}

#[cfg(windows)]
fn creation_flags_for(kill_on_close: bool) -> u32 {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // The game runs at high priority: measured through this launcher on the benchmark
    // scenes (Ryzen 7 7800X3D, RX 9070 XT, 4K FSR Quality, two runs each), 3-4 % more
    // frames a second on average with ray tracing on and off, and no worse 1 % lows.
    // The runtime automatically drops all background pipeline/cache worker threads to
    // THREAD_PRIORITY_IDLE inside HIGH_PRIORITY_CLASS so the desktop stays responsive.
    // Pre-build runs (`kill_on_close`) have no active gameplay and run at below-normal
    // process priority so they never compete with the user's desktop apps.
    const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    let priority = if kill_on_close {
        BELOW_NORMAL_PRIORITY_CLASS
    } else {
        HIGH_PRIORITY_CLASS
    };
    CREATE_NO_WINDOW | priority
}

fn build_command(spec: &Spec) -> (Command, Vec<String>) {
    let mut cmd = Command::new(spec.program);
    cmd.args(spec.args).stdin(Stdio::null());
    if let Some(w) = spec.workdir {
        cmd.current_dir(w);
    }
    let to_clear = inherited_to_clear();
    let discarded: Vec<String> = to_clear
        .iter()
        .filter(|k| !spec.env.keys().any(|sk| sk.eq_ignore_ascii_case(k)))
        .cloned()
        .collect();
    for k in &to_clear {
        cmd.env_remove(k);
    }
    cmd.envs(spec.env);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(creation_flags_for(spec.kill_on_close));
    }
    (cmd, discarded)
}

fn open_log(spec: &Spec) -> Option<std::fs::File> {
    let p = spec.log_file.as_ref()?;
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(p).ok()?;
    let _ = writeln!(
        f,
        "> {} {}  (in {})",
        spec.program.display(),
        spec.args.join(" "),
        spec.workdir.map_or("-".into(), |w| w.display().to_string())
    );
    for (k, v) in spec.env {
        let _ = writeln!(f, "  {k}={v}");
    }
    let _ = f.flush();
    Some(f)
}

pub fn spawn(spec: Spec, wake: Wake) -> anyhow::Result<Running> {
    let (mut cmd, discarded) = build_command(&spec);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("starting {}: {e}", spec.program.display()))?;
    let job = Arc::new(guard_child(&child, spec.kill_on_close));
    let (tx, rx) = channel();
    let log = open_log(&spec).map(|f| Arc::new(Mutex::new(f)));
    let pid = child.id();
    let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let exited_set = exited.clone();
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(reader(out, tx.clone(), log.clone(), wake.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(reader(err, tx.clone(), log.clone(), wake.clone()));
    }
    std::thread::spawn(move || {
        let status = child.wait().ok().and_then(|s| s.code());
        exited_set.store(true, std::sync::atomic::Ordering::Release);
        let _ = tx.send(Event::Exit(status));
        wake();
        for r in readers {
            let _ = r.join();
        }
        if let Some(log) = &log {
            let _ = writeln!(log.lock().unwrap(), "exit code: {status:?}");
        }
        let _ = tx.send(Event::OutputDone);
        wake();
    });
    Ok(Running { rx, discarded, job, pid, exited })
}

/// Starts the process detached and returns immediately, redirecting stdout and stderr
/// directly to `spec.log_file` (or null) so the caller can exit while the game runs.
pub fn spawn_detached(spec: Spec) -> anyhow::Result<Vec<String>> {
    let (mut cmd, discarded) = build_command(&spec);
    if let Some(mut f) = open_log(&spec) {
        if !discarded.is_empty() {
            let _ = writeln!(f, "Discarded inherited values for {}.", discarded.join(", "));
            let _ = f.flush();
        }
        if let Ok(err) = f.try_clone() {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::from(err));
        } else {
            cmd.stdout(Stdio::from(f)).stderr(Stdio::null());
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    let _child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("starting {}: {e}", spec.program.display()))?;
    Ok(discarded)
}

fn reader(
    pipe: impl Read + Send + 'static,
    tx: Sender<Event>,
    log: Option<Arc<Mutex<std::fs::File>>>,
    wake: Wake,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut r = BufReader::new(pipe);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buf);
                    for part in text.split(['\r', '\n']).filter(|p| !p.trim().is_empty()) {
                        let line = strip_ansi(part);
                        if let Some(log) = &log {
                            let _ = writeln!(log.lock().unwrap(), "{line}");
                        }
                        if tx.send(Event::Line(line)).is_err() {
                            return;
                        }
                    }
                    wake();
                }
            }
        }
    })
}

/// Runs a command to completion and returns its stdout + stderr (for the `--version` probe).
pub fn output(program: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(strip_ansi(&s))
}

// ---------------------------------------------------------------------------

/// Keep this guard in the supervisor until the child exits. Windows closes
/// its job handle even if the launcher exits before cancellation completes.
pub(crate) fn guard_child(child: &std::process::Child, kill_on_close: bool) -> Job {
    let job = Job::new(kill_on_close);
    job.assign(child);
    job
}

#[cfg(windows)]
pub(crate) struct Job(windows::Win32::Foundation::HANDLE);

// SAFETY: a job handle may be used from any thread.
#[cfg(windows)]
unsafe impl Send for Job {}
#[cfg(windows)]
unsafe impl Sync for Job {}

#[cfg(windows)]
impl Job {
    fn new(kill_on_close: bool) -> Self {
        use windows::Win32::System::JobObjects::*;
        // SAFETY: an unnamed job with default security; the limit structure is sized.
        unsafe {
            let Ok(h) = CreateJobObjectW(None, windows::core::PCWSTR::null()) else {
                return Job(windows::Win32::Foundation::HANDLE::default());
            };
            if kill_on_close {
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let _ = SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
            }
            Job(h)
        }
    }

    fn assign(&self, child: &std::process::Child) {
        use std::os::windows::io::AsRawHandle;
        if self.0.is_invalid() {
            return;
        }
        // SAFETY: both handles are live.
        unsafe {
            let _ = windows::Win32::System::JobObjects::AssignProcessToJobObject(
                self.0,
                windows::Win32::Foundation::HANDLE(child.as_raw_handle()),
            );
        }
    }

    fn terminate(&self) {
        if self.0.is_invalid() {
            return;
        }
        // SAFETY: a live job handle.
        unsafe {
            let _ = windows::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: closed once, here.
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(not(windows))]
pub(crate) struct Job;
#[cfg(not(windows))]
impl Job {
    fn new(_: bool) -> Self {
        Job
    }
    fn assign(&self, _: &std::process::Child) {}
    fn terminate(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    fn batch(name: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("revive-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p
    }

    #[cfg(windows)]
    fn collect(r: &Running) -> (Vec<String>, Option<i32>) {
        let mut lines = Vec::new();
        let mut code = None;
        loop {
            match r
                .rx
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("child timed out")
            {
                Event::Line(l) => lines.push(l),
                Event::Exit(c) => code = Some(c),
                Event::OutputDone => return (lines, code.flatten()),
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn streams_lines_sets_env_clears_inherited_and_reports_exit() {
        // SAFETY: names no other test reads or writes.
        unsafe {
            std::env::set_var("REVIVE_ZZ_INHERITED_TEST", "leak");
            std::env::set_var("VICTORYX_ZZ_INHERITED_TEST", "legacy-leak");
            std::env::set_var("victoryx_zz_lower_test", "legacy-lower");
        }
        let p = batch(
            "echo.cmd",
            "@echo off\r\necho hello\r\necho in=[%REVIVE_ZZ_INHERITED_TEST%]\r\necho vx=[%VICTORYX_ZZ_INHERITED_TEST%]\r\necho vxl=[%victoryx_zz_lower_test%]\r\necho set=[%REVIVE_TRAINER%]\r\nexit /b 3\r\n",
        );
        let mut env = BTreeMap::new();
        env.insert("REVIVE_TRAINER".to_owned(), "1".to_owned());
        let log = p.with_extension("log");
        let r = spawn(
            Spec {
                program: &p,
                args: &[],
                workdir: None,
                env: &env,
                kill_on_close: true,
                log_file: Some(log.clone()),
            },
            no_wake(),
        )
        .unwrap();
        assert!(r.discarded.iter().any(|k| k.eq_ignore_ascii_case("REVIVE_ZZ_INHERITED_TEST")));
        assert!(r.discarded.iter().any(|k| k.eq_ignore_ascii_case("VICTORYX_ZZ_INHERITED_TEST")));
        assert!(r.discarded.iter().any(|k| k.eq_ignore_ascii_case("victoryx_zz_lower_test")));
        let (lines, code) = collect(&r);
        assert_eq!(code, Some(3));
        assert_eq!(lines, vec!["hello", "in=[]", "vx=[]", "vxl=[]", "set=[1]"]);
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("set=[1]") && logged.contains("exit code: Some(3)"));
    }

    #[cfg(windows)]
    #[test]
    fn cancel_ends_the_tree() {
        let p = batch(
            "wait.cmd",
            "@echo off\r\necho started\r\nping -n 30 127.0.0.1 >nul\r\necho never\r\n",
        );
        let env = BTreeMap::new();
        let r = spawn(
            Spec {
                program: &p,
                args: &[],
                workdir: None,
                env: &env,
                kill_on_close: true,
                log_file: None,
            },
            no_wake(),
        )
        .unwrap();
        assert_eq!(
            r.rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(),
            Event::Line("started".into())
        );
        let t = std::time::Instant::now();
        r.cancel();
        let (lines, _) = collect(&r);
        assert!(!lines.contains(&"never".to_owned()));
        assert!(t.elapsed().as_secs() < 10);
    }

    #[cfg(windows)]
    #[test]
    fn spawn_detached_sets_env_clears_inherited_and_writes_log() {
        // SAFETY: a name no other test reads or writes.
        unsafe { std::env::set_var("REVIVE_ZZ_DETACHED_TEST", "leak") };
        let marker = batch("detached.done", "");
        let _ = std::fs::remove_file(&marker);
        let p = batch(
            "detached.cmd",
            &format!(
                "@echo off\r\necho detached-ok\r\necho in=[%REVIVE_ZZ_DETACHED_TEST%]\r\necho set=[%REVIVE_TRAINER%]\r\necho done>\"{}\"\r\n",
                marker.display()
            ),
        );
        let mut env = BTreeMap::new();
        env.insert("REVIVE_TRAINER".to_owned(), "1".to_owned());
        let log = p.with_extension("log");
        let _ = std::fs::remove_file(&log);
        let discarded = spawn_detached(Spec {
            program: &p,
            args: &[],
            workdir: None,
            env: &env,
            kill_on_close: false,
            log_file: Some(log.clone()),
        })
        .unwrap();
        assert!(discarded.contains(&"REVIVE_ZZ_DETACHED_TEST".to_owned()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(marker.exists(), "detached child did not finish in time");
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("detached-ok"), "{logged}");
        assert!(logged.contains("in=[]"), "{logged}");
        assert!(logged.contains("set=[1]"), "{logged}");
    }

    #[cfg(windows)]
    #[test]
    fn creation_flags_lower_priority_for_prebuild_only() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        assert_eq!(creation_flags_for(false), CREATE_NO_WINDOW | HIGH_PRIORITY_CLASS);
        assert_eq!(creation_flags_for(true), CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }

    #[test]
    fn ansi_is_stripped() {
        assert_eq!(
            strip_ansi("\u{1b}[2m2026\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m x"),
            "2026  INFO x"
        );
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[cfg(windows)]
    #[test]
    fn exit_is_reported_before_a_descendant_releases_the_pipe() {
        // The child exits at once with 17; a descendant it started keeps the
        // inherited stdout open for about a second and then writes a late line.
        let p = batch(
            "early.cmd",
            "@echo off\r\nstart /b cmd /c \"ping -n 2 127.0.0.1 >nul & echo late\"\r\necho early\r\nexit /b 17\r\n",
        );
        let env = BTreeMap::new();
        let r = spawn(
            Spec {
                program: &p,
                args: &[],
                workdir: None,
                env: &env,
                kill_on_close: true,
                log_file: None,
            },
            no_wake(),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut lines = Vec::new();
        let mut exit_code = None;
        let mut exit_at = None;
        let mut late_at = None;
        while (exit_at.is_none() || late_at.is_none()) && std::time::Instant::now() < deadline {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match r.rx.recv_timeout(left) {
                Ok(Event::Line(l)) => {
                    if l == "late" {
                        late_at = Some(std::time::Instant::now());
                    }
                    lines.push(l);
                }
                Ok(Event::Exit(c)) => {
                    exit_code = Some(c);
                    exit_at = Some(std::time::Instant::now());
                }
                Ok(_) => break,
                Err(_) => break,
            }
        }
        assert!(lines.contains(&"early".to_owned()), "{lines:?}");
        assert_eq!(exit_code, Some(Some(17)), "exit code: {exit_code:?}, lines: {lines:?}");
        let exit_at = exit_at.expect("Exit was never reported");
        let late_at = late_at.expect("the late line never arrived");
        assert!(
            exit_at <= late_at,
            "Exit was reported {:?} after the descendant's late line",
            exit_at.saturating_duration_since(late_at)
        );
        let held = late_at.saturating_duration_since(exit_at);
        assert!(
            held >= std::time::Duration::from_millis(300),
            "the descendant released the pipe before Exit (held {held:?})"
        );
    }
}
