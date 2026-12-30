// What AMD's frame generation is given of a frame's depth and motion, so that
// it does not draw a car's back, or its shadow, a second time on the road
// behind it (`earlier.rs`, `REVIVE_FSR_FG_CAR_GHOSTS`). Ported from Xiaohu
// (GPL-3.0-or-later); the approach is Darner's, see CREDITS.md.
//
// Depth: the library takes a place to have been as far away in the frame before
// as it is now. The road that comes out from under a car driving on is nearer
// now than the car was, so for the library it lay in front of the car. A place
// that stands still in the world is given the distance the earlier camera had
// to it; one that moves by itself keeps its own.
//
// Motion: a car's shadow lies on the road and has the road's motion, but goes
// with the car. Where the earlier picture does not fit by the road's motion and
// does by that of what drives above the place, the place is given the latter.
cbuffer C : register(b0) {
    row_major float4x4 to_earlier; // clip space to the earlier camera's, rows
    uint2 render;                  // what was drawn, in pixels
    float2 scale;                  // of a stored motion to pixels of that
    uint2 shown;                   // the pictures' size; 0: there is no earlier one
    uint2 unused;
};
Texture2D<float> depth_now : register(t0);
Texture2D<float2> motion_now : register(t1);
Texture2D<float4> picture : register(t2);
Texture2D<float4> before : register(t3);
RWTexture2D<float> depth_out : register(u0);
RWTexture2D<float2> motion_out : register(u1);

int3 pixel(float2 uv) {
    return int3(min(uint2(uv * float2(render)), render - 1), 0);
}

// Whether the motion at `uv` is only the camera's, and the depth the earlier
// camera had there.
bool stands(float2 uv, float depth, out float earlier) {
    float4 was = mul(float4(uv.x * 2 - 1, 1 - uv.y * 2, depth, 1), to_earlier);
    float w = max(was.w, 1e-6);
    float2 step = (was.xy / w * float2(0.5, -0.5) + 0.5 - uv) * float2(render);
    earlier = saturate(was.z / w);
    // The picture is shifted by parts of a pixel, and a stored motion has few digits.
    return was.w > 1e-6 && distance(step, motion_now.Load(pixel(uv)) * scale) <= 1 + 0.06 * length(step);
}

float light(Texture2D<float4> from, float2 uv) {
    float3 c = max(from.Load(int3(min(uint2(saturate(uv) * float2(shown)), shown - 1), 0)).rgb, 0);
    float l = dot(c, float3(0.25, 0.5, 0.25));
    return l > 1 ? 2 - 1 / l : l; // more than white, in HDR
}

// How much the picture around `uv` differs from the earlier one, `moved` pixels away.
float differs(float2 uv, float2 moved) {
    float sum = 0;
    for (int y = -1; y <= 1; y++)
        for (int x = -1; x <= 1; x++) {
            float2 at = uv + float2(x, y) * 2 / float2(render);
            sum += abs(light(picture, at) - light(before, at + moved / float2(render)));
        }
    return sum / 9;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= render))
        return;
    float2 uv = (float2(id.xy) + 0.5) / float2(render);
    float depth = depth_now.Load(int3(id.xy, 0));
    float2 motion = motion_now.Load(int3(id.xy, 0));
    float earlier;
    bool still = stands(uv, depth, earlier);
    float2 moved = motion * scale;
    if (still && shown.x != 0 && length(moved) >= 2) {
        float road = differs(uv, moved);
        if (road >= 0.05) {
            // What drives is above its shadow, up to a fifth of the picture.
            [loop] for (int i = 1; i <= 20; i++) {
                float2 up = float2(uv.x, uv.y - i * 0.01);
                if (up.y < 0)
                    break;
                float other;
                if (!stands(up, depth_now.Load(pixel(up)), other)) {
                    float2 its = motion_now.Load(pixel(up));
                    if (differs(uv, its * scale) < 0.4 * road) {
                        motion = its;
                        still = false;
                    }
                    break;
                }
            }
        }
    }
    depth_out[id.xy] = still ? earlier : depth;
    motion_out[id.xy] = motion;
}
