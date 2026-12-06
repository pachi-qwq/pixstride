struct VertexOutput
{
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};

VertexOutput VSMain(uint vertex_id : SV_VertexID)
{
    const float2 positions[3] = {
        float2(-1.0, -1.0),
        float2(-1.0, 3.0),
        float2(3.0, -1.0),
    };
    const float2 texcoords[3] = {
        float2(0.0, 1.0),
        float2(0.0, -1.0),
        float2(2.0, 1.0),
    };

    VertexOutput output;
    output.position = float4(positions[vertex_id], 0.0, 1.0);
    output.uv = texcoords[vertex_id];
    return output;
}

Texture2D test_texture : register(t0);
SamplerState linear_sampler : register(s0);

cbuffer TileTransform : register(b0)
{
    float4 destination;
    float4 tile_uv;
};

VertexOutput VSTile(uint vertex_id : SV_VertexID)
{
    const float2 corners[6] = {
        float2(0, 0), float2(1, 0), float2(0, 1),
        float2(0, 1), float2(1, 0), float2(1, 1)
    };
    float2 corner = corners[vertex_id];
    VertexOutput output;
    output.position = float4(lerp(destination.xy, destination.zw, corner), 0, 1);
    output.uv = lerp(tile_uv.xy, tile_uv.zw, corner);
    return output;
}

float4 PSMain(VertexOutput input) : SV_Target
{
    return test_texture.Sample(linear_sampler, input.uv);
}

// ---- Tile 虚拟纹理图集路径 ----
// 一个 generation 一张 Texture2DArray，每帧一次 DrawInstanced；实例数据放在常量缓冲数组里，
// 由 SV_InstanceID 直接索引，避免为实例引入 vertex buffer 的生命周期。
// 单张普通图（poster/GIF/测试图案）仍走 VSMain/VSTile + PSMain，绑定与语义不变。

#define MAX_TILE_INSTANCES 24

Texture2DArray tile_atlas : register(t0);

struct TileInstance
{
    float4 destination; // NDC 矩形：xy 左上、zw 右下
    float4 tile_uv;     // 槽位内的 UV 裁剪框：xy 左上、zw 右下（已按整槽尺寸归一化）
    uint slice;         // Texture2DArray 层号
};

cbuffer TileInstances : register(b0)
{
    TileInstance tiles[MAX_TILE_INSTANCES];
};

struct TileArrayOutput
{
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
    nointerpolation uint slice : TEXCOORD1;
};

TileArrayOutput VSTileArray(uint vertex_id : SV_VertexID, uint instance_id : SV_InstanceID)
{
    const float2 corners[6] = {
        float2(0, 0), float2(1, 0), float2(0, 1),
        float2(0, 1), float2(1, 0), float2(1, 1)
    };
    TileInstance tile = tiles[instance_id];
    float2 corner = corners[vertex_id];

    TileArrayOutput output;
    output.position = float4(lerp(tile.destination.xy, tile.destination.zw, corner), 0, 1);
    output.uv = lerp(tile.tile_uv.xy, tile.tile_uv.zw, corner);
    output.slice = tile.slice;
    return output;
}

// slice 是整数值，纹理数组按 floor(z) 取层，因此转成 float 不会漂移到相邻槽位。
float4 PSTile(TileArrayOutput input) : SV_Target
{
    return tile_atlas.Sample(linear_sampler, float3(input.uv, (float)input.slice));
}

// ---- 透明棋盘背景 ----
// 全屏三角形 + 逐像素取模：格子尺寸恒为 CHECKER_CELL_SCREEN_PX 屏幕像素，不随缩放变化；
// 相位减去视图偏移，因此平移时格子跟着图走。
// 三个常量与 cbuffer 布局与 src/checker.rs 双向断言（checker::tests::hlsl_constants_match_rust），改一边即红。
// 不用纹理、不用 SRV/Sampler，也不写 t0：图像与瓦片照常在其上混合，绑定顺序不变。

#define CHECKER_CELL_SCREEN_PX 32
#define CHECKER_DARK_LEVEL 0.14901961
#define CHECKER_LIGHT_LEVEL 0.18039216

cbuffer CheckerView : register(b1)
{
    float2 checker_offset;   // 对齐到锚点后的视图偏移（屏幕像素）
    float2 checker_reserved; // 补齐到 16 字节的常量缓冲最小粒度
};

struct CheckerInput
{
    float4 position : SV_Position;
};

// SV_Position 是像素中心（x+0.5, y+0.5），因此这里不需要插值出来的坐标：逐像素自己算相位，
// 结果与 CPU 参考可逐位复现，插值精度不参与判定。偏移已在 CPU 侧对齐到 2×格宽的整周期，
// 减去整周期不改变任何格的奇偶，只把这里的输入压回 0 附近，避免巨大 Pan 丢掉 f32 精度。
float4 PSChecker(CheckerInput input) : SV_Target
{
    const float cell = (float)CHECKER_CELL_SCREEN_PX;
    float ix = input.position.x - checker_offset.x;
    float iy = input.position.y - checker_offset.y;
    // floor 保证负相位坐标向下取整；两轴格号相加后取模 2，负余数与 0 同样判为亮格。
    float phase = fmod(floor(ix / cell) + floor(iy / cell), 2.0);
    float level = phase != 0.0 ? CHECKER_LIGHT_LEVEL : CHECKER_DARK_LEVEL;
    return float4(level, level, level, 1.0);
}
