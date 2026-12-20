[English](../en/formats.md) | [简体中文](formats.md)

<!-- doc-id: formats; revision: 14; status: active -->

# 支持的格式

Pixstride 按扩展名列出图片，打开时再检查文件内容。即使 Windows 缺少相应的解码器，文件仍会出现在文件夹里。

## 解码路径

文件选择器、文件夹和压缩包都识别下文列出的 28 个图片扩展名，不区分大小写。文件选择器和搜索还接受
`.zip` 和 `.cbz`。

在 Windows 中注册后，Pixstride 会出现在“打开方式”和“默认应用”的候选列表里。
文件关联只涵盖 11 个扩展名，即 `.jpg`、`.jpeg`、`.png`、`.bmp`、`.gif`、`.webp`、`.apng`、`.ico`、`.cur`、
`.tif` 和 `.tiff`。可选的资源管理器右键命令也使用同一份清单。默认应用由你在 Windows 中指定。

大多数静态图由 Windows 图像处理组件（Windows Imaging Component，WIC）整帧解码。
Pixstride 通常使用预乘 Alpha 的 BGRA 像素（`GUID_WICPixelFormat32bppPBGRA`）。
部分格式由内置解码器读取，部分格式可保留更高的像素精度。

默认情况下，整帧解码要求宽和高各不超过 16,384 像素，解码后的像素最多占 256 MiB。
当前选中的 PNG、JPEG 或 TIFF 超过其中一项限制时，Pixstride 可以分批读取图像行，在磁盘上构建分块金字塔。
金字塔按多种分辨率保存同一幅图，每层分成小块。查看器按需上传当前视图所用的分块。预加载会跳过超限图片。

## 格式明细

| 格式 | 扩展名 | 读取方式 |
|---|---|---|
| JPEG | `.jpg`、`.jpeg` | WIC 可整帧读取，也可分批读取。两种方式都按 EXIF 方向显示。 |
| PNG | `.png` | WIC 读取普通静态图。大幅静态图由流式解码器逐行读取。 |
| BMP | `.bmp` | 符合条件的 24 位无压缩文件由 Pixstride 直接读取，其他布局交给 WIC。 |
| GIF | `.gif` | WIC 解码各帧像素，Pixstride 检查文件结构并合成画面。 |
| WebP | `.webp` | 内置解码器读取静态图、动图的海报帧和播放帧。详见 [WebP](#webp)。 |
| APNG | `.png`、`.apng` | WIC 读取默认图像，Pixstride 从 PNG 数据块读取动画帧。 |
| ICO | `.ico` | Pixstride 检查前 64 帧，选出其中面积最大的可读帧，交给 WIC 解码。 |
| CUR | `.cur` | WIC 读取光标图像。 |
| TIFF 和 BigTIFF | `.tif`、`.tiff` | WIC 读取经典 TIFF，Pixstride 直接读取 BigTIFF。每页分别读取尺寸和方向。 |
| JPEG XL | `.jxl` | `jxl-oxide` 支持裸码流和封装在容器里的静态图。 |
| QOI | `.qoi` | `qoi` 支持 RGB 和 RGBA。 |
| TGA | `.tga` | 内置解码器支持真彩色、灰度和索引色图像，也支持游程编码（RLE）。 |
| SVG | `.svg` | `resvg` 按文档尺寸栅格化，支持部分静态元素。 |
| 相机 RAW | [10 个扩展名](#相机-raw) | Pixstride 先查找内嵌 JPEG。完整显影需要 Microsoft Raw Image Extension 支持相应机型。 |
| AVIF | `.avif` | 系统必须装有能打开该图像的 WIC 解码器。 |
| HEIC 和 HEIF | `.heic`、`.heif` | WIC 必须能打开图像，即使用到 [12 位 HEIC 软件解码](#色彩与显示) 也一样。 |

### WebP

读取静态图或动图的海报帧前，Pixstride 在 `src/image.rs` 中选择解码器。
海报帧是播放前显示的静态预览，可能与合成后的动画第 0 帧不同。

- **内置解码器**仅在三个条件同时满足时使用。初次读取的内容标记为 `ImageContent::Static`，
  扩展名是 `.webp`，文件头前 12 字节中偏移 0 处为 `RIFF`、偏移 8 处为 `WEBP`。
  Pixstride 直接返回 `image-webp` 0.2.5 的解码结果，无需安装 WebP 图像扩展。解码失败后也不会再用 WIC 重试。
- 扩展名是 `.webp` 但文件头不匹配时，**WIC** 会按内容识别格式。例如，名为 `photo.webp` 的 PNG 仍可按 PNG 打开。
  WebP 文件用其他可浏览的扩展名时，也可能交给 WIC 读取。这时只有系统安装了能识别
  `GUID_ContainerFormatWebp` 的 WebP 解码器，WIC 才能读取第 0 帧。

播放 WebP 动画要求文件扩展名为 `.webp`。Pixstride 用 `image-webp` 解码各个 `ANMF` 数据块中的帧，
再把它们合成到画布上（`src/image/animation/webp.rs`）。只有测试构建会调用 `wic_webp_probe`，
在系统解码器可用时核对容器类型和帧数。

`all_ten_webp_fixtures_decode_without_touching_wic` 检查静态图和动图的海报帧是否由内置解码器读取。
`mislabeled_webp_falls_back_to_content_sniffing` 检查扩展名为 `.webp` 的 PNG 能否打开。

### 动画限制

动画有两帧或更多帧时，Pixstride 才会启动播放。GIF 首帧（`GifPosterV1`）和播放内容（`GifAnimationV1`）
使用不同的缓存标识。`src/image/gif.rs` 在解码首帧前检查 GIF 文件。APNG 的默认图像可以独立于动画第一帧。
`.png` 和 `.apng` 共用 PNG 属性检查。`src/image/animation/apng.rs` 不播放隔行扫描的 APNG。

GIF、动图 WebP 和 APNG 的播放上限为每个文件 64 MiB、10,000 帧。动画默认最多占用 256 MiB 内存。
GIF 在显示首帧前就会检查文件大小和帧数，元数据另有 4 MiB 上限。
WebP 和 APNG 每帧的压缩数据最多 16 MiB，解码后该帧对应的图像区域最多占
64 MiB。播放所需内存超限时，已经解码成功的预览图仍可显示。

## 超大 JPEG 的方向

分块显示 JPEG 时，EXIF 的 8 种方向都有效。`src/large/stream.rs` 按解码顺序分批读取图像行，
通过 `StreamSize` 把原始尺寸和方向写入磁盘索引。查看器在绘制时旋转或镜像图像。

默认测试 `large::stream::tests::exif_oriented_jpegs_stream_in_decode_order_and_match_the_baked_reference`
用 `for code in 1..=8u16` 逐一核对原始尺寸和行序，再与整帧解码并校正方向的参考图逐像素比较。
`probe-tile-exif-gpu-readback` 步骤运行
`renderer::d3d11::tests::release_tile_exif_orientation_gpu_readback`，
从 GPU 回读像素，检查同样的 8 种方向。

## 依赖系统组件的格式

AVIF、HEIC 和 HEIF 需要系统安装相应的 WIC 解码器，图片也必须符合整帧解码限制。
WIC 打不开文件时，Pixstride 显示原始 HRESULT。`src/image.rs` 中的 `wic_open_hint` 按错误码给出提示。

| WIC 返回值 | 排查方法 |
|---|---|
| `WINCODEC_ERR_COMPONENTNOTFOUND 0x88982F50` 或 `REGDB_E_CLASSNOTREG 0x80040154` | Windows 找不到合适的组件。请安装对应的图像扩展。 |
| `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE 0x88982F8B` | 组件启动失败。请安装或修复扩展。已安装的组件也可能返回这个错误。 |

GitHub Actions 曾在未安装 HEIF/AVIF 商店扩展的 `windows-latest` 环境中返回 `0x88982F8B`。
仅凭这个错误码无法判断是否缺少扩展。

### AVIF 和 HEIC 实测记录

2026-12-19 的测试在一台 Windows 11 电脑（内部版本 26300）上进行。该机已安装 `Microsoft.HEIFImageExtension 1.2.70.0`
和 `Microsoft.AV1VideoExtension 2.0.35.0`。在这台电脑上，`tests/fixtures/formats-avif-64x48.avif`
和 `tests/fixtures/formats-heic-64x48.heic` 由同一个解码器读取，均得到预期的 `64x48` 图像，
无需另装 AVIF 图像扩展。

| 属性 | 两个文件的共同结果 |
|---|---|
| 解码器 | `Microsoft HEIF Decoder`，版本 `1.0.0.0` |
| 容器 GUID | `{E1E62521-6787-405B-A339-500715B5763F}` |
| 解码器 CLSID | `{E9A4A80A-44FE-4DE4-8971-7150B10A5199}` |
| 首帧原生像素格式 | `{6FDDC324-4E03-4BFE-B185-3D77768DC90E}`（32bppBGRA） |
| 转换后的像素格式 | `GUID_WICPixelFormat32bppPBGRA` |

不同用户安装的商店解码器可能不同。测试电脑的 `HKCR\CLSID` 下查不到这个解码器的 CLSID。
查看 `System32` 文件列表也无法判断能否解码 AVIF。`avifil32.dll` 处理的是音频视频交错格式（AVI）。

下面的命令可检查当前用户能用的解码器。`probe-avif-heic-wic-codec` 在 2026-12-19 是 25 项检查中的第 24 项。
解码成功时核对解码器身份和可见尺寸，失败时要求错误码属于上表列出的三种之一。

```sh
cargo test --locked -- --ignored --exact image::formats_tests::release_avif_heic_wic_codec_probe --nocapture
```

用 `python -B tests/fixtures/make_avif_heic.py --check` 校验样本。默认测试分别检查容器签名
（`avif_and_heic_fixtures_declare_their_own_containers`）、解码画面和错误提示
（`avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec`），以及文件列表
（`new_format_extensions_are_browsable`）。

## 归档格式

Pixstride 用 `rawzip` 0.5.3 和 `flate2` 1.1.10 打开 ZIP 和 CBZ 压缩包。
列表只显示未经压缩或用 Deflate 压缩的图片，跳过目录、符号链接和加密条目。每页解压后最多占 128 MiB。

## 相机 RAW

文件列表接受 `.dng`、`.cr2`、`.cr3`、`.nef`、`.nrw`、`.arw`、`.raf`、`.rw2`、`.orf` 和 `.pef`。
完整显影需要 Microsoft Raw Image Extension 提供的 Microsoft Raw Image Decoder，且该扩展须支持相应机型。

找到内嵌 JPEG 时，Pixstride 先显示图片并标明这是预览图。显影成功后，结果会替换预览图。
显影失败时，预览图仍然可见。没有可读的内嵌预览时，只有显影成功后才能看到图片。

## 色彩与显示

对于由 WIC 解码的普通静态图，Pixstride 会尝试按内嵌的 ICC 色彩配置将图像转换到 sRGB，
然后再预乘 Alpha。缺少配置、配置无效或不受支持时，保留解码器输出的颜色。

### PNG 与 Ultra HDR JPEG

普通尺寸的 16 位静态 PNG 保留 16 位 RGBA 样本。全范围 RGB 的 `cICP` 标签可以指定 Display P3、
BT.2100 PQ 或 BT.2100 HLG。对于使用受支持的矩阵型 Display P3 ICC 配置的 PNG，Pixstride 也会保留广色域。

> This product includes Gain Map technology under license by Adobe.

对于普通尺寸的 Google Ultra HDR 1.0 JPEG，Pixstride 从文件前 64 KiB 读取 XMP 目录，
将标准动态范围（SDR）底图与增益图合成，按底图的方向和色彩配置重建 BT.2020 PQ 图像。
增益图压缩后最多 16 MiB，解码后最多 32 MiB。目录结构不受支持、增益图损坏或内存不足时，仍显示 SDR 底图。

### AVIF 和 HEIC

WIC 报告的原生帧格式为 HDR10 或半精度浮点 RGBA 时，Pixstride 会请求 HDR10 输出。
如果 WIC 支持该输出，Pixstride 会检查主图是否采用 10 位或 12 位编码。如果有 `nclx` 色彩信息，
其中的原色必须是 BT.2020，传递函数必须是 PQ。WIC 输出 10 位 RGB。已测的 HLG 样本（`tests/fixtures/heif-hlg.heic`）解码为 SDR。
如果 WIC 能提供 HDR10 输出，而 `nclx` 指定了 HLG 传递函数，Pixstride 会拒绝该图片。

**12 位 HEIC 软件解码**。在上文的测试电脑上，WIC 能识别 `tests/fixtures/pq12.heic`，
但复制 HDR10 像素时，`CopyPixels` 返回 `MF_E_INVALID_FORMAT`（`0xC00D3E8C`）。
只有 WIC 已识别 12 位 HEVC 输入且复制时遇到这个错误，Pixstride 才会尝试内置解码器。
复制成功就使用 WIC 的输出。软件解码不适用于 AVIF、10 位或 SDR 图像，也不能替代缺失的系统解码器。

内置解码器将结果写入同一个 16 位 PQ 缓冲区。输入必须同时满足以下条件。

- 单幅 `heix` 图像，主图直接指向 `hvc1` 图像项，只有一幅 IDR 图像。样本为全范围 12 位 4:2:0，
  `nclx` 值为 9/16/9。
- 输入不超过 8 MiB，可见像素不超过 4,194,304 个。宽和高都是 2 到 8,192 之间的偶数，
  分别向上取整到 64 的倍数后，面积不得超过可见面积的两倍。
- HEVC 码流不能采用分块布局。单切片可以使用波前并行处理（WPP）。在交付像素前，
  解码器必须确认每个编码树块（CTB）都已解码。

只要有区域无法确认已完整解码，Pixstride 就会拒绝整幅图像。这项检查无法发现所有损坏。码流不符合条件或无效时，
Pixstride 报告原来的 WIC 错误和 HRESULT。`tests/fixtures/pq12.heic` 在这台电脑上通过了解码测试。
取消操作或源文件发生变化时，解码器没有交付像素。

**Display P3 PQ**。WIC 不提供 HDR10 输出时，Pixstride 可以使用原生半精度浮点帧
（`GUID_WICPixelFormat64bppRGBAHalf`）。主图须为 10 位或 12 位，`nclx` 须标明全范围和 12/16/9
（Display P3 原色、PQ 传递函数、BT.2020 矩阵）。Pixstride 以 80 尼特为白点，把 WIC 输出的线性 scRGB
换算为绝对亮度，再转换到 BT.2020 PQ。`tests/fixtures/heif-p3-pq.avif` 和
`tests/fixtures/heif-p3-pq.heic` 的实测只覆盖这台电脑的解码输出。上述两组解码测试都没有测量实体屏幕的显示效果。

### 显示输出

开启 Windows HDR 且交换链支持 scRGB 时，Pixstride 根据当前显示器的峰值亮度和 SDR 白电平输出浮点像素。
在 SDR 显示器上，Pixstride 对 HDR 图像做色调映射。动画和大图分块使用 8 位像素。

## 编码及大小限制

- **TIFF 翻页**。单独打开多页 TIFF 时，用方向键或 Page Up、Page Down 翻页，Home 和 End 跳到首页和末页。
  翻过首尾会打开文件夹中相邻的文件。BigTIFF 支持无压缩或 Deflate 压缩的条带和分块，
  样本可用 8 位或 16 位无符号灰度、交错 RGB 或交错 RGBA。
- **大幅静态图**。只有 `.png`、`.jpg`、`.jpeg`、`.tif` 和 `.tiff` 可以流式解码。
  文件须在本地可读，磁盘要有足够空间构建分块金字塔。按每像素 4 字节计算，每行最多 4 MiB。动图 PNG 不支持流式解码。
- **大幅 PNG**。支持 16 位样本和 Adam7 隔行扫描。读取 Adam7 文件时，解码器先检查剩余磁盘空间，
  再把尚未完整的图像行暂存到构建目录。
- **大幅 CMYK 图像**。JPEG 须采用基线 CMYK 或 YCCK 编码并带有 Adobe APP14 标记。
  经典 TIFF 须采用 8 位交错条带，可不压缩或使用 LZW 压缩。
- **JPEG XL 和 TGA**。静态 JPEG XL 输入最多 64 MiB，文件头最多 2 MiB。Pixstride 不支持交错扫描的 TGA。
- **SVG**。文件最多 256 KiB，最多 2,048 个 XML 节点，宽和高各不超过 4,096 像素，画布最多占 16 MiB。
  支持基本形状、路径、分组和渐变。Pixstride 不加载脚本、字体或外部资源。含文字、图像、滤镜、蒙版或裁剪路径的文件会被拒绝。
