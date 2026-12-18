cbuffer BgUniforms : register(b0) {
    float2 screen_size;
    float2 _pad0;
    float4 selection; // min_x, min_y, max_x, max_y (logical points)
    float dim_alpha;
    uint has_selection;
    float2 _pad1;
};

struct BgOut {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

BgOut bg_vs(uint vid : SV_VertexID) {
    float2 pos = float2((vid == 1) ? 3.0 : -1.0, (vid == 2) ? -3.0 : 1.0);
    BgOut o;
    o.position = float4(pos, 0.0, 1.0);
    o.uv = float2((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
    return o;
}

Texture2D screenshot_tex : register(t0);
SamplerState nearest_samp : register(s0);

float4 bg_fs(BgOut i) : SV_Target {
    float4 color = screenshot_tex.Sample(nearest_samp, i.uv);
    float2 pt = i.uv * screen_size;
    bool inside = (has_selection != 0)
        && pt.x >= selection.x && pt.x <= selection.z
        && pt.y >= selection.y && pt.y <= selection.w;
    float factor = inside ? 1.0 : (1.0 - dim_alpha);
    return float4(color.rgb * factor, 1.0);
}

cbuffer EguiUniforms : register(b0) {
    float2 egui_screen_size;
    float2 _egui_pad;
};

struct EguiIn {
    float2 pos : POSITION;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
};

struct EguiOut {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
};

EguiOut egui_vs(EguiIn i) {
    EguiOut o;
    o.position = float4(
        2.0 * i.pos.x / egui_screen_size.x - 1.0,
        1.0 - 2.0 * i.pos.y / egui_screen_size.y,
        0.0,
        1.0
    );
    o.uv = i.uv;
    o.color = i.color;
    return o;
}

Texture2D egui_tex : register(t0);
SamplerState egui_samp : register(s0);

float4 egui_fs(EguiOut i) : SV_Target {
    return i.color * egui_tex.Sample(egui_samp, i.uv);
}
