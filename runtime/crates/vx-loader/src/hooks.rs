//! Per-build addresses in known title builds.
//!
//! Only per-build offsets live here (nothing of the title
//! itself). Every lookup checks the build's hash first.

/// First 16 hex digits of the BLAKE3 of the Series X 1.0.2.1 executable.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// The watchdog's heartbeat (title+0x71b6338): a time three of the title's
/// functions store there as it advances. The watchdog thread looks at it
/// once a second and ends the process when it has not changed for 30 looks
/// in a row, or when a section the title marked as GPU work has been open
/// for 300 s (the loop's first form only). The handler it calls decodes
/// "GPU Loc Sig" and writes 0x4d8bd421 to address 0: the kill the crash
/// reports show. Only the watchdog reads the heartbeat, and only to see
/// whether it changed, so a value written to it from outside counts as
/// the title advancing.
const HEARTBEAT: usize = 0x71b6338;

/// The address of the title's watchdog heartbeat ([`HEARTBEAT`]) in the
/// image at `base` whose original BLAKE3 is `hash`; `None` for another build.
pub fn watchdog_heartbeat(base: usize, hash: &blake3::Hash) -> Option<usize> {
    hash.to_hex().starts_with(BUILD_1_0_2_1).then_some(base + HEARTBEAT)
}

/// The watchdog's quit flag (bit 0 of the byte at title+0x71b6340): set,
/// its thread leaves before it counts (found in VIctory-NVIDIA #1428).
const WATCHDOG_QUIT: usize = 0x71b6340;

/// Where the watchdog kills the process (title+0x23cf683):
/// `mov dword ptr [0], 0x4d8bd421`.
const WATCHDOG_TRAP: usize = 0x23cf683;
const WATCHDOG_TRAP_BYTES: [u8; 11] = [0xc7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x21, 0xd4, 0x8b, 0x4d];

/// The address of the title's watchdog quit flag ([`WATCHDOG_QUIT`]) in the
/// image at `base` whose original BLAKE3 is `hash`, when the watchdog's trap
/// is where it was found; `None` for another build.
pub fn watchdog_quit_flag(base: usize, hash: &blake3::Hash) -> Option<usize> {
    if !hash.to_hex().starts_with(BUILD_1_0_2_1) {
        return None;
    }
    // SAFETY: inside the mapped image of the build the offsets were read
    // from; code is readable.
    let found = unsafe {
        std::slice::from_raw_parts((base + WATCHDOG_TRAP) as *const u8, WATCHDOG_TRAP_BYTES.len())
    };
    (found == WATCHDOG_TRAP_BYTES).then_some(base + WATCHDOG_QUIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash_with_prefix() -> blake3::Hash {
        blake3::Hash::from_bytes([
            0xb9, 0x9f, 0x87, 0x6b, 0x74, 0xd4, 0xa7, 0x7f, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ])
    }

    #[test]
    fn watchdog_heartbeat_requires_the_known_build_prefix() {
        let good = hash_with_prefix();
        let hex = good.to_hex();
        assert_eq!(hex.len(), 64);
        assert!(hex.starts_with("b99f876b74d4a77f"));
        assert!(hex[16..].bytes().all(|b| b == b'0'));
        assert_eq!(
            watchdog_heartbeat(0x1400_0000, &good),
            Some(0x1400_0000 + 0x71b_6338)
        );
        assert_eq!(watchdog_heartbeat(0, &good), Some(0x71b_6338));

        let mut other = [0u8; 32];
        other[..8].copy_from_slice(&[0xb9, 0x9f, 0x87, 0x6b, 0x74, 0xd4, 0xa7, 0x7f]);
        other[8] = 1;
        let same_prefix = blake3::Hash::from_bytes(other);
        assert_eq!(
            watchdog_heartbeat(0x1400_0000, &same_prefix),
            Some(0x1400_0000 + 0x71b_6338)
        );

        let mut wrong = [0u8; 32];
        wrong[..8].copy_from_slice(&[0xb9, 0x9f, 0x87, 0x6b, 0x74, 0xd4, 0xa7, 0x70]);
        let different = blake3::Hash::from_bytes(wrong);
        assert_eq!(watchdog_heartbeat(0x1400_0000, &different), None);
    }

    #[test]
    fn watchdog_quit_flag_needs_the_build_and_the_trap_bytes_at_the_offset() {
        const HEARTBEAT: usize = 0x71b_6338;
        const QUIT: usize = 0x71b_6340;
        const TRAP: usize = 0x23cf_683;
        const BYTES: [u8; 11] = [0xc7, 0x04, 0x25, 0, 0, 0, 0, 0x21, 0xd4, 0x8b, 0x4d];
        assert_eq!(super::HEARTBEAT, HEARTBEAT);
        assert_eq!(super::WATCHDOG_QUIT, QUIT);
        assert_eq!(super::WATCHDOG_TRAP, TRAP);
        assert_eq!(super::WATCHDOG_TRAP_BYTES, BYTES);
        assert_eq!(BUILD_1_0_2_1.len(), 16);

        let good = hash_with_prefix();
        let mut wrong = [0u8; 32];
        wrong[0] = 0;
        let different = blake3::Hash::from_bytes(wrong);
        assert_eq!(watchdog_quit_flag(0, &different), None);

        let mut image = vec![0u8; TRAP + BYTES.len()];
        let base = image.as_ptr() as usize;
        assert_eq!(watchdog_quit_flag(base, &good), None);
        image[TRAP..].copy_from_slice(&BYTES);
        assert_eq!(watchdog_quit_flag(base, &good), Some(base + QUIT));

        image[TRAP] ^= 1;
        assert_eq!(watchdog_quit_flag(base, &good), None);
        image[TRAP] ^= 1;
        image[TRAP + BYTES.len() - 1] ^= 0x80;
        assert_eq!(watchdog_quit_flag(base, &good), None);
    }
}
