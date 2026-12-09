//! Desktop shortcut creation: writes a Windows `.lnk` file on the user's Desktop
//! that launches `victoryx.exe --play` directly (no launcher window, no lingering
//! launcher process), using the game's name and icon from its local folder when
//! available.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::gameinfo::GameInfo;

/// What a `.lnk` file gets.
#[derive(Clone, Debug)]
pub struct ShortcutSpec {
    /// Destination `.lnk` file path.
    pub lnk_path: PathBuf,
    /// Target executable (`victoryx.exe`).
    pub target: PathBuf,
    /// Command-line arguments (`--play`).
    pub args: String,
    /// Working directory (`victoryx.exe`'s folder).
    pub workdir: PathBuf,
    /// Tooltip description shown by Explorer.
    pub description: String,
    /// Icon file path (`.ico` or `.exe`) and resource index.
    pub icon_path: PathBuf,
    pub icon_index: i32,
}

/// Windows reserved device basenames (case-insensitive, with or without extension).
const RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// The `.lnk` display stem for a game name (sanitized for Windows filenames and
/// guaranteed not to collide with the launcher's own `VictoryX.lnk`).
pub fn shortcut_stem(game_name: Option<&str>) -> String {
    let fallback = "VictoryX Game";
    let Some(raw) = game_name else {
        return fallback.to_owned();
    };
    let mut cleaned = String::with_capacity(raw.len());
    let mut last_space = false;
    for ch in raw.chars() {
        let invalid = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_control();
        if invalid || ch.is_whitespace() {
            if !last_space && !cleaned.is_empty() {
                cleaned.push(' ');
                last_space = true;
            }
        } else {
            cleaned.push(ch);
            last_space = false;
        }
    }
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("victoryx")
        || RESERVED_NAMES.iter().any(|r| trimmed.eq_ignore_ascii_case(r))
    {
        return fallback.to_owned();
    }
    trimmed.to_owned()
}

/// Icon sizes packed into the generated `.ico` file (Explorer, taskbar, high-DPI Desktop).
const ICO_SIZES: [u32; 4] = [256, 48, 32, 16];

/// Encodes `img` into a multi-size PNG-in-ICO byte buffer (supported since Windows Vista).
pub fn encode_ico(img: &image::DynamicImage) -> Result<Vec<u8>> {
    use image::ImageEncoder;
    use image::codecs::png::PngEncoder;

    let rgba = img.to_rgba8();
    let mut pngs: Vec<(u32, Vec<u8>)> = Vec::with_capacity(ICO_SIZES.len());
    for size in ICO_SIZES {
        let resized = image::imageops::resize(&rgba, size, size, image::imageops::FilterType::Lanczos3);
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&resized, size, size, image::ExtendedColorType::Rgba8)
            .context("encoding PNG frame for shortcut icon")?;
        pngs.push((size, bytes));
    }

    let count = pngs.len() as u16;
    let header_len = 6 + 16 * pngs.len();
    let total_len: usize = header_len + pngs.iter().map(|(_, b)| b.len()).sum::<usize>();
    let mut ico = Vec::with_capacity(total_len);

    // ICONDIR header: reserved (0), type (1 = icon), count.
    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&count.to_le_bytes());

    let mut offset = header_len as u32;
    for (size, bytes) in &pngs {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        ico.push(dim); // width
        ico.push(dim); // height
        ico.push(0); // color palette count
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // color planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        ico.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += bytes.len() as u32;
    }
    for (_, bytes) in pngs {
        ico.extend_from_slice(&bytes);
    }
    Ok(ico)
}

/// Converts the game's square logo into `%LOCALAPPDATA%\VictoryX\shortcut.ico` when
/// available, returning its path; falls back to `None` so callers can use `victoryx.exe,0`.
fn prepare_game_icon(logo: Option<&Path>) -> Option<PathBuf> {
    let logo = logo?;
    let img = image::open(logo).ok()?;
    let bytes = encode_ico(&img).ok()?;
    let dest = crate::settings::app_dir().join("shortcut.ico");
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    std::fs::write(&dest, bytes).ok()?;
    Some(dest)
}

/// Creates (or updates) a Desktop shortcut that starts the game directly via
/// `victoryx.exe --play` with the saved settings and no launcher window.
pub fn create_desktop_shortcut(info: &GameInfo) -> Result<PathBuf> {
    let exe = std::env::current_exe().context("could not locate victoryx.exe")?;
    let workdir = exe
        .parent()
        .map(Path::to_path_buf)
        .context("could not determine the launcher folder")?;
    let desktop = desktop_dir()?;
    let stem = shortcut_stem(info.name.as_deref());
    let lnk_path = desktop.join(format!("{stem}.lnk"));
    let icon_path = prepare_game_icon(info.logo.as_deref()).unwrap_or_else(|| exe.clone());
    let description = match info.name.as_deref() {
        Some(name) => format!("Launch {name} directly with VictoryX"),
        None => "Launch the game directly with VictoryX".to_owned(),
    };
    let spec = ShortcutSpec {
        lnk_path: lnk_path.clone(),
        target: exe,
        args: "--play".to_owned(),
        workdir,
        description,
        icon_path,
        icon_index: 0,
    };
    create_lnk(&spec)?;
    Ok(lnk_path)
}

/// Resolves the current user's Desktop folder (honouring OneDrive or custom shell redirection).
#[cfg(windows)]
pub fn desktop_dir() -> Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

    // SAFETY: FOLDERID_Desktop is a valid static GUID; the returned buffer is freed with CoTaskMemFree.
    unsafe {
        if let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None) {
            let text = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0.cast()));
            if let Some(p) = text.filter(|s| !s.is_empty()) {
                return Ok(PathBuf::from(p));
            }
        }
    }
    std::env::var_os("USERPROFILE")
        .map(|h| PathBuf::from(h).join("Desktop"))
        .context("could not determine the Desktop folder")
}

#[cfg(not(windows))]
pub fn desktop_dir() -> Result<PathBuf> {
    anyhow::bail!("desktop shortcuts are supported on Windows only")
}

/// Writes a Windows `.lnk` shell link using COM `IShellLinkW` and `IPersistFile`.
#[cfg(windows)]
pub fn create_lnk(spec: &ShortcutSpec) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE;
    use windows::core::{Interface, PCWSTR};

    fn wide_os(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain([0]).collect()
    }
    fn wide_str(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: matches a successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    if let Some(parent) = spec.lnk_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }

    // SAFETY: standard single-threaded COM shell link creation with null-terminated UTF-16 strings.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = if hr == S_OK || hr == S_FALSE {
            true
        } else if hr == RPC_E_CHANGED_MODE {
            // COM is already initialized on this thread (e.g. by the GUI framework) in another apartment mode.
            false
        } else {
            return Err(anyhow::anyhow!("COM initialization failed: {hr}"));
        };
        let _guard = ComGuard(should_uninit);

        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("could not create Windows ShellLink COM object")?;
        let target_w = wide_os(&spec.target);
        let args_w = wide_str(&spec.args);
        let workdir_w = wide_os(&spec.workdir);
        let desc_w = wide_str(&spec.description);
        let icon_w = wide_os(&spec.icon_path);
        let lnk_w = wide_os(&spec.lnk_path);

        link.SetPath(PCWSTR(target_w.as_ptr()))
            .context("setting shortcut target")?;
        link.SetArguments(PCWSTR(args_w.as_ptr()))
            .context("setting shortcut arguments")?;
        link.SetWorkingDirectory(PCWSTR(workdir_w.as_ptr()))
            .context("setting shortcut working directory")?;
        link.SetDescription(PCWSTR(desc_w.as_ptr()))
            .context("setting shortcut description")?;
        // Start minimized/inactive so a console host never flashes in front while `--play` detaches.
        link.SetShowCmd(SW_SHOWMINNOACTIVE)
            .context("setting shortcut window mode")?;
        link.SetIconLocation(PCWSTR(icon_w.as_ptr()), spec.icon_index)
            .context("setting shortcut icon")?;

        let persist: IPersistFile = link.cast().context("querying IPersistFile on ShellLink")?;
        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .with_context(|| format!("saving shortcut {}", spec.lnk_path.display()))?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn create_lnk(_spec: &ShortcutSpec) -> Result<()> {
    anyhow::bail!("desktop shortcuts are supported on Windows only")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_stem_sanitizes_and_avoids_collisions() {
        assert_eq!(shortcut_stem(Some("Moon Harbor Heist XII")), "Moon Harbor Heist XII");
        assert_eq!(shortcut_stem(Some("Star: Fall / Part? 2*")), "Star Fall Part 2");
        assert_eq!(shortcut_stem(Some("  Trailing...  ")), "Trailing");
        assert_eq!(shortcut_stem(Some("VictoryX")), "VictoryX Game");
        assert_eq!(shortcut_stem(Some("victoryx")), "VictoryX Game");
        assert_eq!(shortcut_stem(Some("CON")), "VictoryX Game");
        assert_eq!(shortcut_stem(Some("   ")), "VictoryX Game");
        assert_eq!(shortcut_stem(None), "VictoryX Game");
    }

    #[test]
    fn encode_ico_builds_valid_multi_size_png_icon() {
        let img =
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(64, 64, image::Rgba([226, 18, 36, 255])));
        let ico = encode_ico(&img).unwrap();
        // ICONDIR: reserved=0, type=1, count=4.
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 4, 0]);
        let mut cursor = 6usize;
        for &expected_size in &ICO_SIZES {
            let dim = if expected_size >= 256 { 0 } else { expected_size as u8 };
            assert_eq!(ico[cursor], dim);
            assert_eq!(ico[cursor + 1], dim);
            let len = u32::from_le_bytes(ico[cursor + 8..cursor + 12].try_into().unwrap()) as usize;
            let off = u32::from_le_bytes(ico[cursor + 12..cursor + 16].try_into().unwrap()) as usize;
            assert!(off + len <= ico.len());
            assert_eq!(&ico[off..off + 8], b"\x89PNG\r\n\x1a\n");
            cursor += 16;
        }
    }

    #[cfg(windows)]
    #[test]
    fn create_lnk_round_trips_through_shell_link() {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
        use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
            IPersistFile, STGM_READ,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE;
        use windows::core::{Interface, PCWSTR};

        let dir = std::env::temp_dir().join(format!("vx-shortcut-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = std::env::current_exe().unwrap();
        let workdir = target.parent().unwrap().to_path_buf();
        let lnk_path = dir.join("Test Game.lnk");
        let spec = ShortcutSpec {
            lnk_path: lnk_path.clone(),
            target: target.clone(),
            args: "--play".to_owned(),
            workdir: workdir.clone(),
            description: "Launch Test Game directly with VictoryX".to_owned(),
            icon_path: target.clone(),
            icon_index: 0,
        };
        create_lnk(&spec).unwrap();
        assert!(lnk_path.is_file());

        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let uninit = hr == S_OK || hr == S_FALSE;
            assert!(uninit || hr == RPC_E_CHANGED_MODE);
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            let persist: IPersistFile = link.cast().unwrap();
            let lnk_w: Vec<u16> = lnk_path.as_os_str().encode_wide().chain([0]).collect();
            persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).unwrap();

            let mut path_buf = [0u16; 1024];
            let mut find = WIN32_FIND_DATAW::default();
            link.GetPath(&mut path_buf, &mut find, SLGP_RAWPATH.0 as u32).unwrap();
            let got_target = String::from_utf16_lossy(&path_buf[..path_buf.iter().position(|&c| c == 0).unwrap()]);
            assert!(
                got_target.eq_ignore_ascii_case(&target.display().to_string()),
                "got {got_target}, expected {}",
                target.display()
            );

            let mut args_buf = [0u16; 256];
            link.GetArguments(&mut args_buf).unwrap();
            let got_args = String::from_utf16_lossy(&args_buf[..args_buf.iter().position(|&c| c == 0).unwrap()]);
            assert_eq!(got_args, "--play");

            let show_cmd = link.GetShowCmd().unwrap();
            assert_eq!(show_cmd, SW_SHOWMINNOACTIVE);

            if uninit {
                CoUninitialize();
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
