//! Redirect only the retail streamer's constant 1.0 load. Leave its alternative
//! mip-bias path and high-speed demotion intact. Adapted from Xiaohu 4.1.0,
//! following Darner and Tequila (GPL-3.0-or-later).

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

const FACTOR: usize = 0xB1_8F8C;
const LOAD: [u8; 8] = [0xC5, 0xFA, 0x10, 0x05, 0x44, 0xDF, 0x4A, 0x05]; // vmovss xmm0, [rip + disp32]

#[rustfmt::skip]
const SITES: &[(usize, &[u8])] = &[
    (0xB1_8F83, &[0x80, 0x3D, 0x66, 0xF8, 0x60, 0x06, 0, 0x74, 0x0A]),
    (FACTOR, &LOAD),
    (0x5FC_6ED8, &1.0f32.to_le_bytes()),
    (0xB1_8F94, &[0xEB, 0x17]),
    // Store the factor, square it and store the square.
    (0xB1_8FB5, &[0xC5, 0xFA, 0x11, 0x05, 0x7F, 0xF8, 0x60, 0x06, 0xC5, 0xFA,
                  0x59, 0xC0, 0xC5, 0xFA, 0x11, 0x05, 0x77, 0xF8, 0x60, 0x06]),
    (0x77_0C6D, &[0xC5, 0xFA, 0x59, 0x05, 0xCB, 0x7B, 0x9B, 0x06]), // scale *= square
];

fn redirected(at: usize, word: usize) -> Option<[u8; 8]> {
    let next = at.checked_add(LOAD.len())?;
    let disp = i32::try_from(word as i128 - next as i128).ok()?;
    let mut code = LOAD;
    code[4..].copy_from_slice(&disp.to_le_bytes());
    Some(code)
}

/// # Safety
/// The original hash and extent describe the mapped image at `base`.
/// The sites are readable in that build and no title thread has started.
pub(crate) unsafe fn install(hash: &str, base: usize, size: usize) {
    // Unknown values must never opt in to an image patch.
    let words = ["1", "on", "yes", "true", "0", "off", "no", "false"];
    if !matches!(
        vx_core::switch::word("REVIVE_TEXTURES_FOR_SCREEN", &words),
        Some("1" | "on" | "yes" | "true")
    ) {
        return;
    }
    // SAFETY: all sites are readable in the identified retail image.
    if !unsafe { super::retail_sites(hash, base, size, SITES) } {
        tracing::warn!("screen textures: unknown build or changed code, skipping");
        return;
    }
    let at = base + FACTOR;
    let Ok(data) = vx_loader::near_data(at, 4) else {
        tracing::warn!("screen textures: no nearby storage");
        return;
    };
    let Some(new) = redirected(at, data) else {
        tracing::warn!("screen textures: data out of range");
        return;
    };
    // SAFETY: near_data gives a private, page-aligned, permanent allocation.
    // The title reads this aligned word as a single float on x86-64.
    let word = unsafe { &*(data as *const AtomicU32) };
    word.store(1.0f32.to_bits(), Relaxed);
    // SAFETY: same instruction, changing only its displacement. The loader
    // also checks the old bytes before writing. Publish only after success.
    match unsafe { vx_loader::patch(at, &LOAD, &new) } {
        Ok(()) => {
            vx_gpu::finer_textures::placed(word);
            tracing::info!("screen textures: enabled with the card memory guard");
        }
        Err(e) => tracing::warn!("screen textures: load unchanged: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operand(at: usize, code: &[u8]) -> usize {
        let disp = i32::from_le_bytes(code[4..8].try_into().unwrap());
        (at + 8).wrapping_add_signed(disp as isize)
    }

    #[test]
    fn the_load_names_one_and_the_view_reads_the_square() {
        assert_eq!(operand(FACTOR, &LOAD), SITES[2].0);
        let (at, kept) = SITES[4];
        let squared = operand(at + 12, &kept[12..]);
        assert_eq!(operand(at, kept) + 4, squared);
        assert_eq!(operand(SITES[5].0, SITES[5].1), squared);
    }

    #[test]
    fn only_a_reachable_operand_can_replace_the_load() {
        let at = 0x1_4000_0000 + FACTOR;
        for delta in [i32::MIN, -16, 0, 16, i32::MAX] {
            let word = (at + 8usize).wrapping_add_signed(delta as isize);
            let new = redirected(at, word).unwrap();
            assert_eq!(new[..4], LOAD[..4]);
            assert_eq!(operand(at, &new), word);
        }
        assert_eq!(redirected(at, at + 8 + (1 << 31)), None);
        assert_eq!(redirected(at, at + 7 - (1 << 31)), None);
        assert_eq!(redirected(usize::MAX, at), None);
    }
}
