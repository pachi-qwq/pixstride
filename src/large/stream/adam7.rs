//! 用行缓冲和缓存目录中的暂存文件，把 Adam7 的七遍扫描还原为按 y 排列的完整行。

use super::{
    Adam7Staging, Container, RowShape, ScanRow, StreamReport, StreamSize, allocated, convert_row,
};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    os::windows::fs::OpenOptionsExt,
    time::{Duration, Instant},
};
use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

// 每一遍的首列、首行、列距、行距。前六遍覆盖所有偶数行，第七遍按顺序提供完整的奇数行。
const PASSES: [(u32, u32, u32, u32); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

pub(super) fn staging_bytes(size: StreamSize) -> u64 {
    u64::from(size.width) * 4 * u64::from(size.height.div_ceil(2))
}

pub(super) fn scan(
    mut reader: png::Reader<BufReader<File>>,
    shape: RowShape,
    staging: Adam7Staging<'_>,
    valid: impl Fn() -> bool,
    mut visit: impl FnMut(ScanRow<'_>, StreamSize) -> Result<()>,
    started: Instant,
) -> Result<StreamReport> {
    let RowShape {
        size,
        raw_len,
        color,
    } = shape;
    let row_len = size.width as usize * 4;
    ensure!(
        staging.bytes == staging_bytes(size),
        "Adam7 PNG 暂存空间与源图尺寸不符"
    );
    let mut scratch = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(staging.path)
        .context("创建 Adam7 暂存文件失败")?;
    let mut raw = allocated(raw_len)?;
    let mut packed = allocated(row_len)?;
    let mut complete = allocated(row_len)?;
    let mut decode = Duration::ZERO;
    let mut convert = Duration::ZERO;
    let mut visitor = Duration::ZERO;
    let mut offsets = [0u64; 6];
    let mut end = 0u64;
    let mut read_pass = |pass: usize, line: u32, samples: usize, output: &mut [u8]| {
        ensure!(valid(), "PNG 扫描已取消");
        let at = Instant::now();
        let interlace = reader.read_row(&mut raw)?;
        ensure!(
            matches!(interlace, Some(png::InterlaceInfo::Adam7(info))
                if info == png::Adam7Info::new(pass as u8 + 1, line, size.width)),
            "PNG 的 Adam7 行顺序有误"
        );
        decode += at.elapsed();
        let at = Instant::now();
        convert_row(&raw[..samples * color.samples()], output, color)?;
        convert += at.elapsed();
        Ok::<_, anyhow::Error>(())
    };
    // 每遍只写实际采样点。偶数行在第六遍后补齐，重组时一次只读目标行所需的采样。
    for (pass, &(x0, y0, dx, dy)) in PASSES[..6].iter().enumerate() {
        offsets[pass] = end;
        let samples = size.width.saturating_sub(x0).div_ceil(dx) as usize;
        if samples == 0 {
            continue;
        }
        let row = &mut packed[..samples * 4];
        for (line, y) in (y0..size.height).step_by(dy as usize).enumerate() {
            read_pass(pass, line as u32, samples, row)?;
            end += row.len() as u64;
            ensure!(end <= staging.bytes, "PNG 的 Adam7 暂存空间不足");
            scratch.write_all(row)?;
            if pass == 0 {
                let at = Instant::now();
                visit(ScanRow::Adam7Preview(y, row), size)?;
                visitor += at.elapsed();
            }
        }
    }
    ensure!(end == staging.bytes, "PNG 的 Adam7 暂存行数量不符");
    for y in 0..size.height {
        ensure!(valid(), "PNG 扫描已取消");
        if y % 2 == 0 {
            for (pass, &(x0, y0, dx, dy)) in PASSES[..6].iter().enumerate() {
                let samples = size.width.saturating_sub(x0).div_ceil(dx) as usize;
                if samples == 0 || y < y0 || (y - y0) % dy != 0 {
                    continue;
                }
                let row = &mut packed[..samples * 4];
                let line = u64::from((y - y0) / dy);
                scratch.seek(SeekFrom::Start(offsets[pass] + line * row.len() as u64))?;
                scratch.read_exact(row)?;
                for (i, pixel) in row.as_chunks::<4>().0.iter().enumerate() {
                    let x = x0 as usize + i * dx as usize;
                    complete[x * 4..x * 4 + 4].copy_from_slice(pixel);
                }
            }
        } else {
            read_pass(6, y / 2, size.width as usize, &mut complete)?;
        }
        let at = Instant::now();
        visit(ScanRow::Complete(y, &complete), size)?;
        visitor += at.elapsed();
    }
    let at = Instant::now();
    ensure!(
        reader.read_row(&mut raw)?.is_none(),
        "PNG 的 Adam7 行数过多"
    );
    reader.finish()?;
    decode += at.elapsed();
    ensure!(valid(), "PNG 扫描已取消");
    Ok(StreamReport {
        container: Container::Png,
        size,
        rows: size.height,
        owned_row_bytes: raw.capacity() + packed.capacity() + complete.capacity(),
        elapsed: started.elapsed(),
        decode_rows: decode,
        convert_rows: convert,
        visitor,
    })
}

#[cfg(test)]
mod tests;
