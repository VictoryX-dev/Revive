//! Two places that go to something that is not there.
//!
//! - `model`: the check "is this model loaded" (title+0x4E6_8560) takes the
//!   handle that means no model, makes its number -1 and reads 16 GB behind
//!   its table (title+0x4E6_8581). It answers "no" for it now, which its
//!   callers know from a model that has not come yet. Every other handle
//!   takes the instructions it took.
//! - `interior`: the search through the interiors (title+0x50E_7310) reads
//!   the bounds of one that is not made whole yet at address 0x70. It gets
//!   an empty box for it now, which it passes over by itself. An interior
//!   that is there gives its own bounds, as before.
//!
//! The reference has three more here. `child` is in this runtime already
//! (`REVIVE_CHILD_GUARD`); `page` and `settings` are not ported.
//!
//! Ported from Xiaohu 4.1.0 3e0a7d7
//! (`apps/xiaohu/src/title_ends/missing_parts.rs`, GPL-3.0-or-later). The
//! findings are in `CREDITS.md`.

use vx_loader::DetourError;

use super::{Guard, Site};

pub(super) const MODEL: Guard = Guard {
    name: "model",
    ends: "a thing without a model can end the game",
    sites: &MODEL_SITES,
    place: place_model,
};
pub(super) const INTERIOR: Guard = Guard {
    name: "interior",
    ends: "an interior that is still being made can end the game",
    sites: &INTERIOR_SITES,
    place: place_interior,
};

/// The whole check. Its last two instructions are for the handle of no
/// model: `mov eax, -1` and `jmp` to the read.
const CHECK: usize = 0x4E6_8560;
const NO_MODEL: usize = 0x4E6_85C1;
const NO_MODEL_CODE: [u8; 7] = [0xB8, 0xFF, 0xFF, 0xFF, 0xFF, 0xEB, 0xAE];
/// `xor ebx, ebx` (the answer), `jmp` to the check's end, three bytes never
/// reached.
const ANSWERS_NO: [u8; 7] = [0x31, 0xDB, 0xEB, 0xCE, 0xCC, 0xCC, 0xCC];
#[rustfmt::skip]
static MODEL_SITES: [Site; 1] = [Site { at: CHECK, code: &[
    0x56, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x89, 0xC8, 0x89, 0xCE, 0x25, 0xFF, 0xFF, 0xFF, 0x0F, 0x3D, 0xFF, 0xFF,
    0xFF, 0x0F, 0x74, 0x4B, 0x48, 0x8B, 0x0D, 0x1B, 0x40, 0xD6, 0x05, 0x89, 0xC0, 0xB3, 0x01, 0x66, 0x83, 0x3C,
    0x81, 0xFF, 0x75, 0x0B, 0x89, 0xF1, 0xE8, 0x41, 0x00, 0x00, 0x00, 0x84, 0xC0, 0x74, 0x09, 0x89, 0xD8, 0x48,
    0x83, 0xC4, 0x28, 0x5B, 0x5E, 0xC3, 0x0F, 0xB7, 0x15, 0x65, 0x4C, 0xD6, 0x05, 0x48, 0x8B, 0x0D, 0x56, 0x4C,
    0xD6, 0x05, 0x41, 0x89, 0xF0, 0xE8, 0x7E, 0x9E, 0xF3, 0xFF, 0x48, 0x8D, 0x0D, 0x67, 0x23, 0x7E, 0x02, 0x48,
    0x39, 0xC8, 0x0F, 0x94, 0xC3, 0xEB, 0xD2, 0xB8, 0xFF, 0xFF, 0xFF, 0xFF, 0xEB, 0xAE,
] }];

/// # Safety
/// [`Guard::place`].
unsafe fn place_model(base: usize) -> Result<(), DetourError> {
    // SAFETY: whole instructions for whole instructions, just compared; one
    // branch comes there, to the first.
    unsafe { vx_loader::patch(base.wrapping_add(NO_MODEL), &NO_MODEL_CODE, &ANSWERS_NO) }
}

/// `call` of [`BOUNDS`], whose answer is the address of two corners: the
/// least and the greatest.
const ASKS_BOUNDS: usize = 0x50E_7329;
const ASKS_BOUNDS_CODE: [u8; 5] = [0xE8, 0xE2, 0x02, 0x00, 0x00];
const BOUNDS: usize = 0x50E_7610;
#[rustfmt::skip]
static INTERIOR_SITES: [Site; 2] = [
    // The interior's bounds are asked for and compared, and an empty box
    // goes to the next.
    Site { at: 0x50E_7316, code: &[
        0x45, 0x8B, 0x6F, 0x08, 0x49, 0x8B, 0x1F, 0x45, 0x0F, 0xAF, 0xEC, 0x4A, 0x8B, 0x8C, 0x2B, 0x88, 0x01, 0x00, 0x00,
        0xE8, 0xE2, 0x02, 0x00, 0x00, 0xC5, 0xF8, 0x28, 0x08, 0xC5, 0xF8, 0x28, 0x50, 0x10, 0xC5, 0xF0, 0xC2, 0xC2, 0x02,
        0xC5, 0xF8, 0x50, 0xC0, 0xF6, 0xD0, 0xA8, 0x07, 0x0F, 0x85, 0x9C, 0x00, 0x00, 0x00,
    ] },
    Site { at: BOUNDS, code: &[0x48, 0x8D, 0x41, 0x70, 0xC3] }, // lea rax, [rcx+70h]; ret
];

/// In the place of [`BOUNDS`] at that call: the same for an interior with
/// bounds, else the address of an empty box behind the code (on 16 bytes,
/// as the code itself stands on 16). `rax` alone is changed, and the flags,
/// which the title sets anew before it reads one.
fn bounds() -> Vec<u8> {
    #[rustfmt::skip]
    let mut code = vec![
        0x48, 0x8D, 0x41, 0x70,                   // lea rax, [rcx+70h]
        0x48, 0x85, 0xC9,                         // test rcx, rcx
        0x75, 0x07,                               // jne to the end
        0x48, 0x8D, 0x05, 0x10, 0x00, 0x00, 0x00, // lea rax, [the box]
        0xC3,                                     // ret
    ];
    code.resize(32, 0xCC);
    for corner in [f32::MAX, f32::MIN] {
        code.extend([corner; 4].iter().flat_map(|c| c.to_le_bytes()));
    }
    code
}

/// # Safety
/// [`Guard::place`].
unsafe fn place_interior(base: usize) -> Result<(), DetourError> {
    // SAFETY: a whole call, just compared, whose callee `bounds` stands in
    // for; it ends in `ret` as the callee does.
    unsafe { vx_loader::call_stub_sized(base.wrapping_add(ASKS_BOUNDS), &ASKS_BOUNDS_CODE, &bounds(), false) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The check's end: `mov eax, ebx`, and its registers back.
    const CHECK_ENDS: usize = 0x4E6_8593;

    fn inside(sites: &'static [Site], at: usize, code: &[u8]) -> bool {
        sites.iter().any(|s| at >= s.at && s.code.get(at - s.at..).is_some_and(|rest| rest.starts_with(code)))
    }

    #[test]
    fn what_is_changed_is_what_was_compared() {
        assert!(inside(&MODEL_SITES, NO_MODEL, &NO_MODEL_CODE));
        assert!(inside(&INTERIOR_SITES, ASKS_BOUNDS, &ASKS_BOUNDS_CODE));
        assert_eq!(ASKS_BOUNDS + 5 + ASKS_BOUNDS_CODE[1] as usize + (ASKS_BOUNDS_CODE[2] as usize) * 256, BOUNDS);
        // The check: the handle of no model is the only way to the two
        // instructions changed, and the answer goes out by the check's end.
        let short = |at: usize, code: &[u8], jump: usize| (at + jump + 2).wrapping_add_signed(code[jump + 1] as i8 as isize);
        let check = MODEL_SITES[0].code;
        assert_eq!(short(CHECK, check, 20), NO_MODEL, "je for the handle of no model");
        assert_eq!(short(NO_MODEL, &ANSWERS_NO, 2), CHECK_ENDS);
        assert!(inside(&MODEL_SITES, CHECK_ENDS, &[0x89, 0xD8, 0x48, 0x83, 0xC4, 0x28, 0x5B, 0x5E, 0xC3]));
        assert_eq!(NO_MODEL + NO_MODEL_CODE.len(), CHECK + check.len(), "the check ends with them");
        assert_eq!(NO_MODEL_CODE.len(), ANSWERS_NO.len());
        // The stub does what the title's callee does, first.
        assert_eq!(bounds()[..4], INTERIOR_SITES[1].code[..4]);
        assert_eq!(bounds().len(), 64);
    }

    #[cfg(windows)]
    mod run {
        use super::super::super::tests::Image;
        use super::*;

        #[test]
        fn the_titles_check_says_no_for_no_model() {
            // The table's address stands far off in the title: the read
            // before it is left out here.
            let image = Image::of(&MODEL_SITES, &[]);
            // SAFETY: the site stands there, and nothing runs it yet.
            unsafe { place_model(image.base) }.expect("placed");
            // SAFETY: the title's own check. The handle of no model comes
            // to no other memory now.
            let check: extern "system" fn(u32) -> u32 = unsafe { std::mem::transmute(image.at(CHECK)) };
            assert_eq!(check(0x0FFF_FFFF) as u8, 0);
            assert_eq!(check(u32::MAX) as u8, 0);
        }

        #[test]
        fn an_interior_without_bounds_is_an_empty_box() {
            // ask(the interior): its first corner's x less its second's.
            let before = [0x48u8, 0x83, 0xEC, 0x28]; // sub rsp, 28h
            #[rustfmt::skip]
            let after = [
                0x0F, 0x28, 0x00,             // movaps xmm0, [rax]
                0xF3, 0x0F, 0x5C, 0x40, 0x10, // subss xmm0, [rax+10h]
                0x48, 0x83, 0xC4, 0x28, 0xC3, // add rsp, 28h; ret
            ];
            let more = [
                (ASKS_BOUNDS - 4, &before[..]),
                (ASKS_BOUNDS, &ASKS_BOUNDS_CODE[..]),
                (ASKS_BOUNDS + 5, &after[..]),
            ];
            let image = Image::of(&INTERIOR_SITES[1..], &more);
            // SAFETY: the code just put together, for this signature.
            let ask: extern "system" fn(*const Interior) -> f32 = unsafe { std::mem::transmute(image.at(ASKS_BOUNDS - 4)) };
            #[repr(C, align(16))]
            struct Interior([f32; 40]);
            let mut interior = Interior([0.0; 40]);
            interior.0[0x70 / 4] = 2.0;
            interior.0[0x80 / 4] = 5.0;
            assert_eq!(ask(&interior), -3.0, "the title's own callee");
            // SAFETY: the call stands there, and nothing runs it now.
            unsafe { place_interior(image.base) }.expect("placed");
            assert_eq!(ask(&interior), -3.0, "an interior with bounds gives its own");
            // The least corner lies above the greatest: empty in every
            // direction.
            assert!(ask(std::ptr::null()) > 0.0);
            let code = bounds();
            let number = |at: usize| f32::from_le_bytes(code[at..at + 4].try_into().unwrap());
            assert!((0..4).all(|n| number(32 + n * 4) > number(48 + n * 4)) && code.len() == 64);
        }

        /// The title's own comparison of the box (`vcmpleps`, the mask's
        /// three low bits): the empty box goes to the next interior, and a
        /// box with room in it does not.
        #[test]
        fn the_titles_comparison_passes_the_empty_box_over() {
            if !std::arch::is_x86_feature_detected!("avx") {
                return;
            }
            // The site from the call on, with the test's ends: 0 behind the
            // jump not taken, 1 where the title goes to the next.
            let site = &INTERIOR_SITES[0];
            let from_call = ASKS_BOUNDS - site.at;
            let compares = &site.code[from_call..];
            let next = site.at + site.code.len() + 0x9C;
            let before = [0x48u8, 0x83, 0xEC, 0x28]; // sub rsp, 28h
            let more = [
                (ASKS_BOUNDS - 4, &before[..]),
                (ASKS_BOUNDS, compares),
                // xor eax, eax; add rsp, 28h; ret
                (site.at + site.code.len(), &[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0xC3][..]),
                // mov eax, 1; add rsp, 28h; ret
                (next, &[0xB8, 0x01, 0x00, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x28, 0xC3][..]),
            ];
            let image = Image::of(&INTERIOR_SITES[1..], &more);
            // SAFETY: the call stands there, and nothing runs it yet.
            unsafe { place_interior(image.base) }.expect("placed");
            // SAFETY: the title's instructions between ends of the test's.
            let passed_over: extern "system" fn(*const Interior) -> u32 = unsafe { std::mem::transmute(image.at(ASKS_BOUNDS - 4)) };
            #[repr(C, align(16))]
            struct Interior([f32; 40]);
            let mut interior = Interior([0.0; 40]);
            for n in 0..3 {
                interior.0[0x70 / 4 + n] = -1.0;
                interior.0[0x80 / 4 + n] = 1.0;
            }
            assert_eq!(passed_over(&interior), 0, "a box with room in it is looked at");
            assert_eq!(passed_over(std::ptr::null()), 1, "no interior: on to the next");
        }
    }
}
