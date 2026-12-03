//! The memory census line: the process's private bytes split
//! into the card's memory the system charges to them and the PC side, and
//! the PC side by part, so that no one reads "23 GB private" as RAM again.
//!
//! Measured on the RX 9070 XT (`crate::memprobe`): every allocation of ours
//! in the card's own memory is charged to the process's private bytes, 1:1
//! or more, as write-combined private pages that are never in RAM. At the
//! heavy stand of the 2026-12 gameplay sessions that was 9.9-10.3 GB of 23-24 GB.
//!
//! The line, `memory split`, beside each `memory breakdown` line
//! (`VICTORY_MEM_LINE_S`), always on, no behaviour changed:
//! - private = the card's charge + the PC side;
//! - the PC side by part: the title's memory committed up front, our backing
//!   at console addresses, our D3D12 memory in the PC's memory by kind
//!   (counted live at creation, [`track`]; what is made elsewhere is "not
//!   counted by kind"), our heap allocations (when they are counted), thread
//!   stacks, and the rest no counter names;
//! - mapped views and images (shared commit, not private), from a walk of
//!   the address space ([`walk`], at most every [`WALK_EVERY_MS`]).
//!
//! DirectStorage's and the loader's staging: the layer does not see them
//! apart; the title's requests land in its own memory (up front, sections).

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

const MIB: u64 = 1 << 20;

/// Kinds of our D3D12 memory in the PC's memory, counted live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Upload heaps (write-combined for the CPU).
    Upload = 0,
    /// Committed custom heaps, write-back, in the PC's memory (host copies
    /// of title memory, windows).
    WriteBack = 1,
    /// Custom heaps in the PC's memory that resources are placed in or
    /// tiles mapped to.
    Heaps = 2,
    /// Read-back heaps.
    ReadBack = 3,
}

const KINDS: usize = 4;
const NAMES: [&str; KINDS] = ["upload", "custom write-back committed", "custom heaps (placed or tiled)", "read-back"];

/// Live objects and bytes by kind.
static LIVE: [[AtomicU64; 2]; KINDS] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; KINDS];

/// The kind of system-memory heap `props` is, if it is one.
fn kind_of(props: &D3D12_HEAP_PROPERTIES, heap: bool) -> Option<Kind> {
    match props.Type {
        D3D12_HEAP_TYPE_UPLOAD => Some(Kind::Upload),
        D3D12_HEAP_TYPE_READBACK => Some(Kind::ReadBack),
        D3D12_HEAP_TYPE_CUSTOM if props.MemoryPoolPreference != D3D12_MEMORY_POOL_L1 => {
            Some(if heap { Kind::Heaps } else { Kind::WriteBack })
        }
        _ => None,
    }
}

/// An object a tracked resource or heap holds as private data, and releases
/// when it is destroyed: its bytes leave the count then.
#[repr(C)]
struct Tracker {
    methods: &'static Methods,
    references: AtomicU32,
    kind: Kind,
    bytes: u64,
}

// (Read by COM, through the object's first field.)
#[allow(dead_code)]
struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static METHODS: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    HRESULT(0x8000_4002_u32 as i32)
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Tracker>()).references.fetch_add(1, Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Tracker>()).references.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Tracker>());
            let live = &LIVE[gone.kind as usize];
            live[0].fetch_sub(1, Relaxed);
            live[1].fetch_sub(gone.bytes, Relaxed);
        }
        left
    }
}

/// The key the tracker is held under.
const KEY: GUID = GUID::from_u128(0x8b3c_51e0_6d2a_4c47_a9f3_2e6b_0d84_c1b3);

/// Counts `object` (a resource or a heap just made) if it lies in the PC's
/// memory, until it is destroyed. Placed and reserved resources are not
/// counted (their heaps are). Cheap: two queries and one small allocation.
pub(crate) fn track(device: &ID3D12Device, object: &impl Interface) {
    let (kind, bytes) = if let Ok(resource) = object.cast::<ID3D12Resource>() {
        let mut props = D3D12_HEAP_PROPERTIES::default();
        // SAFETY: plain queries of a live resource; placed and reserved
        // resources fail the first, and are not counted.
        if unsafe { resource.GetHeapProperties(Some(&mut props), None) }.is_err() {
            return;
        }
        let Some(kind) = kind_of(&props, false) else { return };
        // SAFETY: as above.
        let desc = unsafe { resource.GetDesc() };
        // SAFETY: a plain query of a valid description.
        let bytes = unsafe { device.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes;
        (kind, if bytes == u64::MAX { desc.Width } else { bytes })
    } else if let Ok(heap) = object.cast::<ID3D12Heap>() {
        // SAFETY: a plain query of a live heap.
        let desc = unsafe { heap.GetDesc() };
        let Some(kind) = kind_of(&desc.Properties, true) else { return };
        (kind, desc.SizeInBytes)
    } else {
        return;
    };
    let Ok(object) = object.cast::<ID3D12Object>() else { return };
    let tracker = Box::into_raw(Box::new(Tracker { methods: &METHODS, references: AtomicU32::new(1), kind, bytes }));
    let live = &LIVE[kind as usize];
    live[0].fetch_add(1, Relaxed);
    live[1].fetch_add(bytes, Relaxed);
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the object takes its own and releases it when it is
    // destroyed (the count is taken back then). If the object refuses it,
    // the drop below takes the count back at once.
    unsafe {
        let unknown = IUnknown::from_raw(tracker.cast());
        let _ = object.SetPrivateDataInterface(&KEY, &unknown);
    }
}

/// Live objects and bytes of each kind.
pub(crate) fn live() -> [[u64; 2]; KINDS] {
    std::array::from_fn(|k| [LIVE[k][0].load(Relaxed), LIVE[k][1].load(Relaxed)])
}

/// What a walk of the address space found, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Walk {
    pub(crate) regions: u64,
    /// Committed private memory, write-combined (the card's charge as the
    /// system maps it, and write-combined mappings of ours) and other.
    pub(crate) write_combined: u64,
    pub(crate) other_private: u64,
    /// Allocations with a guard page (thread stacks): how many, reserved,
    /// committed.
    pub(crate) stacks: u64,
    pub(crate) stack_reserve: u64,
    pub(crate) stack_commit: u64,
    /// Committed views of mapped files and sections, and images.
    pub(crate) mapped: u64,
    pub(crate) image: u64,
    /// When (ms) and how long it took (us).
    pub(crate) at_ms: u64,
    pub(crate) took_us: u64,
}

/// A region as the walk reads it: base of its allocation, size, state,
/// type, protection.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Region {
    pub(crate) allocation: usize,
    pub(crate) size: u64,
    pub(crate) committed: bool,
    pub(crate) private: bool,
    pub(crate) mapped: bool,
    pub(crate) image: bool,
    pub(crate) write_combined: bool,
    pub(crate) guard: bool,
}

/// Sums `regions` (in address order) into a [`Walk`]: an allocation with a
/// committed private guard page is a thread's stack.
pub(crate) fn sum(regions: impl IntoIterator<Item = Region>) -> Walk {
    let mut w = Walk::default();
    // The allocation being read: base, reserved, committed, whether a guard.
    let mut current: Option<(usize, u64, u64, bool)> = None;
    let close = |c: Option<(usize, u64, u64, bool)>, w: &mut Walk| {
        if let Some((_, reserve, commit, true)) = c {
            w.stacks += 1;
            w.stack_reserve += reserve;
            w.stack_commit += commit;
        }
    };
    for r in regions {
        w.regions += 1;
        if r.committed {
            if r.private {
                if r.write_combined {
                    w.write_combined += r.size;
                } else {
                    w.other_private += r.size;
                }
            } else if r.image {
                w.image += r.size;
            } else if r.mapped {
                w.mapped += r.size;
            }
        }
        if r.allocation == 0 {
            close(current.take(), &mut w);
            continue;
        }
        if current.is_none_or(|c| c.0 != r.allocation) {
            close(current.take(), &mut w);
            current = Some((r.allocation, 0, 0, false));
        }
        if let Some(c) = current.as_mut() {
            c.1 += r.size;
            if r.committed && r.private {
                c.2 += r.size;
                c.3 |= r.guard;
            }
        }
    }
    close(current, &mut w);
    w
}

/// Walks this process's address space (one `VirtualQuery` a region).
fn walk_now() -> Walk {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_WRITECOMBINE, VirtualQuery,
    };
    let began = std::time::Instant::now();
    let mut at = 0usize;
    let regions = std::iter::from_fn(|| {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            return None;
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            return None;
        }
        at = next;
        let committed = m.State == MEM_COMMIT;
        Some(Region {
            allocation: m.AllocationBase as usize,
            size: m.RegionSize as u64,
            committed,
            private: committed && m.Type == MEM_PRIVATE,
            mapped: m.Type == MEM_MAPPED,
            image: m.Type == MEM_IMAGE,
            write_combined: m.Protect & PAGE_WRITECOMBINE != 0,
            guard: m.Protect & PAGE_GUARD != 0,
        })
    });
    let mut w = sum(regions);
    w.at_ms = crate::host::now_ms();
    w.took_us = began.elapsed().as_micros() as u64;
    w
}

/// The walk is made again at most this often (ms), and less often when it
/// takes long: [`walk`].
const WALK_EVERY_MS: u64 = 30_000;

static LAST: Mutex<Option<Walk>> = Mutex::new(None);

/// The last walk, made again when it is [`WALK_EVERY_MS`] old, or 100 times
/// as long as it took, whichever is longer.
fn walk() -> Walk {
    let now = crate::host::now_ms();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let due = last.is_none_or(|w| now >= w.at_ms + WALK_EVERY_MS.max(w.took_us / 10));
    if due {
        *last = Some(walk_now());
    }
    last.unwrap_or_default()
}

/// What the line is made of, in bytes.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Parts {
    pub(crate) private: u64,
    pub(crate) private_in_ram: u64,
    pub(crate) card: u64,
    pub(crate) title_up_front: u64,
    pub(crate) title_other: u64,
    pub(crate) console_backing: u64,
    /// Our D3D12 memory in the PC's memory, as the system counts it.
    pub(crate) system_resources: u64,
    /// Our heap allocations, if counted.
    pub(crate) ours: Option<u64>,
}

/// The PC side and the rest no part names.
pub(crate) fn split(p: &Parts, w: &Walk) -> (u64, u64) {
    let pc = p.private.saturating_sub(p.card);
    let named = p.title_up_front + p.title_other + p.console_backing + p.system_resources + p.ours.unwrap_or(0) + w.stack_commit;
    (pc, pc.saturating_sub(named))
}

pub(crate) fn text(p: &Parts, w: &Walk, live: &[[u64; 2]; KINDS], now_ms: u64) -> String {
    let mb = |b: u64| b / MIB;
    let (pc, rest) = split(p, w);
    let tracked: u64 = live.iter().map(|k| k[1]).sum();
    let kinds = NAMES
        .iter()
        .zip(live)
        .map(|(n, k)| format!("{n} {} MB in {}", mb(k[1]), k[0]))
        .chain(std::iter::once(format!("not counted by kind {} MB", mb(p.system_resources.saturating_sub(tracked)))))
        .collect::<Vec<_>>()
        .join(", ");
    let ours = p.ours.map_or_else(
        || "not counted in this run (VICTORY_HEAP_BREAKDOWN=1 counts them, by block size and named part)".to_string(),
        |b| format!("{} MB", mb(b)),
    );
    format!(
        "memory split (RAM against the card): private {} MB = the card's own memory charged to our commit {} MB (never in RAM) \
         + the PC side {} MB (in RAM now {} MB: the working set's private part). The PC side by part: the title's memory committed up \
         front {} MB, the title's other private {} MB, our backing at console addresses {} MB, our D3D12 memory in the PC's memory {} MB \
         (live, by kind: {}), our heap allocations {}, thread stacks {} with {} MB reserved and {} MB committed; the rest, named by \
         nothing above (the driver's memory, the graphics runtime's and other libraries' heap, audio{}) {} MB. Beside private: mapped \
         views {} MB and images {} MB committed (shared commit). DirectStorage and loader staging: not seen apart by the layer. Walk of \
         the address space: {} regions, write-combined private {} MB, other private {} MB, {:.1} ms, {} s old",
        mb(p.private),
        mb(p.card),
        mb(pc),
        mb(p.private_in_ram),
        mb(p.title_up_front),
        mb(p.title_other),
        mb(p.console_backing),
        mb(p.system_resources),
        kinds,
        ours,
        w.stacks,
        mb(w.stack_reserve),
        mb(w.stack_commit),
        if p.ours.is_none() { ", and our own heap allocations" } else { "" },
        mb(rest),
        mb(w.mapped),
        mb(w.image),
        w.regions,
        mb(w.write_combined),
        mb(w.other_private),
        w.took_us as f64 / 1000.0,
        now_ms.saturating_sub(w.at_ms) / 1000,
    )
}

/// The line, beside `memory breakdown`.
pub(crate) fn line(mut p: Parts) {
    p.ours = crate::heapbook::ours();
    let w = walk();
    tracing::info!(target: "victory_gpu::membreak", "{}", text(&p, &w, &live(), crate::host::now_ms()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(allocation: usize, size: u64, committed: bool, guard: bool) -> Region {
        Region { allocation, size, committed, private: committed, mapped: false, image: false, write_combined: false, guard }
    }

    #[test]
    fn a_stack_is_an_allocation_with_a_guard_page() {
        let regions = [
            // A stack: reserved, guard, committed.
            region(0x1000, 1000, false, false),
            region(0x1000, 4, true, true),
            region(0x1000, 60, true, false),
            // A heap segment: committed, no guard.
            region(0x9000, 500, true, false),
            // Free memory.
            region(0, 7, false, false),
            // A second stack.
            region(0xa000, 200, false, false),
            region(0xa000, 4, true, true),
        ];
        let w = sum(regions);
        assert_eq!((w.stacks, w.stack_reserve, w.stack_commit), (2, 1064 + 204, 64 + 4));
        assert_eq!(w.other_private, 4 + 60 + 500 + 4);
        assert_eq!(w.regions, 7);
    }

    #[test]
    fn the_card_is_taken_out_and_the_rest_is_what_nothing_names() {
        let gb = 1 << 30;
        let p = Parts {
            private: 23 * gb,
            private_in_ram: 11 * gb,
            card: 10 * gb,
            title_up_front: 3 * gb,
            title_other: 0,
            console_backing: 0,
            system_resources: 6 * gb,
            ours: Some(gb),
        };
        let w = Walk { stack_commit: gb / 2, ..Walk::default() };
        assert_eq!(split(&p, &w), (13 * gb, 2 * gb + gb / 2));
        let t = text(&p, &w, &[[1, gb], [0, 0], [0, 0], [0, 0]], 0);
        assert!(t.contains("private 23552 MB = the card's own memory charged to our commit 10240 MB (never in RAM) + the PC side 13312 MB"), "{t}");
        assert!(t.contains("not counted by kind 5120 MB"), "{t}");
        assert!(t.contains("named by nothing above") && t.contains(" 2560 MB."), "{t}");
        // Without our heap counted, it says so and leaves it in the rest.
        let t = text(&Parts { ours: None, ..p }, &w, &live(), 0);
        assert!(t.contains("not counted in this run"), "{t}");
    }

    /// The line on this process, and the walk's cost.
    ///
    /// `<test exe> memcensus::tests::the_line_on_this_process --exact --ignored --nocapture`
    #[test]
    #[ignore = "hardware: the host device; run alone"]
    fn the_line_on_this_process() {
        let host = crate::host::host().expect("native D3D12 host");
        let kept: Vec<_> = (0..64).filter_map(|_| host.shared_buffer(4 << 20)).collect();
        let w = walk_now();
        let [_, card, _, shared] = host.video_memory().unwrap_or_default();
        let mut c = windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX::default();
        c.cb = size_of_val(&c) as u32;
        // SAFETY: our own process and a sized structure.
        unsafe {
            windows_sys::Win32::System::ProcessStatus::K32GetProcessMemoryInfo(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                (&raw mut c).cast(),
                c.cb,
            )
        };
        let p = Parts { private: c.PrivateUsage as u64, private_in_ram: 0, card, system_resources: shared, ours: crate::heapbook::ours(), ..Parts::default() };
        println!("SPLIT {}", text(&p, &w, &live(), crate::host::now_ms()));
        assert!(live()[1][1] >= 64 * (4 << 20));
        assert!(w.stacks >= 1, "no thread stack found");
        drop(kept);
    }
    /// A tracked buffer is counted while it lives and not after.
    ///
    /// `<test exe> memcensus::tests::a_tracked_buffer_leaves_the_count_when_it_goes --exact --ignored --nocapture`
    #[test]
    #[ignore = "hardware: the host device; run alone"]
    fn a_tracked_buffer_leaves_the_count_when_it_goes() {
        let host = crate::host::host().expect("native D3D12 host");
        let before = live();
        let (buffer, _) = host.shared_buffer(4 << 20).expect("a shared buffer");
        let made = live();
        let upload = host.upload_buffer(2 << 20).expect("an upload buffer");
        let both = live();
        drop(buffer);
        drop(upload);
        let after = live();
        println!("CENSUS write-back {:?} -> {:?}, upload {:?} -> {:?}, after {:?} {:?}", before[1], made[1], made[0], both[0], after[1], after[0]);
        assert_eq!(made[1][1] - before[1][1], 4 << 20);
        assert_eq!(both[0][1] - made[0][1], 2 << 20);
        assert_eq!(after[1], before[1]);
        assert_eq!(after[0], before[0]);
    }
}
