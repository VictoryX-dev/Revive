//! Places where the title ends the game, or stands still for good, over
//! something its own code does not look at, build 1.0.2.1 only:
//! `REVIVE_TITLE_ENDS`. Unset, all of the guards are in; `1` the same, `0`
//! none, names with commas between them only those ([`GUARDS`]).
//!
//! Each was found and explained by other projects, from what their players
//! met on PCs: more frames a second than on the console, threads that lose
//! their processor for a while, more of the world loaded at once. Each
//! place was read again in the title's code before it was written down
//! here.
//!
//! Every guard compares all the code it goes by first, after the build's
//! BLAKE3, and changes nothing when a byte differs. None changes what
//! happens while the title's own code goes well: nothing is drawn, loaded
//! or simulated differently, and the only work added to a path that runs
//! is a test of a register or two. `saves` alone changes a number the title
//! goes by: how many of its frames it waits before it gives a save up.
//!
//! Two of the reference's guards are in this runtime already and are not
//! made again: a part of a thing that is gone (`REVIVE_CHILD_GUARD`,
//! `vx-hle` `crashguard.rs`) and the room of the render phases' queue
//! (`hooks::phase_queue_room`). Its others are not ported.
//!
//! Ported from Xiaohu 4.1.0 3e0a7d7 (`apps/xiaohu/src/title_ends.rs` and
//! three of its modules, GPL-3.0-or-later); who found what is in
//! `CREDITS.md`.

mod late_lists;
mod lost_entity;
mod missing_parts;

use vx_loader::DetourError;

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const SWITCH: &str = "REVIVE_TITLE_ENDS";

/// A place in the title and the code that stands there.
struct Site {
    at: usize,
    code: &'static [u8],
}

struct Guard {
    /// Its name in the switch and in the log.
    name: &'static str,
    /// What can happen without it.
    ends: &'static str,
    /// All the code it goes by.
    sites: &'static [Site],
    /// Puts it in the image at the address given.
    ///
    /// # Safety
    /// The image is mapped there for good, `sites` were just compared in
    /// it, and none of the title's code runs yet.
    place: unsafe fn(usize) -> Result<(), DetourError>,
}

const GUARDS: &[Guard] = &[
    lost_entity::GUARD,
    missing_parts::MODEL,
    missing_parts::INTERIOR,
    late_lists::REQUESTS,
    late_lists::UPLOADS,
    late_lists::SAVES,
];

/// Whether the guard `name` is asked for by the switch's value: by none or
/// an on word all are, by an off word none, else those it names.
fn wanted(value: Option<&str>, name: &str) -> bool {
    let value = value.unwrap_or_default().trim();
    if value.is_empty() {
        return true;
    }
    match vx_core::switch::on_off(value) {
        Some(on) => on,
        None => value.split(',').any(|word| word.trim().eq_ignore_ascii_case(name)),
    }
}

/// The words between the commas of the switch's value that name no guard;
/// none for a word that turns all on or off. For the log: a name written
/// wrong does nothing, and a run is wasted before anybody sees it.
fn unknown(value: &str) -> Vec<&str> {
    let value = value.trim();
    if vx_core::switch::on_off(value).is_some() {
        return Vec::new();
    }
    let known = |word: &str| GUARDS.iter().any(|guard| guard.name.eq_ignore_ascii_case(word));
    value.split(',').map(str::trim).filter(|word| !word.is_empty() && !known(word)).collect()
}

/// The first of `sites` whose code is another in the image at `base`.
///
/// # Safety
/// The image is mapped at `base` and holds every site.
unsafe fn other_code(base: usize, sites: &[Site]) -> Option<usize> {
    let is = |site: &Site| {
        let at = base.wrapping_add(site.at) as *const u8;
        // SAFETY: inside the image, by contract.
        unsafe { std::slice::from_raw_parts(at, site.code.len()) == site.code }
    };
    sites.iter().find(|site| !is(site)).map(|site| site.at)
}

/// Puts the guards asked for in, when the image (BLAKE3 `blake3_hex` at
/// `base`) is the retail build. One line in the log for each.
///
/// # Safety
/// `base` is the mapped title image, never unmapped; no title thread runs
/// yet.
pub(crate) unsafe fn install(blake3_hex: &str, base: usize) {
    let value = std::env::var(SWITCH).ok();
    for word in value.as_deref().map(unknown).unwrap_or_default() {
        tracing::warn!("title ends: {SWITCH} names no guard \"{word}\"");
    }
    let mut asked = GUARDS.iter().filter(|guard| wanted(value.as_deref(), guard.name)).peekable();
    if asked.peek().is_none() {
        tracing::info!("title ends: no guard is asked for ({SWITCH}), the title's code as it is");
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::info!("title ends: not for this build (1.0.2.1 only), nothing changed");
        return;
    }
    for guard in asked {
        // SAFETY: inside the code of the retail image, by its hash.
        if let Some(at) = unsafe { other_code(base, guard.sites) } {
            tracing::warn!("title ends: {}: title+{at:#x} is not the code expected, left as it is", guard.name);
            continue;
        }
        // SAFETY: the sites were just compared; no title thread runs yet,
        // by contract.
        match unsafe { (guard.place)(base) } {
            Ok(()) => tracing::info!("title ends: {} is guarded ({})", guard.name, guard.ends),
            Err(e) => tracing::warn!("title ends: {}: left as the title has it: {e}", guard.name),
        }
    }
}

/// The render thread begins a frame.
pub(crate) fn frame() {
    lost_entity::tell();
}

/// `jmp` to `address`, wherever it stands: no register and no flag is
/// touched.
fn jump_to(address: usize) -> [u8; 14] {
    let mut code = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    code[6..].copy_from_slice(&(address as u64).to_le_bytes());
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guard_goes_in_unless_the_switch_leaves_it_out() {
        for unsaid in [None, Some(""), Some(" ")] {
            assert!(GUARDS.iter().all(|guard| wanted(unsaid, guard.name)), "{unsaid:?}");
        }
        for off in [Some("0"), Some(" off "), Some("something"), Some("\"0\"")] {
            assert!(GUARDS.iter().all(|guard| !wanted(off, guard.name)), "{off:?}");
        }
        for on in ["1", "on", " YES "] {
            assert!(GUARDS.iter().all(|guard| wanted(Some(on), guard.name)), "{on:?}");
        }
        for guard in GUARDS {
            let one = format!("nothing, {} ", guard.name.to_uppercase());
            for other in GUARDS {
                assert_eq!(wanted(Some(&one), other.name), other.name == guard.name);
            }
            assert_eq!(unknown(&one), ["nothing"]);
        }
        assert!(unknown("1").is_empty() && unknown("").is_empty() && unknown("requests, uploads,").is_empty());
        // All but one, as the documentation says it.
        let all_but_saves = "lookup,model,interior,requests,uploads";
        let left_out: Vec<_> = GUARDS.iter().map(|g| g.name).filter(|name| !wanted(Some(all_but_saves), name)).collect();
        assert_eq!(left_out, ["saves"]);
        assert!(unknown(all_but_saves).is_empty());
    }

    #[test]
    fn the_names_differ_and_are_words_of_the_switch() {
        for (n, guard) in GUARDS.iter().enumerate() {
            assert!(!guard.name.contains([',', ' ', '"']) && !guard.sites.is_empty());
            assert!(vx_core::switch::on_off(guard.name).is_none(), "{} would turn all on or off", guard.name);
            assert!(GUARDS[..n].iter().all(|other| other.name != guard.name));
        }
    }

    #[test]
    fn one_other_byte_leaves_the_title_alone() {
        static SITES: [Site; 2] = [Site { at: 2, code: &[7, 8] }, Site { at: 9, code: &[5] }];
        let mut image = [0u8; 16];
        image[2..4].copy_from_slice(&[7, 8]);
        image[9] = 5;
        // SAFETY: this test's own memory, which holds both.
        let other = |image: &[u8; 16]| unsafe { other_code(image.as_ptr() as usize, &SITES) };
        assert_eq!(other(&image), None);
        image[9] = 6;
        assert_eq!(other(&image), Some(9));
        image[3] = 0;
        assert_eq!(other(&image), Some(2));
    }

    /// Every guard, in a mock of the title's image that holds its sites:
    /// with the retail build's bytes nothing differs, and with any one byte
    /// of any site changed the guard is told so and stays out.
    #[test]
    fn every_guard_refuses_a_mock_image_with_one_byte_changed() {
        for guard in GUARDS {
            let first = guard.sites.iter().map(|s| s.at).min().unwrap();
            let end = guard.sites.iter().map(|s| s.at + s.code.len()).max().unwrap();
            let mut image = vec![0xCCu8; end - first];
            for site in guard.sites {
                image[site.at - first..][..site.code.len()].copy_from_slice(site.code);
            }
            // SAFETY: the test's own memory, which holds every site.
            let other = |image: &[u8]| unsafe { other_code((image.as_ptr() as usize).wrapping_sub(first), guard.sites) };
            assert_eq!(other(&image), None, "{}", guard.name);
            for site in guard.sites {
                for byte in 0..site.code.len() {
                    let at = site.at - first + byte;
                    image[at] ^= 0x01;
                    assert_eq!(other(&image), Some(site.at), "{}: title+{:#x}", guard.name, site.at + byte);
                    image[at] ^= 0x01;
                }
            }
        }
    }

    /// No two guards go by the same bytes of the title, and none by bytes
    /// the pool of the world's things is made at (`object_room`).
    #[test]
    fn no_two_guards_share_a_byte_of_the_title() {
        let mut spans: Vec<(usize, usize, &str)> =
            GUARDS.iter().flat_map(|g| g.sites.iter().map(|s| (s.at, s.at + s.code.len(), g.name))).collect();
        spans.push((0x5BB_1114, 0x5BB_1127, "object room"));
        spans.push((0x515_536D, 0x515_5378, "object room"));
        spans.sort();
        for pair in spans.windows(2) {
            assert!(pair[0].1 <= pair[1].0, "{pair:x?}");
        }
    }

    /// The retail build's executable itself, which is only read
    /// (`REVIVE_TEST_TITLE_EXE=<file>`, outside the repository): every
    /// site of every guard holds the bytes written down here.
    #[test]
    #[ignore = "needs the title's executable, outside the repository"]
    fn the_sites_are_those_of_the_retail_image() {
        let path = std::env::var_os("REVIVE_TEST_TITLE_EXE").expect("REVIVE_TEST_TITLE_EXE names the executable");
        let file = std::fs::read(&path).expect("the title's executable is read");
        assert_eq!(blake3::hash(&file).to_hex().as_str(), RETAIL_BUILD, "another build");
        let image = vx_pe::ImageInfo::parse(&file).expect("a PE image");
        let mut compared = 0;
        for guard in GUARDS {
            for site in guard.sites {
                let at = image.rva_to_file_offset(site.at as u32).expect("inside a section") as usize;
                assert_eq!(&file[at..at + site.code.len()], site.code, "{}: title+{:#x}", guard.name, site.at);
                compared += site.code.len();
            }
        }
        println!("{} guards, {compared} bytes of the title's code compared", GUARDS.len());
    }

    /// A piece of the title's address space, for tests that run the title's
    /// own instructions with a guard in them.
    #[cfg(windows)]
    pub(super) struct Image {
        pub(super) base: usize,
        pages: usize,
    }

    #[cfg(windows)]
    impl Image {
        /// `sites` and `more` at their places, from the first to the last;
        /// `int3` between them.
        pub(super) fn of(sites: &[Site], more: &[(usize, &[u8])]) -> Self {
            use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
            let places: Vec<(usize, &[u8])> = sites.iter().map(|s| (s.at, s.code)).chain(more.iter().copied()).collect();
            let first = places.iter().map(|p| p.0).min().unwrap() & !0xFFFF;
            let end = places.iter().map(|p| p.0 + p.1.len()).max().unwrap();
            let len = end - first;
            // SAFETY: new memory for this test.
            let pages = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
            assert_ne!(pages, 0);
            // SAFETY: the memory just taken.
            unsafe { std::ptr::write_bytes(pages as *mut u8, 0xCC, len) };
            for &(at, code) in &places {
                // SAFETY: inside the memory just taken.
                unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), (pages + at - first) as *mut u8, code.len()) };
            }
            Self { base: pages.wrapping_sub(first), pages }
        }

        /// The address of the title's `at`.
        pub(super) fn at(&self, at: usize) -> usize {
            self.base.wrapping_add(at)
        }
    }

    #[cfg(windows)]
    impl Drop for Image {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            // SAFETY: taken in `of`; the test is through with it.
            unsafe { VirtualFree(self.pages as *mut _, 0, MEM_RELEASE) };
        }
    }
}
