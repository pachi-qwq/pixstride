//! 大图首次构建期间的渐进粗览：把「用户到底看不看得见」变成一条可重跑、可判读的探针。
//!
//! 它不复述 `large::overview` 的单元测试（那边证明采集与发布），也不看 `preview_publishes`
//! 计数器（那只能证明 Builder 发过），而是走正式绘制路径把画面画进回读缓冲，逐帧量三件事：
//! 粗览第一次到达屏幕的时刻、缓存建完的时刻、以及这两点之间屏幕上到底是什么。
//!
//! 只在 C4 已批准的真实大图上跑：需要 `PIXSTRIDE_APPROVED_LARGE_CACHE=1`、
//! `PIXSTRIDE_STRESS_IMAGE=<仓库外的大图>`、`PIXSTRIDE_TILE_CACHE=<仓库外的空目录>`，
//! 大图超过默认 2 GiB 缓存预算时还要 `PIXSTRIDE_TILE_CACHE_GIB`。缓存目录必须为空，
//! 否则这次跑的是热缓存——热缓存没有构建期，压根测不到渐进。
//!
//! 打印的判读字段（`PREVIEW-EVIDENCE` 行）与断言：
//!
//! * `growth=<ms>:rows<n>:<带高>px:<几何对上>`：每次粗览发布到达回读画面的时刻与带高；
//!   断言至少两次发布，且除首行外每次带边都与 `ViewTransform` 算出的位置差 ≤ 2 像素。
//! * `first_readable_ms`：带高第一次 ≥ 24 屏幕像素的时刻，即"用户看得见画面"的时刻。
//!   断言它早于 `ready_ms` 至少 5%（否则渐进对没人有用）。
//! * `unreadable_until_ms` / `scheduled`：定时采样里带高还不够可辨认的最后时刻，用来量
//!   "这段时间画面上是什么"——只有棋盘与进度卡，没有图像。
//! * `ready_ms` / `first_full_view_ms`：瓦片场景接管的时刻，与 Builder 自报的
//!   `Tile cache: ... build_or_open_us=` 对照。
//! * `pan_follows` / `zoom_during_build_applied` / `zoom_follows`：构建期画面跟不跟手势。
//!   三条都是硬断言，字段名与语义不变：平移必须跟手；缩放也必须落地（`snapshot.zoom` 真的变）
//!   并且让粗览带按新的视图几何重画。缩放曾经被 `Shared::zoom_at` 的 `view_image` 门槛整条
//!   丢弃，本探针当时只把它如实记成 `zoom_during_build_applied=false`（PR #30）；现在粗览就是
//!   构建期已上图的像素源，"缩放没生效"直接让探针红，而不是只打印一行读数。

use super::*;
use crate::large::worker::Request;
use windows::Win32::Graphics::Direct3D11::*;

/// 与客户区尺寸一起写进判读字段：粗览带的屏幕高度只有在固定窗口下才是可比量。
const CLIENT: (u32, u32) = (1000, 700);
/// 「一眼可辨认」下界（屏幕像素）。48k 图的第一次发布只有 1 条概览行 ≈ 1.3 像素，肉眼看不见，
/// 所以可辨认首帧必须单独量，不能拿首次发布冒充。
const READABLE_BAND_PX: usize = 24;
/// 几何对照容差：双线性取样与光栅化边界让带边落在 ±1 像素内，2 像素是留出的余量。
const GEOMETRY_TOLERANCE_PX: f64 = 2.0;
/// 允许带内出现的中断行数：图里本来就有近灰的细行，判据不能被一行打断就宣布没有画面。
const BAND_GAP_ROWS: usize = 6;

/// 客户区像素矩形（左上原点，端点 inclusive 的浮点近似），用于把回读量到的带边和视图变换
/// 算出的带边对上。
#[derive(Clone, Copy, Debug)]
struct Rect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

/// 回读一帧，找出「从图像矩形顶边起连续有内容的行」——也就是粗览带，以及它在横向上的范围。
///
/// 背景判据取"中性灰且偏暗"：棋盘两档（0x26 / 0x2e）、构建期那张进度卡（30,31,34）和它们的
/// 抗锯齿混色全部落进来；图像内容（含近白与彩色）不会。带从顶边往下走、而不是取"任何有内容
/// 的行"，是为了不让进度卡冒充图像——进度条本身就是彩色的。
fn content_box(pixels: &[u8], width: u32, height: u32, top: usize) -> (usize, Option<Rect>) {
    let width = width as usize;
    let height = height as usize;
    let is_content = |pixel: &[u8]| -> bool {
        let (b, g, r) = (
            i32::from(pixel[2]),
            i32::from(pixel[1]),
            i32::from(pixel[0]),
        );
        let sat = r.max(g).max(b) - r.min(g).min(b);
        !(sat <= 6 && (20..=70).contains(&r))
    };
    let row_ratio = |y: usize| -> f64 {
        let row = &pixels[y * width * 4..(y + 1) * width * 4];
        row.as_chunks::<4>()
            .0
            .iter()
            .filter(|p| is_content(&p[..]))
            .count() as f64
            / width as f64
    };
    let mut total = 0usize;
    for y in 0..height {
        total += (0..width)
            .filter(|x| is_content(&pixels[(y * width + x) * 4..(y * width + x) * 4 + 4]))
            .count();
    }
    let mut bottom = None;
    let mut gap = 0usize;
    for y in top.min(height - 1)..height {
        if row_ratio(y) > 0.30 {
            bottom = Some(y);
            gap = 0;
        } else {
            gap += 1;
            if gap > BAND_GAP_ROWS {
                break;
            }
        }
    }
    let Some(band_bottom) = bottom else {
        return (total, None);
    };
    let band_top = (top.min(band_bottom)..=band_bottom)
        .find(|y| row_ratio(*y) > 0.30)
        .unwrap_or(band_bottom);
    let band_height = band_bottom - band_top + 1;
    let column_ratio = |x: usize| -> f64 {
        (band_top..=band_bottom)
            .filter(|y| is_content(&pixels[(y * width + x) * 4..(y * width + x) * 4 + 4]))
            .count() as f64
            / band_height as f64
    };
    let left = (0..width).find(|x| column_ratio(*x) > 0.30);
    let right = (0..width).rev().find(|x| column_ratio(*x) > 0.30);
    match (left, right) {
        (Some(left), Some(right)) => (
            total,
            Some(Rect {
                left: left as f64,
                top: band_top as f64,
                right: right as f64,
                bottom: band_bottom as f64,
            }),
        ),
        _ => (total, None),
    }
}

/// 由快照算粗览 quad 应当落在客户区的哪个矩形。用的是 `ViewTransform` 本身，而带高来自 Builder
/// 发布的行号——所以它检验的是"画面上那块跟不跟视图走"，不是拿自己的公式证自己。
fn expected_rect(rows: u32, factor: u32, source: (u32, u32), view: &RenderSnapshot) -> Rect {
    let scanned = u64::from(rows)
        .saturating_mul(u64::from(factor))
        .min(u64::from(source.1)) as f64;
    rect_to_client(source, view, scanned)
}

/// Fit 下整幅图像在客户区里的矩形：粗览带恒从这条顶边往下长，采样判据用它当起点。
fn image_rect(source: (u32, u32), view: &RenderSnapshot) -> Rect {
    rect_to_client(source, view, f64::from(source.1))
}

fn rect_to_client(source: (u32, u32), view: &RenderSnapshot, scanned: f64) -> Rect {
    let transform = ViewTransform::oriented(
        source,
        (CLIENT.0, CLIENT.1),
        view.view_mode,
        view.zoom,
        view.pan,
        view.orientation,
    )
    .expect("探针视图必须有效");
    let [x0, y0, x1, y1] = transform.ndc_rect([0.0, 0.0, f64::from(source.0), scanned]);
    let to_screen = |x: f32, y: f32| {
        (
            (f64::from(x) + 1.0) * 0.5 * f64::from(CLIENT.0),
            (1.0 - f64::from(y)) * 0.5 * f64::from(CLIENT.1),
        )
    };
    let (left, top) = to_screen(x0, y0);
    let (right, bottom) = to_screen(x1, y1);
    Rect {
        left: left.max(0.0),
        top: top.max(0.0),
        right: right.min(f64::from(CLIENT.0) - 1.0),
        bottom: bottom.min(f64::from(CLIENT.1) - 1.0),
    }
}

fn deltas(actual: &Rect, want: &Rect) -> [f64; 4] {
    [
        actual.left - want.left,
        actual.top - want.top,
        actual.right - want.right,
        actual.bottom - want.bottom,
    ]
}

fn matches(actual: &Rect, want: &Rect) -> bool {
    deltas(actual, want)
        .into_iter()
        .all(|delta| delta.abs() <= GEOMETRY_TOLERANCE_PX)
}

/// 探针自建的"客户区"：一张输出纹理 + 渲染目标 + 棋盘两个 shader + 回读用的 staging。
/// 打包成一个结构只为了让回读函数保持在七个参数以内（clippy::too_many_arguments）。
struct Canvas {
    output: ID3D11Texture2D,
    target: ID3D11RenderTargetView,
    background_vs: ID3D11VertexShader,
    background_ps: ID3D11PixelShader,
    staging: ID3D11Texture2D,
}

/// 一次粗览发布的读数字段：到达时刻、Builder 行号、屏幕带高、几何是否对上。
#[derive(Clone, Copy, Debug)]
struct Publish {
    us: u128,
    rows: u32,
    band_px: usize,
    geometry_ok: bool,
    deltas: [f64; 4],
}

/// 冷建期间渐进粗览的真实取证；判读全部打在 stdout，字段名就是门禁 grep 的目标。
#[test]
#[ignore = "C4 真实大图：冷建期间粗览是否上图（需批准、私人大图与仓库外空缓存目录）"]
fn release_large_preview_progressive_evidence() -> Result<()> {
    anyhow::ensure!(
        std::env::var("PIXSTRIDE_APPROVED_LARGE_CACHE").as_deref() == Ok("1"),
        "缺少真实大图测试批准"
    );
    let source = std::env::var_os("PIXSTRIDE_STRESS_IMAGE")
        .map(std::path::PathBuf::from)
        .context("缺少 PIXSTRIDE_STRESS_IMAGE")?;
    anyhow::ensure!(
        source.is_file(),
        "PIXSTRIDE_STRESS_IMAGE 不存在：{source:?}"
    );
    let root = std::env::var_os("PIXSTRIDE_TILE_CACHE")
        .map(std::path::PathBuf::from)
        .context("缺少 PIXSTRIDE_TILE_CACHE")?;
    anyhow::ensure!(
        !root.exists() || std::fs::read_dir(&root)?.next().is_none(),
        "PIXSTRIDE_TILE_CACHE 必须是仓库外的空目录：本探针只测冷建，热缓存没有构建期可测（{root:?}）"
    );

    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.set_image_generation(1);
    shared.resize(CLIENT.0, CLIENT.1);
    shared.set_view_mode(ViewMode::Fit);
    let (device, _level, context, driver) = create_device()?;

    // 与正式路径同格式的回读目标：棋盘先铺满，再由 Tiles 画粗览 / 瓦片，顺序与 draw_content 一致。
    let desc = D3D11_TEXTURE2D_DESC {
        Width: CLIENT.0,
        Height: CLIENT.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let mut output = None;
    let mut target = None;
    let mut background_vs = None;
    let mut background_ps = None;
    // SAFETY: 描述尺寸固定且很小；四个输出槽都是本栈帧上的有效 Option；不传初始数据指针。
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut output))?;
        device.CreateRenderTargetView(
            output.as_ref().context("缺少输出纹理")?,
            None,
            Some(&mut target),
        )?;
        device.CreateVertexShader(FULLSCREEN_VERTEX_SHADER, None, Some(&mut background_vs))?;
        device.CreatePixelShader(CHECKER_PIXEL_SHADER, None, Some(&mut background_ps))?;
    }
    let blend = create_alpha_blend(&device)?;
    let rasterizer = create_rasterizer(&device)?;
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..desc
    };
    let mut staging = None;
    // SAFETY: staging 与输出纹理同尺寸同格式，只由本线程复制与映射。
    unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging))? };
    let canvas = Canvas {
        output: output.context("缺少输出纹理")?,
        target: target.context("缺少渲染目标")?,
        background_vs: background_vs.context("缺少背景 Vertex Shader")?,
        background_ps: background_ps.context("缺少棋盘 Pixel Shader")?,
        staging: staging.context("缺少回读纹理")?,
    };
    let viewport = D3D11_VIEWPORT {
        Width: CLIENT.0 as f32,
        Height: CLIENT.1 as f32,
        MinDepth: 0.0,
        MaxDepth: 1.0,
        ..Default::default()
    };
    // SAFETY: 绑定对象与 Viewport 由本测试线程持有且在调用期间有效。
    unsafe {
        context.OMSetRenderTargets(Some(&[Some(canvas.target.clone())]), None);
        context.RSSetViewports(Some(&[viewport]));
        context.OMSetBlendState(&blend, None, u32::MAX);
        context.RSSetState(&rasterizer);
        context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    }
    let mut tiles = crate::renderer::tiles::Tiles::new(&device, &shared)?;

    /// 画一帧并回读客户区像素：清屏 → 棋盘 → `Tiles::draw`，顺序与 `draw_content` 一致。
    fn shot(
        canvas: &Canvas,
        context: &ID3D11DeviceContext,
        tiles: &crate::renderer::tiles::Tiles,
        view: &RenderSnapshot,
    ) -> Result<Vec<u8>> {
        // SAFETY: 三个 COM 对象由 canvas 持有；Draw 在返回前提交；CopyResource 早于 Map(READ)。
        unsafe {
            context.ClearRenderTargetView(&canvas.target, &CHECKER_CLEAR);
            context.VSSetShader(&canvas.background_vs, None);
            context.PSSetShader(&canvas.background_ps, None);
            context.Draw(3, 0);
        }
        tiles.draw(context, view);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: 同一线程独占 Immediate Context；Map(READ) 等待复制完成，读取在配对 Unmap 前。
        unsafe {
            context.CopyResource(&canvas.staging, &canvas.output);
            context.Map(&canvas.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let mut bytes = Vec::with_capacity(CLIENT.0 as usize * CLIENT.1 as usize * 4);
        for y in 0..CLIENT.1 as usize {
            // SAFETY: y 小于已映射高度；每行只读 Width*4 字节，RowPitch 由 D3D11 给出。
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                    CLIENT.0 as usize * 4,
                )
            });
        }
        // SAFETY: 上面的切片读取已结束，索引与配对的 Map 一致。
        unsafe { context.Unmap(&canvas.staging, 0) };
        Ok(bytes)
    }

    // 图像几何只读容器头（`stream::inspect`），它同时给出定时采样的起始行：粗览带恒从 Fit
    // 图像矩形的顶边往下长，从客户区第 0 行开始找会先撞上 16 行棋盘而误判成"空屏"。
    let source_size = {
        let size = crate::large::stream::inspect(&source)?;
        (size.width, size.height)
    };
    let image_top = image_rect(source_size, &shared.current_snapshot()).top as usize;
    let started = Instant::now();
    tiles.request(Request {
        page: None,
        generation: 1,
        path: source,
        started,
        settings: Default::default(),
    })?;

    let mut publishes: Vec<Publish> = Vec::new();
    // 概览几何（采样因子、概览列数与总行数）取自第一帧，写进判读字段方便手工复算。
    let mut geometry = (0u32, 0u32, 0u32);
    let mut scheduled: Vec<(u128, usize)> = Vec::new();
    // 定时补采样（微秒，和 started.elapsed() 同口径）：证明"首帧发布之前屏幕上确实只有棋盘"。
    let mut due: Vec<u128> = vec![50_000, 300_000, 1_000_000, 3_000_000, 6_000_000, 9_000_000];
    // 两个时刻都在循环里读回，所以初值不是死写：Ready 只记第一次，完整视口只记第一次。
    let mut ready_us: Option<u128> = None;
    let mut full_view_us: Option<u128> = None;
    let mut pan_deltas: Option<[f64; 4]> = None;
    let mut pan_ok = false;
    let mut zoom_applied = false;
    let mut zoom_ok = false;
    let deadline = Instant::now() + std::time::Duration::from_secs(1500);
    loop {
        let view = shared.current_snapshot();
        tiles.pump(&device, &context, &shared, &view)?;
        let elapsed = started.elapsed().as_micros();
        if let Some(GpuProbeReply::LargeError { message, .. }) = shared.take_gpu_probe_reply() {
            bail!("大图构建在探针里报错：{message}");
        }
        if tiles.take_preview_grown() {
            let frame = shared
                .read_overview(1)
                .context("PreviewGrow 信号到了，但粗览信箱是空的")?;
            // OverviewFrame 记的是 StreamSize，视图变换吃的是 (宽, 高) 元组。
            let native = (frame.source.width, frame.source.height);
            let want = expected_rect(frame.rows, frame.factor, native, &view);
            let pixels = shot(&canvas, &context, &tiles, &view)?;
            let box_ = content_box(&pixels, CLIENT.0, CLIENT.1, want.top as usize).1;
            let band_px = box_.map_or(0, |got| (got.bottom - got.top + 1.0) as usize);
            if publishes.is_empty() {
                geometry = (frame.factor, frame.width, frame.height);
            }
            let geometry_ok = box_.is_some_and(|got| matches(&got, &want));
            publishes.push(Publish {
                us: elapsed,
                rows: frame.rows,
                band_px,
                geometry_ok,
                deltas: box_.map_or([f64::NAN; 4], |got| deltas(&got, &want)),
            });
            // 首行（≈1 屏幕像素）允许量不到；从第二级起，带边必须与视图几何对上。
            anyhow::ensure!(
                frame.rows <= 1 || geometry_ok,
                "粗览带与视图几何不符 rows={rows} 实测={box_:?} 期望={want:?} 差={:?}",
                deltas(&box_.unwrap_or(want), &want),
                rows = frame.rows
            );
            // 带高第一次够"可辨认"时，就地做平移与缩放对照。
            if pan_deltas.is_none() && band_px >= READABLE_BAND_PX {
                // 带高够阈值就意味着这一帧真的量到了粗览矩形；缩放锚点要用它自己的中心。
                let Some(band) = box_ else {
                    anyhow::bail!("带高量到 {band_px}px，却没有对应的粗览矩形");
                };
                shared.pan_by(-300.0, 0.0);
                let panned = shared.current_snapshot();
                let want_pan = expected_rect(frame.rows, frame.factor, native, &panned);
                let pixels = shot(&canvas, &context, &tiles, &panned)?;
                let got = content_box(&pixels, CLIENT.0, CLIENT.1, want_pan.top as usize)
                    .1
                    .context("平移之后粗览整块消失，画面没有跟视图")?;
                pan_ok = matches(&got, &want_pan);
                pan_deltas = Some(deltas(&got, &want_pan));
                // 平移对照做完先复原：缩放要在未平移的视图上做。2× 之后整幅图比客户区宽，
                // 左右缘都夹在客户区边上，平移与缩放会互相掩盖，量不出各自的差别。
                shared.pan_by(300.0, 0.0);
                // 缩放：粗览就是构建期已上图的像素源，`Shared::zoom_at` 会先按它的原生几何把
                // 视图登记上去，所以这一档缩放必须当场落地，并且画面上那块带要跟着新视图走。
                // 两条都是硬断言——只打印 `zoom_during_build_applied=false` 曾经让这个缺陷
                // 在门禁里隐身（PR #30 就是这样把它记下来的）。
                //
                // 锚点取**实测**到的带中心，即用户把光标停在他看得见的那块画面上滚滚轮。
                // 锚在客户区中心不行：第一次可辨认发布时带只有几十屏幕像素高、贴着图像顶边，
                // 绕客户区中心放大 2× 会把它整块推出上边界，那时量到的是"画面里没有带"，
                // 而不是"缩放没生效"，判据会指错方向。
                let anchor = (
                    (band.left + band.right) * 0.5,
                    (band.top + band.bottom) * 0.5,
                );
                shared.zoom_at(2.0, anchor);
                let zoomed = shared.current_snapshot();
                anyhow::ensure!(
                    zoomed.zoom > view.zoom + 1e-6,
                    "冷建期滚轮缩放请求被丢弃：zoom 停在 {}（缩放前 {}），屏幕上的粗览不会跟着变",
                    zoomed.zoom,
                    view.zoom
                );
                zoom_applied = true;
                let want_zoom = expected_rect(frame.rows, frame.factor, native, &zoomed);
                let pixels = shot(&canvas, &context, &tiles, &zoomed)?;
                let got_zoom = content_box(&pixels, CLIENT.0, CLIENT.1, want_zoom.top as usize)
                    .1
                    .context("缩放之后粗览整块消失，画面没有跟视图")?;
                zoom_ok = matches(&got_zoom, &want_zoom);
                anyhow::ensure!(
                    zoom_ok,
                    "构建期缩放落地了但画面没跟上：带边实测 {got_zoom:?} 期望 {want_zoom:?} 差 {:?}",
                    deltas(&got_zoom, &want_zoom)
                );
            }
        }
        if due
            .first()
            .copied()
            .is_some_and(|target_us| elapsed >= target_us)
        {
            due.remove(0);
            let pixels = shot(&canvas, &context, &tiles, &view)?;
            let band = content_box(&pixels, CLIENT.0, CLIENT.1, image_top)
                .1
                .map_or(0, |got| (got.bottom - got.top + 1.0) as usize);
            scheduled.push((elapsed, band));
        }
        if ready_us.is_none() && tiles.scene_ready() {
            ready_us = Some(elapsed);
        }
        if full_view_us.is_none() && ready_us.is_some() && tiles.complete() {
            full_view_us = Some(elapsed);
            break;
        }
        anyhow::ensure!(Instant::now() < deadline, "大图冷建超过 25 分钟，探针放弃");
        // SAFETY: 测试持有 wake event；10ms 超时只让探针在发布间隙继续采样。
        unsafe {
            windows::Win32::System::Threading::WaitForSingleObject(
                HANDLE(shared.wake_event() as _),
                10,
            );
        }
    }

    anyhow::ensure!(!publishes.is_empty(), "整场冷建没有收到任何粗览信号");
    anyhow::ensure!(
        publishes.len() >= 2,
        "冷建期间只发布了 {} 次粗览，谈不上渐进",
        publishes.len()
    );
    let ready = ready_us.context("瓦片场景从未接管")?;
    let readable = publishes
        .iter()
        .find(|p| p.band_px >= READABLE_BAND_PX)
        .context("粗览从未长到可辨认高度")?;
    anyhow::ensure!(
        readable.us * 100 < ready * 95,
        "可辨认首帧（{}ms）没有明显早于建完（{}ms），渐进预览对用户没有意义",
        readable.us / 1000,
        ready / 1000
    );
    anyhow::ensure!(pan_ok, "构建期平移不跟手，带边差 {:?}", pan_deltas);
    // 缩放的两条判据必须在循环里真的跑到：手势块被跳过就等于什么都没验，
    // 这时探针要红，而不是把 `zoom_during_build_applied=false` 打印出来当读数。
    anyhow::ensure!(
        zoom_applied,
        "冷建期缩放没有落地：snapshot.zoom 自始至终没变，用户仍要等瓦片建完才能放大"
    );
    anyhow::ensure!(
        zoom_ok,
        "冷建期缩放落地了但发布帧几何没跟上：粗览带没有按新的视图几何重画"
    );
    let growth: Vec<String> = publishes
        .iter()
        .map(|p| {
            format!(
                "{}ms:rows{}:{}px:{}",
                p.us / 1000,
                p.rows,
                p.band_px,
                p.geometry_ok
            )
        })
        .collect();
    // 定时采样里"带高还不够可辨认"的最后时刻：这就是用户盯着空棋盘的时间上界。
    let unreadable_until = scheduled
        .iter()
        .filter(|(_, band)| *band < READABLE_BAND_PX)
        .map(|(us, _)| us / 1000)
        .max()
        .unwrap_or(0);

    println!(
        "PREVIEW-EVIDENCE driver={} client={}x{} image={}x{} factor={} overview={}x{} publishes={} first_publish_ms={} first_publish_rows={} first_publish_band_px={}",
        driver_type_name(driver),
        CLIENT.0,
        CLIENT.1,
        source_size.0,
        source_size.1,
        geometry.0,
        geometry.1,
        geometry.2,
        publishes.len(),
        publishes[0].us / 1000,
        publishes[0].rows,
        publishes[0].band_px,
    );
    println!("PREVIEW-EVIDENCE growth={}", growth.join(","));
    println!(
        "PREVIEW-EVIDENCE first_readable_ms={} rows={} band_px={} threshold_px={}",
        readable.us / 1000,
        readable.rows,
        readable.band_px,
        READABLE_BAND_PX,
    );
    let schedule: Vec<String> = scheduled
        .iter()
        .map(|(us, band)| format!("{}ms:{}px", us / 1000, band))
        .collect();
    println!(
        "PREVIEW-EVIDENCE unreadable_until_ms={} ready_ms={} first_full_view_ms={}",
        unreadable_until,
        ready / 1000,
        full_view_us.map_or(0, |v| v / 1000),
    );
    println!("PREVIEW-EVIDENCE scheduled={}", schedule.join(","));
    let worst = publishes
        .iter()
        .flat_map(|p| p.deltas.iter())
        .filter(|delta| delta.is_finite())
        .fold(0.0f64, |acc, delta| acc.max(delta.abs()));
    println!(
        "PREVIEW-EVIDENCE progressive_visible=true geometry_matches={}/{} worst_geometry_delta_px={:.1} pan_follows=true zoom_during_build_applied={} zoom_follows={}",
        publishes.iter().filter(|p| p.geometry_ok).count(),
        publishes.len(),
        worst,
        zoom_applied,
        zoom_ok,
    );
    Ok(())
}
