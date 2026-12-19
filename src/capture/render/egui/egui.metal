#include <metal_stdlib>
using namespace metal;

struct EguiVertex {
    packed_float2 pos;
    packed_float2 uv;
    uchar4 color;
};

struct EguiUniforms {
    float2 screen_size;
};

struct EguiOut {
    float4 position [[position]];
    float2 uv;
    float4 color;
};

vertex EguiOut egui_vs(
    uint vid [[vertex_id]],
    const device EguiVertex* vertices [[buffer(0)]],
    constant EguiUniforms& u [[buffer(1)]]
) {
    EguiVertex v = vertices[vid];
    EguiOut out;
    out.position = float4(
        2.0 * v.pos.x / u.screen_size.x - 1.0,
        1.0 - 2.0 * v.pos.y / u.screen_size.y,
        0.0,
        1.0
    );
    out.uv = v.uv;
    out.color = float4(v.color) / 255.0;
    return out;
}

fragment float4 egui_fs(
    EguiOut in [[stage_in]],
    texture2d<float> tex [[texture(0)]],
    sampler samp [[sampler(0)]]
) {
    return in.color * tex.sample(samp, in.uv);
}
