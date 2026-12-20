//! 构建期渐进粗览预览：扫描 visitor 每 `f` 源行取一行、行内每 `f` 像素取一像素（最近邻），
//! 写入一块固定 CPU 缓冲；达到发布阈值时快照成 `Arc<OverviewFrame>` 交给 sink。
//!
//! 该模块不做任何文件、GPU 或线程操作，纯数据可单测；滤波（2x2 均值）属于金字塔路径，
//! 这里刻意不用——预览只要求快，不要求与瓦片逐像素一致。

use super::stream::StreamSize;
use anyhow::Result;
use std::sync::Arc;

/// 概览长边上限；采样因子保证概览宽高都不超过它，缓冲因此恒 ≤ 1024×1024×4 = 4 MiB。
const OVERVIEW_EDGE: u32 = 1024;
/// 概览缓冲的 Builder 预算上界（最坏情况：边长恰为 1024 且 f=1），已计入 `CacheBudget` 的
/// builder_owned 口径；任何几何下实际分配都不会超过它。
pub(crate) const OVERVIEW_BUDGET_BYTES: usize = OVERVIEW_EDGE as usize * OVERVIEW_EDGE as usize * 4;
/// 发布节流：每累计 32 条概览行（即 32f 源行）发布一次；首行与最后一行必发。
pub(crate) const OVERVIEW_PUBLISH_ROWS: u32 = 32;

/// 最近邻采样因子 f = max(1, ceil(max(w,h)/1024).next_power_of_two())；48k 图得 64。
pub(crate) fn sampling_factor(size: StreamSize) -> u32 {
    size.width
        .max(size.height)
        .div_ceil(OVERVIEW_EDGE)
        .next_power_of_two()
        .max(1)
}

/// 当前几何下概览缓冲的字节上界；与 `OverviewAccumulator::new` 的实际分配一致，供定价计费。
/// 公式上 ceil(长边/f) ≤ 1024，`min(OVERVIEW_BUDGET_BYTES)` 只是防御性硬顶。
pub(crate) fn budget_bytes(size: StreamSize) -> usize {
    let factor = sampling_factor(size);
    let (width, height) = overview_size(size, factor);
    (width as usize * height as usize * 4).min(OVERVIEW_BUDGET_BYTES)
}

fn overview_size(size: StreamSize, factor: u32) -> (u32, u32) {
    (size.width.div_ceil(factor), size.height.div_ceil(factor))
}

/// 一次发布的概览快照；`bytes` 只含已完成的 `rows` 行（无边框、BGRA 预乘、紧凑行距）。
/// Arc 跨线程只读传递，渲染线程据 `rows` 与上一帧的差集做增量上传。
#[derive(Debug)]
pub(crate) struct OverviewFrame {
    pub(crate) source: StreamSize,
    pub(crate) factor: u32,
    /// 概览列数，恒为 ceil(source.width / factor)。
    pub(crate) width: u32,
    /// 概览总行数，恒为 ceil(source.height / factor)。
    pub(crate) height: u32,
    /// 本帧已完成的行数（单调递增到 height）。
    pub(crate) rows: u32,
    pub(crate) bytes: Vec<u8>,
}

/// 发布回调：返回 false 表示代际已过期，采集器随即静默并释放 sink。
pub(crate) type OverviewSink<'a> = Box<dyn FnMut(Arc<OverviewFrame>) -> bool + Send + 'a>;

/// 扫描 visitor 的行入口：写入采样点、判定发布阈值、代际过期后自动停用。
pub(crate) struct OverviewCollector<'a> {
    source: StreamSize,
    factor: u32,
    width: u32,
    height: u32,
    /// 已写入的概览行数；即最后一行采样点所在的行 + 1。
    rows: u32,
    /// 上次发布时的行数。
    published: u32,
    buffer: Vec<u8>,
    sink: Option<OverviewSink<'a>>,
    publishes: u32,
}

impl<'a> OverviewCollector<'a> {
    /// 分配固定缓冲并接管 sink；分配失败返回 Err，调用方应降级为"无预览"而不是失败整个构建。
    pub(crate) fn new(size: StreamSize, sink: OverviewSink<'a>) -> Result<Self> {
        let factor = sampling_factor(size);
        let (width, height) = overview_size(size, factor);
        Ok(Self {
            source: size,
            factor,
            width,
            height,
            rows: 0,
            published: 0,
            buffer: super::stream::allocated(width as usize * height as usize * 4)?,
            sink: Some(sink),
            publishes: 0,
        })
    }

    /// 每个源行调用一次；`bgra` 是 convert 后的预乘 BGRA 行。
    pub(crate) fn on_row(&mut self, y: u32, bgra: &[u8]) {
        self.on_sampled_row(y, bgra, 1);
    }

    /// 第一遍 Adam7 包含坐标为 8 的倍数的行列。采样因子至少为 8 时，可直接发布精确采样。
    pub(crate) fn on_adam7_row(&mut self, y: u32, bgra: &[u8]) {
        if self.factor >= 8 {
            self.on_sampled_row(y, bgra, 8);
        }
    }

    fn on_sampled_row(&mut self, y: u32, bgra: &[u8], sample_step: u32) {
        if self.sink.is_none() || !y.is_multiple_of(self.factor) || y / self.factor < self.rows {
            return;
        }
        let row = (y / self.factor) as usize;
        let stride = self.width as usize * 4;
        let step = (self.factor / sample_step) as usize * 4;
        let output = &mut self.buffer[row * stride..][..stride];
        for (i, pixel) in output.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let src = i * step;
            pixel.copy_from_slice(&bgra[src..src + 4]);
        }
        self.rows = row as u32 + 1;
        let due = self.rows > self.published
            && (self.published == 0
                || self.rows - self.published >= OVERVIEW_PUBLISH_ROWS
                || self.rows == self.height);
        if !due {
            return;
        }
        let frame = Arc::new(OverviewFrame {
            source: self.source,
            factor: self.factor,
            width: self.width,
            height: self.height,
            rows: self.rows,
            bytes: self.buffer[..self.rows as usize * self.width as usize * 4].to_vec(),
        });
        self.published = self.rows;
        // sink 只在 Builder 线程内同步执行，不会重入本方法。
        let accepted = match self.sink.as_mut() {
            Some(sink) => sink(Arc::clone(&frame)),
            None => false,
        };
        if accepted {
            self.publishes += 1;
        } else {
            self.sink = None;
        }
    }

    /// 成功发布的次数，写入 CacheReport 供探针断言。
    pub(crate) fn publishes(&self) -> u32 {
        self.publishes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(width: u32, height: u32) -> StreamSize {
        StreamSize::new(width, height)
    }

    /// 采样因子公式与缓冲上界：48k 得 64 → 750×500 → 1.5 MiB；任何几何不得越过 4 MiB 预算。
    #[test]
    fn sampling_factor_bounds_overview_to_budget_for_all_sizes() {
        assert_eq!(sampling_factor(size(48000, 32000)), 64);
        assert_eq!(budget_bytes(size(48000, 32000)), 750 * 500 * 4);
        assert_eq!(sampling_factor(size(1024, 1024)), 1);
        assert_eq!(sampling_factor(size(1025, 7)), 2);
        assert_eq!(sampling_factor(size(1, 1)), 1);
        assert_eq!(sampling_factor(size(u32::MAX, 1)), 1 << 22);
        for (w, h) in [
            (1, 1),
            (1024, 1024),
            (1025, 1025),
            (2048, 1),
            (48000, 32000),
            (u32::MAX, u32::MAX),
        ] {
            assert!(
                budget_bytes(size(w, h)) <= OVERVIEW_BUDGET_BYTES,
                "{w}x{h} 概览超过预算"
            );
        }
    }

    /// 采样必须是最近邻：概览像素逐字节等于源像素 (x*f, y*f) 的 BGRA，不做任何滤波。
    #[test]
    fn gather_is_nearest_neighbour_and_grows_monotonically() {
        let source = size(5, 3);
        // f=1 时 5×3 图全量入缓冲；用外部 sink 收集发布序列。
        let mut got: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut collector = OverviewCollector::new(
            source,
            Box::new(|frame| {
                got.push((frame.rows, frame.bytes.clone()));
                true
            }),
        )
        .unwrap();
        for y in 0..3u32 {
            let mut row = vec![0u8; 5 * 4];
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                px.copy_from_slice(&[(x as u32 * 10 + y) as u8, 7, 9, 255]);
            }
            collector.on_row(y, &row);
        }
        assert_eq!(collector.publishes(), 2);
        // 释放 collector 对 got 的可变借用后再断言内容。
        drop(collector);
        assert_eq!(
            got.iter().map(|(rows, _)| *rows).collect::<Vec<_>>(),
            vec![1, 3]
        );
        let last = &got[1].1;
        assert_eq!(last.len(), 5 * 3 * 4);
        for y in 0..3usize {
            for x in 0..5usize {
                assert_eq!(
                    last[(y * 5 + x) * 4..(y * 5 + x) * 4 + 4],
                    [(x as u32 * 10 + y as u32) as u8, 7, 9, 255],
                    "采样点 ({x},{y}) 不是最近邻原值"
                );
            }
        }
    }

    /// 节流序列：f=1 的 35 行小图必须在首行、每满 32 行、以及最后一行发布，行数单调到全高。
    #[test]
    fn publish_thresholds_are_first_then_every_32_then_complete() {
        let mut got = Vec::new();
        let mut collector = OverviewCollector::new(
            size(4, 35),
            Box::new(|frame| {
                got.push(frame.rows);
                true
            }),
        )
        .unwrap();
        let row = vec![3u8; 16];
        for y in 0..35u32 {
            collector.on_row(y, &row);
        }
        assert_eq!(collector.publishes(), 3);
        drop(collector);
        assert_eq!(got, vec![1, 33, 35]);
    }

    /// sink 返回 false（代际过期）后采集器静默：不再回调、不再计次。
    #[test]
    fn collector_stops_after_sink_rejects() {
        let mut calls = 0usize;
        let mut collector = OverviewCollector::new(
            size(2, 4),
            Box::new(|_| {
                calls += 1;
                false
            }),
        )
        .unwrap();
        let row = vec![0u8; 8];
        for y in 0..4u32 {
            collector.on_row(y, &row);
        }
        assert_eq!(collector.publishes(), 0);
        drop(collector);
        assert_eq!(calls, 1);
    }
}
