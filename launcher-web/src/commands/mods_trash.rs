//! Moving a mod file to the Recycle Bin (the shell's own delete with undo), so a removal can be
//! taken back from there.

use std::path::Path;

#[cfg(windows)]
pub fn to_recycle_bin(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    use windows::core::PCWSTR;

    if !path.is_file() {
        return Err(format!("{} is not there", path.display()));
    }
    // A list of names, each ended by a NUL, the list by a second one.
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0) as u16,
        ..Default::default()
    };
    // SAFETY: `op` points at `from`, which lives (double-NUL ended) until the call returns.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(format!("the Recycle Bin refused it (code 0x{r:X}): is the game still running?"));
    }
    if op.fAnyOperationsAborted.as_bool() || path.exists() {
        return Err("it is still there (the removal was stopped)".into());
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn to_recycle_bin(path: &Path) -> Result<(), String> {
    Err(format!("{}: the Recycle Bin is Windows'", path.display()))
}
