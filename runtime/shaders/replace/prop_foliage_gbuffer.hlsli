// Shared SM 6.6 promoted implementation for prop foliage deferred G-buffer:
// Adapted from skuza-oss/vodka (GPL-3.0-or-later).
//   - 64ea0f3428db6a24.pixel.hlsl (table 1: camera CBV entry 10, jitter raw SRV entry 6)
//   - 6539386abadf88c7.pixel.hlsl (table 1: camera CBV entry 12, jitter raw SRV entry 7)
//
// Promoted SM 6.6 interface (eliminates t252/t253 descriptor-table and shift buffer indirections):
// - b0, space0: UserData (16 dwords):
//     ud[0].x = host zero, ud[3 + zero].z = matByteOff,
//     ud[3 + zero].w = packed 2-bit raw SRV byte biases (shift 15).
// - b128, space1: material constant buffer (table 2, entry 0)
// - b129, space1: camera constant buffer (table 1, entry 10 / 12)
// - t128, space1: voxel global configuration buffer (table 0, entry 9, 44 B)
// - t129, space1: frame / fade / temporal buffer (table 0, entry 55, 1572 B)
// - t130, space1: dither fade configuration buffer (table 0, entry 50, 624 B)
// - t131, space1: per-object dither invert buffer (table 1, entry 1, 36 B)
// - t132, space1: prop instance index buffer (table 1, entry 3, 24 B)
// - t0, space2:   material texture table & voxel bitfield pool (table 0, entry 86, raw)
// - t1, space2:   voxel volume descriptor table (table 0, entry 71, raw)
// - t2, space2:   per-object voxel volume list (table 0, entry 25, raw)
// - t3, space2:   object metadata table (table 0, entry 89, raw)
// - t4, space2:   camera jitter delta buffer (table 1, entry 6 / 7, raw)
// - No static samplers (uses SamplerDescriptorHeap[82, 75, 67]).
// - ISG1 matches paired mesh shaders (89a62261 / adc5c689) registers 0..9 identically.
// - OSG1: SV_Target0 (xyzw), SV_Target1 (xyzw), SV_Target2 (xy).

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[4];
};

cbuffer cbMatConstants : register(b128, space1)
{
    uint4 cbC[11];
};

cbuffer cbCamConstants : register(b129, space1)
{
    uint4 camCb[13];
};

ByteAddressBuffer voxCfgBuf    : register(t128, space1);
ByteAddressBuffer frmBuf       : register(t129, space1);
ByteAddressBuffer ditherCfgBuf : register(t130, space1);
ByteAddressBuffer ditherInvBuf : register(t131, space1);
ByteAddressBuffer propBuf      : register(t132, space1);

ByteAddressBuffer matBuf     : register(t0, space2);
ByteAddressBuffer voxDescBuf : register(t1, space2);
ByteAddressBuffer objVoxBuf  : register(t2, space2);
ByteAddressBuffer objTblBuf  : register(t3, space2);
ByteAddressBuffer jitterBuf  : register(t4, space2);

static const uint RAW_MAX_OFFSET = 2147483584u;

// Two bits per 4-byte bias: root t128.. grow up from bit 0, table t0.. grow down from bit 30.
uint raw_bias(uint shifts, uint field)
{
    return ((shifts >> (field * 2u)) & 3u) << 2u;
}

uint raw_off(uint base_off, uint off)
{
    uint sum = base_off + off;
    return min((sum < base_off) ? off : sum, RAW_MAX_OFFSET);
}

uint title_slot(uint idx)
{
    return min(idx & 0x07ffffffu, TITLE_LIMIT);
}

float3 safe_normalize(float3 v)
{
    float l2 = dot(v, v);
    return (l2 > 0.0f) ? (v * rsqrt(l2)) : float3(0.0f, 0.0f, 0.0f);
}

float rdn_frac(float x)
{
    float r = frac(x);
    return (r >= 1.0f) ? asfloat(0x3f7fffffu) : r;
}

struct PSInput
{
    noperspective float4 svPos        : SV_Position;   // reg 0: xyzw
    linear float4        tc0          : TEXCOORD0;     // reg 1: xyzw
    linear float3        tc1          : TEXCOORD1;     // reg 2: xyz
    linear float         color3       : COLOR3;        // reg 2: w
    linear float3        tc11         : TEXCOORD11;    // reg 3: xyz
    linear float3        tc2          : TEXCOORD2;     // reg 4: xyz
    linear float3        tc3          : TEXCOORD3;     // reg 5: xyz
    linear float3        tc4          : TEXCOORD4;     // reg 6: xyz
    nointerpolation uint tc5          : TEXCOORD5;     // reg 7: x
    nointerpolation uint isFrontFace  : SV_IsFrontFace;// reg 7: y
    linear float4        color1       : COLOR1;        // reg 8: xyzw
    linear float4        tc6          : TEXCOORD6;     // reg 9: xyzw
};

struct PSOutput
{
    float4 rt0 : SV_Target0;
    float4 rt1 : SV_Target1;
    float2 rt2 : SV_Target2;
};

PSOutput main(PSInput inp)
{
    // Index root constants through the host zero dword for multi-vendor mesh+pixel compatibility.
    const uint4 ud3       = ud[3u + ud[0].x];
    const uint matByteOff = ud3.z;
    const uint shifts     = ud3.w;

    const float2 uv = inp.tc0.xy;
    const float faceSign = (inp.isFrontFace != 0u) ? 1.0f : -1.0f;

    // Bindless texture indices from matBuf (t0, space2), also used as voxel bitfield buffer.
    const uint matBase = raw_bias(shifts, 15u);
    uint3 texIndices = matBuf.Load3(raw_off(matBase, matByteOff));
    const uint albedoSlot = title_slot(texIndices.x);
    const uint specSlot   = title_slot(texIndices.y);
    const uint normSlot   = title_slot(texIndices.z);

    // Sample albedo texture (SamplerDescriptorHeap[82]) before Kill #1.
    Texture2D<float4> albedoTex = ResourceDescriptorHeap[albedoSlot];
    SamplerState sampAlbedo = SamplerDescriptorHeap[82];
    float4 albedo = albedoTex.Sample(sampAlbedo, uv);

    // Material CBV (b128, space1) 0x98..0xa4: (fadeEnable, baseCutoff, grazingExp, maxCutoff).
    const uint2 cb9_zw    = cbC[9].zw;
    const uint2 cb10_xy   = cbC[10].xy;
    const uint  fadeEnable = cb9_zw.x;
    const float baseCutoff = asfloat(cb9_zw.y);
    const float grazingExp = asfloat(cb10_xy.x);
    const float maxCutoff  = asfloat(cb10_xy.y);

    [branch]
    if (grazingExp != 0.0f)
    {
        float3 dpdx = ddx_coarse(inp.tc11);
        float3 dpdy = ddy_coarse(inp.tc11);
        float3 faceN = safe_normalize(cross(dpdx, dpdy));
        float3 viewN = safe_normalize(inp.tc11);
        float ndotv = abs(dot(viewN, faceN));
        float thresh = min(maxCutoff, baseCutoff + (1.0f - exp2(grazingExp * log2(ndotv))));
        if (thresh > saturate(albedo.a))
        {
            discard;
        }
    }
    else if (baseCutoff != 0.0f)
    {
        float thresh = min(maxCutoff, baseCutoff);
        if (thresh > saturate(albedo.a))
        {
            discard;
        }
    }

    // Per-object metadata lookup & voxel occlusion: skipped by helper/killed lanes
    // (does not feed any derivative; helper lanes never export).
    float voxOcc = 1.0f;
    uint objFlags = 2u;
    [branch]
    if (!IsHelperLane())
    {
        const uint voxCfgBase = raw_bias(shifts, 0u);
        uint voxGlobalFlags = voxCfgBuf.Load(voxCfgBase + 40u);
        const bool voxEnabled = ((voxGlobalFlags & 1u) == 1u);

        [branch]
        if (voxEnabled || (fadeEnable != 0u))
        {
            const uint propBase = raw_bias(shifts, 4u);
            uint propIdx = propBuf.Load(propBase + 20u);

            const uint objTblBase = raw_bias(shifts, 12u);
            uint objPacked = objTblBuf.Load(raw_off(objTblBase, propIdx * 48u + 36u));
            const uint objOff = (objPacked & 0xffffu) * 76u;

            const uint objVoxBase = raw_bias(shifts, 13u);
            objFlags = objVoxBuf.Load(raw_off(objVoxBase, objOff + 72u));

            [branch]
            if (voxEnabled && (objFlags & 16u) == 0u)
            {
                float3 camOrigin = asfloat(camCb[12].xyz);
                float3 relPos = inp.tc4 - camOrigin;

                uint volCount = min(objVoxBuf.Load(raw_off(objVoxBase, objOff)), 128u);
                [branch]
                if (volCount > 0u)
                {
                    const uint voxDescBase = raw_bias(shifts, 14u);
                    float maxDist = max(asfloat(voxCfgBuf.Load(voxCfgBase + 32u)), 0.0f);

                    bool foundVol = false;
                    uint foundBfOff = 0xffffffffu;
                    uint3 foundDims = uint3(0u, 0u, 0u);
                    float3 foundGridPos = float3(0.0f, 0.0f, 0.0f);
                    float foundSdf = 1.0f;

                    for (uint vi = 0u; vi < volCount; ++vi)
                    {
                        uint volIdx = objVoxBuf.Load(raw_off(objVoxBase, objOff + 4u + (vi << 2u)));
                        uint volOff = volIdx * 84u;

                        uint bfByteOff = voxDescBuf.Load(raw_off(voxDescBase, volOff));
                        float4 r0 = asfloat(voxDescBuf.Load4(raw_off(voxDescBase, volOff + 4u)));
                        float4 r1 = asfloat(voxDescBuf.Load4(raw_off(voxDescBase, volOff + 20u)));
                        float4 r2 = asfloat(voxDescBuf.Load4(raw_off(voxDescBase, volOff + 36u)));
                        uint4 dMin = voxDescBuf.Load4(raw_off(voxDescBase, volOff + 52u));
                        float3 bMax = asfloat(voxDescBuf.Load3(raw_off(voxDescBase, volOff + 68u)));

                        uint dimsPacked = dMin.x;
                        float3 bMin = asfloat(dMin.yzw);
                        uint3 dims = uint3(dimsPacked & 1023u, (dimsPacked >> 10u) & 1023u, (dimsPacked >> 20u) & 1023u);
                        float3 fDims = float3(dims);
                        float3 voxelSize = (bMax - bMin) * rcp(fDims);

                        float3 d = relPos - float3(r0.w, r1.w, r2.w);
                        float3 local = d.x * r0.xyz + d.y * r1.xyz + d.z * r2.xyz;
                        float3 gridPos = (local - bMin) * rcp(voxelSize);

                        float sdf;
                        if (all(gridPos >= 0.0f) && all(gridPos < fDims))
                        {
                            float3 edgeDist = min(fDims - gridPos, gridPos) * voxelSize;
                            sdf = -min(edgeDist.x, min(edgeDist.y, edgeDist.z));
                        }
                        else
                        {
                            float3 delta = (gridPos - clamp(gridPos, 0.0f, fDims)) * voxelSize;
                            sdf = length(delta);
                        }

                        if (bfByteOff != 0xffffffffu && sdf <= maxDist)
                        {
                            foundVol = true;
                            foundBfOff = bfByteOff;
                            foundDims = dims;
                            foundGridPos = gridPos;
                            foundSdf = sdf;
                            break;
                        }
                    }

                    [branch]
                    if (foundVol && foundSdf <= 0.0f)
                    {
                        float falloffExp = asfloat(voxCfgBuf.Load(voxCfgBase + 12u));
                        int3 baseCell = int3(floor(foundGridPos));
                        float3 fracOff = 0.5f - foundGridPos;
                        const float NEG_TWO_THIRDS = asfloat(0xbf2aaaabu);
                        const bool posFalloff = (falloffExp > 0.0f);

                        // Pass 1: Populate 27-bit occupancy mask per (oz, oy) 3-bit X-row with a 1-dword
                        // (cachedWordOff, cachedBits) cache (cuts 27 matBuf loads down to <= 9-11).
                        uint occMask27 = 0u;
                        int cxMin = max(baseCell.x - 1, 0);
                        int cxMax = min(int(foundDims.x) - 1, baseCell.x + 1);
                        if (cxMin <= cxMax)
                        {
                            uint cxSpan     = uint(cxMax - cxMin);
                            uint validMask3 = (1u << (cxSpan + 1u)) - 1u;
                            uint oxStart    = uint(cxMin - (baseCell.x - 1));
                            uint cachedWordOff = 0xffffffffu;
                            uint cachedBits    = 0u;

                            [loop]
                            for (int oz = -1; oz <= 1; ++oz)
                            {
                                int cz = baseCell.z + oz;
                                if (uint(cz) >= foundDims.z) continue;
                                float dz   = fracOff.z + float(cz);
                                uint zBase = uint(cz) * foundDims.y;
                                uint zRow  = uint(oz + 1) * 9u;

                                for (int oy = -1; oy <= 1; ++oy)
                                {
                                    int cy = baseCell.y + oy;
                                    if (uint(cy) >= foundDims.y) continue;
                                    if (posFalloff)
                                    {
                                        float dy = fracOff.y + float(cy);
                                        if (mad(dz, dz, dy * dy) >= 2.25f) continue;
                                    }

                                    uint bitLo  = (zBase + uint(cy)) * foundDims.x + uint(cxMin);
                                    uint wordLo = (bitLo >> 5u) << 2u;
                                    if (wordLo != cachedWordOff)
                                    {
                                        cachedWordOff = wordLo;
                                        cachedBits = matBuf.Load(raw_off(matBase, foundBfOff + wordLo));
                                    }
                                    uint shLo = bitLo & 31u;
                                    uint row3 = cachedBits >> shLo;
                                    if ((shLo + cxSpan) >= 32u)
                                    {
                                        cachedWordOff = wordLo + 4u;
                                        cachedBits = matBuf.Load(raw_off(matBase, foundBfOff + cachedWordOff));
                                        row3 |= (cachedBits << (32u - shLo));
                                    }
                                    occMask27 |= (((row3 & validMask3) << oxStart) << (zRow + uint(oy + 1) * 3u));
                                }
                            }
                        }

                        // Pass 2: Accumulate weights in exact original (ox, oy, oz) IEEE-754 float order.
                        float occSum = 0.0f;
                        float wSum = 0.0f;

                        [branch]
                        if (posFalloff)
                        {
                            for (int ox = -1; ox <= 1; ++ox)
                            {
                                int cx = baseCell.x + ox;
                                float dx = fracOff.x + float(cx);
                                float dx2 = dx * dx;
                                uint xBit = uint(ox + 1);

                                for (int oy = -1; oy <= 1; ++oy)
                                {
                                    int cy = baseCell.y + oy;
                                    float dy = fracOff.y + float(cy);
                                    float dxy2 = mad(dy, dy, dx2);
                                    if (dxy2 >= 2.25f) continue;
                                    uint xyBit = xBit + uint(oy + 1) * 3u;

                                    for (int oz = -1; oz <= 1; ++oz)
                                    {
                                        int cz = baseCell.z + oz;
                                        float dz = fracOff.z + float(cz);
                                        float d2 = mad(dz, dz, dxy2);
                                        if (d2 >= 2.25f) continue;

                                        float t = saturate((sqrt(d2) - 1.5f) * NEG_TWO_THIRDS);
                                        float w;
                                        [branch]
                                        if (falloffExp == 1.0f)
                                        {
                                            w = t;
                                        }
                                        else if (falloffExp == 2.0f)
                                        {
                                            w = t * t;
                                        }
                                        else
                                        {
                                            w = exp2(falloffExp * log2(t));
                                        }

                                        if ((occMask27 & (1u << (xyBit + uint(oz + 1) * 9u))) != 0u)
                                        {
                                            occSum += w;
                                        }
                                        wSum += w;
                                    }
                                }
                            }
                        }
                        else
                        {
                            for (int ox = -1; ox <= 1; ++ox)
                            {
                                int cx = baseCell.x + ox;
                                float dx = fracOff.x + float(cx);
                                float dx2 = dx * dx;
                                uint xBit = uint(ox + 1);

                                for (int oy = -1; oy <= 1; ++oy)
                                {
                                    int cy = baseCell.y + oy;
                                    float dy = fracOff.y + float(cy);
                                    float dxy2 = mad(dy, dy, dx2);
                                    uint xyBit = xBit + uint(oy + 1) * 3u;

                                    for (int oz = -1; oz <= 1; ++oz)
                                    {
                                        int cz = baseCell.z + oz;
                                        float w = 1.0f;
                                        if (falloffExp != 0.0f)
                                        {
                                            float dz = fracOff.z + float(cz);
                                            float t = saturate((sqrt(mad(dz, dz, dxy2)) - 1.5f) * NEG_TWO_THIRDS);
                                            w = exp2(falloffExp * log2(t));
                                        }

                                        if ((occMask27 & (1u << (xyBit + uint(oz + 1) * 9u))) != 0u)
                                        {
                                            occSum += w;
                                        }
                                        wSum += w;
                                    }
                                }
                            }
                        }

                        voxOcc = mad(-occSum, rcp(wSum), 1.0f);
                    }
                }
            }
        }
    }

    // Sample normal & spec/rough/tint maps (implicit derivatives valid for whole 2x2 quad).
    Texture2D<float4> normTex = ResourceDescriptorHeap[normSlot];
    Texture2D<float4> specTex = ResourceDescriptorHeap[specSlot];
    SamplerState sampNorm = SamplerDescriptorHeap[75];
    SamplerState sampSpec = SamplerDescriptorHeap[67];

    float2 normRG = normTex.Sample(sampNorm, uv).xy;
    float4 specSample = specTex.Sample(sampSpec, uv);

    // Material constants from root CBV b128.
    float2 c20 = asfloat(cbC[2].xy);  // 0x20: tintStrength, lumaScale
    float3 c84 = asfloat(cbC[8].yzw); // 0x84: normalScale, grazingRoughScale, alphaScale

    // Tangent-space normal -> world-space normal.
    float2 nTS_xy = mad(normRG, 2.0f, -1.0f);
    float nTS_z = sqrt(max(asfloat(0x38d1b717u), mad(-nTS_xy.x, nTS_xy.x, mad(-nTS_xy.y, nTS_xy.y, 1.0f))));
    if (c84.x != 1.0f)
    {
        nTS_xy *= c84.x;
    }

    float3 vtxN = inp.tc1 * faceSign;
    float3 N_ws = safe_normalize(inp.tc2 * nTS_xy.x + inp.tc3 * nTS_xy.y + vtxN * nTS_z);

    // Specular anti-aliasing from coarse normal derivatives + grazing roughness boost.
    float3 dNdx = ddx_coarse(N_ws);
    float3 dNdy = ddy_coarse(N_ws);
    float normVar = dot(dNdy, dNdy) + dot(dNdx, dNdx);

    const uint frmBase = raw_bias(shifts, 1u);
    float roughMipBias = asfloat(frmBuf.Load(frmBase + 1568u)); // 0x620

    const float INV_TWO_PI = asfloat(0x3e22f983u);
    float specAA = sqrt(min(asfloat(0x3e3851ecu), (INV_TWO_PI * normVar) * (roughMipBias + 1.0f)));

    float3 viewDir = safe_normalize(inp.tc4);
    float fres1 = saturate(1.0f + dot(N_ws, viewDir));
    float fres2 = fres1 * fres1;
    float fres4 = fres2 * fres2;
    float fres10 = (fres4 * fres4) * fres2;
    float baseRough = mad(fres10, mad(c84.y + 1.0f, specSample.g, -specSample.g), specSample.g);
    float roughness = saturate(baseRough + specAA);

    // Albedo vertex tinting.
    float luma = mad(asfloat(0x3d93a92au), albedo.b, mad(asfloat(0x3e59999au), albedo.r, asfloat(0x3f372474u) * albedo.g));
    float tintLuma = c20.y * luma;
    float tintMask = c20.x * (specSample.a * inp.color1.w);
    float3 tintedAlbedo = mad(mad(tintLuma, inp.color1.rgb, -albedo.rgb), tintMask, albedo.rgb);

    // Motion vectors & distance fade.
    const uint jitterBase = raw_bias(shifts, 11u);
    float2 jitterDelta = asfloat(jitterBuf.Load2(jitterBase + 68u)); // 0x44, 0x48

    float invPrevW = rcp(inp.tc6.w);
    float2 mv = mad(jitterDelta, 0.5f, mad(inp.tc6.xy, invPrevW, -inp.svPos.xy));

    int uvInt = int(10.0f * uv.y);
    float opacity = voxOcc * inp.color3;

    uint3 frm1512 = frmBuf.Load3(frmBase + 1512u); // 0x5e8..0x5f0: fadeRange.xy, frameIdx
    [branch]
    if ((objFlags & 2u) == 0u && fadeEnable != 0u)
    {
        float2 fadeRange = asfloat(frm1512.xy);
        float fadeT = saturate(fadeRange.y * (inp.svPos.w - fadeRange.x));
        float fadeT3 = (fadeT * fadeT) * fadeT;
        opacity *= fadeT;
        mv *= fadeT3;
        uvInt = int(fadeT3 * float(uvInt));
    }

    // Interleaved Gradient Noise dither test (Kill #2).
    uint frameIdx = frm1512.z; // 0x5f0
    uint seed = (((uint(uvInt) << 4u) | 9u) + frameIdx) & 63u;
    float2 ignPos = mad(asfloat(0x40b2d2d8u), float(seed), inp.svPos.xy);
    float ign = rdn_frac(mad(asfloat(0x3d897143u), ignPos.x, asfloat(0x3bbf4590u) * ignPos.y));
    ign = rdn_frac(asfloat(0x4253ee82u) * ign);

    const uint ditherCfgBase = raw_bias(shifts, 2u);
    uint4 ditherCfg   = ditherCfgBuf.Load4(ditherCfgBase + 608u); // 0x260..0x26c
    float ditherFadeW = asfloat(ditherCfg.x);
    float alphaMul    = asfloat(ditherCfg.w);

    const uint ditherInvBase = raw_bias(shifts, 3u);
    uint ditherInv = ditherInvBuf.Load(ditherInvBase + 32u);

    float invOp = 1.0f - opacity;
    float fadeFactor = (ditherInv != 0u) ? (ditherFadeW * invOp) : mad(-ditherFadeW, invOp, 1.0f);
    float alphaVal = saturate((c84.z * albedo.a) * alphaMul);
    if (ign > alphaVal * fadeFactor)
    {
        discard;
    }

    // Octahedral normal encoding.
    float invL1 = rcp(abs(N_ws.y) + abs(N_ws.x) + abs(N_ws.z));
    float nx = N_ws.x * invL1;
    float ny = N_ws.y * invL1;
    float negNz = saturate(N_ws.z * (-invL1));
    float encX = mad(mad(N_ws.x, invL1, (nx >= 0.0f) ? negNz : -negNz), 0.5f, 0.5f);
    float encY = mad(mad(N_ws.y, invL1, (ny >= 0.0f) ? negNz : -negNz), 0.5f, 0.5f);

    float invSpecR = 1.0f - specSample.r;

    PSOutput outp;
    outp.rt0 = float4(tintedAlbedo, 1.0f - roughness);
    outp.rt1 = float4(encX, encY, invSpecR, invSpecR);
    outp.rt2 = mv;
    return outp;
}
