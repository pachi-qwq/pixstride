//! Render Thread 独占一张 Tile Texture2DArray 图集、Shader 与实例缓冲；文件读取全部交给独立 Worker。
//!
//! 重构前每块瓦片都要 `CreateTexture2D` + `CreateShaderResourceView`，绘制时每个 Piece 再各做
//! 三次设备上下文调用。现在一个 generation 只建一次图集（固定槽位、单个 SRV），上传是往空闲槽位
//! 写一次 `UpdateSubresource`，绘制整帧只有一次 `DrawInstanced`；上传再按帧限流，避免一次视口切换
//! 把几十毫秒的提交堆在同一帧里。

use crate::{
    app::{GpuProbeReply, RenderSnapshot, Shared},
    diagnostics::Metric,
    large::{
        cache::{DiskCache, Plan, Tile, TilePixels},
        overview::OverviewFrame,
        view::{self, Piece},
        worker::{Reply, Request, Worker},
    },
    renderer::d3d11::{create_point_sampler, create_sampler},
    view_transform::ViewTransform,
};
use anyhow::{Context, Result};
use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice,
};
use windows::Win32::Graphics::{
    Direct3D::{D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D11_SRV_DIMENSION_TEXTURE2DARRAY},
    Direct3D11::*,
    Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
};
use windows::core::Interface;

/// Tile 图集的显存预算；槽位数 = 预算 / 单槽字节数。
const GPU_BUDGET: u64 = 128 * 1024 * 1024;
/// 每帧最少写入图集的块数：单槽就可能超过字节软上限，至少要推进这么多，避免整帧零进展。
const UPLOAD_MIN_TILES_PER_FRAME: usize = 2;
/// 自适应上限：上一批上传越省时间，本帧允许的块数越多。
const UPLOAD_MAX_TILES_PER_FRAME: usize = 8;
/// 每帧写入图集的字节软上限，与块数上限同时生效；不足块数下限时按下限放行。
const UPLOAD_BYTES_PER_FRAME: u64 = 8 * 1024 * 1024;
/// 目标帧时长（60Hz）；剩余时间换算成本帧还能容纳几块上传。
const FRAME_TARGET: Duration = Duration::from_micros(16_667);
/// 没有历史样本时对单块上传耗时的保守估计。
const UPLOAD_TILE_ESTIMATE: Duration = Duration::from_micros(400);
/// 待传队列上界。视口需求最多 `view::MAX_VISIBLE` 块，队列永远容得下全部视口块，
/// 因此溢出只会丢弃预取项，不会让视口留下永久空洞。
const PENDING_MAX: usize = view::MAX_VISIBLE + 8;
/// 单次视口派发附带的最多预取块数。
const PREFETCH_MAX: usize = 2;
/// 预取可以占用的图集容量比例分母：四分之一留给投机，其余永远留给视口真实需求。
const PREFETCH_QUOTA_DIVISOR: usize = 4;
/// 方向信号有效期：超时没有平移输入就退回"只读视口"的旧行为。
const PAN_DIRECTION_TTL: Duration = Duration::from_millis(500);
/// 实例上界必须与 `shaders/test_pattern.hlsl` 的 `MAX_TILE_INSTANCES` 一致；改这里要同步改 shader。
const MAX_TILE_INSTANCES: usize = view::MAX_VISIBLE;
const _: () = assert!(MAX_TILE_INSTANCES == 24);

const TILE_VS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tile_inst_vs.cso"));
const TILE_PS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tile_ps.cso"));

/// 与 HLSL `TileInstance` 一致的常量缓冲元素：48 字节、16 字节对齐、数组步长 48。
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TileInstance {
    destination: [f32; 4],
    tile_uv: [f32; 4],
    slice: u32,
    /// 非零时 shader 对 uv 改用 `corner.yx`，即 90°/270° 需要的轴交换。
    /// 它占的是 cbuffer 里 `uint` 之后本来就不参与使用的对齐空位，所以步长仍是 48 字节；
    /// 与单图路径 `QuadConstants::swap_uv` 同义（见 `renderer::d3d11`）。
    swap_uv: u32,
    /// 补齐 16 字节，对应 cbuffer 里两个 `uint` 之后的隐式填充。
    _padding: [u32; 2],
}
const _: () = assert!(std::mem::size_of::<TileInstance>() == 48);

/// 一个图集槽位的占用状态。
#[derive(Clone, Copy, Default)]
struct Slot {
    tile: Option<usize>,
    /// 由方向预取写入；淘汰时先给视口需求让路。
    prefetched: bool,
}

/// 固定槽位表：槽位号 → 当前承载的瓦片。淘汰顺序与保护规则集中在这里，可脱离 GPU 单测。
struct Slots {
    entries: Vec<Slot>,
    /// 已占用槽位，front 为最久未用；预览槽永不入队。
    order: VecDeque<u32>,
    preview: Option<u32>,
}

impl Slots {
    fn new(count: usize) -> Self {
        Self {
            entries: vec![Slot::default(); count],
            order: VecDeque::new(),
            preview: None,
        }
    }
    fn capacity(&self) -> usize {
        self.entries.len()
    }
    fn used(&self) -> usize {
        self.entries.iter().filter(|s| s.tile.is_some()).count()
    }
    fn free(&self) -> usize {
        self.capacity() - self.used()
    }
    /// 反查瓦片占用的槽位。容量只有几十，线性扫描比再维护一张正查表更省事，也不会出现两份表漂移。
    fn find(&self, tile: usize) -> Option<u32> {
        self.entries
            .iter()
            .position(|s| s.tile == Some(tile))
            .map(|index| index as u32)
    }
    fn contains(&self, tile: usize) -> bool {
        self.find(tile).is_some()
    }
    fn is_preview(&self, slot: u32) -> bool {
        self.preview == Some(slot)
    }
    /// 绑定预览槽。预览是缺块时的兜底，不参与 LRU，也永不淘汰。
    fn attach_preview(&mut self, slot: u32, tile: usize) {
        self.entries[slot as usize] = Slot {
            tile: Some(tile),
            prefetched: false,
        };
        self.preview = Some(slot);
    }
    /// 已经占用的预取槽数量；用来给投机请求划定容量上限，不让它挤掉视口真实需求。
    fn prefetched_used(&self) -> usize {
        self.entries
            .iter()
            .filter(|s| s.tile.is_some() && s.prefetched)
            .count()
    }
    /// 为瓦片取一个槽位：空闲槽 → 预取槽 → 视口外用过的普通槽，同类都按 LRU 从最久未用开始。
    ///
    /// 预取槽永远优先让位，这样投机请求占的容量不会把视口真正用过的瓦片挤出图集；
    /// `prefetch_only` 为真时只接受空闲槽或别的预取槽。`view` 里的瓦片与预览槽受保护。
    fn allocate(&mut self, tile: usize, prefetch_only: bool, view: &HashSet<usize>) -> Option<u32> {
        if let Some(index) = self.entries.iter().position(|s| s.tile.is_none()) {
            self.entries[index] = Slot {
                tile: Some(tile),
                prefetched: prefetch_only,
            };
            self.order.push_back(index as u32);
            return Some(index as u32);
        }
        // 先按 LRU 找预取槽；找不到才考虑普通槽（预取请求不接受这种让步）。
        let mut fallback: Option<usize> = None;
        for (index, slot) in self.order.iter().copied().enumerate() {
            let entry = self.entries[slot as usize];
            let Some(held) = entry.tile else { continue };
            if held == tile || view.contains(&held) || self.is_preview(slot) {
                continue;
            }
            if entry.prefetched {
                fallback = Some(index);
                break;
            }
            if !prefetch_only && fallback.is_none() {
                fallback = Some(index);
            }
        }
        let index = fallback?;
        let slot = self.order.remove(index).expect("下标取自本次遍历");
        self.order.push_back(slot);
        self.entries[slot as usize] = Slot {
            tile: Some(tile),
            prefetched: prefetch_only,
        };
        Some(slot)
    }
}

/// 一个 generation 一张 Texture2DArray：固定槽位尺寸、单个 SRV、整帧只绑一次。
struct Atlas {
    texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    slots: Slots,
    /// 槽位边长，等于 `plan.edge + 2`；所有瓦片都写进槽位左上角。
    dim: u32,
    /// 单槽显存占用；预算与峰值都按整槽统计。
    slice_bytes: u64,
}

impl Atlas {
    /// 槽位数 = `GPU_BUDGET / slice_bytes`，再用索引里真实存在的瓦片数收敛上界。
    fn new(device: &ID3D11Device, plan: &Plan) -> Result<Self> {
        let dim = plan.edge.checked_add(2).context("Tile 边框尺寸溢出")?;
        let slice_bytes = u64::from(dim)
            .checked_mul(u64::from(dim))
            .and_then(|v| v.checked_mul(4))
            .context("Tile 槽位大小溢出")?;
        let budget_slots = (GPU_BUDGET / slice_bytes).max(1) as usize;
        // 槽位再多也不可能装下比索引里更多的瓦片；小图因此不会白占整段显存。
        let count = budget_slots.min(plan.tiles.len().max(1));
        let desc = D3D11_TEXTURE2D_DESC {
            Width: dim,
            Height: dim,
            MipLevels: 1,
            ArraySize: count as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: 宽高与层数由已校验的 plan 和 GPU_BUDGET 推出且都大于 0；不传初始数据指针，
        // 输出槽是当前栈帧上的有效空槽；返回的纹理只在 Render Thread 上使用。
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
            .context("创建 Tile 图集失败")?;
        let texture: ID3D11Texture2D = texture.context("未返回 Tile 图集")?;
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    FirstArraySlice: 0,
                    ArraySize: count as u32,
                },
            },
        };
        let mut srv = None;
        // SAFETY: 当前线程持有 texture；SRV 覆盖图集全部层，字段与纹理描述一致，输出槽有效。
        unsafe { device.CreateShaderResourceView(&texture, Some(&srv_desc), Some(&mut srv)) }
            .context("创建 Tile 图集 SRV 失败")?;
        Ok(Self {
            texture,
            srv: srv.context("未返回 Tile 图集 SRV")?,
            slots: Slots::new(count),
            dim,
            slice_bytes,
        })
    }
    /// 把带边框的瓦片像素写进指定槽位左上角；小层瓦片只占前 `(w+2)×(h+2)` 个纹素。
    fn upload(&self, context: &ID3D11DeviceContext, slot: u32, pixels: &TilePixels) -> Result<()> {
        anyhow::ensure!((slot as usize) < self.slots.capacity(), "Tile 槽位越界");
        anyhow::ensure!(
            pixels.width <= self.dim && pixels.height <= self.dim,
            "Tile 尺寸超出槽位"
        );
        let row_pitch = pixels.width.checked_mul(4).context("Tile 行跨度溢出")?;
        let width = usize::try_from(pixels.width).context("Tile 宽度越界")?;
        let needed = width
            .checked_mul(usize::try_from(pixels.height).context("Tile 高度越界")?)
            .and_then(|n| n.checked_mul(4))
            .context("Tile 像素长度溢出")?;
        anyhow::ensure!(pixels.bytes.len() >= needed, "Tile 像素长度不足，拒绝上传");
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: pixels.width,
            bottom: pixels.height,
            back: 1,
        };
        // SAFETY: 目标纹理由本模块以 DEFAULT + SHADER_RESOURCE 创建，只作为 SRV 绑定，从未绑定到
        // 输出合并阶段；层号来自 Slots::allocate，必定小于 ArraySize；上面已确认 pixels.bytes 至少
        // width*height*4 字节，row_pitch = 4×(tile.width+2) 是 4 的倍数并与 box 宽度一致；box 只覆盖
        // 单层（back=1），故 srcDepthPitch 传 0；调用发生在 Render Thread 独占的 Immediate Context
        // 上，UpdateSubresource 返回前已把数据复制进驱动暂存内存，调用方可以立刻释放像素。
        unsafe {
            context.UpdateSubresource(
                &self.texture,
                slot,
                Some(&region),
                pixels.bytes.as_ptr().cast(),
                row_pitch,
                0,
            )
        };
        Ok(())
    }
    /// 上传并记一次 `TileUpload`，返回提交耗时。
    fn upload_recorded(
        &self,
        context: &ID3D11DeviceContext,
        slot: u32,
        pixels: &TilePixels,
        shared: &Shared,
    ) -> Result<Duration> {
        let at = Instant::now();
        self.upload(context, slot, pixels)?;
        let cost = at.elapsed();
        shared.record(Metric::TileUpload, cost);
        Ok(cost)
    }
}

/// 受分帧限流的待传队列。是否属于视口需求由调用方传入的集合决定，便于脱离 GPU 单测。
struct Queue {
    items: VecDeque<Arc<TilePixels>>,
}

impl Queue {
    fn new() -> Self {
        Self {
            items: VecDeque::new(),
        }
    }
    fn len(&self) -> usize {
        self.items.len()
    }
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    fn contains(&self, tile: usize) -> bool {
        self.items.iter().any(|p| p.id == tile)
    }
    /// 视口已经切换：还没写进图集的预取项立即作废（像素仍在 Worker 的 CPU 缓存里，真需要时再读一次），
    /// 视口需求则原样保留。投机请求永远不能挤占或延后真实需求的上传时机。
    fn drop_stale(&mut self, view: &HashSet<usize>) {
        self.items.retain(|p| view.contains(&p.id));
    }
    fn remove(&mut self, index: usize) -> Arc<TilePixels> {
        self.items
            .remove(index)
            .expect("next_* 返回的下标一定落在队列内")
    }
    /// 队首的视口需求；同类内部保持到达顺序（先到先服务）。
    fn next_viewport(&self, view: &HashSet<usize>) -> Option<usize> {
        self.items.iter().position(|p| view.contains(&p.id))
    }
    /// 队首的投机预取项。
    fn next_speculative(&self, view: &HashSet<usize>) -> Option<usize> {
        self.items.iter().position(|p| !view.contains(&p.id))
    }
    /// 入队一块已读到的像素。队列有界：溢出时丢最旧的预取项；已经在图集里的瓦片直接忽略。
    fn push(&mut self, pixels: Arc<TilePixels>, view: &HashSet<usize>, in_atlas: bool) -> bool {
        if in_atlas || self.contains(pixels.id) {
            return false;
        }
        if self.items.len() >= PENDING_MAX {
            match self.items.iter().position(|p| !view.contains(&p.id)) {
                Some(index) => {
                    self.items.remove(index);
                }
                // 队列里全是视口需求，没有可丢的预取；此时新来的预取直接拒收。
                None if !view.contains(&pixels.id) => return false,
                None => {}
            }
        }
        self.items.push_back(pixels);
        true
    }
}

/// 分帧限流的自适应状态：单块成本估计与上一批总耗时。
#[derive(Clone, Copy)]
struct Throttle {
    estimate: Duration,
    last_batch: Duration,
}

impl Throttle {
    fn new() -> Self {
        Self {
            estimate: UPLOAD_TILE_ESTIMATE,
            last_batch: Duration::ZERO,
        }
    }
    /// 本帧允许的块数：目标帧时长减去上一批耗时，再按单块成本换算，夹在 [2, 8]。
    fn limit(&self) -> usize {
        let spare = FRAME_TARGET.saturating_sub(self.last_batch);
        let per_tile = self.estimate.max(Duration::from_micros(1));
        let fit = (spare.as_micros() / per_tile.as_micros()) as usize;
        fit.clamp(UPLOAD_MIN_TILES_PER_FRAME, UPLOAD_MAX_TILES_PER_FRAME)
    }
    /// 每帧至少推进 `UPLOAD_MIN_TILES_PER_FRAME` 块，之后才受 8 MiB 软上限约束。
    fn byte_cap(slice_bytes: u64) -> u64 {
        UPLOAD_BYTES_PER_FRAME.max(slice_bytes.saturating_mul(UPLOAD_MIN_TILES_PER_FRAME as u64))
    }
    fn observe(&mut self, batch: Duration, tiles: usize, total: Duration) {
        self.last_batch = batch;
        if tiles > 0 {
            self.estimate = self.estimate.mul_f32(0.75) + (total / tiles as u32).mul_f32(0.25);
        }
    }
}

/// 同一 Snapshot 的阶段汇总；总和不是关键路径长度，因为 Worker 与 Render Thread 可重叠。
#[derive(Default)]
struct ViewTrace {
    missing: usize,
    cpu_hits: usize,
    uploads: usize,
    file_read: Duration,
    crc: Duration,
    allocation: Duration,
    upload: Duration,
    reply_max: Duration,
    queue_max: Duration,
    backpressure: Duration,
    dispatch: Duration,
    /// 方向预取带来的读盘与上传单列，避免污染视口本身的开销数字。
    prefetch_reads: usize,
    prefetch_uploads: usize,
}

struct Scene {
    generation: u64,
    cache: Arc<DiskCache>,
    preview: usize,
    atlas: Atlas,
    pieces: Vec<Piece>,
    sequence: Option<u64>,
    view_started: Instant,
    view_reported: bool,
    first: Option<Instant>,
    upload_error_reported: bool,
    trace: ViewTrace,
    pending: Queue,
    throttle: Throttle,
    /// 本 generation 内已经发起过预取的瓦片。预取是投机请求，同一个 id 只读一次；否则暖视口轮次
    /// 会重复读盘，违反"GPU 复用不应再次读取 Tile"的既有验收。
    prefetched: HashSet<usize>,
    /// 本 generation 内出现过视口需求的瓦片；用于给预取划定容量上限。
    viewport_seen: HashSet<usize>,
    /// 本次派发里算作预取的瓦片，用来把预取开销与视口开销分开统计。
    dispatched_prefetch: HashSet<usize>,
    /// 最近一次平移及其时刻，用来推断预取方向；不新增任何输入路径。
    pan: (f64, f64),
    pan_at: Instant,
    direction: (i32, i32),
}

impl Scene {
    fn resident(&self, tile: usize) -> bool {
        self.atlas.slots.contains(tile)
    }
    /// 当前视口的瓦片集合，供槽位淘汰和上传优先级判断。
    fn view_ids(&self) -> HashSet<usize> {
        self.pieces.iter().map(|p| p.id).collect()
    }
    /// 已占用槽位按整槽折算的显存；与旧的逐瓦片统计相比口径更大，但上界仍是 GPU_BUDGET。
    fn bytes(&self) -> u64 {
        self.atlas.slots.used() as u64 * self.atlas.slice_bytes
    }
    fn enqueue(&mut self, pixels: Arc<TilePixels>) {
        let view = self.view_ids();
        let in_atlas = self.atlas.slots.contains(pixels.id);
        self.pending.push(pixels, &view, in_atlas);
    }
    /// 平移方向取自相邻两次快照的 pan，但**先换算回瓦片网格轴**再取符号（见 `grid_direction`）。
    fn update_direction(&mut self, snapshot: &RenderSnapshot) {
        if snapshot.pan != self.pan {
            self.direction = grid_direction(self.pan, snapshot);
            self.pan_at = Instant::now();
        }
        self.pan = snapshot.pan;
    }
    /// 只在有配额、有空闲槽且有新鲜方向信号时预取；否则原样保持"只读视口"。
    fn pick_prefetch(&self) -> Vec<usize> {
        if self.direction == (0, 0) || self.pan_at.elapsed() >= PAN_DIRECTION_TTL {
            return Vec::new();
        }
        // 硬约束：本代见过的视口块 + 已发起的投机块必须始终装得下图集。这样预取永远不会把
        // 视口用过的瓦片挤出去，冷轮次读到的块在暖轮次仍然命中；容量吃紧时预取自动收敛为零。
        let committed = self
            .viewport_seen
            .len()
            .saturating_add(self.prefetched.len());
        let slack = self.atlas.slots.capacity().saturating_sub(committed);
        let quota = (self.atlas.slots.capacity() / PREFETCH_QUOTA_DIVISOR)
            .saturating_sub(self.atlas.slots.prefetched_used());
        let room = self
            .atlas
            .slots
            .free()
            .min(slack)
            .min(quota)
            .min(PREFETCH_MAX);
        if room == 0 {
            return Vec::new();
        }
        view::prefetch(&self.cache.plan, &self.pieces, self.direction, room)
            .into_iter()
            .filter(|id| {
                !self.prefetched.contains(id) && !self.resident(*id) && !self.pending.contains(*id)
            })
            .collect()
    }
    /// 分帧限流上传。块数上限由上一批的实际耗时自适应（2–8）：
    /// 视口需求只受块数约束，投机预取还额外受约 8 MiB/帧 的字节上限约束——带宽优先给真实需求。
    fn flush(&mut self, context: &ID3D11DeviceContext, shared: &Shared) -> Result<usize> {
        if self.pending.is_empty() {
            return Ok(0);
        }
        let limit = self.throttle.limit();
        let slice_bytes = self.atlas.slice_bytes;
        let byte_cap = Throttle::byte_cap(slice_bytes);
        let view = self.view_ids();
        let started = Instant::now();
        let mut uploaded = 0usize;
        let mut prefetch_bytes = 0u64;
        let mut cost_sum = Duration::ZERO;
        while uploaded < limit {
            let Some(index) = self.pending.next_viewport(&view) else {
                break;
            };
            let pixels = self.pending.remove(index);
            if let Some(cost) = self.write_slot(context, shared, &view, &pixels, false)? {
                uploaded += 1;
                cost_sum += cost;
                self.trace.uploads += 1;
                self.trace.upload += cost;
            }
        }
        while uploaded < limit {
            if prefetch_bytes + slice_bytes > byte_cap {
                break;
            }
            let Some(index) = self.pending.next_speculative(&view) else {
                break;
            };
            let pixels = self.pending.remove(index);
            if let Some(cost) = self.write_slot(context, shared, &view, &pixels, true)? {
                uploaded += 1;
                prefetch_bytes += slice_bytes;
                cost_sum += cost;
                self.trace.prefetch_uploads += 1;
            }
        }
        self.throttle.observe(started.elapsed(), uploaded, cost_sum);
        Ok(uploaded)
    }
    /// 写入一个槽位；`speculative` 表示这是预取块。抢不到槽位时返回 `None` 并丢弃该块像素。
    fn write_slot(
        &mut self,
        context: &ID3D11DeviceContext,
        shared: &Shared,
        view: &HashSet<usize>,
        pixels: &Arc<TilePixels>,
        speculative: bool,
    ) -> Result<Option<Duration>> {
        let Some(slot) = self.atlas.slots.allocate(pixels.id, speculative, view) else {
            // 预取抢不到槽位就静默放弃；视口块抢不到才上报一次预算不足，并继续用预览补洞。
            if !speculative && !self.upload_error_reported {
                self.upload_error_reported = true;
                shared.publish_gpu_probe_reply(GpuProbeReply::LargeError {
                    generation: self.generation,
                    message: "Tile GPU 预算不足，保留低分辨率预览".into(),
                    // GPU 图集预算与磁盘上限是两件事，没有可交给对话框的数字。
                    over_budget: None,
                });
            }
            return Ok(None);
        };
        Ok(Some(
            self.atlas.upload_recorded(context, slot, pixels, shared)?,
        ))
    }
}

/// 构建期粗览预览的 GPU 槽：单层 Texture2DArray（与图集同格式），走 VSTileArray/PSTile 现有
/// 通道绘制，不新建 PSO；Ready、换图、失败或代际过期时随 Scene 之外单独回收。
struct BuildPreview {
    generation: u64,
    texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    /// 源图像素尺寸，用于把"已扫描行区间"映射回图像空间。
    source: (u32, u32),
    /// 概览采样因子 f：一行概览对应 f 条源行。
    factor: u32,
    /// 概览列数与总行数。
    columns: u32,
    total_rows: u32,
    /// 已上传并显示的行数；只会单调递增到 total_rows。
    rows: u32,
}

/// 延迟到首次大图才创建，不给普通图片启动路径增加线程或 GPU 对象。
pub(super) struct Tiles {
    worker: Worker,
    // 请求入队到正式场景就绪之间可能还没有任何可画的预览。
    building: Option<u64>,
    scene: Option<Scene>,
    /// 构建中的粗览预览；Scene 一旦接管立即置空，正式瓦片路径行为与今天完全一致。
    build_preview: Option<BuildPreview>,
    /// 自上次取走后粗览是否新增过行；渲染循环据此重绘，但不计入选择接受（见 pump 内注释）。
    preview_grown: bool,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    instances: ID3D11Buffer,
    /// 与 Renderer 一样是两张：默认双线性，N 键切到最近邻时才用第二张。
    sampler: ID3D11SamplerState,
    point_sampler: ID3D11SamplerState,
    peak: u64,
    adapter: Option<IDXGIAdapter3>,
    video_peak: Option<u64>,
    video_budget: Option<u64>,
}

impl Tiles {
    pub(super) fn new(device: &ID3D11Device, shared: &Arc<Shared>) -> Result<Self> {
        let mut vertex_shader = None;
        // SAFETY: 构建期编译的静态 DXBC 在调用期间有效；输出槽是栈上的空槽；返回 COM 由 Render Thread 持有。
        unsafe { device.CreateVertexShader(TILE_VS, None, Some(&mut vertex_shader)) }
            .context("创建 Tile 实例化 Vertex Shader 失败")?;
        let mut pixel_shader = None;
        // SAFETY: 构建期编译的静态 DXBC 在调用期间有效；输出槽是栈上的空槽；返回 COM 由 Render Thread 持有。
        unsafe { device.CreatePixelShader(TILE_PS, None, Some(&mut pixel_shader)) }
            .context("创建 Tile 图集 Pixel Shader 失败")?;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: (MAX_TILE_INSTANCES * std::mem::size_of::<TileInstance>()) as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let mut instances = None;
        // SAFETY: 1152 字节是 16 的倍数并与 shader 数组尺寸一致；不传初始数据指针；输出槽有效。
        unsafe { device.CreateBuffer(&desc, None, Some(&mut instances)) }
            .context("创建 Tile 实例缓冲失败")?;
        let adapter = device
            .cast::<IDXGIDevice>()
            .ok()
            .and_then(|d| {
                // SAFETY: Device 是当前线程持有的有效 COM 接口；返回 Adapter 引用独立计数。
                unsafe { d.GetAdapter() }.ok()
            })
            .and_then(|a| a.cast::<IDXGIAdapter3>().ok());
        Ok(Self {
            worker: Worker::start(shared)?,
            building: None,
            scene: None,
            build_preview: None,
            preview_grown: false,
            vertex_shader: vertex_shader.context("缺少 Tile 实例化 Vertex Shader")?,
            pixel_shader: pixel_shader.context("缺少 Tile 图集 Pixel Shader")?,
            instances: instances.context("缺少 Tile 实例缓冲")?,
            sampler: create_sampler(device)?,
            point_sampler: create_point_sampler(device)?,
            peak: 0,
            adapter,
            video_peak: None,
            video_budget: None,
        })
    }
    pub(super) fn request(&mut self, request: Request) -> Result<()> {
        let generation = request.generation;
        self.worker.build(request)?;
        self.building = Some(generation);
        Ok(())
    }

    /// 重建时还要恢复未出预览的构建，绘制时仍只看 active。
    pub(super) fn needs_restore(&self, generation: u64) -> bool {
        self.building == Some(generation)
            || self
                .scene
                .as_ref()
                .is_some_and(|s| s.generation == generation)
    }
    /// 换图/新选择到来：瓦片场景与构建期粗览一起回收，共享信箱同步清空，不留孤儿槽。
    pub(super) fn clear(&mut self, shared: &Shared) {
        self.building = None;
        self.scene = None;
        self.build_preview = None;
        self.preview_grown = false;
        shared.clear_overview();
    }
    /// 有场景或有构建期粗览都算占用绘制通道：回退 quad（poster/测试图案）让位给大图路径。
    pub(super) fn active(&self) -> bool {
        self.scene.is_some() || self.build_preview.is_some()
    }
    /// 队列里还有多少瓦片在等后续帧；渲染线程据此把帧就绪当作唤醒源，限流之后不会停滞。
    pub(super) fn pending_uploads(&self) -> usize {
        self.scene.as_ref().map_or(0, |s| s.pending.len())
    }
    /// 取走"构建期粗览新增过行"标志：渲染循环据此请求一次重绘，不触发选择接受语义。
    pub(super) fn take_preview_grown(&mut self) -> bool {
        std::mem::take(&mut self.preview_grown)
    }

    #[cfg(test)]
    pub(super) fn complete(&self) -> bool {
        self.scene
            .as_ref()
            .is_some_and(|s| !s.pieces.is_empty() && s.pieces.iter().all(|p| s.resident(p.id)))
    }

    /// 探针专用：正式瓦片场景是否已经接管。构建期粗览与建完之后都算 `active()`，
    /// 渐进预览取证必须能把"还在构建"与"已经 Ready"分开，否则毫秒数没有意义。
    #[cfg(test)]
    pub(super) fn scene_ready(&self) -> bool {
        self.scene.is_some()
    }

    pub(super) fn pump(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        shared: &Shared,
        snapshot: &RenderSnapshot,
    ) -> Result<Option<u64>> {
        let mut snapshot = snapshot.clone();
        let mut changed = None;
        for reply in self.worker.drain() {
            match reply {
                Reply::Ready {
                    generation,
                    cache,
                    preview,
                    started,
                } if shared.is_image_generation_current(generation) => {
                    self.building = None;
                    // generation 切换直接重建整阵；旧阵随 Scene 一起释放；构建期粗览由瓦片路径无缝接管。
                    self.build_preview = None;
                    self.preview_grown = false;
                    shared.clear_overview();
                    let mut atlas = match Atlas::new(device, &cache.plan) {
                        Ok(atlas) => atlas,
                        Err(error) => {
                            report_upload_error(device, shared, generation, error)?;
                            continue;
                        }
                    };
                    // 预览固定占 0 号槽；失败沿用"保留粗预览"的降级路径。
                    if let Err(error) = atlas.upload_recorded(context, 0, &preview, shared) {
                        report_upload_error(device, shared, generation, error)?;
                        continue;
                    }
                    atlas.slots.attach_preview(0, preview.id);
                    // 瓦片金字塔永远是**解码序**的原生像素，所以这里交出去的是原生尺寸配上
                    // 索引里的原生方向；静态路径（`renderer::d3d11`）相反，交出去的是已烘焙的
                    // 显示尺寸配恒等。两侧复合出来的画面必须相同，见 `app::Viewed` 的注释。
                    // 冷建期第一帧粗览在交接处（`Shared::take_pending` → `reconcile_preview_view`）
                    // 就按同一份 (原生尺寸, 原生方向) 登记过像素源，Ready 这次登记因此不复位用户
                    // 在构建期缩放与旋转过的那一档。
                    let size = (cache.plan.size.width, cache.plan.size.height);
                    let base = cache.plan.size.orientation();
                    let Some(view) = shared.activate_view(generation, size, base) else {
                        continue;
                    };
                    snapshot = view;
                    self.scene = Some(Scene {
                        generation,
                        cache,
                        preview: preview.id,
                        atlas,
                        pieces: Vec::new(),
                        sequence: None,
                        view_started: snapshot.requested_at,
                        view_reported: false,
                        first: Some(started),
                        upload_error_reported: false,
                        trace: ViewTrace::default(),
                        pending: Queue::new(),
                        throttle: Throttle::new(),
                        prefetched: HashSet::new(),
                        viewport_seen: HashSet::new(),
                        dispatched_prefetch: HashSet::new(),
                        pan: snapshot.pan,
                        pan_at: snapshot.requested_at,
                        direction: (0, 0),
                    });
                    shared.claim_image_generation(generation);
                    shared.publish_large_progress(
                        generation,
                        crate::large::progress::Stage::Ready,
                        started.elapsed(),
                    );
                    changed = Some(generation);
                }
                Reply::Tile {
                    generation,
                    pixels,
                    sequence,
                    ready_at,
                    read,
                    cpu_hit,
                    queue,
                    backpressure,
                } if shared.is_image_generation_current(generation) => {
                    shared.record(Metric::TileReplyToRender, ready_at.elapsed());
                    if let Some(scene) = self.scene.as_mut().filter(|s| s.generation == generation)
                    {
                        // 旧视口分块仍可进入同一图片的缓存；当前视口只统计其自身所需数据。
                        if scene.sequence == Some(sequence) {
                            if scene.dispatched_prefetch.contains(&pixels.id) {
                                scene.trace.prefetch_reads += 1;
                            } else {
                                scene.trace.cpu_hits += usize::from(cpu_hit);
                                scene.trace.file_read += read.file_read;
                                scene.trace.crc += read.crc;
                                scene.trace.allocation += read.allocation;
                                scene.trace.reply_max =
                                    scene.trace.reply_max.max(ready_at.elapsed());
                                scene.trace.queue_max = scene.trace.queue_max.max(queue);
                                scene.trace.backpressure += backpressure;
                            }
                        }
                        // 预取只为"还没补齐的视口"服务：本视口已经完整显示后，迟到的投机像素直接丢弃，
                        // 既不占用下一帧的上传额度，也不会把投机上传漏进下一次视口的复用统计里。
                        // 像素仍留在 Worker 的 CPU 缓存内，真正需要时会以视口需求重新发起。
                        let speculative = !scene.pieces.iter().any(|p| p.id == pixels.id)
                            && (scene.view_reported
                                || !scene.dispatched_prefetch.contains(&pixels.id));
                        if !speculative {
                            scene.enqueue(pixels);
                            changed = Some(generation);
                        }
                    }
                }
                Reply::PreviewGrow { generation, rows }
                    if shared.is_image_generation_current(generation) && self.scene.is_none() =>
                {
                    // 粗览增量：像素走 Shared 单槽，这里只做增量上传并请求重绘。帧以自身行数为准；
                    // Builder 先写信箱再发信号，因此信号里的 rows 只会 ≤ 帧行数，用于一致性断言。
                    // 构建中的预览帧绝不走 `changed` 激活通道：那条通道意味着"选择已被接受"，会提前
                    // 推进 presented_generation 并改变既有门禁语义；这里只置重绘标志。
                    // 视图归属不在这个分支里补：`Shared::take_pending` 已经在本轮交接时按这帧的原生
                    // 几何登记过像素源（`reconcile_preview_view`），本批次拿到的快照就是它要画的那份。
                    if let Some(frame) = shared.read_overview(generation) {
                        debug_assert!(frame.rows >= rows, "粗览信号晚于信箱帧，违反发布顺序");
                        match self.grow_build_preview(device, context, generation, &frame) {
                            Ok(updated) => self.preview_grown |= updated,
                            // 预览 GPU 失败只放弃粗览，不影响构建；瓦片路径与错误处理保持原样。
                            Err(error) => {
                                eprintln!(
                                    "大图粗览预览上传失败（rows={rows}），回退到构建完成再显示：{error:#}"
                                );
                                self.build_preview = None;
                            }
                        }
                    }
                }
                Reply::Error {
                    generation,
                    message,
                    over_budget,
                } if shared.is_image_generation_current(generation) => {
                    self.building = None;
                    // 构建失败且尚未 Ready：回收粗览槽，避免继续显示停在半程的预览。
                    if self.scene.is_none() {
                        self.build_preview = None;
                        self.preview_grown = false;
                        shared.clear_overview();
                    }
                    // 结构化事实在这里**原样转发**，渲染线程既不解读也不改它：
                    // 超限的处置是 UI 线程的事（要不要弹对话框、把上限提到多少），
                    // 而 `Arc` 让这一跳不复制里面的路径与数字。
                    shared.publish_gpu_probe_reply(GpuProbeReply::LargeError {
                        generation,
                        message,
                        over_budget,
                    });
                }
                _ => {}
            }
        }
        // 换图/取消不一定伴随上面的答复：每个批次都按当前代际回收过期的构建期预览。
        if self
            .build_preview
            .as_ref()
            .is_some_and(|p| !shared.is_image_generation_current(p.generation))
        {
            self.build_preview = None;
            self.preview_grown = false;
            shared.clear_overview();
        }
        if let Some(scene) = self.scene.as_mut()
            && scene.bytes() > self.peak
        {
            self.peak = scene.bytes();
            if let Some(adapter) = &self.adapter {
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                // SAFETY: Adapter3 和输出结构在调用期间有效；查询当前进程本地显存，不改变资源预算。
                if unsafe {
                    adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                }
                .is_ok()
                {
                    self.video_peak = Some(self.video_peak.unwrap_or(0).max(info.CurrentUsage));
                    self.video_budget = Some(info.Budget);
                }
            }
        }
        if let Some(scene) = self.scene.as_mut()
            && scene.sequence != Some(snapshot.sequence)
            && shared.is_image_generation_current(scene.generation)
        {
            scene.pieces = view::pieces(&scene.cache.plan, &snapshot, scene.preview);
            scene.update_direction(&snapshot);
            scene.sequence = Some(snapshot.sequence);
            scene.view_started = snapshot.requested_at;
            scene.view_reported = false;
            // 视口已经换人：还没上传的预取像素作废，只保留新视口真正需要的排队块。
            let stale_view = scene.view_ids();
            scene.pending.drop_stale(&stale_view);
            let ids: Vec<_> = scene
                .pieces
                .iter()
                .filter(|p| !scene.resident(p.id))
                .map(|p| p.id)
                .collect();
            let missing = ids.len();
            scene
                .viewport_seen
                .extend(scene.pieces.iter().map(|piece| piece.id));
            let prefetch = scene.pick_prefetch();
            scene.dispatched_prefetch = prefetch.iter().copied().collect();
            scene.prefetched.extend(prefetch.iter().copied());
            let mut ids = ids;
            ids.extend(prefetch);
            scene.trace = ViewTrace {
                missing,
                dispatch: snapshot.requested_at.elapsed(),
                ..Default::default()
            };
            self.worker.view(
                scene.generation,
                snapshot.sequence,
                Arc::clone(&scene.cache),
                ids,
            );
            shared.record(Metric::TileViewDispatch, snapshot.requested_at.elapsed());
        }
        // 限流上传放在视口更新之后，这样"是否视口需求"按最新一帧判断。
        if let Some(scene) = self.scene.as_mut()
            && scene.flush(context, shared)? > 0
        {
            changed = Some(scene.generation);
        }
        Ok(changed)
    }
    /// 接收一帧粗览快照：必要时重建单层数组纹理，然后只上传新增行。返回是否值得重绘。
    fn grow_build_preview(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        generation: u64,
        frame: &OverviewFrame,
    ) -> Result<bool> {
        anyhow::ensure!(frame.width > 0 && frame.height > 0, "概览尺寸非法");
        anyhow::ensure!(
            frame.bytes.len() >= frame.rows as usize * frame.width as usize * 4,
            "概览帧行数与字节长度不符"
        );
        let stale = self.build_preview.as_ref().is_some_and(|p| {
            p.generation != generation || p.columns != frame.width || p.total_rows != frame.height
        });
        if self.build_preview.is_none() || stale {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: frame.width,
                Height: frame.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let mut texture = None;
            // SAFETY: 宽高来自已校验的概览帧且都大于 0；不传初始数据指针，输出槽是当前栈帧的有效
            // Option；返回的纹理只由 Render Thread 使用。
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
                .context("创建粗览预览纹理失败")?;
            let texture: ID3D11Texture2D = texture.context("未返回粗览预览纹理")?;
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                        FirstArraySlice: 0,
                        ArraySize: 1,
                    },
                },
            };
            let mut srv = None;
            // SAFETY: texture 由本线程刚创建且仍持有；SRV 描述与纹理描述逐字段一致，输出槽有效。
            unsafe { device.CreateShaderResourceView(&texture, Some(&srv_desc), Some(&mut srv)) }
                .context("创建粗览预览 SRV 失败")?;
            self.build_preview = Some(BuildPreview {
                generation,
                texture,
                srv: srv.context("未返回粗览预览 SRV")?,
                source: (frame.source.width, frame.source.height),
                factor: frame.factor,
                columns: frame.width,
                total_rows: frame.height,
                rows: 0,
            });
        }
        let Some(preview) = self.build_preview.as_mut() else {
            return Ok(false);
        };
        preview.rows = preview.rows.min(frame.rows);
        if frame.rows <= preview.rows {
            // 行号没有推进（重复或过期信号）：不重传、不重绘。
            return Ok(false);
        }
        let stride = frame.width as usize * 4;
        let region = D3D11_BOX {
            left: 0,
            top: preview.rows,
            front: 0,
            right: frame.width,
            bottom: frame.rows,
            back: 1,
        };
        // SAFETY: 目标纹理由本方法以 DEFAULT + SHADER_RESOURCE 创建且从不绑定输出合并；层号恒为 0
        // 小于 ArraySize；源指针取自 frame.bytes[preview.rows*stride..]，上面已断言长度覆盖
        // frame.rows*stride；row_pitch = width*4 与 box 宽度一致；调用在 Render Thread 独占的
        // Immediate Context 上，UpdateSubresource 返回前数据已复制进驱动暂存。
        unsafe {
            context.UpdateSubresource(
                &preview.texture,
                0,
                Some(&region),
                frame.bytes[preview.rows as usize * stride..]
                    .as_ptr()
                    .cast(),
                frame.width * 4,
                0,
            )
        };
        preview.rows = frame.rows;
        Ok(true)
    }
    /// 按快照的取样模式取采样器：默认（false）就是历史那张双线性，最近邻只在 N 之后被绑定。
    fn sampler_for(&self, nearest: bool) -> &ID3D11SamplerState {
        if nearest {
            &self.point_sampler
        } else {
            &self.sampler
        }
    }
    pub(super) fn draw(&self, context: &ID3D11DeviceContext, snapshot: &RenderSnapshot) {
        let Some(scene) = &self.scene else {
            // 构建中：若已有粗览则画一个随扫描生长的 quad；否则维持今天的回退显示。
            if self.build_preview.is_some() {
                self.draw_build_preview(context, snapshot);
            }
            return;
        };
        if scene.pieces.is_empty() {
            return;
        }
        debug_assert!(
            scene.pieces.len() <= MAX_TILE_INSTANCES,
            "视口 Piece 数量必须落在实例上界内"
        );
        let plan = &scene.cache.plan;
        let dim = scene.atlas.dim as f32;
        let preview = &plan.tiles[scene.preview];
        // 预览瓦片只占槽位左上角，UV 要按它自己的 (w+2)×(h+2) 折算到整槽坐标。
        let preview_scale = [
            (preview.width + 2) as f32 / dim,
            (preview.height + 2) as f32 / dim,
        ];
        let preview_slot = scene.atlas.slots.preview;
        // 方向对所有实例相同：destination 已经是"方向之后"的矩形，剩下要交的只是 uv 的两根轴。
        let swap_uv = u32::from(snapshot.orientation.swaps_axes());
        let mut instances = [TileInstance::default(); MAX_TILE_INSTANCES];
        let mut count = 0usize;
        for piece in &scene.pieces {
            if count == MAX_TILE_INSTANCES {
                break;
            }
            let (slice, uv) = if let Some(slot) = scene.atlas.slots.find(piece.id) {
                (slot, tile_uv(&plan.tiles[piece.id], dim))
            } else if let Some(slot) = preview_slot {
                (
                    slot,
                    [
                        piece.preview_uv[0] * preview_scale[0],
                        piece.preview_uv[1] * preview_scale[1],
                        piece.preview_uv[2] * preview_scale[0],
                        piece.preview_uv[3] * preview_scale[1],
                    ],
                )
            } else {
                continue;
            };
            instances[count] = TileInstance {
                destination: piece.rect,
                tile_uv: uv,
                slice,
                swap_uv,
                _padding: [0; 2],
            };
            count += 1;
        }
        if count == 0 {
            return;
        }
        let viewport = D3D11_VIEWPORT {
            Width: snapshot.width as f32,
            Height: snapshot.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
            ..Default::default()
        };
        // SAFETY: 所有 COM 接口都由当前 Render Thread 持有；Viewport 与绑定切片是调用期间的局部值；
        // instances 恰为 MAX_TILE_INSTANCES 个 48 字节元素，与按同一尺寸创建的常量缓冲一致，
        // UpdateSubresource 在返回前完成复制；实例数已夹在上界内，shader 只会读到已写入的元素。
        unsafe {
            context.RSSetViewports(Some(&[viewport]));
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex_shader, None);
            context.PSSetShader(&self.pixel_shader, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.instances.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(scene.atlas.srv.clone())]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler_for(snapshot.nearest).clone())]));
            context.UpdateSubresource(&self.instances, 0, None, instances.as_ptr().cast(), 0, 0);
            // 每块逻辑区域只提交一个实例：缺块改用预览槽自己的 UV，不在透明像素后重复混合另一幅图片。
            context.DrawInstanced(6, count as u32, 0, 0);
        }
    }
    /// 构建期把已扫描的概览行画成一个自顶向下生长的 quad；复用 Tile 实例化 shader，
    /// 不新建 PSO。视口外的部分由光栅化裁剪，背景保持原有 Clear。
    fn draw_build_preview(&self, context: &ID3D11DeviceContext, snapshot: &RenderSnapshot) {
        let Some(preview) = &self.build_preview else {
            return;
        };
        let Some(instance) = preview_instance(
            preview.source,
            preview.factor,
            preview.rows,
            preview.total_rows,
            snapshot,
        ) else {
            return;
        };
        let mut instances = [TileInstance::default(); MAX_TILE_INSTANCES];
        instances[0] = instance;
        let viewport = D3D11_VIEWPORT {
            Width: snapshot.width as f32,
            Height: snapshot.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
            ..Default::default()
        };
        // SAFETY: COM 接口均由当前 Render Thread 持有；instances 与常量缓冲尺寸一致，
        // shader 只会读取 instance 0（DrawInstanced 提交 1 个实例）；绑定切片在调用期间有效。
        unsafe {
            context.RSSetViewports(Some(&[viewport]));
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex_shader, None);
            context.PSSetShader(&self.pixel_shader, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.instances.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(preview.srv.clone())]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler_for(snapshot.nearest).clone())]));
            context.UpdateSubresource(&self.instances, 0, None, instances.as_ptr().cast(), 0, 0);
            context.DrawInstanced(6, 1, 0, 0);
        }
    }
    /// 渲染循环在帧就绪唤醒时继续把排队瓦片写进图集；返回本帧实际上传的块数。
    pub(super) fn flush_pending(
        &mut self,
        context: &ID3D11DeviceContext,
        shared: &Shared,
    ) -> Result<usize> {
        match self.scene.as_mut() {
            Some(scene) => scene.flush(context, shared),
            None => Ok(0),
        }
    }
    pub(super) fn presented(&mut self, shared: &Shared) {
        if let Some(s) = self.scene.as_mut() {
            if let Some(at) = s.first.take() {
                shared.record(Metric::LargePreview, at.elapsed());
            }
            if !s.view_reported && s.pieces.iter().all(|p| s.resident(p.id)) {
                let elapsed = s.view_started.elapsed();
                shared.record(Metric::TileViewport, elapsed);
                if elapsed >= Duration::from_millis(100) {
                    shared.record_tile_view(format!(
                        concat!(
                            "generation={} sequence={:?} total={} visible={} missing={} cpu_hits={} ",
                            "uploads={} dispatch={} file_read_sum={} crc_sum={} alloc_sum={} ",
                            "upload_sum={} reply_max={} queue_max={} backpressure_sum={} ",
                            "prefetch_reads={} prefetch_uploads={} pending={} slots={}/{} slot_bytes={}"
                        ),
                        s.generation, s.sequence, elapsed.as_micros(), s.pieces.len(),
                        s.trace.missing, s.trace.cpu_hits, s.trace.uploads,
                        s.trace.dispatch.as_micros(), s.trace.file_read.as_micros(),
                        s.trace.crc.as_micros(), s.trace.allocation.as_micros(),
                        s.trace.upload.as_micros(), s.trace.reply_max.as_micros(),
                        s.trace.queue_max.as_micros(), s.trace.backpressure.as_micros(),
                        s.trace.prefetch_reads, s.trace.prefetch_uploads, s.pending.len(),
                        s.atlas.slots.used(), s.atlas.slots.capacity(), s.atlas.slice_bytes,
                    ));
                }
                // 本视口已经完整显示：还没写进图集的投机块就此作废（像素仍在 Worker 的 CPU 缓存里，
                // 真需要时按视口需求重新发起）。预取只服务"还没补齐的那几帧"，绝不把投机上传
                // 拖到下一次视口之后，否则限流省下的帧预算会以复用统计回退的形式还回去。
                let completed_view = s.view_ids();
                s.pending.drop_stale(&completed_view);
                s.view_reported = true;
            }
        }
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        println!(
            "Tile GPU cache peak={} bytes; budget={} bytes; CPU resident budget=67108864 bytes plus bounded staging",
            self.peak, GPU_BUDGET
        );
        println!(
            "DXGI process-local video usage sampled_peak={:?} budget={:?} bytes; includes ordinary textures, swap chain and driver allocations; not Tile-only",
            self.video_peak, self.video_budget
        );
    }
}

fn sign(value: f64) -> i32 {
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

/// 上一次 pan 与本次快照 → 瓦片网格的预取方向（`view::prefetch` 的 `direction` 参数）。
///
/// `pan` 永远是客户区（显示空间）的物理像素，而网格的两个轴是**原图 x/y**：恒等方向下两者重合，
/// 镜像与 180° 只差符号，一旦换轴（EXIF 5..8 或用户按 R）屏幕横向拖动对应的网格轴就是 y。
/// 直接拿屏幕增量当网格方向就会预取错的那一轴——拖动越快缺块越多，症状是"转 90° 看长图时横着拖，
/// 读回来的始终是已经看得见的那一排"。映射只用增量，因此不需要图像尺寸（带符号置换的逆即转置）。
/// 取负号的原因与恒等方向下的历史写法一致：pan 变大意味着图像右移、视野看向更小的原图坐标。
///
/// **方向是从快照里读的，不是参数**：签名原本是 `grid_direction(orientation, from, to)`，
/// 变异检验时发现把调用点写成 `grid_direction(ViewOrientation::IDENTITY, ..)` 后
/// 229 条用例一字不红——纯函数被单测钉住了，调用点却没有。改成吃整个快照之后，
/// "传错方向"这个自由度在类型上就不存在了，比再加一条断言更可靠。
fn grid_direction(from: (f64, f64), snapshot: &RenderSnapshot) -> (i32, i32) {
    let (dx, dy) = snapshot
        .orientation
        .view_delta_to_source((snapshot.pan.0 - from.0, snapshot.pan.1 - from.1));
    (-sign(dx), -sign(dy))
}

/// 瓦片在其槽位内的 UV 裁剪框：保留四边一个采样边框，与旧的单纹理公式逐位一致，
/// 只是把归一化分母从瓦片自身尺寸换成整槽尺寸。
fn tile_uv(tile: &Tile, dim: f32) -> [f32; 4] {
    [
        1.0 / dim,
        1.0 / dim,
        (tile.width + 1) as f32 / dim,
        (tile.height + 1) as f32 / dim,
    ]
}

/// 构建期粗览的单实例几何：destination 覆盖图像空间中"已扫描源行区间"
/// `[0, 0, width, min(rows*f, height)]`（顶部向下生长），tile_uv 取已上传行的比例。
/// rows=0、概览为空或视图变换非法（零窗口/NaN）时返回 None，本帧不画预览。
fn preview_instance(
    source: (u32, u32),
    factor: u32,
    rows: u32,
    total_rows: u32,
    snapshot: &RenderSnapshot,
) -> Option<TileInstance> {
    if rows == 0 || total_rows == 0 || factor == 0 || source.0 == 0 || source.1 == 0 {
        return None;
    }
    let view = ViewTransform::oriented(
        source,
        (snapshot.width, snapshot.height),
        snapshot.view_mode,
        snapshot.zoom,
        snapshot.pan,
        snapshot.orientation,
    )?;
    let scanned = u64::from(rows)
        .checked_mul(u64::from(factor))?
        .min(u64::from(source.1)) as f64;
    Some(TileInstance {
        destination: view.ndc_rect([0.0, 0.0, f64::from(source.0), scanned]),
        tile_uv: [0.0, 0.0, 1.0, rows as f32 / total_rows as f32],
        slice: 0,
        // 生长中的粗览同样要跟着方向交换 uv，否则构建期间转 90° 会画出一个轴向混合的预览。
        swap_uv: u32::from(snapshot.orientation.swaps_axes()),
        _padding: [0; 2],
    })
}

/// 正常设备的分配失败保留粗预览；设备确实移除时沿用 Renderer 的错误退出流程。
fn report_upload_error(
    device: &ID3D11Device,
    shared: &Shared,
    generation: u64,
    error: anyhow::Error,
) -> Result<()> {
    // SAFETY: 当前 Render Thread 仍持有 Device；查询移除状态不接收裸缓冲，也不改变资源。
    unsafe { device.GetDeviceRemovedReason() }
        .with_context(|| format!("Tile 上传失败且设备已移除：{error:#}"))?;
    shared.publish_gpu_probe_reply(GpuProbeReply::LargeError {
        generation,
        message: format!("Tile 上传失败，保留已显示内容：{error:#}"),
        // 上传失败发生在缓存已经建成之后，抬磁盘上限解决不了它。
        over_budget: None,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // 生产代码不再直接写方向类型（`grid_direction` 吃整个快照），所以这个导入放在测试这边。
    use crate::view_transform::ViewOrientation;

    fn pixels(id: usize) -> Arc<TilePixels> {
        Arc::new(TilePixels {
            id,
            width: 4,
            height: 4,
            bytes: vec![0; 64],
        })
    }

    fn set(tiles: &[usize]) -> HashSet<usize> {
        tiles.iter().copied().collect()
    }

    /// 实例上界必须与 HLSL 里的数组长度同源，否则多余实例会读到未初始化数据。
    #[test]
    fn instance_bound_matches_shader_declaration() {
        assert_eq!(MAX_TILE_INSTANCES, view::MAX_VISIBLE);
        // 数组步长必须是 16 的倍数，否则 cbuffer 里第 2 个元素会整体错位。
        assert_eq!(std::mem::size_of::<TileInstance>(), 48);
        assert_eq!(
            (MAX_TILE_INSTANCES * std::mem::size_of::<TileInstance>()) % 16,
            0
        );
        let source = include_str!("../../shaders/test_pattern.hlsl");
        let declared = source
            .split("#define MAX_TILE_INSTANCES")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|head| head.parse::<usize>().ok());
        assert_eq!(declared, Some(MAX_TILE_INSTANCES));
        assert!(source.contains("Texture2DArray tile_atlas : register(t0);"));
        assert!(source.contains("cbuffer TileInstances : register(b0)"));
        assert!(source.contains("nointerpolation uint slice : TEXCOORD1"));
        // 90°/270° 靠交换 uv 轴画出来，两条路径各有一个开关，两边都必须还在：
        // swap_uv 只有落在 slice 之后那段本来就不用的对齐空位里，元素步长才仍是 48；
        // 把它挪到某个 float4 前面就会变 64，上面的 size_of 断言随之红。
        assert!(source.contains("uint swap_uv;"));
        assert!(source.contains("tile.swap_uv != 0 ? corner.yx : corner"));
        assert!(source.contains("uint4 flags;"));
        assert!(source.contains("flags.x != 0 ? corner.yx : corner"));
    }

    /// 小层瓦片的裁剪框必须留在自己的 (w+2)×(h+2) 区域内；满尺寸瓦片结果须与旧公式逐位相同。
    #[test]
    fn tile_uv_keeps_one_texel_gutter_inside_the_slot() {
        let base = Tile {
            level: 0,
            x: 0,
            y: 0,
            width: 1024,
            height: 1024,
            length: 0,
            runs: Vec::new(),
            crc: 0,
        };
        assert_eq!(
            tile_uv(&base, 1026.0),
            [1.0 / 1026.0, 1.0 / 1026.0, 1025.0 / 1026.0, 1025.0 / 1026.0]
        );
        let narrow = Tile {
            width: 1,
            height: 17,
            ..base
        };
        let uv = tile_uv(&narrow, 1026.0);
        assert_eq!(
            uv,
            [1.0 / 1026.0, 1.0 / 1026.0, 2.0 / 1026.0, 18.0 / 1026.0]
        );
        assert!(uv[2] <= (narrow.width + 2) as f32 / 1026.0);
        assert!(uv[3] <= (narrow.height + 2) as f32 / 1026.0);
    }

    #[test]
    fn slots_reuse_evicted_tile_and_protect_preview_and_view() {
        let mut slots = Slots::new(3);
        slots.attach_preview(0, 100);
        let view = set(&[1, 2]);
        // 0 号槽是预览，新瓦片从 1 号槽开始铺开。
        assert_eq!(slots.allocate(1, false, &view), Some(1));
        assert_eq!(slots.allocate(2, false, &view), Some(2));
        assert_eq!(slots.free(), 0);
        // 视口内的 1、2 与预览 100 都受保护，第三块视口需求拿不到槽位。
        assert_eq!(slots.allocate(3, false, &view), None);
        // 视口收缩后，最久未用的 1 号槽被复用给新瓦片，反查表随之下移。
        let view = set(&[2, 3]);
        assert_eq!(slots.allocate(3, false, &view), Some(1));
        assert_eq!(slots.find(1), None);
        assert_eq!(slots.find(3), Some(1));
        assert_eq!(slots.find(2), Some(2));
        assert!(slots.is_preview(0));
        assert_eq!(slots.used(), 3);
    }

    #[test]
    fn prefetch_only_reuses_prefetch_slots() {
        let mut slots = Slots::new(2);
        slots.attach_preview(0, 100);
        let view = set(&[1]);
        assert_eq!(slots.allocate(1, false, &view), Some(1));
        // 满了：预取不得挤掉视口用过的 1 号槽。
        assert_eq!(slots.allocate(7, true, &view), None);
        assert_eq!(slots.find(1), Some(1));
        // 1 号槽换成预取来源后，预取之间可以互相复用。
        slots.entries[1] = Slot {
            tile: Some(8),
            prefetched: true,
        };
        assert_eq!(slots.allocate(9, true, &view), Some(1));
        assert_eq!(slots.find(8), None);
        assert_eq!(slots.find(9), Some(1));
    }

    /// 视口需求淘汰时先牺牲预取槽，即使更早的普通槽已经不在视口里；
    /// 这条保证冷轮次里预取占的容量不会把视口用过的瓦片挤出去，暖轮次因此不必重新读盘。
    #[test]
    fn viewport_demand_evicts_prefetch_slot_before_older_viewport_slot() {
        let mut slots = Slots::new(3);
        slots.attach_preview(0, 100);
        assert_eq!(slots.allocate(1, false, &set(&[1])), Some(1));
        assert_eq!(slots.allocate(9, true, &set(&[1])), Some(2));
        // 视口换到 2：1 号槽（更早、普通）不再是视口需求，但 2 号预取槽必须先让位。
        assert_eq!(slots.allocate(2, false, &set(&[2])), Some(2));
        assert_eq!(slots.find(1), Some(1));
        assert_eq!(slots.find(9), None);
        assert_eq!(slots.find(2), Some(2));
        // 没有预取槽可牺牲时才回落到最久的普通槽；被复用的槽不再计入预取占用。
        assert_eq!(slots.allocate(3, false, &set(&[3])), Some(1));
        assert_eq!(slots.find(1), None);
        assert_eq!(slots.find(3), Some(1));
        assert_eq!(slots.prefetched_used(), 0);
        assert_eq!(slots.used(), 3);
    }

    #[test]
    fn queue_serves_viewport_first_and_drops_oldest_prefetch() {
        let view = set(&[1]);
        let mut queue = Queue::new();
        for id in 2..=2 + PENDING_MAX {
            queue.push(pixels(id), &view, false);
        }
        // 溢出时丢的是最旧的预取项，长度始终有界。
        assert_eq!(queue.len(), PENDING_MAX);
        assert!(!queue.contains(2));
        // 视口块不受容量限制（上界远小于队列上界），并且不会与已入队项重复。
        assert!(queue.push(pixels(1), &view, false));
        assert!(queue.contains(1));
        assert!(!queue.push(pixels(1), &view, false));
        // 已经在图集里的瓦片不再入队。
        assert!(!queue.push(pixels(7), &view, true));
        // 取件顺序：先给视口需求，即使它到达得更晚。
        assert_eq!(queue.next_viewport(&view), Some(queue.len() - 1));
        assert_eq!(queue.next_speculative(&view), Some(0));
        let drained = queue.remove(queue.len() - 1);
        assert_eq!(drained.id, 1);
        // 视口换人后，剩下的投机块全部作废，视口需求保留。
        queue.push(pixels(1), &view, false);
        queue.drop_stale(&set(&[1]));
        assert_eq!(queue.len(), 1);
        assert!(queue.contains(1));
        assert_eq!(queue.next_speculative(&set(&[1])), None);
    }

    #[test]
    fn queue_rejects_new_prefetch_when_every_slot_holds_viewport_tile() {
        let ids: Vec<usize> = (0..PENDING_MAX).collect();
        let view = set(&ids);
        let mut queue = Queue::new();
        for id in &ids {
            assert!(queue.push(pixels(*id), &view, false));
        }
        // 全是视口需求，没有可丢的预取项：新预取被拒收，视口项不会被挤掉。
        assert!(!queue.push(pixels(999), &view, false));
        assert_eq!(queue.len(), PENDING_MAX);
    }

    /// 带方向与 pan 的快照：`grid_direction` 的两个输入都从这一个对象来，
    /// 所以测试喂的和生产喂的是同一种东西。
    fn panned_snapshot(
        orientation: crate::app::ViewOrientation,
        pan: (f64, f64),
    ) -> RenderSnapshot {
        let mut snap = snapshot(crate::app::ViewMode::Fit, 8, 8);
        snap.orientation = orientation;
        snap.pan = pan;
        snap
    }

    fn snapshot(mode: crate::app::ViewMode, width: u32, height: u32) -> RenderSnapshot {
        RenderSnapshot {
            sequence: 0,
            width,
            height,
            requested_at: Instant::now(),
            request_origin: crate::app::RequestOrigin::Paint,
            view_mode: mode,
            zoom: 1.0,
            pan: (0.0, 0.0),
            orientation: crate::app::ViewOrientation::IDENTITY,
            nearest: false,
            checker_cell_px: crate::checker::CHECKER_CELL_SCREEN_PX,
            companion_image: None,
            spread_enabled: false,
            spread_rtl: false,
            spread_gap_px: 0.0,
        }
    }

    /// 生长 quad 的几何：destination 覆盖"已扫描源行区间"的图像空间矩形并映射到 NDC，
    /// uv 按已上传行比例裁剪；扫描完全部行时恰好等于整幅图像矩形。
    #[test]
    fn preview_instance_grows_from_top_and_maps_scanned_rows() {
        // 400x200 图、1000x800 客户区、Fit：scale=2.5，图像顶边 NDC y=0.625，底边 -0.625。
        let view = snapshot(crate::app::ViewMode::Fit, 1000, 800);
        let source = (400u32, 200u32);
        // f=2：每行概览覆盖 2 源行；50/100 行 → 已扫描 0..100 源行 = 上半幅。
        let half = preview_instance(source, 2, 50, 100, &view).expect("上半幅应有实例");
        assert_eq!(half.destination, [-1.0, 0.625, 1.0, 0.0]);
        assert_eq!(half.tile_uv, [0.0, 0.0, 1.0, 0.5]);
        assert_eq!(half.slice, 0);
        // 全部行：矩形与 uv 都覆盖整图，Ready 前后无缝。
        let full = preview_instance(source, 2, 100, 100, &view).expect("整幅应有实例");
        assert_eq!(full.destination, [-1.0, 0.625, 1.0, -0.625]);
        assert_eq!(full.tile_uv[3], 1.0);
        // rows*factor 超过图像高度时夹到底边：199 行图取满 100/100 概览行仍是整幅。
        // 期望值用同一变换的整幅矩形计算，避免在测试里重复手写浮点公式。
        let clamped = preview_instance((400, 199), 2, 100, 100, &view).expect("越界行应被夹取");
        let full_199 = ViewTransform::new(
            (400, 199),
            (1000, 800),
            crate::app::ViewMode::Fit,
            1.0,
            (0.0, 0.0),
        )
        .expect("变换应有效")
        .ndc_rect([0.0, 0.0, 400.0, 199.0]);
        assert_eq!(clamped.destination, full_199);
        assert_eq!(clamped.tile_uv, [0.0, 0.0, 1.0, 1.0]);
    }

    /// 非法输入一律不出实例：零行、空概览、零窗口与 NaN 视图都被拒绝。
    #[test]
    fn preview_instance_rejects_empty_and_invalid_geometry() {
        let view = snapshot(crate::app::ViewMode::Fit, 1000, 800);
        assert!(preview_instance((400, 200), 2, 0, 200, &view).is_none());
        assert!(preview_instance((400, 200), 0, 1, 200, &view).is_none());
        assert!(preview_instance((400, 200), 2, 1, 0, &view).is_none());
        let zero = snapshot(crate::app::ViewMode::Fit, 0, 0);
        assert!(preview_instance((400, 200), 2, 10, 200, &zero).is_none());
        let mut nan = snapshot(crate::app::ViewMode::Fit, 800, 600);
        nan.zoom = f64::NAN;
        assert!(preview_instance((400, 200), 2, 10, 200, &nan).is_none());
    }

    #[test]
    fn throttle_clamps_tiles_per_frame_and_bytes_per_frame() {
        let mut throttle = Throttle::new();
        // 上一批不花时间时按上限放行。
        assert_eq!(throttle.limit(), UPLOAD_MAX_TILES_PER_FRAME);
        // 上一批吃掉整个目标帧时退到下限，绝不归零。
        throttle.last_batch = FRAME_TARGET + Duration::from_millis(4);
        assert_eq!(throttle.limit(), UPLOAD_MIN_TILES_PER_FRAME);
        // 单块 2ms、上一批 8ms 时，剩余 8.667ms 还能放 4 块。
        throttle.last_batch = Duration::from_millis(8);
        throttle.estimate = Duration::from_millis(2);
        assert_eq!(throttle.limit(), 4);
        // 1024 边缘的整槽约 4.01 MiB：字节上限必须至少容纳块数下限。
        let slice = 1026u64 * 1026 * 4;
        assert!(Throttle::byte_cap(slice) >= slice * UPLOAD_MIN_TILES_PER_FRAME as u64);
        assert_eq!(Throttle::byte_cap(1 << 20), UPLOAD_BYTES_PER_FRAME);
        // 观测把成本估计按 3:1 平滑向真实均值收敛（2ms 的 0.75 + 1ms 均值的 0.25），并记录上一批耗时。
        throttle.observe(Duration::from_millis(1), 2, Duration::from_millis(2));
        assert_eq!(throttle.last_batch, Duration::from_millis(1));
        assert_eq!(throttle.estimate, Duration::from_micros(1750));
    }

    /// 预取方向必须落在**瓦片网格轴**上：恒等下与屏幕轴重合，镜像只差符号，换轴档整条增量搬到 y。
    ///
    /// 三档具名对照就是本次修复的判据。旧写法把 `(-sign(Δpan.x), -sign(Δpan.y))` 直接当网格方向，
    /// 在 EXIF 5..8（或用户按 R）下会把预取派到错的那一轴：屏幕横向拖动对应的是网格 y。
    #[test]
    fn grid_direction_maps_screen_pan_onto_the_tile_axes() {
        // 方向与 pan 都从同一个快照读，所以这里传进去的就是生产上会传进去的那个对象；
        // 唯一另给的是上一次的 pan（`from`），它来自 Scene 自己。
        let identity = ViewOrientation::IDENTITY;
        let mirrored = ViewOrientation::from_exif(2).unwrap();
        let quarter = ViewOrientation::from_exif(6).unwrap();
        // 向右拖 120 客户区像素：视野看向更小的原图坐标 → 网格 x 的 -1 方向。
        assert_eq!(
            grid_direction((0.0, 0.0), &panned_snapshot(identity, (120.0, 0.0))),
            (-1, 0)
        );
        // 镜像后屏幕左边是原图右边 → 同一拖动改成 +1。
        assert_eq!(
            grid_direction((0.0, 0.0), &panned_snapshot(mirrored, (120.0, 0.0))),
            (1, 0)
        );
        // 换轴后屏幕横向增量落在网格 **y** 轴上，x 分量必须归零。
        assert_eq!(
            grid_direction((0.0, 0.0), &panned_snapshot(quarter, (120.0, 0.0))),
            (0, 1)
        );
        // 反向拖动逐分量取反。
        assert_eq!(
            grid_direction((0.0, 0.0), &panned_snapshot(quarter, (-120.0, 0.0))),
            (0, -1)
        );
        assert_eq!(
            grid_direction((0.0, 0.0), &panned_snapshot(identity, (0.0, -90.0))),
            (0, 1)
        );
        // 斜向：两个分量都保留，换轴档把屏幕 (x,y) 送到网格 (y,x) 并带上各自符号。
        assert_eq!(
            grid_direction((0.0, 0.0), &panned_snapshot(identity, (120.0, 90.0))),
            (-1, -1)
        );
        assert_eq!(
            grid_direction((0.0, 0.0), &panned_snapshot(quarter, (120.0, 90.0))),
            (-1, 1)
        );
        // 没有增量就没有方向信号：`pick_prefetch` 据此退回"只读视口"。
        // 这条同时钉住 `from` 真的参与了减法——若实现忽略 from 直接把 pan 当增量，这里就红。
        assert_eq!(
            grid_direction((7.0, -3.0), &panned_snapshot(quarter, (7.0, -3.0))),
            (0, 0)
        );
        // 同一方向下 from 不同必须给出不同的符号（防止把 pan 当成增量直接用）。
        assert_eq!(
            grid_direction((200.0, 0.0), &panned_snapshot(identity, (120.0, 0.0))),
            (1, 0)
        );

        // 八个元素各自成一对单位增量，结果必须仍是 -1/0/1 且不为 (0,0)。
        for code in 1..=8u16 {
            let orientation = ViewOrientation::from_exif(code).unwrap();
            for delta in [(120.0, 0.0), (0.0, 90.0), (120.0, 90.0), (-5.0, 11.0)] {
                let direction = grid_direction((0.0, 0.0), &panned_snapshot(orientation, delta));
                assert!(
                    direction.0.abs() <= 1 && direction.1.abs() <= 1,
                    "EXIF {code} 的 {delta:?} 给出了越界方向 {direction:?}"
                );
                assert_ne!(direction, (0, 0), "EXIF {code} 的 {delta:?} 丢掉了方向信号");
                // 换轴档（5..8）里，纯屏幕横向增量绝不能落在网格 x 上。
                let horizontal =
                    grid_direction((0.0, 0.0), &panned_snapshot(orientation, (120.0, 0.0)));
                assert_eq!(
                    horizontal.0 != 0,
                    !orientation.swaps_axes(),
                    "EXIF {code} 的横向预取轴没有跟着方向换"
                );
            }
        }
    }

    /// 构建期粗览在**每一个** EXIF 方向下的带序语义：已扫描的原生行带必须出现在显示画面的
    /// 对应那一条带上，且 `destination` 与 `tile_uv` 必须描述同一块画面（否则转 90° 后预览会
    /// 画成轴向混合的糊图）。
    ///
    /// 判据完全独立写出：期望表按 EXIF 定义式手写（同 `image::orientation_tests::expected`），
    /// shader 的插值式在测试里重算一遍（`position = lerp(dest.xy, dest.zw, corner)`，
    /// `uv = lerp(uv.xy, uv.zw, swap ? corner.yx : corner)`），再和"把 uv 还原成原图坐标、
    /// 按定义式送进显示空间、按 NativePixels 换算成 NDC"的结果对撞。f=1 时这条恒等是精确的。
    #[test]
    fn build_preview_band_lands_on_the_displayed_strip_for_every_orientation() {
        let source = (1000u32, 750u32);
        let rows = 300u32;
        let total = 750u32;
        let scanned = f64::from(rows);
        for code in 1..=8u16 {
            let orientation = ViewOrientation::from_exif(code).unwrap();
            let (display_width, display_height) = if (5..=8).contains(&code) {
                (source.1, source.0)
            } else {
                source
            };
            let view = snapshot(
                crate::app::ViewMode::NativePixels,
                display_width,
                display_height,
            );
            let view = RenderSnapshot {
                orientation,
                ..view
            };
            let instance = preview_instance(source, 1, rows, total, &view).expect("粗览实例应有效");
            // 轴交换开关与定义式同档：5..8 才换。
            assert_eq!(
                instance.swap_uv,
                u32::from((5..=8).contains(&code)),
                "EXIF {code} 的粗览没有按定义式置交换轴的那一档"
            );
            // 已扫描带在显示空间里的位置：把原生矩形 [0,w]×[0,scanned] 的四个角按定义式送出去。
            // 这里是**连续**形式（`w - x` 而不是像素索引的 `w-1-x`）：矩形边不是像素中心。
            let map = |x: f64, y: f64| -> (f64, f64) {
                let w = f64::from(source.0);
                let h = f64::from(source.1);
                match code {
                    2 => (w - x, y),
                    3 => (w - x, h - y),
                    4 => (x, h - y),
                    5 => (y, x),
                    6 => (h - y, x),
                    7 => (h - y, w - x),
                    8 => (y, w - x),
                    _ => (x, y),
                }
            };
            let corners = [
                map(0.0, 0.0),
                map(f64::from(source.0), 0.0),
                map(0.0, scanned),
                map(f64::from(source.0), scanned),
            ];
            let left = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
            let right = corners
                .iter()
                .map(|p| p.0)
                .fold(f64::NEG_INFINITY, f64::max);
            let top = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
            let bottom = corners
                .iter()
                .map(|p| p.1)
                .fold(f64::NEG_INFINITY, f64::max);
            // NativePixels + 客户区恰为显示尺寸 ⇒ scale=1、offset=(0,0)，显示像素即客户区像素。
            let ndc = |x: f64, y: f64| {
                (
                    2.0 * x / f64::from(display_width) - 1.0,
                    1.0 - 2.0 * y / f64::from(display_height),
                )
            };
            let (a, b) = (ndc(left, top), ndc(right, bottom));
            let [dl, dt, dr, db] = {
                let d = instance.destination;
                [
                    f64::from(d[0]),
                    f64::from(d[1]),
                    f64::from(d[2]),
                    f64::from(d[3]),
                ]
            };
            let box_left = dl.min(dr);
            let box_right = dl.max(dr);
            let box_top = dt.max(db);
            let box_bottom = dt.min(db);
            for (name, actual, expect) in [
                ("left", box_left, a.0),
                ("right", box_right, b.0),
                ("top", box_top, a.1),
                ("bottom", box_bottom, b.1),
            ] {
                assert!(
                    (actual - expect).abs() < 1e-3,
                    "EXIF {code} 的粗览带 {name} 边：实读 {actual}，按定义式应为 {expect}"
                );
            }
            // 粗览带只覆盖已扫描的那一条：另一根轴必须铺满，带所在的那根轴占 scanned/原生高。
            let swapping = (5..=8).contains(&code);
            let expect_width = if swapping {
                2.0 * scanned / f64::from(display_width)
            } else {
                2.0
            };
            let expect_height = if swapping {
                2.0
            } else {
                2.0 * scanned / f64::from(display_height)
            };
            assert!(
                ((box_right - box_left) - expect_width).abs() < 1e-3
                    && ((box_top - box_bottom) - expect_height).abs() < 1e-3,
                "EXIF {code} 的粗览带尺寸不符：NDC {}x{}，应为 {expect_width}x{expect_height}",
                box_right - box_left,
                box_top - box_bottom
            );
            // destination 与 tile_uv 必须指同一块画面：按 shader 的式子重算四个角。
            let uv = {
                let u = instance.tile_uv;
                [
                    f64::from(u[0]),
                    f64::from(u[1]),
                    f64::from(u[2]),
                    f64::from(u[3]),
                ]
            };
            for (cx, cy) in [(0.0f64, 0.0f64), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                let swapped = if instance.swap_uv != 0 {
                    (cy, cx)
                } else {
                    (cx, cy)
                };
                let px = dl + (dr - dl) * cx;
                let py = dt + (db - dt) * cy;
                let u = uv[0] + (uv[2] - uv[0]) * swapped.0;
                let v = uv[1] + (uv[3] - uv[1]) * swapped.1;
                // uv 落在概览纹理上；f=1 时纹理就是原图，故原图坐标 = (u*w, v*h)。
                let (nx, ny) = (u * f64::from(source.0), v * f64::from(source.1));
                let (vx, vy) = map(nx, ny);
                let want = ndc(vx, vy);
                assert!(
                    (px - want.0).abs() < 2e-3 && (py - want.1).abs() < 2e-3,
                    "EXIF {code} 的 corner ({cx},{cy})：画面落在 ({px},{py})，该处像素应在 ({},{})",
                    want.0,
                    want.1
                );
            }
        }
    }
}
