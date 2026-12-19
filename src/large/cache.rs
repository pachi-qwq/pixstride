//! 顺序扫描一次超大图片（PNG / JPEG / TIFF 指定页），构建带边框的原始 PBGRA8 分块金字塔；
//! 只有完整校验并原子发布的缓存可复用。

use super::overview::{self, OverviewSink};
use super::stream::{self, StreamBudget, StreamSize};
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
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAGIC: &[u8; 8] = b"PXSTILE1";
/// v2：`pixels.bin` 是纯追加日志，Tile 用有序 run 表定位字节；v1 的预分配单段布局不能复用。
/// v3：index 固定头新增源图原生 EXIF 方向（u32，1..=8）。v2 没有这个字段，头部布局也不同，
/// 复用旧索引就等于按"方向 1"画一张本该旋转的图——所以旧版本一律按格式不兼容处理并重建。
const VERSION: u32 = 3;
const MAX_TILES: usize = 262_144;
const MAX_INDEX: u64 = 16 * 1024 * 1024;
/// index 里 run 数的前缀：小于 0xFF 直接写 u8，否则写 0xFF 逃逸再加 u16。
const RUN_COUNT_ESCAPE: u8 = u8::MAX;
/// 每瓦片固定字段：level/x/y/width/height/crc，各 u32。
const TILE_ENTRY_FIXED: usize = 6 * 4;
/// 每段固定字段：offset u64 + len u32。
const RUN_ENTRY: usize = 8 + 4;
/// index 固定头：magic + version/edge/width/height/orientation/tile 数/路径长度
/// + 源长度 + 修改时间 + 三处采样。`orientation` 是 v3 新增的原生 EXIF 方向（1..=8）。
const INDEX_HEADER_FIXED: usize = 8 + 7 * 4 + 8 + 16 + 3 * 4;

/// 磁盘和 Builder 有独立预算。
///
/// `disk_bytes` 的取值来源见 `src/large/worker.rs` 的 `resolve`，优先级
/// **env（`PIXSTRIDE_TILE_CACHE_GIB`）> 用户在设置页选的上限 > 默认 2 GiB**，
/// 合法范围 1..=10 GiB。这里只负责按拿到的预算准入，不重新决定预算是多少。
///
/// builder_bytes 的口径（`price_build` 计费与 `CacheReport::builder_owned_bytes` 同一条线）：
/// 解码器 allowance（`StreamBudget::decoder_bytes`）+ 行/瓦片自有缓冲 + index 与 run 表 +
/// 4 MiB 安全余量 + 构建期粗览预览缓冲（`overview::OVERVIEW_BUDGET_BYTES` 为硬上界，实际按
/// 当前几何 = ceil(长边/f)² ×4 ≤ 4 MiB 计费；仅冷构建路径分配，暖命中与测试路径留空占位）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct CacheBudget {
    pub(crate) disk_bytes: u64,
    pub(crate) builder_bytes: usize,
    pub(crate) tile_edge: u32,
    /// 单个 run 允许缓冲的 Tile 行数上限；实际行批由 strip_budget 反推，不会超过它。
    run_rows: u32,
}
impl Default for CacheBudget {
    fn default() -> Self {
        Self {
            disk_bytes: 2 * 1024 * 1024 * 1024,
            builder_bytes: 128 * 1024 * 1024,
            tile_edge: 1024,
            run_rows: 256,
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

/// 追加日志中的一段连续字节；同一 Tile 的 run 按写入顺序排列，全局偏移只增不减。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) offset: u64,
    pub(crate) len: u32,
}

/// 固定索引条目；像素包含四边各一个采样边框，`length` 恒等于 run 表各段长度之和。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tile {
    pub(crate) level: u32,
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) length: u64,
    /// 瓦片像素在 `pixels.bin` 里的分段位置；构建期由 RowWriter 顺序追加，暖打开时从 index 还原。
    pub(crate) runs: Vec<Run>,
    pub(crate) crc: u32,
}

/// 只含有界索引与几何信息，不含整层像素。`size` 连同源图原生 EXIF 方向一起被携带，
/// 金字塔本身永远是**解码序**的瓦片网格：方向不改层级、瓦片数量与像素字节，只随索引落盘，
/// 由渲染侧复合。
#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub(crate) size: StreamSize,
    pub(crate) edge: u32,
    pub(crate) levels: Vec<Level>,
    pub(crate) tiles: Vec<Tile>,
    /// 全部瓦片字节之和，也就是 `pixels.bin` 应有的长度：既用于磁盘准入，也用于"未写满即失败"断言。
    pub(crate) bytes: u64,
}
impl Plan {
    /// 只生成有界索引与几何，检查尺寸、Tile 数和 u64 总长度；不分配图片像素，也不预先决定文件偏移。
    pub(crate) fn new(size: StreamSize, edge: u32) -> Result<Self> {
        ensure!([512, 1024, 2048].contains(&edge), "不支持的 Tile 尺寸");
        // 索引只保存几何与原生方向，不保存容器种类，所以这里的越界提示只能说"大图"：真正的容器
        // 文案在 `stream::inspect` 里给出，那条一定先于本函数运行（构建路径先 inspect 再建 Plan）。
        // 行预算按原生宽度算：方向只改显示而不改解码序的行形状。
        stream::layout_any(size, StreamBudget::default())?;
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
                        length,
                        runs: Vec::new(),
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
    fn read_page(path: &Path, page: Option<crate::image::tiff::Page>) -> Result<Self> {
        let mut stamp = Self::read(path)?;
        if let Some(page) = page.filter(|p| p.index != 0) {
            // UTF-16 文件名不含 NUL，分隔后附加页号可区分同尺寸、同方向的页面。
            stamp.path.extend([0, 0]);
            stamp.path.extend(page.index.to_le_bytes());
        }
        Ok(stamp)
    }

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
///
/// 文案不再写 PNG：超大图流式路径现在同时接 PNG、JPEG 与 TIFF，同一句门槛提示对三种容器
/// 都必须是真的。
pub(crate) fn check_local_attributes(attrs: u32) -> Result<()> {
    ensure!(
        attrs & (0x1000 | 0x40000 | 0x400000) == 0,
        "大图不在本地或需要云端取回；请先自行确认下载，不会自动读取"
    );
    Ok(())
}

/// 只回答"文件是否已经驻留在本地"，不产生错误。
///
/// 路由预检用它来决定要不要读容器头：云端占位文件的句柄访问会触发按需取回，`ensure_local`
/// 的硬门槛对本来就能被 WIC 正常打开的普通 JPEG/TIFF 是新增加的限制，所以那些文件继续走
/// 普通路径，这里只做布尔判断。
pub(crate) fn resides_local(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.file_attributes() & (0x1000 | 0x40000 | 0x400000) == 0)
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
    /// 瓦片在追加日志里可能跨多段，逐段各做一次无锁 `seek_read`，段间仍可与其他 Tile 的读取并行。
    pub(crate) fn read_tile_profiled(&self, id: usize) -> Result<(TilePixels, ReadProfile)> {
        let t = self.plan.tiles.get(id).context("Tile 索引越界")?;
        let length = usize::try_from(t.length)?;
        let at = Instant::now();
        // 预留容量但跳过 4 MiB 级零填充：每个字节都会被下面的分段读取原样覆盖，
        // memset 只会立即被冲掉，纯属浪费一次全瓦片带宽。
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .context("像素/缓存内存分配失败")?;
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
        let spare = bytes.spare_capacity_mut();
        ensure!(spare.len() >= length, "Tile 预留容量不足");
        // SAFETY: 循环保证先把 spare[..length] 的每个字节用磁盘数据完整初始化，才在下方
        // set_len 之前不暴露给任何读取方；任一 read_exact_at 失败都会提前返回，Vec 的 len
        // 保持 0，未初始化容量从未成为可见内容，Drop 也不读取字节。指针只把
        // MaybeUninit<u8> 切片按 run 边界切成互不重叠的 &mut [u8]，不越界、无别名。
        let buffer =
            unsafe { std::slice::from_raw_parts_mut(spare.as_mut_ptr().cast::<u8>(), length) };
        let mut rest = buffer;
        for run in &t.runs {
            let len = usize::try_from(run.len)?;
            ensure!(len <= rest.len(), "Tile 分段长度与索引不符");
            let (head, tail) = rest.split_at_mut(len);
            read_exact_at(&self.file, run.offset, head)?;
            rest = tail;
        }
        ensure!(rest.is_empty(), "Tile 分段总长与瓦片字节数不符");
        // SAFETY: 到这里 buffer 的全部 length 个字节都已由 read_exact_at 写入磁盘数据。
        unsafe { bytes.set_len(length) };
        let file_read = at.elapsed();
        let at = Instant::now();
        // 行内 CRC 语义不变：一次校验覆盖瓦片全部字节，这里按 run 表逐段累计。
        let mut hasher = crc32fast::Hasher::new();
        let mut rest = bytes.as_slice();
        for run in &t.runs {
            let len = usize::try_from(run.len)?;
            ensure!(len <= rest.len(), "Tile 分段长度与索引不符");
            let (head, tail) = rest.split_at(len);
            hasher.update(head);
            rest = tail;
        }
        ensure!(
            hasher.finalize() == t.crc,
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

/// 单个活动 Tile 的行批缓冲；攒满一个行批就整体追加到日志末尾。
struct TileSlot {
    /// 下一条期望写入的 Tile 行号，用于守住严格单调的行序。
    next_row: u32,
    /// 当前缓冲内已有的行数。
    rows: u32,
    buf: Vec<u8>,
}

/// 借用单个输出流，把每个 Tile 已积累的行批按写入顺序纯追加到 EOF，并在行内累计 CRC32。
///
/// v2 布局取消了预分配偏移：run 表边写边记录，构建期只剩顺序写，机械盘不再为每次刷盘寻道。
/// 行批 `run_rows` 由 strip_budget 反推，缓冲峰值 = Σ 每层并发列数 ×（行批 + 交接余量）× 该层最宽行字节。
struct RowWriter<'a, W> {
    output: &'a mut W,
    profile: WriteProfile,
    slots: Vec<Option<TileSlot>>,
    hashers: Vec<crc32fast::Hasher>,
    /// 每瓦片已落盘的分段表，写入顺序即文件顺序；finalize 时搬进 Plan 供 index 编码。
    runs: Vec<Vec<Run>>,
    /// 每层一个缓冲池：同层槽位容量一致，瓦片写完后缓冲直接回池复用。
    pool: Vec<Vec<Vec<u8>>>,
    /// 每层单个行批缓冲的字节上界。
    batch_bytes: Vec<usize>,
    strip_budget: usize,
    live_bytes: usize,
    run_rows: u32,
    /// 追加写游标，恒等于已落盘像素字节数，也就是下一次追加的偏移。
    append_at: u64,
    padded: Vec<u8>,
    previous: Vec<Vec<u8>>,
    has_previous: Vec<bool>,
    smaller: Vec<Vec<u8>>,
}

/// 每层最宽 Tile 的行字节数；最后一列更窄，按上界预留才能让整批始终装得下。
fn level_row_bytes(plan: &Plan) -> Vec<usize> {
    plan.levels
        .iter()
        .map(|l| (l.width.min(plan.edge) as usize + 2) * 4)
        .collect()
}

/// 同一层的所有列同进同退（每条源行都会推进本层当前带的每一列），所以峰值只是一列一个缓冲，
/// 再加上新旧两条带交接时那条带里尚未刷掉的过渡行；按并发列数分摊才不会把行批压成几 KB 的碎片。
fn buffer_peak(run_rows: u32, columns: &[u32], row_bytes: &[usize]) -> usize {
    columns
        .iter()
        .zip(row_bytes)
        .map(|(cols, rb)| {
            (run_rows as usize + 2)
                .saturating_mul(*cols as usize)
                .saturating_mul(*rb)
        })
        .sum()
}

/// 瓦片会被切成几段：满一个行批追加一次，写完最后一行再追加尾批，所以是行数向上取整。
fn runs_per_tile(rows: u32, run_rows: u32) -> usize {
    u64::from(rows).div_ceil(u64::from(run_rows.max(1))) as usize
}

/// run 数前缀长度：小于逃逸值写 u8，否则 u8 + u16。
fn run_prefix_len(runs: usize) -> usize {
    if runs < RUN_COUNT_ESCAPE as usize {
        1
    } else {
        3
    }
}

/// 由行批算 index 字节数与 run 表堆占用；字段宽度与 `encode` 共用同一套常量。
fn cost_of_run_rows(plan: &Plan, stamp: &Stamp, run_rows: u32) -> (u64, usize) {
    let mut index = (INDEX_HEADER_FIXED + stamp.path.len() + 4) as u64;
    let mut run_heap = 0usize;
    for l in &plan.levels {
        // 同一层只有满带和最后一条短带两种行高，按带分组计费即可覆盖全部瓦片。
        let full_rows = plan.edge + 2;
        let last_rows = l.height - (l.rows - 1) * plan.edge + 2;
        for (tiles, rows) in [
            (u64::from(l.columns) * u64::from(l.rows - 1), full_rows),
            (u64::from(l.columns), last_rows),
        ] {
            if tiles == 0 {
                continue;
            }
            // 计费比理论值多留一段：缓冲升级失败时允许提前追加，发布时按零补齐到计费字节，
            // 落盘载荷就恒等于准入需求，不会因为分段略多而突破磁盘预算。
            let runs = runs_per_tile(rows, run_rows) + 1;
            let entry = TILE_ENTRY_FIXED as u64
                + run_prefix_len(runs) as u64
                + RUN_ENTRY as u64 * runs as u64;
            index += entry * tiles;
            run_heap += (runs * size_of::<Run>()) * tiles as usize;
        }
    }
    (index, run_heap)
}

/// 一次构建的定价：行批、含 run 表的 index 字节数、Builder 自有内存与行批缓冲预算。
/// 磁盘准入和恢复测试必须共用它，否则"落盘载荷恰好等于准入需求"这类断言会和实际发布尺寸脱节。
#[derive(Clone, Copy, Debug)]
struct Pricing {
    run_rows: u32,
    index_bytes: u64,
    builder_owned: usize,
    strip_budget: usize,
}

/// 按几何与预算定价。index 的 run 表大小依赖行批，行批又依赖预算，所以三者一起算出来。
fn price_build(plan: &Plan, stamp: &Stamp, budget: &CacheBudget) -> Result<Pricing> {
    let owned_rows: usize = plan.levels.iter().map(|l| l.width as usize * 4 * 8).sum();
    let max_tile = plan
        .tiles
        .iter()
        .map(|t| t.length as usize)
        .max()
        .unwrap_or(0);
    // 不含 index 与 run 表的自有内存：两者大小都取决于行批，这里先按几何与索引数组计费。
    let fixed_owned = owned_rows
        .checked_add(max_tile)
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
    // 留出 4 MiB 安全余量；其余可用于行批缓冲、run 表与 index，严格不突破 Builder 预算。
    let strip_ceiling = budget
        .builder_bytes
        .saturating_sub(StreamBudget::default().decoder_bytes)
        .saturating_sub(4 * 1024 * 1024);
    // 构建期粗览预览的固定 CPU 缓冲按当前几何的实际上界计费（≤ overview::OVERVIEW_BUDGET_BYTES）；
    // 该缓冲只在带 sink 的冷构建路径真正分配，此处统一计费保证测试与生产共用同一预算口径。
    let overview_bytes = overview::budget_bytes(plan.size);
    let run_rows = fit_run_rows(
        plan,
        stamp,
        strip_ceiling,
        fixed_owned,
        budget.run_rows,
        overview_bytes,
    );
    let (index_bytes, run_heap) = cost_of_run_rows(plan, stamp, run_rows);
    let builder_owned = fixed_owned
        .checked_add(index_bytes as usize)
        .and_then(|v| v.checked_add(run_heap))
        .and_then(|v| v.checked_add(overview_bytes))
        .context("Builder 内存溢出")?;
    let strip_budget = strip_ceiling.saturating_sub(builder_owned);
    Ok(Pricing {
        run_rows,
        index_bytes,
        builder_owned,
        strip_budget,
    })
}

/// 反推行批：行批越大写块越大，但缓冲峰值、run 表、index 和粗览预览缓冲都要留在 Builder 预算内。
/// 从上限往下取第一个装得下的行批；更小的行批只会减少缓冲，逐项试下去必然收敛。
/// `overview_bytes` 与 `price_build` 的 builder_owned 同一口径，保证定价行批不会被
/// `RowWriter::new` 的 strip_budget 二次收紧——两者不一致时 index 会超过准入计费。
#[allow(clippy::too_many_arguments)]
fn fit_run_rows(
    plan: &Plan,
    stamp: &Stamp,
    strip_ceiling: usize,
    fixed_owned: usize,
    limit: u32,
    overview_bytes: usize,
) -> u32 {
    let columns: Vec<u32> = plan.levels.iter().map(|l| l.columns).collect();
    let row_bytes = level_row_bytes(plan);
    let cap = limit.clamp(1, plan.edge + 2);
    for run_rows in (1..=cap).rev() {
        let (index_bytes, run_heap) = cost_of_run_rows(plan, stamp, run_rows);
        let peak = buffer_peak(run_rows, &columns, &row_bytes);
        if peak
            .saturating_add(run_heap)
            .saturating_add(fixed_owned)
            .saturating_add(index_bytes as usize)
            .saturating_add(overview_bytes)
            <= strip_ceiling
        {
            return run_rows;
        }
    }
    1
}

impl<'a, W: Write> RowWriter<'a, W> {
    fn new(
        plan: &Plan,
        output: &'a mut W,
        strip_budget: usize,
        run_rows_limit: u32,
    ) -> Result<Self> {
        let count = plan.tiles.len();
        let columns: Vec<u32> = plan.levels.iter().map(|l| l.columns).collect();
        let row_bytes = level_row_bytes(plan);
        // 调用方给出行批上限；若缓冲峰值装不进 strip_budget，就在更小的行批处收紧，绝不超支。
        let mut run_rows = run_rows_limit.max(1).clamp(1, plan.edge + 2);
        while run_rows > 1 && buffer_peak(run_rows, &columns, &row_bytes) > strip_budget {
            run_rows -= 1;
        }
        let batch_bytes: Vec<usize> = row_bytes
            .iter()
            .map(|rb| (*rb).max(1) * run_rows as usize)
            .collect();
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
        let mut runs = Vec::new();
        runs.try_reserve_exact(count)
            .context("Tile 分段表分配失败")?;
        runs.resize_with(count, Vec::new);
        let mut pool = Vec::with_capacity(plan.levels.len());
        pool.resize_with(plan.levels.len(), Vec::new);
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
            runs,
            pool,
            batch_bytes,
            strip_budget,
            live_bytes: 0,
            run_rows,
            append_at: 0,
            padded,
            previous,
            has_previous: vec![false; plan.levels.len()],
            smaller,
        })
    }

    /// 把一个瓦片已积累的行批整体追加到 EOF，并在 run 表记下这一段。
    /// 瓦片写完最后一行时顺带把缓冲回收到本层池内，活动缓冲数因此不会超过 buffer_peak 的并发上界。
    fn flush_slot(&mut self, id: usize, level: usize, last_row: u32) -> Result<()> {
        let Some(slot) = self.slots[id].as_mut() else {
            return Ok(());
        };
        if slot.buf.is_empty() {
            return Ok(());
        }
        let len = slot.buf.len();
        ensure!(len <= u32::MAX as usize, "单个 run 长度超过索引上限");
        let at = Instant::now();
        self.output.write_all(&slot.buf)?;
        self.profile.elapsed += at.elapsed();
        self.profile.calls += 1;
        self.profile.bytes += len as u64;
        self.runs[id].push(Run {
            offset: self.append_at,
            len: len as u32,
        });
        self.append_at += len as u64;
        slot.buf.clear();
        slot.rows = 0;
        if slot.next_row >= last_row
            && let Some(slot) = self.slots[id].take()
            && slot.buf.capacity() > 0
        {
            self.pool[level].push(slot.buf);
        }
        Ok(())
    }

    /// 取一个本层缓冲：优先接管池里的整批缓冲；池空时只先占一行。带末交接会让新旧两条带同时存在，
    /// 新带先按单行占位，等上一带在同一源行里刷完回池后再升级成整批，峰值就压回"每层一条带"的量级。
    fn take_buffer(&mut self, level: usize, stride: usize) -> Vec<u8> {
        if let Some(buf) = self.pool[level].pop() {
            return buf;
        }
        let mut buf = Vec::new();
        if buf.try_reserve_exact(stride).is_ok() {
            self.live_bytes = self.live_bytes.saturating_add(buf.capacity());
        }
        buf
    }

    /// 把单行缓冲升级成整批缓冲：接管池里的整批缓冲，或按剩余预算就地扩容。返回 false 表示拿不到容量。
    fn promote_buffer(&mut self, id: usize, level: usize) -> bool {
        let batch = self.batch_bytes[level];
        let Some(slot) = self.slots[id].as_mut() else {
            return false;
        };
        if slot.buf.capacity() >= batch {
            return false;
        }
        if let Some(mut big) = self.pool[level].pop() {
            big.extend_from_slice(&slot.buf);
            self.live_bytes = self
                .live_bytes
                .saturating_add(big.capacity())
                .saturating_sub(slot.buf.capacity());
            slot.buf = big;
            return true;
        }
        let old = slot.buf.capacity();
        // 已经计入预算的容量可以先扣掉，只有新增部分才受 strip_budget 约束。
        if batch.saturating_sub(old) > self.strip_budget.saturating_sub(self.live_bytes) {
            return false;
        }
        let extra = batch.saturating_sub(slot.buf.len());
        if slot.buf.try_reserve_exact(extra).is_err() {
            return false;
        }
        self.live_bytes = self
            .live_bytes
            .saturating_add(slot.buf.capacity())
            .saturating_sub(old);
        true
    }

    fn write_row(&mut self, plan: &Plan, id: usize, y: u32, row: &[u8]) -> Result<()> {
        let tile = &plan.tiles[id];
        let stride = (tile.width as usize + 2) * 4;
        ensure!(
            row.len() == stride && y < tile.height + 2,
            "Tile 行布局错误"
        );
        let level = tile.level as usize;
        let last_row = tile.height + 2;

        // 严格验证单调行序，保证行内 CRC32 与整块落盘字节完全一致，run 边界也只落在整行上。
        match self.slots[id].as_ref() {
            Some(slot) => ensure!(slot.next_row == y, "Tile 行写入顺序非法"),
            None => ensure!(y == 0, "Tile 首行必须从 0 开始"),
        }
        self.hashers[id].update(row);
        if self.slots[id].is_none() {
            let buf = self.take_buffer(level, stride);
            self.slots[id] = Some(TileSlot {
                next_row: y,
                rows: 0,
                buf,
            });
        }
        // 缓冲装不下下一行就先升级成整批；实在拿不到容量才提前追加，宁可写小块也不能突破 Builder 预算。
        let short = self.slots[id]
            .as_ref()
            .is_some_and(|s| s.buf.len() + stride > s.buf.capacity());
        if short && !self.promote_buffer(id, level) {
            self.flush_slot(id, level, last_row)?;
            let slot = self.slots[id].as_mut().expect("写入槽刚建立");
            if slot.buf.capacity() < stride {
                slot.buf
                    .try_reserve_exact(stride)
                    .context("Tile 行批缓冲内存分配失败")?;
                self.live_bytes = self.live_bytes.saturating_add(slot.buf.capacity());
            }
        }
        {
            let slot = self.slots[id].as_mut().expect("写入槽刚建立");
            slot.buf.extend_from_slice(row);
            slot.rows += 1;
            slot.next_row += 1;
        }
        // 攒满一个行批、或写完最后一行，就把缓冲整段追加到 EOF：追加布局不需要回写，也就没有空洞。
        let flush_now = self.slots[id]
            .as_ref()
            .is_some_and(|s| s.next_row >= last_row || s.rows >= self.run_rows);
        if flush_now {
            self.flush_slot(id, level, last_row)?;
        }
        Ok(())
    }

    /// 刷掉残留行批，把 run 表与整块 CRC 写回 Plan，并断言每块瓦片和整条日志都写满计划字节。
    fn finalize_crcs(mut self, plan: &mut Plan) -> Result<WriteProfile> {
        for (id, tile) in plan.tiles.iter_mut().enumerate() {
            let (level, last_row) = (tile.level as usize, tile.height + 2);
            if self.slots[id].is_some() {
                self.flush_slot(id, level, last_row)?;
            }
            let written: u64 = self.runs[id].iter().map(|r| u64::from(r.len)).sum();
            ensure!(
                written == tile.length,
                "Tile {id} 未完整写入所有行：已写 {written}/{} 字节",
                tile.length
            );
            let hasher = std::mem::take(&mut self.hashers[id]);
            tile.crc = hasher.finalize();
            tile.runs = std::mem::take(&mut self.runs[id]);
        }
        ensure!(
            self.append_at == plan.bytes,
            "像素日志只写入 {} 字节，与计划的 {} 字节不符",
            self.append_at,
            plan.bytes
        );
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
    /// 构建期粗览预览的成功发布次数；未挂 sink 或暖命中路径为 0。
    pub(crate) preview_publishes: u32,
}

fn encode(stamp: &Stamp, plan: &Plan) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    b.extend_from_slice(MAGIC);
    // 头部字段的**顺序与数量**就是 `INDEX_HEADER_FIXED` 计的那一段，`open_cache` 按同一顺序读回；
    // `orientation` 是 v3 新增的原生 EXIF 方向，读回时再硬校验一次 1..=8。
    for n in [
        VERSION,
        plan.edge,
        plan.size.width,
        plan.size.height,
        u32::from(plan.size.exif_orientation()),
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
        b.extend_from_slice(&t.crc.to_le_bytes());
        // run 数小于 0xFF 时直接写 u8，否则写逃逸字节再跟 u16；每段是 (offset u64, len u32)。
        let runs = t.runs.len();
        ensure!(runs <= u16::MAX as usize, "Tile 分段数超过索引上限");
        if runs < RUN_COUNT_ESCAPE as usize {
            b.push(runs as u8);
        } else {
            b.push(RUN_COUNT_ESCAPE);
            b.extend_from_slice(&(runs as u16).to_le_bytes());
        }
        for r in &t.runs {
            b.extend_from_slice(&r.offset.to_le_bytes());
            b.extend_from_slice(&r.len.to_le_bytes());
        }
    }
    ensure!(b.len() as u64 <= MAX_INDEX, "缓存索引过大");
    let crc = crc32fast::hash(&b);
    b.extend_from_slice(&crc.to_le_bytes());
    Ok(b)
}

/// 把索引补齐到准入字节再重新封 CRC：分段数只会不比预估多，补齐让落盘载荷与准入计费严格一致。
fn seal_index(index: Vec<u8>, total: usize) -> Result<Vec<u8>> {
    ensure!(
        index.len() <= total,
        "缓存索引 {} 字节超过准入计费 {total} 字节",
        index.len()
    );
    let mut body = index;
    body.truncate(body.len() - 4);
    body.resize(total - 4, 0);
    let crc = crc32fast::hash(&body);
    body.extend_from_slice(&crc.to_le_bytes());
    Ok(body)
}

struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(self.0.len() >= n, "缓存索引截断");
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
}

/// 打开并逐字段校验一个已发布的索引。任何不符都返回 Err，调用方据此当作未命中去重建，
/// 绝不带着对不上的几何或方向去画像素。
///
/// `expected_size` 是同一份源文件刚 `stream::inspect` 出来的几何与**原生方向**。索引里的这两个
/// 字段必须与它完全一致才算可复用：方向对不上说明磁盘条目与源文件已经不是同一件事（格式漂移、
/// 或源被换而 Stamp 没变），静默复用就会按旧方向画一张本该旋转的图。读回时还单独硬校验一次
/// 1..=8（`StreamSize::oriented`），0 与 9+ 一律拒绝而不是默认成"正常方向"。
fn open_cache(directory: &Path, expected: &Stamp, expected_size: StreamSize) -> Result<DiskCache> {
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
    // 版本位是旧格式的唯一门槛：v2 头部没有方向字段、布局也不同，这里必须让整条索引按
    // "格式版本不兼容"失败（→ 冷重建），而不是把后面 4 字节当成方向读出一个错值继续画。
    ensure!(
        c.take(8)? == MAGIC && c.u32()? == VERSION,
        "缓存格式版本不兼容"
    );
    let edge = c.u32()?;
    let (width, height) = (c.u32()?, c.u32()?);
    let orientation = c.u32()?;
    ensure!(
        orientation <= u32::from(u16::MAX),
        "缓存索引的 EXIF 方向字段超出 u16 范围"
    );
    let size = StreamSize::oriented(width, height, orientation as u16)?;
    ensure!(
        size == expected_size,
        "缓存索引的几何或原生方向与源文件不符"
    );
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
                == [t.level, t.x, t.y, t.width, t.height],
            "缓存 Tile 几何非法"
        );
        t.crc = c.u32()?;
        let flag = c.u8()?;
        let runs = if flag == RUN_COUNT_ESCAPE {
            c.u16()? as usize
        } else {
            flag as usize
        };
        // 每段至少一整行、至多整块，段数不会超过瓦片行数：索引尺寸与读回次数都有硬上界。
        let stride = (t.width as usize + 2) * 4;
        ensure!(
            runs >= 1 && runs <= t.height as usize + 2,
            "缓存 Tile 分段数非法"
        );
        let mut table: Vec<Run> = Vec::new();
        table.try_reserve(runs).context("缓存索引内存分配失败")?;
        let mut covered = 0u64;
        let mut previous_end = 0u64;
        for _ in 0..runs {
            let offset = c.u64()?;
            let len = c.u32()?;
            let end = offset
                .checked_add(u64::from(len))
                .context("缓存分段偏移溢出")?;
            ensure!(
                len as usize >= stride
                    && (len as usize).is_multiple_of(stride)
                    && offset >= previous_end
                    && end <= plan.bytes,
                "缓存 Tile 分段非法"
            );
            covered += u64::from(len);
            previous_end = end;
            table.push(Run { offset, len });
        }
        ensure!(covered == t.length, "缓存 Tile 分段长度与瓦片不符");
        t.runs = table;
    }
    // 准入按预估分段计费，实际分段更少时补齐的都是零字节；出现其它尾部数据仍然拒绝复用。
    ensure!(c.0.iter().all(|&b| b == 0), "缓存索引存在尾部数据");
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
        // owner 的排他打开（share_mode 0）在负载下会被外部扫描句柄瞬时拒绝
        // （os error 5/32，2026-12-19 全量并行复现）：同一预算内重试，
        // 超预算或非瞬时错误仍按「留待下一次 miss」吞掉。
        for attempt in 0..TRANSIENT_IO_ATTEMPTS {
            match remove_inactive(&self.0) {
                Ok(()) => {
                    // 允许共享删除的目录读者会让名字暂时留在父目录中。只在待删除时
                    // 有限等待，超时或同名目录已被重建都不再删除，保留原始构建错误。
                    let _ = path_blocked(&self.0);
                    return;
                }
                Err(error)
                    if attempt + 1 < TRANSIENT_IO_ATTEMPTS
                        && error
                            .downcast_ref::<io::Error>()
                            .is_some_and(is_transient_io) =>
                {
                    std::thread::sleep(TRANSIENT_IO_DELAY);
                }
                Err(_) => return,
            }
        }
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

/// Windows 把「已置好删除位、名字还没从父目录摘掉」的路径报成 ERROR_ACCESS_DENIED(5)：
/// 内核态是 STATUS_DELETE_PENDING，Win32 侧一律映射到 5。只要有另一个打开方（实时防护、
/// 备份、目录列举）在我们置位之前打开了这个目录还没关，名字就会多活几毫秒。
/// 标准库的 `remove_dir_all` 同样把它当作「已有人在删，稍后会成功」跳过，而不是当失败。
const ERROR_PATH_PENDING_DELETE: i32 = 5;
/// 等名字摘掉的预算：60 × 5ms = 300ms，比实测的毫秒级收尾宽一个量级，
/// 又不会把大图 Worker 长时间挂住；用尽后按失败处理，绝不放行。
const PENDING_DELETE_ATTEMPTS: u32 = 60;
const PENDING_DELETE_DELAY: Duration = Duration::from_millis(5);

// 只在当前测试线程观察到待删除状态时释放模拟的目录读者，不按时钟猜测删除时机。
#[cfg(test)]
thread_local! {
    static BUILD_READER: std::cell::Cell<Option<File>> = const { std::cell::Cell::new(None) };
}

fn pending_delete_wait() {
    #[cfg(test)]
    drop(BUILD_READER.take());
    std::thread::sleep(PENDING_DELETE_DELAY);
}

/// 一次观测对「这个名字还在不在、还能不能用」的回答。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathState {
    /// 名字已经不在了。
    Absent,
    /// 名字还在，而且还能按缓存目录打开：旧的无效缓存仍会挡住发布。
    Present,
    /// 名字停在删除收尾里（拒绝访问）：对象已置删除位，没有别的句柄压着就会自己消失。
    PendingDelete,
}

/// 在有限预算内把 `PendingDelete` 等成 `Absent`。预算用尽仍待删除时返回错误——
/// 宁可失败，也不把可能还在的旧缓存当作已清理。
/// `probe` 与 `wait` 由调用方注入：用例可以排出确定性的「前 N 次待删除、之后消失」序列，
/// 既不需要真的睡觉，也不可能用 sleep 掩盖竞态。
fn settle_path(
    probe: &impl Fn() -> io::Result<PathState>,
    wait: &impl Fn(),
) -> io::Result<PathState> {
    for attempt in 0..PENDING_DELETE_ATTEMPTS {
        match probe()? {
            state @ (PathState::Absent | PathState::Present) => return Ok(state),
            PathState::PendingDelete => {
                if attempt + 1 == PENDING_DELETE_ATTEMPTS {
                    return Err(io::Error::from_raw_os_error(ERROR_PATH_PENDING_DELETE));
                }
                wait();
            }
        }
    }
    // 预算为 0 时才会走到这里，按「无法判定」处理，与预算用尽同口径。
    Err(io::Error::from_raw_os_error(ERROR_PATH_PENDING_DELETE))
}

/// 按属性判断名字是否仍然存在。删除**之前**的存在性检查用这一条：此时不存在收尾态，
/// 属性够用，而且拒绝访问本来就该被当作「读不到、不能证明归属」。
fn path_present(path: &Path) -> io::Result<bool> {
    let probe = || match fs::symlink_metadata(path) {
        Ok(_) => Ok(PathState::Present),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(PathState::Absent),
        Err(error) if error.raw_os_error() == Some(ERROR_PATH_PENDING_DELETE) => {
            Ok(PathState::PendingDelete)
        }
        Err(error) => Err(error),
    };
    Ok(matches!(
        settle_path(&probe, &pending_delete_wait)?,
        PathState::Present
    ))
}

/// 按「还能不能当缓存目录打开」判断名字是否仍挡住发布。删除**之后**的复核必须走这一条：
/// 本机实测（`logs/pending-delete-evidence.txt`）名字停在删除收尾里时
/// `symlink_metadata` 会成功返回「仍在」、而 `read_dir`/按目录打开都报拒绝访问，
/// 只看属性就会把已经在删的目录误判成「归属不明、正在使用」，把构建白白打死。
fn path_blocked(path: &Path) -> io::Result<bool> {
    let probe = || {
        match pin_directory(path, false) {
            Ok(_) => Ok(PathState::Present),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(PathState::Absent),
            Err(error) if error.raw_os_error() == Some(ERROR_PATH_PENDING_DELETE) => {
                Ok(PathState::PendingDelete)
            }
            // `pin_directory` 对非目录/重解析点返回的自定义拒绝访问：仍按「挡住」处理，
            // 调用方据此报错，绝不放行。
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(PathState::Present),
            Err(error) => Err(error),
        }
    };
    Ok(matches!(
        settle_path(&probe, &pending_delete_wait)?,
        PathState::Present
    ))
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
        // 条目名可能正停在上一轮清理的删除收尾里：已消失或属性直接拒绝访问都按
        // 「不计费、不淘汰」跳过——否则一次清理会把下一次清理打成拒绝访问；
        // 别的 I/O 失败仍按原口径报错，不把读不到的目录混过预算。
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(ERROR_PATH_PENDING_DELETE) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("cache-") && !name.starts_with(".build-") {
            continue;
        }
        let directory = match pin_directory(&entry.path(), false) {
            Ok(file) => file,
            // 属性查到与真正打开之间名字消失了、或落进删除收尾（拒绝访问）：
            // 同样是别的清理在收尾，跳过而不是报错。
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) if error.raw_os_error() == Some(ERROR_PATH_PENDING_DELETE) => continue,
            Err(error) => return Err(error.into()),
        };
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
    let target_exists = path_present(target)?;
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
                    // 与主动清理共用同一条「有人正占着」判定，避免两处口径漂移。
                    if !is_busy(&error) {
                        return Err(error.context("缓存清理 I/O 失败"));
                    }
                    eprintln!("Tile 缓存保留未能安全清理的条目：{error:#}");
                }
            }
        }
    }
    // 删除走到「置好删除位、名字还压在别人的只读句柄上」这一步时，Windows 的删除收尾会让
    // 这个目录既查得到属性、又打不开也列不出（实测见 logs/pending-delete-evidence.txt）。
    // 成员与目录都已由我们的独占句柄置过删除位，不可能再被当成有效缓存读出来，所以这里按
    // 「能不能再当缓存目录打开」复核，并在有限预算内等名字真正摘掉：等掉才放行，等不掉报错。
    ensure!(
        !path_blocked(target)?,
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

// ---------------------------------------------------------------------------
// 缓存占用读数与主动清理（设置页「大图缓存」用）
// ---------------------------------------------------------------------------

/// 缓存占用读数。只统计**能证明归属**的成员：归属不明的目录既不计字节也不计条目，
/// 否则界面上会显示一个包含了别人文件的数字，用户按它做决定就是错的。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheUsage {
    pub(crate) entries: usize,
    pub(crate) bytes: u64,
}

/// 一次清理的结果。删掉的与保留的分开报：保留不代表失败，
/// 可能是归属不明（绝不删），也可能是正被活动 Reader 占着（删不掉，下次再说）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PurgeReport {
    pub(crate) removed_entries: usize,
    pub(crate) removed_bytes: u64,
    pub(crate) retained_entries: usize,
    pub(crate) retained_bytes: u64,
}

/// 每 GiB 的字节数。**只在测试里用**：把注入的可用空间写成「1234 GiB」这种好核对的数。
///
/// 生产路径上不再需要它——字节数换算成 GiB 是文案层的事（`page_text::gib_value`），
/// 本模块只交出原始字节数。让换算留在缓存层的话，中英文两侧就得各自再写一遍格式化。
#[cfg(test)]
const GIB: u64 = 1024 * 1024 * 1024;

/// 建议改到哪块盘。只留界面真正要用的三样，`volume::Ranked` 里那些排序理由码
/// 不外泄：调用方要的是「落哪儿」，不是「为什么别的盘没被选上」。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VolumeSuggestion {
    /// 盘符（大写，如 `'E'`）。
    pub(crate) letter: char,
    /// 介质类型。**`Unknown` 必须如实说未知**，不许含糊成固态：
    /// 用户照着「固态」去挪缓存，结果挪到一块机械盘上，开图会更慢而不是更快。
    pub(crate) media: super::volume::MediaKind,
    /// 该卷可用空间；探不到为 `None`，界面说「容量未知」，不编一个数字。
    pub(crate) free_bytes: Option<u64>,
}

/// 一次「缓存超过上限、拒绝构建」的**结构化事实**。
///
/// 为什么要有这个结构，而不是继续只给一条字符串：这条事实有两个消费者，
/// 一个要**句子**（暗房失败卡、日志），一个要**数字**（首开对话框的三个动作——
/// 「按推荐建立」得知道该把本次上限提到多少，「打开设置」得知道建议哪块盘）。
/// 只给句子的话，对话框那边就得反过来 parse 一段人类文案，而那件事注定做不牢：
/// 文案一改、语言一切，parse 就崩。所以这里交出的是字段，句子由 `page_text`
/// 按当前语言现场拼（见 [`std::fmt::Display`] 的实现）。
///
/// 本模块**不写任何一个要显示给用户的字**：语言归 `page_text`，
/// 键名选择也在那边按这些字段决定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OverBudget {
    /// 这张图的缓存实际需要多少字节（层 0 像素 + 金字塔 + 索引）。
    pub(crate) needed_bytes: u64,
    /// 本次构建生效的磁盘上限（字节）。
    pub(crate) limit_bytes: u64,
    /// 缓存根目录（已 canonicalize）。
    pub(crate) cache_dir: PathBuf,
    /// 缓存目录所在卷的可用空间；读不出来为 `None`，此时 `free_space_error` 带原因。
    /// 与 `None` 且不报错是两件事，所以两格分开：读不出来不该被当成「剩 0 B」。
    pub(crate) volume_free_bytes: Option<u64>,
    /// `volume_free_bytes` 为 `None` 时的失败原因（`{:#}` 形式的错误链）。
    pub(crate) free_space_error: Option<String>,
    /// 建议改到哪块盘；本机没有装得下它的固定盘时为 `None`。
    pub(crate) suggestion: Option<VolumeSuggestion>,
}

impl std::fmt::Display for OverBudget {
    /// 人类可读的那一段。**在渲染这一刻**按当前语言取键，不在拒绝构建那一刻定死：
    /// 用户可能在构建失败与看到失败卡之间切了语言。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::page_text::over_budget_text(self))
    }
}

impl std::error::Error for OverBudget {}

/// 拒绝构建时把超限这件事读成结构化事实。
///
/// 卷探测只跑一次：`recommend` 要对每个盘符发 IOCTL，重复调用既慢，
/// 又可能在两次之间读到不一致的数。
///
/// 探测本身失败时如实留 `None`，不编一个建议——编出来的建议会把用户
/// 引到一块其实装不下的盘上，那比没有建议更糟。
fn over_budget_facts(
    root: &Path,
    needed: u64,
    limit_bytes: u64,
    available: &impl Fn(&Path) -> Result<u64>,
) -> OverBudget {
    let (volume_free_bytes, free_space_error) = match available(root) {
        Ok(free) => (Some(free), None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    let recommendation = super::volume::recommend(needed);
    let suggestion = recommendation
        .ranked
        .iter()
        .find(|entry| Some(entry.letter) == recommendation.best)
        .map(|entry| VolumeSuggestion {
            letter: entry.letter,
            media: entry.media,
            free_bytes: entry.free_bytes,
        });
    OverBudget {
        needed_bytes: needed,
        limit_bytes,
        cache_dir: root.to_path_buf(),
        volume_free_bytes,
        free_space_error,
        suggestion,
    }
}

/// 读取缓存根目录的当前占用。目录还不存在时按空缓存算，**不报错**：
/// 用户从没打开过大图时，设置页该显示「0 B」而不是一个错误提示。
pub(crate) fn usage(root: &Path) -> Result<CacheUsage> {
    let entries = match managed_entries(root, &|| true) {
        Ok(entries) => entries,
        // 根目录还没建出来：等价于空缓存。其它 I/O 失败仍然如实报错，
        // 不把「读不到」伪装成「没占用」。
        Err(error) if is_missing_root(&error, root) => return Ok(CacheUsage::default()),
        Err(error) => return Err(error),
    };
    Ok(CacheUsage {
        bytes: managed_bytes(&entries)?,
        entries: entries.len(),
    })
}

/// 清空缓存：删掉所有能证明归属的成员，归属不明的一律保留。
///
/// 正被活动 Reader 占用的条目会删不掉，那一条按「保留」计入报告并继续，
/// 不让整个清空操作因为一张正在看的图而失败——与 `clean_for_build` 同一口径。
pub(crate) fn purge_all(root: &Path) -> Result<PurgeReport> {
    purge_matching(root, |_| false)
}

/// 纯函数：这一条缓存是否已过期。
///
/// 三种「不删」的情形分开说清，因为它们理由不同：
/// - `max_age` 为 `None`：用户选了「从不清理」，什么都不该删。
/// - `last_used` 晚于 `now`：时间戳不可信（系统时钟被往回拨过、或从别的机器拷来的缓存）。
///   **取不到可信的时间戳就跳过这一条**，不删——按「很久以前」处理会把刚建的缓存删掉。
/// - 未超过 `max_age`：还没到期。
///
/// 拆成纯函数是为了让判定可以单测而不必真睡觉等 90 天：
/// `now` 与 `last_used` 都是入参，用例直接喂伪造的 `SystemTime`。
fn is_expired(last_used: SystemTime, now: SystemTime, max_age: Option<Duration>) -> bool {
    let Some(max_age) = max_age else {
        return false;
    };
    // duration_since 在 last_used 晚于 now 时返回 Err，那正是「时间戳不可信」这一档。
    match now.duration_since(last_used) {
        Ok(age) => age >= max_age,
        Err(_) => false,
    }
}

/// 按最后使用时间清掉过期的自有缓存。`max_age` 为 `None` 时什么都不删（「从不清理」档）。
///
/// 归属判定与删除动作都复用 `purge_matching`，也就是 `managed_entries` + `remove_inactive`
/// 那一条路：未知成员一律保留，正被占用的条目按「保留」计入报告并继续。
///
/// **时间口径**：`ManagedEntry::modified` 是缓存**目录**的最后写入时间，
/// 对一条完整缓存来说就是它被建成（或成员被改动）的时刻。这与 `clean_for_build`
/// 淘汰旧缓存用的是同一个时间戳，两条路径口径一致。
/// 这里没有用 NTFS 的最后访问时间：自 Vista 起 last-access 更新默认是关掉的
/// （`NtfsDisableLastAccessUpdate`），读它拿到的是一个可能几年不变的数字，
/// 拿它当「最后使用」会比「建成时间」更不可信。
pub(crate) fn purge_expired(
    root: &Path,
    now: SystemTime,
    max_age: Option<Duration>,
) -> Result<PurgeReport> {
    // 「从不清理」时连目录都不读：一次也不必要的 I/O 都不做。
    if max_age.is_none() {
        return Ok(PurgeReport::default());
    }
    purge_matching(root, |entry| !is_expired(entry.modified, now, max_age))
}

/// 清理内核：`keep` 返回 `true` 的成员保留，返回 `false` 的尝试删除。
///
/// **归属判定只有 `managed_entries` 一条路**，这里不另写一套：那条函数要求目录名以
/// `cache-` / `.build-` 开头、是真实目录而非重解析点、且 `owner` 文件内容等于本产品的
/// MAGIC。任何一条不满足就不进列表，于是永远删不到别人的东西。
/// 这是既有安全性质，不为了「清得干净」绕过。
fn purge_matching(root: &Path, keep: impl Fn(&ManagedEntry) -> bool) -> Result<PurgeReport> {
    let entries = match managed_entries(root, &|| true) {
        Ok(entries) => entries,
        Err(error) if is_missing_root(&error, root) => return Ok(PurgeReport::default()),
        Err(error) => return Err(error),
    };
    let mut report = PurgeReport::default();
    for entry in entries {
        if keep(&entry) {
            report.retained_entries += 1;
            report.retained_bytes += entry.bytes;
            continue;
        }
        match remove_inactive(&entry.path) {
            Ok(()) => {
                report.removed_entries += 1;
                report.removed_bytes += entry.bytes;
            }
            Err(error) => {
                // 只把「别人正占着」当保留：活动 Reader、实时防护、备份软件都可能
                // 在我们置删除位之前打开过成员。其余 I/O 失败如实报错，
                // 否则一次磁盘故障会被静默当成「清完了」。
                if is_busy(&error) {
                    report.retained_entries += 1;
                    report.retained_bytes += entry.bytes;
                    eprintln!("Tile 缓存保留未能安全清理的条目：{error:#}");
                } else {
                    return Err(error.context("缓存清理 I/O 失败"));
                }
            }
        }
    }
    Ok(report)
}

/// 根目录不存在（或它本身就停在删除收尾里）时按「空缓存」处理。
fn is_missing_root(error: &anyhow::Error, root: &Path) -> bool {
    if let Some(io_error) = error.downcast_ref::<io::Error>() {
        return io_error.kind() == io::ErrorKind::NotFound
            || io_error.raw_os_error() == Some(ERROR_PATH_PENDING_DELETE);
    }
    !root.exists()
}

/// 删除失败是否属于「有人正占着」。口径与 `clean_for_build` 里那段保留判定完全一致：
/// Win32 侧的拒绝访问(5)/共享冲突(32)/锁定冲突(33)，以及对应的 HRESULT。
fn is_busy(error: &anyhow::Error) -> bool {
    error.downcast_ref::<io::Error>().is_some_and(|e| {
        e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32 | 33))
    }) || error
        .downcast_ref::<windows::core::Error>()
        .is_some_and(|e| matches!(e.code().0 as u32, 0x80070005 | 0x80070020 | 0x80070021))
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
/// 生产构建走 `build_or_open_with_overview`；此入口仅供测试与将来无预览路径使用。
#[cfg(test)]
pub(crate) fn build_or_open_with_progress(
    source: &Path,
    root: &Path,
    budget: CacheBudget,
    valid: impl Fn() -> bool,
    progress: impl FnMut(super::progress::Stage),
) -> Result<(DiskCache, CacheReport)> {
    build_reporting(
        (source, None),
        root,
        budget,
        valid,
        free_bytes,
        progress,
        None,
    )
}

/// 大图 Worker 专用：在进度通知之外，扫描期间把粗览预览快照交给 `overview` sink 增量发布。
/// sink 返回 false 表示代际过期；除发布之外不改变缓存格式、文件发布顺序及取消点。
pub(crate) fn build_or_open_with_overview(
    source: (&Path, Option<crate::image::tiff::Page>),
    root: &Path,
    budget: CacheBudget,
    valid: impl Fn() -> bool,
    progress: impl FnMut(super::progress::Stage),
    overview: OverviewSink<'_>,
) -> Result<(DiskCache, CacheReport)> {
    build_reporting(
        source,
        root,
        budget,
        valid,
        free_bytes,
        progress,
        Some(overview),
    )
}

#[cfg(test)]
fn build_with_space(
    source: &Path,
    root: &Path,
    budget: CacheBudget,
    valid: impl Fn() -> bool,
    available: impl Fn(&Path) -> Result<u64>,
) -> Result<(DiskCache, CacheReport)> {
    build_reporting((source, None), root, budget, valid, available, |_| {}, None)
}

fn build_reporting(
    (source, page): (&Path, Option<crate::image::tiff::Page>),
    root: &Path,
    budget: CacheBudget,
    valid: impl Fn() -> bool,
    available: impl Fn(&Path) -> Result<u64>,
    progress: impl FnMut(super::progress::Stage),
    overview_sink: Option<OverviewSink<'_>>,
) -> Result<(DiskCache, CacheReport)> {
    use super::progress::{Reporter, Stage};
    let mut progress = Reporter::new(progress);
    let started = Instant::now();
    ensure!(valid(), "大图任务已取消");
    progress.report(Stage::Checking);
    let stamp = Stamp::read_page(source, page)?;
    // 选页和大图构建可能相隔一次排队，文件被替换后不可沿用旧目录偏移。
    if let Some(page) = page {
        ensure!(
            crate::image::tiff::Page::find(&mut File::open(source)?, page.index, &valid)?
                == Some(page),
            "TIFF 目录在选页后发生变化"
        );
    }
    let (size, staging_bytes) = stream::inspect_for_cache(source, page)?;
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
    // 命中与否由 `open_cache` 判定：MAGIC/VERSION、几何与原生方向、Stamp、逐瓦片几何任一不符
    // 都返回 Err，这里就当成未命中继续往下冷重建——旧格式的缓存因此是"重建"而不是"画错"。
    //
    // **`budget.disk_bytes` 不参与这里的判定**。它管的是"还要不要再写下去"，不是"已经写好
    // 的这一份还能不能读"。首开对话框抬的那一次性上限从不写回设置，下次启动预算就回到默认
    // 2 GiB；拿它去作废一条完整缓存，用户看到的就是"建一次、第二次打不开"：这里报错 →
    // 落下去重建 → `needed > disk_bytes` → `OverBudget` → 界面「大图缓存构建失败」
    // （48000×32000 那张约 8.2 GiB 的缓存配默认 2 GiB 预算，真进程里优雅退出与硬杀之后各复现一次）。
    // 要缩小用量有两条正路：设置页的清理，或把上限调低之后由 `clean_for_build` 在下一次构建时
    // 逐出——都不该在读取通路上给一份已经成功的缓存判死刑。
    //
    // 瓦片边长不符则确实不能复用：索引与像素全按旧边长排。这里也不报错，按未命中往下重建，
    // `clean_for_build` 会先把这份旧缓存替换掉。
    if let Some(cache) = open_cache(&target, &stamp, size)
        .ok()
        .filter(|cache| cache.plan.edge == budget.tile_edge)
    {
        return Ok((
            cache,
            CacheReport {
                cache_hit: true,
                elapsed: started.elapsed(),
                scan: None,
                builder_owned_bytes: 0,
                phases: BuildProfile::default(),
                preview_publishes: 0,
            },
        ));
    }
    let pricing = price_build(&plan, &stamp, &budget)?;
    let run_rows = pricing.run_rows;
    let index_bytes = pricing.index_bytes;
    let builder_owned = pricing.builder_owned;
    ensure!(
        builder_owned
            .checked_add(StreamBudget::default().decoder_bytes)
            .is_some_and(|n| n <= budget.builder_bytes),
        "Builder 内存预算不足"
    );
    let needed = plan
        .bytes
        .checked_add(index_bytes)
        .and_then(|bytes| bytes.checked_add(staging_bytes))
        .context("缓存大小溢出")?;
    if needed > budget.disk_bytes {
        // 这条报错必须一次把「要多少、上限多少、落在哪个盘、盘还剩多少、该去哪儿改」说全。
        // 原来那句只有「超过磁盘预算」加一句「须负责人批准」，用户看不到任何一个自己的数字，
        // 第一反应就是「程序坏了」（负责人自测时的原话是「坏了」）——而真实原因是
        // 一条他自己在「设置 → 大图缓存」里就能改的配置。
        //
        // 交出去的是 `OverBudget` 这个**错误类型本身**，不是一条拼好的字符串：
        // 上层用 `downcast_ref::<OverBudget>()` 就能拿到全部字段去开首开对话框，
        // 而 `format!("{e:#}")` 仍然给出人类可读的那一段（暗房失败卡与日志用它）。
        // 两条路同源，不存在「对话框读到的数字和卡片上的句子对不上」。
        return Err(anyhow::Error::new(over_budget_facts(
            &root,
            needed,
            budget.disk_bytes,
            &available,
        )));
    }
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
    // 原图只读，在整个扫描期间拒绝改内容，避免构建中途被替换；作用域结束释放共享限制。
    // DELETE 位必须放开：用户在构建中按 Delete 时，shell 的改名/删除不该被本 guard 卡死
    // （构建本身另有代际取消，源消失只会让构建报错，不会写出坏缓存）。
    let _source_guard = OpenOptions::new()
        .read(true)
        .share_mode(crate::image::SOURCE_SHARE_MODE)
        .open(source)?;
    let mut phases = BuildProfile::default();
    let at = Instant::now();
    progress.report(Stage::Reserving);
    // v2 不再 set_len 预分配：预分配会让 NTFS 先把整段写成零，反而多出一次 8 GiB 级写入。
    // plan.bytes 只用于上面的磁盘准入和"未写满即失败"断言，像素文件从第 0 字节起纯追加。
    let mut data = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(temporary.join("pixels.bin"))?;
    let mut writer = RowWriter::new(&plan, &mut data, pricing.strip_budget, run_rows)?;
    phases.reserve = at.elapsed();
    progress.report(Stage::Scanning {
        rows: 0,
        total: size.height,
    });
    // 粗览预览仅在挂有 sink 时启用；分配失败只降级为"无预览"，绝不失败主构建路径。
    let mut overview = match overview_sink {
        Some(sink) => overview::OverviewCollector::new(size, sink)
            .map(Some)
            .unwrap_or_else(|error| {
                eprintln!("大图粗览缓冲分配失败，本次构建不发布预览：{error:#}");
                None
            }),
        None => None,
    };
    let staging_path = temporary.join("adam7.tmp");
    let staging = (staging_bytes != 0).then_some(stream::Adam7Staging {
        path: &staging_path,
        bytes: staging_bytes,
    });
    let report = stream::scan_with_staging(
        source,
        page,
        StreamBudget::default(),
        staging,
        &valid,
        |row, _| {
            match row {
                stream::ScanRow::Complete(y, row) => {
                    push_row(&plan, &mut writer, 0, y, row, &valid)?;
                    if let Some(collector) = overview.as_mut() {
                        collector.on_row(y, row);
                    }
                    progress.report(Stage::Scanning {
                        rows: y + 1,
                        total: size.height,
                    });
                }
                stream::ScanRow::Adam7Preview(y, row) => {
                    if let Some(collector) = overview.as_mut() {
                        collector.on_adam7_row(y, row);
                    }
                }
            }
            Ok(())
        },
    )?;
    let at = Instant::now();
    let total = plan.tiles.len();
    progress.report(Stage::Checksumming { tiles: 0, total });
    phases.writes = writer.finalize_crcs(&mut plan)?;
    progress.report(Stage::Checksumming {
        tiles: total,
        total,
    });
    phases.checksum = at.elapsed();
    ensure!(
        Stamp::read_page(source, page)? == stamp,
        "原图在缓存构建期间发生变化"
    );
    ensure!(valid(), "大图任务已取消");
    let at = Instant::now();
    progress.report(Stage::Syncing);
    data.sync_all()?;
    phases.data_sync = at.elapsed();
    drop(data);
    let at = Instant::now();
    progress.report(Stage::Publishing);
    let mut index = File::create(temporary.join("index.bin"))?;
    index.write_all(&seal_index(encode(&stamp, &plan)?, index_bytes as usize)?)?;
    index.sync_all()?;
    drop(index);
    phases.index_sync = at.elapsed();
    let at = Instant::now();
    rename_cache_directory(&temporary, &target).context("原子发布 Tile Cache 失败")?;
    drop(guard);
    let cache = open_cache(&target, &stamp, size)?;
    phases.publish = at.elapsed();
    Ok((
        cache,
        CacheReport {
            cache_hit: false,
            elapsed: started.elapsed(),
            scan: Some(report),
            builder_owned_bytes: builder_owned,
            phases,
            preview_publishes: overview.as_ref().map_or(0, |c| c.publishes()),
        },
    ))
}

/// 瞬时拒绝预算：外部扫描/索引句柄会把刚创建或刚写完的缓存目录挡几十毫秒。
/// 改名那一刻产品侧不持有 `temporary` 的任何句柄（pin 已在 `PartialBuild::create`
/// 返回时关闭，pixels/index 都已 drop），真进程在负载下实测到 os error 5
/// （2026-12-15 登记、2026-12-19 全量并行复现）。与回收站删除的 25ms 有限重试
/// 同族同先例：只对 5/32 重试到预算，其余错误原样返回，绝不无限等。
const TRANSIENT_IO_ATTEMPTS: u32 = 8;
const TRANSIENT_IO_DELAY: std::time::Duration = std::time::Duration::from_millis(25);

fn is_transient_io(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5) | Some(32))
}

/// 测试收尾删根目录：与产品侧同一预算扛外部扫描句柄的瞬时拒绝（os 5/32）。
/// 只兜时序，不改任何判分断言——判分不过仍然照红。
#[cfg(test)]
fn cleanup_root(root: std::path::PathBuf) -> Result<()> {
    for attempt in 0..TRANSIENT_IO_ATTEMPTS {
        match fs::remove_dir_all(&root) {
            Ok(()) => return Ok(()),
            Err(error) if attempt + 1 < TRANSIENT_IO_ATTEMPTS && is_transient_io(&error) => {
                std::thread::sleep(TRANSIENT_IO_DELAY);
            }
            Err(error) => return Err(error.into()),
        }
    }
    unreachable!("预算内每一轮要么返回成功、要么在末轮交回错误")
}

/// 半成品目录改名成正式缓存（`build_or_open` 的发布点）。
fn rename_cache_directory(temporary: &Path, target: &Path) -> io::Result<()> {
    for attempt in 0..TRANSIENT_IO_ATTEMPTS {
        match fs::rename(temporary, target) {
            Ok(()) => return Ok(()),
            Err(error) if is_transient_io(&error) && attempt + 1 < TRANSIENT_IO_ATTEMPTS => {
                std::thread::sleep(TRANSIENT_IO_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("预算内每一轮要么返回成功、要么在末轮交回错误")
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
    data: &mut RowWriter<'_, impl Write>,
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
    if y.is_multiple_of(2) && y + 1 < l.height {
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

/// 1.0 验收补充用例：「清空缓存」按钮（`purge_all`）与占用读数的端到端行为。
#[cfg(test)]
#[path = "cache_purge_all_tests.rs"]
mod purge_all_tests;

#[cfg(test)]
mod tests {
    use super::super::stream::tests::{
        generate, generate_jpeg, generate_jpeg_oriented, generate_tiff, root,
    };
    use super::*;
    use crate::image::decode_wic;

    /// P08-C 渐进粗览探针（合成小图、无私人样本）：f=1 下发布次数 ≥2、行号单调递增到全高、
    /// 每帧字节 ≤ 预算常量，末帧与源行转换结果逐字节一致；builder 预算必须含概览缓冲。
    #[test]
    fn progressive_overview_publishes_grow_to_full_height_within_budget() -> Result<()> {
        use super::super::overview::{OVERVIEW_BUDGET_BYTES, OverviewFrame};
        let root = root("overview");
        let image = root.join("own.png");
        // 67×137：f=1，137 条概览行，跨越首行 + 4 个 32 行阈值 + 末行，共 6 次发布。
        generate(&image, 67, 137)?;
        type Published = std::sync::Arc<std::sync::Mutex<Vec<(u32, Vec<u8>)>>>;
        let log: Published = Default::default();
        let sink_log = std::sync::Arc::clone(&log);
        let sink = Box::new(move |frame: std::sync::Arc<OverviewFrame>| {
            sink_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((frame.rows, frame.bytes.clone()));
            true
        });
        let (cache, report) = build_or_open_with_overview(
            (&image, None),
            &root.join("tiles"),
            CacheBudget::default(),
            || true,
            |_| {},
            sink,
        )?;
        let frames = std::mem::take(
            &mut *log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let rows: Vec<u32> = frames.iter().map(|(rows, _)| *rows).collect();
        assert!(rows.len() >= 2, "预览发布次数不足：{rows:?}");
        assert!(
            rows.windows(2).all(|w| w[0] < w[1]),
            "行号必须单调递增：{rows:?}"
        );
        assert_eq!(*rows.last().unwrap(), 137, "末帧必须到全高");
        assert_eq!(report.preview_publishes as usize, rows.len());
        for (rows_seen, bytes) in &frames {
            assert!(
                bytes.len() <= OVERVIEW_BUDGET_BYTES,
                "概览缓冲 {bytes} 字节超过预算",
                bytes = bytes.len()
            );
            assert_eq!(
                bytes.len(),
                *rows_seen as usize * 67 * 4,
                "帧行数与字节长度必须一致"
            );
        }
        assert!(
            report.builder_owned_bytes >= 67 * 137 * 4,
            "builder_owned 必须计入概览缓冲"
        );
        // f=1 时概览就是转换后的源行本身：末帧与 stream::scan 逐行拼接结果逐字节一致。
        let mut expected = Vec::new();
        stream::scan(
            &image,
            StreamBudget::default(),
            || true,
            |_, row, _| {
                expected.extend_from_slice(row);
                Ok(())
            },
        )?;
        assert_eq!(frames.last().unwrap().1, expected);
        drop(cache);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 超大 JPEG/TIFF 与 PNG 共用同一条磁盘金字塔：冷构建 → 暖命中 → 瓦片像素等于 WIC 全幅 →
    /// 换掉源修订后必须重建。顺带钉住 `CacheReport::scan` 报出的容器不是 PNG。
    #[test]
    fn jpeg_and_tiff_pyramids_build_reuse_and_invalidate() -> Result<()> {
        use crate::image::{ComMta, SourceIdentity};
        let _com = ComMta::initialize()?;
        let root = root("container-cache");
        for (file, container, build) in [
            (
                "own.jpg",
                super::super::stream::Container::Jpeg,
                Box::new(|path: &Path| generate_jpeg(path, 513, 311))
                    as Box<dyn Fn(&Path) -> Result<()>>,
            ),
            (
                "own.tif",
                super::super::stream::Container::Tiff,
                Box::new(|path: &Path| generate_tiff(path, &[(401, 301), (151, 97)])),
            ),
        ] {
            let image = root.join(file);
            let cache_root = root.join(format!("tiles-{file}"));
            build(&image)?;
            let reference = {
                let source = SourceIdentity::read(&image)?;
                decode_wic(
                    &image,
                    &source,
                    crate::image::ImageBudget::default(),
                    |_, _| {},
                    || true,
                )?
            };
            let (cache, report) =
                build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
            assert!(!report.cache_hit, "{file} 首次构建不应命中缓存");
            let scan = report.scan.expect("{file} 冷构建应带回扫描诊断");
            assert_eq!(scan.container, container, "{file} 的行来源容器判定不符");
            assert_eq!(scan.rows, reference.height);
            // `TilePixels::width` 已经把 1 像素边框算进去，所以内侧 (1,1) 的偏移是
            // `(width + 1) * 4`，那正是源图 (0,0)。瓦片读的是磁盘字节，这条断言因此覆盖
            // "WIC 条带 → 磁盘 → 回读"整条链路，不只是解码那一段。
            let tile = cache.read_tile(cache.plan.levels[0].first)?;
            let at = (tile.width as usize + 1) * 4;
            let inner = &tile.bytes[at..at + 4];
            anyhow::ensure!(
                inner[..4]
                    .iter()
                    .zip(&reference.pixels[..4])
                    .all(|(a, b)| a.abs_diff(*b) <= 1),
                "{file} 的瓦片像素与 WIC 全幅不符：{:?} vs {:?}",
                &inner[..4],
                &reference.pixels[..4]
            );
            let bytes = cache.plan.bytes;
            drop(cache);
            let (cache, report) =
                build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
            assert!(report.cache_hit, "{file} 重开应命中已发布缓存");
            assert_eq!(cache.plan.bytes, bytes);
            assert!(report.scan.is_none(), "暖命中不应重新扫描");
            drop(cache);
            // 同一扩展名换成另一份源修订：缓存键变了，必须冷构建，不能把旧金字塔当命中端出来。
            std::fs::remove_dir_all(&cache_root)?;
            build(&image)?;
            let (_, report) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
            assert!(!report.cache_hit, "{file} 重建不应命中被清掉的缓存");
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 回归：一份**已经建好**的缓存不许因为当前预算变小就读不出来。
    ///
    /// 现场形状＝首开对话框按推荐建完（那一次性上限约 10 GiB，从不写回设置），下次启动预算回到
    /// 默认 2 GiB。修之前这条通路是：命中检查报「缓存配置超过当前预算」→ 落下去重建 →
    /// `needed > disk_bytes` → `OverBudget` → 界面「大图缓存构建失败」，用户看到的就是
    /// 「建一次，第二次打不开」。
    #[test]
    fn a_cache_bigger_than_the_current_budget_still_hits_instead_of_failing() -> Result<()> {
        let root = root("budget-shrank");
        let image = root.join("own.png");
        // 只借两条性质，不靠具体字节数：默认预算装得下这份金字塔，而它自身一定大于下面压小后的上限。
        generate(&image, 600, 400)?;
        let cache_root = root.join("tiles");
        let (cache, report) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
        assert!(!report.cache_hit, "首次构建不应命中缓存");
        let bytes = cache.plan.bytes;
        drop(cache);
        let tight = CacheBudget {
            disk_bytes: bytes / 2,
            ..CacheBudget::default()
        };
        let (cache, report) = build_or_open(&image, &cache_root, tight, || true)?;
        assert!(
            report.cache_hit,
            "上限调小后重开一份完整缓存应当照读，实际却走了重建"
        );
        assert_eq!(cache.plan.bytes, bytes, "命中不该改写已缓存的用量");
        assert!(report.scan.is_none(), "暖命中不应重新扫描");
        assert!(
            cache.read_tile(0).is_ok(),
            "命中的缓存必须真能读出瓦片，否则命中只是个旗标"
        );
        drop(cache);
        // 瓦片边长不符才是真不能复用：索引与像素全按旧边长排。这种要当未命中重建，不许报错。
        let other_edge = CacheBudget {
            disk_bytes: bytes * 4,
            tile_edge: 512,
            ..CacheBudget::default()
        };
        let (cache, report) = build_or_open(&image, &cache_root, other_edge, || true)?;
        assert!(
            !report.cache_hit,
            "瓦片边长变了还当命中，交出去的索引就与几何不符"
        );
        assert_eq!(cache.plan.edge, 512);
        drop(cache);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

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
        cleanup_root(root)?;
        Ok(())
    }

    /// 真进程偶发红的定罪复现（2026-12-19 单子）：负载下外部扫描句柄挡住
    /// `.build-* → cache-*` 的改名，`fs::rename` 报 os error 5，整趟十几秒的构建白丢。
    /// 这里用 `pin_directory` 拿产品同款「不共享删除」的目录句柄做**确定性**阻挡：
    /// ① 短暂阻挡（80ms 后放）必须最终改名成功；② 持续阻挡必须在有限预算内
    /// 放弃并原样交回 os error 5，且不许留下半成品被当成正式缓存。
    #[test]
    fn publish_rename_survives_transient_denial_and_stops_at_budget() -> Result<()> {
        let root = root("rename-retry");
        // ① 短暂阻挡：改名必须成功。
        let from = root.join(".build-transient");
        let to = root.join("cache-transient");
        fs::create_dir(&from)?;
        fs::write(from.join("payload"), b"x")?;
        let blocker = pin_directory(&from, false)?;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(blocker);
        });
        rename_cache_directory(&from, &to).context("短暂阻挡后改名必须成功")?;
        assert_eq!(fs::read(to.join("payload"))?, b"x");
        assert!(!from.exists());
        // ② 持续阻挡：预算内放弃，错误原文可辨，目标位置不得凭空出现目录。
        let stuck = root.join(".build-stuck");
        let stuck_to = root.join("cache-stuck");
        fs::create_dir(&stuck)?;
        let _pinned = pin_directory(&stuck, false)?;
        let at = Instant::now();
        let error = rename_cache_directory(&stuck, &stuck_to).unwrap_err();
        let waited = at.elapsed();
        // 阻挡句柄的类型决定具体码（目录占用=32，扫描拒绝=5）；两者都在瞬时集内，
        // 真进程实测到的是 5。断言只要求「交回瞬时拒绝原文」，不过拟合某一种。
        assert!(
            is_transient_io(&error),
            "放弃后必须交回瞬时拒绝原文：{error}"
        );
        assert!(!stuck_to.exists());
        assert!(
            waited < std::time::Duration::from_secs(2),
            "重试必须有界，实测等待 {waited:?}"
        );
        drop(_pinned);
        cleanup_root(root)?;
        Ok(())
    }

    /// 同族第二处：`PartialBuild::drop` 的半成品回收。owner 用 share_mode 0 排他打开，
    /// 外部句柄压着 owner 时 `remove_inactive` 报 5/32——旧实现一次失败就放弃，
    /// 目录留在原地（真进程红名 `write_failure_propagates...` 的 `!temporary.exists()`
    /// 就是这么断的）。这里用产品同款排他打开做确定性阻挡：80ms 后放，drop 必须收干净。
    #[test]
    fn partial_build_drop_retries_through_transient_owner_denial() -> Result<()> {
        let root = root("drop-retry");
        let temporary = root.join(".build-dropped");
        let guard = PartialBuild::create(&temporary, |owner| owner.write_all(MAGIC))?;
        let blocker = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(temporary.join("owner"))?;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(blocker);
        });
        drop(guard);
        assert!(
            !temporary.exists(),
            "瞬时阻挡解除后 PartialBuild 的 drop 必须把半成品收干净"
        );
        cleanup_root(root)?;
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
        let root = root("write-failure");
        let temporary = root.join(".build-test");
        fs::create_dir(&temporary)?;
        fs::write(temporary.join("owner"), MAGIC)?;
        let plan = Plan::new(StreamSize::new(3, 3), 512)?;
        {
            let _guard = PartialBuild(temporary.clone());
            let mut sink = Fails;
            let mut writer = RowWriter::new(&plan, &mut sink, 0, 256)?;
            let error = push_row(&plan, &mut writer, 0, 0, &[0; 12], &|| true).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<std::io::Error>()
                    .and_then(|e| e.raw_os_error()),
                Some(112)
            );
        }
        assert!(!temporary.exists());
        cleanup_root(root)?;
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
        let root = root("phases");
        for (width, height) in [(1025, 769), (4097, 2049)] {
            let source = root.join(format!("{width}.png"));
            generate(&source, width, height)?;
            let plan = Plan::new(StreamSize::new(width, height), 1024)?;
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
                        let mut writer = RowWriter::new(&plan, &mut sink, 32 * 1024 * 1024, 256)?;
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
    fn cancel_waits_for_the_pending_build_name_to_disappear() -> Result<()> {
        use super::super::progress::Stage;
        let root = root("cancel");
        let image = root.join("own.png");
        let tiles = root.join("tiles");
        generate(&image, 65, 129)?;
        let active = std::cell::Cell::new(true);
        let mut held = None;
        let result = build_or_open_with_progress(
            &image,
            &tiles,
            CacheBudget::default(),
            || active.get(),
            |stage| {
                if matches!(stage, Stage::Scanning { .. }) && active.replace(false) {
                    // 允许共享删除，删除请求会成功，但最后一个目录句柄关闭前仍能枚举到名字。
                    let path = fs::read_dir(&tiles)
                        .unwrap()
                        .map(|entry| entry.unwrap().path())
                        .find(|path| path.is_dir())
                        .unwrap();
                    let reader = OpenOptions::new()
                        .read(true)
                        .share_mode(7)
                        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                        .open(&path)
                        .unwrap();
                    BUILD_READER.set(Some(reader));
                    held = Some(path);
                }
            },
        );
        let error = result.err().context("应在扫描时取消")?;
        assert!(error.to_string().contains("取消"), "{error:#}");
        let path = held.context("没有进入扫描阶段")?;
        let listed = fs::read_dir(&tiles)?.collect::<io::Result<Vec<_>>>()?;
        let visible = listed.iter().any(|entry| entry.path() == path);
        drop(BUILD_READER.take());
        assert!(!visible, "取消返回时父目录仍可枚举到半成品");
        cleanup_root(root)?;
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
        assert!(Plan::new(StreamSize::new(u32::MAX, u32::MAX), 1024).is_err());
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
        // 翻转 version 最低位，保证与当前 VERSION 不一致；旧版本头必须当作 miss 重建。
        bytes[8] ^= 1;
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

    /// index 固定头里 EXIF 方向的字节位置：magic(8) + version/edge/width/height(16) = 24。
    /// 写侧（`encode`）与读侧（`open_cache`）都按这个顺序，测试也按同一个偏移核对，
    /// 这样"字段被挪走但仍能自洽往返"这种改版会被立刻发现。
    const ORIENTATION_FIELD_AT: usize = 8 + 4 * 4;

    /// 把手上的 v3 索引改写回**字节精确的 v2 布局**（去掉 orientation 字段、版本号退回 2、
    /// 重算 CRC），用来证明旧格式缓存走的是"格式版本不兼容 → 重建"，而不是把后面 4 字节
    /// 当成方向读出一个错值继续画。
    fn downgrade_index_to_v2(bytes: &[u8]) -> Result<Vec<u8>> {
        let field =
            |at: usize| -> Result<u32> { Ok(u32::from_le_bytes(bytes[at..at + 4].try_into()?)) };
        anyhow::ensure!(&bytes[..8] == MAGIC, "索引不是本仓库写的格式");
        anyhow::ensure!(field(8)? == VERSION, "只有当前版本可以被降级成判据");
        anyhow::ensure!(bytes.len() > INDEX_HEADER_FIXED + 4, "索引短于固定头");
        let mut out = Vec::with_capacity(bytes.len());
        out.extend_from_slice(&bytes[..8]);
        for value in [
            2u32,
            field(12)?,
            field(16)?,
            field(20)?,
            field(ORIENTATION_FIELD_AT + 4)?,
            field(ORIENTATION_FIELD_AT + 8)?,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        // v2 头之后紧跟源长度 / 修改时间 / 三处采样（v3 里就在偏移 36 起），再是瓦片表与补齐。
        out.extend_from_slice(&bytes[8 + 7 * 4..bytes.len() - 4]);
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        Ok(out)
    }

    /// 原地改写 index 的方向字段并重封 CRC；模拟"索引里的方向与源文件对不上"。
    fn rewrite_orientation(index: &Path, code: u32) -> Result<()> {
        let mut bytes = fs::read(index)?;
        bytes[ORIENTATION_FIELD_AT..ORIENTATION_FIELD_AT + 4].copy_from_slice(&code.to_le_bytes());
        let end = bytes.len() - 4;
        let crc = crc32fast::hash(&bytes[..end]);
        bytes[end..].copy_from_slice(&crc.to_le_bytes());
        fs::write(index, bytes)?;
        Ok(())
    }

    #[test]
    fn tiff_same_geometry_pages_have_independent_tile_caches() -> Result<()> {
        let root = root("tiff-pages");
        let path = root.join("pages.tiff");
        crate::image::formats_tests::write_oriented_tiff(&path, &[(42, 24); 2], true, 1)?;
        for (index, hit) in [(0, false), (1, false), (0, true), (1, true)] {
            let source = crate::image::tiff::identify(&path, index, || true)?;
            let page = source.tiff_page().unwrap();
            let (cache, report) = build_reporting(
                (&path, Some(page)),
                &root.join("tiles"),
                CacheBudget::default(),
                || true,
                free_bytes,
                |_| {},
                None,
            )?;
            assert_eq!(report.cache_hit, hit);
            let tile = cache.read_tile(cache.plan.levels[0].first)?;
            let at = (tile.width as usize + 1) * 4;
            let seed = (20 + 61 * index) as u8;
            assert_eq!(&tile.bytes[at..at + 4], &[seed, seed, seed, 255]);
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn bigtiff_over_texture_limit_builds_real_tiles_and_reopens() -> Result<()> {
        let root = root("big-tiff");
        let path = root.join("big.tif");
        crate::image::formats_tests::write_bigtiff(&path, 16_385, 7, false, false, true)?;
        assert!(
            crate::image::checked_layout(16_385, 7, crate::image::ImageBudget::default()).is_err()
        );
        for hit in [false, true] {
            let (cache, report) =
                build_or_open(&path, &root.join("tiles"), CacheBudget::default(), || true)?;
            assert_eq!(report.cache_hit, hit);
            assert_eq!(cache.plan.size.exif_orientation(), 6);
            let tile = cache.read_tile(cache.plan.levels[0].first)?;
            let at = (tile.width as usize + 2) * 4;
            assert_eq!(&tile.bytes[at..at + 4], &[17, 21, 31, 255]);
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn tiff_rebuilds_legacy_upright_index_and_reopens_corrected_tiles() -> Result<()> {
        let root = root("tiff-index");
        let path = root.join("rotated.tif");
        crate::image::formats_tests::write_oriented_tiff(&path, &[(43, 29)], true, 6)?;
        let open = || build_or_open(&path, &root.join("tiles"), CacheBudget::default(), || true);
        let (cache, _) = open()?;
        let index = cache.directory.join("index.bin");
        drop(cache);
        rewrite_orientation(&index, 1)?;
        for hit in [false, true] {
            let (cache, report) = open()?;
            assert_eq!(report.cache_hit, hit);
            assert_eq!(cache.plan.size.exif_orientation(), 6);
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 原生 EXIF 方向随金字塔一起落盘、一起读回：冷构建 → 校验头字段 → 暖命中仍带同一方向 →
    /// 瓦片像素仍等于按定义式映射后的静态整帧。
    #[test]
    fn pyramid_index_round_trips_the_native_orientation() -> Result<()> {
        let root = root("oriented-index");
        let image = root.join("exif6.jpg");
        let cache_root = root.join("tiles");
        generate_jpeg_oriented(&image, 513, 311, 6)?;
        let size = stream::inspect(&image)?;
        assert_eq!(size.exif_orientation(), 6);
        let (cache, report) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
        assert!(!report.cache_hit, "首次构建不应命中");
        assert_eq!(
            cache.plan.size, size,
            "金字塔必须记住源图的原生方向，而不是只记几何"
        );
        let directory = cache.directory.clone();
        let bytes = cache.plan.bytes;
        drop(cache);
        let index = fs::read(directory.join("index.bin"))?;
        assert_eq!(
            u32::from_le_bytes(index[ORIENTATION_FIELD_AT..][..4].try_into()?),
            6,
            "方向没有按约定的偏移写进固定头"
        );
        assert_eq!(
            u32::from_le_bytes(index[8..12].try_into()?),
            VERSION,
            "带方向的索引必须是新格式版本，旧读者不能复用"
        );
        // 暖命中：方向从磁盘读回，不重新扫描也不把命中打成未命中。
        let (cache, report) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
        assert!(report.cache_hit, "同一修订的带方向索引应当命中");
        assert!(report.scan.is_none(), "命中路径不应重新扫描");
        assert_eq!(cache.plan.size, size);
        assert_eq!(cache.plan.bytes, bytes);
        drop(cache);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 粗览缓冲的带序语义：EXIF 5..8 的超大 JPEG，概览仍然按**解码序**逐行生长，
    /// 概览尺寸按原生几何算。方向只进视图，不许偷偷烘焙进粗览——那需要整幅帧，
    /// 而且会让"构建期预览"与"就绪后瓦片"对同一行给出不同内容。
    #[test]
    fn overview_grows_in_decode_order_for_an_oriented_jpeg() -> Result<()> {
        use super::super::overview::OverviewFrame;
        let root = root("oriented-overview");
        let image = root.join("exif6.jpg");
        // 513×311 ⇒ 采样因子 f=1，概览就是整幅原生像素，逐字节可比。
        generate_jpeg_oriented(&image, 513, 311, 6)?;
        let size = stream::inspect(&image)?;
        assert_eq!(size.exif_orientation(), 6);
        let log: std::sync::Arc<std::sync::Mutex<Vec<std::sync::Arc<OverviewFrame>>>> =
            Default::default();
        let sink_log = std::sync::Arc::clone(&log);
        let sink = Box::new(move |frame: std::sync::Arc<OverviewFrame>| {
            sink_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(frame);
            true
        });
        let (cache, report) = build_or_open_with_overview(
            (&image, None),
            &root.join("tiles"),
            CacheBudget::default(),
            || true,
            |_| {},
            sink,
        )?;
        assert!(report.preview_publishes > 0, "带方向的 JPEG 也应发布粗览");
        // 概览几何按**原生**尺寸：换向后是 311×513，若那里出现换向就说明方向被烘焙了。
        let frames = std::mem::take(&mut *log.lock().unwrap());
        let last = frames.last().expect("至少发布过一帧");
        assert_eq!((last.width, last.height), (513, 311));
        assert_eq!((last.source.width, last.source.height), (513, 311));
        assert_eq!(last.source.exif_orientation(), 6, "概览快照要带上原生方向");
        assert_eq!(last.rows, 311);
        // 末帧逐字节等于按解码序拼接的源行；显示序的话第一个字节就会不同。
        let mut expected = Vec::new();
        stream::scan(
            &image,
            StreamBudget::default(),
            || true,
            |_, row, _| {
                expected.extend_from_slice(row);
                Ok(())
            },
        )?;
        assert_eq!(last.bytes, expected, "粗览不再按解码序生长");
        assert_eq!(cache.plan.size, size);
        drop(cache);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 旧 v2 索引与"方向被改坏"的索引都必须走**重建**，绝不静默复用：
    /// v2 缺少方向字段（格式版本不兼容），非法方向（0/9）与和源文件不一致的方向（2）都不匹配。
    #[test]
    fn stale_and_inconsistent_orientation_records_are_rebuilt_not_reused() -> Result<()> {
        let root = root("orientation-invalid-index");
        let image = root.join("exif8.jpg");
        let cache_root = root.join("tiles");
        generate_jpeg_oriented(&image, 401, 263, 8)?;
        let size = stream::inspect(&image)?;
        let (cache, _) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
        let directory = cache.directory.clone();
        let tiles = cache.plan.tiles.len();
        let payload = std::fs::read(directory.join("pixels.bin"))?.len();
        drop(cache);
        let published = fs::read(directory.join("index.bin"))?;

        // 1) 字节精确的 v2 头：版本号不兼容 → 未命中 → 冷重建，重建后方向又回到 8。
        let downgraded = downgrade_index_to_v2(&published)?;
        fs::write(directory.join("index.bin"), &downgraded)?;
        let (cache, report) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
        assert!(!report.cache_hit, "v2 索引必须按格式不兼容重建，而不是复用");
        assert_eq!(report.scan.expect("重建应带回扫描诊断").rows, 263);
        assert_eq!(cache.plan.size, size);
        assert_eq!(cache.plan.tiles.len(), tiles);
        drop(cache);

        let index = directory.join("index.bin");
        for code in [0u32, 9, 2] {
            // 2) 非法方向（0、9）与合法但不一致的方向（2）：读回硬校验/一致性检查都得挡住。
            rewrite_orientation(&index, code)?;
            let (cache, report) =
                build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
            assert!(
                !report.cache_hit,
                "索引里写着方向 {code}，源文件却是 8：必须重建，不能按错方向画"
            );
            assert_eq!(cache.plan.size, size, "重建后的方向必须回到源图的 8");
            drop(cache);
        }
        // 像素日志没被这轮反复重建改写成长度不符的形状。
        assert_eq!(std::fs::read(directory.join("pixels.bin"))?.len(), payload);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 删除收尾的等掉/放行/报错语义，全部用注入的 probe/wait 走，不真睡觉。
    /// 断言盯死四件事：待删除必须等、查到「仍在」时不许空等、预算必须封顶、
    /// 与待删除无关的错误不得被吞成消失。
    #[test]
    fn pending_delete_settle_waits_reports_and_never_loops_forever() -> io::Result<()> {
        use std::cell::Cell;
        let calls = Cell::new(0u32);
        let waits = Cell::new(0u32);
        let count = || calls.set(calls.get() + 1);
        let reset = || {
            calls.set(0);
            waits.set(0);
        };
        let tick = || waits.set(waits.get() + 1);

        // 1) 连报 3 次待删除、第 4 次消失：判定为已消失，并且正好等 3 次。
        reset();
        let probe = || {
            count();
            Ok(if calls.get() <= 3 {
                PathState::PendingDelete
            } else {
                PathState::Absent
            })
        };
        assert!(
            matches!(settle_path(&probe, &tick)?, PathState::Absent),
            "待删除收敛成消失之后必须放行"
        );
        assert_eq!(
            (calls.get(), waits.get()),
            (4, 3),
            "只在待删除这一档等待，且每次等待都记账"
        );

        // 2) 第一次就查到「仍在」：立刻返回，一次都不等，不许白烧预算。
        reset();
        let probe = || {
            count();
            Ok(PathState::Present)
        };
        assert!(matches!(settle_path(&probe, &tick)?, PathState::Present));
        assert_eq!(
            (calls.get(), waits.get()),
            (1, 0),
            "已有结论时不得重复查询或空等"
        );

        // 3) 一直是待删除：预算用尽必须报错（宁可失败也不放行），查询与等待次数封顶。
        reset();
        let probe = || {
            count();
            Ok(PathState::PendingDelete)
        };
        let error = settle_path(&probe, &tick).expect_err("删不掉的目录不能当成已清理放过去");
        assert_eq!(
            error.raw_os_error(),
            Some(ERROR_PATH_PENDING_DELETE),
            "超预算时要把拒绝访问带回给调用方：{error}"
        );
        assert_eq!(
            (calls.get(), waits.get()),
            (PENDING_DELETE_ATTEMPTS, PENDING_DELETE_ATTEMPTS - 1),
            "查询与等待都必须有上限，不能死循环"
        );

        // 4) 与待删除无关的错误（这里是共享冲突 32）：原样报错，不等、更不当成消失。
        reset();
        let probe = || {
            count();
            Err(io::Error::from_raw_os_error(32))
        };
        let error = settle_path(&probe, &tick).expect_err("别的 I/O 失败不能被吞掉");
        assert_eq!(error.raw_os_error(), Some(32));
        assert_eq!(
            (calls.get(), waits.get()),
            (1, 0),
            "非待删除错误必须立刻返回"
        );
        Ok(())
    }

    /// 两条生产口径的存在性查询必须对「不存在 / 正常目录」给出确定答案，
    /// 并且都不能因为存在性判断本身而等待（拒绝访问档由下一条用例负责）。
    #[test]
    fn presence_probes_answer_without_stalling() -> Result<()> {
        let standing = root("presence-probes");
        let missing = standing.join("never-created");
        let at = Instant::now();
        assert!(path_present(&standing)?, "存在的目录必须判定为仍在");
        assert!(!path_present(&missing)?, "不存在的路径必须判定为已消失");
        assert!(
            path_blocked(&standing)?,
            "能按缓存目录打开的路径必须算作挡住发布"
        );
        assert!(!path_blocked(&missing)?, "没有名字就没什么能挡住发布");
        assert!(
            at.elapsed() < Duration::from_millis(200),
            "常规查询不得触发删除收尾等待，实测 {:?}",
            at.elapsed()
        );
        fs::remove_dir_all(standing)?;
        Ok(())
    }

    /// 复刻 12-15 归档里 11/12 红的现场并把它钉住：另一个只读句柄把旧缓存目录压在删除收尾
    /// （`ERROR_ACCESS_DENIED`/STATUS_DELETE_PENDING）时，重建必须等名字真正摘掉后照常完成，
    /// 而不是把这次构建打成「无效目标缓存无法安全替换 / Access is denied. (os error 5)」。
    /// 外部句柄不是靠固定时长松手，而是观察到属性查询开始报拒绝访问（= 删除位已生效）才松手，
    /// 所以这条用例既是真·并发现场，又不依赖运气。
    #[test]
    fn rebuild_waits_out_a_cache_directory_held_in_pending_delete() -> Result<()> {
        let root = root("pending-delete-holder");
        let image = root.join("own.jpg");
        let cache_root = root.join("tiles");
        generate_jpeg(&image, 601, 399)?;
        let (cache, _) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
        let directory = cache.directory.clone();
        drop(cache);
        // 索引方向被改成与源图不一致：下一次 build_or_open 必须走未命中 + 替换同一个目录。
        rewrite_orientation(&directory.join("index.bin"), 2)?;

        let (armed_tx, armed_rx) = std::sync::mpsc::channel::<bool>();
        let held = directory.clone();
        let holder = std::thread::spawn(move || {
            // 只读 + FILE_SHARE_READ|WRITE|DELETE：这是能与 `pin_directory(delete=true)`
            // 共存的唯一口径，也是实时防护/目录列举的典型打开方式。
            let handle = OpenOptions::new()
                .read(true)
                .share_mode(0x1 | 0x2 | 0x4)
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .open(&held);
            let Ok(handle) = handle else {
                let _ = armed_tx.send(false);
                return;
            };
            let _ = armed_tx.send(true);
            // 松手条件不是时长而是事件：目录一旦进入删除收尾，`read_dir` 立刻报拒绝访问
            // （属性查询反而会成功返回「仍在」——这正是这次偶发红的判据错位）。
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut entered = None;
            while Instant::now() < deadline {
                match fs::read_dir(&held) {
                    Ok(_) => std::thread::sleep(Duration::from_millis(1)),
                    Err(error) if error.raw_os_error() == Some(ERROR_PATH_PENDING_DELETE) => {
                        entered = Some(Instant::now());
                        break;
                    }
                    Err(error) => {
                        entered = Some(Instant::now());
                        eprintln!("持有线程看到非预期错误：{error}");
                        break;
                    }
                }
            }
            println!(
                "PENDING-DELETE-EVIDENCE 进入删除收尾={:?} 属性查询={:?}",
                entered.map(|_| "已确认"),
                fs::symlink_metadata(&held).err().map(|e| e.raw_os_error()),
            );
            drop(handle);
        });
        assert!(
            armed_rx
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or(false),
            "外部句柄没能打开待替换的缓存目录，用例没有构成删除收尾现场"
        );

        let (cache, report) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
        assert!(!report.cache_hit, "方向被改坏后必须重建，而不是复用旧索引");
        assert_eq!(cache.directory, directory, "重建必须发布回同一个缓存键");
        holder.join().expect("持有线程异常退出");
        drop(cache);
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
        // P08-C：与生产 Worker 相同的粗览发布通道，记录首帧行号、到达时刻（相对构建开始）与总次数。
        let probe_started = Instant::now();
        let probe_state: std::sync::Arc<std::sync::Mutex<(u32, u128, u32)>> = Default::default();
        let sink_state = std::sync::Arc::clone(&probe_state);
        let sink = Box::new(
            move |frame: std::sync::Arc<super::super::overview::OverviewFrame>| {
                let mut state = sink_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.0 == 0 {
                    state.0 = frame.rows;
                    state.1 = probe_started.elapsed().as_micros();
                }
                state.2 += 1;
                true
            },
        );
        let (cache, r) =
            build_or_open_with_overview((&image, None), &root, budget, || true, |_| {}, sink)?;
        {
            let state = probe_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            println!(
                "REAL preview first_rows={} first_elapsed_us={} sink_publishes={} report_publishes={}",
                state.0, state.1, state.2, r.preview_publishes
            );
            ensure!(
                state.0 > 0
                    && state.2 >= 2
                    && usize::try_from(state.2) == Ok(r.preview_publishes as usize),
                "真实大图粗览发布异常"
            );
        }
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
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[..3].iter().all(|&v| v <= p[3])),
                "预乘通道大于 Alpha"
            );
        }
        println!(
            "REAL write_avg_bytes={}; calls={} bytes={}",
            r.phases.writes.bytes / r.phases.writes.calls.max(1),
            r.phases.writes.calls,
            r.phases.writes.bytes
        );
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
            let mut write_bytes = 0u64;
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
                write_bytes = report.phases.writes.bytes;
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
                &format!(
                    "write_calls={write_calls} builder_owned_bytes={builder_owned} avg_write_bytes={}",
                    write_bytes / write_calls.max(1)
                ),
            );
            emit_metric(&format!("{tag}_scan"), &scan_t, "");
            emit_metric(&format!("{tag}_decode"), &decode_t, "");
            emit_metric(&format!("{tag}_convert"), &convert_t, "");
            emit_metric(&format!("{tag}_visitor"), &visitor_t, "");
            emit_metric(
                &format!("{tag}_write"),
                &write_t,
                &format!(
                    "write_calls={write_calls} avg_write_bytes={}",
                    write_bytes / write_calls.max(1)
                ),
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

    /// 把一个目录的最后写入时间改成指定时刻。只给过期清理的用例用：
    /// 判定口径是 90 天，用例不能真睡 90 天，只能伪造时间戳。
    fn set_dir_mtime(path: &Path, when: SystemTime) -> Result<()> {
        let file = OpenOptions::new()
            .read(true)
            // 只请求「写属性」（FILE_WRITE_ATTRIBUTES = 0x100）：改时间戳不需要写数据的
            // 权限，多请求只会在只读卷或被占用的目录上白白失败。
            .access_mode(0x100)
            // BACKUP_SEMANTICS 是打开目录句柄的必要标志。
            .custom_flags(BACKUP_SEMANTICS)
            .open(path)?;
        // FILETIME 是 1601-01-01 起的 100 纳秒计数；UNIX_EPOCH 距它 11644473600 秒。
        // 秒级精度足够：判定粒度是天。
        let intervals = when
            .duration_since(UNIX_EPOCH)?
            .as_secs()
            .checked_mul(10_000_000)
            .context("时间戳换算溢出")?
            .checked_add(11_644_473_600u64 * 10_000_000)
            .context("时间戳换算溢出")?;
        let ft = windows::Win32::Foundation::FILETIME {
            dwLowDateTime: (intervals & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (intervals >> 32) as u32,
        };
        // SAFETY: file 持有该目录的有效句柄（以 BACKUP_SEMANTICS 打开），ft 在同步调用期间
        // 存活于本栈帧；创建时间与最后访问时间传 None 表示不改，只写最后写入时间。
        unsafe {
            windows::Win32::Storage::FileSystem::SetFileTime(
                windows::Win32::Foundation::HANDLE(file.as_raw_handle()),
                None,
                None,
                Some(&raw const ft),
            )
        }?;
        Ok(())
    }

    /// 造一个「能证明归属」的缓存成员：目录名合规 + owner 文件内容等于 MAGIC。
    /// 这正是 `managed_entries` 认归属的两个条件，少一个都不算我们的缓存。
    fn fake_owned_cache(
        root: &Path,
        name: &str,
        payload: usize,
        when: SystemTime,
    ) -> Result<PathBuf> {
        let dir = root.join(name);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("owner"), MAGIC)?;
        fs::write(dir.join("pixels.bin"), vec![0u8; payload])?;
        fs::write(dir.join("index.bin"), vec![0u8; payload / 4])?;
        set_dir_mtime(&dir, when)?;
        Ok(dir)
    }

    /// 过期判定的纯函数表：从不清理、时间戳不可信、边界、未到期。
    /// 用伪造的 `SystemTime`，不睡一秒。
    #[test]
    fn expiry_decision_never_deletes_on_untrusted_or_absent_evidence() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let day = Duration::from_secs(24 * 60 * 60);

        // 「从不清理」：max_age 为 None 时什么都不算过期，哪怕缓存是一年前建的。
        assert!(!is_expired(now - 400 * day, now, None));

        let max_age = Some(90 * day);
        // 明显过期。
        assert!(is_expired(now - 91 * day, now, max_age));
        // 正好到期算过期（>= 而不是 >）：第 90 天当天就该让位。
        assert!(is_expired(now - 90 * day, now, max_age));
        // 差一秒不算。
        assert!(!is_expired(
            now - 90 * day + Duration::from_secs(1),
            now,
            max_age
        ));
        assert!(!is_expired(now - day, now, max_age));
        // 刚刚建的。
        assert!(!is_expired(now, now, max_age));
        // 时间戳在未来（时钟被往回拨过、或缓存从别的机器拷来）：不可信，跳过不删。
        assert!(!is_expired(now + day, now, max_age));
        assert!(!is_expired(now + 400 * day, now, max_age));
    }

    /// 端到端：只删「能证明归属 **且** 已过期」的条目。
    ///
    /// 四类目录各一个，断言各自的命运——这条用例的主要牙齿在后三类：
    /// 归属不明的一律保留是既有安全性质，过期清理不许为了「清得干净」绕过它。
    #[test]
    fn purge_expired_deletes_only_owned_and_only_expired_entries() -> Result<()> {
        let root = super::stream::tests::root("purge-expired");
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);

        let old = fake_owned_cache(&root, "cache-old", 4096, now - 120 * day)?;
        let fresh = fake_owned_cache(&root, "cache-fresh", 2048, now - 3 * day)?;
        // 半成品也归我们管：名字以 .build- 开头且带 owner。它过期了同样该清掉，
        // 否则一次崩溃留下的垃圾会永远占着盘。
        let stale_build = fake_owned_cache(&root, ".build-stale", 1024, now - 200 * day)?;

        // 归属不明的三类，全都不许删。
        let foreign = root.join("someone-elses-folder");
        fs::create_dir_all(&foreign)?;
        fs::write(foreign.join("pixels.bin"), vec![0u8; 8192])?;
        set_dir_mtime(&foreign, now - 400 * day)?;

        // 名字合规但没有 owner 文件：证明不了归属。
        let no_owner = root.join("cache-no-owner");
        fs::create_dir_all(&no_owner)?;
        fs::write(no_owner.join("pixels.bin"), vec![0u8; 8192])?;
        set_dir_mtime(&no_owner, now - 400 * day)?;

        // 名字不合规（哪怕里面放着 owner）：不是我们的命名，一律不碰。
        let wrong_name = root.join("tiles-ancient");
        fs::create_dir_all(&wrong_name)?;
        fs::write(wrong_name.join("owner"), MAGIC)?;
        fs::write(wrong_name.join("pixels.bin"), vec![0u8; 8192])?;
        set_dir_mtime(&wrong_name, now - 400 * day)?;

        let report = purge_expired(&root, now, Some(90 * day))?;
        assert_eq!(
            report.removed_entries, 2,
            "应当只删掉过期的 cache-old 与 .build-stale"
        );
        assert_eq!(report.removed_bytes, 4096 + 1024 + (4096 + 1024) / 4);
        // 保留计数只统计**自有**缓存：归属不明的三个目录压根没进 managed_entries 的列表，
        // 把它们算成「我们看过并决定保留」是假的——我们从没声称拥有它们。
        // 它们的命运由下面的 exists() 断言钉住。
        assert_eq!(
            report.retained_entries, 1,
            "只有未过期的 cache-fresh 属于被保留的自有缓存"
        );
        assert_eq!(report.retained_bytes, 2048 + 512);

        assert!(!old.exists(), "过期的自有缓存没被删掉");
        assert!(!stale_build.exists(), "过期的自有半成品没被删掉");
        assert!(fresh.exists(), "没过期的缓存被误删了");
        assert!(
            foreign.exists(),
            "归属不明的目录被删了——这是安全性质，不许绕过"
        );
        assert!(no_owner.exists(), "没有 owner 的目录被删了");
        assert!(wrong_name.exists(), "命名不合规的目录被删了");

        // 「从不清理」档：一次也不该删，连目录都不必读。
        let untouched = purge_expired(&root, now, None)?;
        assert_eq!(untouched, PurgeReport::default());
        assert!(fresh.exists());

        // 再跑一次：已经清过的不再重复计入，剩下的都还没到期。
        let again = purge_expired(&root, now, Some(90 * day))?;
        assert_eq!(again.removed_entries, 0);
        assert_eq!(again.retained_entries, 1, "只剩 cache-fresh 一条自有缓存");

        // 占用读数与清理共用同一套归属判定：外来的三个目录不计入。
        let usage = usage(&root)?;
        assert_eq!(usage.entries, 1);
        assert_eq!(usage.bytes, 2048 + 512);

        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    /// 超限报错必须带上用户自己的四个数字（要多少、上限多少、缓存落在哪、那卷还剩多少）
    /// 与「去哪儿改」。原来那句只有「超过磁盘预算」加一句「须负责人批准」，
    /// 用户看不到任何一个自己的数字，第一反应就是程序坏了。
    #[test]
    fn over_budget_error_names_the_numbers_and_where_to_change_them() -> Result<()> {
        let root = super::stream::tests::root("over-budget-message");
        let image = root.join("source.png");
        super::stream::tests::generate(&image, 4096, 2048)?;
        let cache_root = root.join("tiles");
        fs::create_dir_all(&cache_root)?;

        // 上限压到 1 GiB，而 4096×2048 的 PBGRA8 层 0 就要 32 MiB 起、
        // 加上金字塔各层与索引远超 1 GiB？不——所以把上限直接压到 1 字节，
        // 保证一定超限，同时让「需要多少」这个数字是真实的而不是编的。
        let budget = CacheBudget {
            disk_bytes: 1,
            ..CacheBudget::default()
        };
        let free = 1234 * GIB;
        let error = build_with_space(&image, &cache_root, budget, || true, move |_| Ok(free))
            .err()
            .context("上限 1 字节时必须拒绝构建")?;
        let message = format!("{error:#}");

        // 1. 要多少：既给字节也给 GiB 量级。
        assert!(message.contains("这张图的缓存需要 "), "{message}");
        assert!(message.contains(" GiB）"), "{message}");
        // 2. 上限多少：1 字节 / 0 GiB。
        assert!(message.contains("超过当前上限 1 字节"), "{message}");
        // 3. 落在哪个盘 + 那卷还剩多少：注入的 available 是 1234 GiB。
        assert!(
            message.contains("缓存目录 ") && message.contains("1234.0 GiB"),
            "{message}"
        );
        // 4. 去哪儿改。
        assert!(message.contains("设置 → 大图缓存"), "{message}");
        assert!(message.contains("最高 10 GiB"), "{message}");
        // 5. 那句已经废除的审批话不许再出现。
        assert!(
            !message.contains("负责人批准"),
            "超限报错里还留着已废除的审批话：{message}"
        );
        // 6. 建议那一格必须给出盘符与介质说法；探不到时要如实说探不到，不编一个建议。
        assert!(
            message.contains("建议改到 ") || message.contains("本机没有探到装得下它的固定盘"),
            "{message}"
        );

        fs::remove_dir_all(root)?;
        Ok(())
    }

    /// 缓存根目录还不存在时，过期清理按「没东西可清」处理，不报错：
    /// 启动后空闲触发那条路径会在用户从没打开过大图时跑到这里。
    #[test]
    fn purge_expired_on_a_missing_root_is_a_no_op() -> Result<()> {
        let root = super::stream::tests::root("purge-expired-missing").join("not-created");
        let report = purge_expired(&root, SystemTime::now(), Some(Duration::from_secs(86_400)))?;
        assert_eq!(report, PurgeReport::default());
        assert!(!root.exists(), "过期清理不该顺手把根目录建出来");
        Ok(())
    }
}
