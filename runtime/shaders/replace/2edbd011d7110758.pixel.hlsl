// Replacement for 2edbd011d7110758 (pixel): linear distance SV_Depth caster
// with quad slope-scaled depth bias and interleaved gradient noise fade.
//
// Reads its constant block directly from promoted root CBV b128 (space1).
// Skips screen-position loads and noise arithmetic when fade2 >= 1.0, and
// skips distance/quad-slope evaluation when an entire 2x2 quad fails dither.

#include "view_heap_layout.hlsli"

cbuffer Cb128 : register(b128, space1)
{
    uint4 cb128[27];
};

// v_mul_legacy_f32: 0 when either operand is 0, whatever the other.
float mul_legacy(float a, float b)
{
    return select(or(a == 0.0f, b == 0.0f), 0.0f, a * b);
}

// v_fract_f32 clamped strictly below 1.0.
float rdn_frac(float x)
{
    const float f = frac(x);
    return select(f >= 1.0f, asfloat(0x3f7fffffu), f);
}

// SM 6.0 2x2 quad reduction (matches SM 6.7 QuadAny while compiling on DXC 1.6+).
bool quad_any(bool v)
{
    uint u = select(v, 1u, 0u);
    u |= QuadReadAcrossX(u);
    u |= QuadReadAcrossY(u);
    return u != 0u;
}

struct PSInput
{
    noperspective float4 pos : SV_Position;
    linear float3 tc0 : TEXCOORD0;
    linear float2 tc1 : TEXCOORD1;
};

float main(PSInput i) : SV_Depth
{
    const float c_scale = asfloat(cb128[25].w);
    const uint4 row26   = cb128[26];
    const float c_bias  = asfloat(row26.x);
    const float c_slope = asfloat(row26.y);
    const float c_fade  = asfloat(row26.w);

    const float fade2 = saturate(c_fade + c_fade);
    bool keep   = true;
    bool active = true;
    [branch]
    if (fade2 < 1.0f)
    {
        const float px   = (i.pos.x + asfloat(0x42492d33u)) * asfloat(0x3d897143u);
        const float py   = i.pos.y + asfloat(0x42492d33u);
        const float ign0 = rdn_frac(mad(asfloat(0x3bbf4590u), py, px));
        const float ign  = rdn_frac(ign0 * asfloat(0x4253ee82u));
        keep   = (fade2 >= ign);
        active = quad_any(keep);
    }

    [branch]
    if (active)
    {
        const float len2      = mad(i.tc0.z, i.tc0.z, mad(i.tc0.y, i.tc0.y, i.tc0.x * i.tc0.x));
        const float lin_depth = mul_legacy(c_scale, c_bias + sqrt(len2));
        const float d0        = asfloat(QuadReadLaneAt(asuint(lin_depth), 0u));
        const float d1        = asfloat(QuadReadLaneAt(asuint(lin_depth), 1u));
        const float d2        = asfloat(QuadReadLaneAt(asuint(lin_depth), 2u));
        const float slope     = max(abs(d1 - d0), abs(d2 - d0));
        const float depth     = saturate(mad(slope, abs(c_slope), lin_depth));
        return select(keep, depth, 1.0f);
    }
    return 1.0f;
}
