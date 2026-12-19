//! 从 RAW 容器声明的 JPEG 区间读取嵌入图。整个过程不打开传感器解码器。
use crate::image::{
    self, DecodedImage, ImageBudget, ImageContent, PixelFormat, SourceIdentity, memory,
};
use anyhow::{Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};
use windows::{
    Win32::{Foundation::GENERIC_READ, Graphics::Imaging::*},
    core::PCWSTR,
};

struct Region {
    start: u64,
    len: u64,
    orientation: u16,
}

const MAX_IFDS: usize = 32;
const MAX_SUB_IFDS: u32 = 8;
const MAX_JPEG_BYTES: u64 = 32 * 1024 * 1024;

impl Region {
    fn has_jpeg_header(&self, file: &mut File, file_len: u64) -> bool {
        let mut soi = [0; 2];
        (4..=MAX_JPEG_BYTES).contains(&self.len)
            && self
                .start
                .checked_add(self.len)
                .is_some_and(|end| end <= file_len)
            && file.seek(SeekFrom::Start(self.start)).is_ok()
            && file.read_exact(&mut soi).is_ok()
            && soi == [0xff, 0xd8]
    }
}

fn locate(file: &mut File) -> Result<Vec<Region>> {
    let mut head = [0; 8];
    file.read_exact(&mut head)?;
    if &head == b"FUJIFILM" {
        let mut tail = [0; 8];
        file.seek(SeekFrom::Start(84))?;
        file.read_exact(&mut tail)?;
        return Ok(vec![Region {
            start: u32::from_be_bytes(tail[..4].try_into()?) as u64,
            len: u32::from_be_bytes(tail[4..].try_into()?) as u64,
            orientation: 1,
        }]);
    }
    let little = match &head[..4] {
        b"II\x2a\0" => true,
        b"MM\0\x2a" => false,
        _ => return Ok(Vec::new()),
    };
    let short = |bytes| {
        if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    };
    let long = |bytes| {
        if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    let mut pending = vec![(long(head[4..].try_into()?), 1)];
    let mut seen = Vec::new();
    let mut regions = Vec::new();
    // 每个目录只访问一次。只沿 IFD 链和 SubIFDs 指针读元数据，避免进入图像数据区。
    while let Some((offset, mut orientation)) = pending.pop() {
        if seen.len() == MAX_IFDS {
            break;
        }
        if offset < 8 || seen.contains(&offset) {
            continue;
        }
        seen.push(offset);
        let mut count = [0; 2];
        if file.seek(SeekFrom::Start(offset.into())).is_err()
            || file.read_exact(&mut count).is_err()
        {
            continue;
        }
        let count = usize::from(short(count));
        if count > 512 {
            continue;
        }
        let mut entries = vec![0; count * 12 + 4];
        if file.read_exact(&mut entries).is_err() {
            continue;
        }
        let (mut start, mut len) = (0, 0);
        let (mut strip, mut bytes, mut compression, mut photometric, mut reduced) =
            (0, 0, 0, 0, false);
        let mut children = Vec::new();
        let mut rgb8 = false;
        for e in entries[..count * 12].as_chunks::<12>().0 {
            let tag = short(e[..2].try_into()?);
            let kind = short(e[2..4].try_into()?);
            let count = long(e[4..8].try_into()?);
            if tag == 330 && matches!(kind, 4 | 13) && (1..=MAX_SUB_IFDS).contains(&count) {
                let value = long(e[8..12].try_into()?);
                if count == 1 {
                    children.push(value);
                } else {
                    let mut list = [0; MAX_SUB_IFDS as usize * 4];
                    let list = &mut list[..count as usize * 4];
                    if file.seek(SeekFrom::Start(value.into())).is_ok()
                        && file.read_exact(list).is_ok()
                    {
                        for item in list.as_chunks::<4>().0 {
                            children.push(long(*item));
                        }
                    }
                }
                continue;
            }
            // 部分 CR2 把可显示的主预览放在压缩方式 6 的 strip 中，没有设置缩略图标志。
            if tag == 258 && kind == 3 && count == 3 {
                let mut bits = [0; 6];
                let at = long(e[8..12].try_into()?);
                rgb8 = file.seek(SeekFrom::Start(at.into())).is_ok()
                    && file.read_exact(&mut bits).is_ok()
                    && bits
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .all(|sample| short(*sample) == 8);
            }
            if count != 1 {
                continue;
            }
            let value = match kind {
                3 => short(e[8..10].try_into()?) as u32,
                4 => long(e[8..12].try_into()?),
                _ => continue,
            };
            match tag {
                254 => reduced = value & 1 != 0,
                259 => compression = value,
                262 => photometric = value,
                273 => strip = value,
                274 if (1..=8).contains(&value) => orientation = value as u16,
                279 => bytes = value,
                513 => start = value,
                514 => len = value,
                _ => {}
            }
        }
        pending.push((long(entries[count * 12..].try_into()?), orientation));
        pending.extend(children.into_iter().rev().map(|child| (child, orientation)));
        // 只接受相机声明的 JPEG 预览区间或单条 RGB/YCbCr 缩略图。CFA 和 LinearRaw 可能也用 JPEG 压缩。
        if matches!(photometric, 32803 | 34892) {
            continue;
        }
        let preview_strip = (reduced && compression == 7) || (rgb8 && compression == 6);
        if start == 0 && preview_strip && matches!(photometric, 0 | 2 | 6) {
            start = strip;
            len = bytes;
        }
        if start != 0 && len != 0 {
            regions.push(Region {
                start: start.into(),
                len: len.into(),
                orientation,
            });
        }
    }
    Ok(regions)
}

struct Preview {
    frame: IWICBitmapFrameDecode,
    width: u32,
    height: u32,
    orientation: u16,
}

pub(in crate::image) fn embedded(
    identity: &SourceIdentity,
    budget: ImageBudget,
    current: impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<Option<DecodedImage>> {
    let mut file = File::open(&identity.path)?;
    let mut regions = locate(&mut file)?;
    regions.retain(|region| region.has_jpeg_header(&mut file, identity.length));
    if regions.is_empty() {
        return Ok(None);
    }
    image::check_decode_current(&current)?;
    let factory = image::wic_factory()?;
    let path = image::wide_nul(&identity.path);
    // SAFETY: path 以 NUL 结尾，WIC 父流和子流均在创建它们的 MTA 使用。
    let source = unsafe {
        let source = factory.CreateStream()?;
        source.InitializeFromFilename(PCWSTR(path.as_ptr()), GENERIC_READ.0)?;
        source
    };
    let mut previews = Vec::new();
    for region in regions {
        image::check_decode_current(&current)?;
        // SAFETY: source 与帧均属于当前 MTA，JPEG 子流的区间已检查，尺寸输出是局部变量。
        let candidate = unsafe {
            (|| -> Result<Preview> {
                let stream = factory.CreateStream()?;
                stream.InitializeFromIStreamRegion(&source, region.start, region.len)?;
                let decoder = factory.CreateDecoderFromStream(
                    &stream,
                    std::ptr::null(),
                    WICDecodeMetadataCacheOnDemand,
                )?;
                ensure!(
                    decoder.GetContainerFormat()? == GUID_ContainerFormatJpeg,
                    "预览不是 JPEG"
                );
                let frame = decoder.GetFrame(0)?;
                let (mut width, mut height) = (0, 0);
                frame.GetSize(&mut width, &mut height)?;
                image::checked_layout(width, height, budget)?;
                Ok(Preview {
                    frame,
                    width,
                    height,
                    orientation: region.orientation,
                })
            })()
        };
        if let Ok(preview) = candidate {
            previews.push(preview);
        }
    }
    previews.sort_by_key(|preview| {
        std::cmp::Reverse(u64::from(preview.width) * u64::from(preview.height))
    });
    let mut last_error = None;
    for preview in previews {
        image::check_decode_current(&current)?;
        match decode_preview(&factory, preview, identity, budget, allocate) {
            Ok(image) => {
                image::check_decode_current(&current)?;
                return Ok(Some(image));
            }
            Err(error) => last_error = Some(error),
        }
    }
    last_error.map_or(Ok(None), Err)
}

fn decode_preview(
    factory: &IWICImagingFactory,
    preview: Preview,
    identity: &SourceIdentity,
    budget: ImageBudget,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<DecodedImage> {
    let Preview {
        frame,
        width: mut w,
        height: mut h,
        orientation,
    } = preview;
    let (stride, len, _) = image::checked_layout(w, h, budget)?;
    let (mut pixels, charge) = allocate(len)?;
    // SAFETY: factory 和后续使用的 converter、frame 属于当前 MTA。
    let converter = unsafe { factory.CreateFormatConverter()? };
    // SAFETY: converter 持有源帧引用。目标数组长 stride × h，像素格式与行长匹配。
    unsafe {
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        converter.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
    }
    // SAFETY: JPEG 元数据接口只在 frame 所在的 MTA 中读取。
    let orientation = unsafe { frame.GetMetadataQueryReader() }
        .ok()
        .and_then(|reader| image::gif::integer(&reader, "/app1/ifd/{ushort=274}").ok())
        .filter(|o| (1..=8).contains(o))
        .map_or(orientation, |n| n as u16);
    let (pixels, charge) = image::apply_orientation_bgra(
        pixels,
        charge,
        w as usize,
        h as usize,
        orientation,
        allocate,
    )?;
    if orientation >= 5 {
        std::mem::swap(&mut w, &mut h);
    }
    ensure!(
        SourceIdentity::read(&identity.path)? == *identity,
        "预览读取期间源文件发生变化"
    );
    let mut source = identity.clone();
    source.content = ImageContent::RawPreview;
    Ok(DecodedImage {
        source,
        width: w,
        height: h,
        format: PixelFormat::Bgra8Premultiplied,
        stride: w * 4,
        pixels,
        animation_poster: None,
        _charge: Some(charge),
    })
}
