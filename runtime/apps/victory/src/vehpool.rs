//! The vehicles' GPU buffer pool's update under its nodes lock for its
//! whole length (`VICTORYX_VEHICLE_POOL_LOCK`, off by default).
//!
//! The vehicles keep their per-object GPU data in a two-layer pool whose
//! nodes (a free list and physical neighbours) one lock of the title's
//! guards (title+0x76B_8E70). The per-object update (title+0xBC_0380, called
//! once, at title+0x82_CD41) takes that lock in separate steps: to find a
//! free node, to unlink it and to give one back. Between them another job
//! may find the same node, and two vehicles then share a block or the free
//! list is broken; another runtime traced its crashes in the pool's code to
//! this. With the switch on, the update's one call is aimed at ours, which
//! takes the same lock around the whole update with the title's own acquire
//! and release; the lock is recursive, so the update's own acquires nest.
//!
//! What it costs: updates of different vehicles that ran side by side wait
//! for each other. That is a timing change, hence off until a soak shows
//! the crash it is for, and an A/B shows no loss.
//!
//! Every byte the change relies on (the call, the acquire's and the
//! release's first instructions, and six places of the pool's code) is
//! compared with the retail build's before it is placed; any other build
//! keeps the title's. The acquire is compared before `spinfix` (installed
//! after this) may replace its entry; ours then reaches the same lock.
//!
//! Ported from PengVIn bd66bed (`crates/pengvin-loader/src/vehicle_pool.rs`,
//! its lock alone; GPL-3.0-or-later).

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// The title's acquire and release `(lock)`, the update and the nodes lock.
static ACQUIRE: AtomicUsize = AtomicUsize::new(0);
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static UPDATE: AtomicUsize = AtomicUsize::new(0);
static LOCK: AtomicUsize = AtomicUsize::new(0);

/// `VICTORYX_VEHICLE_POOL_LOCK`: on for `1` or an on word, off otherwise.
fn enabled(value: Option<&str>) -> bool {
    matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("1" | "on" | "true" | "yes"))
}

/// Where a direct call (`E8` and a 32-bit displacement) at `at` goes.
fn call_target(at: usize, bytes: &[u8; 5]) -> usize {
    let rel = i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    (at as i64 + 5 + i64::from(rel)) as usize
}

/// The update `(object, size, object + 0x50) -> rax`, with the nodes lock
/// held around it; `r9` is passed on as it came.
extern "system" fn update_locked(object: usize, size: usize, part: usize, r9: usize) -> usize {
    // SAFETY: the title's acquire and release `(lock)` and its update, as
    // `install` found them (or a test's stand-ins).
    let (acquire, release, update) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(usize)>(ACQUIRE.load(Relaxed)),
            std::mem::transmute::<usize, extern "system" fn(usize)>(RELEASE.load(Relaxed)),
            std::mem::transmute::<usize, extern "system" fn(usize, usize, usize, usize) -> usize>(UPDATE.load(Relaxed)),
        )
    };
    let lock = LOCK.load(Relaxed);
    acquire(lock);
    let result = update(object, size, part, r9);
    release(lock);
    result
}

/// The places that differ from the retail build's bytes.
fn differences(base: usize, size: usize, checks: &[(usize, &[u8])]) -> Vec<usize> {
    checks
        .iter()
        .filter(|&&(rva, want)| {
            rva + want.len() > size
                // SAFETY: inside the mapped image (its size checked first).
                || unsafe { std::slice::from_raw_parts((base + rva) as *const u8, want.len()) } != want
        })
        .map(|&(rva, _)| rva)
        .collect()
}

/// Aims the update's call at [`update_locked`] if asked and the image is
/// the retail build's.
pub fn install(hash: &str, base: usize, size: usize) {
    if !enabled(std::env::var("VICTORYX_VEHICLE_POOL_LOCK").ok().as_deref()) {
        return;
    }
    let Some(p) = vx_game::hooks::hooks(hash).and_then(|h| h.vehicle_pool) else {
        tracing::info!("vehicle pool lock: none for this build");
        return;
    };
    let mut checks: Vec<(usize, &[u8])> = p.checks.to_vec();
    // `update_locked` calls both directly.
    checks.push((p.acquire.rva, p.acquire.entry));
    checks.push((p.release.rva, p.release.entry));
    checks.push((p.update_call.rva, &p.update_call.bytes[..]));
    let differ = differences(base, size, &checks);
    if !differ.is_empty() {
        let at: Vec<String> = differ.iter().map(|rva| format!("title+{rva:#x}")).collect();
        tracing::warn!("vehicle pool lock: not placed, the image differs at {}", at.join(", "));
        return;
    }
    ACQUIRE.store(base + p.acquire.rva, Relaxed);
    RELEASE.store(base + p.release.rva, Relaxed);
    UPDATE.store(call_target(base + p.update_call.rva, &p.update_call.bytes), Relaxed);
    LOCK.store(base + p.nodes_lock, Relaxed);
    // SAFETY: the update's one call, its bytes compared above and again by
    // `call_site`; `update_locked` has the update's signature; no title code
    // runs yet.
    match unsafe { vx_loader::call_site(base + p.update_call.rva, &p.update_call.bytes, update_locked as *const () as usize) } {
        Ok(()) => tracing::info!("vehicle pool lock: the per-object update runs under the pool's nodes lock (VICTORYX_VEHICLE_POOL_LOCK=1)"),
        Err(e) => tracing::warn!("vehicle pool lock: not placed ({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn the_lock_is_off_unless_asked() {
        assert!(!enabled(None));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some("")));
        assert!(enabled(Some("1")));
        assert!(enabled(Some(" on ")));
    }

    #[test]
    fn the_retail_call_goes_to_the_update() {
        let table = vx_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.vehicle_pool)
            .expect("the retail build's");
        assert_eq!(call_target(table.update_call.rva, &table.update_call.bytes), 0xBC_0380);
        assert_eq!(table.acquire.rva, 0x4B40);
    }

    /// A recursive lock of ours standing in for the title's: holder count.
    static HELD: Mutex<Vec<(&'static str, u32)>> = Mutex::new(Vec::new());
    static DEPTH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static LOCK_WORD: usize = 0x5EED;

    extern "system" fn acquire(lock: usize) {
        assert_eq!(lock, LOCK_WORD);
        let depth = DEPTH.fetch_add(1, Relaxed) + 1;
        HELD.lock().unwrap().push(("acquire", depth));
    }

    extern "system" fn release(lock: usize) {
        assert_eq!(lock, LOCK_WORD);
        let depth = DEPTH.fetch_sub(1, Relaxed);
        HELD.lock().unwrap().push(("release", depth - 1));
    }

    extern "system" fn update(object: usize, size: usize, part: usize, r9: usize) -> usize {
        assert_eq!((object, size, part, r9), (0x1000, 0x40, 0x1050, 7));
        // The update's own steps nest in the lock held around it.
        acquire(LOCK_WORD);
        release(LOCK_WORD);
        HELD.lock().unwrap().push(("update", DEPTH.load(Relaxed)));
        0xABC
    }

    #[test]
    fn the_update_runs_with_the_lock_held_and_its_result_comes_back() {
        ACQUIRE.store(acquire as *const () as usize, Relaxed);
        RELEASE.store(release as *const () as usize, Relaxed);
        UPDATE.store(update as *const () as usize, Relaxed);
        LOCK.store(LOCK_WORD, Relaxed);
        assert_eq!(update_locked(0x1000, 0x40, 0x1050, 7), 0xABC);
        assert_eq!(
            *HELD.lock().unwrap(),
            [("acquire", 1), ("acquire", 2), ("release", 1), ("update", 1), ("release", 0)]
        );
    }

    #[test]
    fn checks_name_what_differs() {
        let image = [1u8, 2, 3, 4];
        let base = image.as_ptr() as usize;
        assert!(differences(base, 4, &[(0, &[1, 2]), (2, &[3, 4])]).is_empty());
        assert_eq!(differences(base, 4, &[(1, &[2]), (2, &[9]), (3, &[4, 5])]), [2, 3]);
    }
}
