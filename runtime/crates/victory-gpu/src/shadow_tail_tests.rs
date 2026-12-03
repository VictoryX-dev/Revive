use super::*;
use anyhow::{Result, ensure};
use std::mem::{ManuallyDrop, size_of_val};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Fence};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const MEM_WRITE_WATCH: u32 = 0x20_0000;

struct TitleCells(*mut std::ffi::c_void);

impl Drop for TitleCells {
    fn drop(&mut self) {
        // SAFETY: this fixture's private allocation; all lists and copies
        // that referenced it have finished and been dropped.
        unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
    }
}

fn private_usage() -> usize {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    counters.cb = size_of_val(&counters) as u32;
    // SAFETY: our process and a writable counters structure.
    assert_ne!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb) }, 0);
    counters.PrivateUsage
}

fn measured(gpu: &crate::host::Host, cell: u64, len: u64) -> (usize, u64) {
    let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
    let mut count = 0;
    let mut charge = 0;
    for window in map.range((cell, 0)..(cell + len, 0)).map(|(_, window)| window) {
        // SAFETY: the registry guard keeps this resource live during the query.
        let desc = unsafe { window.buffer.GetDesc() };
        let size = unsafe { gpu.device.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes;
        assert!(size < u64::MAX);
        count += 1;
        charge += size;
    }
    (count, charge)
}

fn reader(gpu: &crate::host::Host, shadow: &Arc<Shadow>, address: u64, output: &ID3D12Resource) -> HostList {
    let list = gpu.new_list().expect("create a recording");
    shadow.refresh(&list, address, 4);
    // SAFETY: the recording retains the shadow, and the fixture keeps the
    // readback allocation until all executions complete.
    unsafe { list.list.CopyBufferRegion(output, 0, &shadow.buffer, shadow.offset(address), 4) };
    list.close();
    list
}

fn check_read(gpu: &crate::host::Host, list: &HostList, output: &ID3D12Resource, expected: u32) {
    gpu.execute(&[list]);
    check_completed_read(output, expected);
}

fn check_completed_read(output: &ID3D12Resource, expected: u32) {
    let mut data = null_mut();
    // SAFETY: execution and copy have completed; a four-byte readback buffer.
    unsafe {
        output.Map(0, None, Some(&mut data)).expect("map completed readback");
        assert_eq!(data.cast::<u32>().read_unaligned(), expected);
        output.Unmap(0, None);
    }
}

fn released_backing() -> [u64; 2] {
    *EARLY_TAIL_BACKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keep the recording alive during `execute_own`. The actual copy is
/// behind a private DIRECT queue gate so neither runtime settlement nor
/// a synchronous GPU can make the pending-reader assertions pass early.
fn check_pending_reader(
    gpu: &crate::host::Host,
    list: &HostList,
    probe: impl FnOnce() -> Result<()>,
) -> Result<()> {
    // SAFETY: private fences and a live queue. The watchdog always opens
    // the gate, including when a supposed late submission waits for it.
    let gate: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    let done: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
    unsafe { gpu.queue().Wait(&gate, 1)? };
    std::thread::scope(|scope| {
        let (ready, release) = std::sync::mpsc::channel();
        let watchdog_gate = gate.clone();
        let watchdog = scope.spawn(move || {
            let explicit = release.recv_timeout(Duration::from_secs(3)).is_ok();
            unsafe { watchdog_gate.Signal(1)? };
            Ok::<_, windows::core::Error>(explicit)
        });
        let number = gpu.execute_own(list);
        let check = (|| {
            unsafe { gpu.queue().Signal(&done, 1)? };
            let (started, finished) = crate::host::submissions();
            ensure!(number != 0 && started == number && finished < number, "expected an actual late reader");
            ensure!(unsafe { gate.GetCompletedValue() == 0 && done.GetCompletedValue() == 0 }, "expected the physical reader to be pending before the sweep");
            let checked = probe();
            ensure!(unsafe { gate.GetCompletedValue() == 0 && done.GetCompletedValue() == 0 }, "the gate opened during the sweep");
            checked
        })();
        let _ = ready.send(());
        let explicit = watchdog.join().expect("queue-gate watchdog panicked")?;
        check?;
        ensure!(explicit, "the queue gate watchdog expired");
        let since = Instant::now();
        loop {
            // SAFETY: these are live device and fence objects.
            unsafe { gpu.device.GetDeviceRemovedReason()? };
            let completed = unsafe { done.GetCompletedValue() };
            ensure!(completed != u64::MAX, "reader fence reports device removal");
            if completed >= 1 {
                break;
            }
            ensure!(since.elapsed() < Duration::from_secs(5), "physical reader did not complete");
            std::thread::sleep(Duration::from_millis(1));
        }
        crate::host::settle_for_fence();
        ensure!(crate::host::submissions().1 >= number, "the reader was not settled");
        Ok(())
    })
}

#[test]
#[ignore = "isolated D3D12 with VICTORY_WINDOW_KB=1024, VICTORY_WINDOW_TAILS=1, VICTORY_RETIRE_ROOT_TAILS=2, VICTORY_LATE_WAIT=1 and VICTORY_RELAY=0"]
fn mode_two_tail_keeps_descriptor_and_physical_reader_owners() -> Result<()> {
    const VALUE: u32 = 0x7f37_a049;
    ensure!(window() == 4 * TAIL_STEP && tails() && root_tail_retirement() == 2, "requires the fine root-tail grid and mode 2");
    ensure!(!windows_own() && window_mapped_most() == 0 && window_card_most() == 0, "requires ordinary system-memory windows");
    ensure!(crate::host::late() && !crate::host::relay(), "requires VICTORY_LATE_WAIT=1 and VICTORY_RELAY=0");
    ensure!(std::env::var("VICTORY_BURY_LAG").as_deref() == Ok("0"), "requires immediate retirement after the covering fence");
    let gpu = host().expect("explicit D3D12 adapter");
    // SAFETY: private backing with room for an aligned cell.
    let title = TitleCells(unsafe {
        VirtualAlloc(null(), (2 * WINDOW) as usize, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
    });
    ensure!(!title.0.is_null(), "allocate the fixture's title memory");
    let cell = (title.0 as u64).next_multiple_of(WINDOW);
    let address = cell + 13 * TAIL_STEP;
    let cover_at = cell + 9 * TAIL_STEP;
    // SAFETY: aligned, inside our fresh title allocation.
    unsafe { (address as *mut u32).write(VALUE) };
    let short = loose(address, address + 4, true, true).expect("short root tail");
    let cover = loose(cover_at, cover_at + 4, true, true).expect("covering root tail");
    ensure!(short.id() != cover.id() && !short.mapped && short.card.is_none() && short.place.is_none(), "need distinct system-memory allocations");
    let key = short.span();
    let still_indexed = || LOOSE.read().unwrap_or_else(|e| e.into_inner()).contains_key(&key);
    // SAFETY: query this actual committed short allocation's extent.
    let charge = unsafe { gpu.device.GetResourceAllocationInfo(0, &[short.buffer.GetDesc()]).SizeInBytes };
    ensure!(charge > 0 && charge < u64::MAX, "valid committed allocation size");
    let output = gpu.read_back_buffer(4).expect("allocate readback");
    let list = reader(gpu, &short, address, &output);
    // The same COM ownership a descriptor retains, independent of the
    // closed recording's Arc. No shader-visible slot changes here.
    let mut descriptor_owner = Some(short.buffer.clone());
    let retained = Arc::downgrade(&short);
    drop(short);
    // Keep resources and backing alive even if this isolated fixture
    // reports a timeout or device loss while its command is in flight.
    let in_flight = ManuallyDrop::new((title, cover, list, output));
    let before = released_backing();
    check_pending_reader(gpu, &in_flight.2, || {
        let_go_idle();
        ensure!(still_indexed() && released_backing() == before, "retired while the descriptor and physical reader were live");
        drop(descriptor_owner.take());
        let_go_idle();
        ensure!(still_indexed() && released_backing() == before, "retired while the physical reader was pending");
        Ok(())
    })?;
    let (_title, cover, list, output) = ManuallyDrop::into_inner(in_flight);
    check_completed_read(&output, VALUE);
    drop(list);
    let_go_idle();
    ensure!(!still_indexed() && retained.upgrade().is_none(), "tail remains alive after its final reader retired");
    ensure!(released_backing() == [before[0] + 1, before[1] + charge], "retirement did not release exactly one short allocation");
    let after = loose(address, address + 4, true, true).expect("reuse the covering tail");
    assert!(Arc::ptr_eq(&after, &cover));
    let list = reader(gpu, &after, address, &output);
    check_read(gpu, &list, &output, VALUE);
    drop(list);
    drop(after);
    loose_write().remove(&cover.span());
    eprintln!("mode 2: pending physical reader and descriptor owner retained {charge} bytes until retirement");
    Ok(())
}

/// Run alone with 1 MiB sized windows, root tails, ordinary host windows
/// and immediate fence retirement. Compare RETIRE_ROOT_TAILS=0 and =1.
#[test]
#[ignore = "isolated D3D12 root-tail ownership and memory fixture"]
fn superseded_root_tails_release_only_after_their_recording() {
    const CELLS: u64 = 16;
    const INNER: u64 = 10 * TAIL_STEP;
    const OUTER: u64 = INNER - TAIL_STEP;
    assert_eq!(window(), 1 << 20);
    assert!(tails() && !windows_own() && window_mapped_most() == 0 && window_card_most() == 0);
    let enabled = root_tail_retirement() != 0;
    let gpu = host().expect("explicit D3D12 adapter");
    let title_len = CELLS * WINDOW;
    // SAFETY: a private write-watched title range, rounded up to a window boundary.
    let title = TitleCells(unsafe {
        VirtualAlloc(null(), (title_len + WINDOW) as usize, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
    });
    assert!(!title.0.is_null());
    let base = (title.0 as u64).next_multiple_of(WINDOW);
    let address = base + INNER;
    // SAFETY: every write is within the fixture's committed allocation.
    unsafe { (address as *mut u32).write(0x1357_2468) };

    let output = gpu.read_back_buffer(4).expect("allocate readback");
    let inner = find(address, 1).expect("find the short root tail");
    assert_eq!(inner.start, address);
    let retained = Arc::downgrade(&inner);
    let list = reader(gpu, &inner, address, &output);
    check_read(gpu, &list, &output, 0x1357_2468);
    drop(inner);
    for cell in 1..CELLS {
        find(base + cell * WINDOW + INNER, 1).expect("make short root tail");
    }
    // A published descriptor retains its D3D12 resource, separately from
    // a closed recording's Arc.
    let descriptor_copy = find(base + WINDOW + INNER, 1).unwrap().buffer.clone();
    let longer: Vec<_> = (0..CELLS)
        .map(|cell| find(base + cell * WINDOW + OUTER, 1).expect("make the covering root tail"))
        .collect();
    assert_eq!(Arc::as_ptr(&find(address, 1).unwrap()), Arc::as_ptr(&longer[0]));
    let before = measured(gpu, base, title_len);
    assert_eq!(before.0 as u64, CELLS * 2);
    let private_before = private_usage();

    for _ in 0..4 {
        crate::frame::test_advance();
    }
    std::thread::sleep(Duration::from_millis(2200));
    assert!(crate::host::ram_idle_ms(crate::host::available_physical_ram()) > 2600);
    let_go_idle();
    assert!(retained.upgrade().is_some(), "the closed recording owns a refresh of the short tail");
    assert_eq!(measured(gpu, base, title_len).0 as u64, if enabled { CELLS + 2 } else { CELLS * 2 });
    // SAFETY: the previous execution completed and this is our title allocation.
    unsafe { (address as *mut u32).write(0xfedc_ba98) };
    check_read(gpu, &list, &output, 0xfedc_ba98);
    drop(list);
    drop(descriptor_copy);
    let_go_idle();
    assert_eq!(retained.upgrade().is_some(), !enabled);
    let after = measured(gpu, base, title_len);
    assert_eq!(after.0 as u64, if enabled { CELLS } else { CELLS * 2 });
    let private_after = private_usage();
    println!(
        "root-tail retirement enabled={enabled} windows_before={} windows_after={} charge_before={} charge_after={} private_before={private_before} private_after={private_after}",
        before.0, after.0, before.1, after.1,
    );

    // Replacing a page at the same guest address must refresh the longer
    // window with the new bytes even after the shorter copy has gone.
    // SAFETY: this aligned page is private, committed, and no work is in flight.
    unsafe {
        assert_ne!(VirtualFree(address as *mut _, PAGE, MEM_DECOMMIT), 0);
        assert_eq!(VirtualAlloc(address as *const _, PAGE, MEM_COMMIT, PAGE_READWRITE) as u64, address);
        (address as *mut u32).write(0xaabb_ccdd);
    }
    crate::title_memory_remapped(address as usize, PAGE);
    let reused = find(address, 1).expect("reuse the covering root tail");
    assert!(Arc::ptr_eq(&reused, &longer[0]));
    let list = reader(gpu, &reused, address, &output);
    check_read(gpu, &list, &output, 0xaabb_ccdd);
    drop(list);
    drop(reused);
    assert_eq!(measured(gpu, base, title_len), after, "no allocation while the covering window remains");

    let cover = (longer[0].start, longer[0].len);
    drop(longer);
    let removed = loose_write().remove(&cover).expect("drop the covering window after its final reader");
    crate::host::retire(removed);
    let before_recreate = measured(gpu, base, title_len);
    let next = find(address, 1).expect("resolve the root again");
    assert_eq!(next.start, address);
    let after_recreate = measured(gpu, base, title_len);
    assert_eq!(after_recreate.0 - before_recreate.0, usize::from(enabled));
    let updated = next.update(address as usize, 4);
    let list = reader(gpu, &next, address, &output);
    check_read(gpu, &list, &output, 0xaabb_ccdd);
    println!(
        "root-tail reallocation enabled={enabled} new_windows={} new_charge={} bytes_refreshed_for_first_read={updated}",
        after_recreate.0 - before_recreate.0,
        after_recreate.1 - before_recreate.1,
    );
    drop(list);
    drop(next);
    let mut map = loose_write();
    let keys: Vec<_> = map.range((base, 0)..(base + title_len, 0)).map(|(key, _)| *key).collect();
    for key in keys {
        map.remove(&key);
    }
}
