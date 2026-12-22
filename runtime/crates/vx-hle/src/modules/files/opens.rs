//! The flags of the title's own file opens (`CreateFileW`, `CreateFileA`,
//! `CreateFile2`); DirectStorage's opens do not come through here
//! (`super::create_file_w_as_given`).
//!
//! The console title opens some files with `FILE_FLAG_NO_BUFFERING`, which
//! on Windows bypasses the system file cache: no read-ahead, and a second
//! load of the same bytes (a respawn, re-entering an area, Bink movies
//! through `CreateFile2`) goes to the disk again. Our DirectStorage archive
//! handles already go through the cache (`dstorage::io::archive_file_flags`);
//! this covers the rest.
//!
//! Every open with `NO_BUFFERING` is counted by whether it reads only or
//! may write ([`count`]), so a log shows whether such opens happen in play
//! at all. `VICTORYX_FILES_BUFFERED=1` (off by default until measured):
//! opens that only read lose `NO_BUFFERING` and gain
//! `FILE_FLAG_SEQUENTIAL_SCAN` unless `FILE_FLAG_RANDOM_ACCESS` is set. The
//! bytes read are the same; buffered reads accept the sector-aligned
//! requests an unbuffered handle needs, so nothing the title does breaks.
//! Opens with any write access keep their flags (write-through and
//! unbuffered writes are the title's own durability choices).
//!
//! Ported from larp-more-better/larp-more-better 2f3d9c9
//! `crates/larp-hle/src/modules/files/opens.rs` (GPL-3.0-or-later), where it
//! is on by default.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const NO_BUFFERING: u32 = 0x2000_0000;
pub(super) const RANDOM_ACCESS: u32 = 0x1000_0000;
pub(super) const SEQUENTIAL_SCAN: u32 = 0x0800_0000;

/// Whether the title's opens for reading go through the file cache
/// ([`flags_for`]): `VICTORYX_FILES_BUFFERED`, read once.
pub(super) fn buffered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asked(std::env::var("VICTORYX_FILES_BUFFERED").ok().as_deref());
        if on {
            tracing::info!(
                "files: the title's opens for reading go through the file cache (VICTORYX_FILES_BUFFERED=1)"
            );
        }
        on
    })
}

/// Whether `VICTORYX_FILES_BUFFERED`'s value turns it on: `1`, `on`,
/// `true` or `yes`, padding and case ignored.
fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// Whether an open with `access` reads and cannot write.
fn for_reading(access: u32) -> bool {
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    const FILE_READ_DATA: u32 = 0x1;
    const FILE_WRITE_DATA: u32 = 0x2;
    const FILE_APPEND_DATA: u32 = 0x4;
    let reads = access & (GENERIC_READ | FILE_READ_DATA) != 0;
    let writes =
        access & (GENERIC_WRITE | GENERIC_ALL | MAXIMUM_ALLOWED | FILE_WRITE_DATA | FILE_APPEND_DATA) != 0;
    reads && !writes
}

/// The flags an open is given: the title's `flags`, unless `buffered` and
/// the open only reads; then without `NO_BUFFERING`, and with
/// `SEQUENTIAL_SCAN` unless the title asked for `RANDOM_ACCESS` (the two
/// are hints for opposite patterns).
pub(super) fn flags_for(access: u32, flags: u32, buffered: bool) -> u32 {
    if !buffered || !for_reading(access) {
        return flags;
    }
    let flags = flags & !NO_BUFFERING;
    if flags & RANDOM_ACCESS != 0 { flags } else { flags | SEQUENTIAL_SCAN }
}

/// Opens with `NO_BUFFERING`: `[read only, may write]`.
static UNBUFFERED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Counts an open the title asked for with `flags` and `access`, and the
/// flags the host was `given`. Said at the 1st, 2nd, 4th, 8th, ... such
/// open, so a long run logs a handful of lines, not one per open.
pub(super) fn count(access: u32, flags: u32, given: u32) {
    if flags & NO_BUFFERING == 0 {
        return;
    }
    let reading = for_reading(access);
    let n = UNBUFFERED[usize::from(!reading)].fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(
            read_only = UNBUFFERED[0].load(Ordering::Relaxed),
            may_write = UNBUFFERED[1].load(Ordering::Relaxed),
            access = format_args!("{access:#x}"),
            flags = format_args!("{flags:#x}"),
            given = format_args!("{given:#x}"),
            "files: the title's opens with FILE_FLAG_NO_BUFFERING so far (VICTORYX_FILES_BUFFERED gives the \
             read-only ones the file cache)"
        );
    }
}

/// `CREATEFILE2_EXTENDED_PARAMETERS`, declared here so the open path needs
/// no security types: on x64 four `u32`s and two pointers, 32 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Create2Params {
    pub size: u32,
    pub attributes: u32,
    pub flags: u32,
    pub qos: u32,
    pub security: *mut std::ffi::c_void,
    pub template: *mut std::ffi::c_void,
}

/// The params `CreateFile2` gets for the title's `params`: `None` keeps the
/// title's own (no params, params of a size we do not know, or flags that
/// stay as they are); otherwise a copy with the flags of [`flags_for`].
/// The title's own params are never written.
///
/// # Safety
/// `params` is null or points at readable params that begin with their size.
pub(super) unsafe fn params_for(access: u32, params: *const std::ffi::c_void, buffered: bool) -> Option<Create2Params> {
    if params.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; the size comes first.
    if unsafe { params.cast::<u32>().read_unaligned() } as usize != size_of::<Create2Params>() {
        return None;
    }
    // SAFETY: params of exactly this layout's size.
    let mut copy = unsafe { params.cast::<Create2Params>().read_unaligned() };
    let given = flags_for(access, copy.flags, buffered);
    count(access, copy.flags, given);
    if given == copy.flags {
        return None;
    }
    copy.flags = given;
    Some(copy)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OVERLAPPED: u32 = 0x4000_0000;
    const WRITE_THROUGH: u32 = 0x8000_0000;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

    #[test]
    fn the_switch_is_off_unless_asked() {
        assert!(!asked(None));
        assert!(!asked(Some("0")));
        assert!(!asked(Some("off")));
        assert!(!asked(Some("later")));
        assert!(asked(Some("1")));
        assert!(asked(Some(" ON ")));
        assert!(asked(Some("true")));
        assert!(asked(Some("yes")));
    }

    #[test]
    fn layout_matches_createfile2_extended_parameters() {
        assert_eq!(size_of::<Create2Params>(), 32);
    }

    #[test]
    fn only_opens_that_only_read_lose_no_buffering_and_only_with_the_switch() {
        let title = NO_BUFFERING | OVERLAPPED | FILE_ATTRIBUTE_NORMAL;
        for access in [GENERIC_READ, GENERIC_WRITE, GENERIC_READ | GENERIC_WRITE, 0x1, 0] {
            assert_eq!(flags_for(access, title, false), title, "off: as given");
        }
        assert_eq!(flags_for(GENERIC_READ, title, true), OVERLAPPED | FILE_ATTRIBUTE_NORMAL | SEQUENTIAL_SCAN);
        assert_eq!(flags_for(0x1, NO_BUFFERING, true), SEQUENTIAL_SCAN, "FILE_READ_DATA reads");
        assert_eq!(flags_for(GENERIC_READ, 0, true), SEQUENTIAL_SCAN);
        assert_eq!(flags_for(GENERIC_READ, NO_BUFFERING | RANDOM_ACCESS, true), RANDOM_ACCESS);
        for access in [GENERIC_WRITE, GENERIC_READ | GENERIC_WRITE, GENERIC_READ | 0x4, 0x1000_0000, 0x0200_0000, 0] {
            assert_eq!(flags_for(access, title, true), title, "{access:#x} keeps its flags");
        }
        let write = NO_BUFFERING | WRITE_THROUGH;
        assert_eq!(flags_for(GENERIC_READ | GENERIC_WRITE, write, true), write);
    }

    #[test]
    fn createfile2_params_are_copied_only_when_their_flags_change() {
        let title = Create2Params {
            size: 32,
            attributes: FILE_ATTRIBUTE_NORMAL,
            flags: NO_BUFFERING | OVERLAPPED,
            qos: 0,
            security: std::ptr::null_mut(),
            template: std::ptr::null_mut(),
        };
        let p = std::ptr::from_ref(&title).cast();
        // SAFETY: valid params of the right size.
        let copy = unsafe { params_for(GENERIC_READ, p, true) }.expect("a read-only open changes");
        assert_eq!(copy.flags, OVERLAPPED | SEQUENTIAL_SCAN);
        assert_eq!(copy.attributes, FILE_ATTRIBUTE_NORMAL);
        assert_eq!(title.flags, NO_BUFFERING | OVERLAPPED, "the title's params are not written");
        // SAFETY: as above.
        unsafe {
            assert!(params_for(GENERIC_READ, p, false).is_none(), "off: the title's own");
            assert!(params_for(GENERIC_READ | GENERIC_WRITE, p, true).is_none(), "writes keep theirs");
            assert!(params_for(GENERIC_READ, std::ptr::null(), true).is_none());
        }
        let odd = Create2Params { size: 24, ..title };
        // SAFETY: readable params; only the size is read when it differs.
        assert!(unsafe { params_for(GENERIC_READ, std::ptr::from_ref(&odd).cast(), true) }.is_none());
    }
}
