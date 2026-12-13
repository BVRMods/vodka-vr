// CS_Composite of the title's depth of field (`crates/larp-gpu/src/dof.rs`), for VR only: the picture
// the composite blends toward its blurred copy, written through unblended. The depth of field's blur
// does not follow the eyes, so in a headset what is near the camera blurs while one looks straight at
// it (`docs/vr.md`).
//
// The translation's interface: user data b0 space0 8 dwords [4: root parameter 0 table, 5: root
// parameter 1 table, 6: Other(260)]; raw SRVs t252, t253 space1; immediate samplers s0..s2. This reads
// dwords 5 and 6, t252 and s0.
//
// Root parameter 1's table, as the console program reads it (byte offsets): 0x60 the sharp picture
// (t80), 0xa0 the list of tiles (u11, one dword per thread group: x in its low 16 bits, y in its high,
// in pairs of pixels), 0xc0 the output (u7), 0x100 the constants whose row 1, z and w, are one over the
// output's size (b9). Its other entries (the lens, depth, mask and blurred copies) are not read.
#include "../replace/view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; }
ByteAddressBuffer table_lists : register(t252, space1);
SamplerState linear_clamp : register(s0, space0);

// The heap slot of the view at byte `b` of the table at `ud` (README, "Descriptors").
uint table_slot(uint table, uint b)
{
    return min(table_lists.Load(min(((table + b) >> 5u) << 2u, 2147483584u)), NULL_SLOT);
}

// A constant view of a table: its row `row` (README, "Descriptors").
float4 table_cbv(uint e, uint row)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    return asfloat(b.Load4((placed ? (e << 4u) : 0u) + (row << 4u)));
}

// The console's v_mul_legacy_f32: zero when either factor is.
float mul_legacy(float a, float b) { return (a == 0.0f || b == 0.0f) ? 0.0f : a * b; }

[numthreads(16, 16, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID)
{
    uint table = ud[1].y;
    RWBuffer<float4> tiles = ResourceDescriptorHeap[table_slot(table, 0xa0u)];
    uint tile = WaveReadLaneFirst(asuint(tiles[min(group.x + ud[1].z, 134217727u)].x));
    uint2 pixel = uint2(((tile << 1u) & 0x1fffeu) + thread.x, (((tile >> 16u) & 0xffffu) << 1u) + thread.y);

    float4 size = table_cbv(table_lists.Load(min(((table + 0x100u) >> 5u) << 2u, 2147483584u)), 1u);
    float2 uv = float2(mul_legacy(size.z, float(pixel.x) + 0.5f), mul_legacy(size.w, float(pixel.y) + 0.5f));

    Texture2D<float4> sharp = ResourceDescriptorHeap[table_slot(table, 0x60u)];
    RWTexture2D<float4> output = ResourceDescriptorHeap[table_slot(table, 0xc0u)];
    output[pixel] = float4(sharp.SampleLevel(linear_clamp, uv, 0.0f).xyz, 1.0f);
}
