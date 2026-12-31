// Projected decals use 8x8 tiles on hosts with different wave sizes.
// Call both helpers with all 64 threads participating. A wave covers the
// entire tile by indexing shared memory with active ranks, not lane IDs.
groupshared uint4 decal_positions[64];
groupshared uint4 decal_rows[8];

// Preserve the console's pairwise tree. A WaveActiveSum of positions
// would allow a different grouping and move decal boundaries.
float3 decal_sum8(float3 x[8])
{
    return ((x[0] + x[1]) + (x[2] + x[3])) + ((x[4] + x[5]) + (x[6] + x[7]));
}

// Publish the mean, radius and first valid index to every thread.
// The caller writes the per-lane material data before the first barrier.
void decal_bounds(uint t, float3 pos, bool valid, out float3 mean, out float radius, out uint first)
{
    decal_positions[t] = valid ? uint4(asuint(pos), 1u) : uint4(0u, 0u, 0u, 0u);
    GroupMemoryBarrierWithGroupSync();

    // Reduce each row once. Keep the eight validity bits next to its sum.
    if (t < 8u) {
        float3 x[8];
        uint bits = 0u;
        [unroll] for (uint k = 0u; k < 8u; k++) {
            uint4 r = decal_positions[8u * t + k];
            x[k] = asfloat(r.xyz);
            bits |= r.w << k;
        }
        decal_rows[t] = uint4(asuint(decal_sum8(x)), bits);
    }
    GroupMemoryBarrierWithGroupSync();

    float3 rows[8];
    uint2 mask = 0u;
    [unroll] for (uint g = 0u; g < 8u; g++) {
        uint4 row = decal_rows[g];
        rows[g] = asfloat(row.xyz);
        mask[g >> 2u] |= row.w << ((g & 3u) * 8u);
    }
    uint count = countbits(mask.x) + countbits(mask.y);
    first = mask.x != 0u ? firstbitlow(mask.x) : (mask.y != 0u ? 32u + firstbitlow(mask.y) : 64u);
    mean = decal_sum8(rows) * (1.0f / float(max(count, 1u)));

    // Each wave visits every position once. Compare before the wave max
    // to ignore NaNs as max(-Inf, d2) does. Inactive pixels never win.
    float far2 = asfloat(0xff800000u);
    uint stride = WaveActiveCountBits(true);
    [loop] for (uint j = WavePrefixCountBits(true); j < 64u; j += stride) {
        uint4 r = decal_positions[j];
        if (r.w != 0u) {
            float3 d = asfloat(r.xyz) - mean;
            float d2 = mad(d.z, d.z, mad(d.x, d.x, d.y * d.y));
            if (d2 > far2) far2 = d2;
        }
    }
    float largest = WaveActiveMax(far2);
    radius = count != 0u ? sqrt(largest) : 0.0f;
}

groupshared uint lane_flags[64];

// The resolve shader publishes the flags at barrier A. The first live
// pixel supplies the material. Pixels outside the target do not count.
void decal_live_lanes(uint live_bit, uint inside_bit, out uint first, out bool all_in)
{
    first = 64u;
    bool gap = false;
    uint stride = WaveActiveCountBits(true);
    [loop] for (uint j = WavePrefixCountBits(true); j < 64u; j += stride) {
        uint f = lane_flags[j];
        if ((f & live_bit) != 0u) first = min(first, j);
        if ((f & (inside_bit | live_bit)) == inside_bit) gap = true;
    }
    first = WaveActiveMin(first);
    all_in = !WaveActiveAnyTrue(gap);
}
