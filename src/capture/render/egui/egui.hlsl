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
