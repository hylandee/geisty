// Two instanced pipelines: solid quads and glyph quads. Each instance is one
// rectangle in device pixels (y down); the vertex shader expands it to a
// 4-vertex triangle strip.
#include <metal_stdlib>
using namespace metal;

struct Uniforms { float2 surface; };
struct Quad { float4 rect; float4 color; };
struct Glyph { float4 rect; float4 uv; float4 color; };

struct VOut {
    float4 position [[position]];
    float4 color;
    float2 uv;
};

static float4 to_clip(float2 p, float2 surface) {
    float2 n = p / surface * 2.0 - 1.0;
    return float4(n.x, -n.y, 0.0, 1.0);
}

static float2 corner(uint vid) {
    return float2(float(vid & 1u), float(vid >> 1u));
}

vertex VOut quad_vs(uint vid [[vertex_id]], uint iid [[instance_id]],
                    const device Quad* quads [[buffer(0)]],
                    constant Uniforms& u [[buffer(1)]]) {
    Quad q = quads[iid];
    VOut out;
    out.position = to_clip(q.rect.xy + corner(vid) * q.rect.zw, u.surface);
    out.color = q.color;
    out.uv = float2(0.0);
    return out;
}

fragment float4 quad_fs(VOut in [[stage_in]]) {
    return in.color;
}

vertex VOut glyph_vs(uint vid [[vertex_id]], uint iid [[instance_id]],
                     const device Glyph* glyphs [[buffer(0)]],
                     constant Uniforms& u [[buffer(1)]]) {
    Glyph g = glyphs[iid];
    float2 c = corner(vid);
    VOut out;
    out.position = to_clip(g.rect.xy + c * g.rect.zw, u.surface);
    out.color = g.color;
    out.uv = g.uv.xy + c * g.uv.zw;
    return out;
}

fragment float4 glyph_fs(VOut in [[stage_in]], texture2d<float> atlas [[texture(0)]]) {
    constexpr sampler s(coord::pixel, filter::nearest, address::clamp_to_edge);
    float coverage = atlas.sample(s, in.uv).r;
    return float4(in.color.rgb, in.color.a * coverage);
}
