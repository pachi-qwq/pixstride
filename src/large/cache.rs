//! 顺序扫描一次 PNG，构建带边框的原始 PBGRA8 分块金字塔；只有完整校验并原子发布的缓存可复用。

use super::stream::{self, PngSize, StreamBudget};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, UNIX_EPOCH},
};

const MAGIC: &[u8; 8] = b"PXSTILE1";
const VERSION: u32 = 1;
const MAX_TILES: usize = 262_144;
const MAX_INDEX: u64 = 16 * 1024 * 1024;

/// 磁盘和 Builder 有独立预算；超过 2 GiB 的覆盖值只能在负责人批准后配置。
#[derive(Clone, Copy, Debug)]
pub(crate) struct CacheBudget {
    pub(crate) disk_bytes: u64,
    pub(crate) builder_bytes: usize,
    pub(crate) tile_edge: u32,
}
impl Default for CacheBudget {
    fn default() -> Self {
        Self {
            disk_bytes: 2 * 1024 * 1024 * 1024,
            builder_bytes: 128 * 1024 * 1024,
            tile_edge: 1024,
        }
    }
}

/// 一层的尺寸与索引范围，层 0 为原始像素；相邻层按 ceil(size/2) 缩小。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Level {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) first: usize,
    pub(crate) columns: u32,
    pub(crate) rows: u32,
}

/// 固定索引条目；offset/length 均为 u64，像素包含四边各一个采样边框。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tile {
    pub(crate) level: u32,
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) offset: u64,
    pub(crate) length: u64,
    pub(crate) crc: u32,
}

/// 只含有界索引与几何信息，不含整层像素。
#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub(crate) size: PngSize,
    pub(crate) edge: u32,
    pub(crate) levels: Vec<Level>,
    pub(crate) tiles: Vec<Tile>,
    pub(crate) bytes: u64,
}
impl Plan {
    /// 只生成有界索引，检查尺寸、Tile 数和 u64 偏移；不分配图片像素。
    pub(crate) fn new(size: PngSize, edge: u32) -> Result<Self> {
        ensure!([512, 1024, 2048].contains(&edge), "不支持的 Tile 尺寸");
        stream::row_layout(size, StreamBudget::default())?;
        let mut levels = Vec::new();
        let mut tiles = Vec::new();
        let mut bytes = 0u64;
        let (mut width, mut height) = (size.width, size.height);
        loop {
            let columns = width.div_ceil(edge);
            let rows = height.div_ceil(edge);
            let count = u64::from(columns) * u64::from(rows);
            ensure!(
                count + tiles.len() as u64 <= MAX_TILES as u64,
                "Tile 索引超过预算"
            );
            tiles
                .try_reserve(count as usize)
                .context("Tile 索引内存分配失败")?;
            let level = levels.len() as u32;
            levels.push(Level {
                width,
                height,
                first: tiles.len(),
                columns,
                rows,
            });
            for y in 0..rows {
                for x in 0..columns {
                    let w = (width - x * edge).min(edge);
                    let h = (height - y * edge).min(edge);
                    let length = u64::from(w + 2)
                        .checked_mul(u64::from(h + 2))
                        .and_then(|v| v.checked_mul(4))
                        .context("Tile 大小溢出")?;
                    tiles.push(Tile {
                        level,
                        x,
                        y,
                        width: w,
                        height: h,
                        offset: bytes,
                        length,
                        crc: 0,
                    });
                    bytes = bytes.checked_add(length).context("缓存大小溢出")?;
                }
            }
            if width == 1 && height == 1 {
                break;
            }
            width = width.div_ceil(2);
            height = height.div_ceil(2);
        }
        Ok(Self {
            size,
            edge,
            levels,
            tiles,
            bytes,
        })
    }
    pub(crate) fn tile_id(&self, level: usize, x: u32, y: u32) -> Option<usize> {
        let l = self.levels.get(level)?;
        (x < l.columns && y < l.rows).then_some(l.first + (y * l.columns + x) as usize)
    }
}

/// 比长度/时间戳多检查文件首、中、尾各 64 KiB；仍不是完整内容哈希。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    path: Vec<u8>,
    len: u64,
    modified: u128,
    samples: [u32; 3],
}
impl Stamp {
    fn read(path: &Path) -> Result<Self> {
        ensure_local(path)?;
        let p = fs::canonicalize(path)?;
        let m = fs::metadata(&p)?;
        let path = p
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect();
        let len = m.len();
        let modified = m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
        let mut file = File::open(p)?;
        let mut samples = [0; 3];
        let mut buf = [0u8; 65536];
        for (i, offset) in [0, len.saturating_sub(65536) / 2, len.saturating_sub(65536)]
            .into_iter()
            .enumerate()
        {
            file.seek(SeekFrom::Start(offset))?;
            let count = usize::try_from((len - offset).min(65536))?;
            file.read_exact(&mut buf[..count])?;
            samples[i] = crc32fast::hash(&buf[..count]);
        }
        Ok(Self {
            path,
            len,
            modified,
            samples,
        })
    }
    fn key(&self) -> String {
        let mut h = crc32fast::Hasher::new();
        h.update(&self.path);
        h.update(&self.len.to_le_bytes());
        h.update(&self.modified.to_le_bytes());
        for s in self.samples {
            h.update(&s.to_le_bytes());
        }
        format!("cache-{:08x}-{:016x}", h.finalize(), self.len)
    }
}

/// 只查文件属性，拒绝可能触发云端回调取回的占位文件；不请求下载或改变驻留状态。
pub(crate) fn ensure_local(path: &Path) -> Result<()> {
    let attrs = fs::metadata(path)?.file_attributes();
    check_local_attributes(attrs)
}

/// 属性预检不打开像素流，供源身份检查在 canonicalize 之前共用。
pub(crate) fn check_local_attributes(attrs: u32) -> Result<()> {
    ensure!(
        attrs & (0x1000 | 0x40000 | 0x400000) == 0,
        "PNG 不在本地或需要云端取回；请先自行确认下载，不会自动读取"
    );
    Ok(())
}

/// 已发布缓存持有只读 File，拒绝其他实例删除该数据文件；通过 Windows `seek_read` 支持无锁并发读取。
#[derive(Debug)]
pub(crate) struct DiskCache {
    pub(crate) plan: Plan,
    file: File,
    pub(crate) directory: PathBuf,
}

#[derive(Debug)]
pub(crate) struct TilePixels {
    pub(crate) id: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bytes: Vec<u8>,
}

impl DiskCache {
    /// 在后台读取一块并验证 CRC；返回独立拥有的带边框像素，禁止在 Render/UI Thread 调用。
    pub(crate) fn read_tile(&self, id: usize) -> Result<TilePixels> {
        self.read_tile_profiled(id).map(|(pixels, _)| pixels)
    }
    /// 分离分配、文件锁/Seek/Read 和 CRC；文件阶段仍包含 OS 缓存与调度等待。
    pub(crate) fn read_tile_profiled(&self, id: usize) -> Result<(TilePixels, ReadProfile)> {
        let t = self.plan.tiles.get(id).context("Tile 索引越界")?;
        let at = Instant::now();
        let mut bytes = stream::allocated(usize::try_from(t.length)?)?;
        let allocation = at.elapsed();
        let at = Instant::now();
        #[cfg(test)]
        if let Some(delay) = std::env::var("PIXSTRIDE_TILE_TEST_READ_DELAY_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            // 只供独立 Release 诊断模拟慢存储，不存在于正式可执行文件，也不冒充真实磁盘耗时。
            std::thread::sleep(Duration::from_millis(delay.min(100)));
        }
        read_exact_at(&self.file, t.offset, &mut bytes)?;
        let file_read = at.elapsed();
        let at = Instant::now();
        ensure!(
            crc32fast::hash(&bytes) == t.crc,
            "Tile CRC 校验失败，请清理该图片缓存后重建"
        );
        let crc = at.elapsed();
        Ok((
            TilePixels {
                id,
                width: t.width + 2,
                height: t.height + 2,
                bytes,
            },
            ReadProfile {
                allocation,
                file_read,
                crc,
            },
        ))
    }
}

/// 每块 CPU 读取阶段的耗时；不包含 Worker 排队、答复背压或 GPU 调用。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ReadProfile {
    pub(crate) allocation: Duration,
    pub(crate) file_read: Duration,
    pub(crate) crc: Duration,
}

/// 构建分项为嵌套计时；scan 包含写入，不能把所有字段直接相加。
#[derive(Debug, Default)]
pub(crate) struct BuildProfile {
    pub(crate) reserve: Duration,
    pub(crate) writes: WriteProfile,
    pub(crate) checksum: Duration,
    pub(crate) data_sync: Duration,
    pub(crate) index_sync: Duration,
    pub(crate) publish: Duration,
}

/// 逐行写入的调用次数、字节和 Seek/Write 累计耗时；不含最终 sync_all。
#[derive(Debug, Default)]
pub(crate) struct WriteProfile {
    pub(crate) calls: u64,
    pub(crate) bytes: u64,
    pub(crate) elapsed: Duration,
}

/// 单个活动 Tile 的行批量缓冲与行内 CRC 状态。
struct TileSlot {
    start_row: u32,
    next_row: u32,
    rows: u32,
    buf: Vec<u8>,
}

/// 借用单个输出流，按 Tile 批量顺序写出并在行内计算 CRC32；总缓冲严格受 Builder 预算约束。
struct RowWriter<'a, W> {
    output: &'a mut W,
    profile: WriteProfile,
    slots: Vec<Option<TileSlot>>,
    hashers: Vec<crc32fast::Hasher>,
    completed: Vec<bool>,
    pool: Vec<Vec<u8>>,
    max_rows_per_flush: u32,
    strip_budget: usize,
    live_bytes: usize,
    next_flush_id: usize,
    padded: Vec<u8>,
    previous: Vec<Vec<u8>>,
    has_previous: Vec<bool>,
    smaller: Vec<Vec<u8>>,
}

impl<'a, W: Write + Seek> RowWriter<'a, W> {
    fn new(plan: &Plan, output: &'a mut W, strip_budget: usize) -> Result<Self> {
        let count = plan.tiles.len();
        // 行批预算必须按“同一时刻活跃的槽位”分摊。所有层在同一次扫描里并行推进，每条带的
        // 每一列都在积累行批；相邻带交接时新旧两带的槽位还会短暂共存（push_row 先补上带末行，
        // 再写本带，最后一行再开出下一带首行）。若按单个 Tile 估算，每个活跃槽位都按整份预算
        // 预留，合计瞬间超支，预留退化成每次只增一行，写盘碎成约 5 KB/次。
        let concurrent_tiles = plan
            .levels
            .iter()
            .enumerate()
            .map(|(level, l)| {
                l.columns as usize * 2
                    + plan
                        .levels
                        .get(level + 1)
                        .map_or(0, |next| next.columns as usize)
            })
            .sum::<usize>()
            .max(1);
        let max_tile_rows = (plan.edge as usize) + 2;
        // 槽位行宽只取决于 Tile 边长，与层宽无关。
        let slot_row_bytes = (plan.edge as usize + 2) * 4;
        let max_rows_per_flush = if strip_budget == 0 {
            1
        } else {
            (strip_budget / concurrent_tiles / slot_row_bytes.max(1)).clamp(1, max_tile_rows) as u32
        };
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(count)
            .context("Tile 写入槽分配失败")?;
        slots.resize_with(count, || None);
        let mut hashers = Vec::new();
        hashers
            .try_reserve_exact(count)
            .context("Tile 行内 CRC 分配失败")?;
        hashers.resize_with(count, crc32fast::Hasher::new);
        let mut completed = Vec::new();
        completed
            .try_reserve_exact(count)
            .context("Tile 完成标记分配失败")?;
        completed.resize(count, false);
        let max_stride = (plan.edge as usize + 2) * 4;
        let padded = stream::allocated(max_stride)?;
        let mut previous = Vec::with_capacity(plan.levels.len());
        let mut smaller = Vec::with_capacity(plan.levels.len());
        for (i, l) in plan.levels.iter().enumerate() {
            if i + 1 < plan.levels.len() {
                previous.push(stream::allocated(l.width as usize * 4)?);
                smaller.push(stream::allocated(plan.levels[i + 1].width as usize * 4)?);
            } else {
                previous.push(Vec::new());
                smaller.push(Vec::new());
            }
        }
        Ok(Self {
            output,
            profile: WriteProfile::default(),
            slots,
            hashers,
            completed,
            pool: Vec::new(),
            max_rows_per_flush,
            strip_budget,
            live_bytes: 0,
            next_flush_id: 0,
            padded,
            previous,
            has_previous: vec![false; plan.levels.len()],
            smaller,
        })
    }

    fn flush_slot(&mut self, tile: &Tile, id: usize, recycle: bool) -> Result<()> {
        let Some(slot) = self.slots[id].as_mut() else {
            return Ok(());
        };
        if !slot.buf.is_empty() {
            let stride = (tile.width as usize + 2) * 4;
            let at = Instant::now();
            self.output.seek(SeekFrom::Start(
                tile.offset + u64::from(slot.start_row) * stride as u64,
            ))?;
            self.output.write_all(&slot.buf)?;
            self.profile.elapsed += at.elapsed();
            self.profile.calls += 1;
            self.profile.bytes += slot.buf.len() as u64;
            slot.start_row += slot.rows;
            slot.rows = 0;
            slot.buf.clear();
        }
        if recycle {
            if let Some(slot) = self.slots[id].take() {
                let cap = slot.buf.capacity();
                if self.live_bytes <= self.strip_budget && cap > 0 {
                    self.pool.push(slot.buf);
                } else {
                    self.live_bytes = self.live_bytes.saturating_sub(cap);
                }
            }
        }
        Ok(())
    }

    fn release_pooled_memory(&mut self, target_bytes: usize) {
        while self.live_bytes > target_bytes {
            let Some(buf) = self.pool.pop() else {
                break;
            };
            self.live_bytes = self.live_bytes.saturating_sub(buf.capacity());
        }
    }

    fn write_row(&mut self, plan: &Plan, id: usize, y: u32, row: &[u8]) -> Result<()> {
        let tile = &plan.tiles[id];
        let stride = (tile.width as usize + 2) * 4;
        ensure!(
            row.len() == stride && y < tile.height + 2,
            "Tile 行布局错误"
        );
        let is_last = y == tile.height + 1;

        // 严格验证单调行序，保证行内 CRC32 与整块落盘字节完全一致。
        if let Some(slot) = self.slots[id].as_ref() {
            ensure!(slot.next_row == y, "Tile 行写入顺序非法");
        } else {
            ensure!(y == 0, "Tile 首行必须从 0 开始");
        }
        self.hashers[id].update(row);

        // 预算为零时直接落盘（用于测试立即写入语义）。
        if self.strip_budget == 0 {
            let at = Instant::now();
            self.output
                .seek(SeekFrom::Start(tile.offset + u64::from(y) * stride as u64))?;
            self.output.write_all(row)?;
            self.profile.elapsed += at.elapsed();
            self.profile.calls += 1;
            self.profile.bytes += row.len() as u64;
            if is_last {
                self.completed[id] = true;
            }
            return Ok(());
        }

        let target_rows = self.max_rows_per_flush.min(tile.height + 2) as usize;
        let target_bytes = target_rows * stride;
        if self.slots[id].is_none() {
            let buf = if let Some(mut recycled) = self.pool.pop() {
                recycled.clear();
                recycled
            } else {
                let mut v = Vec::new();
                // 过渡行（第 0 行）先只按需增长，避免同条带边界瞬时占用双倍预算。
                let initial = if y == 0 && tile.height + 2 > 1 {
                    stride
                } else {
                    target_bytes.min(
                        self.strip_budget
                            .saturating_sub(self.live_bytes)
                            .max(stride),
                    )
                };
                if v.try_reserve_exact(initial).is_ok() {
                    self.live_bytes = self.live_bytes.saturating_add(v.capacity());
                }
                v
            };
            self.slots[id] = Some(TileSlot {
                start_row: y,
                next_row: y,
                rows: 0,
                buf,
            });
        }

        // 若追加当前行可能超出剩余动态预算，先释放空闲池内存，再刷出最靠前的活动块并回收其容量。
        let need_grow = {
            let slot = self.slots[id].as_ref().unwrap();
            slot.buf.len() + stride > slot.buf.capacity()
        };
        if need_grow && self.live_bytes + stride > self.strip_budget {
            self.release_pooled_memory(self.strip_budget.saturating_sub(stride));
        }
        if need_grow && self.live_bytes + stride > self.strip_budget {
            // 优先选出最靠前且已有足够批量（至少 64 行）的活动块：既避免 1 行碎片，也不跳到高层末尾触发 NTFS 清零。
            let min_chunk = stride.saturating_mul(64);
            let mut candidate: Option<usize> = None;
            let mut fallback: Option<usize> = None;
            for (other_id, opt) in self.slots.iter().enumerate() {
                if other_id != id {
                    if let Some(s) = opt {
                        if s.buf.len() >= min_chunk {
                            candidate = Some(other_id);
                            break;
                        }
                        if !s.buf.is_empty() && fallback.is_none() {
                            fallback = Some(other_id);
                        }
                    }
                }
            }
            if let Some(other_id) = candidate.or(fallback) {
                let recycle = self.completed[other_id];
                self.flush_slot(&plan.tiles[other_id], other_id, recycle)?;
                if !recycle {
                    if let Some(slot) = self.slots[other_id].as_mut() {
                        let old_cap = slot.buf.capacity();
                        slot.buf = Vec::new();
                        self.live_bytes = self.live_bytes.saturating_sub(old_cap);
                    }
                } else {
                    self.release_pooled_memory(self.strip_budget.saturating_sub(stride));
                }
            }
        }

        let reached_batch = {
            let slot = self.slots[id].as_mut().unwrap();
            let old_cap = slot.buf.capacity();
            if slot.buf.len() + stride > old_cap {
                let desired = target_bytes
                    .min(
                        self.strip_budget
                            .saturating_sub(self.live_bytes.saturating_sub(old_cap))
                            .max(slot.buf.len() + stride),
                    )
                    .max(slot.buf.len() + stride);
                let extra = desired.saturating_sub(slot.buf.len());
                slot.buf
                    .try_reserve(extra)
                    .context("Tile 批量缓冲内存分配失败")?;
                let new_cap = slot.buf.capacity();
                self.live_bytes = self.live_bytes.saturating_sub(old_cap) + new_cap;
            }
            slot.buf.extend_from_slice(row);
            slot.rows += 1;
            slot.next_row += 1;
            slot.rows >= self.max_rows_per_flush || slot.buf.len() >= target_bytes
        };

        if is_last {
            self.completed[id] = true;
            // 按严格递增的 Tile 偏移顺序刷盘，避免高层小块提前跳到文件末尾触发 NTFS 同步清零。
            while self.next_flush_id < self.completed.len() && self.completed[self.next_flush_id] {
                let flush_id = self.next_flush_id;
                self.flush_slot(&plan.tiles[flush_id], flush_id, true)?;
                self.next_flush_id += 1;
            }
        } else if reached_batch && id == self.next_flush_id {
            self.flush_slot(tile, id, false)?;
        }
        Ok(())
    }

    fn finalize_crcs(mut self, plan: &mut Plan) -> Result<WriteProfile> {
        for (id, tile) in plan.tiles.iter_mut().enumerate() {
            if self.slots[id].is_some() {
                self.flush_slot(tile, id, true)?;
            }
            ensure!(self.completed[id], "Tile {id} 未完整写入所有行");
            let hasher = std::mem::take(&mut self.hashers[id]);
            tile.crc = hasher.finalize();
        }
        Ok(self.profile)
    }
}

/// 本次构建或复用的应用侧测量。cache_hit 不表示所有 Tile 已载入 RAM/VRAM。
#[derive(Debug)]
pub(crate) struct CacheReport {
    pub(crate) cache_hit: bool,
    pub(crate) elapsed: Duration,
    pub(crate) scan: Option<stream::StreamReport>,
    pub(crate) builder_owned_bytes: usize,
    pub(crate) phases: BuildProfile,
}

fn encode(stamp: &Stamp, plan: &Plan) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    b.extend_from_slice(MAGIC);
    for n in [
        VERSION,
        plan.edge,
        plan.size.width,
        plan.size.height,
        plan.tiles.len() as u32,
        stamp.path.len() as u32,
    ] {
        b.extend_from_slice(&n.to_le_bytes());
    }
    b.extend_from_slice(&stamp.len.to_le_bytes());
    b.extend_from_slice(&stamp.modified.to_le_bytes());
    for n in stamp.samples {
        b.extend_from_slice(&n.to_le_bytes());
    }
    b.extend_from_slice(&stamp.path);
    for t in &plan.tiles {
        for n in [t.level, t.x, t.y, t.width, t.height] {
            b.extend_from_slice(&n.to_le_bytes());
        }
        b.extend_from_slice(&t.offset.to_le_bytes());
        b.extend_from_slice(&t.length.to_le_bytes());
        b.extend_from_slice(&t.crc.to_le_bytes());
    }
    ensure!(b.len() as u64 <= MAX_INDEX, "缓存索引过大");
    let crc = crc32fast::hash(&b);
    b.extend_from_slice(&crc.to_le_bytes());
    Ok(b)
}

struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(self.0.len() >= n, "缓存索引截断");
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
}

fn open_cache(directory: &Path, expected: &Stamp) -> Result<DiskCache> {
    let meta = directory.join("index.bin");
    ensure!(fs::metadata(&meta)?.len() <= MAX_INDEX, "缓存索引超过上限");
    let b = fs::read(meta)?;
    ensure!(b.len() >= 4, "缓存索引截断");
    let end = b.len() - 4;
    ensure!(
        crc32fast::hash(&b[..end]) == u32::from_le_bytes(b[end..].try_into()?),
        "缓存索引 CRC 错误"
    );
    let mut c = Cursor(&b[..end]);
    ensure!(
        c.take(8)? == MAGIC && c.u32()? == VERSION,
        "缓存格式版本不兼容"
    );
    let edge = c.u32()?;
    let size = PngSize {
        width: c.u32()?,
        height: c.u32()?,
    };
    let count = c.u32()? as usize;
    let path_len = c.u32()? as usize;
    ensure!(path_len <= 65536, "缓存源路径过长");
    let len = c.u64()?;
    let modified = u128::from_le_bytes(c.take(16)?.try_into()?);
    let samples = [c.u32()?, c.u32()?, c.u32()?];
    let path = c.take(path_len)?.to_vec();
    ensure!(
        Stamp {
            path,
            len,
            modified,
            samples
        } == *expected,
        "缓存源修订已失效"
    );
    let mut plan = Plan::new(size, edge)?;
    ensure!(count == plan.tiles.len(), "缓存 Tile 数量不符");
    for t in &mut plan.tiles {
        ensure!(
            [c.u32()?, c.u32()?, c.u32()?, c.u32()?, c.u32()?]
                == [t.level, t.x, t.y, t.width, t.height]
                && c.u64()? == t.offset
                && c.u64()? == t.length,
            "缓存 Tile 几何或偏移非法"
        );
        t.crc = c.u32()?;
    }
    ensure!(c.0.is_empty(), "缓存索引存在尾部数据");
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(directory.join("pixels.bin"))?;
    ensure!(file.metadata()?.len() == plan.bytes, "缓存数据长度不符");
    Ok(DiskCache {
        plan,
        file,
        directory: directory.to_owned(),
    })
}

fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Tile 像素文件读取提前结束",
            ));
        }
        offset = offset
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Tile 读取偏移溢出"))?;
        buf = &mut buf[n..];
    }
    Ok(())
}

/// 返回该缓存所在卷的可用字节；只查询空间，不修改文件或系统设置。
pub(crate) fn free_bytes(path: &Path) -> Result<u64> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0;
    // SAFETY: 路径以 NUL 结束并在同步调用期间存活；free 是有效的 u64 输出槽。
    unsafe {
        windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            windows::core::PCWSTR(wide.as_ptr()),
            Some(&mut free),
            None,
            None,
        )
    }?;
    Ok(free)
}

struct PartialBuild(PathBuf);
impl PartialBuild {
    /// 初始化期间以本次原子创建的句柄证明归属；短 owner 尚不能交给后续扫描回收。
    fn create(path: &Path, write_owner: impl FnOnce(&mut File) -> io::Result<()>) -> Result<Self> {
        fs::create_dir(path)?;
        let directory = pin_directory(path, true)?;
        let result = (|| -> Result<Self> {
            let mut owner = OpenOptions::new()
                .write(true)
                .access_mode(GENERIC_WRITE_ACCESS | DELETE_ACCESS)
                .create_new(true)
                .share_mode(0)
                .custom_flags(OPEN_REPARSE_POINT)
                .open(path.join("owner"))?;
            if let Err(error) = write_owner(&mut owner) {
                // create_new 与存活的排他句柄证明该文件由本次创建，不依赖尚未写完整的标记。
                let _ = delete_handle(owner);
                return Err(error.into());
            }
            Ok(Self(path.to_owned()))
        })();
        if result.is_err() {
            // 只尝试删除同一句柄指向的空目录；外来成员或清理被拒绝时保留，原始错误继续返回。
            let _ = delete_handle(directory);
        }
        result
    }
}
impl Drop for PartialBuild {
    fn drop(&mut self) {
        // 只回收有 owner 的平面半成品；失败留待下一次 miss，不递归删除外来内容。
        let _ = remove_inactive(&self.0);
    }
}

const REPARSE_POINT: u32 = 0x400;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const DELETE_ACCESS: u32 = 0x0001_0000;
const GENERIC_READ_ACCESS: u32 = 0x8000_0000;
const GENERIC_WRITE_ACCESS: u32 = 0x4000_0000;

/// 句柄拒绝共享删除，固定检查中的目录名称；不跟随最后一段的 junction/symlink。
fn pin_directory(path: &Path, delete: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .access_mode(GENERIC_READ_ACCESS | if delete { DELETE_ACCESS } else { 0 })
        .share_mode(3)
        .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "拒绝操作重解析或非目录缓存",
        ));
    }
    Ok(file)
}

fn optional_file(result: io::Result<File>) -> io::Result<Option<File>> {
    match result {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn is_owner(file: &mut File) -> io::Result<bool> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & REPARSE_POINT != 0 || metadata.len() != 8
    {
        return Ok(false);
    }
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    Ok(&bytes == MAGIC)
}

/// 仅给已验证的同一个句柄设置删除状态；调用返回后由 File 的析构关闭句柄。
fn delete_handle(file: File) -> Result<()> {
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
        },
    };
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: File 独占拥有有效的 DELETE 句柄，直到同步调用完成后才关闭；
    // disposition 的类型、大小与 FileDispositionInfo 匹配，不通过路径重新解析对象。
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }?;
    Ok(())
}

fn known_children(path: &Path) -> Result<()> {
    for (count, entry) in fs::read_dir(path)?.enumerate() {
        let entry = entry?;
        if count >= 3
            || !["owner", "index.bin", "pixels.bin"]
                .iter()
                .any(|n| entry.file_name() == *n)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "缓存含未知成员，保留目录",
            )
            .into());
        }
    }
    Ok(())
}

fn remove_inactive(path: &Path) -> Result<()> {
    remove_inactive_with(path, delete_handle)
}

// delete 取得 File 所有权；失败时仍由 RAII 关闭，测试可精确注入部分删除失败。
fn remove_inactive_with(path: &Path, delete: impl Fn(File) -> Result<()>) -> Result<()> {
    // 根 lease 串行化合作实例；目录固定到删除结束。所有文件先取得排他句柄，
    // 活动 Reader 导致共享冲突时还未删除任何成员，索引和 owner 均保持完整。
    let directory = pin_directory(path, true)?;
    let mut owner = OpenOptions::new()
        .read(true)
        .access_mode(GENERIC_READ_ACCESS | DELETE_ACCESS)
        .share_mode(0)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path.join("owner"))?;
    if !is_owner(&mut owner)? || owner.metadata()?.permissions().readonly() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "不能证明缓存归属或 owner 不可删除",
        )
        .into());
    }
    known_children(path)?;
    let mut files = Vec::with_capacity(2);
    for name in ["index.bin", "pixels.bin"] {
        if let Some(file) = optional_file(
            OpenOptions::new()
                .read(true)
                .access_mode(GENERIC_READ_ACCESS | DELETE_ACCESS)
                .share_mode(0)
                .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
                .open(path.join(name)),
        )? {
            let metadata = file.metadata()?;
            if !metadata.is_file()
                || metadata.file_attributes() & REPARSE_POINT != 0
                || metadata.permissions().readonly()
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "缓存成员不可安全删除",
                )
                .into());
            }
            files.push(file);
        }
    }
    for file in files {
        delete(file)?;
    }
    // 即使删除发生部分失败，也尽量保留 owner，后续扫描仍能计费残留载荷。
    known_children(path)?;
    delete(owner)?;
    delete(directory)?;
    Ok(())
}

struct ManagedEntry {
    path: PathBuf,
    bytes: u64,
    modified: std::time::SystemTime,
    incomplete: bool,
}

/// 只统计可证明归属的直接子目录；未知目录不受该载荷预算管理，也不得自动删除。
fn managed_entries(root: &Path, valid: &impl Fn() -> bool) -> Result<Vec<ManagedEntry>> {
    managed_entries_with(root, valid, payload_length)
}

fn payload_length(path: &Path) -> Result<Option<u64>> {
    let Some(file) = optional_file(
        OpenOptions::new()
            .read(true)
            .access_mode(0x80)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(path),
    )?
    else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.file_attributes() & REPARSE_POINT == 0,
        "自有缓存成员不是普通文件，无法可靠计费"
    );
    Ok(Some(metadata.len()))
}

// 长度查询独立于索引解析；测试可在此注入 I/O 错误，不允许用零长度吞掉错误。
fn managed_entries_with(
    root: &Path,
    valid: &impl Fn() -> bool,
    length: impl Fn(&Path) -> Result<Option<u64>>,
) -> Result<Vec<ManagedEntry>> {
    let mut entries = Vec::new();
    for (scanned, entry) in fs::read_dir(root)?.enumerate() {
        ensure!(scanned < 4096, "专用缓存根目录条目超过清理上限");
        ensure!(valid(), "大图任务已取消");
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("cache-") && !name.starts_with(".build-") {
            continue;
        }
        let directory = pin_directory(&entry.path(), false)?;
        let Some(mut owner) = optional_file(
            OpenOptions::new()
                .read(true)
                .share_mode(1)
                .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
                .open(entry.path().join("owner")),
        )?
        else {
            continue;
        };
        if !is_owner(&mut owner)? {
            continue;
        }
        let mut bytes = 0u64;
        let mut incomplete = name.starts_with(".build-");
        for name in ["index.bin", "pixels.bin"] {
            // 属性句柄不请求像素读写，不与活动 Reader 冲突；不跟随成员链接。
            if let Some(n) = length(&entry.path().join(name))? {
                bytes = bytes.checked_add(n).context("缓存用量溢出")?;
            } else {
                incomplete = true;
            }
        }
        entries.push(ManagedEntry {
            path: entry.path(),
            bytes,
            modified: directory.metadata()?.modified()?,
            incomplete,
        });
    }
    Ok(entries)
}

fn managed_bytes(entries: &[ManagedEntry]) -> Result<u64> {
    entries
        .iter()
        .try_fold(0u64, |n, e| n.checked_add(e.bytes).context("缓存用量溢出"))
}

fn clean_for_build(
    root: &Path,
    target: &Path,
    needed: u64,
    cap: u64,
    valid: &impl Fn() -> bool,
) -> Result<()> {
    let mut entries = managed_entries(root, valid)?;
    let mut used = managed_bytes(&entries)?;
    let target_exists = fs::symlink_metadata(target).map_or_else(
        |e| {
            if e.kind() == io::ErrorKind::NotFound {
                Ok(false)
            } else {
                Err(e)
            }
        },
        |_| Ok(true),
    )?;
    ensure!(
        !target_exists || entries.iter().any(|e| e.path == target),
        "无效目标缓存无法安全替换：不能证明归属或目录类型不安全"
    );
    // 先恢复当前无效目标，再清理半成品；有效旧缓存仍按目录时间淘汰。
    entries.sort_by_key(|e| (e.path != target, !e.incomplete, e.modified));
    for entry in entries {
        ensure!(valid(), "大图任务已取消");
        if entry.incomplete
            || entry.path == target
            || used.checked_add(needed).is_none_or(|v| v > cap)
        {
            match remove_inactive(&entry.path) {
                Ok(()) => used = used.checked_sub(entry.bytes).context("缓存用量下溢")?,
                Err(error) => {
                    if entry.path == target {
                        return Err(error.context("无效目标缓存无法安全替换"));
                    }
                    let retained = error.downcast_ref::<io::Error>().is_some_and(|e| {
                        e.kind() == io::ErrorKind::PermissionDenied
                            || matches!(e.raw_os_error(), Some(32 | 33))
                    }) || error.downcast_ref::<windows::core::Error>().is_some_and(
                        |e| matches!(e.code().0 as u32, 0x80070005 | 0x80070020 | 0x80070021),
                    );
                    if !retained {
                        return Err(error.context("缓存清理 I/O 失败"));
                    }
                    eprintln!("Tile 缓存保留未能安全清理的条目：{error:#}");
                }
            }
        }
    }
    ensure!(
        !fs::symlink_metadata(target).map_or_else(
            |e| if e.kind() == io::ErrorKind::NotFound {
                Ok(false)
            } else {
                Err(e)
            },
            |_| Ok(true)
        )?,
        "无效目标缓存无法安全替换：归属不明、正在使用或不可删除"
    );
    // 删除可能只完成一部分。重新读取实际长度后再准入，不把失败当作已释放预算。
    let used = managed_bytes(&managed_entries(root, valid)?)?;
    ensure!(
        used.checked_add(needed).is_some_and(|v| v <= cap),
        "磁盘缓存容量不足，保留的自有缓存无法淘汰"
    );
    Ok(())
}

/// 一次源扫描建立所有层，最后复核源修订、同步文件并原子改名；失败仅清理本次临时目录。
#[cfg(test)]
pub(crate) fn build_or_open(
    source: &Path,
    root: &Path,
    budget: CacheBudget,
    valid: impl Fn() -> bool,
) -> Result<(DiskCache, CacheReport)> {
    build_or_open_with_progress(source, root, budget, valid, |_| {})
}

/// 通知只描述已经到达的阶段；不改变缓存格式、文件发布顺序及取消点。
pub(crate) fn build_or_open_with_progress(
    source: &Path,
    root: &Path,
    budget: CacheBudget,
    valid: impl Fn() -> bool,
    progress: impl FnMut(super::progress::Stage),
) -> Result<(DiskCache, CacheReport)> {
    build_reporting(source, root, budget, valid, free_bytes, progress)
}

#[cfg(test)]
fn build_with_space(
    source: &Path,
    root: &Path,
    budget: CacheBudget,
    valid: impl Fn() -> bool,
    available: impl Fn(&Path) -> Result<u64>,
) -> Result<(DiskCache, CacheReport)> {
    build_reporting(source, root, budget, valid, available, |_| {})
}

fn build_reporting(
    source: &Path,
    root: &Path,
    budget: CacheBudget,
    valid: impl Fn() -> bool,
    available: impl Fn(&Path) -> Result<u64>,
    progress: impl FnMut(super::progress::Stage),
) -> Result<(DiskCache, CacheReport)> {
    use super::progress::{Reporter, Stage};
    let mut progress = Reporter::new(progress);
    let started = Instant::now();
    ensure!(valid(), "大图任务已取消");
    progress.report(Stage::Checking);
    let stamp = Stamp::read(source)?;
    let size = stream::inspect(source)?;
    let mut plan = Plan::new(size, budget.tile_edge)?;
    fs::create_dir_all(root)?;
    let root = fs::canonicalize(root)?;
    let _root_pin = pin_directory(&root, false)?;
    ensure!(
        !fs::canonicalize(source)?.starts_with(&root),
        "原图不能存放在专用缓存目录中"
    );
    let target = root.join(stamp.key());
    // 打开缓存也短暂取得 lease，防止与清理检查发生竞态；崩溃时 OS 自动释放句柄。
    let _lease = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(root.join("builder.lock"))
        .context("缓存 Builder 正忙，请稍后重试")?;
    if let Ok(cache) = open_cache(&target, &stamp) {
        ensure!(
            cache.plan.edge == budget.tile_edge && cache.plan.bytes <= budget.disk_bytes,
            "缓存配置超过当前预算"
        );
        return Ok((
            cache,
            CacheReport {
                cache_hit: true,
                elapsed: started.elapsed(),
                scan: None,
                builder_owned_bytes: 0,
                phases: BuildProfile::default(),
            },
        ));
    }
    let index_bytes = encode(&stamp, &plan)?.len() as u64;
    let needed = plan
        .bytes
        .checked_add(index_bytes)
        .context("缓存大小溢出")?;
    ensure!(
        needed <= budget.disk_bytes,
        "预计缓存需要 {needed} 字节，超过磁盘预算 {}；大于 2 GiB 的首次缓存须负责人批准",
        budget.disk_bytes
    );
    let owned_rows: usize = plan.levels.iter().map(|l| l.width as usize * 4 * 8).sum();
    let max_tile = plan
        .tiles
        .iter()
        .map(|t| t.length as usize)
        .max()
        .unwrap_or(0);
    let builder_owned = owned_rows
        .checked_add(max_tile)
        .and_then(|v| v.checked_add(index_bytes as usize))
        .and_then(|v| {
            v.checked_add(
                plan.tiles
                    .capacity()
                    .checked_mul(std::mem::size_of::<Tile>() * 2)?,
            )
        })
        .and_then(|v| {
            v.checked_add(
                plan.levels
                    .capacity()
                    .checked_mul(std::mem::size_of::<Level>() * 2)?,
            )
        })
        .context("Builder 内存溢出")?;
    ensure!(
        builder_owned
            .checked_add(StreamBudget::default().decoder_bytes)
            .is_some_and(|n| n <= budget.builder_bytes),
        "Builder 内存预算不足"
    );
    clean_for_build(&root, &target, needed, budget.disk_bytes, &valid)?;
    ensure!(
        available(&root)?
            > needed
                .checked_add(1024 * 1024 * 1024)
                .context("空间计算溢出")?,
        "缓存卷可用空间不足，需另保留 1 GiB 余量"
    );
    let temporary = root.join(format!(
        ".build-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_nanos()
    ));
    let guard = PartialBuild::create(&temporary, |owner| owner.write_all(MAGIC))?;
    // 原图只读，在整个扫描期间拒绝写入/删除，避免构建中途被替换；作用域结束释放共享限制。
    let _source_guard = OpenOptions::new().read(true).share_mode(1).open(source)?;
    let mut data = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(temporary.join("pixels.bin"))?;
    let mut phases = BuildProfile::default();
    let at = Instant::now();
    progress.report(Stage::Reserving);
    data.set_len(plan.bytes)?;
    phases.reserve = at.elapsed();
    let headroom = budget
        .builder_bytes
        .saturating_sub(StreamBudget::default().decoder_bytes)
        .saturating_sub(builder_owned);
    // 留出 4 MiB 安全余量，其余用于有界分块批量写入缓冲，严格不突破 128 MiB Builder 预算。
    let strip_budget = headroom.saturating_sub(4 * 1024 * 1024);
    let mut writer = RowWriter::new(&plan, &mut data, strip_budget)?;
    progress.report(Stage::Scanning {
        rows: 0,
        total: size.height,
    });
    let report = stream::scan(source, StreamBudget::default(), &valid, |y, row, _| {
        push_row(&plan, &mut writer, 0, y, row, &valid)?;
        progress.report(Stage::Scanning {
            rows: y + 1,
            total: size.height,
        });
        Ok(())
    })?;
    let at = Instant::now();
    let total = plan.tiles.len();
    progress.report(Stage::Checksumming { tiles: 0, total });
    phases.writes = writer.finalize_crcs(&mut plan)?;
    progress.report(Stage::Checksumming {
        tiles: total,
        total,
    });
    phases.checksum = at.elapsed();
    ensure!(Stamp::read(source)? == stamp, "原图在缓存构建期间发生变化");
    ensure!(valid(), "大图任务已取消");
    let at = Instant::now();
    progress.report(Stage::Syncing);
    data.sync_all()?;
    phases.data_sync = at.elapsed();
    drop(data);
    let at = Instant::now();
    progress.report(Stage::Publishing);
    let mut index = File::create(temporary.join("index.bin"))?;
    index.write_all(&encode(&stamp, &plan)?)?;
    index.sync_all()?;
    drop(index);
    phases.index_sync = at.elapsed();
    let at = Instant::now();
    fs::rename(&temporary, &target).context("原子发布 Tile Cache 失败")?;
    drop(guard);
    let cache = open_cache(&target, &stamp)?;
    phases.publish = at.elapsed();
    Ok((
        cache,
        CacheReport {
            cache_hit: false,
            elapsed: started.elapsed(),
            scan: Some(report),
            builder_owned_bytes: builder_owned,
            phases,
        },
    ))
}

fn pad_tile_row(row: &[u8], x_origin: usize, tile_width: usize, dst: &mut [u8]) {
    let start = x_origin * 4;
    let inner = tile_width * 4;
    let left_off = start.saturating_sub(4);
    dst[0..4].copy_from_slice(&row[left_off..left_off + 4]);
    dst[4..4 + inner].copy_from_slice(&row[start..start + inner]);
    let right_off = if start + inner < row.len() {
        start + inner
    } else {
        row.len() - 4
    };
    dst[4 + inner..8 + inner].copy_from_slice(&row[right_off..right_off + 4]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn downsample_2x2_avx2(top: &[u8], bottom: &[u8], out: &mut [u8], pairs: usize) {
    use std::arch::x86_64::*;

    let c2 = _mm256_set1_epi16(2);
    let mut x = 0usize;
    let vec_pairs = pairs & !3usize;
    while x < vec_pairs {
        let src_off = x * 8;
        let dst_off = x * 4;
        // SAFETY: x + 4 <= pairs，故 src_off + 32 <= top.len() 且 dst_off + 16 <= out.len()。
        let t_raw = unsafe { _mm256_loadu_si256(top.as_ptr().add(src_off).cast()) };
        // SAFETY: 同上，bottom 与 top 等长。
        let b_raw = unsafe { _mm256_loadu_si256(bottom.as_ptr().add(src_off).cast()) };

        let t_lo = _mm256_cvtepu8_epi16(_mm256_castsi256_si128(t_raw));
        let b_lo = _mm256_cvtepu8_epi16(_mm256_castsi256_si128(b_raw));
        let sum_lo = _mm256_add_epi16(t_lo, b_lo);
        let pair_lo = _mm256_add_epi16(sum_lo, _mm256_srli_si256::<8>(sum_lo));
        let avg_lo = _mm256_srli_epi16::<2>(_mm256_add_epi16(pair_lo, c2));

        let t_hi = _mm256_cvtepu8_epi16(_mm256_extracti128_si256::<1>(t_raw));
        let b_hi = _mm256_cvtepu8_epi16(_mm256_extracti128_si256::<1>(b_raw));
        let sum_hi = _mm256_add_epi16(t_hi, b_hi);
        let pair_hi = _mm256_add_epi16(sum_hi, _mm256_srli_si256::<8>(sum_hi));
        let avg_hi = _mm256_srli_epi16::<2>(_mm256_add_epi16(pair_hi, c2));

        // avg_lo 低 64 位含 [p0 | p1]（分别在 128 位通道 0 和 1），avg_hi 含 [p2 | p3]。
        // unpacklo_epi64 得到 lane0=[p0, p2], lane1=[p1, p3]，permute4x64(0xD8) 重排为 [p0, p1 | p2, p3]。
        let merged = _mm256_permute4x64_epi64::<0xD8>(_mm256_unpacklo_epi64(avg_lo, avg_hi));
        let packed = _mm256_packus_epi16(merged, merged);
        let p01 = _mm256_castsi256_si128(packed);
        let p23 = _mm256_extracti128_si256::<1>(packed);
        let out_px = _mm_unpacklo_epi64(p01, p23);
        // SAFETY: dst_off + 16 <= out.len()，未对齐 16 字节写入 4 个输出像素。
        unsafe { _mm_storeu_si128(out.as_mut_ptr().add(dst_off).cast(), out_px) };
        x += 4;
    }
    for i in vec_pairs..pairs {
        let l = i * 8;
        let r = l + 4;
        let d = i * 4;
        for c in 0..4 {
            let sum = u32::from(top[l + c])
                + u32::from(top[r + c])
                + u32::from(bottom[l + c])
                + u32::from(bottom[r + c]);
            out[d + c] = ((sum + 2) >> 2) as u8;
        }
    }
}

fn downsample_2x2_row(top: &[u8], bottom: &[u8], out: &mut [u8], src_width: usize) {
    let pairs = src_width / 2;
    #[cfg(target_arch = "x86_64")]
    if pairs >= 4 && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: 已检测 CPU 支持 AVX2，且 top/bottom 长度至少为 src_width * 4 >= pairs * 8。
        unsafe { downsample_2x2_avx2(top, bottom, out, pairs) };
    } else {
        for x in 0..pairs {
            let l = x * 8;
            let r = l + 4;
            let d = x * 4;
            for c in 0..4 {
                let sum = u32::from(top[l + c])
                    + u32::from(top[r + c])
                    + u32::from(bottom[l + c])
                    + u32::from(bottom[r + c]);
                out[d + c] = ((sum + 2) >> 2) as u8;
            }
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    for x in 0..pairs {
        let l = x * 8;
        let r = l + 4;
        let d = x * 4;
        for c in 0..4 {
            let sum = u32::from(top[l + c])
                + u32::from(top[r + c])
                + u32::from(bottom[l + c])
                + u32::from(bottom[r + c]);
            out[d + c] = ((sum + 2) >> 2) as u8;
        }
    }
    if src_width % 2 == 1 {
        let last = (src_width - 1) * 4;
        let d = pairs * 4;
        for c in 0..4 {
            let sum = (u32::from(top[last + c]) + u32::from(bottom[last + c])) * 2;
            out[d + c] = ((sum + 2) >> 2) as u8;
        }
    }
}

fn push_row(
    plan: &Plan,
    data: &mut RowWriter<'_, impl Write + Seek>,
    level: usize,
    y: u32,
    row: &[u8],
    valid: &impl Fn() -> bool,
) -> Result<()> {
    ensure!(valid(), "大图任务已取消");
    let l = &plan.levels[level];
    let ty = y / plan.edge;
    let local = y % plan.edge;
    // 先按列顺序完成并刷出上一条带（ty - 1），再写本条带，避免跳过未写块触发 NTFS 同步清零空洞。
    if local == 0 && ty > 0 {
        for x in 0..l.columns {
            let above_id = plan.tile_id(level, x, ty - 1).context("上邻 Tile 越界")?;
            let tile = &plan.tiles[above_id];
            let stride = (tile.width as usize + 2) * 4;
            let mut padded = std::mem::take(&mut data.padded);
            pad_tile_row(
                row,
                (x * plan.edge) as usize,
                tile.width as usize,
                &mut padded[..stride],
            );
            let res = data.write_row(plan, above_id, tile.height + 1, &padded[..stride]);
            data.padded = padded;
            res?;
        }
    }
    for x in 0..l.columns {
        let id = plan.tile_id(level, x, ty).context("Tile 坐标越界")?;
        let tile = &plan.tiles[id];
        let stride = (tile.width as usize + 2) * 4;
        let mut padded = std::mem::take(&mut data.padded);
        pad_tile_row(
            row,
            (x * plan.edge) as usize,
            tile.width as usize,
            &mut padded[..stride],
        );
        let write_result = (|| -> Result<()> {
            let slice = &padded[..stride];
            // 严格保持单调行序 0..tile.height+2，使行内 CRC32 无需回读磁盘。
            if local == 0 && ty == 0 {
                data.write_row(plan, id, 0, slice)?;
            }
            data.write_row(plan, id, local + 1, slice)?;
            if local == tile.height - 1 {
                if ty + 1 == l.rows {
                    data.write_row(plan, id, tile.height + 1, slice)?;
                } else {
                    let below_id = plan.tile_id(level, x, ty + 1).context("下邻 Tile 越界")?;
                    data.write_row(plan, below_id, 0, slice)?;
                }
            }
            Ok(())
        })();
        data.padded = padded;
        write_result?;
    }
    if level + 1 == plan.levels.len() {
        return Ok(());
    }
    if y % 2 == 0 && y + 1 < l.height {
        data.previous[level].copy_from_slice(row);
        data.has_previous[level] = true;
        return Ok(());
    }
    let has_prev = std::mem::replace(&mut data.has_previous[level], false);
    let mut smaller = std::mem::take(&mut data.smaller[level]);
    {
        let top = if has_prev {
            data.previous[level].as_slice()
        } else {
            row
        };
        downsample_2x2_row(top, row, &mut smaller, l.width as usize);
    }
    let next_result = push_row(plan, data, level + 1, y / 2, &smaller, valid);
    data.smaller[level] = smaller;
    next_result
}

#[cfg(test)]
#[path = "cache_recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
mod tests {
    use super::super::stream::tests::{generate, root};
    use super::*;

    #[test]
    fn build_progress_reports_real_phases_and_cache_hits_skip_scanning() -> Result<()> {
        use super::super::progress::Stage;
        let root = root("progress");
        let image = root.join("own.png");
        let cache_root = root.join("tiles");
        generate(&image, 67, 35)?;
        let mut stages = Vec::new();
        let (cache, report) = build_or_open_with_progress(
            &image,
            &cache_root,
            CacheBudget::default(),
            || true,
            |s| stages.push(s),
        )?;
        assert!(!report.cache_hit);
        assert_eq!(stages.first(), Some(&Stage::Checking));
        assert!(stages.contains(&Stage::Reserving));
        assert!(stages.contains(&Stage::Scanning { rows: 0, total: 35 }));
        assert!(stages.contains(&Stage::Scanning {
            rows: 35,
            total: 35
        }));
        assert!(stages.contains(&Stage::Checksumming {
            tiles: cache.plan.tiles.len(),
            total: cache.plan.tiles.len()
        }));
        assert_eq!(
            &stages[stages.len() - 2..],
            &[Stage::Syncing, Stage::Publishing]
        );
        // Builder 完成不代表 GPU 预览已接受，不得提前报告 Ready。
        assert!(!stages.contains(&Stage::Ready));
        drop(cache);
        stages.clear();
        let (cache, report) = build_or_open_with_progress(
            &image,
            &cache_root,
            CacheBudget::default(),
            || true,
            |s| stages.push(s),
        )?;
        assert!(report.cache_hit);
        assert_eq!(stages, [Stage::Checking]);
        drop(cache);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn cancelling_from_progress_cleans_partial_cache_without_publishing() -> Result<()> {
        use super::super::progress::Stage;
        let root = root("progress-cancel");
        let image = root.join("own.png");
        let cache_root = root.join("tiles");
        generate(&image, 67, 35)?;
        let active = std::cell::Cell::new(true);
        let mut stages = Vec::new();
        let result = build_or_open_with_progress(
            &image,
            &cache_root,
            CacheBudget::default(),
            || active.get(),
            |s| {
                stages.push(s);
                if matches!(s, Stage::Scanning { .. }) {
                    active.set(false);
                }
            },
        );
        assert!(
            result
                .err()
                .context("应取消扫描")?
                .to_string()
                .contains("取消")
        );
        assert!(
            !stages
                .iter()
                .any(|s| matches!(s, Stage::Syncing | Stage::Publishing | Stage::Ready))
        );
        assert!(
            !fs::read_dir(&cache_root)?
                .filter_map(|e| e.ok())
                .any(|e| e.path().is_dir())
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn free_space_refusal_preserves_existing_cache_and_unknown_directories() -> Result<()> {
        let root = root("space");
        let image = root.join("own.png");
        generate(&image, 33, 31)?;
        let c = root.join("tiles");
        let (cache, _) = build_or_open(&image, &c, CacheBudget::default(), || true)?;
        let old = cache.directory.clone();
        let unknown = c.join(".build-unowned");
        fs::create_dir(&unknown)?;
        fs::write(unknown.join("keep"), b"unrelated")?;
        generate(&image, 34, 32)?;
        let error = build_with_space(&image, &c, CacheBudget::default(), || true, |_| Ok(0))
            .err()
            .context("应拒绝空间不足")?;
        assert!(error.to_string().contains("可用空间不足"));
        assert!(old.exists());
        assert!(cache.read_tile(0).is_ok());
        assert!(unknown.join("keep").exists());
        assert!(!fs::read_dir(&c)?.filter_map(|e| e.ok()).any(|e| {
            e.file_name().to_string_lossy().starts_with(".build-") && e.path() != unknown
        }));
        drop(cache);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn write_failure_propagates_and_partial_guard_releases_directory() -> Result<()> {
        struct Fails;
        impl Write for Fails {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from_raw_os_error(112))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Seek for Fails {
            fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
                Ok(0)
            }
        }
        let root = root("write-failure");
        let temporary = root.join(".build-test");
        fs::create_dir(&temporary)?;
        fs::write(temporary.join("owner"), MAGIC)?;
        let plan = Plan::new(
            PngSize {
                width: 3,
                height: 3,
            },
            512,
        )?;
        {
            let _guard = PartialBuild(temporary.clone());
            let mut sink = Fails;
            let mut writer = RowWriter::new(&plan, &mut sink, 0)?;
            let error = push_row(&plan, &mut writer, 0, 0, &[0; 12], &|| true).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<std::io::Error>()
                    .and_then(|e| e.raw_os_error()),
                Some(112)
            );
        }
        assert!(!temporary.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 合成对照：相同 PNG/金字塔回调输出到文件或丢弃流；不读取外部样本。
    #[test]
    #[ignore = "受控 Release 构建分项诊断，使用仓库外 PIXSTRIDE_TEST_ROOT"]
    fn release_build_phase_probe() -> Result<()> {
        struct Discard;
        impl Write for Discard {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Seek for Discard {
            fn seek(&mut self, at: SeekFrom) -> std::io::Result<u64> {
                match at {
                    SeekFrom::Start(n) => Ok(n),
                    _ => unreachable!(),
                }
            }
        }
        let root = root("phases");
        for (width, height) in [(1025, 769), (4097, 2049)] {
            let source = root.join(format!("{width}.png"));
            generate(&source, width, height)?;
            let plan = Plan::new(PngSize { width, height }, 1024)?;
            for round in 0..3 {
                // 交替顺序，减少顺序造成的缓存/调度偏差；不声称清除了 OS 缓存。
                for disk in if round % 2 == 0 {
                    [true, false]
                } else {
                    [false, true]
                } {
                    if disk {
                        let (cache, report) = build_or_open(
                            &source,
                            &root.join(format!("c-{width}-{round}")),
                            CacheBudget::default(),
                            || true,
                        )?;
                        let scan = report.scan.as_ref().context("应为新构建")?;
                        println!(
                            "BUILD size={width}x{height} round={round} disk=true total_us={} scan_us={} decode_us={} convert_us={} visitor_us={} phases={:?}",
                            report.elapsed.as_micros(),
                            scan.elapsed.as_micros(),
                            scan.decode_rows.as_micros(),
                            scan.convert_rows.as_micros(),
                            scan.visitor.as_micros(),
                            report.phases
                        );
                        assert_eq!(report.phases.writes.bytes, cache.plan.bytes);
                        for id in 0..cache.plan.tiles.len() {
                            cache.read_tile(id)?;
                        }
                        drop(cache);
                    } else {
                        let mut sink = Discard;
                        let mut writer = RowWriter::new(&plan, &mut sink, 32 * 1024 * 1024)?;
                        let scan = stream::scan(
                            &source,
                            StreamBudget::default(),
                            || true,
                            |y, row, _| push_row(&plan, &mut writer, 0, y, row, &|| true),
                        )?;
                        let mut discard_plan = plan.clone();
                        let profile = writer.finalize_crcs(&mut discard_plan)?;
                        println!(
                            "BUILD size={width}x{height} round={round} disk=false scan_us={} decode_us={} convert_us={} visitor_us={} writes={:?}",
                            scan.elapsed.as_micros(),
                            scan.decode_rows.as_micros(),
                            scan.convert_rows.as_micros(),
                            scan.visitor.as_micros(),
                            profile
                        );
                    }
                }
            }
        }
        // 固定 32 MiB 数据、相同文件和 sync_all，隔离小写调用数量；不代表金字塔的随机偏移模式。
        for round in 0..3 {
            for block in if round % 2 == 0 {
                [4096, 262144]
            } else {
                [262144, 4096]
            } {
                let mut file = File::create(root.join(format!("writes-{round}-{block}")))?;
                let data = vec![73u8; block];
                let count = 32 * 1024 * 1024 / block;
                let at = Instant::now();
                for _ in 0..count {
                    file.write_all(&data)?;
                }
                let writes = at.elapsed();
                let at = Instant::now();
                file.sync_all()?;
                println!(
                    "WRITE round={round} block={block} calls={count} write_us={} sync_us={}",
                    writes.as_micros(),
                    at.elapsed().as_micros()
                );
            }
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn cloud_recall_attributes_are_rejected_before_opening_a_stream() {
        assert!(check_local_attributes(0x20).is_ok());
        for attrs in [0x1000, 0x40000, 0x400000, 0x20 | 0x1000] {
            assert!(check_local_attributes(attrs).is_err());
        }
    }
    #[test]
    fn pyramid_pixels_gutters_reuse_revision_and_corruption() -> Result<()> {
        let root = root("cache");
        let image = root.join("own.png");
        generate(&image, 513, 517)?;
        let cache_root = root.join("tiles");
        let budget = CacheBudget {
            tile_edge: 512,
            ..Default::default()
        };
        let (cache, report) = build_or_open(&image, &cache_root, budget, || true)?;
        assert!(!report.cache_hit);
        let mut original = Vec::new();
        stream::scan(
            &image,
            StreamBudget::default(),
            || true,
            |_, r, _| {
                original.extend_from_slice(r);
                Ok(())
            },
        )?;
        for t in cache.plan.tiles.iter().filter(|t| t.level == 0) {
            let id = cache.plan.tile_id(0, t.x, t.y).unwrap();
            let tile = cache.read_tile(id)?;
            assert_eq!(tile.id, id);
            for y in 0..tile.height {
                for x in 0..tile.width {
                    let ox = (i64::from(t.x * cache.plan.edge + x) - 1).clamp(0, 512) as usize;
                    let oy = (i64::from(t.y * cache.plan.edge + y) - 1).clamp(0, 516) as usize;
                    assert_eq!(
                        &tile.bytes[(y * tile.width + x) as usize * 4
                            ..(y * tile.width + x) as usize * 4 + 4],
                        &original[(oy * 513 + ox) * 4..(oy * 513 + ox) * 4 + 4]
                    );
                }
            }
        }
        let mut reference = original;
        let (mut w, mut h) = (513usize, 517usize);
        for (level, l) in cache.plan.levels.iter().enumerate() {
            for ty in 0..l.rows {
                for tx in 0..l.columns {
                    let id = cache.plan.tile_id(level, tx, ty).unwrap();
                    let tile = cache.read_tile(id)?;
                    let t = &cache.plan.tiles[id];
                    for y in 0..t.height as usize {
                        for x in 0..t.width as usize {
                            let offset = ((y + 1) * tile.width as usize + x + 1) * 4;
                            let global = ((ty as usize * cache.plan.edge as usize + y) * w
                                + tx as usize * cache.plan.edge as usize
                                + x)
                                * 4;
                            assert_eq!(
                                &tile.bytes[offset..offset + 4],
                                &reference[global..global + 4]
                            );
                        }
                    }
                }
            }
            let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
            let mut next = vec![0u8; nw * nh * 4];
            for y in 0..nh {
                for x in 0..nw {
                    for c in 0..4 {
                        let mut sum = 0u32;
                        for dy in 0..2 {
                            for dx in 0..2 {
                                sum += u32::from(
                                    reference[((y * 2 + dy).min(h - 1) * w
                                        + (x * 2 + dx).min(w - 1))
                                        * 4
                                        + c],
                                );
                            }
                        }
                        next[(y * nw + x) * 4 + c] = ((sum + 2) / 4) as u8;
                    }
                }
            }
            reference = next;
            w = nw;
            h = nh;
        }
        assert!(
            remove_inactive(&cache.directory).is_err(),
            "活动缓存必须拒绝清理"
        );
        assert!(cache.directory.join("index.bin").is_file());
        let directory = cache.directory.clone();
        drop(cache);
        let (cache, r) = build_or_open(&image, &cache_root, budget, || true)?;
        assert!(r.cache_hit);
        drop(cache);
        let mut f = OpenOptions::new()
            .write(true)
            .open(directory.join("pixels.bin"))?;
        f.write_all(&[99])?;
        drop(f);
        let (cache, _) = build_or_open(&image, &cache_root, budget, || true)?;
        assert!(cache.read_tile(0).is_err());
        drop(cache);
        generate(&image, 17, 19)?;
        let (cache, r) = build_or_open(&image, &cache_root, budget, || true)?;
        assert!(!r.cache_hit);
        assert_eq!(cache.plan.size.width, 17);
        drop(cache);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn rejects_limits_and_cancellation_cleans_partial_build() -> Result<()> {
        let root = root("cancel");
        let image = root.join("own.png");
        generate(&image, 65, 129)?;
        let c = root.join("tiles");
        assert!(
            build_or_open(
                &image,
                &c,
                CacheBudget {
                    disk_bytes: 1024,
                    ..Default::default()
                },
                || true
            )
            .is_err()
        );
        let count = std::cell::Cell::new(0);
        assert!(
            build_or_open(&image, &c, CacheBudget::default(), || {
                let n = count.get() + 1;
                count.set(n);
                n < 20
            })
            .is_err()
        );
        assert!(
            !fs::read_dir(&c)?
                .filter_map(|e| e.ok())
                .any(|e| e.file_name().to_string_lossy().starts_with(".build-"))
        );
        let (cache, _) = build_or_open(&image, &c, CacheBudget::default(), || true)?;
        drop(cache);
        let incomplete = c.join(".build-0-old");
        fs::create_dir(&incomplete)?;
        fs::write(incomplete.join("owner"), MAGIC)?;
        generate(&image, 66, 130)?;
        let (cache, _) = build_or_open(&image, &c, CacheBudget::default(), || true)?;
        assert!(!incomplete.exists());
        drop(cache);
        assert!(
            Plan::new(
                PngSize {
                    width: u32::MAX,
                    height: u32::MAX
                },
                1024
            )
            .is_err()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn sampled_content_changes_and_index_versions_do_not_reuse_stale_data() -> Result<()> {
        let root = root("revision");
        let image = root.join("own.png");
        generate(&image, 17, 19)?;
        let c = root.join("tiles");
        let (cache, _) = build_or_open(&image, &c, CacheBudget::default(), || true)?;
        let index = cache.directory.join("index.bin");
        drop(cache);
        let mut bytes = fs::read(&index)?;
        bytes[8] = 2;
        let end = bytes.len() - 4;
        let crc = crc32fast::hash(&bytes[..end]);
        bytes[end..].copy_from_slice(&crc.to_le_bytes());
        fs::write(&index, bytes)?;
        let (cache, r) = build_or_open(&image, &c, CacheBudget::default(), || true)?;
        assert!(!r.cache_hit);
        drop(cache);
        let before = Stamp::read(&image)?;
        let m = fs::metadata(&image)?.modified()?;
        let mut image_bytes = fs::read(&image)?;
        let at = image_bytes.windows(4).position(|v| v == b"IDAT").unwrap();
        image_bytes[at + 5] ^= 1;
        fs::write(&image, image_bytes)?;
        File::options()
            .write(true)
            .open(&image)?
            .set_times(fs::FileTimes::new().set_modified(m))?;
        let after = Stamp::read(&image)?;
        assert_eq!(before.len, after.len);
        assert_eq!(before.modified, after.modified);
        assert_ne!(before.samples, after.samples);
        assert!(build_or_open(&image, &c, CacheBudget::default(), || true).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    #[ignore = "Release C2 Tile 尺寸诊断，只生成合成小图"]
    fn release_tile_sizes_probe() -> Result<()> {
        let root = root("sizes");
        let image = root.join("own.png");
        generate(&image, 2049, 1537)?;
        for edge in [512, 1024, 2048] {
            let c = root.join(edge.to_string());
            let (cache, r) = build_or_open(
                &image,
                &c,
                CacheBudget {
                    tile_edge: edge,
                    ..Default::default()
                },
                || true,
            )?;
            let time = Instant::now();
            let mut total = 0;
            for i in (0..cache.plan.tiles.len()).rev() {
                total += cache.read_tile(i)?.bytes.len();
            }
            let read = time.elapsed();
            let tiles = cache.plan.tiles.len();
            let bytes = cache.plan.bytes;
            drop(cache);
            let (cache, hit) = build_or_open(
                &image,
                &c,
                CacheBudget {
                    tile_edge: edge,
                    ..Default::default()
                },
                || true,
            )?;
            println!(
                "edge={edge} tiles={tiles} bytes={bytes} builder_owned={} build_us={} scan_us={} cache_hit_us={} reverse_read_us={} read_bytes={total}",
                r.builder_owned_bytes,
                r.elapsed.as_micros(),
                r.scan.as_ref().unwrap().elapsed.as_micros(),
                hit.elapsed.as_micros(),
                read.as_micros()
            );
            // 只比较保留原字节的 PNG 容器压缩成本，不把缓存里的预乘数据作为可发布颜色图片。
            let tile = cache.read_tile(0)?;
            let mut compressed = Vec::new();
            let time = Instant::now();
            {
                let mut encoder = png::Encoder::new(&mut compressed, tile.width, tile.height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header()?;
                writer.write_image_data(&tile.bytes)?;
                writer.finish()?;
            }
            let encode_us = time.elapsed().as_micros();
            let time = Instant::now();
            let mut reader = png::Decoder::new(std::io::Cursor::new(&compressed)).read_info()?;
            let mut output = stream::allocated(tile.bytes.len())?;
            reader.next_frame(&mut output)?;
            assert_eq!(output, tile.bytes);
            println!(
                "edge={edge} raw_tile_bytes={} png_tile_bytes={} png_encode_us={encode_us} png_decode_us={}",
                tile.bytes.len(),
                compressed.len(),
                time.elapsed().as_micros()
            );
            drop(cache);
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
    /// 只在 C3 通过且负责人批准的显式本地诊断中读取真实源；不含任何私人默认路径。
    #[test]
    #[ignore = "C4 私人大图诊断，需要明确批准与独立缓存根目录"]
    fn real_large_cache_probe() -> Result<()> {
        ensure!(
            std::env::var("PIXSTRIDE_APPROVED_LARGE_CACHE").as_deref() == Ok("1"),
            "必须先获得超过 2 GiB 缓存批准"
        );
        let image = std::env::var_os("PIXSTRIDE_STRESS_IMAGE")
            .map(PathBuf::from)
            .context("缺少 PIXSTRIDE_STRESS_IMAGE")?;
        let root = std::env::var_os("PIXSTRIDE_TILE_CACHE")
            .map(PathBuf::from)
            .context("缺少 PIXSTRIDE_TILE_CACHE")?;
        ensure_local(&image)?;
        let before = fs::metadata(&image)?;
        let budget = CacheBudget {
            disk_bytes: 10 * 1024 * 1024 * 1024,
            ..Default::default()
        };
        let size = stream::inspect(&image)?;
        let plan = Plan::new(size, budget.tile_edge)?;
        println!(
            "REAL preflight width={} height={} source_bytes={} planned_data_bytes={} disk_cap={} free_bytes={}",
            size.width,
            size.height,
            before.len(),
            plan.bytes,
            budget.disk_bytes,
            free_bytes(root.parent().context("缺少缓存父目录")?)?
        );
        let (cache, r) = build_or_open(&image, &root, budget, || true)?;
        println!(
            "REAL build hit={} elapsed_us={} scan_us={:?} row_owned_bytes={:?} builder_owned_estimate={} data_bytes={} tiles={} index_bytes={}",
            r.cache_hit,
            r.elapsed.as_micros(),
            r.scan.as_ref().map(|s| s.elapsed.as_micros()),
            r.scan.as_ref().map(|s| s.owned_row_bytes),
            r.builder_owned_bytes,
            cache.plan.bytes,
            cache.plan.tiles.len(),
            fs::metadata(cache.directory.join("index.bin"))?.len()
        );
        if let Some(s) = r.scan.as_ref() {
            // 分阶段剖面只读既有计数器，不新增计时点，避免改变被测构建的时序。
            println!(
                "REAL stages decode_us={} convert_us={} visitor_us={} reserve_us={} strip_write_us={} strip_calls={} strip_bytes={} checksum_us={} data_sync_us={} index_sync_us={} publish_us={}",
                s.decode_rows.as_micros(),
                s.convert_rows.as_micros(),
                s.visitor.as_micros(),
                r.phases.reserve.as_micros(),
                r.phases.writes.elapsed.as_micros(),
                r.phases.writes.calls,
                r.phases.writes.bytes,
                r.phases.checksum.as_micros(),
                r.phases.data_sync.as_micros(),
                r.phases.index_sync.as_micros(),
                r.phases.publish.as_micros()
            );
        }
        let l = &cache.plan.levels[0];
        let mut reads = Vec::new();
        for (x, y) in [
            (0, 0),
            (l.columns - 1, 0),
            (0, l.rows - 1),
            (l.columns - 1, l.rows - 1),
            (l.columns / 2, l.rows / 2),
        ] {
            let id = cache.plan.tile_id(0, x, y).context("Tile 坐标错误")?;
            let at = Instant::now();
            let tile = cache.read_tile(id)?;
            reads.push(at.elapsed().as_micros());
            ensure!(
                tile.bytes
                    .chunks_exact(4)
                    .all(|p| p[..3].iter().all(|&v| v <= p[3])),
                "预乘通道大于 Alpha"
            );
        }
        println!("REAL corner_center_tile_read_us={reads:?}");
        drop(cache);
        let mut reopen = Vec::new();
        for _ in 0..20 {
            let (cache, r) = build_or_open(&image, &root, budget, || true)?;
            ensure!(r.cache_hit, "缓存未命中");
            reopen.push(r.elapsed.as_micros());
            drop(cache);
        }
        reopen.sort_unstable();
        println!(
            "REAL warm_reopen n=20 min_us={} p50_us={} p95_us={} p99_us={} max_us={}; OS cache warm, tail sample insufficient",
            reopen[0], reopen[9], reopen[18], reopen[19], reopen[19]
        );
        let after = fs::metadata(&image)?;
        ensure!(
            before.len() == after.len() && before.modified()? == after.modified()?,
            "原图元数据变化"
        );
        println!("REAL source length and modification time unchanged; source opened read-only");
        Ok(())
    }

    fn percentile_us(samples: &[u128], p: usize) -> u128 {
        if samples.is_empty() {
            return 0;
        }
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let rank = (sorted.len() * p).div_ceil(100).saturating_sub(1);
        sorted[rank.min(sorted.len() - 1)]
    }

    fn emit_metric(name: &str, samples: &[u128], extra: &str) {
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let min = sorted.first().copied().unwrap_or(0);
        let max = sorted.last().copied().unwrap_or(0);
        let p50 = percentile_us(&sorted, 50);
        let p95 = percentile_us(&sorted, 95);
        println!(
            "PERF_METRIC name={name} n={} min_us={min} p50_us={p50} p95_us={p95} max_us={max} {extra}",
            sorted.len()
        );
    }

    #[test]
    fn fast_downsample_2x2_matches_scalar_reference_bit_for_bit() {
        for width in [1usize, 2, 3, 7, 8, 9, 15, 16, 17, 63, 64, 65, 1025] {
            let mut top = vec![0u8; width * 4];
            let mut bottom = vec![0u8; width * 4];
            for i in 0..top.len() {
                top[i] = ((i * 73 + 19) & 0xff) as u8;
                bottom[i] = ((i * 41 + 211) & 0xff) as u8;
            }
            let out_width = width.div_ceil(2);
            let mut actual = vec![0u8; out_width * 4];
            downsample_2x2_row(&top, &bottom, &mut actual, width);
            let mut expected = vec![0u8; out_width * 4];
            for x in 0..out_width {
                let left = x * 2;
                let right = (left + 1).min(width - 1);
                for c in 0..4 {
                    let sum = u32::from(top[left * 4 + c])
                        + u32::from(top[right * 4 + c])
                        + u32::from(bottom[left * 4 + c])
                        + u32::from(bottom[right * 4 + c]);
                    expected[x * 4 + c] = ((sum + 2) / 4) as u8;
                }
            }
            assert_eq!(actual, expected, "width={width}");
        }
    }

    /// 合成大图多轮构建与暖重开基准，输出分阶段瓶颈与写入调用次数。
    #[test]
    #[ignore = "PR-02 合成大图多轮性能基线探针；使用仓库外 PIXSTRIDE_TEST_ROOT"]
    fn release_perf_large_build_suite() -> Result<()> {
        let root = root("perf-large-build");
        for (width, height, rounds) in [(4097u32, 2049u32, 5usize), (8193, 4097, 3)] {
            let source = root.join(format!("bench-{width}x{height}.png"));
            generate(&source, width, height)?;
            let mut total = Vec::with_capacity(rounds);
            let mut scan_t = Vec::with_capacity(rounds);
            let mut decode_t = Vec::with_capacity(rounds);
            let mut convert_t = Vec::with_capacity(rounds);
            let mut visitor_t = Vec::with_capacity(rounds);
            let mut write_t = Vec::with_capacity(rounds);
            let mut checksum_t = Vec::with_capacity(rounds);
            let mut data_sync_t = Vec::with_capacity(rounds);
            let mut index_sync_t = Vec::with_capacity(rounds);
            let mut publish_t = Vec::with_capacity(rounds);
            let mut write_calls = 0u64;
            let mut builder_owned = 0usize;
            let mut warm_cache_dir = None;
            for round in 0..rounds {
                let cache_root = root.join(format!("c-{width}x{height}-{round}"));
                let (cache, report) =
                    build_or_open(&source, &cache_root, CacheBudget::default(), || true)?;
                let scan = report.scan.as_ref().context("基线构建应命中冷路径")?;
                total.push(report.elapsed.as_micros());
                scan_t.push(scan.elapsed.as_micros());
                decode_t.push(scan.decode_rows.as_micros());
                convert_t.push(scan.convert_rows.as_micros());
                visitor_t.push(scan.visitor.as_micros());
                write_t.push(report.phases.writes.elapsed.as_micros());
                checksum_t.push(report.phases.checksum.as_micros());
                data_sync_t.push(report.phases.data_sync.as_micros());
                index_sync_t.push(report.phases.index_sync.as_micros());
                publish_t.push(report.phases.publish.as_micros());
                write_calls = report.phases.writes.calls;
                builder_owned = report.builder_owned_bytes;
                drop(cache);
                if round + 1 == rounds {
                    warm_cache_dir = Some(cache_root);
                } else {
                    let _ = fs::remove_dir_all(&cache_root);
                }
            }
            let tag = format!("large_build_{width}x{height}");
            emit_metric(
                &format!("{tag}_total"),
                &total,
                &format!("write_calls={write_calls} builder_owned_bytes={builder_owned}"),
            );
            emit_metric(&format!("{tag}_scan"), &scan_t, "");
            emit_metric(&format!("{tag}_decode"), &decode_t, "");
            emit_metric(&format!("{tag}_convert"), &convert_t, "");
            emit_metric(&format!("{tag}_visitor"), &visitor_t, "");
            emit_metric(
                &format!("{tag}_write"),
                &write_t,
                &format!("write_calls={write_calls}"),
            );
            emit_metric(&format!("{tag}_checksum"), &checksum_t, "");
            emit_metric(&format!("{tag}_data_sync"), &data_sync_t, "");
            emit_metric(&format!("{tag}_index_sync"), &index_sync_t, "");
            emit_metric(&format!("{tag}_publish"), &publish_t, "");

            if let Some(cache_root) = warm_cache_dir {
                let mut warm = Vec::with_capacity(20);
                for _ in 0..20 {
                    let (cache, report) =
                        build_or_open(&source, &cache_root, CacheBudget::default(), || true)?;
                    ensure!(report.cache_hit, "暖重开应命中缓存");
                    warm.push(report.elapsed.as_micros());
                    drop(cache);
                }
                emit_metric(&format!("{tag}_warm_open"), &warm, "");
                let _ = fs::remove_dir_all(&cache_root);
            }
        }
        let _ = fs::remove_dir_all(root);
        Ok(())
    }
}
