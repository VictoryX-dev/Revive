//! The retail title has a short form of its ray-scene preparation for menus.
//! With RT explicitly disabled, take it and decline the dedicated queue.
//! Finding by Coroq, via Xiaohu 4.1.0 (GPL-3.0-or-later). ReVIve fixes both
//! policies at launch, so no frame hooks, trampolines or live toggles are needed.

const ARG: usize = 0x93_CD9A;
const FULL: [u8; 2] = [0x89, 0xD9]; // mov ecx, ebx
const SHORT: [u8; 2] = [0x31, 0xC9]; // xor ecx, ecx
const QUEUE: usize = 0x325_EDD8;
const ASK: [u8; 5] = [0xE8, 0x23, 0x2C, 0xD3, 0xFE];
const NO: [u8; 5] = [0xB8, 0, 0, 0, 0]; // mov eax, 0

#[rustfmt::skip]
const SITES: &[(usize, &[u8])] = &[
    (ARG, &FULL),
    (ARG + 2, &[0xE8, 0xEF, 0x24, 0xDB, 0]), // call scene preparation
    (0x16E_F290, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54]),
    (0x16E_F2FD, &[0x84, 0xC9, 0x0F, 0x84, 0xCF, 0x28, 0, 0]), // test cl, cl; je short
    (0x1F9_1A00, &[0xB9, 0x40, 0, 0, 0, 0xE9, 0x96, 0xC3, 0x29, 0x03]),
    (QUEUE, &ASK),
    (QUEUE + 5, &[0x48, 0x83, 0xC4, 0x20, 0x88, 0x05, 0xCB, 0xEA, 0x1A, 0x05]), // store al
];

/// Never run with only one change in place. A failure to restore the
/// original queue call is the only fatal case.
fn patch_pair<E: std::fmt::Display>(
    mut patch: impl FnMut(usize, &[u8], &[u8]) -> Result<(), E>,
) -> anyhow::Result<()> {
    if let Err(e) = patch(QUEUE, &ASK, &NO) {
        tracing::warn!("ray scene: queue call unchanged: {e}");
    } else if let Err(e) = patch(ARG, &FULL, &SHORT) {
        patch(QUEUE, &NO, &ASK).map_err(|undo| {
            anyhow::anyhow!("ray scene: argument patch failed ({e}), queue restore failed ({undo})")
        })?;
        tracing::warn!("ray scene: left both sites unchanged: {e}");
    } else {
        tracing::info!("ray scene: RT off, using the title's empty scene and no dedicated queue");
    }
    Ok(())
}

/// # Safety
/// The original hash and extent describe the mapped image at `base`.
/// The builder hooks are final and no title thread has started.
pub(crate) unsafe fn install(hash: &str, base: usize, size: usize) -> anyhow::Result<()> {
    if !vx_gpu::ray_scene_unused() || !vx_core::switch::on_unless_off("REVIVE_RAY_SCENE_REST") {
        return Ok(());
    }
    // SAFETY: all sites are readable in the identified retail image.
    if !unsafe { super::retail_sites(hash, base, size, SITES) } {
        tracing::warn!("ray scene: unknown build or changed code, skipping");
        return Ok(());
    }
    // SAFETY: complete instructions, checked above and again by the loader.
    // The title still calls its own function with its existing ABI.
    patch_pair(|rva, old, new| unsafe { vx_loader::patch(base + rva, old, new) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_calls_name_the_verified_functions() {
        for &(at, bytes) in &[SITES[1], SITES[5]] {
            let disp = i32::from_le_bytes(bytes[1..].try_into().unwrap());
            assert_eq!(bytes[0], 0xE8);
            let dest = (at + 5).wrapping_add_signed(disp as isize);
            assert_eq!(dest, if at == QUEUE { SITES[4].0 } else { SITES[2].0 });
        }
    }

    #[test]
    fn apply_both_or_undo_the_queue_change() {
        for fail in [None, Some(QUEUE), Some(ARG)] {
            let (mut arg, mut queue) = (FULL, ASK);
            patch_pair(|rva, old, new| {
                let bytes = if rva == QUEUE {
                    &mut queue[..]
                } else {
                    &mut arg[..]
                };
                assert_eq!(bytes, old);
                if fail == Some(rva) {
                    return Err("write failed");
                }
                bytes.copy_from_slice(new);
                Ok(())
            })
            .unwrap();
            assert_eq!(
                (arg, queue),
                if fail.is_none() {
                    (SHORT, NO)
                } else {
                    (FULL, ASK)
                }
            );
        }
        let mut writes = 0;
        assert!(
            patch_pair(|_, _, _| {
                writes += 1;
                if writes == 1 {
                    Ok(())
                } else {
                    Err("write failed")
                }
            })
            .is_err()
        );
        assert_eq!(writes, 3);
    }
}
