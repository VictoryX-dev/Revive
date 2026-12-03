//! GPU readback of directly indexed placed-buffer descriptors and metadata.

use super::*;
use std::sync::Arc;
use victory_shader::emit::{VIEW_ADDRESSES, VIEW_INTEGER};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT;
use windows::core::Interface;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER,
    MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    PAGE_NOACCESS, PAGE_READWRITE, UnmapViewOfFile2, VirtualAlloc2, VirtualFree,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const SOURCE: &str = r#"
cbuffer Args : register(b0) { uint raw_index; uint address_offset; };
ByteAddressBuffer slot_metadata : register(t0);
RWByteAddressBuffer result : register(u0);

[RootSignature("RootFlags(CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED), RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)")]
[numthreads(1, 1, 1)]
void main() {
    Buffer<uint> typed_view = ResourceDescriptorHeap[0];
    ByteAddressBuffer raw_view = ResourceDescriptorHeap[raw_index];
    result.Store3(0, uint3(typed_view[0], raw_view.Load(0), slot_metadata.Load(0)));
    result.Store2(12, slot_metadata.Load2(address_offset));
    result.Store(20, raw_index);
}
"#;

#[repr(align(64))]
struct Words([u32; 32]);

struct Buffer(Box<Words>);

impl Buffer {
    fn new(raw: u32) -> Self {
        let mut words = [0; 32];
        words[0] = raw;
        words[4] = raw;
        let buffer = Self(Box::new(Words(words)));
        let address = buffer.address();
        crate::shadow::register(address as usize, address, size_of::<Words>() as u64);
        buffer
    }

    fn address(&self) -> u64 {
        self.0.0.as_ptr() as u64
    }

    fn record(&self, handle: u64, first: u32) {
        buffer_record(self.address(), handle, first);
    }

    fn prepare(&self, gpu: &Host) -> Result<ID3D12Resource> {
        prepare_buffer(self.address(), gpu)
    }
}

fn buffer_record(address: u64, handle: u64, first: u32) {
    let resource = [
        1,
        0,
        0,
        0,
        size_of::<Words>() as u32,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    let mut desc = [0; 16];
    desc[..7].copy_from_slice(&[
        DXGI_FORMAT_R32_UINT.0 as u32,
        D3D12_SRV_DIMENSION_BUFFER.0 as u32,
        D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        0,
        first,
        0,
        4,
    ]);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, handle);
}

fn prepare_buffer(address: u64, gpu: &Host) -> Result<ID3D12Resource> {
    let bytes = size_of::<Words>() as u64;
    let copy = crate::shadow::find_any(address, bytes).context("resolve test buffer")?;
    let upload = gpu.new_list()?;
    copy.refresh(&upload, address, bytes);
    upload.close();
    gpu.execute(&[&upload]);
    Ok(copy.buffer.clone())
}

impl Drop for Buffer {
    fn drop(&mut self) {
        crate::shadow::unregister(self.address() as usize, self.address());
    }
}


/// One guest buffer address can name either of two physical section pages.
pub(super) struct RemappedBuffer {
    section: HANDLE,
    at: usize,
    mapped: bool,
}

impl RemappedBuffer {
    pub(super) const PAGE: usize = 64 << 10;

    pub(super) fn new(value: u32) -> Result<Self> {
        let bytes = 2 * Self::PAGE;
        // SAFETY: synthetic pagefile section and a single private placeholder.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0,
                bytes as u32, std::ptr::null(),
            )
        };
        ensure!(!section.is_null(), "create synthetic buffer section");
        crate::title_memory_section(section as usize, bytes as u64, true);
        let mut buffer = Self { section, at: 0, mapped: false };
        buffer.at = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(), std::ptr::null(), Self::PAGE, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS, std::ptr::null_mut(), 0,
            )
        } as usize;
        ensure!(buffer.at != 0, "reserve synthetic buffer address");
        buffer.map(0, value)?;
        Ok(buffer)
    }

    fn map(&mut self, offset: usize, value: u32) -> Result<()> {
        let _changing = crate::title_memory_remapping_at(self.at, Self::PAGE);
        self.unmap()?;
        // SAFETY: the owned placeholder covers a full page. Its offsets
        // select disjoint pages of the synthetic section.
        let view = unsafe {
            MapViewOfFile3(
                self.section, GetCurrentProcess(), self.at as *const _, offset as u64,
                Self::PAGE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0,
            )
        };
        ensure!(view.Value as usize == self.at, "map synthetic section at its previous address");
        self.mapped = true;
        crate::title_memory_remapped(self.at, Self::PAGE);
        crate::title_memory_view(self.at, Self::PAGE, self.section as usize, offset as u64);
        // SAFETY: the new writable page is mapped and held against remap.
        unsafe { (self.at as *mut u32).write(value) };
        crate::shadow::register(self.at, self.at as u64, size_of::<Words>() as u64);
        Ok(())
    }

    pub(super) fn address(&self) -> usize {
        self.at
    }

    pub(super) fn map_rgba(&mut self, offset: usize, pixel: [u8; 4]) -> Result<()> {
        self.map(offset, 0)?;
        // SAFETY: `self.at` is mapped writable and 4-byte aligned for `Self::PAGE` bytes.
        unsafe {
            let slice = std::slice::from_raw_parts_mut(self.at as *mut [u8; 4], Self::PAGE / 4);
            slice.fill(pixel);
        }
        Ok(())
    }

    /// The caller holds the change of mapping for this page.
    fn unmap(&mut self) -> Result<()> {
        if self.mapped {
            crate::title_memory_unmapping(self.at, Self::PAGE);
            // SAFETY: this is the mapped view of our own placeholder.
            let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at as *mut _ };
            let removed = unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) };
            ensure!(removed != 0, "unmap synthetic backing while retaining its address");
            crate::shadow::unregister(self.at, self.at as u64);
            self.mapped = false;
        }
        Ok(())
    }
}

impl Drop for RemappedBuffer {
    fn drop(&mut self) {
        if self.at != 0 {
            let _changing = crate::title_memory_remapping_at(self.at, Self::PAGE);
            if self.unmap().is_ok() {
                // SAFETY: the synthetic view has been replaced by its placeholder.
                unsafe { VirtualFree(self.at as *mut _, 0, MEM_RELEASE) };
            }
        }
        crate::title_memory_section_gone(self.section as usize);
        // SAFETY: the fixture owns this section handle.
        unsafe { CloseHandle(self.section) };
    }
}

fn metadata_read(
    gpu: &Host,
    heap: &Arc<HostHeap>,
    root: &ID3D12RootSignature,
    pso: &ID3D12PipelineState,
) -> Result<Read> {
    let output = gpu.uav_buffer(BYTES).context("metadata probe output")?;
    let result = gpu
        .read_back_buffer(BYTES)
        .context("metadata probe readback")?;
    let meta = heap.strides_gpu().context("metadata GPU address")?;
    let list = gpu.new_list()?;
    list.record_title_heap(heap);
    list.keep(&output);
    list.keep(&result);
    // SAFETY: shader accesses only the owned slot pair and six result words.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        list.list.SetDescriptorHeaps(&[Some(heap.heap.clone())]);
        list.list.SetComputeRootSignature(root);
        list.list.SetPipelineState(pso);
        let args = [heap.raw, VIEW_ADDRESSES];
        list.list
            .SetComputeRoot32BitConstants(0, 2, args.as_ptr().cast(), 0);
        list.list.SetComputeRootShaderResourceView(1, meta);
        list.list
            .SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
        list.list.Dispatch(1, 1, 1);
        list.list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyBufferRegion(&result, 0, &output, 0, BYTES);
    }
    list.close();
    Ok(Read { list, result })
}

#[test]
#[ignore = "requires an isolated hardware process"]
fn waiting_title_slot_publication_keeps_null_descriptor_and_metadata_coherent() -> Result<()> {
    let gpu = host().context("host D3D12 device unavailable")?;
    #[allow(unused_mut)]
    let mut heap = HostHeap::new(false, 1).context("allocate runtime view heap")?;
    #[cfg(feature = "diagnostics")]
    heap.written.resize_with(1, Default::default);
    let heap = Arc::new(heap);
    ensure!(heap.raw != 0, "test requires raw twins");
    let source = Buffer::new(0x0123_4567);
    let replacement = Buffer::new(0x89ab_cdef);
    let _source_copy = source.prepare(gpu)?;
    let _replacement_copy = replacement.prepare(gpu)?;
    let (root, pso) = direct_pipeline(gpu, SOURCE)?;
    let mut record = Box::new([0u32; 4]);
    let handle = record.as_mut_ptr() as u64;
    let witness = || heap.quick[SOURCE_SLOT as usize].load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(witness(), CLEAR_TITLE_METADATA);
    assert!(heap.mirror(SOURCE_SLOT, handle, true).is_none());
    assert_eq!(witness(), CLEAR_TITLE_METADATA, "missing record preserves proven zero metadata");
    // Both records stay waiting. The second keeps the same null kind while
    // replacing the guest record that later becomes visible.
    let mut waiting_words = [[0; 6]; 2];
    for (iteration, (buffer, words)) in [&source, &replacement].into_iter().zip(&mut waiting_words).enumerate() {
        buffer.record(handle, 0);
        #[cfg(feature = "diagnostics")]
        heap.written[0].store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        heap.mirror(SOURCE_SLOT, handle, false)
            .context("publish waiting view")?;
        #[cfg(feature = "diagnostics")]
        assert_eq!(heap.written[0].load(std::sync::atomic::Ordering::Relaxed) == u32::MAX, iteration == 1,
            "only the new typed null is copied and noted as written");
        #[cfg(not(feature = "diagnostics"))]
        let _ = iteration;
        let waiting = metadata_read(gpu, &heap, &root, &pso)?;
        gpu.execute(&[&waiting.list]);
        *words = waiting.words()?;
    }

    heap.mirror(SOURCE_SLOT, handle, true)
        .context("publish live view")?;
    let ready = metadata_read(gpu, &heap, &root, &pso)?;
    gpu.execute(&[&ready.list]);
    let ready_words = ready.words()?;
    let address = replacement.address();
    let ready_expected = [
        0x89ab_cdef,
        0x89ab_cdef,
        VIEW_INTEGER | 4,
        address as u32,
        (address >> 32) as u32,
        heap.raw,
    ];
    assert_eq!(ready_words, ready_expected, "live readback positive control");
    assert_eq!(waiting_words, [[0, 0, 0, 0, 0, heap.raw]; 2], "waiting readbacks must expose a coherent null tuple");
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process and shared descriptor reader exclusion"]
fn live_title_slot_invalidation_waits_only_for_its_physical_reader() -> Result<()> {
    ensure!(
        crate::host::shared_descriptor_readers(),
        "run with VICTORY_SHARED_DESCRIPTOR_READERS=1"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate reader heap")?);
    let unrelated = Arc::new(HostHeap::new(false, 1).context("allocate unrelated heap")?);
    ensure!(heap.raw != 0 && unrelated.raw != 0, "test requires raw twins");

    const VALUE: u32 = 0x27ab_cdef;
    let source = Buffer::new(VALUE);
    let _source_copy = source.prepare(gpu)?;
    let (root, pso) = direct_pipeline(gpu, SOURCE)?;
    let mut record = Box::new([0u32; 4]);
    let handle = record.as_mut_ptr() as u64;
    source.record(handle, 0);
    for heap in [&heap, &unrelated] {
        heap.mirror(SOURCE_SLOT, handle, true).context("publish live test view")?;
    }
    let key = heap.made.get(SOURCE_SLOT).context("live test slot")?;
    ensure!(key != 0 && unrelated.made.get(SOURCE_SLOT) == Some(key), "slot keys");
    let base = crate::host::vacate_counts();
    let reader = metadata_read(gpu, &heap, &root, &pso)?;
    let mut writer = None;
    let result = gated(gpu, |gate| {
        let submission = gpu.execute_own(&reader.list);
        ensure!(pending(gate, submission), "reader did not remain pending");
        // A make-null verdict on each heap, as a newer view's would be:
        // only a condemned slot is cleared.
        heap.condemn(SOURCE_SLOT);
        unrelated.condemn(SOURCE_SLOT);
        let writing_heap = Arc::clone(&heap);
        writer = Some(std::thread::spawn(move || {
            writing_heap.unmake_stale(1, vec![(SOURCE_SLOT, key)]);
        }));
        let started = std::time::Instant::now();
        while crate::host::vacate_counts()[1] == base[1]
            && started.elapsed() < Duration::from_secs(1)
        {
            std::thread::yield_now();
        }
        ensure!(
            crate::host::vacate_counts() == [base[0], base[1] + 1]
                && heap.made.get(SOURCE_SLOT) == Some(key)
                && heap.kept_in(SOURCE_SLOT).is_some(),
            "old descriptor, metadata and owner must remain available while the writer waits"
        );

        unrelated.unmake_stale(1, vec![(SOURCE_SLOT, key)]);
        ensure!(
            pending(gate, submission)
                && unrelated.shows_none(SOURCE_SLOT)
                && crate::host::vacate_counts() == [base[0] + 1, base[1] + 1],
            "invalidation of an unbound heap should finish while this reader is pending"
        );
        Ok(())
    });
    if let Some(writer) = writer {
        writer.join().expect("descriptor invalidation thread panicked");
    }
    result?;
    ensure!(crate::host::vacate_counts() == [base[0] + 2, base[1] + 1], "completed vacate counts");
    assert!(heap.shows_none(SOURCE_SLOT) && heap.kept_in(SOURCE_SLOT).is_none());
    let address = source.address();
    assert_eq!(
        reader.words()?,
        [VALUE, VALUE, VIEW_INTEGER | 4, address as u32, (address >> 32) as u32, heap.raw],
        "the pending reader must see the old typed view, raw twin and metadata"
    );

    let after = metadata_read(gpu, &heap, &root, &pso)?;
    gpu.execute(&[&after.list]);
    assert_eq!(
        after.words()?,
        [0, 0, 0, 0, 0, heap.raw],
        "the subsequent reader must see the coherent null tuple"
    );
    Ok(())
}


#[test]
#[ignore = "requires an isolated hardware process and shared descriptor reader exclusion"]
fn live_title_slot_replacement_waits_for_its_physical_reader() -> Result<()> {
    ensure!(
        crate::host::shared_descriptor_readers() && crate::host::late(),
        "run with VICTORY_SHARED_DESCRIPTOR_READERS=1 and VICTORY_LATE_WAIT=1"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate reader heap")?);
    ensure!(heap.raw != 0, "test requires raw twins");

    const OLD: u32 = 0x1023_4567;
    const NEW: u32 = 0x89ab_cdef;
    const NEXT_ELEMENT: u32 = 4;
    let source = Buffer::new(OLD);
    let mut replacement = Buffer::new(NEW);
    replacement.0.0[0] = 0x55aa_55aa;
    let old_owner = source.prepare(gpu)?.as_raw() as usize;
    let new_owner = replacement.prepare(gpu)?.as_raw() as usize;
    ensure!(old_owner != new_owner, "replacement needs different physical backing");
    let owns = |resource: usize| {
        heap.kept_in(SOURCE_SLOT)
            .is_some_and(|kept| kept.as_raw() as usize == resource)
    };

    let (root, pso) = direct_pipeline(gpu, SOURCE)?;
    let mut record = Box::new([0u32; 4]);
    let handle = record.as_mut_ptr() as u64;
    source.record(handle, 0);
    heap.mirror(SOURCE_SLOT, handle, true).context("publish old view")?;
    let old_key = record_key(handle);
    ensure!(old_key != 0 && heap.made.get(SOURCE_SLOT) == Some(old_key) && owns(old_owner));

    let reader = metadata_read(gpu, &heap, &root, &pso)?;
    let before_waits = crate::host::vacate_counts()[1];
    let mut writer = None;
    let result = gated(gpu, |gate| {
        let submission = gpu.execute_own(&reader.list);
        ensure!(pending(gate, submission), "reader did not remain pending");
        replacement.record(handle, NEXT_ELEMENT);
        let writing_heap = Arc::clone(&heap);
        writer = Some(std::thread::spawn(move || {
            writing_heap.mirror(SOURCE_SLOT, handle, true).is_some()
        }));
        let started = std::time::Instant::now();
        while crate::host::vacate_counts()[1] == before_waits && started.elapsed() < Duration::from_secs(1) {
            std::thread::yield_now();
        }
        ensure!(
            pending(gate, submission)
                && crate::host::vacate_counts()[1] == before_waits + 1
                && heap.made.get(SOURCE_SLOT) == Some(old_key)
                && owns(old_owner),
            "replacement must wait while the old key and retained resource stay visible"
        );
        Ok(())
    });
    let updated = writer.is_some_and(|thread| thread.join().expect("descriptor replacement thread panicked"));
    result?;
    ensure!(updated, "replacement did not resolve the live guest view");
    let new_key = record_key(handle);
    ensure!(new_key != old_key && heap.made.get(SOURCE_SLOT) == Some(new_key) && owns(new_owner));

    let expected = |value, address: u64| [
        value, value, VIEW_INTEGER | 4, address as u32, (address >> 32) as u32, heap.raw,
    ];
    assert_eq!(
        reader.words()?,
        expected(OLD, source.address()),
        "the pending reader must see the old typed view, raw twin and metadata"
    );

    let after = metadata_read(gpu, &heap, &root, &pso)?;
    gpu.execute(&[&after.list]);
    assert_eq!(
        after.words()?,
        expected(NEW, replacement.address() + u64::from(NEXT_ELEMENT) * 4),
        "the next reader must see the replacement owner and element offset in the full tuple"
    );
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process and shared descriptor reader exclusion"]
fn live_title_slot_replacement_rejects_staged_same_address_remap() -> Result<()> {
    ensure!(
        crate::host::shared_descriptor_readers() && crate::host::late(),
        "run with VICTORY_SHARED_DESCRIPTOR_READERS=1 and VICTORY_LATE_WAIT=1"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate reader heap")?);
    ensure!(heap.raw != 0, "test requires raw twins");
    const OLD: u32 = 0x1265_4321;
    const STAGED: u32 = 0xabcd_0132;
    const REMAPPED: u32 = 0x4156_ba98;
    let source = Buffer::new(OLD);
    let source_copy = source.prepare(gpu)?;
    let mut replacement = RemappedBuffer::new(STAGED)?;
    let address = replacement.at as u64;
    let staged_copy = prepare_buffer(address, gpu)?;

    let (root, pso) = direct_pipeline(gpu, SOURCE)?;
    let mut record = Box::new([0u32; 4]);
    let handle = record.as_mut_ptr() as u64;
    source.record(handle, 0);
    heap.mirror(SOURCE_SLOT, handle, true).context("publish old view")?;
    let old_key = record_key(handle);
    ensure!(old_key != 0 && heap.made.get(SOURCE_SLOT) == Some(old_key));

    let old_reader = metadata_read(gpu, &heap, &root, &pso)?;
    let before_waits = crate::host::vacate_counts()[1];
    let mut writer = None;
    let mut replacement_key = 0;
    let result = gated(gpu, |gate| {
        let submission = gpu.execute_own(&old_reader.list);
        ensure!(pending(gate, submission), "reader did not remain pending");
        buffer_record(address, handle, 0);
        replacement_key = record_key(handle);
        ensure!(replacement_key != old_key, "replacement record must name the mapped buffer");
        let writing_heap = Arc::clone(&heap);
        writer = Some(std::thread::spawn(move || {
            writing_heap.mirror(SOURCE_SLOT, handle, true).is_some()
        }));
        let started = std::time::Instant::now();
        while crate::host::vacate_counts()[1] == before_waits && started.elapsed() < Duration::from_secs(1) {
            std::thread::yield_now();
        }
        ensure!(
            pending(gate, submission) && crate::host::vacate_counts()[1] == before_waits + 1,
            "writer must have staged the replacement before changing its backing"
        );
        replacement.map(RemappedBuffer::PAGE, REMAPPED)?;
        ensure!(replacement.at as u64 == address && record_key(handle) == replacement_key);
        Ok(())
    });
    let updated = writer.is_some_and(|thread| thread.join().expect("descriptor replacement thread panicked"));
    result?;
    ensure!(updated, "replacement did not resolve the live guest view");
    ensure!(
        heap.made.get(SOURCE_SLOT) == Some(old_key)
            && heap.kept_in(SOURCE_SLOT).is_some_and(|kept| kept.as_raw() == source_copy.as_raw()),
        "failed generation validation must leave the entire old publication intact"
    );

    let expected = |value, address: u64| [
        value, value, VIEW_INTEGER | 4, address as u32, (address >> 32) as u32, heap.raw,
    ];
    let retained = metadata_read(gpu, &heap, &root, &pso)?;
    gpu.execute(&[&retained.list]);
    assert_eq!(old_reader.words()?, expected(OLD, source.address()));
    assert_eq!(
        retained.words()?, expected(OLD, source.address()),
        "the staged but remapped resource must not become visible"
    );

    let replacement_copy = prepare_buffer(address, gpu)?;
    ensure!(
        staged_copy.as_raw() != replacement_copy.as_raw(),
        "the mapped buffer must use a distinct host copy after recreation"
    );
    heap.mirror(SOURCE_SLOT, handle, true).context("retry same guest descriptor")?;
    ensure!(
        record_key(handle) == replacement_key
            && heap.made.get(SOURCE_SLOT) == Some(replacement_key)
            && heap.kept_in(SOURCE_SLOT).is_some_and(|kept| kept.as_raw() == replacement_copy.as_raw())
    );
    let after = metadata_read(gpu, &heap, &root, &pso)?;
    gpu.execute(&[&after.list]);
    assert_eq!(
        after.words()?, expected(REMAPPED, address),
        "retry must expose the current backing and the unchanged guest address"
    );
    Ok(())
}

#[test]
#[ignore = "requires an isolated hardware process and shared descriptor reader exclusion"]
fn raw_title_slot_clear_preserves_reader_and_rechecks_source() -> Result<()> {
    ensure!(
        crate::host::shared_descriptor_readers() && crate::host::late(),
        "run with VICTORY_SHARED_DESCRIPTOR_READERS=1 and VICTORY_LATE_WAIT=1"
    );
    let gpu = host().context("host D3D12 device unavailable")?;
    let heap = Arc::new(HostHeap::new(false, 1).context("allocate reader heap")?);
    ensure!(heap.raw != 0, "test requires raw twins");
    const OLD: u32 = 0x7d26_a18c;
    let source = Buffer::new(OLD);
    let owner = source.prepare(gpu)?;
    let (root, pso) = direct_pipeline(gpu, SOURCE)?;
    let mut record = Box::new([0u32; 4]);
    let handle = record.as_mut_ptr() as u64;
    source.record(handle, 0);
    heap.mirror(SOURCE_SLOT, handle, true).context("publish original typed view")?;
    let original = *record;
    let key = record_key(handle);
    ensure!(key != 0 && heap.made.get(SOURCE_SLOT) == Some(key));
    let retains_original = || {
        heap.kept_in(SOURCE_SLOT)
            .is_some_and(|kept| kept.as_raw() == owner.as_raw())
    };

    let reader = metadata_read(gpu, &heap, &root, &pso)?;
    let before_waits = crate::host::vacate_counts()[1];
    let mut writer = None;
    let result = gated(gpu, |gate| {
        let submission = gpu.execute_own(&reader.list);
        ensure!(pending(gate, submission), "reader did not remain pending");

        // A raw store bypasses the descriptor API and its mirroring.
        record.fill(0);
        let writing_heap = Arc::clone(&heap);
        writer = Some(std::thread::spawn(move || {
            writing_heap.mirror(SOURCE_SLOT, handle, false);
        }));
        let started = std::time::Instant::now();
        while crate::host::vacate_counts()[1] == before_waits && started.elapsed() < Duration::from_secs(1) {
            std::thread::yield_now();
        }
        ensure!(
            pending(gate, submission)
                && crate::host::vacate_counts()[1] == before_waits + 1
                && heap.made.get(SOURCE_SLOT) == Some(key)
                && retains_original(),
            "a raw clear must leave the entire old tuple and owner available while it waits"
        );

        // The clear has captured its raw source and is waiting on the gate.
        // Overwrite it before releasing the gate so the clear becomes stale.
        *record = original;
        Ok(())
    });
    if let Some(writer) = writer {
        writer.join().expect("raw descriptor writer panicked");
    }
    result?;
    ensure!(
        heap.made.get(SOURCE_SLOT) == Some(key) && retains_original(),
        "an obsolete raw clear replaced the restored view"
    );
    let address = source.address();
    assert_eq!(
        reader.words()?,
        [OLD, OLD, VIEW_INTEGER | 4, address as u32, (address >> 32) as u32, heap.raw],
        "the pending reader must see the old typed view, raw twin and metadata"
    );

    record.fill(0);
    assert!(heap.mirror(SOURCE_SLOT, handle, false).is_none());
    ensure!(heap.shows_none(SOURCE_SLOT) && heap.kept_in(SOURCE_SLOT).is_none());
    let after = metadata_read(gpu, &heap, &root, &pso)?;
    gpu.execute(&[&after.list]);
    assert_eq!(
        after.words()?,
        [0, 0, 0, 0, 0, heap.raw],
        "the next reader must see the stable clear as one coherent null tuple"
    );
    Ok(())
}
