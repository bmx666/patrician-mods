// Per-draw data (Geometry) arrives as instance attributes, so a run of draws is one instanced draw call. The vertex
// shader passes it on unchanged and without interpolation; every pixel shader entry first copies it into the globals.
struct Instance {
    float4 destination : DESTINATION;
    float4 source_uv : SOURCE_UV;
    float2 output_size : OUTPUT_SIZE;
    float2 source_origin : SOURCE_ORIGIN;
    uint color_key : COLOR_KEY;
    uint fixed_sampling : FIXED_SAMPLING;
    uint2 fixed_origin : FIXED_ORIGIN;
    uint2 fixed_step : FIXED_STEP;
    float2 fractional_step : FRACTIONAL_STEP;
    float4 modulation_color : MODULATION_COLOR;
    int4 clip : CLIP;
};
struct Vertex {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
    nointerpolation float4 destination : DESTINATION;
    nointerpolation float4 source_uv : SOURCE_UV;
    nointerpolation float2 source_origin : SOURCE_ORIGIN;
    nointerpolation uint color_key : COLOR_KEY;
    nointerpolation uint fixed_sampling : FIXED_SAMPLING;
    nointerpolation uint2 fixed_origin : FIXED_ORIGIN;
    nointerpolation uint2 fixed_step : FIXED_STEP;
    nointerpolation float2 fractional_step : FRACTIONAL_STEP;
    nointerpolation float4 modulation_color : MODULATION_COLOR;
    nointerpolation int4 clip : CLIP;
};
static float4 destination;
static float4 source_uv;
static float2 source_origin;
static uint color_key;
static uint fixed_sampling;
static uint2 fixed_origin;
static uint2 fixed_step;
static float2 fractional_step;
static float4 modulation_color;
// Draws of one call may have different clips; each keeps the pixels inside its own, as a scissor would.
void load_draw(Vertex input) {
    int2 pixel = int2(input.position.xy);
    if (any(pixel < input.clip.xy) || any(pixel >= input.clip.zw)) discard;
    destination = input.destination;
    source_uv = input.source_uv;
    source_origin = input.source_origin;
    color_key = input.color_key;
    fixed_sampling = input.fixed_sampling;
    fixed_origin = input.fixed_origin;
    fixed_step = input.fixed_step;
    fractional_step = input.fractional_step;
    modulation_color = input.modulation_color;
}
Vertex vertex_main(uint id : SV_VertexID, Instance draw) {
    static const float2 corners[6] = {
        float2(0, 0), float2(1, 0), float2(0, 1),
        float2(0, 1), float2(1, 0), float2(1, 1)
    };
    float2 corner = corners[id];
    float2 pixel = lerp(draw.destination.xy, draw.destination.zw, corner);
    Vertex result;
    result.position = float4(pixel.x / draw.output_size.x * 2 - 1,
                             1 - pixel.y / draw.output_size.y * 2, 0, 1);
    result.uv = lerp(draw.source_uv.xy, draw.source_uv.zw, corner);
    result.destination = draw.destination;
    result.source_uv = draw.source_uv;
    result.source_origin = draw.source_origin;
    result.color_key = draw.color_key;
    result.fixed_sampling = draw.fixed_sampling;
    result.fixed_origin = draw.fixed_origin;
    result.fixed_step = draw.fixed_step;
    result.fractional_step = draw.fractional_step;
    result.modulation_color = draw.modulation_color;
    result.clip = draw.clip;
    return result;
}
Texture2D source_texture : register(t0);
Texture2D<uint> index_texture : register(t1);
Texture2D palette_texture : register(t2);
Texture2D background_texture : register(t3);
Texture2D<uint> alpha_mask_texture : register(t4);
SamplerState source_sampler : register(s0);
SamplerState present_sampler : register(s1);
float4 modulate_color(float4 color) {
    return color * modulation_color;
}
float4 sample_pixel(Vertex input) {
    if (fixed_sampling == 3) {
        uint2 position = fixed_origin + uint2(floor(input.position.xy) - source_origin) * fixed_step;
        uint2 pixel = position >> 15;
        int2 weight = int2(position & 32767);
        uint width, height;
        source_texture.GetDimensions(width, height);
        uint2 adjacent = min(pixel + 1, uint2(width - 1, height - 1));
        int4 a = int4(round(source_texture.Load(int3(pixel, 0)) * 255));
        int4 b = int4(round(source_texture.Load(int3(pixel.x, adjacent.y, 0)) * 255));
        int4 c = int4(round(source_texture.Load(int3(adjacent.x, pixel.y, 0)) * 255));
        int4 d = int4(round(source_texture.Load(int3(adjacent, 0)) * 255));
        // Match the MMX filter's intermediate truncation before multiplication.
        int4 left = (a << 6) + (((b - a) * weight.y) >> 9);
        int4 right = (c << 6) + (((d - c) * weight.y) >> 9);
        return float4(((left >> 1) + (((right - left) * weight.x) >> 16)) >> 5) / 255.0;
    }
    if (fixed_sampling == 1) {
        uint2 pixel = fixed_origin + ((uint2(floor(input.position.xy) - destination.xy) * fixed_step + (fixed_step >> 1)) >> 16);
        return source_texture.Load(int3(pixel, 0));
    }
    if (fixed_sampling == 2) {
        float2 pixel_center = floor(input.position.xy) + 0.5;
        float2 relative = max(pixel_center - destination.xy, 0.0);
        uint2 pixel = uint2(floor(source_origin + relative * fractional_step));
        return source_texture.Load(int3(pixel, 0));
    }
    if (fixed_sampling == 4) {
        uint width, height;
        source_texture.GetDimensions(width, height);
        float2 size = float2(width, height);
        float2 texel = input.uv * size;
        float2 seam = floor(texel + 0.5);
        texel = seam + clamp((texel - seam) / max(fwidth(texel), 1e-5), -0.5, 0.5);
        // Never blend in texels outside the source rectangle.
        texel = clamp(texel, source_uv.xy * size + 0.5, source_uv.zw * size - 0.5);
        return source_texture.SampleLevel(present_sampler, texel / size, 0);
    }
    return source_texture.Sample(source_sampler, input.uv);
}
float4 pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    return modulate_color(sample_pixel(input));
}
bool matches_key(float4 color) {
    uint4 channels = uint4(round(saturate(color) * 255));
    uint packed = (channels.a << 24) | (channels.r << 16) | (channels.g << 8) | channels.b;
    return packed == (color_key & 0xffffff);
}
float4 keyed_pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    float4 color = sample_pixel(input);
    if (matches_key(color)) discard;
    return modulate_color(color);
}
float4 alpha_blend(float4 color, Vertex input) {
    // The original scales every channel by the constant color with (source * constant) >> 8, which is also the
    // (source * 255) >> 8 it applies for opaque white.
    int4 source = int4(round(saturate(color) * 255));
    int4 tint = int4(round(saturate(modulation_color) * 255));
    int4 background = int4(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0))) * 255));
    source = (source * tint) >> 8;
    int4 product = (source - background) * source.a;
    product = (product << 16) >> 16;
    return float4((background + (product >> 8)) & 255) / 255.0;
}
float4 alpha_pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    return alpha_blend(sample_pixel(input), input);
}
float4 additive_blend(float4 color, Vertex input) {
    int4 source = int4(round(saturate(color) * 255));
    int4 background = int4(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0))) * 255));
    return float4(min(source.rgb + background.rgb, int3(255, 255, 255)), 255) / 255.0;
}
float4 additive_pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    return additive_blend(sample_pixel(input), input);
}
float4 additive_modulated_blend(float4 color, Vertex input) {
    int3 source = int3(round(saturate(color.rgb) * 255));
    int3 tint = int3(round(saturate(modulation_color.rgb) * 255));
    int3 background = int3(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0)).rgb) * 255));
    source = (source * tint) >> 8;
    return float4(min(source + background, int3(255, 255, 255)), 255) / 255.0;
}
float4 additive_modulated_pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    return additive_modulated_blend(sample_pixel(input), input);
}
float4 multiply_blend(float4 color, Vertex input) {
    int4 source = int4(round(saturate(color) * 255));
    int4 background = int4(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0))) * 255));
    return float4((source * background) >> 8) / 255.0;
}
float4 multiply_pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    return multiply_blend(sample_pixel(input), input);
}
float4 multiply_modulated_blend(float4 color, Vertex input) {
    int4 source = int4(round(saturate(color) * 255));
    int4 tint = int4(round(saturate(modulation_color) * 255));
    int4 background = int4(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0))) * 255));
    source = (source * tint) >> 8;
    return float4((source * background) >> 8) / 255.0;
}
float4 multiply_modulated_pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    return multiply_modulated_blend(sample_pixel(input), input);
}
float4 multiply2_pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    // The original doubled multiply ignores the constant color.
    int4 source = int4(round(saturate(sample_pixel(input)) * 255));
    int4 background = int4(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0))) * 255));
    return float4(min((source * background * 2) >> 8, 255)) / 255.0;
}
float4 fill_alpha_pixel_main(Vertex input) : SV_Target {
    load_draw(input);
    int3 source = int3(round(saturate(sample_pixel(input).rgb) * 255));
    int alpha = int(round(saturate(modulation_color.a) * 255));
    int3 background = int3(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0)).rgb) * 255));
    return float4(((source * alpha) >> 8) + ((background * (255 - alpha)) >> 8), 255) / 255.0;
}
uint2 indexed_pixel(Vertex input) {
    uint width, height;
    index_texture.GetDimensions(width, height);
    uint2 pixel = uint2(input.uv * float2(width, height));
    if (fixed_sampling == 1)
        pixel = fixed_origin + ((uint2(floor(input.position.xy) - destination.xy) * fixed_step + (fixed_step >> 1)) >> 16);
    else if (fixed_sampling == 2)
        pixel = uint2(floor(source_origin + max(floor(input.position.xy) + 0.5 - destination.xy, 0.0) * fractional_step));
    return min(pixel, uint2(width - 1, height - 1));
}
float4 sample_indexed(Vertex input) {
    uint2 pixel = indexed_pixel(input);
    uint index = index_texture.Load(int3(pixel, 0));
    return palette_texture.Load(int3(index, 0, 0));
}
float4 indexed_main(Vertex input) : SV_Target {
    load_draw(input);
    return modulate_color(sample_indexed(input));
}
float4 keyed_indexed_main(Vertex input) : SV_Target {
    load_draw(input);
    float4 color = sample_indexed(input);
    if (matches_key(color)) discard;
    return modulate_color(color);
}
float4 alpha_indexed_main(Vertex input) : SV_Target {
    load_draw(input);
    float4 color = sample_indexed(input);
    // Palette entries with the color key's RGB stay transparent whatever their alpha.
    uint3 channels = uint3(round(saturate(color.rgb) * 255));
    if (color_key != 0xffffffff && ((channels.r << 16) | (channels.g << 8) | channels.b) == (color_key & 0xffffff))
        discard;
    return alpha_blend(color, input);
}
float4 multiply_indexed_main(Vertex input) : SV_Target {
    load_draw(input);
    int4 source = int4(round(saturate(sample_indexed(input)) * 255));
    int4 background = int4(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0))) * 255));
    return float4((source * background) >> 8) / 255.0;
}
float4 multiply_modulated_indexed_main(Vertex input) : SV_Target {
    load_draw(input);
    int4 source = int4(round(saturate(sample_indexed(input)) * 255));
    int4 tint = int4(round(saturate(modulation_color) * 255));
    int4 background = int4(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0))) * 255));
    source = (source * tint) >> 8;
    return float4((source * background) >> 8) / 255.0;
}
float4 additive_indexed_main(Vertex input) : SV_Target {
    load_draw(input);
    return additive_blend(sample_indexed(input), input);
}
float4 additive_modulated_indexed_main(Vertex input) : SV_Target {
    load_draw(input);
    return additive_modulated_blend(sample_indexed(input), input);
}
float4 alpha_mask_blend(float4 color, uint mask_alpha, Vertex input) {
    int4 source = int4(round(saturate(color) * 255));
    int4 destination = int4(round(saturate(background_texture.Load(int3(uint2(input.position.xy), 0))) * 255));
    int4 tint = int4(round(saturate(modulation_color) * 255));
    int opacity = (int(mask_alpha) * tint.a) >> 8;
    source.rgb = (source.rgb * tint.rgb) >> 8;
    int4 output_color;
    output_color.rgb = (source.rgb * opacity + destination.rgb * (256 - opacity)) >> 8;
    output_color.a = 255 - ((opacity * (255 - opacity) + 255) >> 8);
    return float4(output_color) / 255.0;
}
float4 alpha_masked_indexed_main(Vertex input) : SV_Target {
    load_draw(input);
    uint2 pixel = indexed_pixel(input);
    uint mask_alpha = alpha_mask_texture.Load(int3(pixel, 0));
    if (mask_alpha == 0) discard;
    uint index = index_texture.Load(int3(pixel, 0));
    return alpha_mask_blend(palette_texture.Load(int3(index, 0, 0)), mask_alpha, input);
}
// Source colors for the hardware blend states, which combine them with the target in place of a background copy.
int4 tinted(float4 color) {
    return (int4(round(saturate(color) * 255)) * int4(round(saturate(modulation_color) * 255))) >> 8;
}
float4 plain_source_main(Vertex input) : SV_Target {
    load_draw(input);
    return sample_pixel(input);
}
float4 plain_indexed_source_main(Vertex input) : SV_Target {
    load_draw(input);
    return sample_indexed(input);
}
float4 tinted_source_main(Vertex input) : SV_Target {
    load_draw(input);
    return float4(tinted(sample_pixel(input))) / 255.0;
}
float4 keyed_tinted_indexed_source_main(Vertex input) : SV_Target {
    load_draw(input);
    float4 color = sample_indexed(input);
    uint3 channels = uint3(round(saturate(color.rgb) * 255));
    if (color_key != 0xffffffff && ((channels.r << 16) | (channels.g << 8) | channels.b) == (color_key & 0xffffff))
        discard;
    return float4(tinted(color)) / 255.0;
}
float4 tinted_indexed_source_main(Vertex input) : SV_Target {
    load_draw(input);
    return float4(tinted(sample_indexed(input))) / 255.0;
}
float4 rgb_source_main(Vertex input) : SV_Target {
    load_draw(input);
    return float4(sample_pixel(input).rgb, 1);
}
float4 rgb_indexed_source_main(Vertex input) : SV_Target {
    load_draw(input);
    return float4(sample_indexed(input).rgb, 1);
}
float4 tinted_rgb_source_main(Vertex input) : SV_Target {
    load_draw(input);
    return float4(float3(tinted(sample_pixel(input)).rgb) / 255.0, 1);
}
float4 tinted_rgb_indexed_source_main(Vertex input) : SV_Target {
    load_draw(input);
    return float4(float3(tinted(sample_indexed(input)).rgb) / 255.0, 1);
}
float4 masked_source_main(Vertex input) : SV_Target {
    load_draw(input);
    uint2 pixel = indexed_pixel(input);
    uint mask_alpha = alpha_mask_texture.Load(int3(pixel, 0));
    if (mask_alpha == 0) discard;
    uint index = index_texture.Load(int3(pixel, 0));
    int4 tint = int4(round(saturate(modulation_color) * 255));
    int3 source = (int3(round(saturate(palette_texture.Load(int3(index, 0, 0)).rgb) * 255)) * tint.rgb) >> 8;
    return float4(float3(source) / 255.0, float((int(mask_alpha) * tint.a) >> 8) / 255.0);
}
