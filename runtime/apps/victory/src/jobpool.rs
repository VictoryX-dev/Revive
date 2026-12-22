//! More of the frame task graph's parallel-for batch contexts
//! (`VICTORYX_JOBPOOL_SCALE`).
//!
//! Each batch of a parallel-for takes one context (0x9660 bytes) from a
//! lock-free free list the title makes once at boot; the last of the
//! batch's jobs to finish gives it back. With every context taken the next
//! batch asserts (`int3` at title+0x8F_67E7, free-list head 0x1FFFE). The
//! console's job workers always run, so its count suffices there; on a PC
//! whose processor is shared (a recording, a browser) workers can fall
//! behind while batches keep being started, and the run ends.
//!
//! The pool is made with [`DEFAULT_SCALE`] times the count the title's
//! config gives it, at most [`MAX_COUNT`]: memory only, made once, and no
//! batch runs differently while contexts are left. The size lookup is the
//! title's for every pool (its entry a short branch), so it is not detoured:
//! the pool maker's one call of it is aimed at ours, and no other pool's
//! size changes.
//!
//! Ported from larp-more-better/larp-more-better 2f3d9c9
//! (`apps/larp/src/jobpool.rs`, GPL-3.0-or-later).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// The most contexts a scaled pool gets: 4,096 (150 MiB). The title's own
/// limits are far above: a 17-bit index (0x1FFFE marks the empty list) and
/// the pool's u32 byte size.
const MAX_COUNT: u32 = 4096;
/// The largest scale taken.
const MAX_SCALE: u32 = 64;
/// The scale when `VICTORYX_JOBPOOL_SCALE` is unset.
const DEFAULT_SCALE: u32 = 4;

/// The title's lookup, the pool's hash, the scale and a context's bytes.
static LOOKUP: AtomicUsize = AtomicUsize::new(0);
static HASH: AtomicU32 = AtomicU32::new(0);
static SCALE: AtomicU32 = AtomicU32::new(1);
static ELEMENT: AtomicU32 = AtomicU32::new(0);

/// The scale `VICTORYX_JOBPOOL_SCALE` asks for: [`DEFAULT_SCALE`] when
/// unset, `None` (the title's count) for empty, `0`, `1` or an off word,
/// 2 to [`MAX_SCALE`] (more is taken as it), `Err` for anything else.
fn parse_scale(value: Option<&str>) -> Result<Option<u32>, String> {
    let Some(v) = value.map(str::trim) else {
        return Ok(Some(DEFAULT_SCALE));
    };
    if matches!(v.to_ascii_lowercase().as_str(), "" | "off" | "false" | "no") {
        return Ok(None);
    }
    match v.parse::<u32>() {
        Err(_) => Err(format!("VICTORYX_JOBPOOL_SCALE={v} is not a whole number from 0 to {MAX_SCALE}")),
        Ok(0 | 1) => Ok(None),
        Ok(n) => Ok(Some(n.min(MAX_SCALE))),
    }
}

/// The count the pool is made with: `count` times `scale`, at most
/// [`MAX_COUNT`], never fewer than `count`.
fn scaled(count: u32, scale: u32) -> u32 {
    count.saturating_mul(scale).min(MAX_COUNT).max(count)
}

/// MiB of `count` contexts of `element` bytes.
fn mib(count: u32, element: u32) -> f64 {
    (u64::from(count) * u64::from(element)) as f64 / f64::from(1u32 << 20)
}

/// In place of the pool maker's call of the title's
/// `pool_size_lookup(table, buckets, hash, default) -> count`: the lookup,
/// then, for the pool's hash, the scaled count, said once.
extern "system" fn size_looked_up(table: usize, buckets: u32, hash: u32, default: u32) -> u32 {
    // SAFETY: the title's lookup, with its own arguments.
    let lookup: extern "system" fn(usize, u32, u32, u32) -> u32 = unsafe { std::mem::transmute(LOOKUP.load(Ordering::Acquire)) };
    let count = lookup(table, buckets, hash, default);
    if hash != HASH.load(Ordering::Relaxed) {
        return count;
    }
    let made = scaled(count, SCALE.load(Ordering::Relaxed));
    let element = ELEMENT.load(Ordering::Relaxed);
    tracing::info!(
        "job pool: the task graph's batch contexts, the title's {count} ({:.1} MiB), made {made} ({:.1} MiB)",
        mib(count, element),
        mib(made, element),
    );
    made
}

/// Aims the batch pool maker's size lookup at ours in the image at `base`,
/// if it is a build there is a table for. Call before the title runs.
pub fn install(hash: &str, base: usize) {
    let scale = match parse_scale(std::env::var("VICTORYX_JOBPOOL_SCALE").ok().as_deref()) {
        Ok(Some(scale)) => scale,
        Ok(None) => {
            tracing::info!("job pool: the title's count (VICTORYX_JOBPOOL_SCALE)");
            return;
        }
        Err(e) => {
            tracing::warn!("job pool: {e}; the title's count");
            return;
        }
    };
    let Some(p) = vx_game::hooks::hooks(hash).and_then(|h| h.job_pool) else {
        tracing::debug!("hook: none for this build (job pool)");
        return;
    };
    LOOKUP.store(base + p.lookup, Ordering::Release);
    HASH.store(p.hash, Ordering::Relaxed);
    SCALE.store(scale, Ordering::Relaxed);
    ELEMENT.store(p.element_size, Ordering::Relaxed);
    // SAFETY: the table is for this exact image, mapped at `base`; the
    // call's bytes are compared by `call_site`; the hook has the lookup's
    // signature; no title code runs yet.
    match unsafe { vx_loader::call_site(base + p.size_lookup.rva, &p.size_lookup.bytes, size_looked_up as *const () as usize) } {
        Ok(()) => tracing::debug!("hook: the job pool's size lookup at title+{:#x} (scale {scale})", p.size_lookup.rva),
        Err(e) => tracing::warn!("job pool: the title's count; its size lookup at title+{:#x} not placed: {e}", p.size_lookup.rva),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_is_four_unless_asked_otherwise() {
        assert_eq!(parse_scale(None), Ok(Some(4)));
        for off in ["", "0", " 0 ", "1", "off", "no"] {
            assert_eq!(parse_scale(Some(off)), Ok(None), "{off:?}");
        }
        assert_eq!(parse_scale(Some("8")), Ok(Some(8)));
        assert_eq!(parse_scale(Some("1000")), Ok(Some(MAX_SCALE)));
        for bad in ["on", "-2", "2.5"] {
            assert!(parse_scale(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_scaled_count_is_capped_and_never_fewer() {
        assert_eq!(scaled(1, 4), 4);
        assert_eq!(scaled(64, 4), 256);
        assert_eq!(scaled(2000, 4), MAX_COUNT);
        assert_eq!(scaled(5000, 2), 5000);
        assert_eq!(scaled(u32::MAX, 64), u32::MAX);
        // The title's limits: the byte size a u32, the index 17 bits.
        assert!(u64::from(MAX_COUNT) * 0x9660 <= u64::from(u32::MAX));
        assert!(MAX_COUNT < 0x1_FFFE);
        assert!((mib(MAX_COUNT, 0x9660) - 150.375).abs() < 1e-9);
    }

    /// The hook passes every other pool's count through and scales the
    /// batch pool's alone.
    #[test]
    fn only_the_batch_pool_is_scaled() {
        extern "system" fn lookup(_: usize, _: u32, hash: u32, default: u32) -> u32 {
            hash % 100 + default
        }
        LOOKUP.store(lookup as *const () as usize, Ordering::Release);
        HASH.store(0x2B86_8553, Ordering::Relaxed);
        SCALE.store(4, Ordering::Relaxed);
        ELEMENT.store(0x9660, Ordering::Relaxed);
        assert_eq!(size_looked_up(0, 8, 0x1234, 1), 0x1234 % 100 + 1);
        let title = 0x2B86_8553 % 100 + 1;
        assert_eq!(size_looked_up(0, 8, 0x2B86_8553, 1), title * 4);
    }
}
