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

fn locate(file: &mut File) -> Result<Option<Region>> {
    let mut head = [0; 8];
    file.read_exact(&mut head)?;
    if &head == b"FUJIFILM" {
        let mut tail = [0; 8];
        file.seek(SeekFrom::Start(84))?;
        file.read_exact(&mut tail)?;
        return Ok(Some(Region {
            start: u32::from_be_bytes(tail[..4].try_into()?) as u64,
            len: u32::from_be_bytes(tail[4..].try_into()?) as u64,
            orientation: 1,
        }));
    }
    let little = match &head[..4] {
        b"II\x2a\0" => true,
        b"MM\0\x2a" => false,
        _ => return Ok(None),
    };
    let short = |b: [u8; 2]| {
        if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let long = |b: [u8; 4]| {
        if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    let mut offset = long(head[4..].try_into()?);
    let mut orientation = 1;
    // 相机通常在 IFD0 或下一目录记录预览。限制目录数与条目数，循环偏移也会终止。
    for _ in 0..8 {
        if offset == 0 {
            break;
        }
        file.seek(SeekFrom::Start(offset.into()))?;
        let mut count = [0; 2];
        file.read_exact(&mut count)?;
        let count = usize::from(short(count));
        if count > 512 {
            break;
        }
        let mut entries = vec![0; count * 12 + 4];
        file.read_exact(&mut entries)?;
        let (mut start, mut len) = (0, 0);
        let (mut strip, mut bytes, mut compression, mut reduced) = (0, 0, 0, false);
        for e in entries[..count * 12].chunks_exact(12) {
            if long(e[4..8].try_into()?) != 1 {
                continue;
            }
            let value = match short(e[2..4].try_into()?) {
                3 => short(e[8..10].try_into()?) as u32,
                4 => long(e[8..12].try_into()?),
                _ => continue,
            };
            match short(e[..2].try_into()?) {
                254 => reduced = value & 1 != 0,
                259 => compression = value,
                273 => strip = value,
                274 if (1..=8).contains(&value) => orientation = value as u16,
                279 => bytes = value,
                513 => start = value,
                514 => len = value,
                _ => {}
            }
        }
        if start == 0 && reduced && compression == 7 {
            start = strip;
            len = bytes;
        }
        if start != 0 && len != 0 {
            return Ok(Some(Region {
                start: start.into(),
                len: len.into(),
                orientation,
            }));
        }
        offset = long(entries[count * 12..].try_into()?);
    }
    Ok(None)
}

pub(in crate::image) fn embedded(
    identity: &SourceIdentity,
    budget: ImageBudget,
    current: impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<Option<DecodedImage>> {
    let mut file = File::open(&identity.path)?;
    let Some(region) = locate(&mut file)? else {
        return Ok(None);
    };
    ensure!(
        region.len >= 4
            && region.len <= 32 * 1024 * 1024
            && region
                .start
                .checked_add(region.len)
                .is_some_and(|end| end <= identity.length),
        "RAW 预览区间无效"
    );
    let mut soi = [0; 2];
    file.seek(SeekFrom::Start(region.start))?;
    file.read_exact(&mut soi)?;
    ensure!(soi == [0xff, 0xd8], "RAW 预览缺少 JPEG 文件头");
    image::check_decode_current(&current)?;
    let factory = image::wic_factory()?;
    let path = image::wide_nul(&identity.path);
    // SAFETY: 路径以 NUL 结尾，父流和受限子流都在同一 MTA 中存活到像素复制完成。
    let (frame, converter) = unsafe {
        let source = factory.CreateStream()?;
        source.InitializeFromFilename(PCWSTR(path.as_ptr()), GENERIC_READ.0)?;
        let region_stream = factory.CreateStream()?;
        region_stream.InitializeFromIStreamRegion(&source, region.start, region.len)?;
        let decoder = factory.CreateDecoderFromStream(
            &region_stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        ensure!(
            decoder.GetContainerFormat()? == GUID_ContainerFormatJpeg,
            "预览不是 JPEG"
        );
        (decoder.GetFrame(0)?, factory.CreateFormatConverter()?)
    };
    let (mut w, mut h) = (0, 0);
    // SAFETY: frame 由本线程持有，两个尺寸输出指针都指向独立的局部变量。
    unsafe { frame.GetSize(&mut w, &mut h) }?;
    let (stride, len, _) = image::checked_layout(w, h, budget)?;
    image::check_decode_current(&current)?;
    let (mut pixels, charge) = allocate(len)?;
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
        .map_or(region.orientation, |n| n as u16);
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
    image::check_decode_current(&current)?;
    ensure!(
        SourceIdentity::read(&identity.path)? == *identity,
        "预览读取期间源文件发生变化"
    );
    let mut source = identity.clone();
    source.content = ImageContent::RawPreview;
    Ok(Some(DecodedImage {
        source,
        width: w,
        height: h,
        format: PixelFormat::Bgra8Premultiplied,
        stride: w * 4,
        pixels,
        animation_poster: None,
        _charge: Some(charge),
    }))
}
