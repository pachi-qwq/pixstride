[English](../en/formats.md) | [简体中文](formats.md)

<!-- doc-id: formats; revision: 13; status: active -->

# 支持的格式

## 解码路径

Pixstride 使用三条解码路径，按文件大小和格式选择。

**WIC 单帧路径。** Windows Imaging Component 解码 JPEG、PNG、BMP、静态 WebP、ICO、CUR、
经典 TIFF、AVIF、HEIC 和 HEIF。常规输出为 `GUID_WICPixelFormat32bppPBGRA`，高精度 PNG 使用
16 位 RGBA。JPEG 和 TIFF 按方向标签显示，ICO 取最大帧。系统组件要求见下文。

**Rust 原生路径。** GIF 用内置解码器（`src/image/gif.rs`）。动图 WebP 用 `image-webp`
0.2.5（`src/image/animation/webp.rs`）。APNG 用内置解码器直接读 PNG chunk 流
（`src/image/animation/apng.rs`）。

**大图流式路径。** PNG、JPEG、TIFF 超过 WIC 单帧上限时走行批流式解码
（`src/large/stream.rs`）。解码器按批读行，上传到瓦片金字塔，不在内存中物化整帧。

## 格式明细

| 格式 | 扩展名 | 路径 | 备注 |
|---|---|---|---|
| JPEG | `.jpg`、`.jpeg` | WIC 或流式 | 瓦片路径校正 EXIF 方向，1–8 逐档接受 |
| PNG | `.png` | WIC 或流式 | `.apng` 共用 PNG 属性检查 |
| BMP | `.bmp` | WIC | |
| GIF | `.gif` | Rust 原生 | 海报与动画是不同的内容标签 |
| WebP（静态） | `.webp` | WIC | |
| WebP（动图） | `.webp` | `image-webp` 0.2.5 | 与 GIF 共用动画管线 |
| APNG | `.png`、`.apng` | Rust 原生 | 两种后缀都可播放，隔行和超大动图除外 |
| ICO | `.ico` | WIC | 选最大帧 |
| CUR | `.cur` | WIC | |
| TIFF、BigTIFF | `.tif`、`.tiff` | WIC 或 Rust | 可翻页，各页分别读取方向和尺寸 |
| JPEG XL | `.jxl` | `jxl-oxide` | 静态裸码流和容器 |
| QOI | `.qoi` | `qoi` | RGB 或 RGBA |
| TGA | `.tga` | Rust 原生 | 真彩色、灰度、调色板，支持 RLE |
| SVG | `.svg` | `resvg` | 静态子集，按文档尺寸绘制 |
| 相机 RAW | 见下文 | WIC | 能否显影取决于相机和系统组件 |
| AVIF | `.avif` | WIC | 需要系统 WIC 组件；不进大图流式路径 |
| HEIC / HEIF | `.heic`、`.heif` | WIC | 需要系统 WIC 组件；部分 12 位 PQ HEIC 可用内置的有界回退（见下文）；不进大图流式路径 |

## 超大 JPEG 的方向

超大 JPEG 按解码顺序逐行读取，原生方向随 `StreamSize` 写入磁盘索引。视图层负责旋转和翻转。
以下两项检查验证方向。默认套件
`large::stream::tests::exif_oriented_jpegs_stream_in_decode_order_and_match_the_baked_reference`
（`for code in 1..=8u16`，几何保持原生、像素保持解码序、并与已烘焙方向的静态整帧逐像素相等），
以及门禁步骤 `probe-tile-exif-gpu-readback`（探针
`renderer::d3d11::tests::release_tile_exif_orientation_gpu_readback`，同样 1 到 8 逐档 GPU 回读）。
CHANGELOG 0.2.0 曾写着「方向 2 到 8 在分配前被拒绝」——那句在写下时就已经是假的，本轮删掉。

## 依赖系统组件的格式

AVIF、HEIC、HEIF 出现在文件打开对话框、目录列表和浏览路径里，解码交给系统装的 WIC 编解码
组件。组件缺失时浏览器显示按界面语言给出的可读提示和原始 HRESULT，不崩溃也不静默过滤
（`src/image.rs` 的扩展名准入、`src/image.rs` 的 `wic_open_hint`）。

缺组件有两种实测到的形态，各给各的一句话：系统里没有认领该容器的组件时 WIC 报
`WINCODEC_ERR_COMPONENTNOTFOUND 0x88982F50`（或 `REGDB_E_CLASSNOTREG 0x80040154`），提示会点名
要装的图像扩展；GitHub CI 的 `windows-latest` 镜像没装 HEIF/AVIF 商店包，实测报
`WINCODEC_ERR_COMPONENTINITIALIZEFAILURE 0x88982F8B`（和缺 WebP 组件时同一个码），提示会说
「解码组件未能启动」，给出的动作是安装或重装。这句没有并进「缺少组件」那条：按 SDK 语义这个码
是初始化失败，组件装了但起不来也回它，而验证用的这台机器装了组件、走不到那条分支，没有证据把
原因锁死成一种。原始 HRESULT 两种形态都照旧显示。两种形态都由
`avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec` 的失败分支钉住。

2026-12-19 在一台 Windows 11 build 26300 上实测（装了 `Microsoft.HEIFImageExtension 1.2.70.0`，
`Microsoft.AV1VideoExtension 2.0.35.0` 也在装）：仓库自带的两份合成夹具
`tests/fixtures/formats-avif-64x48.avif` 与 `tests/fixtures/formats-heic-64x48.heic` 都能解出
64x48 的画面，两者拿到的是**同一个组件**——容器 GUID
`{E1E62521-6787-405B-A339-500715B5763F}`、解码器 CLSID
`{E9A4A80A-44FE-4DE4-8971-7150B10A5199}`、友好名 `Microsoft HEIF Decoder`、版本 `1.0.0.0`，
首帧原生像素 GUID `{6FDDC324-4E03-4BFE-B185-3D77768DC90E}`（32bppBGRA），产品再转成
`GUID_WICPixelFormat32bppPBGRA`。也就是说 AVIF 与 HEIC 在这一版系统组件上走同一个 HEIF 家族
容器入口，没有单独的 "AVIF Image Extension" 也能解。

这条实测只说明**这台机器**的组件状态：组件是商店包，按用户安装，未装或 Windows 版本更旧时
同一份文件会走上面那条缺组件提示。该 CLSID 不在 `HKCR\CLSID` 里（商店包按用户注册），
所以拿注册表或 `System32` 文件名枚举来判断"有没有 AVIF 支持"不可靠——`avifil32.dll` 是老的
Audio Video Interleave 解码器，与 AVIF 无关。

取证复跑（2026-12-19 起是 25 步门禁的第 24 步 `probe-avif-heic-wic-codec`；它同时钉两种形状——
装了组件必须交出解码器身份与 `64x48` 可见几何，没装组件必须落在已认账的三种失败码之内）：

```sh
cargo test --locked -- --ignored --exact image::formats_tests::release_avif_heic_wic_codec_probe --nocapture
```

夹具的容器身份与像素判据由三条默认用例守住：`avif_and_heic_fixtures_declare_their_own_containers`、
`avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec`、
`new_format_extensions_are_browsable`；夹具可用
`python -B tests/fixtures/make_avif_heic.py --check` 复核结构与字节。

## 归档格式

识别 ZIP 和 CBZ 归档。归档读取器使用 `rawzip` 0.5.3 和 `flate2` 1.1.10。

## 相机 RAW

可浏览 `.dng`、`.cr2`、`.cr3`、`.nef`、`.nrw`、`.arw`、`.raf`、`.rw2`、`.orf` 和 `.pef`。
如果能从文件中定位内嵌 JPEG，查看器会先显示预览并标明状态。Windows RAW 解码器完成显影后，
查看器再显示显影结果。显影失败时，已有预览仍可查看。没有预览时需要系统能解码该相机的原始数据。
可浏览的后缀不代表已验证该系列的所有机型，也不会自动更改 Windows 文件关联。

## 色彩与显示

常规 WIC 静态图在预乘透明度前尝试将内嵌 ICC 转到 sRGB。配置缺失、损坏或系统不支持时，
沿用解码器输出。常规尺寸的 16 位静态 PNG 保留高精度采样。对于带全范围 RGB `cICP` 标记的 PNG，
查看器能识别 Display P3 和 BT.2100 的 PQ、HLG。含受支持的 Display P3 矩阵型 ICC 的 PNG 也保留宽色域。

> This product includes Gain Map technology under license by Adobe.

常规尺寸的 Google Ultra HDR 1.0 JPEG 可以包含一张 SDR 主图和一张增益图。查看器读取文件头
前 64 KiB 内的 XMP 目录，按主图方向和色彩配置重建 BT.2020 PQ。增益图的压缩数据上限为
16 MiB，解码后上限为 32 MiB。目录不受支持、增益图损坏或内存不足时，查看器保留 SDR 主图。

系统 HEIF 解码器能直接输出 HDR10 时，查看器会检查 AVIF 或 HEIC 主图的编码位深和色彩标记。
支持的 BT.2020 PQ 输入为 10 或 12 位，解码器交付的 RGB 精度为 10 位。不同系统组件的能力可能不同。

测量机（`Microsoft.HEIFImageExtension 1.2.70.0`）上，12 位 PQ 样本 `tests/fixtures/pq12.heic`
能被 WIC 打开并识别，但请求 HDR10 的 `CopyPixels` 返回 `0xC00D3E8C`。此时查看器尝试一个
内置的有界回退：仅覆盖带直接图像项的单幅 `heix`/`hvc1`、单 IDR、12 位 4:2:0 全范围、
nclx 9/16/9 的码流，结果写入同一块 16 位 PQ 缓冲。分片（tiles）排列的 HEVC 码流不支持；
单切片并行波前（WPP）码流在尺寸限额内仍可读取，但按 64 像素对齐向上取整后超过可见面积
两倍的尺寸会被拒绝。被接受的图像必须每个 CTB 都成功解出：存在未解出或无法核对区域的
文件按失败报告，不会用填充补齐后发布；此类发布前检查也不能检出一切形式的损坏。可回退
读取的 HEIC 受上述结构和额度限制，而非任意尺寸、任意排布都可读。AVIF、10 位与 SDR
输入不在回退范围内。
回退仍要求系统组件能打开并识别容器；在 WIC HDR10 拷贝成功的机器上，WIC 保持优先。回退
判定码流不适用或无效时，仍按原始 WIC 错误与 HRESULT 报告失败。在测量机上，该回退已用
`tests/fixtures/pq12.heic` 通过入口级测试；取消或源文件变化都不发布像素，显示端行为仍未验证。

另有一个高精度子集覆盖 Display P3 PQ 的 HEIF 图像。它只在以下条件同时成立时生效：WIC 未
提供 HDR10；主图帧以原生 16 位半浮点 RGB（`GUID_WICPixelFormat64bppRGBAHalf`）交付；编码为
10 或 12 位；主图的 nclx 色彩信息恰为 Display P3 原色、PQ 传输特性与 BT.2020 矩阵标记。
此时 WIC 交付线性 scRGB，查看器以 80 nit 白点转为绝对亮度，再转入 BT.2020 PQ，交给现有
HDR 管线。`tests/fixtures/heif-p3-pq.avif` 与 `tests/fixtures/heif-p3-pq.heic` 仅在测量机上
做过解码入口检查，未在物理屏幕上确认过这些数值。带 HLG 标记的 HEIF 仍走普通 SDR 路径。
上文关于 Display P3 与 PQ/HLG `cICP` 的支持针对 PNG，不能套用到 HEIF。

Windows 开启 HDR 且交换链支持 scRGB 时使用浮点输出，按当前显示器的峰值亮度和 SDR 白点调整。
SDR 显示器使用色调映射。动图和大图瓦片仍使用 8 位像素。

## 编码及大小限制

- 查看独立多页 TIFF 时，方向键和翻页键切换页面，Home 和 End 跳到首页和末页。
  在首页向前或末页向后翻时，查看器会打开目录中的相邻文件。
  BigTIFF 支持无压缩或 Deflate 的条带和瓦片，限 8 位或 16 位无符号灰度、交错 RGB 或 RGBA。
- 大图支持静态 16 位 PNG 和 Adam7。Adam7 在构建目录暂存部分扫描行，开始前检查磁盘空间。
  大图 CMYK JPEG 限带 Adobe APP14 的基线 CMYK 或 YCCK。大图 CMYK TIFF 限无压缩或 LZW 的 8 位交错条带。
- 静态 JPEG XL 文件上限为 64 MiB，文件头上限为 2 MiB。交错 TGA 不受支持。
- SVG 限 256 KiB、2,048 个 XML 节点、4,096 像素边长和 16 MiB 画布。支持基本形状、路径、分组和渐变。
  不加载脚本、字体或外部资源。含文本、图片、滤镜、遮罩或裁剪路径的文件会被拒绝。
