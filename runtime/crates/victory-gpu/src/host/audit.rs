//! The retirement audit (`VICTORY_RETIRE_AUDIT=1`, diagnostics builds only;
//! off by default): checks, while lists are recorded and run, that what a
//! list's commands name by raw pointer the list itself holds (retirement by
//! ownership).
//!
//! A walk of what a list holds would find nothing: it sees only what is
//! held. So the pointers are noted where a command that names one is
//! recorded, for the commands that take a host object without a reference
//! (`crate::list`: copies, resolves, clears and read-backs, at their final
//! command; `push_host_barrier`: aliasing and unordered access barriers;
//! `crate::texture::alias`; `crate::external`, where a provider is handed
//! the texture; `crate::draw` `set_targets`), and then:
//!
//! 1. at the list's close, each noted pointer must be of an object the list
//!    holds: in its states, its twins or its held set ([`closing`]). This
//!    finds a recorder that names without holding at the first list that
//!    does it, with no retirement needed to race it. A recorder that looks
//!    a texture up and then records nothing (two unlike textures, a clear
//!    without a colour) notes nothing, so a count above 0 is a command
//!    recorded. Not noted: what such a recorder records on its way to its
//!    final command (an upload of the source the title wrote, zeros into a
//!    fresh destination), which have their own holds;
//! 2. when a list is executed, none of its noted pointers may be of a host
//!    texture that was let go of, with nothing else holding it, since it was
//!    noted ([`executing`], [`freed`]);
//! 3. where a wrapper of ours gives back the memory under a host resource
//!    (the tiles of a texture made without memory, the heap opened on title
//!    memory), the resource must have no other holder then, or the memory
//!    must be tied to the resource ([`outlived`]).
//!
//! Counted on the memory line; each kind of finding is said in the log at
//! its first, second, fourth, ... time. Cost when off: one load per noted
//! pointer, per close, per submission and per host texture dropped; none of
//! them is per draw or per descriptor. Without the diagnostics feature it
//! is compiled to nothing.

use super::{Deferred, HostList};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

/// Whether the audit runs (`VICTORY_RETIRE_AUDIT=1`, diagnostics builds).
/// Not one of `VICTORY_AB`'s: a list noted half would report what it named
/// in the other half.
#[inline]
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let on = std::env::var_os("VICTORY_RETIRE_AUDIT").is_some_and(|v| v == "1");
            if on {
                tracing::info!(
                    "the retirement audit is on (VICTORY_RETIRE_AUDIT=1): what lists name by raw pointer is checked against what they hold, at their close and when they are executed"
                );
            }
            on
        })
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        false
    }
}

/// What the audit notes of one recording: the host resources its commands
/// were given by raw pointer, and those of the objects it took to hold
/// ([`HostList::hold`]).
#[derive(Default)]
pub(super) struct Listed {
    named: Vec<usize>,
    held: Vec<usize>,
}

/// Since the start: pointers noted; pointers checked at a close and those
/// of them the list did not hold; pointers checked at an execution and
/// those of them freed since they were noted; tiles given back under a
/// texture something else still held; heaps on title memory let go under a
/// buffer something else still held; times the freed set was emptied for
/// its size.
pub(crate) static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const NOTED: usize = 0;
const CLOSED: usize = 1;
const NOT_HELD: usize = 2;
const EXECUTED: usize = 3;
const FREED: usize = 4;
pub(crate) const TILES: usize = 5;
pub(crate) const HEAP: usize = 6;
const EMPTIED: usize = 7;

/// [`COUNTS`] now.
pub(crate) fn counts() -> [u64; 8] {
    COUNTS.each_ref().map(|c| c.load(Relaxed))
}

/// For the memory line: what the rest of retirement by ownership did since
/// the start (each behind its own switch), and the audit's counts.
pub(crate) fn line() -> String {
    let c = counts();
    let tied = crate::tiles::TIED.each_ref().map(|c| c.load(Relaxed));
    let heaps = crate::inplace::HEAPS_TIED.each_ref().map(|c| c.load(Relaxed));
    let fenced = crate::pool::FENCED.each_ref().map(|c| c.load(Relaxed));
    let word = |on: bool| if on { "on" } else { "off" };
    format!(
        "copies, resolves, clears and read-backs took {} holds of the copy they name (VICTORY_HOLD_NAMED {} now); \
         textures without memory whose tiles were tied to them {} ({} were still held by a slot or a list then, {} the host refused; VICTORY_TILES_BY_RESOURCE); \
         buffers in place whose heap was tied to them {} ({} refused; VICTORY_INPLACE_HEAP_HELD); \
         pieces given back to rest by fence: staging {}, texture blocks {} (VICTORY_POOL_REST_FENCE at level {}{}); \
         retirement audit {} (VICTORY_RETIRE_AUDIT): {} pointers noted, {} checked at a close and {} of them not held by their list, \
         {} checked at an execution and {} of them freed since, {} tile sets and {} heaps on title memory given back under a resource still held, the freed set emptied {} times",
        super::BY_OWNER[2].load(Relaxed),
        word(crate::resource::hold_named()),
        tied[0],
        tied[1],
        tied[2],
        heaps[0],
        heaps[1],
        fenced[0],
        fenced[1],
        crate::pool::rest_fence().0,
        if crate::pool::rest_fence().1 { ", 2 asked for and refused" } else { "" },
        word(on()),
        c[NOTED],
        c[CLOSED],
        c[NOT_HELD],
        c[EXECUTED],
        c[FREED],
        c[TILES],
        c[HEAP],
        c[EMPTIED],
    )
}

/// Host textures let go of with no other holder (their resource freed
/// then), by the resource's address. An address noted again by a list is of
/// a live resource and leaves the set.
#[cfg(feature = "diagnostics")]
static GONE: std::sync::Mutex<Option<std::collections::HashSet<usize>>> = std::sync::Mutex::new(None);
/// Entries past which [`GONE`] is emptied (it is evidence, not a ledger).
#[cfg(feature = "diagnostics")]
const GONE_MOST: usize = 1 << 18;

/// Whether to say the `n`th finding of a kind in the log.
fn said(n: u64) -> bool {
    n.is_power_of_two()
}

/// A command of `list` is about to name `texture` by raw pointer.
#[inline]
pub(crate) fn named(list: &HostList, texture: &ID3D12Resource) {
    if !on() {
        return;
    }
    note(list, texture.as_raw() as usize);
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn note(list: &HostList, raw: usize) {
    COUNTS[NOTED].fetch_add(1, Relaxed);
    list.deferred().audit.named.push(raw);
    // Named now, so alive now: what was freed at this address was another.
    #[cfg(feature = "diagnostics")]
    if let Some(gone) = GONE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        gone.remove(&raw);
    }
}

/// The list takes `object` to hold ([`HostList::hold`]): the resources a
/// host copy or a depth texture's twins stand for.
#[inline]
pub(super) fn held<T: 'static>(deferred: &mut Deferred, object: &std::sync::Arc<T>) {
    if !on() {
        return;
    }
    let any: &dyn std::any::Any = object;
    if let Some(copy) = any.downcast_ref::<std::sync::Arc<crate::resource::HostTexture>>() {
        deferred.audit.held.push(copy.texture.as_raw() as usize);
    } else if let Some(twin) = any.downcast_ref::<std::sync::Arc<crate::resource::Twin>>() {
        deferred.audit.held.push(twin.colour.texture.as_raw() as usize);
        if let Some(plane) = &twin.plane {
            deferred.audit.held.push(plane.texture.as_raw() as usize);
        }
    }
}

/// The resources `list` holds through its states, twins and held set.
fn holds(list: &HostList, held: &[usize]) -> std::collections::HashSet<usize> {
    let mut holds: std::collections::HashSet<usize> = held.iter().copied().collect();
    for states in [&list.states, &list.stencil_states] {
        let states = states.lock().unwrap_or_else(|e| e.into_inner());
        holds.extend(states.values().map(|(_, _, copy)| copy.texture.as_raw() as usize));
    }
    for used in list.twins.lock().unwrap_or_else(|e| e.into_inner()).values() {
        holds.insert(used.depth.texture.as_raw() as usize);
        holds.insert(used.twin.colour.texture.as_raw() as usize);
        if let Some(plane) = &used.twin.plane {
            holds.insert(plane.texture.as_raw() as usize);
        }
    }
    holds
}

/// How many of `named` are not in `holds`.
fn not_held(named: &[usize], holds: &std::collections::HashSet<usize>) -> u64 {
    named.iter().filter(|n| !holds.contains(n)).count() as u64
}

/// `list` is being closed: every pointer noted for it must be of an object
/// it holds.
#[inline]
pub(super) fn closing(list: &HostList) {
    if !on() {
        return;
    }
    let (named, held) = {
        let deferred = list.deferred();
        if deferred.audit.named.is_empty() {
            return;
        }
        (deferred.audit.named.clone(), deferred.audit.held.clone())
    };
    let missing = not_held(&named, &holds(list, &held));
    COUNTS[CLOSED].fetch_add(named.len() as u64, Relaxed);
    if missing != 0 {
        let n = COUNTS[NOT_HELD].fetch_add(missing, Relaxed) + missing;
        if said(n) || n == missing {
            tracing::warn!(
                missing,
                named = named.len(),
                since_the_start = n,
                "retirement audit: a list was closed naming host textures by raw pointer that it does not hold (VICTORY_RETIRE_AUDIT; with VICTORY_RETIRE_BY_OWNER=0 no list holds any, and copies, resolves, clears and read-backs hold theirs only with VICTORY_HOLD_NAMED=1)"
            );
        }
    }
}

/// `lists` are about to be executed: none of the pointers noted for them
/// may be of a texture freed since.
#[inline]
pub(super) fn executing(lists: &[&HostList]) {
    if !on() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    {
        // (Each list's notes are taken out of its lock first: a list's reset
        // drops host textures under that lock, which take the freed set's.)
        let named: Vec<Vec<usize>> = lists.iter().map(|list| list.deferred().audit.named.clone()).collect();
        let gone = GONE.lock().unwrap_or_else(|e| e.into_inner());
        for named in &named {
            COUNTS[EXECUTED].fetch_add(named.len() as u64, Relaxed);
            let Some(gone) = gone.as_ref().filter(|gone| !gone.is_empty()) else { continue };
            let freed = named.iter().filter(|n| gone.contains(n)).count() as u64;
            if freed != 0 {
                let n = COUNTS[FREED].fetch_add(freed, Relaxed) + freed;
                if said(n) || n == freed {
                    tracing::error!(
                        freed,
                        named = named.len(),
                        since_the_start = n,
                        "retirement audit: a list is executed whose commands name host textures that were freed after it recorded them (VICTORY_RETIRE_AUDIT)"
                    );
                }
            }
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = lists;
}

/// A host texture is dropped; `alone`: nothing else holds its resource (a
/// slot, a list's `keep`), so the resource is freed now.
#[inline]
pub(crate) fn freed(texture: &ID3D12Resource, alone: impl FnOnce() -> bool) {
    if !on() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    if alone() {
        let mut gone = GONE.lock().unwrap_or_else(|e| e.into_inner());
        let gone = gone.get_or_insert_with(Default::default);
        if gone.len() >= GONE_MOST {
            gone.clear();
            COUNTS[EMPTIED].fetch_add(1, Relaxed);
        }
        gone.insert(texture.as_raw() as usize);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (texture, alone);
}

/// A wrapper of ours gives back the memory under a host resource that
/// `references` hold (`kind`: [`TILES`] or [`HEAP`]), and the memory is not
/// tied to the resource: with more than the wrapper's own reference, a
/// slot or a list goes on naming a resource whose memory is gone.
#[inline]
pub(crate) fn outlived(kind: usize, references: impl FnOnce() -> u32) {
    if !on() {
        return;
    }
    let references = references();
    if references > 1 {
        let n = COUNTS[kind].fetch_add(1, Relaxed) + 1;
        if said(n) {
            tracing::warn!(
                references,
                since_the_start = n,
                what = if kind == TILES {
                    "the tiles of a texture made without memory (VICTORY_LEVELS_ON_DEMAND; VICTORY_TILES_BY_RESOURCE=1 ties them to the texture)"
                } else {
                    "the heap opened on title memory under a buffer placed in it (VICTORY_INPLACE; VICTORY_INPLACE_HEAP_HELD=1 ties it to the buffer)"
                },
                "retirement audit: memory under a host resource was given back while something else still held the resource (VICTORY_RETIRE_AUDIT)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pointer noted and not among what the list holds is counted; one the
    /// list holds is not, however often it is noted.
    #[test]
    fn names_are_checked_against_what_is_held() {
        let holds: std::collections::HashSet<usize> = [0x10, 0x20].into_iter().collect();
        assert_eq!(not_held(&[0x10, 0x20, 0x10], &holds), 0);
        assert_eq!(not_held(&[0x10, 0x30, 0x30], &holds), 2);
        assert_eq!(not_held(&[], &holds), 0);
        assert!(said(1) && said(2) && !said(3) && said(4));
    }

    /// What is tied to a host object runs when the object's last reference
    /// goes, not before (`at_last_release`: F4a's tiles, F4b's heaps).
    #[test]
    fn what_is_tied_to_a_host_object_goes_with_its_last_reference() {
        use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Fence};
        let Some(host) = crate::host::host() else {
            return; // no host GPU here
        };
        // SAFETY: a live device.
        let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x5e0b93a1_47d2_4c1f_8a36_d90c2e7f1b45);
        let gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let then = gone.clone();
        assert!(crate::host::at_last_release(&fence, &KEY, Box::new(move || then.store(true, Relaxed))).is_ok());
        let other = fence.clone();
        drop(fence);
        assert!(!gone.load(Relaxed), "ran while a reference was left");
        drop(other);
        assert!(gone.load(Relaxed), "did not run at the last reference");
    }
}
