[English](formats.md) | [简体中文](../zh-CN/formats.md)

<!-- doc-id: formats; revision: 14; status: active -->

# Supported formats

Pixstride lists images by extension. It checks the file contents when you open an image. A file
can appear in a folder even if Windows lacks the decoder for it.

## Decoding paths

The file picker, folder browser and archive reader recognise the 28 image extensions below,
regardless of case. The file picker and search also accept `.zip` and `.cbz`.

Registering Pixstride adds it to **Open with** and **Default apps** for just 11 extensions.
These are `.jpg`, `.jpeg`, `.png`, `.bmp`, `.gif`, `.webp`, `.apng`, `.ico`,
`.cur`, `.tif` and `.tiff`. The optional File Explorer right-click command uses the same list.
You choose the default app in Windows.

Windows Imaging Component (WIC) decodes most still images one frame at a time. Pixstride
usually uses premultiplied BGRA pixels (`GUID_WICPixelFormat32bppPBGRA`). Some formats
use a built-in decoder or keep more precision.

By default, a full frame can measure up to 16,384 pixels on each side and occupy up to 256 MiB
of decoded pixels. Both limits apply. If the selected PNG, JPEG or TIFF exceeds the full-frame
budget, Pixstride can read it in bands and build a Tile Pyramid on disk. The pyramid stores
the image at several resolutions, each divided into small regions called Tiles. The viewer
uploads Tiles as needed for the current view. Preloading skips oversized images.

## Format details

| Format | Extensions | How Pixstride reads the image |
|---|---|---|
| JPEG | `.jpg`, `.jpeg` | WIC reads a frame or bands. Both paths honour EXIF orientation. |
| PNG | `.png` | WIC reads a still. The streaming decoder reads large stills in rows. |
| BMP | `.bmp` | Pixstride reads eligible uncompressed 24-bit files directly. WIC handles other layouts. |
| GIF | `.gif` | WIC decodes frame pixels. Pixstride checks the file and composites the frames. |
| WebP | `.webp` | The built-in decoder reads stills, animation posters and playback frames. See [WebP](#webp). |
| APNG | `.png`, `.apng` | WIC reads the default image. Pixstride reads animation frames from PNG chunks. |
| ICO | `.ico` | WIC reads the largest readable frame by area among the first 64. |
| CUR | `.cur` | WIC reads the cursor image. |
| TIFF and BigTIFF | `.tif`, `.tiff` | WIC reads classic TIFF. Pixstride reads BigTIFF directly. Each page has its own dimensions and orientation. |
| JPEG XL | `.jxl` | `jxl-oxide` reads still images in a bare codestream or a container. |
| QOI | `.qoi` | `qoi` reads RGB and RGBA images. |
| TGA | `.tga` | The built-in decoder reads true colour, greyscale and indexed images, including run-length encoding (RLE). |
| SVG | `.svg` | `resvg` rasterises a static subset at the document size. |
| Camera RAW | [Ten extensions](#camera-raw) | Pixstride looks for an embedded JPEG. Full development needs Microsoft Raw Image Extension with support for the camera model. |
| AVIF | `.avif` | A system WIC codec must open the image. |
| HEIC and HEIF | `.heic`, `.heif` | WIC must open the image, even for the [12-bit HEIC fallback](#colour-and-display). |

### WebP

For stills and animation posters, `src/image.rs` selects a decoder before it reads the pixels.
The poster is the preview shown before playback. It can differ from the first composited
animation frame (frame 0).

- **Built-in decoder.** The initial request has the `ImageContent::Static` tag, the extension
  is `.webp` and the first 12 bytes contain `RIFF` at offset 0 and `WEBP` at offset 8.
  Pixstride returns the result from `image-webp` 0.2.5 directly. It needs no WebP Image
  Extension and does not retry a failed decode through WIC.
- **WIC.** A `.webp` file without that signature goes to WIC for identification. For example,
  WIC can open a PNG named `photo.webp` as PNG. A WebP file with another accepted extension
  can also reach WIC. In that case, reading frame 0 requires a system WebP codec that
  recognises the container as `GUID_ContainerFormatWebp`.

WebP playback requires a `.webp` name. Pixstride decodes the frame data in each `ANMF` chunk
with `image-webp` and composites the result on the canvas (`src/image/animation/webp.rs`).
Only test builds call `wic_webp_probe` to cross-check the container and frame count when the
codec is available.

`all_ten_webp_fixtures_decode_without_touching_wic` checks the built-in path for stills and
posters. `mislabeled_webp_falls_back_to_content_sniffing` checks a PNG with a `.webp` name.

### Animation limits

Pixstride starts playback for animations with more than one frame. For GIF, the poster
(`GifPosterV1`) and playback (`GifAnimationV1`) have separate cache identities.
`src/image/gif.rs` checks the GIF before decoding the poster. For APNG, the default image can
be separate from the first animation frame. Both `.png` and `.apng` use the same property checks.
`src/image/animation/apng.rs` excludes interlaced APNG from playback.

GIF, animated WebP and APNG playback accept up to 64 MiB per file and 10,000 frames. The default
animation memory budget is 256 MiB. GIF checks enforce the file and frame limits before
the poster appears and also limit metadata to 4 MiB. For WebP and APNG, each frame can contain up to
16 MiB of compressed data and decode to a patch of up to 64 MiB.
If playback exceeds its memory budget, a poster that decoded successfully can remain visible.

## Super-large JPEG directions

All eight EXIF orientations work for tiled JPEGs. `src/large/stream.rs` reads bands in decode
order. `StreamSize` carries the native dimensions and orientation into the disk index.
The viewer rotates or mirrors the image when drawing it.

The default test
`large::stream::tests::exif_oriented_jpegs_stream_in_decode_order_and_match_the_baked_reference`
uses `for code in 1..=8u16` to check the native geometry and row order. It compares the result
pixel by pixel with a full-frame decode that already has the orientation applied. The
`probe-tile-exif-gpu-readback` step runs
`renderer::d3d11::tests::release_tile_exif_orientation_gpu_readback` for the same eight cases
and reads the pixels back from the GPU.

## Formats that depend on a system component

AVIF, HEIC and HEIF need an installed WIC codec and must fit the full-frame budget. If WIC
cannot open a file, Pixstride shows the original HRESULT. The message from `wic_open_hint`
in `src/image.rs` depends on the error.

| WIC result | What to check |
|---|---|
| `WINCODEC_ERR_COMPONENTNOTFOUND 0x88982F50` or `REGDB_E_CLASSNOTREG 0x80040154` | Windows could not find a suitable component. Install the matching image extension. |
| `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE 0x88982F8B` | The component could not start. Install or repair the extension. An installed component can also return this error. |

A GitHub Actions `windows-latest` run without the HEIF/AVIF Store packages returned
`0x88982F8B`. The error alone cannot tell you whether the package is missing.

### Recorded AVIF and HEIC results

On 2026-12-19, one Windows 11 build 26300 machine with `Microsoft.HEIFImageExtension 1.2.70.0`
and `Microsoft.AV1VideoExtension 2.0.35.0` decoded both `tests/fixtures/formats-avif-64x48.avif`
and `tests/fixtures/formats-heic-64x48.heic`. Both produced the expected `64x48` picture through
the same decoder. That machine needed no separate AVIF image extension.

| Property | Value for both files |
|---|---|
| Decoder | `Microsoft HEIF Decoder`, version `1.0.0.0` |
| Container GUID | `{E1E62521-6787-405B-A339-500715B5763F}` |
| Decoder CLSID | `{E9A4A80A-44FE-4DE4-8971-7150B10A5199}` |
| Native first frame | `{6FDDC324-4E03-4BFE-B185-3D77768DC90E}` (32bppBGRA) |
| Converted pixels | `GUID_WICPixelFormat32bppPBGRA` |

Store codecs can vary by user. The decoder CLSID was absent from `HKCR\CLSID` on the test
machine. A `System32` listing cannot establish AVIF support either. `avifil32.dll` handles
Audio Video Interleave (AVI).

To check the decoder available to the current user, run the probe below. The
`probe-avif-heic-wic-codec` step (24 of 25 on 2026-12-19) checks the decoder identity and
visible dimensions on success, or one of the three recorded errors on failure.

```sh
cargo test --locked -- --ignored --exact image::formats_tests::release_avif_heic_wic_codec_probe --nocapture
```

Run `python -B tests/fixtures/make_avif_heic.py --check` to verify the fixtures. The default
tests cover container signatures (`avif_and_heic_fixtures_declare_their_own_containers`),
decoded pictures and error messages
(`avif_and_heic_either_show_the_recorded_picture_or_name_the_missing_codec`), and file listings
(`new_format_extensions_are_browsable`).

## Archive formats

Pixstride opens ZIP and CBZ archives with `rawzip` 0.5.3 and `flate2` 1.1.10. It lists image
entries stored without compression or compressed with Deflate. It skips directories, symbolic
links and encrypted entries. Each page can occupy up to 128 MiB after decompression.

## Camera RAW

The browser recognises `.dng`, `.cr2`, `.cr3`, `.nef`, `.nrw`, `.arw`, `.raf`, `.rw2`, `.orf`
and `.pef`. Full development requires the Microsoft Raw Image Decoder supplied by Microsoft
Raw Image Extension, and the extension must support the camera model.

If Pixstride finds a readable embedded JPEG, it labels the image as a preview while the
extension develops the RAW image. The result replaces the preview when ready. If development
fails, the preview stays visible. Without a readable preview, the image appears only after
successful development.

## Colour and display

For ordinary WIC stills, Pixstride tries to convert the embedded ICC colour profile to sRGB
before premultiplying alpha. If the profile is missing, invalid or unsupported, Pixstride
keeps the decoder's colours.

### PNG and Ultra HDR JPEG

Regular-size 16-bit PNG stills retain 16-bit RGBA samples. Full-range RGB `cICP` tags can
specify Display P3, BT.2100 PQ or BT.2100 HLG. Pixstride also preserves the wider gamut of
PNGs with a supported matrix-based Display P3 ICC profile.

> This product includes Gain Map technology under license by Adobe.

For regular-size Google Ultra HDR 1.0 JPEGs, Pixstride reads the XMP directory in the first
64 KiB and combines the standard dynamic range (SDR) base image with the gain map.
It uses the base image's orientation and colour profile to reconstruct BT.2020 PQ. The gain
map must fit within 16 MiB compressed and 32 MiB decoded. If the directory is unsupported,
the map is damaged or memory runs short, the SDR base image stays visible.

### AVIF and HEIC

Pixstride requests HDR10 output when WIC reports a native HDR10 or half-float RGBA frame.
If WIC can supply HDR10, Pixstride checks that the primary image uses 10 or 12 bits.
If `nclx` colour information is present, it must specify BT.2020 primaries and PQ transfer.
WIC supplies 10-bit RGB. The tested HLG sample (`tests/fixtures/heif-hlg.heic`) decoded as SDR.
If WIC can supply HDR10 and the `nclx` transfer is HLG, Pixstride rejects the image.

**12-bit HEIC fallback.** On the Windows machine described above, WIC recognised
`tests/fixtures/pq12.heic` but HDR10 `CopyPixels` returned `MF_E_INVALID_FORMAT` (`0xC00D3E8C`).
Only that copy error on recognised 12-bit HEVC input triggers the built-in decoder. A successful
WIC copy takes priority. The fallback cannot open AVIF, 10-bit or SDR images or replace a
missing system codec.

The fallback writes to the same 16-bit PQ buffer and requires all of the following.

- A single `heix` image with a direct `hvc1` item, one IDR picture, full-range 12-bit 4:2:0
  samples and `nclx` values 9/16/9.
- At most 8 MiB of input and 4,194,304 visible pixels. Each side must be even and between 2
  and 8,192 pixels. Rounding each side up to a multiple of 64 must at most double the area.
- An untiled stream. A single slice can use wavefront parallel processing (WPP). The decoder
  must verify every coding tree block (CTB) before it publishes pixels.

These checks reject unverified regions but cannot detect all corruption. If the stream is
ineligible or invalid, Pixstride reports the original WIC error and HRESULT. The decoder tests
on that machine passed for `tests/fixtures/pq12.heic`. Cancellation or a change to the source
prevented publication of the pixels.

**Display P3 PQ.** If WIC offers no HDR10 output, Pixstride can use a native half-float frame
(`GUID_WICPixelFormat64bppRGBAHalf`). The primary image must use 10 or 12 bits and full-range
`nclx` values 12/16/9 (Display P3 primaries, PQ transfer and BT.2020 matrix). Pixstride converts
linear scRGB from WIC to absolute luminance at 80 nits for white, then to BT.2020 PQ.
The measurements for `tests/fixtures/heif-p3-pq.avif` and `tests/fixtures/heif-p3-pq.heic`
cover decoder output on that machine. Neither these results nor the 12-bit HEIC decoder tests
establish what a physical screen displayed.

### Display output

With Windows HDR enabled and a swap chain that supports scRGB, Pixstride uses floating-point
output based on the display's peak brightness and SDR white level. On SDR displays, Pixstride
tone maps HDR images. Animations and large-image Tiles use 8-bit pixels.

## Encoding and size limits

- **TIFF pages.** In a standalone multi-page TIFF, use the arrow keys or Page Up and Page Down
  to turn pages. Home and End select the first and last pages. Moving past either end opens
  the adjacent file in the folder. BigTIFF supports uncompressed or Deflate-compressed strips
  and tiles with unsigned 8-bit or 16-bit greyscale, interleaved RGB or interleaved RGBA.
- **Large stills.** Only `.png`, `.jpg`, `.jpeg`, `.tif` and `.tiff` qualify for streaming.
  The file must be locally available and the Tile Pyramid needs free disk space. The decoder
  limits a four-byte-per-pixel row to 4 MiB. It excludes animated PNGs.
- **Large PNG.** The reader supports 16-bit samples and Adam7 interlacing. For Adam7 it checks
  free disk space before writing partial rows to the build directory.
- **Large CMYK images.** JPEG requires baseline CMYK or YCCK with an Adobe APP14 marker. Classic
  TIFF requires interleaved 8-bit strips, either uncompressed or compressed with LZW.
- **JPEG XL and TGA.** A still JPEG XL file can use up to 64 MiB of input and a 2 MiB header.
  Pixstride rejects interleaved TGA files.
- **SVG.** Limits are 256 KiB of input, 2,048 XML nodes, 4,096 pixels per side and 16 MiB
  for the canvas. Shapes, paths, groups and gradients work. Pixstride loads no scripts, fonts
  or external resources. It rejects text, images, filters, masks and clipping paths.
