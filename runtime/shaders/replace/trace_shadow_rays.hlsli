// trace_shadow_rays.hlsli: the trace of the light shadow passes' CS_TraceShadowRays programs, shared by
// the replacements of _Full (07c93bfb77fecebb), _Eighth (96ccb14ef981fd85), _Quarter (0e64f14fae060d04),
// _Half (002e93a6cc2aa355) and FullAdaptive (dbdbf36298727135). Each program runs it twice per trace, on two
// copies of it: on the structure the light record's view-heap slot names, and on the pass's fixed view when
// that slot is 0 (dbdb has two traces, so four copies).
//
// What is shared and why it may be:
// - the walk is a host ray query with the console walk's flags and mask, the same in all twelve copies (the
//   readings' site tables: flags 0x14, mask 0xD5, the opaque test live, a commit ends the walk), and its
//   stop, the literal cap 0xFFFF in all twelve (shadow_rays_trace_at);
// - the candidate body is 07c9's translated code (its unmatched path, console 0x33E8-0x4220; the matched
//   path 0x257C-0x33E0 is the same code, cdiff 633 of 640 instructions, apart from the reject and the dead
//   test below). The 32-bit programs' bodies are the same loads, constants and samples (signature
//   comparison 0.877 with 07c9's; 0e64 and 002e are 96cc's code). Where they differ, the host takes what
//   this text does:
//   - 96cc and 0e64 read the UV buffer's second-stream stride (0e64 also its base) from the first lane
//     outside a waterfall loop (96cc 0x34B8, 0e64 0x346C/0x3470); 07c9's code, used here, reads each
//     lane's own;
//   - the 32-bit forms branch on the owner match for the whole wave (96cc 0x2A68-0x2A6C) and read the
//     instance's fields at scalar addresses: on the console every lane in a body is at one instance (the
//     top level is walked wave-coherently); on the host each lane has its own candidate, and the match,
//     the reject and the instance's fields are the lane's own;
//   - the console's waterfall loops over per-lane descriptors are the lane's own descriptor, indexed per
//     lane (NonUniformResourceIndex).
//
// The names are the decompile's numbers of 07c9's translation, its descriptor-heap
// arrays put back as ResourceDescriptorHeap (README "Descriptors").

#include "view_heap_layout.hlsli"

struct BindlessCBV_1_1_1
{
    float4 _m0[4096];
};

// A table's constant view, by its dword of the table's list (t252): with the top bit set its constants lie in
// the heap view (the raw view of the title's graphics heap as the card reads it in place, at the view heap
// slot after the null slot that ends the title's slots) at the offset in its low 28 bits times 16; otherwise
// the dword is the slot of a raw view that begins at them. Row `row` of them (16 bytes).
float4 table_cbv(uint e, uint row)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    return asfloat(b.Load4((placed ? (e << 4u) : 0u) + (row << 4u)));
}
// The bytes (0, 4, 8 or 12) by which the raw view at each host view heap slot begins before the
// console's view (vx_shader::emit::SLOT_SHIFTS, t253 space1): added to every byte offset through a
// view from the heap, except where the sum passes 2^32, as the translation does.
ByteAddressBuffer view_shifts : register(t253, space1);
uint shifted_by(uint s, uint off) { uint b = off + s; return b < s ? off : b; }
uint shifted(uint slot, uint off) { return shifted_by(view_shifts.Load<uint>(min(slot, 2097151u) * 4u), off); }
// Whether view heap slot `slot` (a light record's) shows a host ray-tracing structure: one of the title's
// slots whose shift is the structure mark (vx_shader::emit::SHIFT_STRUCTURE), which the layer writes with
// the slot's structure view and only then. Any other slot is not traced (the ray misses): a texture, buffer
// or null view read as a structure is undefined, and on AMD RDNA 2 the walk took its bytes as a node
// address and page-faulted or hung the GPU at the world's first frames.
static const uint SHIFT_STRUCTURE = 0x80u;
bool shows_structure(uint slot) { return slot < TITLE_LIMIT && view_shifts.Load<uint>(slot * 4) == SHIFT_STRUCTURE; }
ByteAddressBuffer heap_srv_raw(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
RWByteAddressBuffer heap_uav_raw(uint i) { RWByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4> heap_tex2d(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2DArray<float4> heap_tex2darray(uint i) { Texture2DArray<float4> r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4> heap_buf(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float> heap_rwtex2d_float(uint i) { RWTexture2D<float> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4> heap_rwtex2d(uint i) { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
RWBuffer<float> heap_rwbuf_float(uint i) { RWBuffer<float> r = ResourceDescriptorHeap[i]; return r; }

uint2 spvTextureSize(Texture2D<float4> Tex, uint Level, out uint Param)
{
    uint2 ret;
    Tex.GetDimensions(Level, ret.x, ret.y, Param);
    return ret;
}

// What the pass gives every candidate of one lane's ray (the program's registers, set before the walk).
struct ShadowRaysPass
{
    uint records;     // heap slot of the records R (slot 0 +0x280), clamped as the translation clamps it
    uint palette;     // heap slot of the palette of alpha test 2 (slot 0 +0x1C0)
    uint key52;       // owner key ((record +0x24 << 5) & 0xFFE00000) | (record +0x6C & 0x1FFFFF): 07c9 s52
    uint key53;       // (record +0x6C bit 23 ? 0x80000000 : 0) | bfe(record +0x8C, 3, 21): 07c9 s53
    float lod_scale;  // the LOD's factor of t: 07c9 v26
    float3 zero_term; // the vector whose length enters the LOD times 0 (07c9 v19 v20 v21, the origin)
};

// A candidate as the body reads it: the query's candidate getters.
struct ShadowRaysCandidate
{
    float t;           // v50: CandidateTriangleRayT
    float i;           // v59, I / den: CandidateTriangleBarycentrics().x
    float j;           // v60, J / den: CandidateTriangleBarycentrics().y
    uint contribution; // instance +52 & 0xFFFFFF: CandidateInstanceContributionToHitGroupIndex
    uint geometry;     // triangle +48 >> 8: CandidateGeometryIndex
    uint instance_id;  // instance +48 & 0xFFFFFF: CandidateInstanceID
    uint primitive;    // triangle +52 / +56 by the pointer's kind: CandidatePrimitiveIndex
};

// What the code after the walk reads (07c9 "Live at X"): the hit, t, I and J, and through the committed
// pointers the contribution, the geometry index and the primitive index; and the hit kind the commit writes
// (07c9 v37, 96cc v14: 0xFE front face, 0xFF back face, CommittedTriangleFrontFace), 0 when nothing is committed.
// And what the walk's stop leaves (shadow_rays_trace_at): `count`, the candidate loop's passes (the 32-bit
// programs' count register, which X tests > 0xFFFE: 96cc v38, 0e64 v36, 002e v31, dbdb v34 / v35), and `cap`,
// all ones where the loop stopped at the cap, else 0 (07c9 v53, which X tests == -1).
struct ShadowRaysHit
{
    bool hit;
    float t;
    float i;
    float j;
    uint contribution;
    uint geometry;
    uint primitive;
    uint kind;
    uint count;
    uint cap;
};

// Helper: decode a packed signed-16x2 UV dword with scale, matching the console's snorm16 decode.
float2 shadow_rays_snorm16x2(uint packed, float scale)
{
    float u = max(float(int((packed & 65535u) << 16u) >> 16) * (1.0f / 32767.0f), -1.0f);
    float v = max(float(int(packed) >> 16) * (1.0f / 32767.0f), -1.0f);
    return float2(scale * u, scale * v);
}

// The candidate body (07c9 C 0x2450, J 0x4224): 0xFFFFFFFF commits the candidate, 0 rejects it. `kind` is the
// hit kind the walk holds at its entry and `bound` the t the matched path compares with (below).
uint shadow_rays_body_at(ShadowRaysCandidate c, ShadowRaysPass p, SamplerState s0, uint kind, float bound)
{
    uint _10174 = c.contribution; // instance +52 (0x2484)
    uint _10176 = 16383u & _10174;
    uint _10272 = c.geometry; // triangle +48 >> 8 (0x24E8; instance +60, 0x24B8, only its base)
    uint _10278 = _10272 + _10176; // r (0x250C)
    uint _10280 = ((16777215u & _10174) >> 20u) & 15u;
    uint _10316 = _10278 * 116u;

    // Hoist the pass-uniform records buffer handle and shift once per candidate.
    ByteAddressBuffer recBuf = heap_srv_raw(p.records);
    uint recShift = view_shifts.Load<uint>(min(p.records, 2097151u) * 4u);

    uint r0 = recBuf.Load(shifted_by(recShift, min(_10316, 2147483584u) & 0xfffffffcu)); // R[r] +0 (0x2524)
    uint _10331 = 16777215u & c.instance_id; // instance +48 & 0xFFFFFF (0x2518)
    uint _10336 = (((_10331 >> 7u) & 131071u) << 4u) | _10280;
    // The owner match (0x2510-0x2574).
    bool _10339 = (p.key53 & 2147483647u) == _10336;
    bool _10340 = p.key52 == (((_10331 & 127u) << 21u) | _10336);
    // Matched, with record +0x6C bit 23 (s53 bit 31): reject (0x2580-0x258C). Matched otherwise, the
    // console also requires (hit kind v37 != 0xFE or !(v28 < t)) (0x259C-0x25BC).
    if ((_10339 || _10340) && (((p.key53 >> 31u) != 0u) || ((kind == 254u) && (bound < c.t))))
    {
        return 0u;
    }
    // The decision (both paths): reject when R +0 & 0x3C000; commit when R +84 <= 0; else alpha test 1,
    // and alpha test 2 when it passes and R +0 bit 18 is set.
    if ((245760u & r0) != 0u)
    {
        return 0u;
    }
    float alphaRef = asfloat(recBuf.Load(shifted_by(recShift, min(_10316 + 84u, 2147483584u) & 0xfffffffcu)));
    if (!(0.0f < alphaRef))
    {
        return 4294967295u;
    }

    // Alpha test 1: load R[r] +4, +12, +16 in a single Load4.
    float w0 = (1.0f - c.i) - c.j;
    uint4 r4_16 = recBuf.Load4(shifted_by(recShift, min(_10316 + 4u, 2147483584u) & 0xfffffffcu));
    uint idxSlot = min(min((r4_16.z << 5u) >> 5u, TITLE_LIMIT), NULL_SLOT);
    uint idxShift = view_shifts.Load<uint>(min(idxSlot, 2097151u) * 4u);
    ByteAddressBuffer idxBuf = heap_srv_raw(NonUniformResourceIndex(idxSlot));

    uint2 _11842 = idxBuf.Load2(shifted_by(idxShift, 0u));
    uint _11849 = ((_11842.x << 4u) & 2097136u) | 12u;
    uint _11857 = idxBuf.Load(shifted_by(idxShift, min((c.primitive << 2u) + _11849, 2147483584u) & 0xfffffffcu));
    uint2 _11869 = idxBuf.Load2(shifted_by(idxShift, min(12u + (32752u & (_11857 >> 17u)), 2147483584u) & 0xfffffffcu));
    uint _11882 = (_11849 + (_11842.y << 2u)) + ((((_11869.x << 2u) & 65536u) | (65535u & _11869.y)) << 1u);

    uint _11884 = _11882 + (254u & (_11857 << 1u));
    uint _11891 = idxBuf.Load(shifted_by(idxShift, min(2147483644u & _11884, 2147483584u) & 0xfffffffcu));
    uint _11900 = (1u == (1u & (_11884 >> 1u))) ? (_11891 >> 16u) : (65535u & _11891);

    uint _11898 = _11882 + (254u & (_11857 >> 6u));
    uint _11907 = idxBuf.Load(shifted_by(idxShift, min(2147483644u & _11898, 2147483584u) & 0xfffffffcu));

    uint _11914 = _11882 + (254u & (_11857 >> 13u));
    uint _11923 = idxBuf.Load(shifted_by(idxShift, min(2147483644u & _11914, 2147483584u) & 0xfffffffcu));
    uint _11932 = (1u == (1u & (_11914 >> 1u))) ? (_11923 >> 16u) : (65535u & _11923);

    bool swapV = 1u == (1u & (r4_16.x >> 6u));
    uint v0Idx = ((swapV ? _11932 : _11900) << 8u) >> 8u;
    uint v1Idx = (((1u == (1u & (_11898 >> 1u))) ? (_11907 >> 16u) : (65535u & _11907)) << 8u) >> 8u;
    uint v2Idx = ((swapV ? _11900 : _11932) << 8u) >> 8u;

    uint uvSlot = min(min((r4_16.w << 5u) >> 5u, TITLE_LIMIT), NULL_SLOT);
    uint uvShift = view_shifts.Load<uint>(min(uvSlot, 2097151u) * 4u);
    ByteAddressBuffer uvBuf = heap_srv_raw(NonUniformResourceIndex(uvSlot));

    uint _11944 = uvBuf.Load(shifted_by(uvShift, 12u));
    uint uvStride = ((60u & (_11944 >> 3u)) << 8u) >> 8u;
    uint uvBase = 33554428u & (_11944 >> 7u);
    bool uvFloat2 = 2u == (15u & _11944);

    uint uvOff0 = (v0Idx * uvStride) + uvBase;
    uint uvOff1 = (v1Idx * uvStride) + uvBase;
    uint uvOff2 = (v2Idx * uvStride) + uvBase;

    float2 uv0, uv1, uv2;
    float uvScale = 0.0f;
    bool uvScaleLoaded = false;
    if (uvFloat2)
    {
        uv0 = asfloat(uvBuf.Load2(shifted_by(uvShift, min(uvOff0, 2147483584u) & 0xfffffffcu)));
        uv1 = asfloat(uvBuf.Load2(shifted_by(uvShift, min(uvOff1, 2147483584u) & 0xfffffffcu)));
        uv2 = asfloat(uvBuf.Load2(shifted_by(uvShift, min(uvOff2, 2147483584u) & 0xfffffffcu)));
    }
    else
    {
        uvScale = asfloat(uvBuf.Load(shifted_by(uvShift, 124u)));
        uvScaleLoaded = true;
        uv0 = shadow_rays_snorm16x2(uvBuf.Load(shifted_by(uvShift, min(uvOff0, 2147483584u) & 0xfffffffcu)), uvScale);
        uv1 = shadow_rays_snorm16x2(uvBuf.Load(shifted_by(uvShift, min(uvOff1, 2147483584u) & 0xfffffffcu)), uvScale);
        uv2 = shadow_rays_snorm16x2(uvBuf.Load(shifted_by(uvShift, min(uvOff2, 2147483584u) & 0xfffffffcu)), uvScale);
    }

    float2 uvInterp = (w0 * uv0) + (c.i * uv1) + (c.j * uv2);
    float4 uvXform = asfloat(recBuf.Load4(shifted_by(recShift, min(_10316 + 68u, 2147483584u) & 0xfffffffcu)));
    uint _12165 = recBuf.Load(shifted_by(recShift, min(_10316 + 52u, 2147483584u) & 0xfffffffcu));

    float _12175 = p.lod_scale * c.t;
    float2 sampleUv = uvXform.xy * uvInterp + uvXform.zw;

    // The texture's size and levels: bind the lane's own texture handle once for both GetDimensions and SampleLevel.
    uint texSlot = min(min(((_12165 << 5u) >> 5u), TITLE_LIMIT), NULL_SLOT);
    Texture2D<float4> alphaTex = heap_tex2d(NonUniformResourceIndex(texSlot));
    uint _12242;
    uint2 _12192 = spvTextureSize(alphaTex, 0u, _12242);
    uint _12195 = _12192.x - 1u;
    uint _12184 = ((_12195 << 30u) >> 30u) | ((((_12195 >> 2u) & 16383u) | ((_12192.y - 1u) << 14u)) << 2u);
    uint _12229 = (((((_12192.x - 1u) >> 2u) & 16383u) | ((_12192.y - 1u) << 14u)) >> 14u) & 65535u;
    uint _12247 = ((2415923116u | ((_12242 - 1u) << 16u)) >> 12u) & 15u;
    uint _12250 = _12247 & 31u;
    float _12253 = _12175 + _12175;
    float _12254 = float(int((_12229 + 1u) >> _12250));
    float _12256 = float(int((((_12184 << 16u) >> 16u) + 1u) >> _12250));
    uint _12260 = asuint(_12256) | asuint(_12254);
    float _12266 = 7.0f + log2(_12253);
    float _12271 = ((asuint(_12266) & 2147483647u) == 0u) ? 0.0f : max(0.0f, _12266);
    float _12273 = (-1.0f) + log2(((_12260 & 2147483647u) == 0u) ? asfloat(_12260) : min(_12256, _12254));
    float _12274 = (-5.0f) + _12273;
    float _12279 = ((asuint(_12274) & 2147483647u) == 0u) ? 0.0f : max(0.0f, _12274);
    uint _12282 = asuint(_12271) | asuint(_12279);
    float _12286 = ((_12282 & 2147483647u) == 0u) ? asfloat(_12282) : min(_12271, _12279);
    float _12296 = alphaTex.SampleLevel(s0, sampleUv, _12286).w;
    bool _12299 = _12296 >= alphaRef;
    if (!_12299)
    {
        return 0u;
    }
    bool _12301 = 1u == (1u & (r0 >> 18u));
    if (!_12301)
    {
        return 4294967295u;
    }

    // Alpha test 2: reuse recBuf/uvBuf and hoist palBuf/palShift once.
    uint _12310 = uvBuf.Load(shifted_by(uvShift, 4u));
    uint _12315 = uvBuf.Load(shifted_by(uvShift, 16u));
    uint uv2Stride = ((60u & (_12315 >> 3u)) << 8u) >> 8u;
    uint uv2Base = 33554428u & (_12315 >> 7u);
    bool uv2Float2 = 2u == (15u & _12315);

    uint _12364 = recBuf.Load(shifted_by(recShift, min(_10316 + 56u, 2147483584u) & 0xfffffffcu));
    uint palOff = (((((60u & (_12310 >> 3u)) << 8u) >> 8u) * v0Idx) + (33554428u & (_12310 >> 7u)));
    float _12368 = 0.0039215688593685626983642578125f * float((uvBuf.Load(shifted_by(uvShift, min(palOff, 2147483584u) & 0xfffffffcu)) >> 8u) & 255u);
    uint _12371 = uint(63.0f * _12368) << 4u;
    uint _12372 = _12364 + _12371;

    ByteAddressBuffer palBuf = heap_srv_raw(p.palette);
    uint palShift = view_shifts.Load<uint>(min(p.palette, 2097151u) * 4u);
    float3 _12386 = asfloat(palBuf.Load3(shifted_by(palShift, min(656u + _12372, 2147483584u) & 0xfffffffcu)));
    float3 _12402 = asfloat(palBuf.Load3(shifted_by(palShift, min(528u + _12372, 2147483584u) & 0xfffffffcu)));

    uint uv2Off0 = (uv2Stride * v0Idx) + uv2Base;
    uint uv2Off1 = (uv2Stride * v1Idx) + uv2Base;
    uint uv2Off2 = (uv2Stride * v2Idx) + uv2Base;

    float2 uv2_0, uv2_1, uv2_2;
    if (uv2Float2)
    {
        uv2_0 = asfloat(uvBuf.Load2(shifted_by(uvShift, min(uv2Off0, 2147483584u) & 0xfffffffcu)));
        uv2_1 = asfloat(uvBuf.Load2(shifted_by(uvShift, min(uv2Off1, 2147483584u) & 0xfffffffcu)));
        uv2_2 = asfloat(uvBuf.Load2(shifted_by(uvShift, min(uv2Off2, 2147483584u) & 0xfffffffcu)));
    }
    else
    {
        if (!uvScaleLoaded)
        {
            uvScale = asfloat(uvBuf.Load(shifted_by(uvShift, 124u)));
        }
        uv2_0 = shadow_rays_snorm16x2(uvBuf.Load(shifted_by(uvShift, min(uv2Off0, 2147483584u) & 0xfffffffcu)), uvScale);
        uv2_1 = shadow_rays_snorm16x2(uvBuf.Load(shifted_by(uvShift, min(uv2Off1, 2147483584u) & 0xfffffffcu)), uvScale);
        uv2_2 = shadow_rays_snorm16x2(uvBuf.Load(shifted_by(uvShift, min(uv2Off2, 2147483584u) & 0xfffffffcu)), uvScale);
    }

    float2 uv2Interp = (w0 * uv2_0) + (c.i * uv2_1) + (c.j * uv2_2);
    float2 sampleUv2 = float2(_12402.z + (_12402.y * uv2Interp.y + _12402.x * uv2Interp.x),
                              _12386.z + (_12386.y * uv2Interp.y + _12386.x * uv2Interp.x));
    uint tex2Slot = min(min(((palBuf.Load(shifted_by(palShift, min((1936u + _12364) + _12371, 2147483584u) & 0xfffffffcu)) << 5u) >> 5u), TITLE_LIMIT), NULL_SLOT);
    return (0.125f <= heap_tex2d(NonUniformResourceIndex(tex2Slot)).SampleLevel(s0, sampleUv2, _12286).w) ? 4294967295u : 0u;
}

// The body of a walk entered with hit kind 0 (the four programs above): the matched path's test always passes.
uint shadow_rays_body(ShadowRaysCandidate c, ShadowRaysPass p, SamplerState s0)
{
    return shadow_rays_body_at(c, p, s0, 0u, 0.0f);
}

// No hit: what X reads after a walk that commits nothing (t is t max, I, J and the pointers 0), and a count of
// 0 below the cap.
ShadowRaysHit shadow_rays_miss(float tmax)
{
    ShadowRaysHit h;
    h.hit = false;
    h.t = tmax;
    h.i = 0.0f;
    h.j = 0.0f;
    h.contribution = 0u;
    h.geometry = 0u;
    h.primitive = 0u;
    h.kind = 0u;
    h.count = 0u;
    h.cap = 0u;
    return h;
}

// One copy's walk (07c9 heap copy: E 0x1E08, W [0x1E00, 0x4398), X 0x4398; the fixed copy the same at
// +0x2A00) as a host ray query on `scene`.
// - Flags 0x14: ACCEPT_FIRST_HIT_AND_END_SEARCH (a commit, opaque or from the body, takes the lane out of
//   the walk, 0x4388-0x4390) and CULL_BACK_FACING_TRIANGLES (cull multiplier 1, 0x232C; the instance's
//   flags enter as D3D12 uses them). No opacity flag: the opaque test is live (triangle +48 bit 0 and the
//   instance's flags, 0x2400-0x2444), so the host decides from the geometry's and the instance's flags,
//   and only non-opaque candidates reach the body. Mask 0xD5 (instance +48 & 0xD5000000, 0x21B4).
// - The ray: [t min, t max) on the console (0x23D0, 0x23E0), [t min, t max] on the host; a candidate at
//   exactly t max may differ. D3D12 takes no t min below 0: the host traces
//   [max(t min, 0), t max], so a candidate in [t min, 0) is not found. A ray with a NaN, or with no
//   range left, is not traced; the console's walk finds nothing in an empty range either.
// - The root load (header +48) is the constant 1: the root skip of the 32-bit form is never taken.
// - The stop: every walk of the five programs counts its passes and leaves at a count of 0xFFFF, a literal in
//   the code, and X counts a capped lane as a hit. 07c9 counts the wave's passes (s19 += 1, then
//   `s_cmpk_gt_u32 s19, 0xfffe` before the pass's node test: 0x1FC4/0x1FCC, fixed 0x49C4/0x49CC; the lanes
//   still in the walk get v53 = -1 and leave it), and X tests v53 == -1 (0x43A0, 0x6DA0). The 32-bit forms
//   count each lane's node visits (+1 at each top- and bottom-level pass) and end the lane after the pass
//   when !(0xFFFF > count) (`v_cmp_gt_u32 0xffff, count`: 96cc v38 0x4794, fixed 0x722C; 0e64 v36 0x4744,
//   0x71E4; 002e v31 0x468C, 0x712C; dbdb trace 1 v34 0x4824, v35 0x7374, trace 2 v34 0xCC34, v35 0xF754),
//   and X tests count > 0xFFFE (96cc 0x7334, 0x76E4; 0e64 0x72EC, 0x769C; 002e 0x7234, 0x75E4; dbdb 0x74A4,
//   0x788C, 0xF854, 0xFB7C). A capped lane has nothing committed (a commit ends the walk first), so X reads
//   the committed pointers as 0: the console's hit path then reads the structure's header through them, which
//   the host has not; the host gives what the query holds, the miss's values (t max; I, J, contribution,
//   geometry, primitive and kind 0). Here the candidate loop counts its passes from 0, one per candidate,
//   and before a candidate's body ends the query at count > 0xFFFE (the same test as 0xFFFF > count failing),
//   with `count` and `cap` (all ones) in the result. A pass of the console's walk is a node visit and a pass
//   of the candidate loop is a candidate, and a ray has at most as many candidates as node visits (07c9: as
//   the wave has passes): so the host's stop never ends a ray the console would not have ended, and it may
//   let one go on that the console would have ended.
// - The LDS stack and the walk's registers are gone with the walk.
// - `kind` and `bound`: the hit kind the walk is entered with and the matched path's bound (shadow_rays_body_at).
ShadowRaysHit shadow_rays_trace_at(RaytracingAccelerationStructure scene, float3 origin, float tmin, float3 direction,
                                   float tmax, ShadowRaysPass p, SamplerState s0, uint kind, float bound)
{
    ShadowRaysHit h = shadow_rays_miss(tmax);
    float t0 = max(tmin, 0.0f);
    if (!(t0 < tmax) || isnan(tmin) || any(isnan(origin)) || any(isnan(direction)))
    {
        return h;
    }
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    RayDesc ray = { origin, t0, direction, tmax };
    q.TraceRayInline(scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, 0xD5u, ray);
    while (q.Proceed())
    {
        // The stop (above): a capped lane leaves with nothing committed.
        h.count += 1u;
        if (h.count > 65534u)
        {
            h.cap = 4294967295u;
            q.Abort();
            break;
        }
        // A non-opaque candidate: the body (C 0x2450 to J 0x4224).
        ShadowRaysCandidate c;
        c.t = q.CandidateTriangleRayT();
        float2 b = q.CandidateTriangleBarycentrics();
        c.i = b.x;
        c.j = b.y;
        c.contribution = q.CandidateInstanceContributionToHitGroupIndex();
        c.geometry = q.CandidateGeometryIndex();
        c.instance_id = q.CandidateInstanceID();
        c.primitive = q.CandidatePrimitiveIndex();
        // J (0x4224): v65 == -1 commits; the commit ends the lane's walk.
        if (shadow_rays_body_at(c, p, s0, kind, bound) == 4294967295u)
        {
            q.CommitNonOpaqueTriangleHit();
            q.Abort();
        }
    }
    if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        h.hit = true;
        h.t = q.CommittedRayT();
        float2 b = q.CommittedTriangleBarycentrics();
        h.i = b.x;
        h.j = b.y;
        h.contribution = q.CommittedInstanceContributionToHitGroupIndex();
        h.geometry = q.CommittedGeometryIndex();
        h.primitive = q.CommittedPrimitiveIndex();
        h.kind = q.CommittedTriangleFrontFace() ? 254u : 255u;
    }
    return h;
}

// A walk entered with hit kind 0 (the four programs above).
ShadowRaysHit shadow_rays_trace(RaytracingAccelerationStructure scene, float3 origin, float tmin, float3 direction,
                                float tmax, ShadowRaysPass p, SamplerState s0)
{
    return shadow_rays_trace_at(scene, origin, tmin, direction, tmax, p, s0, 0u, 0.0f);
}
