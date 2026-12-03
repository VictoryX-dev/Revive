/// A list of ours is found by its name, with the debug layer's note or not.
#[cfg(feature = "diagnostics")]
#[test]
fn a_list_is_found_by_the_number_in_its_name() {
    assert_eq!(super::list_number("victory host list 7"), Some(7));
    assert_eq!(super::list_number("victory host list 158 (debug layer indirect)"), Some(158));
    assert_eq!(super::list_number("victory host list 7x"), None);
    assert_eq!(super::list_number("victory host list 7 x"), None);
    assert_eq!(super::list_number("another list 7"), None);
    assert_eq!(super::list_number(""), None);
}

#[test]
fn waits_are_batched_only_with_the_switch_at_one() {
    use std::ffi::OsStr;
    assert!(!super::batch_from(None), "off by default");
    assert!(super::batch_from(Some(OsStr::new("1"))));
    assert!(!super::batch_from(Some(OsStr::new("0"))));
    assert!(!super::batch_from(Some(OsStr::new("yes"))));
}

/// Threads that wait for copies aside at once, each for its own with no
/// lock held (`VICTORY_RESIDENT_BATCH=1`), on the software adapter: every
/// copy is sent once, in order, each list again only once it has run
/// (many more copies than lists), and each thread's wait ends with its
/// copy run. Then one waited for under the lock, as without the switch.
#[test]
fn budget_buffers_come_back_to_their_own_spares_up_to_the_most() {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    let _turn = crate::indirect::tests::warp_turn();
    let Some(device) = crate::inplace::tests::warp() else { return };
    let buffer = || -> ID3D12Resource {
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a small buffer.
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut made,
                )
                .expect("a buffer");
        }
        made.expect("a buffer")
    };
    {
        let mut spare = super::SPARE_BUDGETS.lock().unwrap();
        spare.0.clear();
        spare.1.clear();
    }
    // One of each, back: each to its own kind.
    drop(super::BudgetsBack(vec![super::SpareBudget::Mapped(buffer(), 0x1000), super::SpareBudget::Card(buffer())]));
    assert_eq!(super::take_spare_mapped().map(|(_, at)| at), Some(0x1000));
    assert!(super::take_spare_mapped().is_none());
    assert!(super::take_spare_card().is_some());
    assert!(super::take_spare_card().is_none());
    // Past the most, the rest are let go.
    drop(super::BudgetsBack((0..super::SPARE_BUDGET_MAX + 5).map(|_| super::SpareBudget::Card(buffer())).collect()));
    assert_eq!(super::SPARE_BUDGETS.lock().unwrap().1.len(), super::SPARE_BUDGET_MAX);
    super::SPARE_BUDGETS.lock().unwrap().1.clear();
}

#[test]
fn warp_copies_aside_are_waited_for_together_and_lists_go_round() {
    let _turn = crate::indirect::tests::warp_turn();
    let Some(device) = crate::inplace::tests::warp() else { return };
    let aside = std::sync::Arc::new(std::sync::Mutex::new(super::Aside::new(&device).expect("the queue aside")));
    const THREADS: usize = 4;
    const EACH: usize = 50;
    let sent: Vec<Vec<u64>> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..THREADS)
            .map(|_| {
                let aside = aside.clone();
                s.spawn(move || {
                    let mut mine = Vec::new();
                    for _ in 0..EACH {
                        let (fence, value) = {
                            let mut a = aside.lock().unwrap();
                            let value = a.send().expect("sent");
                            (a.fence().clone(), value)
                        };
                        super::wait_own(&fence, value).expect("waited");
                        // SAFETY: a live fence.
                        assert!(unsafe { fence.GetCompletedValue() } >= value);
                        mine.push(value);
                    }
                    mine
                })
            })
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    });
    let mut all: Vec<u64> = sent.concat();
    all.sort_unstable();
    assert_eq!(all, (1..=(THREADS * EACH) as u64).collect::<Vec<_>>(), "each value sent once");
    let mut a = aside.lock().unwrap();
    let value = a.send().unwrap();
    a.wait_here(value).unwrap();
    // SAFETY: a live fence.
    assert_eq!(unsafe { a.fence().GetCompletedValue() }, (THREADS * EACH) as u64 + 1);
    // SAFETY: as above.
    assert!(unsafe { device.GetDeviceRemovedReason() }.is_ok(), "the device is still there");
}

/// What is there of a range some of whose pages are not: those bytes,
/// counted, and zeros for the rest, whatever the buffer held.
#[test]
fn what_is_there_is_read_and_the_rest_is_zeros() {
    use windows_sys::Win32::System::Memory::*;
    const SIZE: usize = 0x8_0000;
    // SAFETY: a reservation of ours; only committed pages are written.
    unsafe {
        let at = VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!at.is_null());
        // 0-0x1_1000 and 0x3_0000-0x4_0000 are there.
        for (from, len) in [(0, 0x1_1000), (0x3_0000, 0x1_0000)] {
            assert!(!VirtualAlloc(at.add(from).cast(), len, MEM_COMMIT, PAGE_READWRITE).is_null());
            at.add(from).write_bytes(0x5a, len);
        }
        // From an address inside a page, as textures are packed.
        let mut out = vec![0x77u8; SIZE - 0x300];
        assert_eq!(super::read_there(at.add(0x300), &mut out), 0x1_1000 - 0x300 + 0x1_0000);
        for (i, &b) in out.iter().enumerate() {
            let from = i + 0x300;
            let there = from < 0x1_1000 || (0x3_0000..0x4_0000).contains(&from);
            assert_eq!(b, if there { 0x5a } else { 0 }, "byte {from:#x}");
        }
        // All there: one read.
        let mut out = vec![0x77u8; 0x1_0000];
        assert_eq!(super::read_there(at.add(0x1000), &mut out), 0x1_0000);
        assert!(out.iter().all(|&b| b == 0x5a));
        // Nothing there.
        let mut out = vec![0x77u8; 0x1_0000];
        assert_eq!(super::read_there(at.add(0x5_0000), &mut out), 0);
        assert!(out.iter().all(|&b| b == 0));
        assert_ne!(VirtualFree(at.cast(), 0, MEM_RELEASE), 0);
    }
}

/// Zeros for a title destination that went meanwhile are no fault.
#[test]
fn zeros_where_nothing_is_are_lost() {
    use windows_sys::Win32::System::Memory::*;
    // SAFETY: a reservation of ours, its first page committed.
    unsafe {
        let at = VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE).is_null());
        at.write_bytes(7, 4096);
        super::zero(at, 4096);
        assert!(std::slice::from_raw_parts(at, 4096).iter().all(|&b| b == 0));
        super::zero(at.add(4096), 4096);
        VirtualFree(at.cast(), 0, MEM_RELEASE);
    }
}

#[test]
fn sparse_copies_preserve_islands_and_observe_remaps() {
    use windows_sys::Win32::System::Memory::*;
    const N: usize = 5 << 16;
    // SAFETY: we reserve a private region, commit selected pages inside it,
    // and only directly access the pages while they are writable.
    unsafe {
        let base = VirtualAlloc(std::ptr::null(), N, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!base.is_null());
        let mut expected = vec![0; N];
        for (offset, value) in [(0, 9), (2 << 16, 37), (N - 4096, 85)] {
            let at = base.add(offset);
            assert_eq!(VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE), at.cast());
            at.write_bytes(value, 4096);
            expected[offset..offset + 4096].fill(value);
        }
        for remap in [false, true] {
            if remap {
                let mut old = 0;
                assert_ne!(VirtualProtect(base.cast(), 4096, PAGE_NOACCESS, &mut old), 0);
                expected[..4096].fill(0);
                let at = base.add(1 << 16);
                assert_eq!(VirtualAlloc(at.cast(), 4096, MEM_COMMIT, PAGE_READWRITE), at.cast());
                at.write_bytes(0xc7, 4096);
                expected[1 << 16..(1 << 16) + 4096].fill(0xc7);
            }
            let mut out = vec![0xee; N];
            super::copy_mapped(out.as_mut_ptr().add(27), base.add(27), N - 54, false);
            assert_eq!(out[27..N - 27], expected[27..N - 27]);
            assert!(out[..27].iter().chain(&out[N - 27..]).all(|&v| v == 0xee));
        }
        assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
    }
}

/// A source whose first read found a page away while the mapping changed
/// (the count of changes moved between the two looks) is read again once
/// the change is over, with `VICTORY_SOURCE_RETRY`: the page is back, and
/// every byte is read, none left as zeros. The change itself is played by
/// committing the page in the retry; the counts are given, not the
/// process's own.
#[test]
fn a_source_read_meeting_a_change_of_mapping_is_read_again_whole() {
    use windows_sys::Win32::System::Memory::*;
    const N: usize = 2 << 16;
    // SAFETY: a reservation of ours; only committed pages are written.
    unsafe {
        let base = VirtualAlloc(std::ptr::null(), N, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!base.is_null());
        assert_eq!(
            VirtualAlloc(base.cast(), 1 << 16, MEM_COMMIT, PAGE_READWRITE),
            base.cast()
        );
        base.write_bytes(0x3c, 1 << 16);
        let mut out = vec![0xeeu8; N];
        assert!(
            !super::read(base, out.as_mut_ptr(), N),
            "the second half is away"
        );
        let mut retried = 0;
        let whole = super::source_read_again(N, 4, 6, || true, || {
            retried += 1;
            let away = base.add(1 << 16);
            assert_eq!(
                VirtualAlloc(away.cast(), 1 << 16, MEM_COMMIT, PAGE_READWRITE),
                away.cast()
            );
            away.write_bytes(0xa5, 1 << 16);
            super::read(base, out.as_mut_ptr(), N)
        });
        assert!(whole && retried == 1);
        assert!(out[..1 << 16].iter().all(|&b| b == 0x3c));
        assert!(out[1 << 16..].iter().all(|&b| b == 0xa5));
        assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
    }
}

/// A source read that met no change of mapping is not read again, with the
/// switch or without; one that met a change is not without it.
#[test]
fn a_source_read_without_a_change_or_the_switch_is_not_read_again() {
    assert!(!super::source_read_again(
        1 << 16,
        4,
        4,
        || panic!("a read that met no change does not check the retry switch"),
        || panic!("a read that met no change is not retried"),
    ));
    for (since, now) in [(4, 6), (5, 7), (5, 5)] {
        assert!(!super::source_read_again(
            1 << 16,
            since,
            now,
            || false,
            || panic!("read again with the switch off ({since}, {now})")
        ));
    }
}

/// A change of mapping under way when the read began (an odd count) and
/// still under way after it (the same count) is one the read met: it is
/// read again. The count alone did not move, and the read was taken for
/// one that met none (its away pages left as zeros, switch on or not, and
/// not counted as read during a change).
#[test]
fn a_source_read_begun_during_a_change_of_mapping_met_it() {
    let mut retried = false;
    assert!(super::source_read_again(1 << 16, 5, 5, || true, || {
        retried = true;
        true
    }));
    assert!(retried);
}

/// The page is still away after the retry: the read is not whole, and the
/// fallback reads what is there and zeros the hole. A big source skips the
/// hole Windows reports; a small one goes piece by piece; neither touches
/// bytes outside the range.
#[test]
fn a_hole_left_after_the_retry_reads_as_zeros_around_what_is_there() {
    use windows_sys::Win32::System::Memory::*;
    const N: usize = 3 << 16;
    // SAFETY: a reservation of ours; only committed pages are written.
    unsafe {
        let base = VirtualAlloc(std::ptr::null(), N, MEM_RESERVE, PAGE_NOACCESS).cast::<u8>();
        assert!(!base.is_null());
        for (at, value) in [(0, 0x11u8), (2 << 16, 0x22)] {
            let at = base.add(at);
            assert_eq!(
                VirtualAlloc(at.cast(), 1 << 16, MEM_COMMIT, PAGE_READWRITE),
                at.cast()
            );
            at.write_bytes(value, 1 << 16);
        }
        let mut out = vec![0xeeu8; N + 2];
        let (src, dst) = (base, out.as_mut_ptr().add(1));
        assert!(!super::read(src, dst, N));
        let mut retried = false;
        let whole = super::source_read_again(N, 6, 8, || true, || {
            retried = true;
            super::read(src, dst, N)
        });
        assert!(retried && !whole, "the hole is still there");
        super::read_unread(src, dst, N, false);
        assert!(out[1..1 + (1 << 16)].iter().all(|&b| b == 0x11));
        assert!(out[1 + (1 << 16)..1 + (2 << 16)].iter().all(|&b| b == 0));
        assert!(out[1 + (2 << 16)..1 + N].iter().all(|&b| b == 0x22));
        assert!(out[0] == 0xee && out[N + 1] == 0xee);
        // Across the edge of the hole, under 64 KiB: by 4 KiB pieces.
        let mut out = vec![0xeeu8; 0x2000];
        let src = base.add((1 << 16) - 0x1000);
        assert!(!super::source_read_again(0x2000, 6, 8, || true, || {
            super::read(src, out.as_mut_ptr(), 0x2000)
        }));
        super::read_unread(src, out.as_mut_ptr(), 0x2000, false);
        assert!(out[..0x1000].iter().all(|&b| b == 0x11));
        assert!(out[0x1000..].iter().all(|&b| b == 0));
        assert_ne!(VirtualFree(base.cast(), 0, MEM_RELEASE), 0);
    }
}

use super::*;

#[test]
fn warp_adapter_accepts_only_software() {
    // This probes DXGI without creating a D3D12 device or running a title.
    // SAFETY: plain DXGI adapter queries.
    let raw = unsafe {
        let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
        else {
            return;
        };
        factory.EnumWarpAdapter::<IDXGIAdapter>()
    };
    let Ok(raw) = raw else { return };
    // SAFETY: EnumWarpAdapter returns a DXGI adapter, which implements
    // IDXGIAdapter1; `raw` owns that interface.
    let desc = unsafe { raw.cast::<IDXGIAdapter1>().unwrap().GetDesc1().unwrap() };
    eprintln!(
        "EnumWarpAdapter: vendor={:#x}, flags={:#x}",
        desc.VendorId, desc.Flags
    );
    assert_eq!(
        warp_adapter().is_ok(),
        desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
    );
}
