//! Updates from GitHub: the newest release of VictoryX-dev/Revive (the project's repository;
//! GitHub redirects its earlier name) that carries a Windows Installer (`ReVIve-AMD-...-<commit>.msi`, or
//! `VictoryX-AMD-...-<commit>.msi` from before the rename), compared by commit with this build's
//! (`VICTORYX_COMMIT`, set by package.ps1). The MSI is downloaded into the temp folder and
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

#[derive(Clone, Debug, Default)]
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
    option_env!("VICTORYX_COMMIT").filter(|c| !c.is_empty())
}

/// The installers' names, preferred first: ReVIve's, then VictoryX's (the releases before the
/// rename, and a release that carries both for the launchers that know only the old name).
const SETUP_PREFIXES: [&str; 2] = ["revive-amd-", "victoryx-amd-"];

/// The newest release with an MSI installer, from the API's list (newest first).
pub fn newest(releases: &serde_json::Value) -> Option<Release> {
    releases.as_array()?.iter().filter(|r| r["draft"] != true).find_map(|r| {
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
        if matches!(self.state(), State::Checking | State::Downloading { .. } | State::Started) {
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
                let Some(release) = newest(&list) else { return Ok(State::UpToDate) };
                Ok(match own_commit() {
                    None => State::DeveloperBuild,
                    Some(own) if is_this_build(&release, own) => State::UpToDate,
                    Some(_) => State::Available(release),
                })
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
        self.set(State::Downloading { release: release.clone(), done: 0 });
        let me = self.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<()> {
                let dir = std::env::temp_dir().join("ReVIve-update");
                std::fs::create_dir_all(&dir)?;
                let path = dir.join(&release.setup_name);
                let mut file = std::io::BufWriter::new(std::fs::File::create(&path)?);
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
                    me.set(State::Downloading { release: release.clone(), done });
                    if last_wake.elapsed().as_millis() > 100 {
                        last_wake = std::time::Instant::now();
                        wake();
                    }
                    true
                })?;
                if let Some(e) = failed {
                    return Err(e.into());
                }
                drop(file);
                if release.size != 0 && std::fs::metadata(&path)?.len() != release.size {
                    bail!("the download is incomplete");
                }
                start_setup(&path)
            })();
            me.set(match result {
                Ok(()) => State::Started,
                Err(e) => State::Failed(format!("update: {e:#}")),
            });
            wake();
        });
    }
}

/// PowerShell snippet executed by the detached updater helper: waits for this
/// launcher to exit, runs `msiexec /i <msi> /qb` with rollback disabled (to
/// avoid Windows Installer Error 1926 / Error 5 on secondary NTFS drives'
/// `<Drive>:\Config.Msi\*.rbf`), retries elevated via UAC if a non-admin run
/// still hits a `Config.Msi` / Error 1926 / Error 1925 permission failure, and
/// relaunches the updated launcher on success.
const UPDATE_HELPER_SCRIPT: &str = concat!(
    "$pid_ = [int]$env:VICTORYX_UPDATE_PID; ",
    "$msi = $env:VICTORYX_UPDATE_MSI; ",
    "$dir = $env:VICTORYX_UPDATE_DIR.TrimEnd('\\'); ",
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
    "if ($p.ExitCode -eq 0) { ",
    "$exe = Join-Path $dir 'revive.exe'; ",
    "if (-not (Test-Path -LiteralPath $exe)) { $exe = Join-Path $dir 'victoryx.exe' }; ",
    "if (Test-Path -LiteralPath $exe) { Start-Process -FilePath $exe -WorkingDirectory $dir } ",
    "}"
);

/// Starts a detached helper that waits for this launcher to exit, runs `msiexec /i <msi> /qb`
/// into this launcher's folder, and starts the updated launcher when the install succeeds
/// (`revive.exe`, or `victoryx.exe` if the Setup was an older one).
fn start_setup(msi: &Path) -> Result<()> {
    let dir: PathBuf = crate::settings::exe_dir().context("the launcher's folder is not known")?;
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
    .env("VICTORYX_UPDATE_PID", std::process::id().to_string())
    .env("VICTORYX_UPDATE_MSI", msi)
    .env("VICTORYX_UPDATE_DIR", &dir)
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
        WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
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
        let Some(rest) = url.strip_prefix("https://") else { bail!("not an https URL: {url}") };
        let (host, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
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
    fn newest_skips_short_or_non_hex_installer_commits_and_falls_back() {
        let releases = serde_json::json!([
            { "tag_name": "short-commit", "draft": false, "assets": [
                { "name": "ReVIve-AMD-2026.12.11-r11-abc.msi", "browser_download_url": "https://x/short", "size": 1 } ] },
            { "tag_name": "non-hex-commit", "draft": false, "assets": [
                { "name": "ReVIve-AMD-2026.12.10-r10-zzzzzzz.msi", "browser_download_url": "https://x/nonhex", "size": 2 } ] },
            { "tag_name": "older-good", "draft": false, "assets": [
                { "name": "ReVIve-AMD-2026.12.09-r8-1a2b3c4.msi", "browser_download_url": "https://x/good", "size": 3 } ] }
        ]);
        let r = newest(&releases).unwrap();
        assert_eq!(
            (r.tag.as_str(), r.commit.as_str(), r.url.as_str()),
            ("older-good", "1a2b3c4", "https://x/good")
        );
    }

    #[test]
    fn is_this_build_matches_a_shorter_or_longer_commit_and_rejects_empty_ones() {
        let r = Release {
            tag: "t".into(),
            setup_name: "s".into(),
            url: "u".into(),
            size: 0,
            commit: "1a2b3c4d".into(),
        };
        assert!(is_this_build(&r, "1A2B"));
        assert!(is_this_build(&r, "1a2b3c4d5e"));
        assert!(!is_this_build(&r, "1a2b3c5"));
        let empty = Release {
            commit: String::new(),
            ..r.clone()
        };
        assert!(!is_this_build(&empty, "1a2b3c4d"));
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
}
