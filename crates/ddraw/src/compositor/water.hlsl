Buffer<int4> water_tiles : register(t0);
Texture2D source_texture : register(t1);
Texture2D<uint> height_texture : register(t2);
Texture2D<uint> order_texture : register(t3);
Texture2D<uint2> state_texture : register(t4);
cbuffer Water : register(b0) {
    int4 area;      // written pixels, surface coordinates (left, top, right, bottom)
    int4 limit;     // clamp size of displaced reads
    int4 output;    // render target origin in surface coordinates and its size
};
struct WaterVertex { float4 position : SV_Position; nointerpolation uint tile : TILE; };
WaterVertex water_vertex(uint id : SV_VertexID) {
    static const float2 corners[6] = {
        float2(0, 0), float2(1, 0), float2(0, 1),
        float2(0, 1), float2(1, 0), float2(1, 1)
    };
    WaterVertex result;
    result.tile = id / 6;
    int4 tile = water_tiles.Load(int(result.tile));
    float2 pixel = lerp(float2(tile.xy), float2(tile.zw), corners[id % 6]) - float2(output.xy);
    result.position = float4(pixel.x / output.z * 2 - 1, 1 - pixel.y / output.w * 2, 0, 1);
    return result;
}
int2 surface_pixel(WaterVertex input) { return int2(input.position.xy) + output.xy; }
uint write_order(WaterVertex input) {
    int4 tile = water_tiles.Load(int(input.tile));
    int2 pixel = surface_pixel(input);
    return input.tile * 64 + uint(pixel.y - tile.y) * 8 + uint(pixel.x - tile.x) + 1;
}
uint water_order(WaterVertex input) : SV_Target { return write_order(input); }
uint pack_function(int a, uint low, uint high, uint final) {
    return uint(clamp(a, -256, 256) + 256) | (low << 10) | (high << 18) | (final << 26);
}
uint2 water_start(WaterVertex input) : SV_Target {
    int2 pixel = surface_pixel(input);
    int2 local = pixel - area.xy;
    int height = int(height_texture.Load(int3(local, 0)));
    int dx = int(height_texture.Load(int3(local.x + 1, local.y, 0))) - height;
    int dy = int(height_texture.Load(int3(local.x, local.y + 1, 0))) - height;
    int2 shift = int2(((dx + ((dx >> 31) & 3)) >> 2) * 2, (dy + ((dy >> 31) & 1)) >> 1);
    int2 read = clamp(pixel + shift, int2(0, 0), limit.xy - 1);
    uint read_order = all(read >= area.xy) && all(read < area.zw) ? order_texture.Load(int3(read - area.xy, 0)) : 0;
    uint earlier = read_order != 0 && read_order < write_order(input) ? 1 : 0;
    return uint2(uint(read.x) | (uint(read.y) << 16), pack_function(dy, 0, 255, 1 - earlier));
}
uint2 water_jump(WaterVertex input) : SV_Target {
    uint2 state = state_texture.Load(int3(surface_pixel(input) - area.xy, 0));
    if (state.y >> 26) return state;
    int2 target = int2(state.x & 0xffff, state.x >> 16);
    uint2 next = state_texture.Load(int3(target - area.xy, 0));
    int a = int(state.y & 1023) - 256, next_a = int(next.y & 1023) - 256;
    int low = int((state.y >> 10) & 255), high = int((state.y >> 18) & 255);
    int next_low = int((next.y >> 10) & 255), next_high = int((next.y >> 18) & 255);
    return uint2(next.x, pack_function(a + next_a, uint(clamp(next_low - a, low, high)),
        uint(clamp(next_high - a, low, high)), next.y >> 26));
}
float4 water_finish(WaterVertex input) : SV_Target {
    uint2 state = state_texture.Load(int3(surface_pixel(input) - area.xy, 0));
    int2 read = int2(state.x & 0xffff, state.x >> 16);
    int a = int(state.y & 1023) - 256;
    int3 color = int3(round(source_texture.Load(int3(read, 0)).rgb * 255)) - a;
    return float4(float3(clamp(color, int((state.y >> 10) & 255), int((state.y >> 18) & 255))) / 255, 0);
}
