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
    // 90°/270° 要求 uv 的两根轴跟着交换（uv.x 随屏幕 y 变），只靠"两个对角点"的矩形写不出来：
    // position 仍按 corner 插值，只有 uv 改用 corner.yx。flags.x 非零即交换。
    // 这一整槽 16 字节是 cbuffer 对齐要求下的自然位置，与 Rust 侧 QuadConstants.swap_uv 一一对应。
    uint4 flags;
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
    output.uv = lerp(tile_uv.xy, tile_uv.zw, flags.x != 0 ? corner.yx : corner);
    return output;
}

float3 srgb_to_linear(float3 x)
{
    return x <= 0.04045 ? x / 12.92 : pow((x + 0.055) / 1.055, 2.4);
}

// ST 2084 输出绝对亮度，单位为 nit。先解码，再把 BT.2020 原色转为 BT.709。
float3 pq_nits(float3 code)
{
    float3 v = pow(saturate(code), 32.0 / 2523.0);
    return 10000.0 * pow(max(v - 3424.0 / 4096.0, 0.0) /
        (2413.0 / 128.0 - (2392.0 / 128.0) * v), 16384.0 / 2610.0);
}

float3 encode_sdr(float3 rgb)
{
    float3 sdr = saturate(rgb);
    return sdr <= 0.0031308 ? 12.92 * sdr : 1.055 * pow(sdr, 1.0 / 2.4) - 0.055;
}

// BT.2100 HLG 逆 OETF 将信号还原为场景光，OOTF 再按场景亮度给出显示光。
float3 hlg_nits(float3 code, float peak)
{
    float3 scene = code <= 0.5 ? code * code / 3.0 :
        (exp((code - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
    float y = dot(scene, float3(0.2627, 0.6780, 0.0593));
    float gamma = max(1.0, 1.2 + 0.42 * log10(peak / 1000.0));
    return scene * (peak * pow(max(y, 1e-10), gamma - 1.0));
}

float4 PSMain(VertexOutput input) : SV_Target
{
    float4 pixel = test_texture.Sample(linear_sampler, input.uv);
    // flags.y 依次表示 sRGB、PQ、HLG、Display P3，flags.z 表示线性 scRGB 输出。普通 SDR 路径直接返回。
    if ((flags.y | flags.z) == 0 || pixel.a == 0.0)
        return pixel;
    float3 code = saturate(pixel.rgb / pixel.a);
    float white = asfloat(flags.z);
    float peak = flags.z != 0 ? asfloat(flags.w) : 1000.0;
    if (flags.y == 0)
        return float4(srgb_to_linear(code) * (white * pixel.a), pixel.a);
    if (flags.y == 3)
    {
        float3 p3 = mul(float3x3(
            1.224940, -0.224940, 0.0,
            -0.042057, 1.042057, 0.0,
            -0.019638, -0.078636, 1.098274), srgb_to_linear(code));
        return float4((flags.z != 0 ? p3 * white : encode_sdr(p3)) * pixel.a, pixel.a);
    }
    float3 nits = flags.y == 2 ? hlg_nits(code, peak) : pq_nits(code);
    float3 rgb = mul(float3x3(
        1.660491, -0.587641, -0.072850,
        -0.124550, 1.132900, -0.008349,
        -0.018151, -0.100579, 1.118730), nits);
    // scRGB 允许负分量和超过参考白的高光，不能在此钳位。
    float luminance = dot(nits, float3(0.2627, 0.6780, 0.0593));
    if (flags.z != 0)
    {
        // PQ 保留绝对亮度至峰值的 75%，在其上平滑压缩到目标峰值。
        // HLG 的显示光已按目标峰值计算，无需再次压缩。
        float knee = peak * 0.75;
        if (flags.y == 1 && peak < 10000.0 && luminance > knee)
        {
            float range = peak - knee;
            float excess = luminance - knee;
            rgb *= (knee + range * excess / (range + excess)) / luminance;
        }
        return float4(rgb * (pixel.a / 80.0), pixel.a);
    }
    float3 encoded = encode_sdr(rgb / (100.0 + luminance));
    return float4(encoded * pixel.a, pixel.a);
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
    // 与单图路径的 flags.x 同义：非零时 uv 改用 corner.yx。放在 slice 之后已有的
    // 16 字节对齐空位里，所以元素步长仍是 48 字节，Rust 侧 TileInstance 同步这个字段。
    uint swap_uv;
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
    output.uv = lerp(tile.tile_uv.xy, tile.tile_uv.zw, tile.swap_uv != 0 ? corner.yx : corner);
    output.slice = tile.slice;
    return output;
}

// slice 是整数值，纹理数组按 floor(z) 取层，因此转成 float 不会漂移到相邻槽位。
float4 PSTile(TileArrayOutput input) : SV_Target
{
    return tile_atlas.Sample(linear_sampler, float3(input.uv, (float)input.slice));
}

// ---- 透明棋盘背景 ----
// 全屏三角形 + 逐像素取模：格子恒为屏幕空间的 checker_cell_px 物理像素（按显示器分辨率与 DPI
// 自动选档，1080p@100% 为 32 px、4K@175% 为 60 px），原点钉在客户区左上角，既不随图片缩放改大小，
// 也不随平移改相位——棋盘只回答"这块是透明的"，不跟着视图跑、不喧宾夺主。
// 常量缓冲只携带格宽和输出色彩空间，默认格宽与 src/checker.rs
// 双向断言（checker::tests::hlsl_constants_match_rust），改一边即红。
// 不用纹理、不用 SRV/Sampler，也不写 t0：图像与瓦片照常在其上混合，绑定顺序不变。

#define CHECKER_DEFAULT_CELL_PX 32
#define CHECKER_DARK_LEVEL 0.14901961
#define CHECKER_LIGHT_LEVEL 0.18039216

cbuffer CheckerParams : register(b0)
{
    float checker_cell_px;
    float checker_scrgb;
    float2 checker_pad;
};

struct CheckerInput
{
    float4 position : SV_Position;
};

// SV_Position 是像素中心（x+0.5, y+0.5），逐像素直接按屏幕坐标除以格宽取 floor，
// 与 CPU 参考实现逐位一致，插值精度不参与判定。
float4 PSChecker(CheckerInput input) : SV_Target
{
    // 未绑定常量缓冲时（例如离线单元回读探针）checker_cell_px 读出 0，自动回退默认 32 像素格宽。
    const float cell = checker_cell_px >= 1.0 ? checker_cell_px : CHECKER_DEFAULT_CELL_PX;
    // 两轴格号相加后取模 2：负余数与 0 同样判为亮格，公式不依赖坐标符号。
    float phase = fmod(floor(input.position.x / cell) + floor(input.position.y / cell), 2.0);
    float level = phase != 0.0 ? CHECKER_LIGHT_LEVEL : CHECKER_DARK_LEVEL;
    if (checker_scrgb != 0.0) level = srgb_to_linear(level.xxx).x * checker_scrgb;
    return float4(level, level, level, 1.0);
}
