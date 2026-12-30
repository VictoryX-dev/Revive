// 8cb27ccf2d50c606, compute: screen probes, 8x8 octahedral probe radiance filter / integrate (one group per probe).
//
// Written by hand from the translation's DXIL (`revive-runtime translate --list`, REVIVE_EMIT_DUMP,
// promotion and direct constants off), operation for operation. Exact against it under `-Gis`:
// - every v_mul_legacy_f32 is mul_legacy(); the translation's one-sided guards (a select on one factor only,
//   where the other is a literal, a sign or an rsqrt) are mz(a, b) with the same operand tested;
// - signed-zero v_max / v_min are max_sz() / min_sz() / max0(), v_med3 is med3() with its NaN rule;
// - the console's exact 1/x (v_rcp + the integer fix-up the translation writes out) is rcp_fixed();
// - mad() where the translation has FMad, rcp() where it has `fdiv arcp 1.0`, plain * where it has fmul.
// What changes, none of it in a result:
// - The 6 v_readfirstlane round trips go: their values are the group's (the probe record at the group's
//   index, constants, a texel at fixed coordinates) or, after the last barrier, thread 0's alone.
// - No [WaveSize]: nothing reads a lane but its own (the console wave is the group; the barriers and the
//   LDS atomics are the group's), so the same code runs on 32- and 64-lane hosts.
// - The two 32-bit divisions by the probe-grid depth (LLVM's exact v_rcp_iflag + mul_hi expansion, written
//   out by the translation with 64-bit multiplies) are `/`: equal for every non-zero divisor; a zero divisor
//   is undefined in the translation too (fptoui of +inf).
// - The 3x3 neighbourhood walk (unrolled by two, with a 4095-pass watchdog it can never reach in 3 passes) is
//   a 3x3 loop in the same order; the watchdogs of the 5x5 probe walk (5 passes at most) go; its entry test
//   (radius < -radius, the radius 1 or 2) is always false. The layer loops keep their 4096-pass watchdogs.
// - Accumulators the translation carries twice with the same updates (four of the 5x5 walk's) are one each.
// - Reloads of a dword already read (table 0 entry 23 byte 0, the 1x1 texel of table 0 entry 80) are not made
//   again; octahedral max/min of two |x| drop the signed-zero guard (both operands non-negative).
// - LDS: the two dwords the program uses (512 B declared by the console, 8 B here).
//
// Interface (the translation's, README "Bindings"):
// - b0 space0: ud[1].y table 1, ud[1].z first group of this dispatch, ud[1].w packed raw SRV shifts.
// - b128 and t128..131 space1: root CBV and raw SRVs. s0 space0 is the immediate sampler.
// - t0..11 and u0..2 space2: table SRVs and UAVs. Only the two output textures use t252 space1.
// - Table 1 entries 13 / 14 are taken as a view's slot alone (RWTexture2D), entries 10, 11, 12 are the
//   probe-state RWBuffers; nothing else is written.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

cbuffer Constants_cC : register(b128, space1) { uint4 cC[34]; };

ByteAddressBuffer cR : register(t128, space1);
ByteAddressBuffer cW : register(t129, space1);
ByteAddressBuffer cQ : register(t130, space1);
ByteAddressBuffer cA38 : register(t131, space1);

ByteAddressBuffer probes : register(t0, space2);
ByteAddressBuffer rawB4 : register(t1, space2);
Texture2D<float4> texB8 : register(t2, space2);
Texture2D<float4> texB6 : register(t3, space2);
Buffer<float4> bufB0 : register(t4, space2);
Buffer<float4> bufB1 : register(t5, space2);
Buffer<float4> bufB2 : register(t6, space2);
Buffer<float4> bufB5 : register(t7, space2);
Texture2D<float4> texB7 : register(t8, space2);
Texture2D<float4> texB9 : register(t9, space2);
Texture2D<float4> texA80 : register(t10, space2);
Texture2D<float4> texA65 : register(t11, space2);
RWBuffer<float4> stateB10 : register(u0, space2);
RWBuffer<float4> stateB11 : register(u1, space2);
RWBuffer<float4> stateB12 : register(u2, space2);

// Two bits per 4-byte bias. Root t128 grows up from bit 0, table t0 down from bit 30.
uint srv_bias(uint bit) { return ((ud[1].w >> bit) & 3u) << 2u; }

ByteAddressBuffer t_tables : register(t252, space1);
SamplerState s0 : register(s0, space0);

groupshared uint lds[2];

static const uint RAW_MAX_OFFSET = 2147483584u;
static const uint TYPED_MAX = 134217727u;

static const float K_2_255   = asfloat(0x3c008081u);
static const float K_1_255   = asfloat(0x3b808081u);
static const float K_1EM5    = asfloat(0x3727c5acu);
static const float K_PI_4    = asfloat(0x3f490fdbu);
static const float K_1_2PI   = asfloat(0x3e22f983u);
static const float K_2PI     = asfloat(0x40c90fdbu);
static const float K_U32MAX  = asfloat(0x4f7ffffeu);
static const float K_TINY    = asfloat(0x1f800000u); // 2^-64
static const float K_LUM_R   = asfloat(0x3e59999au);
static const float K_LUM_G   = asfloat(0x3f372474u);
static const float K_LUM_B   = asfloat(0x3d93a92au);
static const float K_A1      = asfloat(0xbccdf082u);
static const float K_A2      = asfloat(0x3d2ba368u);
static const float K_A3      = asfloat(0x3db4962eu);
static const float K_A4      = asfloat(0xbe7d450eu);
static const float K_A5      = asfloat(0x3bc9c25au);
static const float K_A6      = asfloat(0x3f22dfbeu);
static const float K_A7      = asfloat(0x3f7fffbcu);
static const float K_A8      = asfloat(0x36887c4bu);
static const float K_COS_OFS = asfloat(0xbf733333u); // -0.95
static const float K_20      = asfloat(0x419ffffeu);
static const float K_0_01    = asfloat(0x3c23d70au);
static const float K_2EM16   = asfloat(0x37800000u);
static const float K_1_2047  = asfloat(0x3a001002u);
static const float K_M0_1    = asfloat(0xbdcccccdu);
static const float K_10_9    = asfloat(0x3f8e38e4u);
static const float K_0_15    = asfloat(0x3e19999au);
static const float K_2EM23   = asfloat(0x34000000u);

// ---- console arithmetic -------------------------------------------------------------------------------

float mul_legacy(float a, float b) { return (a == 0.0f || b == 0.0f) ? 0.0f : a * b; }
// The translation's guard on one factor only.
float mz(float a, float b) { return (a == 0.0f) ? 0.0f : a * b; }

float max_sz(float a, float b)
{
    uint ua = asuint(a), ub = asuint(b);
    return (((ua | ub) & 0x7fffffffu) == 0u) ? asfloat(ua & ub) : max(a, b);
}

float min_sz(float a, float b)
{
    uint ua = asuint(a), ub = asuint(b);
    return (((ua | ub) & 0x7fffffffu) == 0u) ? asfloat(ua | ub) : min(a, b);
}

float max0(float x) { return ((asuint(x) & 0x7fffffffu) == 0u) ? 0.0f : max(0.0f, x); }

bool is_nan_bits(float x) { return (asuint(x) & 0x7fffffffu) > 0x7f800000u; }

float med3(float x, float a, float b)
{
    float lo = min(x, a);
    float hi = max(x, a);
    float m = max(lo, min(hi, b));
    return (is_nan_bits(x) || is_nan_bits(a) || is_nan_bits(b)) ? min(lo, b) : m;
}

float with_sign_of(float mag, bool negative) { return asfloat(asuint(mag) ^ (negative ? 0x80000000u : 0u)); }

// The console's 1 / x as the translation writes it (x > 0).
float rcp_fixed(float x)
{
    uint xb = asuint(x);
    uint rb = asuint(1.0f / x);
    uint mx = (xb & 0x7fffffu) | 0x800000u;
    bool normal = (((xb >> 23u) & 255u) - 1u) <= 250u;
    uint mr = (rb & 0x7fffffu) | 0x800000u;
    uint prod = mx * mr;
    float scale = (asfloat(rb & 0x7fffffffu) * asfloat(xb & 0x7f800000u)) * K_2EM23;
    int fix = int(round(float(int(prod)) * scale));
    uint r1 = rb - uint(fix);
    uint m1 = (r1 & 0x7fffffu) | 0x800000u;
    int e2 = int((mx * m1) << 1u);
    uint r2 = r1 - ((e2 > int(mx)) ? 1u : 0u) + ((e2 < int(0u - mx)) ? 1u : 0u);
    return asfloat(normal ? r2 : rb);
}

// ---- views --------------------------------------------------------------------------------------------

uint list_word(uint table, uint entry) { return t_tables.Load(((table >> 5u) + entry) << 2u); }

uint view_slot(uint table, uint entry) { return min(list_word(table, entry), NULL_SLOT); }

uint raw_off(uint base, uint off) { return min(max(off, base + off), RAW_MAX_OFFSET); }

// Octahedral encode of a unit vector into an 8x8 tile, as the console code does it.
void octa_encode(float ex, float ey, float ez, out float sum, out float diff)
{
    float ax = abs(ex), ay = abs(ey);
    float t = mul_legacy(min(ax, ay), rcp(K_TINY + max(ax, ay)));
    float p = mad(mad(mad(mad(mad(t, K_A1, K_A2), t, K_A3), t, K_A4), t, K_A5), t, K_A6);
    float a = (ax < ay) ? mad(-p, t, K_A7) : mad(p, t, K_A8);
    float s = sqrt(1.0f - abs(ez));
    float u = mad(s, -a, s);
    bool below = 0.0f > ez;
    float cx = below ? mad(-a, s, 1.0f) : u;
    float cy = below ? (1.0f - u) : mul_legacy(a, s);
    float fx = asfloat(asuint(cx) ^ (asuint(ex) & 0x80000000u));
    float fy = asfloat(asuint(cy) ^ (asuint(ey) & 0x80000000u));
    diff = fx - fy;
    sum = fy + fx;
}

// Shared-exponent pack (9-9-9 + 5) of a clamped colour.
uint pack_e5(float x, float y, float z)
{
    float cx = med3(x, 0.0f, 65408.0f);
    float cy = med3(y, 0.0f, 65408.0f);
    float cz = med3(z, 0.0f, 65408.0f);
    float m = max_sz(max_sz(max(K_2EM16, cx), cy), cz);
    uint e = (0x7800000u + asuint(m)) & 0x7f800000u;
    float fe = asfloat(e);
    return (asuint(fe + cz) << 18u) | ((e << 4u) + 0x10000000u) | (asuint(fe + cy) << 9u) | (511u & asuint(fe + cx));
}

[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint tid : SV_GroupIndex)
{
    const uint TB = ud[1].y;
    const uint G = gid.x + ud[1].z;
    const uint lx = tid % 8u;
    const uint ly = (tid / 8u) % 8u;

    // ---- this group's probe ----
    const uint pBase = srv_bias(30u);
    const uint p0 = probes.Load(raw_off(pBase, G * 12u));
    const float depth = asfloat(probes.Load(raw_off(pBase, G * 12u + 4u)));
    const uint p2 = probes.Load(raw_off(pBase, G * 12u + 8u));
    if (depth < 0.0f)
        return;

    const float nA = mad(K_2_255, float((p2 >> 8u) & 255u), -1.0f);
    const float nB = mad(K_2_255, float(p2 & 255u), -1.0f);
    const float nC = mad(K_2_255, float((p2 >> 16u) & 255u), -1.0f);
    const uint px = p0 & 8191u;
    const uint py = (p0 >> 13u) & 8191u;
    const float fpy = 0.5f + float(py);
    const float fpx = 0.5f + float(px);

    const uint qBase = srv_bias(4u);
    const float2 q76 = asfloat(cQ.Load2(raw_off(qBase, 76u)));
    const float3 q16 = asfloat(cQ.Load3(raw_off(qBase, 16u)));
    const float3 q40 = asfloat(cQ.Load3(raw_off(qBase, 40u)));
    const float3 q28 = asfloat(cQ.Load3(raw_off(qBase, 28u)));
    const uint rBase = srv_bias(0u);

    const float rs = rsqrt(mad(nC, nC, mad(nB, nB, nA * nA)));
    const float u136 = mad(0.25f, 0.5f + float(lx), -1.0f);
    const float u137 = mad(0.25f, 0.5f + float(ly), -1.0f);
    const float h156 = (u136 + u137) * 0.5f;
    const float h162 = (u136 - u137) * 0.5f;
    const float n160 = mz(nC, rs);
    const float n166 = mz(nA, rs);
    const float n169 = mz(nB, rs);
    const float v175 = mz(q76.y, fpy);
    const float v179 = mz(q76.x, fpx);
    const float h181 = (1.0f - abs(h156)) - abs(h162);
    const float sgnC = (n160 >= 0.0f) ? 1.0f : -1.0f;
    const float h185 = 1.0f - abs(h181);
    const float v186 = mad(v175, -2.0f, 1.0f);
    const float n191 = mz(n169, sgnC);
    const float r193 = rcp(mad(nC, rs, sgnC));
    const float v194 = mad(v179, 2.0f, -1.0f);
    const float w197 = mad(q16.x, v194, mad(q16.y, v186, q16.z));
    const float w198 = mad(q28.x, v194, mad(q28.y, v186, q28.z));
    const float w199 = mad(q40.x, v194, mad(q40.y, v186, q40.z));
    const float b204 = mul_legacy(n166, r193);
    const float b207 = mul_legacy(n169, r193);
    const float pos212 = mul_legacy(depth, w197);
    const float pos216 = mul_legacy(depth, w198);
    const float b220 = mul_legacy(n169, b204);
    const float b221 = mad(b207, n191, -1.0f);
    const float b223 = mad(b204, n166, -sgnC);
    const float b226 = mz(b220, sgnC);
    const float pos230 = mul_legacy(depth, w199);
    const bool h233 = h185 > 0.0f || h185 < 0.0f;
    const float h238 = mad(abs(h162) - abs(h156), rcp(h185), 1.0f);
    const float phi = h233 ? mz(h238, K_PI_4) : 0.0f;                                  // %242
    const uint tileY = (G >> 5u) & 134217720u;                                         // %245
    const uint tileX = (G << 3u) & 2040u;                                              // %246
    const uint texY = tileY + ly;                                                      // %247
    const uint texX = tileX | lx;                                                      // %248
    const float h250 = mad(-h185, h185, 1.0f);
    const uint pflags = p0 >> 26u;

    const uint4 rdim = cR.Load4(raw_off(rBase, 1796u));
    const uint gridW = rdim.x, gridH = rdim.y, gridD = rdim.z;
    const float2 a65 = texA65.Load(int3(px, py, 0)).xy;
    const float s340 = sqrt(mad(-h185, h185, 2.0f));
    const float d330 = texB6.Load(int3(texX, texY, 0)).x;
    const float a80 = texA80.Load(int3(0, 0, 0)).x;
    const float f343 = mad(phi, K_1_2PI, -trunc(mz(phi, K_1_2PI)));
    const float l349 = mul_legacy(s340, h185);
    const float f353 = (f343 == 0.0f) ? f343 : (f343 - round(f343));
    const float ang = f353 * K_2PI;
    const float cs = (abs(f353) == 0.25f) ? 0.0f : cos(ang);
    const float sn = (abs(f353) == 0.5f) ? 0.0f : sin(ang);
    const float s361 = with_sign_of(abs(h250), 0.0f > h181);
    const float c80y = asfloat(cC[5].y);
    const float c112x = asfloat(cC[7].x);
    const int layers = asint(cC[31].y);                           // %390
    const float c256w = asfloat(cC[16].w);
    const float3 c368 = asfloat(cC[23].xyz);
    const float c382 = with_sign_of(abs(cs), 0.0f > h156);
    const float l387 = mul_legacy(c382, l349);
    const float l404 = with_sign_of(abs(sn), 0.0f > h162);
    const float l408 = mul_legacy(l404, l349);
    const float fW = float(gridW), fH = float(gridH);
    const uint pxD = px / gridD;                                                       // %446
    const float l403 = mul_legacy(l387, n191);
    const float l412 = mul_legacy(l387, b221);
    const float l416 = mul_legacy(b226, l387);
    const float rc441 = rcp(1.0f - c112x);
    const bool lastRow = gridH * gridW <= G;                                           // %447
    const float dirX = mad(n169, s361, mad(l408, b220, l412));                         // %449
    const float dirY = mad(n166, s361, mad(l408, b223, l416));                         // %450
    const float dirZ = mad(n160, s361, mad(n166, l408, l403));                         // %451
    const int bx = int(mad(fW, mul_legacy(q76.x, a65.x + fpx), -0.5f));
    const int by = int(mad(fH, mul_legacy(q76.y, a65.y + fpy), -0.5f));

    // ---- 2x2 bilinear probe gather over the layers ----
    const uint b4Base = srv_bias(28u);
    const float3 c336 = asfloat(cC[21].xyz);
    const float3 c352 = asfloat(cC[22].xyz);
    const float rc521 = ((asuint(rc441) & 0x7fffffffu) == 0x7f800000u) ? asfloat(0x7f800000u) : rc441;

    float E2 = 0.0f, E0 = 0.0f, E1 = 0.0f, Esum = 0.0f;
    float Lz = 0.0f, Ly = 0.0f, Lx = 0.0f;
    float Wsum = 0.0f, Dsum = 0.0f, Csum = 0.0f, Vsum = 0.0f, Nsum = 0.0f;
    [loop]
    for (int i = 0; i < 2; ++i)
    {
        [loop]
        for (int j = 0; j < 2; ++j)
        {
            const int xi = i + bx;
            const int yj = j + by;
            if ((yj | xi) < 0 || gridW <= uint(xi) || gridH <= uint(yj) || !(layers > 0))
                continue;
            const uint baseIdx = gridW * uint(yj) + uint(xi);
            uint k = 0u, wd = 0u;
            [loop]
            for (;;)
            {
                const uint idx = baseIdx + gridW * k * gridH;
                const uint off = idx * 12u;
                const uint q0 = rawB4.Load(raw_off(b4Base, off));
                const float q1 = asfloat(rawB4.Load(raw_off(b4Base, off + 4u)));
                const uint q2 = rawB4.Load(raw_off(b4Base, off + 8u));
                if (q1 < 0.0f)
                    break;
                const uint tIdx = min(idx, TYPED_MAX);
                const float f648 = float(asuint(bufB2.Load(tIdx).x));
                const float mB = mad(K_2_255, float(q2 & 255u), -1.0f);
                const float f585 = 0.5f + float((q0 >> 13u) & 8191u);
                const float mA = mad(K_2_255, float((q2 >> 8u) & 255u), -1.0f);
                const float f591 = 0.5f + float(q0 & 8191u);
                const float d593 = mad(q76.y, -f585, v175);
                const float r594 = rcp(max(K_1EM5, depth));
                const float mC = mad(K_2_255, float((q2 >> 16u) & 255u), -1.0f);
                const float d598 = mad(q76.x, -f591, v179);
                const float q599 = c256w + q1;
                const float d603 = mul_legacy(fH, d593);
                const float d609 = mul_legacy(fW, d598);
                const float t618 = mul_legacy(abs(q1 - depth), r594);
                const float t625 = mul_legacy(abs(q599 - depth), r594);
                const float g631 = mad(0.25f, mad(d609, d609, d603 * d603), 1.0f);
                const float rs2 = rsqrt(mad(mC, mC, mad(mB, mB, mA * mA)));
                const float m635 = mz(mC, rs2);
                const float m638 = mz(mA, rs2);
                const float m647 = mz(mB, rs2);
                const float w659 = saturate(mz(-min_sz(t618, t625), 4.0f) + 1.0f);
                const float sgnM = (0.0f <= m635) ? 1.0f : -1.0f;
                const float dotN = mad(n160, m635, mad(n169, m647, mul_legacy(n166, m638)));
                const float v672 = mz(q76.x, f591);
                const float w677 = mul_legacy(rcp(g631), w659);
                const float r678 = rcp(mad(mC, rs2, sgnM));
                const float v680 = mz(q76.y, f585);
                const float m683 = mz(m647, sgnM);
                const float w687 = max0(dotN);
                const float m691 = mul_legacy(m638, r678);
                const float m694 = mul_legacy(r678, m647);
                const float m698 = mul_legacy(m691, m647);
                const float m699 = mad(m694, m683, -1.0f);
                const float m701 = mad(m691, m638, -sgnM);
                const float m704 = mz(m698, sgnM);

                Wsum = w659 + Wsum;
                Dsum = mad(f648, w659, Dsum);
                if (((q0 >> 26u) & 1u) != 0u && k == 0u)
                {
                    const float w711 = mul_legacy(w677, w687);
                    Esum = mad(w677, w687, Esum);
                    const uint e = asuint(bufB0.Load(tIdx).x);
                    const float sc = mul_legacy(exp2(float(int(e >> 27u) - 24)), w711);
                    E0 = mad(sc, float(e & 511u), E0);
                    E1 = mad(sc, float((e >> 9u) & 511u), E1);
                    E2 = mad(sc, float((e >> 18u) & 511u), E2);
                }
                const float e756 = mad(m704, dirY, mul_legacy(m699, dirX));
                const float e757 = mad(m701, dirY, mul_legacy(m698, dirX));
                const float e758 = mad(m638, dirY, mul_legacy(m647, dirX));
                const float ex = mad(m683, dirZ, e756);
                const float ey = mad(m638, dirZ, e757);
                const float ez = mad(m635, dirZ, e758);
                const float v766 = mad(v680, -2.0f, 1.0f);
                const float v767 = mad(v672, 2.0f, -1.0f);
                float osum, odiff;
                octa_encode(ex, ey, ez, osum, odiff);
                Nsum = mad(w687, w659, Nsum);
                const float w789 = mad(c368.x, v767, mad(c368.y, v766, c368.z));
                const uint ty = ((idx >> 5u) & 134217720u) | min(7u, uint(mad(odiff, 4.0f, 4.0f)));
                const uint tx = ((idx << 3u) & 2040u) | min(7u, uint(mad(osum, 4.0f, 4.0f)));
                const float f912 = float(asuint(bufB1.Load(tIdx).x));
                const float d857 = texB9.Load(int3(tx, ty, 0)).x;
                const float3 rad = texB7.Load(int3(tx, ty, 0)).xyz;
                const float w865 = mad(c352.x, v767, mad(c352.y, v766, c352.z));
                const float w866 = mad(c336.x, v767, mad(c336.y, v766, c336.z));
                const float o867 = mad(w865, q599, -pos216);
                const float o868 = mad(w866, q599, -pos212);
                const float o869 = mad(w789, q599, -pos230);
                const float hit = min_sz(d330, d857);
                const float hx = mad(hit, dirY, o867);
                const float hy = mad(hit, dirX, o868);
                const float hz = mad(hit, dirZ, o869);
                const float rh = rsqrt(mad(hz, hz, mad(hy, hy, hx * hx)));
                const float cosv = mad(mul_legacy(hz, rh), dirZ, mad(mul_legacy(hy, rh), dirX, mul_legacy(mul_legacy(hx, rh), dirY)));
                const float up = (0.0f < ez) ? 1.0f : 0.0f;
                const float w911 = saturate(mul_legacy(rc521, cosv - c112x));
                const float w917 = mul_legacy(w677, w911);
                const float w927 = mul_legacy(w917, up);
                Csum = mad(f912, mul_legacy(w687, w659), Csum);
                Vsum = mad(w917, up, Vsum);
                Lz = mad(w927, rad.z, Lz);
                Ly = mad(w927, rad.y, Ly);
                Lx = mad(w927, rad.x, Lx);
                if (((q0 >> 26u) & 32u) == 0u)
                    break;
                ++k;
                ++wd;
                if (int(k) >= layers || wd >= 4096u)
                    break;
            }
        }
    }

    // ---- normalise the gather ----
    const uint a38Base = srv_bias(6u);
    const float a38 = asfloat(cA38.Load(raw_off(a38Base, 0u)));
    const uint pyD = py / gridD;                                                       // %999
    const float kexp = mul_legacy(c80y, a80);                                          // %1209
    const int radius = lastRow ? 1 : 2;                                                // %995
    float Lz2 = Lz, Ly2 = Ly, Lx2 = Lx;                                                // %1047 / %1048 / %1049
    if (0.0f < Vsum)
    {
        const float rv = rcp(Vsum);
        Lz2 = mul_legacy(a38, mul_legacy(Lz, rv));
        Ly2 = mul_legacy(a38, mul_legacy(Ly, rv));
        Lx2 = mul_legacy(a38, mul_legacy(Lx, rv));
    }
    uint cnt1091 = 0u;
    if (0.0f < Nsum)
        cnt1091 = uint(mad(Csum, rcp_fixed(Nsum), 0.5f));
    float E2n = E2, E0n = E0, E1n = E1, Esum2 = Esum;                                  // %1138 / %1139 / %1140 / %1141
    if (!(0.0f >= Esum))
    {
        const float re = rcp(Esum);
        E0n = mul_legacy(a38, mul_legacy(E0, re));
        E1n = mul_legacy(a38, mul_legacy(E1, re));
        E2n = mul_legacy(a38, mul_legacy(E2, re));
        Esum2 = 1.0f;
    }
    const uint wBase = srv_bias(2u);
    const float2 wt2 = asfloat(cW.Load2(raw_off(wBase, 0u)));
    const float wt = wt2.x, scale2 = wt2.y;
    const bool haveW = 0.0f < Wsum;
    const float dmean = haveW ? mul_legacy(Dsum, rcp(Wsum)) : Dsum;                     // %1160
    const float3 own = texB8.Load(int3(texX, texY, 0)).xyz;
    const float wy = mul_legacy(wt, own.y);
    const float wx = mul_legacy(wt, own.x);
    const float wz = mul_legacy(wt, own.z);
    const float fown = rcp(mad(mad(K_LUM_B, wz, mad(K_LUM_R, wx, mz(wy, K_LUM_G))), kexp, 1.0f));

    // ---- 5x5 (or 3x3) probe-neighbourhood filter ----
    const float lodK = (cnt1091 == 0u) ? 0.0625f : 0.5f;
    const float sW = lodK * fW, sH = lodK * fH;
    const bool selfBit = (pflags & 1u) == 1u;
    const bool stopBit = (pflags & 32u) == 0u;
    float2 r1812;
    {
        r1812 = asfloat(cR.Load2(raw_off(rBase, 1812u)));
    }
    float A1 = 0.0f, CNT = 1.0f;
    float P0 = 0.0f, P1 = 0.0f, P2 = 0.0f, Q0 = 0.0f, Q1 = 0.0f, Q2 = 0.0f;
    float Mz = wz, My = wy, Mx = wx, Mxx = wx * wx, Mzz = wz * wz, Myy = wy * wy;
    float Tz = mul_legacy(wz, fown), Ty = mul_legacy(wy, fown), Tx = mul_legacy(wx, fown), F = fown;
    [loop]
    for (int a = -radius; ; ++a)
    {
        const int xa = a + int(pxD);
        [loop]
        for (int b = -radius; ; ++b)
        {
            const int yb = b + int(pyD);
            if (!((yb | xa) < 0 || gridW <= uint(xa) || gridH <= uint(yb) || layers == 0))
            {
                const bool notCenter = (b | a) != 0;
                const uint baseIdx = gridW * uint(yb) + uint(xa);
                uint k = 0u, wd = 0u;
                [loop]
                for (;;)
                {
                    if (int(k) > 0 && notCenter)
                        break;
                    const uint idx = baseIdx + gridW * k * gridH;
                    const uint off = idx * 12u;
                    const uint q0 = probes.Load(raw_off(pBase, off));
                    const float q1 = asfloat(probes.Load(raw_off(pBase, off + 4u)));
                    const uint q2 = probes.Load(raw_off(pBase, off + 8u));
                    if (q1 < 0.0f)
                        break;
                    const float mA = mad(K_2_255, float((q2 >> 8u) & 255u), -1.0f);
                    const float mB = mad(K_2_255, float(q2 & 255u), -1.0f);
                    const float mC = mad(K_2_255, float((q2 >> 16u) & 255u), -1.0f);
                    const float rs2 = rsqrt(mad(mC, mC, mad(mB, mB, mA * mA)));
                    const float m1393 = mz(mB, rs2);
                    const float m1396 = mz(mA, rs2);
                    const float m1399 = mz(mC, rs2);
                    const float sgnM = (m1399 >= 0.0f) ? 1.0f : -1.0f;
                    const float r1404 = rcp(mad(mC, rs2, sgnM));
                    const float m1409 = mul_legacy(m1396, r1404);
                    const float m1414 = mul_legacy(m1393, m1409);
                    const float m1416 = mad(m1409, m1396, -sgnM);
                    const float m1419 = mz(m1414, sgnM);
                    const float m1422 = mul_legacy(m1393, r1404);
                    const float m1424 = mz(m1393, sgnM);
                    const float m1427 = mad(m1422, m1424, -1.0f);
                    const float w1440 = saturate(mz(-mul_legacy(abs(q1 - depth), rcp(max(K_1EM5, depth))), 4.0f) + 1.0f);
                    const float f1445 = 0.5f + float(q0 & 8191u);
                    const float f1448 = 0.5f + float((q0 >> 13u) & 8191u);
                    const float v1452 = mad(mz(q76.x, f1445), 2.0f, -1.0f);
                    const float v1454 = mad(mz(q76.y, f1448), -2.0f, 1.0f);
                    const float o1462 = mul_legacy(q1, mad(q16.x, v1452, mad(q16.y, v1454, q16.z)));
                    const float o1470 = mul_legacy(q1, mad(q28.x, v1452, mad(q28.y, v1454, q28.z)));
                    const float o1474 = mul_legacy(q1, mad(q40.x, v1452, mad(q40.y, v1454, q40.z)));
                    const float d1479 = mul_legacy(sW, mad(f1445, q76.x, -v179));
                    const float d1484 = mul_legacy(sH, mad(f1448, q76.y, -v175));
                    const float w1492 = mul_legacy(w1440, rcp(mad(d1479, d1479, mad(d1484, d1484, 1.0f))));

                    if (k == 0u && selfBit && ((q0 >> 26u) & 1u) == 1u)
                    {
                        const uint e = asuint(bufB5.Load(min(idx, TYPED_MAX)).x);
                        const float ee = exp2(float(int(e >> 27u) - 24));
                        const float c1528 = mul_legacy(wt, mul_legacy(float((e >> 9u) & 511u), ee));
                        const float c1532 = mul_legacy(mul_legacy(float(e & 511u), ee), wt);
                        const float c1536 = mul_legacy(wt, mul_legacy(float((e >> 18u) & 511u), ee));
                        const float lum = mad(K_LUM_B, c1536, mad(K_LUM_R, c1532, mz(c1528, K_LUM_G)));
                        const float w1547 = saturate(mad(n160, m1399, mad(m1393, n169, mul_legacy(m1396, n166))));
                        const float r1549 = rcp(mad(lum, kexp, 1.0f));
                        const float w1554 = mul_legacy(w1492, w1547);
                        const float t1559 = mul_legacy(c1532, r1549);
                        const float t1562 = mul_legacy(c1528, r1549);
                        const float t1566 = mul_legacy(c1536, r1549);
                        A1 = mad(w1492, w1547, A1);
                        P1 = mad(w1554, t1559, P1);
                        P2 = mad(t1562, w1554, P2);
                        P0 = mad(t1566, w1554, P0);
                        Q1 = mad(w1554, t1559 * t1559, Q1);
                        Q2 = mad(w1554, t1562 * t1562, Q2);
                        Q0 = mad(w1554, t1566 * t1566, Q0);
                    }
                    if (idx != G)
                    {
                        const float ex = mad(m1424, dirZ, mad(m1419, dirY, mul_legacy(m1427, dirX)));
                        const float ey = mad(m1396, dirZ, mad(m1416, dirY, mul_legacy(m1414, dirX)));
                        const float ez = mad(m1399, dirZ, mad(m1396, dirY, mul_legacy(m1393, dirX)));
                        const uint tileY2 = (idx >> 5u) & 134217720u;
                        const uint tileX2 = (idx << 3u) & 2040u;
                        float osum, odiff;
                        octa_encode(ex, ey, ez, osum, odiff);
                        const float o1701 = mad(osum, 4.0f, 4.0f);
                        const float o1702 = mad(odiff, 4.0f, 4.0f);
                        const float u = mz(r1812.x, min(7.5f, max(0.5f, o1701)) + float(tileX2));
                        const float v = mz(r1812.y, min(7.5f, max(0.5f, o1702)) + float(tileY2));
                        const float3 s = texB8.SampleLevel(s0, float2(u, v), 0.0f).xyz;
                        const float d1729 = texB6.Load(int3(tileX2 + uint(min(7.0f, o1701)), tileY2 + uint(min(7.0f, o1702)), 0)).x;
                        const float c1736 = mul_legacy(wt, s.y);
                        const float c1740 = mul_legacy(wt, s.x);
                        const float c1744 = mul_legacy(wt, s.z);
                        const float hit = min_sz(d330, d1729);
                        const float hx = mad(hit, dirY, o1470 - pos216);
                        const float hy = mad(hit, dirX, o1462 - pos212);
                        const float hz = mad(hit, dirZ, o1474 - pos230);
                        const float rh = rsqrt(mad(hz, hz, mad(hy, hy, hx * hx)));
                        const float cosv = mad(mul_legacy(hz, rh), dirZ, mad(mul_legacy(hy, rh), dirX, mul_legacy(mul_legacy(hx, rh), dirY)));
                        const float lum = mad(K_LUM_B, c1744, mad(K_LUM_R, c1740, mz(c1736, K_LUM_G)));
                        const float up = (0.0f < ez) ? 1.0f : 0.0f;
                        const float w1789 = saturate(mz(K_COS_OFS + cosv, K_20));
                        CNT = mad(w1440, up, CNT);
                        const float r1800 = rcp(mad(lum, kexp, 1.0f));
                        const float w1805 = mul_legacy(mul_legacy(w1492, w1789), up);
                        const float w1810 = mul_legacy(w1805, r1800);
                        F = mad(w1805, r1800, F);
                        const float w1814 = mul_legacy(w1440, up);
                        Tx = mad(w1810, c1740, Tx);
                        Ty = mad(w1810, c1736, Ty);
                        Tz = mad(w1810, c1744, Tz);
                        My = mad(w1814, c1736, My);
                        Mx = mad(w1814, c1740, Mx);
                        Mz = mad(w1814, c1744, Mz);
                        Mzz = mad(c1744 * c1744, w1814, Mzz);
                        Mxx = mad(c1740 * c1740, w1814, Mxx);
                        Myy = mad(c1736 * c1736, w1814, Myy);
                    }
                    if (stopBit)
                        break;
                    ++k;
                    ++wd;
                    if (k >= uint(layers) || wd >= 4096u)
                        break;
                }
            }
            if (b >= radius)
                break;
        }
        if (a >= radius)
            break;
    }

    const float rA1 = rcp(A1);
    const bool haveA1 = 0.0f < A1;
    const bool haveF = 0.0f < F;
    const float rF = rcp(F);
    const float tX = haveF ? mul_legacy(Tx, rF) : Tx;     // %1979
    const float tY = haveF ? mul_legacy(Ty, rF) : Ty;     // %1980
    const float tZ = haveF ? mul_legacy(Tz, rF) : Tz;     // %1981
    const float pA = haveA1 ? mul_legacy(P1, rA1) : P1;   // %1982
    const float pC = haveA1 ? mul_legacy(P0, rA1) : P0;   // %1983
    const float pB = haveA1 ? mul_legacy(P2, rA1) : P2;   // %1985
    const bool first = (ly | lx) == 0u;
    if (first)
    {
        lds[0] = 0u;
        lds[1] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    // ---- 3x3 texel neighbourhood statistics inside the probe's tile ----
    [loop]
    for (int dc = -1; dc <= 1; ++dc)
    {
        [loop]
        for (int dr = -1; dr <= 1; ++dr)
        {
            const int c = int(lx) + dc;
            const int r = int(ly) + dr;
            if (c < 0 || r < 0 || c > 7 || r > 7 || (c | r) == 0)
                continue;
            CNT = 1.0f + CNT;
            const float3 t = texB8.Load(int3(tileX + uint(c), tileY + uint(r), 0)).xyz;
            const float tx = mul_legacy(wt, t.x);
            const float ty = mul_legacy(wt, t.y);
            const float tz = mul_legacy(wt, t.z);
            Mz = mad(wt, t.z, Mz);
            My = mad(wt, t.y, My);
            Mx = mad(wt, t.x, Mx);
            Myy = mad(ty, ty, Myy);
            Mzz = mad(tz, tz, Mzz);
            Mxx = mad(tx, tx, Mxx);
        }
    }

    const uint4 c32 = cC[2];
    int cap = 1;                                 // %2618
    float blend = 0.0f;                          // %2619
    float clampW = 0.0f;                         // %2620
    float outX = tX, outY = tY, outZ = tZ;       // %2624 / %2622 / %2623
    if (c32.x != 0u)
    {
        const float c48z = asfloat(cC[3].z);
        const uint c448z = cC[28].z;
        const uint n = cnt1091 + 1u;
        cap = int(c448z < n ? c448z : n);
        blend = min_sz(c48z, 1.0f - rcp(float(cap)));
        if (0.0f < Vsum)
        {
            const float rc = rcp(CNT);
            const float mY = mul_legacy(My, rc);
            const float mYY = mul_legacy(Myy, rc);
            const float mX = mul_legacy(Mx, rc);
            const float mXX = mul_legacy(Mxx, rc);
            const float mZ = mul_legacy(Mz, rc);
            const float mZZ = mul_legacy(Mzz, rc);
            const float sdY = sqrt(abs(mad(-mY, mY, mYY)));
            const float sdX = sqrt(abs(mad(-mX, mX, mXX)));
            const float sdZ = sqrt(abs(mad(-mZ, mZ, mZZ)));
            const float loY = mad(My, rc, -sdY);
            const float3 c528 = asfloat(cC[33].xyz);
            const float kk = mad(c528.x, a80, c528.y);
            const float lumL = mad(K_LUM_B, mul_legacy(kk, Lz2), mad(K_LUM_R, mul_legacy(kk, Lx2), mz(mul_legacy(kk, Ly2), K_LUM_G)));
            const float lumS = mad(K_LUM_B, mul_legacy(kk, sdZ), mad(K_LUM_R, mul_legacy(kk, sdX), mz(mul_legacy(kk, sdY), K_LUM_G)));
            const float lumM = mad(K_LUM_B, mul_legacy(kk, mZ), mad(K_LUM_R, mul_legacy(kk, mX), mz(mul_legacy(kk, mY), K_LUM_G)));
            const float hiX = mad(Mx, rc, sdX);
            const float lumS2 = max(K_0_01, lumS);
            const float loX = mad(Mx, rc, -sdX);
            const float clX = med3(Lx2, loX, hiX);
            const float gL = (1.0f < lumL) ? sqrt(lumL) : lumL;
            const float gM = (1.0f < lumM) ? sqrt(lumM) : lumM;
            const float hiY = mad(My, rc, sdY);
            const float gS = (1.0f < lumS2) ? sqrt(lumS2) : lumS2;
            const float clY = med3(Ly2, loY, hiY);
            const float hiZ = mad(Mz, rc, sdZ);
            const float loZ = mad(Mz, rc, -sdZ);
            const float d2533 = mad(-c528.z, gS, abs(gL - gM));
            const float clZ = med3(Lz2, loZ, hiZ);
            clampW = saturate(mz(d2533, asfloat(0x7f800000u)));
            const float yN = mad(clampW, clY - Ly2, Ly2);
            const float xN = mad(clampW, clX - Lx2, Lx2);
            const float zN = mad(clampW, clZ - Lz2, Lz2);
            const float gtX = (1.0f < tX) ? sqrt(tX) : tX;
            const float gtY = (1.0f < tY) ? sqrt(tY) : tY;
            const float gtZ = (1.0f < tZ) ? sqrt(tZ) : tZ;
            const float gxN = (1.0f < xN) ? sqrt(xN) : xN;
            const float gyN = (1.0f < yN) ? sqrt(yN) : yN;
            const float gzN = (1.0f < zN) ? sqrt(zN) : zN;
            const float bx2 = mad(gxN - gtX, blend, gtX);
            const float by2 = mad(gyN - gtY, blend, gtY);
            const float bz2 = mad(gzN - gtZ, blend, gtZ);
            outX = (1.0f < bx2) ? bx2 * bx2 : bx2;
            outY = (1.0f < by2) ? by2 * by2 : by2;
            outZ = (1.0f < bz2) ? bz2 * bz2 : bz2;
        }
    }

    if (0.0f < clampW)
    {
        uint ignored;
        InterlockedAdd(lds[1], uint(mz(clampW, 2047.0f)), ignored);
    }
    const float sZ = mul_legacy(scale2, outZ);
    {
        uint ignored;
        InterlockedAdd(lds[0], 2047u, ignored);
    }
    GroupMemoryBarrierWithGroupSync();
    const float sX = mul_legacy(scale2, outX);
    const float sY = mul_legacy(scale2, outY);
    if (c32.w != 0u)
    {
        const uint packed = pack_e5(sX, sY, sZ);
        RWTexture2D<float4> outE5 = ResourceDescriptorHeap[view_slot(TB, 14u)];
        outE5[uint2(texX, texY)] = asfloat(uint4(packed, packed, packed, packed));
    }
    else
    {
        RWTexture2D<float4> outF = ResourceDescriptorHeap[view_slot(TB, 13u)];
        outF[uint2(texX, texY)] = float4(sX, sY, sZ, 0.0f);
    }
    if (!first)
        return;

    // ---- thread 0: the probe's state ----
    float conv = 0.0f;   // %2778
    const uint n1 = lds[1];
    if (n1 != 0u)
    {
        const uint n0 = lds[0];
        const float c464y = asfloat(cC[29].y);
        const float frac = mz(K_1_2047 * float(n1), rcp(K_1_2047 * float(n0)));
        const float t = saturate(mz(K_M0_1 + saturate(mul_legacy(c464y, frac)), K_10_9));
        conv = exp2(mz(log2(t), K_0_15));
    }
    const uint gi = min(G, TYPED_MAX);
    float change = 0.0f;  // %2814
    if (((p2 >> 24u) & 3u) != 1u && haveW && ((p2 >> 24u) & 7u) != 2u)
    {
        const float prev = float(asuint(stateB10[gi].x));
        const float c480y = asfloat(cC[30].y);
        change = saturate(mul_legacy(c480y, mz(abs(prev - dmean), K_1_255)));
    }
    const float hist = max_sz(conv, change);
    float fX = pA, fY = pB, fZ = pC;    // %2999 / %3000 / %2998
    if (!(0.0f >= Esum2))
    {
        const float rA = rcp(A1);
        const float rc = rcp(CNT);
        const float lumE = mad(K_LUM_B, E2n, mad(K_LUM_R, E0n, mz(E1n, K_LUM_G)));
        const float v2843 = mul_legacy(Q2, rA);
        const float lg = log2(1.0f - conv);
        const float v2848 = mul_legacy(Q1, rA);
        const float v2852 = mul_legacy(Q0, rA);
        const float c128x = asfloat(cC[8].x);
        const float m2859 = mul_legacy(P2, rc);
        const float m2863 = mul_legacy(P1, rc);
        const float re = rcp(mad(lumE, kexp, 1.0f));
        const float m2871 = mul_legacy(P0, rc);
        const float sd2875 = sqrt(abs(mad(-m2859, m2859, v2843)));
        const float sd2884 = sqrt(abs(mad(-m2863, m2863, v2848)));
        const float sd2891 = sqrt(abs(mad(-m2871, m2871, v2852)));
        const float cB = med3(mul_legacy(re, E1n), mad(P2, rc, -sd2875), mad(P2, rc, sd2875));
        const float g = exp2(mul_legacy(c128x, lg));
        const float cA = med3(mul_legacy(re, E0n), mad(P1, rc, -sd2884), mad(P1, rc, sd2884));
        const float cC2 = med3(mul_legacy(re, E2n), mad(P0, rc, -sd2891), mad(P0, rc, sd2891));
        const float wg = mul_legacy(g, blend);
        const float nB = mad(wg, cB - pB, pB);
        const float nA2 = mad(wg, cA - pA, pA);
        const float nC2 = mad(wg, cC2 - pC, pC);
        const float rl = rcp(mad(-mad(K_LUM_B, nC2, mad(K_LUM_R, nA2, mz(nB, K_LUM_G))), kexp, 1.0f));
        fX = mul_legacy(nA2, rl);
        fY = mul_legacy(nB, rl);
        fZ = mul_legacy(nC2, rl);
    }
    const float oX = mul_legacy(scale2, fX);
    const float oY = mul_legacy(scale2, fY);
    const float oZ = mul_legacy(scale2, fZ);
    const float4 st = stateB10[gi];
    const uint packed = pack_e5(oX, oY, oZ);
    const int age = int(mul_legacy(1.0f - hist, float(cap)));
    const uint flags = (uint(mz(change, 15.0f)) << 4u) | uint(mz(conv, 15.0f));
    stateB10[gi] = float4(st.x, asfloat(flags), st.z, st.w);
    stateB11[gi] = float4(asfloat(packed), 0.0f, 0.0f, 0.0f);
    const float agef = asfloat(uint(age > 1 ? age : 1));
    stateB12[gi] = float4(agef, agef, agef, agef);
}
