#include <metal_stdlib>
using namespace metal;

struct EguiIn {
    float2 pos [[attribute(0)]];
    float2 uv [[attribute(1)]];
    float4 color [[attribute(2)]];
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
    EguiIn in [[stage_in]],
    constant EguiUniforms& u [[buffer(0)]]
) {
    EguiOut out;
    out.position = float4(
        2.0 * in.pos.x / u.screen_size.x - 1.0,
        1.0 - 2.0 * in.pos.y / u.screen_size.y,
        0.0,
        1.0
    );
    out.uv = in.uv;
    out.color = in.color;
    return out;
}

fragment float4 egui_fs(
    EguiOut in [[stage_in]],
    texture2d<float> tex [[texture(0)]],
    sampler samp [[sampler(0)]]
) {
    return in.color * tex.sample(samp, in.uv);
}
