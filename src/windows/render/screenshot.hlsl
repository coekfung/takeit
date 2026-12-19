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
    return float4(screenshot_tex.Sample(nearest_samp, i.uv).rgb, 1.0);
}
