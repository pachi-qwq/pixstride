//! 普通解码和瓦片共用 TIFF 目录，按文件字节序读取标签，保留存储方向。

use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

/// 每页只读取有界的图像目录，像素和外部标签按需读取。
pub(crate) struct Directory {
    little: bool,
    slot: usize,
    entries: Vec<u8>,
}

impl Directory {
    fn header(file: &mut File) -> Result<(Self, u64)> {
        let mut header = [0; 8];
        file.rewind()?;
        file.read_exact(&mut header)?;
        let little = &header[..2] == b"II";
        ensure!(little || &header[..2] == b"MM", "TIFF 字节序非法");
        let mut dir = Self {
            little,
            slot: 4,
            entries: Vec::new(),
        };
        let offset = match dir.uint(&header[2..4]) {
            42 => dir.uint(&header[4..]),
            43 => {
                ensure!(
                    dir.uint(&header[4..6]) == 8 && header[6..] == [0, 0],
                    "BigTIFF 偏移宽度或保留位非法"
                );
                file.read_exact(&mut header).context("BigTIFF 文件头截断")?;
                dir.slot = 8;
                dir.uint(&header)
            }
            _ => anyhow::bail!("TIFF 版本非法"),
        };
        Ok((dir, offset))
    }

    fn entry_count(&self, file: &mut File, offset: u64, length: u64) -> Result<usize> {
        let count_size = if self.slot == 8 { 8 } else { 2 };
        ensure!(
            offset >= 2 * self.slot as u64 && offset < length,
            "TIFF IFD 偏移超出文件长度"
        );
        file.seek(SeekFrom::Start(offset))?;
        let mut count = [0; 8];
        file.read_exact(&mut count[..count_size])?;
        let count = self.uint(&count[..count_size]);
        ensure!(count <= 512, "TIFF IFD 条目数 {count} 超过上限");
        Ok(count as usize)
    }

    pub(crate) fn read(file: &mut File, page: Option<Page>) -> Result<Self> {
        let (mut dir, first) = Self::header(file)?;
        let offset = page.map_or(first, |p| p.offset);
        let length = file.metadata()?.len();
        let count = dir.entry_count(file, offset, length)?;
        dir.entries.resize(count * (4 + 2 * dir.slot), 0);
        file.read_exact(&mut dir.entries)
            .context("TIFF IFD 条目表截断")?;
        Ok(dir)
    }

    fn uint(&self, bytes: &[u8]) -> u64 {
        let mut slot = [0; 8];
        if self.little {
            slot[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(slot)
        } else {
            slot[8 - bytes.len()..].copy_from_slice(bytes);
            u64::from_be_bytes(slot)
        }
    }

    fn entry(&self, tag: u16) -> Option<&[u8]> {
        self.entries
            .chunks_exact(4 + 2 * self.slot)
            .find(|e| self.uint(&e[..2]) == u64::from(tag))
    }

    /// 仅在经典 TIFF 的四分色路径使用，防止 WIC 把额外分量或其他油墨解释为 CMYK。
    pub(crate) fn is_cmyk_strip_layout(&self, file: &mut File) -> Result<bool> {
        Ok(self.slot == 4
            && self.entry(258).is_some_and(|e| self.uint(&e[4..8]) == 4)
            && matches!(self.uniform(file, 259)?.unwrap_or(1), 1 | 5)
            && self.uniform(file, 284)?.unwrap_or(1) == 1
            && self.uniform(file, 332)?.unwrap_or(1) == 1
            && self.uniform(file, 339)?.unwrap_or(1) == 1
            && self.uniform(file, 334)?.unwrap_or(4) == 4
            && (322..=325)
                .chain([338])
                .all(|tag| self.entry(tag).is_none()))
    }

    /// Orientation 只接受一个 SHORT，缺失或非法时按正向显示。
    pub(crate) fn orientation(&self) -> u16 {
        self.entry(274)
            .filter(|e| self.uint(&e[2..4]) == 3 && self.uint(&e[4..4 + self.slot]) == 1)
            .map(|e| self.uint(&e[4 + self.slot..6 + self.slot]) as u16)
            .filter(|code| (1..=8).contains(code))
            .unwrap_or(1)
    }

    /// 几何字段只有一个值，BitsPerSample 可按分量重复，所有分量必须同位深。
    pub(crate) fn uniform(&self, file: &mut File, tag: u16) -> Result<Option<u32>> {
        let Some(e) = self.entry(tag) else {
            return Ok(None);
        };
        let count = self.uint(&e[4..4 + self.slot]);
        ensure!(
            count == 1 || (matches!(tag, 258 | 339) && (2..=4).contains(&count)),
            "TIFF 标签 {tag} 数量非法"
        );
        let step = match self.uint(&e[2..4]) {
            3 => 2,
            4 => 4,
            16 if self.slot == 8 => 8,
            other => anyhow::bail!("TIFF 标签 {tag} 的类型 {other} 不受支持"),
        };
        let len = count as usize * step;
        let mut external = [0; 32];
        let data = if len <= self.slot {
            &e[4 + self.slot..][..len]
        } else {
            file.seek(SeekFrom::Start(self.uint(&e[4 + self.slot..])))?;
            file.read_exact(&mut external[..len])
                .context("TIFF 标签数据截断")?;
            &external[..len]
        };
        ensure!(
            data.chunks_exact(step).all(|s| s == &data[..step]),
            "TIFF 标签 {tag} 的分量取值不一致"
        );
        Ok(Some(
            u32::try_from(self.uint(&data[..step])).context("TIFF 标签超过 32 位范围")?,
        ))
    }
}

use crate::large::stream::{self, Container, StreamBudget, StreamReport, StreamSize};
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn has_big_header(path: &Path) -> bool {
    let mut header = [0; 4];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && matches!(&header, b"II+\0" | b"MM\0+")
}

impl Directory {
    /// LONG8 偏移不能截成 u32。目录声明再多块也只按需读取当前槽位。
    fn chunk_value(&self, file: &mut File, tag: u16, count: u64, index: u64) -> Result<u64> {
        let entry = self
            .entry(tag)
            .with_context(|| format!("BigTIFF 缺少标签 {tag}"))?;
        ensure!(
            self.slot == 8 && self.uint(&entry[4..12]) == count && index < count,
            "BigTIFF 数据块数量不符"
        );
        let step = match self.uint(&entry[2..4]) {
            3 => 2,
            4 => 4,
            16 => 8,
            _ => anyhow::bail!("BigTIFF 偏移或长度类型非法"),
        };
        let inline = &entry[12..];
        if count <= 8 / step {
            return Ok(self.uint(&inline[(index * step) as usize..][..step as usize]));
        }
        let offset = index
            .checked_mul(step)
            .and_then(|n| self.uint(inline).checked_add(n))
            .context("BigTIFF 偏移溢出")?;
        file.seek(SeekFrom::Start(offset))?;
        let mut value = [0; 8];
        file.read_exact(&mut value[..step as usize])
            .context("BigTIFF 块表截断")?;
        Ok(self.uint(&value[..step as usize]))
    }
}

/// 一行原始采样在转成预乘 BGRA 前，先按文件字节序还原水平差分。
struct Samples {
    channels: usize,
    bytes: usize,
    little: bool,
    predictor: bool,
    white_zero: bool,
    straight: bool,
}

impl Samples {
    fn convert(&self, raw: &[u8], out: &mut [u8]) {
        let mut previous = [0u16; 4];
        for (src, dst) in raw
            .chunks_exact(self.channels * self.bytes)
            .zip(out.as_chunks_mut::<4>().0)
        {
            let mut components = [255; 4];
            for (i, s) in src.chunks_exact(self.bytes).enumerate() {
                let mut value = if self.bytes == 1 {
                    u16::from(s[0])
                } else if self.little {
                    u16::from_le_bytes([s[0], s[1]])
                } else {
                    u16::from_be_bytes([s[0], s[1]])
                };
                if self.predictor {
                    value = value.wrapping_add(previous[i]);
                    previous[i] = value;
                }
                components[i] = if self.bytes == 1 {
                    value as u8
                } else {
                    (value >> 8) as u8
                };
            }
            let [r, g, b, a] = components;
            if self.channels == 1 {
                let v = if self.white_zero { 255 - r } else { r };
                dst.copy_from_slice(&[v, v, v, 255]);
            } else {
                let color = |v| {
                    if self.straight {
                        super::premultiply_channel_pixels(v, a)
                    } else {
                        v
                    }
                };
                dst.copy_from_slice(&[color(b), color(g), color(r), a]);
            }
        }
    }
}

/// 条带逐行交付。横向分块的文件最多暂存一排瓦片，边缘填充不进入输出。
pub(crate) fn scan_big(
    path: &Path,
    page: Option<Page>,
    size: StreamSize,
    budget: StreamBudget,
    valid: impl Fn() -> bool,
    mut visit: impl FnMut(u32, &[u8], StreamSize) -> Result<()>,
) -> Result<StreamReport> {
    let started = Instant::now();
    let stride = stream::layout_any(size, budget)?;
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let dir = Directory::read(&mut file, page)?;
    let mut field =
        |tag, default| -> Result<u32> { Ok(dir.uniform(&mut file, tag)?.unwrap_or(default)) };
    ensure!(
        dir.slot == 8
            && field(256, 0)? == size.width
            && field(257, 0)? == size.height
            && dir.orientation() == size.exif_orientation(),
        "BigTIFF 目录在读取期间改变"
    );
    let compression = field(259, 1)?;
    ensure!(
        matches!(compression, 1 | 8 | 32946),
        "BigTIFF 仅支持无压缩和 Deflate"
    );
    let channels = field(277, 1)?;
    let photo = field(262, u32::MAX)?;
    let bits = field(258, 1)?;
    let predictor = field(317, 1)?;
    ensure!(
        matches!((photo, channels), (0 | 1, 1) | (2, 3 | 4))
            && matches!(bits, 8 | 16)
            && field(284, 1)? == 1
            && field(339, 1)? == 1
            && field(266, 1)? == 1
            && matches!(predictor, 1 | 2),
        "BigTIFF 需要 8 或 16 位无符号灰度或交错 RGB 像素"
    );
    let alpha = field(338, 0)?;
    ensure!(
        channels != 4 || matches!(alpha, 1 | 2),
        "BigTIFF 未指定透明度类型"
    );
    let samples = Samples {
        channels: channels as usize,
        bytes: (bits / 8) as usize,
        little: dir.little,
        predictor: predictor == 2,
        white_zero: photo == 0,
        straight: channels == 4 && alpha == 2,
    };
    let tiled = dir.entry(324).is_some();
    let (cw, ch, offset_tag, length_tag) = if tiled {
        (field(322, 0)?, field(323, 0)?, 324, 325)
    } else {
        (size.width, field(278, u32::MAX)?, 273, 279)
    };
    ensure!(cw > 0 && ch > 0, "BigTIFF 数据块尺寸为零");
    let columns = size.width.div_ceil(cw);
    let count = u64::from(columns) * u64::from(size.height.div_ceil(ch));
    let raw_len = (cw as usize)
        .checked_mul(samples.channels * samples.bytes)
        .context("BigTIFF 行宽溢出")?;
    let buffered = if tiled { ch.min(size.height) } else { 1 };
    let band_len = stride
        .checked_mul(buffered as usize)
        .context("BigTIFF 行数溢出")?;
    ensure!(
        raw_len.saturating_add(band_len) <= budget.decoder_bytes,
        "BigTIFF 瓦片行超过解码预算"
    );
    let mut raw = stream::allocated(raw_len)?;
    let mut band = stream::allocated(band_len)?;
    let mut decode = Duration::ZERO;
    let mut convert = Duration::ZERO;
    let mut visitor = Duration::ZERO;
    let mut delivered = 0;
    for j in 0..size.height.div_ceil(ch) {
        let lines = ch.min(size.height - j * ch);
        for i in 0..columns {
            ensure!(valid(), "BigTIFF 扫描已取消");
            let index = u64::from(j) * u64::from(columns) + u64::from(i);
            let offset = dir.chunk_value(&mut file, offset_tag, count, index)?;
            let len = dir.chunk_value(&mut file, length_tag, count, index)?;
            ensure!(
                offset >= 16 && len > 0 && offset.checked_add(len).is_some_and(|end| end <= length),
                "BigTIFF 数据块越界"
            );
            file.seek(SeekFrom::Start(offset))?;
            let source = (&mut file).take(len);
            let mut reader: Box<dyn Read + '_> = if compression == 1 {
                Box::new(source)
            } else {
                Box::new(flate2::read::ZlibDecoder::new(source))
            };
            let x = (i * cw) as usize * 4;
            let width = (size.width - i * cw).min(cw) as usize * 4;
            let stored = if tiled { ch } else { lines };
            ensure!(
                u64::from(stored) * raw_len as u64 <= budget.decoder_bytes as u64 || !tiled,
                "BigTIFF 单块超过解码预算"
            );
            for line in 0..stored {
                ensure!(valid(), "BigTIFF 扫描已取消");
                let at = Instant::now();
                reader.read_exact(&mut raw).context("BigTIFF 像素截断")?;
                decode += at.elapsed();
                if line >= lines {
                    continue;
                }
                let at = Instant::now();
                let start = if tiled { line as usize * stride + x } else { 0 };
                samples.convert(&raw, &mut band[start..start + width]);
                convert += at.elapsed();
                if !tiled {
                    let at = Instant::now();
                    visit(delivered, &band, size)?;
                    visitor += at.elapsed();
                    delivered += 1;
                }
            }
            ensure!(reader.read(&mut [0])? == 0, "BigTIFF 数据块含多余像素");
        }
        if tiled {
            for row in band.chunks_exact(stride).take(lines as usize) {
                ensure!(valid(), "BigTIFF 扫描已取消");
                let at = Instant::now();
                visit(delivered, row, size)?;
                visitor += at.elapsed();
                delivered += 1;
            }
        }
    }
    ensure!(
        valid() && delivered == size.height && file.metadata()?.len() == length,
        "BigTIFF 扫描已取消或文件发生变化"
    );
    Ok(StreamReport {
        container: Container::BigTiff,
        size,
        rows: delivered,
        owned_row_bytes: raw.capacity() + band.capacity(),
        elapsed: started.elapsed(),
        decode_rows: decode,
        convert_rows: convert,
        visitor,
    })
}

/// 普通图从 CPU 池申请整帧内存，再按静态图的方向规则转置。
pub(super) fn decode_big(
    identity: &super::SourceIdentity,
    budget: super::ImageBudget,
    valid: impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, super::memory::Charge)>,
) -> Result<super::DecodedImage> {
    let path = &identity.path;
    let page = identity.tiff_page();
    let size = stream::inspect_page(path, page)?;
    let (_, len, _) = super::checked_layout(size.width, size.height, budget)?;
    super::check_decode_current(&valid)?;
    let (mut pixels, charge) = allocate(len)?;
    scan_big(
        path,
        page,
        size,
        StreamBudget::default(),
        &valid,
        |y, row, _| {
            pixels[y as usize * row.len()..][..row.len()].copy_from_slice(row);
            Ok(())
        },
    )?;
    let code = size.exif_orientation();
    let (pixels, charge) = super::apply_orientation_bgra(
        pixels,
        charge,
        size.width as usize,
        size.height as usize,
        code,
        allocate,
    )?;
    let (width, height) = if code >= 5 {
        (size.height, size.width)
    } else {
        (size.width, size.height)
    };
    super::check_decode_current(&valid)?;
    ensure!(
        super::SourceIdentity::read(path)?.same_revision(identity),
        "图片在解码期间发生变化"
    );
    Ok(super::DecodedImage {
        source: identity.clone(),
        width,
        height,
        stride: width * 4,
        pixels,
        format: super::PixelFormat::Bgra8Premultiplied,
        animation_poster: None,
        _charge: Some(charge),
    })
}

/// 页号供 WIC 取帧，目录偏移供标签和 BigTIFF 读取。三者由同一次目录遍历生成。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Page {
    pub(crate) index: u32,
    pub(crate) total: u32,
    offset: u64,
}

/// 连续翻页始终记住最后显示成功的页面，读取失败时恢复它。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Turn {
    pub(crate) previous: Page,
    pub(crate) index: u32,
}

impl Page {
    pub(crate) fn target(self, pending: Option<Turn>, index: usize) -> Option<Turn> {
        let index = index.min(self.total as usize - 1) as u32;
        let current = pending.map_or(self.index, |p| p.index);
        (index != current).then_some(Turn {
            index,
            previous: pending.map_or(self, |p| p.previous),
        })
    }

    /// 连按从待显示页继续计算。越过首尾时返回 None，由目录导航选择相邻文件。
    pub(crate) fn step(self, pending: Option<Turn>, delta: isize) -> Option<usize> {
        let index = pending.map_or(self.index, |p| p.index) as usize;
        index
            .checked_add_signed(delta.signum())
            .filter(|&next| next < self.total as usize)
    }

    pub(crate) fn position(self) -> (usize, usize) {
        (self.index as usize + 1, self.total as usize)
    }

    /// 只走主目录的 NextIFD，不把缩略图或 EXIF 子目录当成页面。
    pub(crate) fn find(
        file: &mut File,
        index: u32,
        valid: impl Fn() -> bool,
    ) -> Result<Option<Self>> {
        let (dir, mut offset) = Directory::header(file)?;
        let mut visited = std::collections::HashSet::new();
        let mut selected = None;
        let length = file.metadata()?.len();
        while offset != 0 {
            super::check_decode_current(&valid)?;
            ensure!(
                visited.len() < 65_536 && visited.insert(offset),
                "TIFF 页数超限或目录循环"
            );
            if visited.len() - 1 == index as usize {
                selected = Some(offset);
            }
            let count = dir.entry_count(file, offset, length)?;
            file.seek(SeekFrom::Current((count * (4 + 2 * dir.slot)) as i64))?;
            let mut next = [0; 8];
            file.read_exact(&mut next[..dir.slot])
                .context("TIFF 下一页目录指针截断")?;
            offset = dir.uint(&next[..dir.slot]);
        }
        let offset = selected.context("TIFF 页码越界")?;
        Ok((visited.len() > 1).then_some(Self {
            index,
            total: visited.len() as u32,
            offset,
        }))
    }
}

/// 在身份线程读取页数。首页索引失败时仍交给 WIC，指定其他页失败则不能冒充首页。
pub(crate) fn identify(
    path: &Path,
    index: u32,
    valid: impl Fn() -> bool,
) -> Result<super::SourceIdentity> {
    let mut source = super::SourceIdentity::read(path)?;
    let named = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"));
    if index != 0 || (named && crate::large::cache::resides_local(path)) {
        let page = File::open(path)
            .map_err(anyhow::Error::from)
            .and_then(|mut f| Page::find(&mut f, index, &valid));
        super::check_decode_current(&valid)?;
        match page {
            Ok(Some(page)) => source.content = super::ImageContent::TiffPage(page),
            Err(e) if index != 0 => return Err(e),
            _ => {}
        }
    }
    Ok(source)
}
