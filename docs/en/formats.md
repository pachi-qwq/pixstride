[English](formats.md) | [简体中文](../zh-CN/formats.md)

<!-- doc-id: formats; revision: 1; status: active -->

# Supported formats

## Decoding paths

Pixstride uses three decoding paths. The choice depends on file size and format.

**WIC single-frame path.** JPEG, PNG, BMP, static WebP, ICO, CUR, and TIFF go through the
Windows Imaging Component. The decoder produces `GUID_WICPixelFormat32bppPBGRA` pixels.
EXIF orientation is applied after decode. ICO selects the largest frame in the directory
rather than the first entry. Multi-page TIFF uses its first page.

**Rust native path.** GIF uses a built-in decoder (`src/image/gif.rs`). Animated WebP uses
`image-webp` 0.2.5 (`src/image/animation/webp.rs`). APNG uses a built-in decoder that reads
the PNG chunk stream directly (`src/image/animation/apng.rs`).

**Large-image streaming path.** PNG, JPEG, and TIFF above the WIC single-frame limit use
row-batched streaming (`src/large/stream.rs`). The decoder reads rows in batches and uploads
them into the tile pyramid without materialising the full frame in memory.

## Format details

| Format | Extension | Path | Notes |
|---|---|---|---|
| JPEG | `.jpg`, `.jpeg` | WIC or streaming | EXIF orientation corrected on tile path |
| PNG | `.png` | WIC or streaming | `.apng` shares the PNG property check |
| BMP | `.bmp` | WIC | |
| GIF | `.gif` | Rust native | Poster and animation are distinct content tags |
| WebP (static) | `.webp` | WIC | |
| WebP (animated) | `.webp` | `image-webp` 0.2.5 | Same animation pipeline as GIF |
| APNG | `.png`, `.apng` | Rust native | `.apng` extension forces animation path |
| ICO | `.ico` | WIC | Largest frame selected |
| CUR | `.cur` | WIC | |
| TIFF | `.tif`, `.tiff` | WIC or streaming | First page only; BigTIFF supported |

## Formats that appear but do not decode

AVIF, HEIC, and HEIF appear in the file open dialog and in directory listings. When the system
WIC codec is missing, the browser shows a readable Chinese hint with the original HRESULT
instead of crashing or silently filtering the file. The file does not decode
(`src/image.rs:529`, `src/image/formats_tests.rs:421-423`).

## Archive formats

ZIP and CBZ archives are recognised. The archive reader uses `rawzip` 0.5.3 and `flate2` 1.1.10
(`Cargo.toml:13-16`).

## Known gaps

These encoding variants and profiles are not verified. They are listed as untested.

- Some PNG interlace methods and colour types.
- Some JPEG subsampling modes and progressive scans.
- Some TIFF compression methods.
- ICC colour profiles.
- HDR images.
