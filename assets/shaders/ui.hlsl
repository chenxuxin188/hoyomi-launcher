// The launcher's one shader pair: textured, tinted triangles, as egui hands
// them over. Colours stay in sRGB "gamma" space from vertex to screen (the
// textures and the back buffer are plain UNORM), which is the space egui
// blends in.
//
// The compiled .cso files next to this one are what the launcher embeds.
// After changing this file, rebuild them with fxc from the Windows SDK:
//   fxc /nologo /T vs_4_0 /E vs /O3 /Fo ui_vs.cso ui.hlsl
//   fxc /nologo /T ps_4_0 /E ps /O3 /Fo ui_ps.cso ui.hlsl

cbuffer Frame : register(b0) {
    float2 screen_size; // in points
    float2 unused;
};

struct VsIn {
    float2 pos : POSITION;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
};

struct PsIn {
    float4 pos : SV_POSITION;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
};

PsIn vs(VsIn i) {
    PsIn o;
    o.pos = float4(2.0 * i.pos.x / screen_size.x - 1.0, 1.0 - 2.0 * i.pos.y / screen_size.y, 0.0, 1.0);
    o.uv = i.uv;
    o.color = i.color;
    return o;
}

Texture2D tex : register(t0);
SamplerState smp : register(s0);

float4 ps(PsIn i) : SV_TARGET {
    return i.color * tex.Sample(smp, i.uv);
}