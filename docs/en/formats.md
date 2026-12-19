[English](formats.md) | [简体中文](../zh-CN/formats.md)

<!-- doc-id: formats; revision: 13; status: active -->

# Supported formats

## Decoding paths

Pixstride uses three decoding paths. The choice depends on file size and format.

**WIC single-frame path.** Windows Imaging Component decodes JPEG, PNG, BMP, static WebP,
ICO, CUR, classic TIFF, AVIF, HEIC and HEIF. The usual output is `GUID_WICPixelFormat32bppPBGRA`.
High-precision PNG uses 16-bit RGBA. Pixstride applies orientation tags to JPEG and TIFF and
selects the largest ICO frame. System codec requirements are listed below.

**Rust native path.** GIF uses a built-in decoder (`src/image/gif.rs`). Animated WebP uses
`image-webp` 0.2.5 (`src/image/animation/webp.rs`). APNG uses a built-in decoder that reads
the PNG chunk stream directly (`src/image/animation/apng.rs`).

**Large-image streaming path.** PNG, JPEG, and TIFF above the WIC single-frame limit use
row-batched streaming (`src/large/stream.rs`). The decoder reads rows in batches and uploads
them into the tile pyramid without materialising the full frame in memory.

## Format details

| Format | Extension | Path | Notes |
|---|---|---|---|
| JPEG | `.jpg`, `.jpeg` | WIC or streaming | EXIF orientation corrected on tile path, accepted for codes 1-8 |
| PNG | `.png` | WIC or streaming | `.apng` shares the PNG property check |
| BMP | `.bmp` | WIC | |
| GIF | `.gif` | Rust native | Poster and animation are distinct content tags |
| WebP (static) | `.webp` | WIC | |
| WebP (animated) | `.webp` | `image-webp` 0.2.5 | Same animation pipeline as GIF |
| APNG | `.png`, `.apng` | Rust native | Both extensions support playback. Interlaced and oversized animations are excluded. |
| ICO | `.ico` | WIC | Largest frame selected |
| CUR | `.cur` | WIC | |
| TIFF and BigTIFF | `.tif`, `.tiff` | WIC or Rust | Page navigation with per-page size and orientation |
| JPEG XL | `.jxl` | `jxl-oxide` | Static codestream and container |
| QOI | `.qoi` | `qoi` | RGB or RGBA |
| TGA | `.tga` | Rust native | True colour, greyscale and indexed images, including RLE |
| SVG | `.svg` | `resvg` | Static subset rasterised at document size |
| Camera RAW | See below | WIC | Development depends on camera and system codec |
| AVIF | `.avif` | WIC | Needs a system WIC codec; not part of the large-image path |
| HEIC / HEIF | `.heic`, `.heif` | WIC | Needs a system WIC codec; some 12-bit PQ HEIC images can use a bounded built-in fallback (see below); not part of the large-image path |

## Super-large JPEG directions

A super-large JPEG whose EXIF direction is 2 to 8 is not refused. Band rows always arrive in decode
order, the native direction travels with `StreamSize` into the disk index, and the turn is composed
in the view. Two anchors hold that: the default-suite
`large::stream::tests::exif_oriented_jpegs_stream_in_decode_order_and_match_the_baked_reference`
(loop `for code in 1..=8u16`; geometry stays native, pixels stay in decode order, and the result is
pixel-equal to a static full-frame decode whose direction was baked in) and the gate step
`probe-tile-exif-gpu-readback` (probe `renderer::d3d11::tests::release_tile_exif_orientation_gpu_readback`,
same 1-to-8 coverage, read back from the GPU). The 0.2.0 Known limits entry claiming the tiled path
refused those directions before allocation was already false when it was written, so it is removed
rather than reworded.

## Formats that depend on a system component

AVIF, HEIC, and HEIF appear in the file open dialog, in directory listings, and in the browse
path. Decoding is handed to whichever WIC codec the system has. When no codec is installed the
viewer shows a readable hint together with the original HRESULT, instead of crashing or silently
filtering the file (`src/image.rs` for extension admission, `src/image.rs` for
`wic_open_hint`).

Two missing-codec shapes were measured, and each gets its own sentence. If nothing claims the
container, WIC returns `WINCODEC_ERR_COMPONENTNOTFOUND 0x88982F50` (or `REGDB_E_CLASSNOTREG
0x80040154`) and the hint names the image extension to install. The GitHub CI `windows-latest`
image has no HEIF/AVIF Store package and returns `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE
0x88982F8B` - the same code the WebP path documents - and the hint says the codec failed to start,
offering install-or-repair as the action. It is deliberately not folded into the "no codec"
sentence: per the SDK the code means initialization failed, which also covers a component that is
installed but will not start, and the machine used for verification has the codec so that branch
could not be reproduced locally to pin the cause to one. The original HRESULT is always shown.
Both shapes are held by the failure branch of
`avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec`.

Measured on 2026-12-19 on one Windows 11 build 26300 machine that has
`Microsoft.HEIFImageExtension 1.2.70.0` and `Microsoft.AV1VideoExtension 2.0.35.0` installed:
both repository fixtures `tests/fixtures/formats-avif-64x48.avif` and
`tests/fixtures/formats-heic-64x48.heic` decode to a recognisable 64x48 picture, and both are
served by the **same component** - container GUID
`{E1E62521-6787-405B-A339-500715B5763F}`, decoder CLSID
`{E9A4A80A-44FE-4DE4-8971-7150B10A5199}`, friendly name `Microsoft HEIF Decoder`, version
`1.0.0.0`, first-frame native pixel GUID `{6FDDC324-4E03-4BFE-B185-3D77768DC90E}`
(32bppBGRA), which the product then converts to `GUID_WICPixelFormat32bppPBGRA`. AVIF and HEIC
therefore enter through one HEIF-family container entry on this component version; no separate
"AVIF Image Extension" was needed.

That reading describes **this machine** only. The codec is a Store package installed per user,
so an older Windows version or a machine without the package takes the missing-component path
above for the same file. The CLSID is not registered under `HKCR\CLSID` (Store packages
register per user), so neither a registry scan nor a `System32` file-name listing can decide
"is AVIF supported here" - `avifil32.dll` is the legacy Audio Video Interleave decoder and has
nothing to do with AVIF.

Re-running the measurement (as of 2026-12-19 this is gate step 24 of 25, `probe-avif-heic-wic-codec`;
it pins both shapes - with the codec installed it must report the decoder identity and the visible
`64x48` geometry, and without it the failure code must be one of the three recorded shapes):

```sh
cargo test --locked -- --ignored --exact image::formats_tests::release_avif_heic_wic_codec_probe --nocapture
```

Container identity and picture assertions are held by three default tests:
`avif_and_heic_fixtures_declare_their_own_containers`,
`avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec`, and
`new_format_extensions_are_browsable`. The fixtures themselves are verified with
`python -B tests/fixtures/make_avif_heic.py --check`.

## Archive formats

ZIP and CBZ archives are recognised. The archive reader uses `rawzip` 0.5.3 and `flate2` 1.1.10.

## Camera RAW

The browser lists `.dng`, `.cr2`, `.cr3`, `.nef`, `.nrw`, `.arw`, `.raf`, `.rw2`, `.orf` and `.pef`.
When Pixstride locates an embedded JPEG it shows a labelled preview, then replaces it with the
image developed by the Windows RAW decoder. An existing preview remains visible if development
fails. A file without a preview needs a codec that supports that camera. Listing an extension
neither guarantees every model works nor changes Windows file associations.

## Colour and display

For ordinary WIC stills, Pixstride tries to convert an embedded ICC profile to sRGB before
premultiplying alpha. Missing, invalid or unsupported profiles leave the decoder output unchanged.
Regular-size 16-bit still PNGs retain high-precision samples. PNG files tagged with full-range
RGB `cICP` can use Display P3 or BT.2100 PQ and HLG. Supported matrix-based Display P3 ICC
profiles on PNGs also preserve wide gamut.

> This product includes Gain Map technology under license by Adobe.

A regular-size Google Ultra HDR 1.0 JPEG can contain an SDR base image and a gain map.
Pixstride reads the XMP directory in the first 64 KiB and reconstructs BT.2020 PQ using the
base image’s orientation and colour profile. Gain maps are limited to 16 MiB compressed and
32 MiB decoded. An unsupported directory, damaged gain map or insufficient memory leaves the
SDR base image visible.

When the installed HEIF decoder offers native HDR10, Pixstride checks the encoding depth and
colour tags of the primary AVIF or HEIC image. Supported BT.2020 PQ inputs have 10 or 12 bits.
The decoder delivers 10-bit RGB. Codec capabilities vary by system.

On the measurement machine (`Microsoft.HEIFImageExtension 1.2.70.0`), the 12-bit PQ sample
`tests/fixtures/pq12.heic` opens and is recognised by WIC, yet the HDR10 `CopyPixels` call
returns `0xC00D3E8C`. There Pixstride then attempts a bounded built-in fallback covering only
single-image `heix`/`hvc1` streams with a direct image item, one IDR picture, 12-bit 4:2:0
full-range samples and nclx 9/16/9, writing into the same 16-bit PQ buffer. Tiled HEVC layouts
are rejected; a single-slice wavefront (WPP) stream may still be read within the size limits,
while picture dimensions that, after rounding up to 64-pixel alignment, exceed twice the visible
area are not. An accepted image must come out with every CTB decoded: files with undecoded or
unverifiable regions are reported as failures rather than published with filled gaps, though no
pre-publication check of this kind detects every form of corruption. Readable HEIC files are
limited to these structures and budgets rather than any size or layout. AVIF, 10-bit and SDR
inputs stay outside this fallback. The fallback still requires the system codec to open and
recognise the container; on systems where the WIC HDR10 copy succeeds, WIC keeps priority. When
the fallback judges a stream inapplicable or invalid, the original WIC error and HRESULT remain
the reported failure. On the measured machine this fallback passed its entry-level tests with
`tests/fixtures/pq12.heic`; cancelled or changed sources publish no pixels, and display-side
behaviour is still unverified.

A separate high-precision subset covers Display P3 PQ HEIF images. It applies only when the
WIC decoder does not offer HDR10, the primary frame arrives natively as 16-bit half-float RGB
(`GUID_WICPixelFormat64bppRGBAHalf`), the encoding is 10 or 12 bits, and the primary image's
nclx colour information is exactly Display P3 primaries with PQ transfer and BT.2020 matrix
flags. WIC then delivers linear scRGB, which Pixstride converts to absolute luminance with an
80-nit white point and then to BT.2020 PQ for the existing HDR pipeline. `tests/fixtures/heif-p3-pq.avif`
and `tests/fixtures/heif-p3-pq.heic` were checked at the decoder entry on the measured machine
only; these figures were not confirmed on a physical screen. HLG-tagged HEIF keeps the regular
SDR path. The Display P3 and PQ/HLG `cICP` support described earlier applies to PNG and must not
be read as covering HEIF.

When Windows HDR is enabled and the swap chain supports scRGB, Pixstride uses floating-point
output with the current display’s peak brightness and SDR white level. SDR displays use tone mapping.
Animations and large-image tiles still use 8-bit pixels.

## Encoding and size limits

- In a standalone multi-page TIFF, use the arrow or page keys to turn pages and Home or End
  for the first or last page. Turning past either end opens the adjacent file in the folder.
  BigTIFF accepts uncompressed or Deflate strips and tiles of
  8-bit or 16-bit unsigned greyscale, interleaved RGB or RGBA.
- Large still PNGs can use 16-bit samples and Adam7. Adam7 stages partial rows in the build
  directory after checking disk space. Large CMYK JPEG requires baseline CMYK or YCCK with
  Adobe APP14. Large CMYK TIFF requires 8-bit interleaved strips, uncompressed or LZW.
- Still JPEG XL has a 64 MiB input limit and a 2 MiB header limit. Interleaved TGA is unsupported.
- SVG accepts up to 256 KiB, 2,048 XML nodes, 4,096 pixels per side and a 16 MiB canvas. Basic
  shapes, paths, groups and gradients work. No scripts, fonts or external resources load.
  Files with text, images, filters, masks or clipping paths are rejected.
