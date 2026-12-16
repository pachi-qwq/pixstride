[English](../en/formats.md) | [简体中文](formats.md)

<!-- doc-id: formats; revision: 1; status: active -->

# 支持的格式

## 解码路径

Pixstride 使用三条解码路径，按文件大小和格式选择。

**WIC 单帧路径。** JPEG、PNG、BMP、静态 WebP、ICO、CUR、TIFF 走 Windows Imaging
Component。解码器产出 `GUID_WICPixelFormat32bppPBGRA` 像素。EXIF 方向在解码后应用。
ICO 选目录中最大的帧而非第一个条目。多页 TIFF 使用第一页。

**Rust 原生路径。** GIF 用内置解码器（`src/image/gif.rs`）。动图 WebP 用 `image-webp`
0.2.5（`src/image/animation/webp.rs`）。APNG 用内置解码器直接读 PNG chunk 流
（`src/image/animation/apng.rs`）。

**大图流式路径。** PNG、JPEG、TIFF 超过 WIC 单帧上限时走行批流式解码
（`src/large/stream.rs`）。解码器按批读行，上传到瓦片金字塔，不在内存中物化整帧。

## 格式明细

| 格式 | 扩展名 | 路径 | 备注 |
|---|---|---|---|
| JPEG | `.jpg`、`.jpeg` | WIC 或流式 | 瓦片路径校正 EXIF 方向 |
| PNG | `.png` | WIC 或流式 | `.apng` 共用 PNG 属性检查 |
| BMP | `.bmp` | WIC | |
| GIF | `.gif` | Rust 原生 | 海报与动画是不同的内容标签 |
| WebP（静态） | `.webp` | WIC | |
| WebP（动图） | `.webp` | `image-webp` 0.2.5 | 与 GIF 共用动画管线 |
| APNG | `.png`、`.apng` | Rust 原生 | `.apng` 扩展名强制走动画路径 |
| ICO | `.ico` | WIC | 选最大帧 |
| CUR | `.cur` | WIC | |
| TIFF | `.tif`、`.tiff` | WIC 或流式 | 仅第一页；支持 BigTIFF |

## 可见但不能解码的格式

AVIF、HEIC、HEIF 出现在文件打开对话框和目录列表中。系统 WIC 编解码器缺失时，浏览器
显示可读的中文提示和原始 HRESULT，不崩溃也不静默过滤。文件不解码
（`src/image.rs:529`、`src/image/formats_tests.rs:421-423`）。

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
