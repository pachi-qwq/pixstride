[English](../en/formats.md) | [简体中文](formats.md)

<!-- doc-id: formats; revision: 6; status: active -->

# 支持的格式

## 解码路径

Pixstride 使用三条解码路径，按文件大小和格式选择。

**WIC 单帧路径。** JPEG、PNG、BMP、静态 WebP、ICO、CUR、TIFF、AVIF、HEIC、HEIF 走
Windows Imaging Component。解码器产出 `GUID_WICPixelFormat32bppPBGRA` 像素。Pixstride 在解码后
按 EXIF 方向校正 JPEG。ICO 选目录中最大的帧。多页 TIFF 使用第一页。AVIF/HEIC/HEIF 依赖系统里装的
WIC 编解码组件，见下一节。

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
| APNG | `.apng` | Rust 原生 | 扩展名为 `.png` 时只显示静态默认图 |
| ICO | `.ico` | WIC | 选最大帧 |
| CUR | `.cur` | WIC | |
| TIFF | `.tif`、`.tiff` | WIC 或流式 | 仅读取第一页。流式解码支持经典 TIFF，拒绝 BigTIFF。 |
| AVIF | `.avif` | WIC | 需要系统 WIC 组件；不进大图流式路径 |
| HEIC / HEIF | `.heic`、`.heif` | WIC | 需要系统 WIC 组件；不进大图流式路径 |

## 超大 JPEG 的方向

超大 JPEG 的方向不是被拒掉的：条带行来源永远按解码序交付，原生方向随 `StreamSize` 进磁盘索引，
画面转向在视图层复合。这条有两处锚点——默认套件
`large::stream::tests::exif_oriented_jpegs_stream_in_decode_order_and_match_the_baked_reference`
（`for code in 1..=8u16`，几何保持原生、像素保持解码序、并与已烘焙方向的静态整帧逐像素相等），
以及门禁步骤 `probe-tile-exif-gpu-readback`（探针
`renderer::d3d11::tests::release_tile_exif_orientation_gpu_readback`，同样 1 到 8 逐档 GPU 回读）。
CHANGELOG 0.2.0 曾写着「方向 2 到 8 在分配前被拒绝」——那句在写下时就已经是假的，本轮删掉。

## 依赖系统组件的格式

AVIF、HEIC、HEIF 出现在文件打开对话框、目录列表和浏览路径里，解码交给系统装的 WIC 编解码
组件。组件缺失时浏览器显示按界面语言给出的可读提示和原始 HRESULT，不崩溃也不静默过滤
（`src/image.rs:538` 的扩展名准入、`src/image.rs:460` 的 `wic_open_hint`）。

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

识别 ZIP 和 CBZ 归档。归档读取器使用 `rawzip` 0.5.3 和 `flate2` 1.1.10
（`Cargo.toml:13-16`）。

## 已知缺口

以下编码变体与配置未验证，列为未测试。

- 部分 PNG 隔行扫描方式与颜色类型。
- 部分 JPEG 子采样模式与渐进扫描。
- 部分 TIFF 压缩方式。
- ICC 色彩配置。
- HDR 图像。
