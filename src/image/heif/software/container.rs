//! 只接受单张、单区间、无变换且直接关联编码属性的 HEIC。所有切片都借用输入。
use super::{Error, Result};

fn take<'a>(data: &mut &'a [u8], count: usize) -> Result<&'a [u8]> {
    let (bytes, rest) = data.split_at_checked(count).ok_or(Error::Container)?;
    *data = rest;
    Ok(bytes)
}

fn number(data: &mut &[u8], bytes: usize) -> Result<usize> {
    Ok(take(data, bytes)?
        .iter()
        .fold(0, |n, &b| (n << 8) | usize::from(b)))
}

fn next_box<'a>(input: &mut &'a [u8]) -> Result<(&'a [u8], &'a [u8])> {
    let len = number(input, 4)?.checked_sub(8).ok_or(Error::Container)?;
    let name = take(input, 4)?;
    Ok((name, take(input, len)?))
}

fn unique<'a>(mut input: &'a [u8], name: &[u8]) -> Result<&'a [u8]> {
    let mut found = None;
    for _ in 0..64 {
        if input.is_empty() {
            return found.ok_or(Error::Container);
        }
        let (kind, data) = next_box(&mut input)?;
        if kind == name && found.replace(data).is_some() {
            return Err(Error::Container);
        }
    }
    Err(Error::Limit)
}

fn version_zero(data: &[u8]) -> Result<&[u8]> {
    data.strip_prefix(&[0; 4]).ok_or(Error::Unsupported)
}

/// 限定 iloc v0、文件内寻址、四字节偏移和长度。只允许主图独占 mdat。
fn payload<'a>(file: &'a [u8], meta: &[u8], id: usize) -> Result<&'a [u8]> {
    let mut locations = version_zero(unique(meta, b"iloc")?)?;
    let fields = take(&mut locations, 2)?;
    let base_bytes = match fields {
        [0x44, 0x40] => 4,
        [0x44, 0x00] => 0,
        _ => return Err(Error::Unsupported),
    };
    if number(&mut locations, 2)? != 1
        || number(&mut locations, 2)? != id
        || number(&mut locations, 2)? != 0
    {
        return Err(Error::Unsupported);
    }
    let base = number(&mut locations, base_bytes)?;
    if number(&mut locations, 2)? != 1 {
        return Err(Error::Unsupported);
    }
    let offset = base
        .checked_add(number(&mut locations, 4)?)
        .ok_or(Error::Container)?;
    let length = number(&mut locations, 4)?;
    let mdat = unique(file, b"mdat")?;
    if !locations.is_empty()
        || length != mdat.len()
        || file
            .get(offset..)
            .is_none_or(|tail| tail.as_ptr() != mdat.as_ptr())
    {
        return Err(Error::Container);
    }
    Ok(mdat)
}

pub(super) struct Picture<'a> {
    pub width: usize,
    pub height: usize,
    pub sets: [&'a [u8]; 3],
    pub slice: &'a [u8],
}

pub(super) fn parse(file: &[u8]) -> Result<Picture<'_>> {
    if !unique(file, b"ftyp")?.starts_with(b"heix") {
        return Err(Error::Unsupported);
    }
    let meta = version_zero(unique(file, b"meta")?)?;
    let mut primary = version_zero(unique(meta, b"pitm")?)?;
    let id = number(&mut primary, 2)?;
    if !primary.is_empty() || id == 0 {
        return Err(Error::Container);
    }
    let mut info = version_zero(unique(meta, b"iinf")?)?;
    if number(&mut info, 2)? != 1 {
        return Err(Error::Unsupported);
    }
    let mut item = unique(info, b"infe")?
        .strip_prefix(&[2, 0, 0, 0])
        .ok_or(Error::Unsupported)?;
    if number(&mut item, 2)? != id || !item.starts_with(b"\0\0hvc1") {
        return Err(Error::Unsupported);
    }
    let props = unique(meta, b"iprp")?;
    let mut list = unique(props, b"ipco")?;
    let mut links = version_zero(unique(props, b"ipma")?)?;
    if number(&mut links, 4)? != 1
        || number(&mut links, 2)? != id
        || number(&mut links, 1)? != 4
        || links.len() != 4
    {
        return Err(Error::Unsupported);
    }
    // 四项属性必须都属于主图，未知的旋转、裁剪和辅助图不能静默丢弃。
    let mut config = None;
    let mut size = None;
    let mut tags = 0;
    for index in 1..=4 {
        if !links.iter().any(|v| v & 0x7f == index) {
            return Err(Error::Container);
        }
        let (kind, mut data) = next_box(&mut list)?;
        match kind {
            b"hvcC" => config = Some(data),
            b"ispe" => {
                data = version_zero(data)?;
                if data.len() != 8 {
                    return Err(Error::Container);
                }
                size = Some((number(&mut data, 4)?, number(&mut data, 4)?));
            }
            b"pixi" if version_zero(data)? == [3, 12, 12, 12] => tags |= 1,
            b"colr" if data == b"nclx\0\x09\0\x10\0\x09\x80" => tags |= 2,
            _ => return Err(Error::Unsupported),
        }
    }
    if tags != 3 || !list.is_empty() {
        return Err(Error::Unsupported);
    }
    let (width, height) = size.ok_or(Error::Container)?;
    let mut config = config.ok_or(Error::Container)?;
    let header = take(&mut config, 23)?;
    if header[0] != 1
        || header[16] & 3 != 1
        || header[17] & 7 != 4
        || header[18] & 7 != 4
        || header[21] & 3 != 3
        || header[22] != 3
    {
        return Err(Error::Unsupported);
    }
    let mut sets = [&[][..]; 3];
    for (index, set) in sets.iter_mut().enumerate() {
        let kind = number(&mut config, 1)? & 63;
        if kind != 32 + index || number(&mut config, 2)? != 1 {
            return Err(Error::Unsupported);
        }
        let len = number(&mut config, 2)?;
        *set = take(&mut config, len)?;
        if !set.starts_with(&[(kind * 2) as u8, 1]) {
            return Err(Error::Container);
        }
    }
    let mut data = payload(file, meta, id)?;
    let len = number(&mut data, 4)?;
    let slice = take(&mut data, len)?;
    // 仅试解一张由单个 IDR 切片构成的静态图片，避免视频参考帧和并行图片。
    if !config.is_empty()
        || !data.is_empty()
        || !matches!(slice, [38 | 40, 1, flags, ..] if flags & 128 != 0)
    {
        return Err(Error::Unsupported);
    }
    Ok(Picture {
        width,
        height,
        sets,
        slice,
    })
}
