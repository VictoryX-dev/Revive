//! Room for the things of the world that are there in full
//! (`REVIVE_OBJECT_ROOM`, on unless `0`; build 1.0.2.1 only).
//!
//! Far away a thing of the world is a short entry of its map; coming nearer
//! it is made in full, in a pool the title makes once at its start for
//! 1,500. Nothing asks whether there is room: at the next take from an empty
//! pool the title stops itself (`0x80000003` at title+0x515_566B). A crowded
//! street, with the crowd and the traffic at their most or a longer draw
//! distance, can bring that about on a PC where the console's settings never
//! do.
//!
//! The one call that makes the pool (title+0x5BB_1122) is given twice the
//! count. All that hangs on the count is made from it there or read from the
//! pool, and no other place of the title's code names it: the records of
//! 0x730 bytes, the list of the free ones, the table beside it
//! (title+0x5BB_1017), and the lists of those who go over all of it
//! (title+0x134_EE00 takes 20 bytes of stack for each place, through the
//! title's stack probe). An index has 17 bits, and the two highest are
//! marks. What it costs: 2.6 MB once, and nothing while the game runs.
//!
//! Nothing is drawn or simulated differently: no thing is left out, moved
//! or made later, and the draw distance and the density are the title's.
//! There is only room for more of them at once.
//!
//! Before anything is written the build's BLAKE3 is compared, then the code
//! at three places: the record's size before the call, the take that stops
//! the title, and the call itself (`redirect_call`). One other byte and the
//! pool stays as the title makes it.
//!
//! Ported from Xiaohu 4.1.0 3e0a7d7 (`apps/xiaohu/src/object_room.rs`,
//! GPL-3.0-or-later), which credits Darner with the finding; see
//! `CREDITS.md`.

use vx_loader::callhook::Regs;

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "REVIVE_OBJECT_ROOM";

/// The call that makes the pool, `maker(pool, count: u32, size: u32)`, with
/// the size of a record just before it.
const MADE: usize = 0x5BB_1122;
const MAKER: usize = 0x16C_BE00;
const SIZE_AT: usize = 0x5BB_1114;
const SIZE_CODE: [u8; 6] = [0x41, 0xB8, 0x30, 0x07, 0x00, 0x00]; // mov r8d, 730h
/// The take that stops the title: cmp eax, 1FFFEh; je to its int3.
const TAKE: usize = 0x515_536D;
const TAKE_CODE: [u8; 11] = [0x3D, 0xFE, 0xFF, 0x01, 0x00, 0x0F, 0x84, 0xF3, 0x02, 0x00, 0x00];

/// How many there are now, at least.
const PLACES: u32 = 3_000;

/// The count the pool is made with where the title asks for `asked`. One
/// that is larger already is the title's own business, and none stays none.
fn room(asked: u32) -> u32 {
    if asked == 0 { 0 } else { asked.max(PLACES) }
}

/// Before the maker runs, with its registers: RDX is the count, R8 the size
/// of a record, both u32.
unsafe extern "C" fn making(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers, ours until it goes on.
    let regs = unsafe { &mut *regs };
    let asked = regs.rdx as u32;
    let given = room(asked);
    if given == asked {
        tracing::info!("things of the world: the title's pool keeps its count of {asked}");
        return;
    }
    regs.rdx = u64::from(given);
    let more = u64::from(given - asked) * u64::from(regs.r8 as u32);
    tracing::info!(
        "things of the world: the title's pool holds {given} instead of {asked} ({} KB more, {SWITCH}=0 leaves it)",
        more >> 10
    );
}

/// The first of `places` whose code is another in the image at `base`.
///
/// # Safety
/// The image is mapped at `base` and holds every place.
unsafe fn other_code(base: usize, places: &[(usize, &[u8])]) -> Option<usize> {
    places
        .iter()
        // SAFETY: inside the image, by contract.
        .find(|&&(at, code)| unsafe { std::slice::from_raw_parts(base.wrapping_add(at) as *const u8, code.len()) } != code)
        .map(|&(at, _)| at)
}

/// Has the pool made with more room where the image (BLAKE3 `blake3_hex` at
/// `base`) is the retail build.
///
/// # Safety
/// `base` is the mapped title image, never unmapped; no title thread runs
/// yet.
pub(crate) unsafe fn install(blake3_hex: &str, base: usize) {
    if !vx_core::switch::on_unless_off(SWITCH) {
        tracing::info!("things of the world: the title's pool as the title makes it ({SWITCH}=0)");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!("things of the world: not for this build (1.0.2.1 only), the title's pool stays as it is");
        return;
    }
    // SAFETY: inside the code of the retail image, by its hash.
    if let Some(at) = unsafe { other_code(base, &[(SIZE_AT, &SIZE_CODE), (TAKE, &TAKE_CODE)]) } {
        tracing::warn!("things of the world: title+{at:#x} is not the code expected, the pool stays as it is");
        return;
    }
    // SAFETY: by contract; the call is compared with the maker's address
    // first, and nothing is written when it is another.
    if let Err(e) = unsafe { vx_loader::callhook::redirect_call(base + MADE, base + MAKER, making) } {
        tracing::warn!("things of the world: the title's pool stays as it is: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_smaller_count_is_raised_and_no_count_is_lowered() {
        for asked in [1, 1_500, 2_999] {
            assert_eq!(room(asked), PLACES);
        }
        for kept in [0, PLACES, 4_000, u32::MAX] {
            assert_eq!(room(kept), kept);
        }
        // An index has 17 bits: 0x1FFFF is nothing, 0x1FFFE ends the list
        // of the free ones.
        const { assert!(PLACES < 0x1_FFFE) };
        // Twice the title's, and what the lists on the stack take then.
        assert_eq!(PLACES, 2 * 1_500);
        assert_eq!(PLACES * 20, 60_000);
    }

    /// The registers of the title's call: the count is changed, all of its
    /// register, and nothing else.
    #[test]
    fn the_maker_is_given_the_larger_count() {
        let mut regs = Regs { r11: 1, r10: 2, r9: 3, r8: 0x730, rdx: 0xAB_0000_05DC, rcx: 5, rax: 6, flags: 7, ret: 8 };
        // SAFETY: registers of the test's own.
        unsafe { making(&mut regs) };
        assert_eq!(regs.rdx, u64::from(PLACES));
        assert_eq!((regs.r11, regs.r10, regs.r9, regs.r8), (1, 2, 3, 0x730));
        assert_eq!((regs.rcx, regs.rax, regs.flags, regs.ret), (5, 6, 7, 8));
        // A count that is larger already, and none, go on as they came.
        for kept in [0u64, 4_000] {
            regs.rdx = kept;
            // SAFETY: as above.
            unsafe { making(&mut regs) };
            assert_eq!(regs.rdx, kept);
        }
    }

    #[test]
    fn the_places_are_those_of_the_titles_bytes() {
        // E8 D9 AC B1 FB at +0x5BB1122.
        assert!(vx_loader::callhook::is_call_to(&[0xE8, 0xD9, 0xAC, 0xB1, 0xFB], MADE, MAKER));
        assert!(SIZE_AT + SIZE_CODE.len() <= MADE);
        assert_eq!(u32::from_le_bytes(SIZE_CODE[2..].try_into().unwrap()), 0x730);
        // The jump of a take from an empty pool ends where the crash
        // reports say.
        let by = i32::from_le_bytes(TAKE_CODE[7..].try_into().unwrap());
        assert_eq!((TAKE + TAKE_CODE.len()).wrapping_add_signed(by as isize), 0x515_566B);
    }

    /// The retail build's executable itself, which is only read
    /// (`REVIVE_TEST_TITLE_EXE=<file>`, outside the repository): the
    /// three places hold the bytes written down here, and the pool's count
    /// is named nowhere else near them.
    #[test]
    #[ignore = "needs the title's executable, outside the repository"]
    fn the_places_are_those_of_the_retail_image() {
        let path = std::env::var_os("REVIVE_TEST_TITLE_EXE").expect("REVIVE_TEST_TITLE_EXE names the executable");
        let file = std::fs::read(&path).expect("the title's executable is read");
        assert_eq!(blake3::hash(&file).to_hex().as_str(), RETAIL_BUILD, "another build");
        let image = vx_pe::ImageInfo::parse(&file).expect("a PE image");
        let bytes = |at: usize, len: usize| {
            let at = image.rva_to_file_offset(at as u32).expect("inside a section") as usize;
            &file[at..at + len]
        };
        assert_eq!(bytes(SIZE_AT, SIZE_CODE.len()), SIZE_CODE);
        assert_eq!(bytes(TAKE, TAKE_CODE.len()), TAKE_CODE);
        assert!(vx_loader::callhook::is_call_to(bytes(MADE, 5), MADE, MAKER));
        // The take's jump ends at the title's `int3`.
        assert_eq!(bytes(0x515_566B, 1), [0xCC]);
    }

    /// A mock of the title's image around the three places: one other byte
    /// at any of them, and nothing is written.
    #[test]
    fn one_other_byte_leaves_the_pool_as_the_title_makes_it() {
        const FIRST: usize = 0x5BB_1100;
        let mut image = [0xCCu8; 0x40];
        image[SIZE_AT - FIRST..][..SIZE_CODE.len()].copy_from_slice(&SIZE_CODE);
        // SAFETY: the test's own memory, which holds the place.
        let other = |image: &[u8; 0x40]| unsafe {
            other_code((image.as_ptr() as usize).wrapping_sub(FIRST), &[(SIZE_AT, &SIZE_CODE)])
        };
        assert_eq!(other(&image), None);
        for byte in 0..SIZE_CODE.len() {
            let mut changed = image;
            changed[SIZE_AT - FIRST + byte] ^= 1;
            assert_eq!(other(&changed), Some(SIZE_AT), "byte {byte}");
        }
        // The call: any other bytes there are no call of the maker.
        let call = [0xE8, 0xD9, 0xAC, 0xB1, 0xFB];
        for byte in 0..call.len() {
            let mut changed = call;
            changed[byte] ^= 1;
            assert!(!vx_loader::callhook::is_call_to(&changed, MADE, MAKER), "byte {byte}");
        }
    }
}
