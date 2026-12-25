// Turns a captured picture into the two planes of an NV12 video picture
// (BT.709, 16-235). build.rs compiles this; the exe contains only the result.

cbuffer Map : register(b0) {
    float2 scale;  // captured pixels per video pixel
    float2 offset; // captured position of the video's top left corner
    float2 low;    // centres of the first and last captured pixel that may
    float2 high;   // be used, so that nothing outside the area leaks in
    float2 texel;  // 1 / size of the captured texture
    float sharp;   // 1: every captured pixel has a colour sample of its own
    float unused;
};
Texture2D<float4> captured : register(t0);
SamplerState pick : register(s0);

float3 color_at(float2 video) {
    return captured.SampleLevel(pick, clamp(video * scale + offset, low, high) * texel, 0).rgb;
}

float brightness(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

float4 corner(uint id : SV_VertexID) : SV_Position {
    // One triangle that covers the whole target.
    return float4(id == 1 ? 3 : -1, id == 2 ? -3 : 1, 0, 1);
}

float luma(float4 at : SV_Position) : SV_Target {
    return (16 + 219 * brightness(color_at(at.xy))) / 255;
}

float2 chroma(float4 at : SV_Position) : SV_Target {
    // H.264 places a colour sample on the left pixel column, between two rows.
    float2 left = at.xy * 2 - float2(0.5, 0);
    float3 c;
    if (sharp > 0.5) {
        c = color_at(left - float2(0, 0.5));
    } else {
        // Dark pixels count more: a colour that spills over a dark background
        // is a glowing outline, while a slightly paler edge goes unnoticed.
        float3 sum = 0;
        float total = 0;
        for (int x = -1; x <= 1; x++) {
            for (int y = 0; y <= 1; y++) {
                float3 p = color_at(left + float2(x, y - 0.5));
                float w = (2 - abs(x)) * (1 - 0.7 * max(p.r, max(p.g, p.b)));
                sum += p * w;
                total += w;
            }
        }
        c = sum / total;
    }
    float y = brightness(c);
    return (128 + 224 * float2((c.b - y) / 1.8556, (c.r - y) / 1.5748)) / 255;
}
