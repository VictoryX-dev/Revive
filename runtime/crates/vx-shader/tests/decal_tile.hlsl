// Synthetic 8x8 tiles for the hardware equivalence test. The shader under
// test is prepended verbatim. Compare every lane, including the second wave.
uint mix_bits(uint v)
{
    v ^= v >> 16;
    v *= 0x7feb352du;
    v ^= v >> 15;
    v *= 0x846ca68bu;
    return v ^ (v >> 16);
}

#ifdef WIDTH
[WaveSize(WIDTH)]
#endif
[numthreads(64, 1, 1)]
void main(uint t : SV_GroupIndex, uint3 group : SV_GroupID)
{
    uint tile = group.x;
    uint i = tile * 64u + t;
    uint a = mix_bits(i), b = mix_bits(a), c = mix_bits(b);
    float3 pos = float3(int3(a, b, c)) * 0.00001f;
    bool inside = (t & 7u) <= (tile & 7u) && (t >> 3u) <= ((tile >> 3u) & 7u);
    bool valid = inside && (a & 3u) != 0u;
    if (tile < 64u) {
        inside = true;
        valid = t == tile;
    } else if (tile < 128u) {
        valid = false;
    } else if (tile < 192u) {
        valid = inside;
    } else if (tile < 256u) {
        inside = valid = true;
        // Large cancellation and nonfinite inputs exercise reduction order.
        if (t == (tile & 63u)) pos = float3(asfloat(0x7fc00000u), asfloat(0x7f800000u), -0.0f);
    } else if ((tile & 3u) == 0u) {
        pos.x = (t & 1u) != 0u ? 1e28f : -1e28f;
    }
    bool live = valid && ((tile < 192u) || (b & 3u) != 0u);
    lane_flags[t] = (live ? 8u : 0u) | (inside ? 1u : 0u) | (c & 6u);
    GroupMemoryBarrierWithGroupSync();

    uint first, first_live;
    float3 mean;
    float radius;
    bool all_in;
#ifdef REFERENCE
    // Original per-thread scans and ordered sum. Keep this independent
    // of the optimized reduction, including the grouping of additions.
    decal_positions[t] = valid ? uint4(asuint(pos), 1u) : 0u;
    GroupMemoryBarrierWithGroupSync();
    uint count = 0u;
    first = first_live = 64u;
    all_in = true;
    [loop] for (uint j = 0u; j < 64u; j++) {
        if (decal_positions[j].w != 0u) {
            count++;
            if (first == 64u) first = j;
        }
        uint f = lane_flags[j];
        if ((f & 8u) != 0u && first_live == 64u) first_live = j;
        if ((f & 9u) == 1u) all_in = false;
    }
    mean = 0.0f;
    radius = 0.0f;
    if (count != 0u) {
        float3 s[8];
        [unroll] for (uint g = 0u; g < 8u; g++) {
            float3 x[8];
            [unroll] for (uint j = 0u; j < 8u; j++)
                x[j] = asfloat(decal_positions[8u * g + j].xyz);
            s[g] = ((x[0] + x[1]) + (x[2] + x[3])) + ((x[4] + x[5]) + (x[6] + x[7]));
        }
        mean = (((s[0] + s[1]) + (s[2] + s[3])) + ((s[4] + s[5]) + (s[6] + s[7]))) * (1.0f / float(count));
        float far2 = asfloat(0xff800000u);
        [loop] for (uint k = 0u; k < 64u; k++) {
            uint4 r = decal_positions[k];
            if (r.w != 0u) {
                float3 d = asfloat(r.xyz) - mean;
                far2 = max(far2, mad(d.z, d.z, mad(d.x, d.x, d.y * d.y)));
            }
        }
        radius = sqrt(far2);
    }
#else
    decal_bounds(t, pos, valid, mean, radius, first);
    decal_live_lanes(8u, 1u, first_live, all_in);
#endif
    RWByteAddressBuffer result = ResourceDescriptorHeap[0];
    result.Store4(i * 32u, asuint(float4(mean, radius)));
    result.Store4(i * 32u + 16u, uint4(first, first_live, all_in ? 1u : 0u, i + 1u));
}
