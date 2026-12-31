//! Updates from GitHub: the newest release of VictoryX-dev/Revive (the project's repository;
//! GitHub redirects its earlier name) that carries a Windows Installer (`ReVIve-AMD-...-<commit>.msi`, or
//! `VictoryX-AMD-...-<commit>.msi` from before the rename), compared by commit with this build's
//! (`REVIVE_COMMIT`, set by package.ps1). The MSI is downloaded into the temp folder and
//! handed to a detached helper that waits for this launcher to close, runs `msiexec /i <msi>
//! /qb INSTALLFOLDER=<this launcher's folder>`, and starts the updated launcher on success.
//!
//! HTTP is Windows' own (WinHTTP: the system's proxy settings and certificates, redirects
//! followed); no HTTP crate.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};

use crate::process::Wake;

const RELEASES: &str = "https://api.github.com/repos/VictoryX-dev/Revive/releases?per_page=10";

/// A release with an installer.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    pub setup_name: String,
    pub url: String,
    pub size: u64,
    /// The short commit in the installer's name.
    pub commit: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Checking,
    UpToDate,
    /// A build that does not know its commit (built outside package.ps1): nothing to compare.
    DeveloperBuild,
    Available(Release),
    Downloading {
        release: Release,
        done: u64,
    },
    /// Downloaded: the Setup was started and the launcher should close.
    Started,
    Failed(String),
}

/// This build's commit, as package.ps1 gave it.
pub fn own_commit() -> Option<&'static str> {
    option_env!("REVIVE_COMMIT").filter(|c| !c.is_empty())
}

/// This build's version tag, as package.ps1 gave it (falling back to Cargo's package version).
pub fn own_version() -> Option<&'static str> {
    option_env!("REVIVE_VERSION")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            option_env!("CARGO_PKG_VERSION")
                .map(str::trim)
                .filter(|v| !v.is_empty())
        })
}

/// The installers' names, preferred first: ReVIve's, then VictoryX's (the releases before the
/// rename, and a release that carries both for the launchers that know only the old name).
const SETUP_PREFIXES: [&str; 2] = ["revive-amd-", "victoryx-amd-"];

/// The newest release with an MSI installer, from the API's list (newest first).
pub fn newest(releases: &serde_json::Value) -> Option<Release> {
    releases
        .as_array()?
        .iter()
        .filter(|r| r["draft"] != true)
        .find_map(|r| {
            let setups: Vec<Release> = r["assets"]
                .as_array()?
                .iter()
                .filter_map(|a| {
                    let name = a["name"].as_str()?;
                    if name.contains("-diagnostic-") {
                        return None;
                    }
                    let stem = name.strip_suffix(".msi")?;
                    let commit = stem.rsplit_once('-')?.1;
                    (commit.len() >= 7 && commit.chars().all(|c| c.is_ascii_hexdigit())).then(|| Release {
                        tag: r["tag_name"].as_str().unwrap_or_default().to_owned(),
                        setup_name: name.to_owned(),
                        url: a["browser_download_url"].as_str().unwrap_or_default().to_owned(),
                        size: a["size"].as_u64().unwrap_or_default(),
                        commit: commit.to_owned(),
                    })
                })
                .collect();
            SETUP_PREFIXES.iter().find_map(|prefix| {
                setups
                    .iter()
                    .find(|s| s.setup_name.to_ascii_lowercase().starts_with(prefix))
                    .cloned()
            })
        })
}

/// Whether `release` is this build (the same commit, either written shorter).
pub fn is_this_build(release: &Release, own: &str) -> bool {
    let (a, b) = (release.commit.to_ascii_lowercase(), own.to_ascii_lowercase());
    !a.is_empty() && !b.is_empty() && (a.starts_with(&b) || b.starts_with(&a))
}

fn setup_version_stem(setup_name: &str) -> Option<&str> {
    let name = setup_name.trim();
    let stem = if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".msi") {
        &name[..name.len() - 4]
    } else {
        name
    };
    let lower = stem.to_ascii_lowercase();
    SETUP_PREFIXES
        .iter()
        .find_map(|prefix| lower.starts_with(prefix).then(|| &stem[prefix.len()..]))
}

/// Parses `[v]dev-YYYY.MM.DD-<run>[-<sha>]` into `(year, month, day, run)`.
fn parse_dev_build(s: &str) -> Option<(u32, u32, u32, u64)> {
    let s = s.trim();
    let s = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
    if s.len() < 4 || !s[..4].eq_ignore_ascii_case("dev-") {
        return None;
    }
    let rest = &s[4..];
    let mut parts = rest.split('-');
    let date = parts.next()?;
    let run_s = parts.next()?;
    if let Some(sha) = parts.next()
        && (sha.is_empty() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || parts.next().is_some())
    {
        return None;
    }
    let mut dparts = date.split('.');
    let (year_s, month_s, day_s) = (dparts.next()?, dparts.next()?, dparts.next()?);
    if dparts.next().is_some()
        || year_s.len() != 4
        || !year_s.bytes().all(|b| b.is_ascii_digit())
        || month_s.is_empty()
        || month_s.len() > 2
        || !month_s.bytes().all(|b| b.is_ascii_digit())
        || day_s.is_empty()
        || day_s.len() > 2
        || !day_s.bytes().all(|b| b.is_ascii_digit())
        || run_s.is_empty()
        || !run_s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year: u32 = year_s.parse().ok()?;
    let month: u32 = month_s.parse().ok()?;
    let day: u32 = day_s.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let run: u64 = run_s.parse().ok()?;
    Some((year, month, day, run))
}

/// Parses plain `[v]X.Y.Z` semver without pre-release (`-dev`, `-rc1`) or build (`+...`) suffixes.
fn parse_plain_semver(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim();
    let s = s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s);
    if s.contains(['-', '+']) {
        return None;
    }
    let mut parts = s.split('.');
    let (maj_s, min_s, pat_s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || maj_s.is_empty()
        || !maj_s.bytes().all(|b| b.is_ascii_digit())
        || min_s.is_empty()
        || !min_s.bytes().all(|b| b.is_ascii_digit())
        || pat_s.is_empty()
        || !pat_s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((maj_s.parse().ok()?, min_s.parse().ok()?, pat_s.parse().ok()?))
}

/// Whether `release` is strictly older than this build's `own_version`.
pub fn is_older_than_own(release: &Release, own_version: &str) -> bool {
    let rel_dev =
        parse_dev_build(&release.tag).or_else(|| setup_version_stem(&release.setup_name).and_then(parse_dev_build));
    if let (Some(rel_key), Some(own_key)) = (rel_dev, parse_dev_build(own_version)) {
        return rel_key < own_key;
    }
    let rel_semver = parse_plain_semver(&release.tag).or_else(|| {
        (!release.tag.contains(['-', '+']))
            .then(|| setup_version_stem(&release.setup_name))
            .flatten()
            .and_then(|stem| {
                let ver = match stem.rsplit_once('-') {
                    Some((v, sha)) if sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit()) => v,
                    _ => stem,
                };
                parse_plain_semver(ver)
            })
    });
    if let (Some(rel_ver), Some(own_ver)) = (rel_semver, parse_plain_semver(own_version)) {
        return rel_ver < own_ver;
    }
    false
}

fn state_for_release(release: Release, own_commit: Option<&str>, own_version: Option<&str>) -> State {
    match own_commit {
        None => State::DeveloperBuild,
        Some(own) if is_this_build(&release, own) => State::UpToDate,
        Some(_) if own_version.is_some_and(|v| is_older_than_own(&release, v)) => State::UpToDate,
        Some(_) => State::Available(release),
    }
}

/// Checks and downloads on their own threads; the window reads [`Updater::state`].
#[derive(Clone, Default)]
pub struct Updater {
    state: Arc<Mutex<State>>,
}

impl Updater {
    pub fn state(&self) -> State {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, s: State) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// `--screenshot --dialog update`: the sidebar as it is when a release is out.
    pub fn preview(&self, release: Release) {
        self.set(State::Available(release));
    }

    /// Asks GitHub for the newest release (unless a check or download is under way).
    pub fn check(&self, wake: Wake) {
        if matches!(
            self.state(),
            State::Checking | State::Downloading { .. } | State::Started
        ) {
            return;
        }
        self.set(State::Checking);
        let me = self.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<State> {
                let mut body = Vec::new();
                http::get(RELEASES, "application/vnd.github+json", |chunk, _| {
                    body.extend_from_slice(chunk);
                    true
                })?;
                let list: serde_json::Value = serde_json::from_slice(&body).context("GitHub's answer is not JSON")?;
                let Some(release) = newest(&list) else {
                    return Ok(State::UpToDate);
                };
                Ok(state_for_release(release, own_commit(), own_version()))
            })();
            me.set(result.unwrap_or_else(|e| State::Failed(format!("update check: {e:#}"))));
            wake();
        });
    }

    /// Downloads the release's Setup and starts it for this launcher's folder.
    pub fn install(&self, release: Release, wake: Wake) {
        if matches!(self.state(), State::Downloading { .. } | State::Started) {
            return;
        }
        self.set(State::Downloading {
            release: release.clone(),
            done: 0,
        });
        let me = self.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<()> {
                let target = crate::settings::exe_dir().context("the launcher's folder is not known")?;
                // Before the download: a folder the Setup could not write is said while the launcher is open.
                check_install_folder(&target)?;
                let dir = std::env::temp_dir().join("ReVIve-update");
                std::fs::create_dir_all(&dir)
                    .with_context(|| format!("cannot create the download folder {}", dir.display()))?;
                let (file, path) = create_download(&dir, &release.setup_name)?;
                let mut file = std::io::BufWriter::new(file);
                let mut done = 0u64;
                let mut failed: Option<std::io::Error> = None;
                let mut last_wake = std::time::Instant::now();
                http::get(&release.url, "application/octet-stream", |chunk, _| {
                    use std::io::Write;
                    if let Err(e) = file.write_all(chunk) {
                        failed = Some(e);
                        return false;
                    }
                    done += chunk.len() as u64;
                    me.set(State::Downloading {
                        release: release.clone(),
                        done,
                    });
                    if last_wake.elapsed().as_millis() > 100 {
                        last_wake = std::time::Instant::now();
                        wake();
                    }
                    true
                })?;
                if let Some(e) = failed {
                    return Err(e).with_context(|| format!("cannot write {}", path.display()));
                }
                // Dropping a BufWriter hides the last write's error.
                std::io::Write::flush(&mut file).with_context(|| format!("cannot write {}", path.display()))?;
                drop(file);
                if release.size != 0 && std::fs::metadata(&path)?.len() != release.size {
                    bail!("the download is incomplete");
                }
                // Again: the game may have been started during the download.
                check_install_folder(&target)?;
                start_setup(&path, &target)
            })();
            me.set(match result {
                Ok(()) => State::Started,
                Err(e) => State::Failed(format!("update: {e:#}")),
            });
            wake();
        });
    }
}

/// Waits between tries at a file another program holds (a virus scanner, a closing process).
const LOCK_WAITS_MS: [u64; 4] = [100, 250, 500, 1000];

/// Another program has the file open (ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION,
/// ERROR_USER_MAPPED_FILE). Access denied is not one: waiting does not change permissions.
fn is_file_lock(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33 | 1224))
}

/// Runs `op`, again after each of `waits` while it fails with a file lock; any other error
/// is returned at once.
fn retry_locked<T>(waits: &[u64], mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for ms in waits {
        match op() {
            Err(e) if is_file_lock(&e) => std::thread::sleep(std::time::Duration::from_millis(*ms)),
            done => return done,
        }
    }
    op()
}

/// A file name no other launcher or earlier try uses.
fn unique_name(prefix: &str, suffix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{prefix}-{}-{nanos}{suffix}", std::process::id())
}

/// Reserve a new file for every attempt. Another launcher or Windows Installer
/// may still be using an earlier download, even if it permits shared writes.
fn create_download(dir: &Path, name: &str) -> Result<(std::fs::File, PathBuf)> {
    if Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name) {
        bail!("invalid installer file name");
    }
    let path = dir.join(name);
    match std::fs::File::create_new(&path) {
        Ok(file) => Ok((file, path)),
        Err(e)
            if is_file_lock(&e)
                || matches!(
                    e.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::AlreadyExists
                ) =>
        {
            let path = dir.join(unique_name(name.strip_suffix(".msi").unwrap_or(name), ".msi"));
            let file = std::fs::File::create_new(&path)
                .with_context(|| format!("cannot write the download folder {}", dir.display()))?;
            Ok((file, path))
        }
        Err(e) => Err(e).with_context(|| format!("cannot write {}", path.display())),
    }
}

/// Whether the Setup can replace the files in `dir`: the folder takes a new file, and no program
/// in it but this launcher is running. Changes nothing (its own empty test file is removed).
fn check_install_folder(dir: &Path) -> Result<()> {
    let probe = dir.join(unique_name(".revive-update-test", ".tmp"));
    match std::fs::File::create_new(&probe) {
        Ok(file) => {
            drop(file);
            // A scanner may hold the new file for a moment; one left behind is empty and harmless.
            let _ = retry_locked(&LOCK_WAITS_MS, || std::fs::remove_file(&probe));
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(e).with_context(|| {
                format!(
                    "Windows does not let ReVIve write to its folder {}. Nothing was changed. Check the folder's \
                     permissions and Windows Security's Controlled folder access, or install ReVIve into a folder \
                     your account can write to",
                    dir.display()
                )
            });
        }
        Err(e) => return Err(e).with_context(|| format!("cannot write to ReVIve's folder {}", dir.display())),
    }
    let own = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let path = entry.with_context(|| format!("cannot read {}", dir.display()))?.path();
        let is_exe = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"));
        if !is_exe || (own.is_some() && path.canonicalize().ok() == own) {
            continue;
        }
        // Opened for writing, never written. Only a lock counts: Windows Installer replaces
        // read-only files itself.
        if let Err(e) = retry_locked(&LOCK_WAITS_MS, || std::fs::OpenOptions::new().write(true).open(&path))
            && is_file_lock(&e)
        {
            return Err(e).with_context(|| {
                format!(
                    "{} is in use. Nothing was changed. Close the game and any program using it, then try again",
                    path.display()
                )
            });
        }
    }
    Ok(())
}

/// PowerShell snippet executed by the detached updater helper: waits for this
/// launcher to exit, runs `msiexec /i <msi> /qb` with rollback disabled (to
/// avoid Windows Installer Error 1926 / Error 5 on secondary NTFS drives'
/// `<Drive>:\Config.Msi\*.rbf`), retries elevated via UAC if a non-admin run
/// still hits a `Config.Msi` / Error 1926 / Error 1925 permission failure, and
/// relaunches the launcher on success (0, or 3010: a restart finishes it) and when another
/// installation was running, so that this one never began (1618).
const UPDATE_HELPER_SCRIPT: &str = concat!(
    "$pid_ = [int]$env:REVIVE_UPDATE_PID; ",
    "$msi = $env:REVIVE_UPDATE_MSI; ",
    "$dir = $env:REVIVE_UPDATE_DIR.TrimEnd('\\'); ",
    "try { Wait-Process -Id $pid_ -Timeout 60 -ErrorAction SilentlyContinue } catch {}; ",
    "$logDir = Split-Path -Parent $msi; ",
    "$log = Join-Path $logDir 'msi-install.log'; ",
    "$baseArgs = '/i \"' + $msi + '\" /qb INSTALLFOLDER=\"' + $dir + '\" DISABLEROLLBACK=1 MSIFASTINSTALL=7'; ",
    "$p = Start-Process -FilePath msiexec.exe -ArgumentList ($baseArgs + ' /l*v \"' + $log + '\"') -Wait -PassThru; ",
    "if ($p.ExitCode -eq 1603) { ",
    "$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator); ",
    "$permErr = (Test-Path -LiteralPath $log) -and (Select-String -LiteralPath $log -Pattern 'Config\\.Msi|Error 1926|Error 1925|1926:' -Quiet); ",
    "if (-not $isAdmin -and $permErr) { ",
    "$elevLog = Join-Path $logDir 'msi-install-elevated.log'; ",
    "try { $p = Start-Process -FilePath msiexec.exe -ArgumentList ($baseArgs + ' /l*v \"' + $elevLog + '\"') -Verb RunAs -Wait -PassThru } catch {} ",
    "} ",
    "} ",
    "if ($p.ExitCode -in 0, 3010, 1618) { ",
    "$exe = Join-Path $dir 'revive.exe'; ",
    "if (-not (Test-Path -LiteralPath $exe)) { $exe = Join-Path $dir 'victoryx.exe' }; ",
    "if (Test-Path -LiteralPath $exe) { Start-Process -FilePath $exe -WorkingDirectory $dir } ",
    "}"
);

/// Starts a detached helper that waits for this launcher to exit, runs `msiexec /i <msi> /qb`
/// into this launcher's folder, and starts the updated launcher when the install succeeds
/// (`revive.exe`, or `victoryx.exe` if the Setup was an older one).
fn start_setup(msi: &Path, dir: &Path) -> Result<()> {
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        UPDATE_HELPER_SCRIPT,
    ])
    .env("REVIVE_UPDATE_PID", std::process::id().to_string())
    .env("REVIVE_UPDATE_MSI", msi)
    .env("REVIVE_UPDATE_DIR", dir)
    // No standard handles passed on: after FreeConsole() on a double-click start, inherited
    // console handles make Windows refuse spawning the updater (os error 50).
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .current_dir(std::env::temp_dir());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().context("the downloaded MSI installer did not start")?;
    Ok(())
}

#[cfg(windows)]
mod http {
    use anyhow::{Result, bail};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
        WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
        WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows::core::PCWSTR;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// Closes a WinHTTP handle when dropped.
    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a handle WinHTTP gave and nothing else closes.
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    /// GETs an https URL, handing each piece of the body to `sink` (with the body's length when
    /// the server says it); `sink` returning false stops. Fails unless the answer is 200.
    pub fn get(url: &str, accept: &str, mut sink: impl FnMut(&[u8], Option<u64>) -> bool) -> Result<()> {
        let Some(rest) = url.strip_prefix("https://") else {
            bail!("not an https URL: {url}")
        };
        let (host, path) = rest
            .split_once('/')
            .map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
        let (agent, host_w, path_w, get) = (wide("ReVIve-Launcher"), wide(host), wide(&path), wide("GET"));
        // SAFETY: terminated strings that outlive the calls; handles closed by `Handle`.
        unsafe {
            let session = Handle(WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ));
            if session.0.is_null() {
                bail!("WinHTTP did not start: {}", std::io::Error::last_os_error());
            }
            let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
            let connect = Handle(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0));
            if connect.0.is_null() {
                bail!("cannot reach {host}: {}", std::io::Error::last_os_error());
            }
            let request = Handle(WinHttpOpenRequest(
                connect.0,
                PCWSTR(get.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_OPEN_REQUEST_FLAGS(WINHTTP_FLAG_SECURE.0),
            ));
            if request.0.is_null() {
                bail!("cannot ask {host}: {}", std::io::Error::last_os_error());
            }
            let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
            WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)
                .map_err(|e| anyhow::anyhow!("{host} did not answer: {e}"))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())
                .map_err(|e| anyhow::anyhow!("{host} did not answer: {e}"))?;
            let number = |what: u32| -> Option<u64> {
                let (mut value, mut len) = (0u32, 4u32);
                WinHttpQueryHeaders(
                    request.0,
                    what | WINHTTP_QUERY_FLAG_NUMBER,
                    PCWSTR::null(),
                    Some((&mut value as *mut u32).cast()),
                    &mut len,
                    std::ptr::null_mut(),
                )
                .ok()
                .map(|()| u64::from(value))
            };
            let status = number(WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
            if status != 200 {
                bail!("{host} answered {status}");
            }
            let total = number(WINHTTP_QUERY_CONTENT_LENGTH);
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let mut read = 0u32;
                WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                    .map_err(|e| anyhow::anyhow!("the download from {host} broke off: {e}"))?;
                if read == 0 {
                    return Ok(());
                }
                if !sink(&buf[..read as usize], total) {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod http {
    pub fn get(_: &str, _: &str, _: impl FnMut(&[u8], Option<u64>) -> bool) -> anyhow::Result<()> {
        anyhow::bail!("updates are checked on Windows only")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> serde_json::Value {
        serde_json::json!([
            { "tag_name": "2026.12.09-r9", "draft": true, "assets": [
                { "name": "VictoryX-AMD-2026.12.09-r9-aaaaaaa.msi", "browser_download_url": "https://x/9", "size": 9 } ] },
            { "tag_name": "2026.12.09-r8", "draft": false, "assets": [
                { "name": "VictoryX-AMD-diagnostic-2026.12.09-r8-1a2b3c4.msi", "browser_download_url": "https://x/d", "size": 2 },
                { "name": "VictoryX-AMD-2026.12.09-r8-1a2b3c4.zip", "browser_download_url": "https://x/z", "size": 1 },
                { "name": "VictoryX-AMD-2026.12.09-r8-1a2b3c4.msi", "browser_download_url": "https://x/8", "size": 8 } ] },
            { "tag_name": "2026.12.08-r7", "draft": false, "assets": [
                { "name": "VictoryX-AMD-2026.12.08-r7-382641d.zip", "browser_download_url": "https://x/7", "size": 7 } ] }
        ])
    }

    #[test]
    fn the_newest_published_release_with_an_installer_is_taken() {
        let r = newest(&list()).unwrap();
        assert_eq!(r.tag, "2026.12.09-r8");
        assert_eq!(r.commit, "1a2b3c4");
        assert_eq!(r.url, "https://x/8");
        assert_eq!(r.size, 8);
    }

    /// A release under the new name, and one that carries both names: ReVIve's installer wins.
    #[test]
    fn revive_installers_are_taken_before_victoryx_ones() {
        let both = serde_json::json!([
            { "tag_name": "2026.12.10-r10", "draft": false, "assets": [
                { "name": "VictoryX-AMD-2026.12.10-r10-bbbbbbb.msi", "browser_download_url": "https://x/v", "size": 3 },
                { "name": "ReVIve-AMD-diagnostic-2026.12.10-r10-bbbbbbb.zip", "browser_download_url": "https://x/d", "size": 2 },
                { "name": "ReVIve-AMD-2026.12.10-r10-bbbbbbb.msi", "browser_download_url": "https://x/r", "size": 4 } ] }
        ]);
        let r = newest(&both).unwrap();
        assert_eq!(r.setup_name, "ReVIve-AMD-2026.12.10-r10-bbbbbbb.msi");
        assert_eq!((r.url.as_str(), r.commit.as_str()), ("https://x/r", "bbbbbbb"));
        let mut only_new = list();
        only_new[1]["assets"][2]["name"] = "ReVIve-AMD-2026.12.09-r8-1a2b3c4.msi".into();
        assert_eq!(newest(&only_new).unwrap().url, "https://x/8");
        // Some other installer is not one of ours.
        let other = serde_json::json!([{ "tag_name": "x", "assets": [
            { "name": "Something-2026-1a2b3c4.msi", "browser_download_url": "https://x/o", "size": 1 } ] }]);
        assert!(newest(&other).is_none());
    }

    #[test]
    fn the_same_commit_is_this_build() {
        let r = newest(&list()).unwrap();
        assert!(is_this_build(&r, "1a2b3c4"));
        assert!(is_this_build(&r, "1A2B3C4d5e"));
        assert!(!is_this_build(&r, "382641d"));
        assert!(!is_this_build(&r, ""));
    }

    #[test]
    fn newer_local_dev_and_semver_builds_do_not_offer_downgrade_updates() {
        let make_rel = |tag: &str, setup_name: &str, commit: &str| Release {
            tag: tag.into(),
            setup_name: setup_name.into(),
            url: "https://x/r.msi".into(),
            size: 100,
            commit: commit.into(),
        };

        // 1. Newer local dev-* build (run 139 vs GitHub run 137) -> UpToDate, never downgrade.
        let r137 = make_rel(
            "dev-2026.12.30-137-7c544cb",
            "ReVIve-AMD-dev-2026.12.30-137-7c544cb.msi",
            "7c544cb",
        );
        assert!(is_older_than_own(&r137, "vdev-2026.12.30-139-aadd725"));
        assert!(is_older_than_own(&r137, "dev-2026.12.30-139-aadd725"));
        assert_eq!(
            state_for_release(r137.clone(), Some("aadd725"), Some("vdev-2026.12.30-139-aadd725")),
            State::UpToDate
        );

        // Fallback to setup_name when tag lacks the dev-* version string.
        let r137_untagged = make_rel("latest", "ReVIve-AMD-dev-2026.12.30-137-7c544cb.msi", "7c544cb");
        assert!(is_older_than_own(&r137_untagged, "vdev-2026.12.30-139-aadd725"));

        // 2. Older local dev-* build (run 139 vs GitHub run 140) -> Available.
        let r140 = make_rel(
            "dev-2026.12.30-140-9988776",
            "ReVIve-AMD-dev-2026.12.30-140-9988776.msi",
            "9988776",
        );
        assert!(!is_older_than_own(&r140, "vdev-2026.12.30-139-aadd725"));
        assert_eq!(
            state_for_release(r140.clone(), Some("aadd725"), Some("vdev-2026.12.30-139-aadd725")),
            State::Available(r140)
        );

        // Date comparison across calendar days.
        assert!(is_older_than_own(&r137, "dev-2026.12.31-1-aadd725"));
        assert!(!is_older_than_own(&r137, "dev-2026.12.29-999-aadd725"));

        // 3. Same commit -> is_this_build == true -> UpToDate.
        let r139 = make_rel(
            "dev-2026.12.30-139-aadd725",
            "ReVIve-AMD-dev-2026.12.30-139-aadd725.msi",
            "aadd725",
        );
        assert!(is_this_build(&r139, "aadd725"));
        assert!(!is_older_than_own(&r139, "vdev-2026.12.30-139-aadd725"));
        assert_eq!(
            state_for_release(r139, Some("aadd725"), Some("vdev-2026.12.30-139-aadd725")),
            State::UpToDate
        );

        // 4. Plain X.Y.Z / vX.Y.Z semver releases (without -dev pre-release suffix).
        let v120 = make_rel("v1.2.0", "ReVIve-AMD-1.2.0-1122334.msi", "1122334");
        assert!(is_older_than_own(&v120, "1.3.0"));
        assert!(is_older_than_own(&v120, "v1.2.1"));
        assert!(!is_older_than_own(&v120, "v1.2.0"));
        assert!(!is_older_than_own(&v120, "1.1.9"));
        assert!(!is_older_than_own(&v120, "1.3.0-dev"));
        assert_eq!(
            state_for_release(v120.clone(), Some("abcdef0"), Some("v1.3.0")),
            State::UpToDate
        );
        assert_eq!(
            state_for_release(v120.clone(), Some("abcdef0"), Some("1.1.9")),
            State::Available(v120)
        );

        let v120_dev = make_rel("v1.2.0-dev", "ReVIve-AMD-1.2.0-dev-1122334.msi", "1122334");
        assert!(!is_older_than_own(&v120_dev, "1.3.0"));
        assert!(own_version().is_some_and(|v| !v.is_empty()));
    }

    /// The real API, over WinHTTP (network: run with --ignored).
    #[test]
    #[ignore]
    fn github_answers_with_the_release_list() {
        let mut body = Vec::new();
        http::get(RELEASES, "application/vnd.github+json", |c, _| {
            body.extend_from_slice(c);
            true
        })
        .unwrap();
        let list: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(list.as_array().is_some_and(|l| !l.is_empty()));
        println!("newest with an installer: {:?}", newest(&list));
    }

    #[test]
    fn no_installer_anywhere_is_nothing_to_offer() {
        let only_zips = serde_json::json!([{ "tag_name": "x", "assets": [{ "name": "a.zip" }] }]);
        assert!(newest(&only_zips).is_none());
    }

    #[test]
    fn update_helper_disables_rollback_and_retries_elevated_on_config_msi_error() {
        assert!(UPDATE_HELPER_SCRIPT.contains("DISABLEROLLBACK=1"));
        assert!(UPDATE_HELPER_SCRIPT.contains("MSIFASTINSTALL=7"));
        assert!(UPDATE_HELPER_SCRIPT.contains("Config\\.Msi"));
        assert!(UPDATE_HELPER_SCRIPT.contains("Error 1926"));
        assert!(UPDATE_HELPER_SCRIPT.contains("-Verb RunAs"));
    }

    #[test]
    fn update_helper_reopens_the_launcher_when_the_setup_finished_or_never_began() {
        assert!(UPDATE_HELPER_SCRIPT.contains("$p.ExitCode -in 0, 3010, 1618"));
    }

    /// A new folder under the temp folder, removed when dropped.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new(what: &str) -> Self {
            let dir = std::env::temp_dir().join(unique_name(&format!("revive-test-{what}"), ""));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_writable_folder_passes_and_is_left_as_it_was() {
        let dir = Scratch::new("writable");
        std::fs::write(dir.0.join("victory.exe"), b"game").unwrap();
        check_install_folder(&dir.0).unwrap();
        assert_eq!(std::fs::read(dir.0.join("victory.exe")).unwrap(), b"game");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn only_file_locks_are_tried_again() {
        let run = |code: i32, locked_tries: u32| {
            let mut tries = 0;
            let result = retry_locked(&[0, 0, 0], || {
                tries += 1;
                if tries <= locked_tries {
                    Err(std::io::Error::from_raw_os_error(code))
                } else {
                    Ok(())
                }
            });
            (result.is_ok(), tries)
        };
        assert_eq!(run(32, 2), (true, 3));
        assert_eq!(run(33, 99), (false, 4));
        assert_eq!(run(5, 99), (false, 1));
    }

    #[cfg(windows)]
    fn hold(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(1).open(path).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_program_in_use_stops_the_update_until_it_is_released() {
        let dir = Scratch::new("in-use");
        let exe = dir.0.join("victory.exe");
        std::fs::write(&exe, b"game").unwrap();
        let held = hold(&exe);
        let e = format!("{:#}", check_install_folder(&dir.0).unwrap_err());
        assert!(e.contains("victory.exe is in use"), "{e}");
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(held);
        });
        check_install_folder(&dir.0).unwrap();
        release.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_held_or_read_only_earlier_download_is_left_and_a_new_name_used() {
        let dir = Scratch::new("download");
        let old = dir.0.join("ReVIve-AMD-x-1a2b3c4.msi");
        let create = || create_download(&dir.0, "ReVIve-AMD-x-1a2b3c4.msi").unwrap().1;
        assert_eq!(create(), old);
        std::fs::write(&old, b"old").unwrap();
        assert_ne!(create(), old);
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        assert!(create_download(&dir.0, "../elsewhere.msi").is_err());
        let held = hold(&old);
        let new = create();
        assert!(new != old && new.extension().is_some_and(|x| x == "msi"));
        drop(held);

        let normal = std::fs::metadata(&old).unwrap().permissions();
        let mut read_only = normal.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&old, read_only).unwrap();
        let new = create();
        std::fs::set_permissions(&old, normal).unwrap();
        assert_ne!(new, old);
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
    }

    /// A deny entry on a folder of the test's own (*S-1-1-0: everyone; WD: add files).
    #[cfg(windows)]
    #[test]
    fn a_write_denied_folder_is_named_and_unchanged() {
        let dir = Scratch::new("denied");
        let icacls = |args: &[&str]| {
            let out = std::process::Command::new("icacls")
                .arg(&dir.0)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        };
        icacls(&["/deny", "*S-1-1-0:(WD)"]);
        let result = check_install_folder(&dir.0);
        icacls(&["/remove:d", "*S-1-1-0"]);
        let e = format!("{:#}", result.unwrap_err());
        assert!(
            e.contains("does not let ReVIve write") && e.contains(&dir.0.display().to_string()),
            "{e}"
        );
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }
}
