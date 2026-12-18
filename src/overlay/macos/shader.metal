#include <metal_stdlib>
using namespace metal;

struct BgUniforms {
    float2 screen_size;
    float4 selection; // min_x, min_y, max_x, max_y (logical points)
    float dim_alpha;
    uint has_selection;
};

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
    constant BgUniforms& u [[buffer(0)]],
    texture2d<float> screenshot [[texture(0)]],
    sampler samp [[sampler(0)]]
) {
    float4 color = screenshot.sample(samp, in.uv);
    float2 pt = in.uv * u.screen_size;
    bool inside = (u.has_selection != 0u)
        && pt.x >= u.selection.x && pt.x <= u.selection.z
        && pt.y >= u.selection.y && pt.y <= u.selection.w;
    float factor = inside ? 1.0 : (1.0 - u.dim_alpha);
    return float4(color.rgb * factor, 1.0);
}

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
