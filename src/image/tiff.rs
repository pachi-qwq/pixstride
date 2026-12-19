//! 普通解码和瓦片共用 TIFF 目录，按文件字节序读取标签，保留存储方向。

use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

/// 每页只读取有界的图像目录，像素和外部标签按需读取。
pub(crate) struct Directory {
    little: bool,
    entries: Vec<u8>,
}

impl Directory {
    pub(crate) fn read(file: &mut File) -> Result<Self> {
        let mut header = [0; 8];
        file.rewind()?;
        file.read_exact(&mut header)?;
        let little = &header[..2] == b"II";
        ensure!(little || &header[..2] == b"MM", "TIFF 字节序非法");
        let mut dir = Self {
            little,
            entries: Vec::new(),
        };
        ensure!(dir.uint(&header[2..4]) == 42, "TIFF 版本非法");
        let offset = dir.uint(&header[4..]);
        ensure!(
            offset >= 8 && offset < file.metadata()?.len(),
            "TIFF IFD 偏移超出文件长度"
        );
        file.seek(SeekFrom::Start(offset))?;
        let mut count = [0; 2];
        file.read_exact(&mut count)?;
        let count = dir.uint(&count);
        ensure!(count <= 512, "TIFF IFD 条目数 {count} 超过上限");
        dir.entries.resize(count as usize * 12, 0);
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
            .chunks_exact(12)
            .find(|e| self.uint(&e[..2]) == u64::from(tag))
    }

    /// Orientation 只接受一个 SHORT，缺失或非法时按正向显示。
    pub(crate) fn orientation(&self) -> u16 {
        self.entry(274)
            .filter(|e| self.uint(&e[2..4]) == 3 && self.uint(&e[4..8]) == 1)
            .map(|e| self.uint(&e[8..10]) as u16)
            .filter(|code| (1..=8).contains(code))
            .unwrap_or(1)
    }

    /// 几何字段只有一个值，BitsPerSample 可按分量重复，所有分量必须同位深。
    pub(crate) fn uniform(&self, file: &mut File, tag: u16) -> Result<Option<u32>> {
        let Some(e) = self.entry(tag) else {
            return Ok(None);
        };
        let count = self.uint(&e[4..8]);
        ensure!(
            count == 1 || (tag == 258 && (2..=4).contains(&count)),
            "TIFF 标签 {tag} 数量非法"
        );
        let step = match self.uint(&e[2..4]) {
            3 => 2,
            4 => 4,
            other => anyhow::bail!("TIFF 标签 {tag} 的类型 {other} 不受支持"),
        };
        let len = count as usize * step;
        let mut external = [0; 16];
        let data = if len <= 4 {
            &e[8..8 + len]
        } else {
            file.seek(SeekFrom::Start(self.uint(&e[8..])))?;
            file.read_exact(&mut external[..len])
                .context("TIFF 标签数据截断")?;
            &external[..len]
        };
        ensure!(
            data.chunks_exact(step).all(|s| s == &data[..step]),
            "TIFF 标签 {tag} 的分量取值不一致"
        );
        Ok(Some(self.uint(&data[..step]) as u32))
    }
}
