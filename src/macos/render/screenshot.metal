#include <metal_stdlib>
using namespace metal;

struct BgOut {
    float4 position [[position]];
    float2 uv;
};

vertex BgOut bg_vs(uint vid [[vertex_id]]) {
    float2 pos = float2((vid == 1) ? 3.0 : -1.0, (vid == 2) ? -3.0 : 1.0);
    float2 uv = float2((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
    BgOut out;
    out.position = float4(pos, 0.0, 1.0);
    out.uv = uv;
    return out;
}

fragment float4 bg_fs(
    BgOut in [[stage_in]],
    texture2d<float> screenshot [[texture(0)]],
    sampler samp [[sampler(0)]]
) {
    return float4(screenshot.sample(samp, in.uv).rgb, 1.0);
}
