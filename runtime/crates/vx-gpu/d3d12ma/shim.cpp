// The layer's use of D3D12 Memory Allocator (D3D12MemAlloc.h, D3D12MemAlloc.cpp: AMD's, v3.3.0, as
// released; LICENSE.txt, NOTICES.txt), as C functions for `vx_gpu::texheap`.
//
// A texture is placed in a piece of a heap of one of three pools of the allocator's: by what the heap
// may hold (textures that are targets, and those that are not: as the lowest heap tier wants them),
// and the textures placed on 4 KiB apart from the others (below).
// The pools have a fixed heap size. That is what keeps the allocator's own budget rule out: in its
// default pools, and in a pool that sizes its heaps itself, an allocation made while the process is
// over the system's budget gets a heap of its own before the heaps there are looked at
// (`CalcAllocationParams`, `AllocateMemory`), so their free space is never taken again and every
// texture is a heap. A pool with a fixed heap size has no such path. Whether a pool may make a heap
// is the caller's word (`grow`).
//
// A small texture is placed on 4 KiB where the host allows it (`on_4k`): at the default alignment
// every texture takes a multiple of 64 KiB, and most streamed textures are smaller than that. The
// allocator asks for it only on its own `CreateResource` path, which would own the texture; here
// the caller's `AllocateMemory` is given the sizes the device answers. These textures have heaps of
// their own: tens of thousands of pieces of a few KiB, taken and given back among pieces of
// megabytes, leave free space in which no large texture fits, and a heap is then made for one with
// hundreds of megabytes free (a drive as a Series S: 12 heaps made so with 600 to 870 MB free).
//
// The piece is the texture's private data, so it goes back to the allocator when the host destroys
// the texture, whoever held it last.
#include "D3D12MemAlloc.h"
#include <atomic>
#include <vector>

// {5C2E8E1B-93F4-4B0C-A6D1-3E7F0B2A9C44}
static const GUID PIECE = { 0x5c2e8e1b, 0x93f4, 0x4b0c, { 0xa6, 0xd1, 0x3e, 0x7f, 0x0b, 0x2a, 0x9c, 0x44 } };

struct Heaps {
    D3D12MA::Allocator* allocator;
    // [0] textures that are no targets, [1] targets, [2] textures placed on 4 KiB (no targets).
    D3D12MA::Pool* pools[3];
    UINT64 block;
};

static D3D12_HEAP_FLAGS holds(int target) {
    return target ? D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES : D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
}

// The allocator and its pools of heaps of `block` bytes.
namespace D3D12MA {
// D3D12MemAlloc.cpp: the last search of a heap leaves out the lists that cannot hold the allocation.
extern std::atomic<bool> g_VxNarrowSearch;
}

// For a test of ours: the same `steps` random allocations and frees on two virtual blocks (no device), one
// with the narrowed search and one without. The first step that differs, or -1.
extern "C" INT64 vx_d3d12ma_search_differs(UINT64 seed, UINT32 steps) {
    D3D12MA::VIRTUAL_BLOCK_DESC desc = {};
    desc.Size = 64ull << 20;
    D3D12MA::VirtualBlock* blocks[2] = {};
    for (D3D12MA::VirtualBlock*& block : blocks)
        if (FAILED(D3D12MA::CreateVirtualBlock(&desc, &block))) return 0;
    std::vector<D3D12MA::VirtualAllocation> live[2];
    auto random = [&seed] {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        return seed;
    };
    const bool was = D3D12MA::g_VxNarrowSearch.load();
    INT64 differs = -1;
    for (UINT32 step = 0; step < steps && differs < 0; ++step) {
        const UINT64 kind = random(), size = random(), align = random();
        // About three allocations to two frees, so that the blocks fill up and fragment.
        if (kind % 5 < 2 && !live[0].empty()) {
            const size_t at = size % live[0].size();
            for (int i = 0; i < 2; ++i) {
                blocks[i]->FreeAllocation(live[i][at]);
                live[i][at] = live[i].back();
                live[i].pop_back();
            }
            continue;
        }
        D3D12MA::VIRTUAL_ALLOCATION_DESC want = {};
        want.Size = (1 + size % (size % 7 == 0 ? 1024 : 64)) << 12;
        want.Alignment = align % 3 == 0 ? 65536 : 4096;
        UINT64 offsets[2] = {};
        HRESULT results[2] = {};
        for (int i = 0; i < 2; ++i) {
            D3D12MA::g_VxNarrowSearch.store(i == 0);
            D3D12MA::VirtualAllocation made = {};
            results[i] = blocks[i]->Allocate(&want, &made, &offsets[i]);
            if (SUCCEEDED(results[i])) live[i].push_back(made);
        }
        if (results[0] != results[1] || offsets[0] != offsets[1]) differs = step;
    }
    D3D12MA::g_VxNarrowSearch.store(was);
    for (D3D12MA::VirtualBlock* block : blocks) {
        block->Clear();
        block->Release();
    }
    return differs;
}

extern "C" HRESULT vx_d3d12ma_create(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block, int narrow, Heaps** heaps) {
    *heaps = nullptr;
    D3D12MA::g_VxNarrowSearch.store(narrow != 0);
    D3D12MA::ALLOCATOR_DESC desc = {};
    desc.pDevice = device;
    desc.pAdapter = adapter;
    // A heap is not zeroed at its making: a piece holds what the texture before it held anyway.
    desc.Flags = D3D12MA::ALLOCATOR_FLAG_DEFAULT_POOLS_NOT_ZEROED;
    Heaps made = {};
    made.block = block;
    HRESULT hr = D3D12MA::CreateAllocator(&desc, &made.allocator);
    for (int i = 0; SUCCEEDED(hr) && i < 3; ++i) {
        D3D12MA::POOL_DESC pool = {};
        pool.HeapProperties.Type = D3D12_HEAP_TYPE_DEFAULT;
        pool.HeapFlags = holds(i == 1) | D3D12MA_RECOMMENDED_HEAP_FLAGS;
        // Small-texture pool (4 KiB / tight-aligned) uses half-size blocks so
        // transient streamed mips empty and return heaps to WDDM sooner.
        pool.BlockSize = (i == 2 && block >= (32ull << 20)) ? (block / 2) : block;
        hr = made.allocator->CreatePool(&pool, &made.pools[i]);
    }
    if (FAILED(hr)) {
        for (D3D12MA::Pool* pool : made.pools)
            if (pool) pool->Release();
        if (made.allocator) made.allocator->Release();
        return hr;
    }
    *heaps = new Heaps(made);
    return S_OK;
}

// A texture of `desc` in `state`, placed in a piece of `info`'s size and alignment (what the device
// answered for `desc`) of a heap, of the pool of the textures on 4 KiB with `on_small`; `how` as
// `vx_d3d12ma_texture`'s, without the 4.
static HRESULT place(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                     const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, D3D12_RESOURCE_STATES state, BOOL grow,
                     ID3D12Resource** texture, UINT32* how) {
    *texture = nullptr;
    *how = 0;
    const int target = (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr;
    if (info->SizeInBytes > heaps->block) {
        D3D12MA::ALLOCATION_DESC own = {};
        own.HeapType = D3D12_HEAP_TYPE_DEFAULT;
        own.ExtraHeapFlags = holds(target);
        own.Flags = D3D12MA::ALLOCATION_FLAG_COMMITTED;
        hr = heaps->allocator->AllocateMemory(&own, info, &piece);
        *how = 2;
    } else {
        D3D12MA::ALLOCATION_DESC in = {};
        in.CustomPool = heaps->pools[on_small ? 2 : target];
        in.Flags = grow
            ? D3D12MA::ALLOCATION_FLAG_NONE
            : (D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE | D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY);
        hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        if (FAILED(hr) && !grow) {
            in.Flags = D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY;
            hr = heaps->allocator->AllocateMemory(&in, info, &piece);
            *how = 1;
        }
    }
    if (FAILED(hr)) return hr;
    hr = device->CreatePlacedResource(piece->GetHeap(), piece->GetOffset(), desc, state, nullptr, IID_PPV_ARGS(texture));
    if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    // The texture holds the piece now; where it does not, this gives the piece back.
    piece->Release();
    if (FAILED(hr) && *texture) {
        (*texture)->Release();
        *texture = nullptr;
    }
    return hr;
}

// A texture of `asked` in `state`, placed in a piece of a heap using cached allocation info
// (`whole_size`, `whole_align`, and optional `small_size` when 4 KiB placement is smaller);
// `bytes` is the piece's size. With `grow` its pool may make a heap for it; without, it is placed
// in the heaps there are, and only where none has room is a heap made all the same (`how` 1: the
// texture is needed). A texture larger than a heap gets a heap of its own (`how` 2). `how` has 4
// added for a texture placed on 4 KiB, and `saved` is what that took less than the default
// alignment would have. A texture the device said it places on 4 KiB and then does not is placed
// at the default alignment.
// `D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT` (Agility SDK 1.616+).
static constexpr D3D12_RESOURCE_FLAGS VX_TIGHT_ALIGNMENT_FLAG = static_cast<D3D12_RESOURCE_FLAGS>(0x400);

extern "C" HRESULT vx_d3d12ma_texture(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* asked,
                                           UINT64 whole_size, UINT64 whole_align, UINT64 small_size,
                                           UINT64 small_align, BOOL small_tight,
                                           D3D12_RESOURCE_STATES state, BOOL grow, ID3D12Resource** texture,
                                           UINT64* bytes, UINT32* how, UINT64* saved) {
    *texture = nullptr;
    *how = 0;
    *saved = 0;
    if (whole_size == UINT64_MAX) return E_INVALIDARG;
    D3D12_RESOURCE_DESC desc = *asked;
    const D3D12_RESOURCE_ALLOCATION_INFO whole = { whole_size, whole_align };
    if (small_size != 0 && small_size < whole_size) {
        if (small_tight) {
            desc.Alignment = 0;
            desc.Flags = static_cast<D3D12_RESOURCE_FLAGS>(desc.Flags | VX_TIGHT_ALIGNMENT_FLAG);
        } else {
            desc.Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
        }
        const D3D12_RESOURCE_ALLOCATION_INFO small_info = { small_size, small_align };
        const bool use_small_pool = small_align < 65536
            && small_size <= (1ull << 20)
            && (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) == 0;
        *bytes = small_size;
        if (SUCCEEDED(place(heaps, device, &desc, &small_info, use_small_pool, state, grow, texture, how))) {
            *how += 4;
            *saved = whole_size - small_size;
            return S_OK;
        }
        desc = *asked;
    }
    *bytes = whole_size;
    return place(heaps, device, &desc, &whole, false, state, grow, texture, how);
}

// The bytes of the allocator's heaps of the card's own memory, and those of them in pieces taken (the
// allocator's own counts; no pass over its heaps).
extern "C" void vx_d3d12ma_bytes(Heaps* heaps, UINT64* all, UINT64* taken) {
    D3D12MA::Budget own = {};
    heaps->allocator->GetBudget(&own, nullptr);
    *all = own.Stats.BlockBytes;
    *taken = own.Stats.AllocationBytes;
}

// The pools' heaps: their count and bytes (a pass over them, for a line said now and then). What
// `vx_d3d12ma_bytes` counts beyond these bytes is in heaps of one texture.
extern "C" void vx_d3d12ma_blocks(Heaps* heaps, UINT64* count, UINT64* bytes) {
    *count = 0;
    *bytes = 0;
    for (D3D12MA::Pool* pool : heaps->pools) {
        D3D12MA::Statistics s = {};
        pool->GetStatistics(&s);
        *count += s.BlockCount;
        *bytes += s.BlockBytes;
    }
}
