//! 在专属线程中创建 D3D11 设备和 Swap Chain，并按需绘制。

#[path = "animation.rs"]
mod animation;

#[cfg(test)]
#[path = "gif_tests.rs"]
mod gif_tests;

#[cfg(test)]
#[path = "interaction_tests.rs"]
mod interaction_tests;

#[cfg(test)]
#[path = "orientation_tests.rs"]
mod orientation_tests;

#[cfg(test)]
#[path = "view_tests.rs"]
mod view_tests;

#[cfg(test)]
#[path = "preview_evidence_tests.rs"]
mod preview_evidence_tests;

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Instant,
};

use anyhow::{Context, Result, anyhow, bail};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND},
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
                D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
                D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            },
            Direct3D11::{
                D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC,
                D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BUFFER_DESC,
                D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_RASTERIZER_DESC,
                D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
                D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_VIEWPORT,
                D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11Device,
                ID3D11DeviceContext, ID3D11PixelShader, ID3D11RasterizerState,
                ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView,
                ID3D11Texture2D, ID3D11VertexShader,
            },
            Dxgi::{
                Common::{
                    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN,
                    DXGI_SAMPLE_DESC,
                },
                DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER,
                DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH,
                DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
                DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
                IDXGIAdapter, IDXGIFactory2, IDXGIFactory5, IDXGISwapChain2,
            },
        },
        System::Threading::{INFINITE, WaitForMultipleObjects},
    },
    core::{Error, Interface},
};

#[cfg(test)]
use crate::app::ViewMode;
use crate::{
    app::{GpuProbeReply, RenderSnapshot, RequestOrigin, Shared},
    checker::CHECKER_CLEAR,
    diagnostics::Metric,
    image::{DecodedImage, ImageBudget, PixelFormat, SourceIdentity},
    view_transform::{
        SPREAD_GPU_BYTES, ViewOrientation, ViewTransform, spread_page_width, spread_size,
    },
};

const VERTEX_SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tile_vs.cso"));
const PIXEL_SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/test_ps.cso"));
/// 棋盘背景复用 VSMain 的 `SV_VertexID` 全屏三角形，只换 Pixel Shader；不新建输入布局。
const FULLSCREEN_VERTEX_SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/test_vs.cso"));
const CHECKER_PIXEL_SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/checker_ps.cso"));

/// 单图路径 `cbuffer TileTransform` 的 Rust 侧镜像：destination + tile_uv + 一个 16 字节标志槽。
///
/// 前两个数组就是 `ViewTransform::quad()` 交出来的那两对角点，第三个只放一个开关：
/// `swap_uv` 非零时 shader 对 uv 改用 `corner.yx`，这是 90°/270° 唯一画不出来的那一步。
/// 结构必须与 shader 逐字节对应，`renderer::d3d11` 的上传按本结构的字节写进常量缓冲，
/// 尺寸由下面的编译期断言与 `tiles` 侧的 shader 文本断言双向钉住。
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct QuadConstants {
    destination: [f32; 4],
    tile_uv: [f32; 4],
    /// 对应 HLSL `uint4 flags`：只有 flags.x 有含义（uv 是否交换轴）。
    swap_uv: [u32; 4],
}
const _: () = assert!(std::mem::size_of::<QuadConstants>() == 48);

#[cfg(test)]
pub(crate) fn render_thread(hwnd_value: isize, shared: Arc<Shared>) -> Result<()> {
    render_thread_with_animation(hwnd_value, shared, None)
}

/// 动画控制器由 UI 移交；Device/Context 与 GPU 帧资源仍只在此 Render Thread 创建和使用。
pub(crate) fn render_thread_with_animation(
    hwnd_value: isize,
    shared: Arc<Shared>,
    worker: Option<crate::image::animation::AnimationWorker>,
) -> Result<()> {
    // 线程边界上只传递 HWND 的整数表示；UI 收到渲染线程完成消息之前一直持有并保持原窗口有效。
    let hwnd = HWND(hwnd_value as _);
    let render_thread_started = Instant::now();
    crate::diagnostics::cold_start_mark("render_thread_start");
    let init_started = Instant::now();
    let mut renderer =
        Renderer::new(hwnd, &shared, render_thread_started).context("初始化 D3D11 渲染器失败")?;
    renderer.playback = worker.map(animation::Player::new);
    renderer.animation_owner = Some(Arc::clone(&shared));
    let init_elapsed = init_started.elapsed();
    shared.record(Metric::D3dInitialization, init_elapsed);
    println!("D3D11 initialization: {} us", init_elapsed.as_micros());
    let result = renderer.run(&shared);
    drop(renderer);
    shared.set_gpu_cache_bytes(0);
    result
}

/// 屏幕空间棋盘格宽的 16 字节常量缓冲布局，与 `shaders/test_pattern.hlsl` 的 `CheckerParams` 一致。
#[repr(C)]
#[derive(Clone, Copy)]
struct CheckerParams {
    cell_px: f32,
    _pad: [f32; 3],
}

const _: () = assert!(std::mem::size_of::<CheckerParams>() == 16);

struct Renderer {
    #[cfg(test)]
    batch_gate: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    animation_owner: Option<Arc<Shared>>,
    playback: Option<animation::Player>,
    animation_gpu: animation::GpuFrames,
    animation_posters: HashMap<SourceIdentity, crate::image::AnimationPoster>,
    poster_presented_at: Option<Instant>,
    selection_started: Instant,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain2,
    frame_latency_handle: HANDLE,
    // 创建时协商的 Swap Chain 标志；ResizeBuffers 必须原样传回，否则丢失 ALLOW_TEARING/WAITABLE。
    swap_chain_flags: DXGI_SWAP_CHAIN_FLAG,
    // 撕裂呈现能力为真时才可能在连续平移中走无垂直同步的 Present。
    tearing_supported: bool,
    // 上一次内容 Present 的 (sequence, pan, 时刻)，用于判定"连续 pan 手势"。
    last_motion_present: Option<(u64, (f64, f64), Instant)>,
    // 帧就绪通知已取走但尚未 Present。拒绝过期候选不能丢失这次准入，
    // 否则最新图片可能等待一个必须由下一次 Present 才能再次产生的通知。
    frame_available: bool,
    render_target: Option<ID3D11RenderTargetView>,
    vertex_shader: ID3D11VertexShader,
    quad_constants: ID3D11Buffer,
    pixel_shader: ID3D11PixelShader,
    // 棋盘背景：一次全屏 Draw，仅传屏幕级标量格宽，不含任何视图状态，也不碰 t0/s0。
    background_vertex_shader: ID3D11VertexShader,
    background_pixel_shader: ID3D11PixelShader,
    checker_params_buffer: ID3D11Buffer,
    uploaded_checker_cell_px: std::cell::Cell<u32>,
    /// 默认的双线性采样器，也是历史唯一的那张；`snapshot.nearest` 为假时只用它。
    sampler: ID3D11SamplerState,
    /// N 键专用的最近邻采样器。独立对象，因此切换取样模式不可能改动默认路径的描述或绑定。
    point_sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    rasterizer: ID3D11RasterizerState,
    image_cache: HashMap<SourceIdentity, (ID3D11ShaderResourceView, u64, u32, u32)>,
    image_lru: VecDeque<SourceIdentity>,
    pending_preloads: VecDeque<Arc<DecodedImage>>,
    current_image: Option<SourceIdentity>,
    current_companion: Option<SourceIdentity>,
    selection_generation: Option<u64>,
    presented_generation: Option<u64>,
    current_dimensions: (u32, u32),
    gpu_cache_bytes: u64,
    gpu_cache_budget: u64,
    width: u32,
    height: u32,
    first_present_reported: bool,
    first_image_present_reported: bool,
    pending_selection_present: Option<(Instant, bool, bool)>,
    render_thread_started: Instant,
    tiles: Option<super::tiles::Tiles>,
}

/// 连续平移手势判定：`tearing_supported` 为真、上一次内容 Present 存在、本次 `sequence`
/// 已前进、`pan` 相对上次变化、且距上次 Present 不足 [`PAN_GESTURE_GAP`]（约 10fps 下限）。
/// 只有画面持续移动、撕裂不可见的场景才值得省一个 vblank 走撕裂 Present；缩放/切图/空闲
/// 等离散变化 `pan` 不变即判为手势外，回到 vsync。抽成纯函数便于状态机单测。
fn pan_gesture_active(
    tearing_supported: bool,
    last: Option<(u64, (f64, f64), Instant)>,
    sequence: u64,
    pan: (f64, f64),
    now: Instant,
) -> bool {
    tearing_supported
        && last.is_some_and(|(prev_seq, prev_pan, prev_at)| {
            prev_seq != sequence && prev_pan != pan && now.duration_since(prev_at) < PAN_GESTURE_GAP
        })
}

/// 连续平移手势的最大帧间隔。超过即认为手势已停，回到 vsync。
const PAN_GESTURE_GAP: std::time::Duration = std::time::Duration::from_millis(100);

impl Renderer {
    fn new(hwnd: HWND, shared: &Shared, render_thread_started: Instant) -> Result<Self> {
        let device_started = Instant::now();
        let (device, feature_level, context, driver_type) = create_device()?;
        shared.record(Metric::DeviceCreation, device_started.elapsed());
        crate::diagnostics::cold_start_mark("device_ready");

        let dxgi_device = device.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice>()?;
        // SAFETY: `dxgi_device` 是通过 `cast` 获取并由当前作用域持有的 COM 接口；GetAdapter 返回独立持有的 Adapter 引用。
        let adapter = unsafe { dxgi_device.GetAdapter() }.context("获取 DXGI Adapter 失败")?;
        let adapter_name = adapter_name(&adapter)?;
        println!(
            "D3D11 device ready: driver={}, feature_level=0x{:04X}, adapter={}",
            driver_type_name(driver_type),
            feature_level.0,
            adapter_name
        );
        let factory: IDXGIFactory2 =
            // SAFETY: 调用期间 `adapter` 保持有效；windows-rs 会检查接口类型并构造其 COM 引用。
            unsafe { adapter.GetParent() }.context("获取 DXGI Factory2 失败")?;

        let swap_chain_started = Instant::now();
        // 撕裂呈现能力只在创建时协商一次：标志位加进 Swap Chain 本身不改变画面，
        // 只有 Present 显式带 DXGI_PRESENT_ALLOW_TEARING 才生效（draw() 里仅在连续 pan 手势中使用）。
        let mut tearing_bool = windows::core::BOOL(0);
        let tearing_supported =
            factory
                .cast::<IDXGIFactory5>()
                .ok()
                .is_some_and(|factory5: IDXGIFactory5| {
                    // SAFETY: 传入的是本栈上 BOOL 的地址与精确大小，feature 枚举为合法值；
                    // 调用返回后只读取该 BOOL，不持有其他出参。
                    unsafe {
                        factory5.CheckFeatureSupport(
                            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                            &mut tearing_bool as *mut _ as *mut core::ffi::c_void,
                            size_of::<windows::core::BOOL>() as u32,
                        )
                    }
                    .is_ok()
                })
                && tearing_bool.as_bool();
        let mut swap_chain_flags =
            DXGI_SWAP_CHAIN_FLAG(DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0);
        if tearing_supported {
            swap_chain_flags =
                DXGI_SWAP_CHAIN_FLAG(swap_chain_flags.0 | DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0);
        }
        println!("DXGI tearing negotiation: supported={tearing_supported} (仅连续平移手势启用)");
        let swap_chain_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 0,
            Height: 0,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: windows::Win32::Graphics::Dxgi::DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: swap_chain_flags.0 as u32,
        };

        let swap_chain1 =
            // SAFETY: UI 线程在渲染线程发送完成通知前保持 HWND 有效；两个单采样缓冲区满足 Flip Model 要求。
            unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &swap_chain_desc, None, None) }
                .context("创建 DXGI Flip Model Swap Chain 失败")?;
        // SAFETY: factory 正是创建该 Swap Chain 的对象；UI 在 Render Thread 完成前保活 HWND。
        // 全屏只由 UI 改窗口样式，禁止 DXGI 经 Alt+Enter 或自动模式处理进入独占全屏。
        unsafe {
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES)
        }
        .context("关闭 DXGI 自动全屏处理失败")?;
        let swap_chain: IDXGISwapChain2 = swap_chain1.cast()?;
        // SAFETY: `swap_chain` 是当前线程持有的有效 IDXGISwapChain2；渲染开始前设置帧延迟符合接口约束。
        unsafe { swap_chain.SetMaximumFrameLatency(1) }
            .context("设置 Swap Chain 最大帧延迟失败")?;
        // SAFETY: 帧延迟句柄由 DXGI 管理；只要 `swap_chain` 存活，该句柄就有效。
        let frame_latency_handle = unsafe { swap_chain.GetFrameLatencyWaitableObject() };
        if frame_latency_handle.0.is_null() {
            bail!("DXGI 未提供 Frame Latency Waitable Object");
        }
        shared.record(Metric::SwapChainCreation, swap_chain_started.elapsed());
        crate::diagnostics::cold_start_mark("swapchain_ready");

        let shader_started = Instant::now();
        let mut vertex_shader = None;
        // SAFETY: 内嵌 DXBC 字节码由本 crate 的 HLSL 在构建时生成；输出槽是当前栈帧持有的有效空 Option。
        unsafe { device.CreateVertexShader(VERTEX_SHADER, None, Some(&mut vertex_shader)) }
            .context("创建 Vertex Shader 失败")?;
        let vertex_shader = vertex_shader.context("D3D11 未返回 Vertex Shader")?;
        let mut quad_constants = None;
        let quad_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<QuadConstants>() as u32,
            Usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: 固定 48 字节（16 字节倍数）的缓冲与现有 Quad Shader 契约一致，无初始裸指针。
        // 尺寸直接取 size_of::<QuadConstants>()，不再手写常量，免得缓冲与结构各自漂移。
        unsafe { device.CreateBuffer(&quad_desc, None, Some(&mut quad_constants)) }?;
        let quad_constants = quad_constants.context("未返回 Quad 常量缓冲")?;
        let mut pixel_shader = None;
        // SAFETY: 内嵌 DXBC 字节码和输出槽满足 CreatePixelShader 的指针及生命周期要求；生成的 COM 接口立即由 Renderer 持有。
        unsafe { device.CreatePixelShader(PIXEL_SHADER, None, Some(&mut pixel_shader)) }
            .context("创建 Pixel Shader 失败")?;
        let pixel_shader = pixel_shader.context("D3D11 未返回 Pixel Shader")?;
        // 棋盘背景：一对独立的 VS/PS，没有任何常量缓冲——公式只看 SV_Position。
        let mut background_vertex_shader = None;
        // SAFETY: 内嵌 DXBC 由本 crate 构建期生成且全程有效；输出槽是本栈帧的空 Option。
        unsafe {
            device.CreateVertexShader(
                FULLSCREEN_VERTEX_SHADER,
                None,
                Some(&mut background_vertex_shader),
            )
        }
        .context("创建全屏背景 Vertex Shader 失败")?;
        let background_vertex_shader =
            background_vertex_shader.context("D3D11 未返回全屏背景 Vertex Shader")?;
        let mut background_pixel_shader = None;
        // SAFETY: 同上；返回的 COM 接口立即由 Renderer 持有。
        unsafe {
            device.CreatePixelShader(
                CHECKER_PIXEL_SHADER,
                None,
                Some(&mut background_pixel_shader),
            )
        }
        .context("创建棋盘 Pixel Shader 失败")?;
        let background_pixel_shader =
            background_pixel_shader.context("D3D11 未返回棋盘 Pixel Shader")?;
        let mut checker_params_buffer = None;
        let checker_params_desc = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<CheckerParams>() as u32,
            Usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: 16 字节（16 字节对齐）仅携带棋盘标量格宽，无初始裸指针。
        unsafe {
            device.CreateBuffer(&checker_params_desc, None, Some(&mut checker_params_buffer))
        }
        .context("创建棋盘参数常量缓冲失败")?;
        let checker_params_buffer =
            checker_params_buffer.context("D3D11 未返回棋盘参数常量缓冲")?;
        let sampler = create_sampler(&device)?;
        // 第二张采样器只为 N 键的最近邻模式存在：默认路径仍然只用上面那张，行为可证明没被动过。
        let point_sampler = create_point_sampler(&device)?;
        let blend = create_alpha_blend(&device)?;
        let rasterizer = create_rasterizer(&device)?;
        shared.record(Metric::ShaderInitialization, shader_started.elapsed());
        crate::diagnostics::cold_start_mark("shaders_ready");

        let mut renderer = Self {
            #[cfg(test)]
            batch_gate: None,
            animation_owner: None,
            playback: None,
            animation_gpu: animation::GpuFrames::default(),
            animation_posters: HashMap::new(),
            poster_presented_at: None,
            selection_started: render_thread_started,
            device,
            context,
            swap_chain,
            frame_latency_handle,
            swap_chain_flags,
            tearing_supported,
            last_motion_present: None,
            frame_available: false,
            render_target: None,
            vertex_shader,
            quad_constants,
            pixel_shader,
            background_vertex_shader,
            background_pixel_shader,
            checker_params_buffer,
            uploaded_checker_cell_px: std::cell::Cell::new(0),
            sampler,
            point_sampler,
            blend,
            rasterizer,
            image_cache: HashMap::new(),
            image_lru: VecDeque::new(),
            pending_preloads: VecDeque::new(),
            current_image: None,
            current_companion: None,
            selection_generation: None,
            presented_generation: None,
            current_dimensions: (0, 0),
            gpu_cache_bytes: 0,
            gpu_cache_budget: ImageBudget::default().gpu_cache_bytes,
            width: 0,
            height: 0,
            first_present_reported: false,
            first_image_present_reported: false,
            pending_selection_present: None,
            render_thread_started,
            tiles: None,
        };

        let snapshot = shared.current_snapshot();
        renderer.sync_spread_cache(&snapshot, shared);
        if snapshot.width > 0 && snapshot.height > 0 {
            renderer.resize_resources(snapshot.width, snapshot.height, false, shared)?;
        }
        crate::diagnostics::cold_start_mark("renderer_ready");
        Ok(renderer)
    }

    fn run(&mut self, shared: &Arc<Shared>) -> Result<()> {
        let mut snapshot = shared.current_snapshot();
        let mut needs_render = snapshot.width > 0 && snapshot.height > 0;
        crate::diagnostics::cold_start_mark("render_loop_start");

        loop {
            let wait_result = self.wait_for_work(shared, needs_render)?;
            shared.increment(crate::diagnostics::Counter::AnimationRenderWake);
            if wait_result == WaitResult::Work {
                if !self.first_present_reported {
                    crate::diagnostics::cold_start_mark("work_taken");
                }
                let mut work = shared.take_pending();
                #[cfg(test)]
                if work.image.is_some() && work.gpu_probe.is_some() {
                    if let Some((entered, release)) = self.batch_gate.take() {
                        let _ = entered.send(());
                        release
                            .recv_timeout(std::time::Duration::from_secs(5))
                            .context("渲染批次测试门控未放行")?;
                    }
                }
                if work.shutdown {
                    break;
                }
                self.sync_spread_cache(&work.snapshot, shared);
                #[cfg(test)]
                if work.clear_gpu_cache {
                    let budget = self.gpu_cache_budget;
                    self.gpu_cache_budget = 0;
                    self.evict_gpu_cache();
                    self.gpu_cache_budget = budget;
                    shared.set_gpu_cache_bytes(self.gpu_cache_bytes + self.animation_gpu.bytes());
                }
                if work.cancel_preloads {
                    self.pending_preloads.clear();
                }
                if work.clear_image {
                    // 删空目录等明确清空目标的场景：同步解除当前静态图、瓦片与动画展示引用，
                    // 后续重绘、缩放或调尺寸一律只呈现空棋盘，不再从 GPU 缓存回落旧图。
                    self.current_image = None;
                    self.current_companion = None;
                    self.current_dimensions = (0, 0);
                    self.selection_generation = None;
                    self.pending_selection_present = None;
                    self.poster_presented_at = None;
                    self.pending_preloads.clear();
                    if let Some(tiles) = self.tiles.as_mut() {
                        tiles.clear(shared);
                    }
                    needs_render = true;
                }
                if let Some(request) = work.large_request {
                    if shared.is_image_generation_current(request.generation) {
                        if self.tiles.is_none() {
                            self.tiles = Some(super::tiles::Tiles::new(&self.device, shared)?);
                        }
                        if let Some(tiles) = &self.tiles {
                            let generation = request.generation;
                            if let Err(error) = tiles.request(request) {
                                shared.publish_gpu_probe_reply(GpuProbeReply::LargeError {
                                    generation,
                                    message: format!("{error:#}"),
                                    // 请求入队失败（Worker 已停/已失败），不是超限拒绝构建。
                                    over_budget: None,
                                });
                            }
                        }
                    }
                }

                if work.redraw {
                    let delay = work.snapshot.requested_at.elapsed();
                    shared.record(Metric::RequestToRender, delay);
                    let metric = match work.snapshot.request_origin {
                        RequestOrigin::InitialWindowSize => Metric::RequestToRenderInitial,
                        RequestOrigin::KeyInput => Metric::RequestToRenderInput,
                        RequestOrigin::Resize => Metric::RequestToRenderResize,
                        RequestOrigin::Minimize => Metric::RequestToRenderMinimize,
                        RequestOrigin::Restore => Metric::RequestToRenderRestore,
                        RequestOrigin::Paint => Metric::RequestToRenderPaint,
                        RequestOrigin::ImageReady => Metric::ImageRequestToRender,
                    };
                    shared.record(metric, delay);
                }
                // 松键可能在 take_pending 后使进度图片过期。只丢弃该图片，不能跳过同批次
                // 最新 GPU 探测；否则 UI 永远等不到 Miss，WIC 的最终目标也不会入队。
                if let Some((generation, image, cpu_cache_hit)) = work
                    .image
                    .filter(|(generation, _, _)| shared.can_present_image_generation(*generation))
                {
                    // 当前请求变更后，旧选择的 GPU 预加载不再有价值。
                    self.pending_preloads.clear();
                    self.pending_selection_present = Some((
                        work.snapshot.requested_at,
                        self.image_cache.contains_key(&image.source),
                        cpu_cache_hit,
                    ));
                    if let Some(tiles) = self.tiles.as_mut() {
                        tiles.clear(shared);
                    }
                    self.selection_started = work.snapshot.requested_at;
                    self.poster_presented_at = None;
                    let size = (image.width, image.height);
                    if let Err(error) = self.upload_image(image, true, shared) {
                        self.pending_selection_present = None;
                        // SAFETY: Device 仍归本 Render Thread；设备移除继续进入统一退出路径。
                        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                            return Err(error);
                        }
                        shared.publish_gpu_probe_reply(GpuProbeReply::AnimationError {
                            generation,
                            message: format!("图片上传失败：{error:#}"),
                        });
                    } else {
                        crate::diagnostics::cold_start_mark("image_uploaded");
                        self.selection_generation = Some(generation);
                        // 静态路径的像素已经按 EXIF 方向烘焙过（`image::apply_orientation_bgra`），
                        // 纹理里没有剩下的方向，所以 base 恒为恒等；`image.width/height` 也已经是
                        // 烘焙后的显示尺寸。与瓦片路径的这条不对称写在 `app::Viewed` 的注释上。
                        if let Some(view) =
                            shared.activate_view(generation, size, ViewOrientation::IDENTITY)
                        {
                            work.snapshot = view;
                        }
                    }
                }
                for image in work.preloads {
                    if !self
                        .pending_preloads
                        .iter()
                        .any(|queued| queued.source == image.source)
                    {
                        if self.pending_preloads.len() == 2 {
                            self.pending_preloads.pop_front();
                        }
                        self.pending_preloads.push_back(image);
                    }
                }
                snapshot = work.snapshot;
                let mut probe_hit = false;
                if let Some(selection) = work.gpu_probe {
                    if shared.is_image_generation_current(selection.generation) {
                        if let Some((_, _, width, height)) =
                            self.image_cache.get(&selection.identity)
                        {
                            let dimensions = (*width, *height);
                            // 认领失败 → `continue`，本帧尾部的 resize 检查、`tiles.pump`、companion
                            // 上传、`needs_render` 合并、动画泵与一个预加载槽一起被跳过。台账
                            // P1-LIVENESS 要的取证计数由 `claim_probe_generation` 负责，判据写在
                            // `ProbeFrameWork::skips_render_work`，与本批次尾部代码逐条对应。
                            let claim_frame = ProbeFrameWork {
                                viewport: (snapshot.width, snapshot.height),
                                surface: (self.width, self.height),
                                needs_render,
                                redraw: work.redraw,
                                companion: work.companion.is_some(),
                                tiles: self.tiles.is_some(),
                                playback: self.playback.is_some(),
                                queued_preloads: self.pending_preloads.len(),
                            };
                            if !claim_probe_generation(shared, selection.generation, claim_frame) {
                                continue;
                            }
                            if let Some(tiles) = self.tiles.as_mut() {
                                tiles.clear(shared);
                            }
                            self.current_image = Some(selection.identity.clone());
                            self.current_companion = None;
                            self.current_dimensions = dimensions;
                            self.touch_gpu(&selection.identity);
                            shared.increment(crate::diagnostics::Counter::GpuCacheHit);
                            shared.increment(crate::diagnostics::Counter::GpuCurrentHit);
                            self.pending_selection_present =
                                Some((selection.requested_at, true, false));
                            let delay = selection.requested_at.elapsed();
                            shared.record(Metric::RequestToRender, delay);
                            shared.record(Metric::ImageRequestToRender, delay);
                            self.selection_generation = Some(selection.generation);
                            // GPU 命中复用的是同一份已烘焙像素，base 与解码路径同为恒等。
                            if let Some(view) = shared.activate_view(
                                selection.generation,
                                dimensions,
                                ViewOrientation::IDENTITY,
                            ) {
                                snapshot = view;
                            }
                            self.selection_started = selection.requested_at;
                            self.poster_presented_at = None;
                            snapshot.requested_at = selection.requested_at;
                            snapshot.request_origin = RequestOrigin::ImageReady;
                            shared.publish_gpu_probe_reply(GpuProbeReply::Hit {
                                generation: selection.generation,
                                path: selection.path,
                            });
                            probe_hit = true;
                        } else {
                            crate::diagnostics::cold_start_mark("probe_miss_render");
                            shared.publish_gpu_probe_reply(GpuProbeReply::Miss(selection));
                        }
                    }
                }

                if snapshot.width > 0
                    && snapshot.height > 0
                    && (snapshot.width != self.width || snapshot.height != self.height)
                {
                    crate::diagnostics::cold_start_mark("resize_buffers_start");
                    self.resize_resources(snapshot.width, snapshot.height, true, shared)?;
                    crate::diagnostics::cold_start_mark("resize_buffers_done");
                }
                if let Some(tiles) = self.tiles.as_mut() {
                    if let Some(generation) =
                        tiles.pump(&self.device, &self.context, shared, &snapshot)?
                    {
                        self.current_image = None;
                        self.current_companion = None;
                        self.selection_generation = Some(generation);
                        self.pending_selection_present = None;
                        snapshot = shared.current_snapshot();
                        needs_render = true;
                    }
                    // 构建期粗览新增行：本帧重绘，但不进入上面的激活分支——
                    // 预览帧不代表选择被接受，presented_generation 与门禁语义保持与今天一致。
                    needs_render |= tiles.take_preview_grown();
                }
                if let Some((generation, image)) = work.companion {
                    self.upload_companion(generation, image, &snapshot, shared)?;
                    needs_render = true;
                }
                needs_render = snapshot.width > 0
                    && snapshot.height > 0
                    && (needs_render || work.redraw || probe_hit);
                needs_render |= self.pump_animation(shared, &snapshot)?;
                if !needs_render {
                    self.upload_one_preload(shared)?;
                }
                continue;
            }

            // 视口切换后没写完的瓦片按帧限流继续上传；借帧就绪唤醒推进，排队瓦片不会饿死。
            if let Some(tiles) = self.tiles.as_mut() {
                if tiles.pending_uploads() > 0 && tiles.flush_pending(&self.context, shared)? > 0 {
                    needs_render = true;
                }
            }

            if wait_result == WaitResult::Animation || wait_result == WaitResult::Deadline {
                if wait_result == WaitResult::Deadline {
                    if let Some(timer) = self.playback.as_mut().and_then(|p| p.timer.as_mut()) {
                        timer.fired();
                    }
                }
                needs_render |= self.pump_animation(shared, &snapshot)?;
                continue;
            }

            if needs_render {
                // 上传或等待帧就绪期间 UI 可能发布新选择；不为已经过期、尚未提交的选择 Present。
                // 已经提交给 DXGI 的帧无法撤回，最终最新选择仍由同一渲染线程顺序提交。
                let stale_candidate = self.selection_generation.is_some_and(|generation| {
                    (self.pending_selection_present.is_some()
                        && !shared.can_present_image_generation(generation))
                        || (self.current_companion.is_some()
                            && !shared.is_image_generation_current(generation))
                });
                if !stale_candidate
                    && self
                        .playback
                        .as_ref()
                        .is_none_or(|p| p.pending_valid(shared))
                {
                    self.draw(&snapshot, shared)?;
                }
                needs_render = false;
            }
            needs_render |= self.pump_animation(shared, &snapshot)?;
            // 图集还有排队瓦片时保留下一帧唤醒，限流之后的批次才能继续推进。
            needs_render = needs_render
                || self
                    .tiles
                    .as_ref()
                    .is_some_and(|tiles| tiles.pending_uploads() > 0);
            self.upload_one_preload(shared)?;
        }

        // SAFETY: Immediate Context 只有当前 Render Thread 一个所有者；退出时先 ClearState 释放命令引用，再释放 Render Target。
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
        self.render_target.take();
        Ok(())
    }

    fn wait_for_work(&mut self, shared: &Shared, needs_render: bool) -> Result<WaitResult> {
        let wake = HANDLE(shared.wake_event() as _);
        let mut handles = vec![wake];
        let mut targets = vec![WaitResult::Work];
        if let Some(player) = &mut self.playback {
            if let Some(ready) = player.ready() {
                handles.push(ready);
                targets.push(WaitResult::Animation);
            }
            let deadline = player.deadline();
            if let Some(timer) = &mut player.timer {
                if let Some(timer) = timer.set(self.render_thread_started, deadline)? {
                    handles.push(timer);
                    targets.push(WaitResult::Deadline);
                }
            }
        }
        let acquired = needs_render && self.render_target.is_some() && self.frame_available;
        if needs_render && self.render_target.is_some() && !acquired {
            handles.push(self.frame_latency_handle);
            targets.push(WaitResult::FrameReady);
        }

        // SAFETY: Shared 的工作事件、Player 保活的 Worker/Timer 和 DXGI 句柄均活到本次等待返回。
        // Render Thread 独占计时器和 Swap Chain，UI 在 Render join 后才释放工作事件。
        // 已取得准入时只非阻塞检查更高优先级工作/动画通知；静态空闲仍无限等待。
        // 这不是 GPU 完成 Fence，也不允许一次通知提交两帧。
        let result =
            unsafe { WaitForMultipleObjects(&handles, false, if acquired { 0 } else { INFINITE }) };
        if acquired && result == WAIT_TIMEOUT {
            return Ok(WaitResult::FrameReady);
        }
        let target = targets
            .get(result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize)
            .copied()
            .ok_or_else(|| {
                anyhow!(Error::from_thread()).context("等待渲染事件、动画或帧就绪失败")
            })?;
        if target == WaitResult::FrameReady {
            self.frame_available = true;
        }
        Ok(target)
    }

    fn resize_resources(
        &mut self,
        width: u32,
        height: u32,
        record_resize: bool,
        shared: &Shared,
    ) -> Result<()> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let started = Instant::now();
        // SAFETY: 当前 Render Thread 独占 Immediate Context。调用 ResizeBuffers 前清除并提交上下文，解除旧 Back Buffer 的绑定。
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
        self.render_target.take();

        if self.width != 0 || self.height != 0 {
            // SAFETY: 调用前已释放旧 Render Target 并清空 Immediate Context，解除旧 Back Buffer 引用。
            // SAFETY: Swap Chain 只由当前 Render Thread 使用，尺寸来自仍有效窗口的客户区状态。
            unsafe {
                // 复用创建时协商的 Flags，保证 WAITABLE 与 ALLOW_TEARING 在 resize 后不丢失。
                self.swap_chain.ResizeBuffers(
                    0,
                    width,
                    height,
                    DXGI_FORMAT_UNKNOWN,
                    self.swap_chain_flags,
                )
            }
            .context("调整 DXGI Swap Chain 缓冲区失败")?;
        }

        let back_buffer: ID3D11Texture2D =
            // SAFETY: Swap Chain 由当前线程持有，索引 0 位于双缓冲范围内；windows-rs 检查并包装返回的 COM 接口。
            unsafe { self.swap_chain.GetBuffer(0) }.context("获取 Swap Chain Back Buffer 失败")?;
        let mut render_target = None;
        // SAFETY: `back_buffer` 是有效的 Swap Chain 纹理，输出槽在调用期间有效；返回的 COM View 保留到下次 Resize 或关闭。
        unsafe {
            self.device
                .CreateRenderTargetView(&back_buffer, None, Some(&mut render_target))
        }
        .context("创建 Render Target View 失败")?;
        self.render_target = Some(render_target.context("D3D11 未返回 Render Target View")?);
        self.width = width;
        self.height = height;
        // SAFETY: 单元素 Viewport 切片在调用期间保持有效，Immediate Context 只由当前 Render Thread 使用。
        unsafe {
            self.context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
        }
        if record_resize {
            shared.record(Metric::Resize, started.elapsed());
        }
        Ok(())
    }

    // 保留独立的绘制边界，专项可以在 Present 前回读真实 Render Target，
    // 验证可见像素，而不把成功提交误当成几何正确性。
    fn draw_content(&self, snapshot: &RenderSnapshot) -> Result<()> {
        if snapshot.width == 0 || snapshot.height == 0 {
            return Ok(());
        }
        let Some(render_target) = self.render_target.as_ref() else {
            bail!("渲染目标尚未创建");
        };

        // SAFETY: Renderer 持有该 Render Target，Immediate Context 仅由当前 Render Thread 使用。
        unsafe {
            self.context
                .ClearRenderTargetView(render_target, &CHECKER_CLEAR);
        }
        let tiles = self.tiles.as_ref().filter(|tiles| tiles.active());

        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: snapshot.width as f32,
            Height: snapshot.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        // SAFETY: Renderer 持有绑定的 COM 接口；Viewport 和 Render Target 切片在调用期间有效。
        // Immediate Context 和 Swap Chain 只由当前 Render Thread 使用。
        unsafe {
            self.context
                .OMSetRenderTargets(Some(&[Some(render_target.clone())]), None);
            self.context.RSSetViewports(Some(&[viewport]));
            self.context.RSSetState(&self.rasterizer);
            self.context.OMSetBlendState(&self.blend, None, u32::MAX);
            self.context
                .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            // 客户区铺满屏幕空间棋盘，空窗和图片透明区都可见；仅在格宽变化时更新 16 字节标量缓冲。
            let cell_px = snapshot.checker_cell_px.clamp(
                crate::checker::CHECKER_MIN_CELL_PX,
                crate::checker::CHECKER_MAX_CELL_PX,
            );
            if self.uploaded_checker_cell_px.get() != cell_px {
                let params = CheckerParams {
                    cell_px: cell_px as f32,
                    _pad: [0.0; 3],
                };
                self.context.UpdateSubresource(
                    &self.checker_params_buffer,
                    0,
                    None,
                    (&raw const params).cast(),
                    0,
                    0,
                );
                self.uploaded_checker_cell_px.set(cell_px);
            }
            self.context
                .VSSetShader(&self.background_vertex_shader, None);
            self.context
                .PSSetShader(&self.background_pixel_shader, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.checker_params_buffer.clone())]));
            self.context.Draw(3, 0);
        }
        if let Some(tiles) = tiles {
            tiles.draw(&self.context, snapshot);
        } else if let Some(key) = self.current_image.as_ref() {
            let (srv, _, _, _) = self
                .image_cache
                .get(key)
                .context("当前图片纹理不在 GPU 缓存中")?;
            let srv = self
                .animation_gpu
                .view(key, self.selection_generation)
                .unwrap_or_else(|| srv.clone());
            let companion = self
                .current_companion
                .as_ref()
                .filter(|key| snapshot.companion_image.as_ref() == Some(*key))
                .and_then(|key| self.image_cache.get(key));
            let dimensions = companion.map_or(self.current_dimensions, |(_, _, w, h)| {
                spread_size(self.current_dimensions, (*w, *h), snapshot.spread_gap_px)
            });
            let Some(view) = ViewTransform::oriented(
                dimensions,
                (snapshot.width, snapshot.height),
                snapshot.view_mode,
                snapshot.zoom,
                snapshot.pan,
                snapshot.orientation,
            ) else {
                return Ok(());
            };
            if let Some((second, _, w, h)) = companion {
                let first_width = spread_page_width(self.current_dimensions, dimensions.1);
                let second_width = spread_page_width((*w, *h), dimensions.1);
                self.draw_page(
                    snapshot,
                    srv,
                    view.page_quad(first_width, snapshot.spread_rtl),
                );
                self.draw_page(
                    snapshot,
                    second.clone(),
                    view.page_quad(second_width, !snapshot.spread_rtl),
                );
            } else {
                self.draw_page(snapshot, srv, view.quad());
            }
        }
        Ok(())
    }

    fn draw_page(
        &self,
        snapshot: &RenderSnapshot,
        srv: ID3D11ShaderResourceView,
        quad: Option<[[f32; 4]; 2]>,
    ) {
        // 平移后任意一页都可能完全在视口外，另一页仍要独立提交。
        let Some([destination, tile_uv]) = quad else {
            return;
        };
        // 90°/270° 时 uv.x 随屏幕 y 变化，shader 对调 UV 轴，屏幕坐标仍用原轴序。
        let constants = QuadConstants {
            destination,
            tile_uv,
            swap_uv: [u32::from(snapshot.orientation.swaps_axes()), 0, 0, 0],
        };
        // SAFETY: Renderer 持有所有绑定的 COM 接口；SRV/Sampler 切片覆盖调用期间。
        // QuadConstants 是 48 字节的 repr(C) 结构，和缓冲大小同源，UpdateSubresource 返回前完成复制。
        unsafe {
            self.context.VSSetShader(&self.vertex_shader, None);
            self.context.PSSetShader(&self.pixel_shader, None);
            self.context.PSSetShaderResources(0, Some(&[Some(srv)]));
            self.context.PSSetSamplers(
                0,
                Some(&[Some(if snapshot.nearest {
                    self.point_sampler.clone()
                } else {
                    self.sampler.clone()
                })]),
            );
            self.context.UpdateSubresource(
                &self.quad_constants,
                0,
                None,
                (&constants as *const QuadConstants).cast(),
                0,
                0,
            );
            self.context
                .VSSetConstantBuffers(0, Some(&[Some(self.quad_constants.clone())]));
            self.context.Draw(6, 0);
        }
    }

    /// 回读当前 Render Target 的可见像素。探针用它验证“画上去的到底是什么”，而不是 Present 是否成功。
    #[cfg(test)]
    fn target_pixels(&self) -> Result<Vec<u8>> {
        // SAFETY: Render Target 由本 Renderer 持有；引用在只读 staging 复制结束前保持有效。
        let source: ID3D11Texture2D =
            unsafe { self.render_target.as_ref().unwrap().GetResource() }?.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: source 存活；desc 指向本栈帧可写结构。
        unsafe { source.GetDesc(&mut desc) };
        desc.Usage = windows::Win32::Graphics::Direct3D11::D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = windows::Win32::Graphics::Direct3D11::D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        // SAFETY: 沿用 Render Target 的尺寸/格式，测试只创建小缓冲，无初始指针。
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging)) }?;
        let staging = staging.context("缺少几何回读 staging")?;
        let mut mapped = windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: 同一线程独占 Context；Map(READ) 等待复制完成，不以 Present 或帧延迟事件代替同步。
        unsafe {
            self.context.CopyResource(&staging, &source);
            self.context.Map(
                &staging,
                0,
                windows::Win32::Graphics::Direct3D11::D3D11_MAP_READ,
                0,
                Some(&mut mapped),
            )?;
        }
        let mut bytes = Vec::new();
        for y in 0..desc.Height as usize {
            // SAFETY: Map 已成功，行数/宽度来自同一纹理；RowPitch 保证有效行容量，借用不越过 Unmap。
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts(
                    (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                    desc.Width as usize * 4,
                )
            });
        }
        // SAFETY: 所有行切片均已复制并结束借用，配对成功的 Map。
        unsafe { self.context.Unmap(&staging, 0) };
        Ok(bytes)
    }

    fn draw(&mut self, snapshot: &RenderSnapshot, shared: &Shared) -> Result<()> {
        if snapshot.width == 0 || snapshot.height == 0 {
            return Ok(());
        }
        let started = Instant::now();
        self.draw_content(snapshot)?;
        if !self.first_present_reported {
            crate::diagnostics::cold_start_mark("content_drawn");
        }
        shared.record(Metric::RenderCommands, started.elapsed());

        if !self.first_present_reported {
            crate::diagnostics::cold_start_mark("present_call_start");
        }
        let present_started = Instant::now();
        // 连续平移手势判定见 pan_gesture_active。tearing_supported 为假时永不带
        // ALLOW_TEARING，Present 语义与改动前完全一致。
        let in_pan_gesture = pan_gesture_active(
            self.tearing_supported,
            self.last_motion_present,
            snapshot.sequence,
            snapshot.pan,
            present_started,
        );
        let (sync_interval, present_flags) = if in_pan_gesture {
            (0, DXGI_PRESENT_ALLOW_TEARING)
        } else {
            (1, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0))
        };
        // SAFETY: 当前 Render Thread 独占 Swap Chain；UI 收到渲染线程完成消息前会保持 HWND 有效。
        // ALLOW_TEARING 只在 tearing_supported（Swap Chain 创建时带 ALLOW_TEARING）时传入，
        // 否则该标志会触发 DXGI_ERROR_INVALID_CALL。
        let present_status = unsafe { self.swap_chain.Present(sync_interval, present_flags) };
        if !self.first_present_reported {
            crate::diagnostics::cold_start_mark("present_returned");
        }
        self.frame_available = false;
        // 每次内容 Present 都记录 (sequence, pan, 时刻)，下一次据此判断"相邻两帧 pan 是否
        // 变化且间隔够短"。平移停止后不再有 Present，最后记录的 pan 保持不变；下一次离散
        // 变化（缩放/切图）pan 未变即判为手势外，自然回到 vsync。
        self.last_motion_present = Some((snapshot.sequence, snapshot.pan, present_started));
        if present_status.is_err() {
            let present_error = Error::from_hresult(present_status);
            // SAFETY: Present 返回失败后 Renderer 仍持有 Device，因此可查询设备移除原因；此调用不接收外部内存。
            let device_reason = unsafe { self.device.GetDeviceRemovedReason() };
            return Err(anyhow!(
                "Present 失败：{present_error}; DeviceRemovedReason：{}",
                device_reason
                    .err()
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "设备未报告移除原因".to_owned())
            ));
        }
        if let Some(tiles) = self.tiles.as_mut() {
            tiles.presented(shared);
        }
        if !self.first_present_reported {
            shared.record(Metric::FirstPresent, self.render_thread_started.elapsed());
        }
        shared.record(Metric::Present, present_started.elapsed());
        if let Some(generation) = self
            .selection_generation
            .filter(|generation| Some(*generation) != self.presented_generation)
        {
            self.poster_presented_at = Some(Instant::now());
            shared.record_presented_generation(generation);
            self.presented_generation = Some(generation);
        }
        if let Some(player) = &mut self.playback {
            player.presented(self.render_thread_started, shared);
        }
        if self.current_image.is_some() && !self.first_image_present_reported {
            shared.record(Metric::ImageFirstPresent, snapshot.requested_at.elapsed());
            self.first_image_present_reported = true;
            // 冷启动探针终点：首帧图片的 Present 调用已返回。写出时间线后请求退出，
            // 让外部脚本按"一次启动一个样本"重复采样；探针关闭时这里只剩一次空判断。
            crate::diagnostics::cold_start_mark("first_image_present");
            if crate::diagnostics::cold_start_active() {
                let _ = crate::diagnostics::cold_start_dump();
                shared.request_shutdown();
            }
        }
        if !self.first_present_reported {
            crate::diagnostics::cold_start_mark("first_blank_present");
            println!(
                "First Present call returned successfully; display timing is not measured here."
            );
            crate::diagnostics::cold_start_mark("startup_log_done");
            self.first_present_reported = true;
        }
        if let Some((requested_at, gpu_cache_hit, cpu_cache_hit)) =
            self.pending_selection_present.take()
        {
            if cpu_cache_hit {
                shared.record(Metric::CurrentCpuHitToPresent, requested_at.elapsed());
            }
            shared.record(
                if gpu_cache_hit {
                    Metric::CurrentGpuHitToPresent
                } else {
                    Metric::CurrentGpuMissToPresent
                },
                requested_at.elapsed(),
            );
        }
        Ok(())
    }

    /// 进入对开时立即收回旧的预载额度。封面和宽跨页也受此限制，不能等副页上传才收回。
    fn sync_spread_cache(&mut self, snapshot: &RenderSnapshot, shared: &Shared) {
        if self.current_companion.is_some()
            && (!snapshot.spread_enabled || self.current_companion != snapshot.companion_image)
        {
            // SAFETY: 仅渲染线程使用 Immediate Context。撤掉上一帧的 SRV，避免副页已被缓存
            // 淘汰后仍由像素着色器槽 0 持有。下一次绘制会按当前页重新绑定。
            unsafe { self.context.PSSetShaderResources(0, Some(&[None])) };
            self.current_companion = None;
        }
        let budget = if snapshot.spread_enabled {
            SPREAD_GPU_BYTES
        } else {
            ImageBudget::default().gpu_cache_bytes
        };
        if self.gpu_cache_budget != budget {
            self.gpu_cache_budget = budget;
            self.evict_gpu_cache();
            shared.set_gpu_cache_bytes(self.gpu_cache_bytes + self.animation_gpu.bytes());
        }
    }

    fn upload_companion(
        &mut self,
        generation: u64,
        image: Arc<DecodedImage>,
        snapshot: &RenderSnapshot,
        shared: &Shared,
    ) -> Result<()> {
        if !snapshot.spread_enabled
            || self.selection_generation != Some(generation)
            || !shared.is_image_generation_current(generation)
            || self.current_image.is_none()
            || snapshot.companion_image.as_ref() != Some(&image.source)
        {
            return Ok(());
        }
        // 上传和淘汰共用预载路径，但先固定副页。命中现有纹理时也要检查两页合计的开销。
        let key = image.source.clone();
        self.current_companion = Some(key.clone());
        let result = self.upload_image(image, false, shared);
        if let Err(error) = &result {
            // SAFETY: 当前渲染线程仍持有 Device，设备移除交回外层错误处理。
            if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                return result;
            }
            eprintln!("Skipping GPU companion: {error:#}");
        }
        if result.is_err()
            || self.gpu_cache_bytes + self.animation_gpu.bytes() > self.gpu_cache_budget
        {
            self.current_companion = None;
            self.evict_gpu_cache();
            shared.set_gpu_cache_bytes(self.gpu_cache_bytes + self.animation_gpu.bytes());
            shared.reject_companion(generation, &key);
        }
        Ok(())
    }

    fn upload_image(
        &mut self,
        image: Arc<DecodedImage>,
        current: bool,
        shared: &Shared,
    ) -> Result<()> {
        if current {
            self.current_companion = None;
        }
        if self.image_cache.contains_key(&image.source) {
            shared.increment(crate::diagnostics::Counter::GpuCacheHit);
            shared.increment(if current {
                crate::diagnostics::Counter::GpuCurrentHit
            } else {
                crate::diagnostics::Counter::GpuPreloadHit
            });
            if current {
                self.current_image = Some(image.source.clone());
                self.current_dimensions = (image.width, image.height);
                self.evict_gpu_cache();
                shared.set_gpu_cache_bytes(self.gpu_cache_bytes + self.animation_gpu.bytes());
            }
            self.touch_gpu(&image.source);
            return Ok(());
        }
        shared.increment(crate::diagnostics::Counter::GpuCacheMiss);
        shared.increment(if current {
            crate::diagnostics::Counter::GpuCurrentMiss
        } else {
            crate::diagnostics::Counter::GpuPreloadMiss
        });
        if image.format != PixelFormat::Bgra8Premultiplied {
            bail!("Renderer 收到不支持的像素格式");
        }
        let started = Instant::now();
        let byte_cost = u64::from(image.stride) * u64::from(image.height);
        self.animation_gpu.collect(&self.context)?;
        self.evict_gpu_cache_for(byte_cost);
        let needed = byte_cost.saturating_add(self.animation_gpu.bytes());
        if current
            && self.gpu_cache_budget <= SPREAD_GPU_BYTES
            && needed <= self.gpu_cache_budget
            && needed.saturating_add(self.gpu_cache_bytes) > self.gpu_cache_budget
        {
            // 两张大页可能各自能单独显示，却不能让新旧主图同时常驻。
            // 此时前一帧已在交换链里，先解除旧图引用再上传。副页和预载均不能走此分支。
            self.current_image = None;
            self.current_dimensions = (0, 0);
            self.selection_generation = None;
            // SAFETY: 渲染线程独占 Context，槽 0 对应上次绘制的纹理，空引用切片只在调用时使用。
            unsafe { self.context.PSSetShaderResources(0, Some(&[None])) };
            self.evict_gpu_cache_for(byte_cost);
            shared.set_gpu_cache_bytes(self.gpu_cache_bytes + self.animation_gpu.bytes());
        }
        anyhow::ensure!(
            byte_cost
                .saturating_add(self.gpu_cache_bytes)
                .saturating_add(self.animation_gpu.bytes())
                <= self.gpu_cache_budget,
            "GPU 共享缓存额度不足"
        );
        let desc = D3D11_TEXTURE2D_DESC {
            Width: image.width,
            Height: image.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: image.pixels.as_ptr().cast(),
            SysMemPitch: image.stride,
            SysMemSlicePitch: 0,
        };
        let mut texture = None;
        // SAFETY: 像素 Vec 在同步上传期间保持存活，布局已在 WIC 解码前检查；D3D11 创建调用返回后才释放 CPU 数据。
        unsafe {
            self.device
                .CreateTexture2D(&desc, Some(&data), Some(&mut texture))
        }
        .context("创建图片 GPU Texture 失败")?;
        let texture = texture.context("D3D11 未返回图片 Texture")?;
        let mut view = None;
        // SAFETY: 创建 SRV 时仍持有 Texture，输出槽有效；成功返回的 COM 引用转由 GPU 缓存持有。
        unsafe {
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut view))
        }
        .context("创建图片 Shader Resource View 失败")?;
        let view = view.context("D3D11 未返回图片 Shader Resource View")?;
        let key = image.source.clone();
        self.image_cache
            .insert(key.clone(), (view, byte_cost, image.width, image.height));
        // 缓存从此可能命中；UI 依据该单向标记决定是否还要为下一张图付一次探测往返。
        shared.mark_gpu_cache_warm();
        if let Some(poster) = image.animation_poster {
            self.animation_posters.insert(key.clone(), poster);
        }
        self.image_lru.push_back(key.clone());
        self.gpu_cache_bytes = self.gpu_cache_bytes.saturating_add(byte_cost);
        if current {
            self.current_image = Some(key);
            self.current_dimensions = (image.width, image.height);
        }
        self.evict_gpu_cache();
        shared.set_gpu_cache_bytes(self.gpu_cache_bytes + self.animation_gpu.bytes());
        shared.record(Metric::ImageTextureUpload, started.elapsed());
        Ok(())
    }

    /// 每次最多上传一个预加载纹理；当前帧先 Present，随后再服务其余预加载。
    fn upload_one_preload(&mut self, shared: &Shared) -> Result<()> {
        if let Some(image) = self.pending_preloads.pop_front() {
            if let Err(error) = self.upload_image(image, false, shared) {
                // SAFETY: 仍持有本线程 Device；设备移除不吞掉，资源预算不足只放弃这次预加载。
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    return Err(error);
                }
                eprintln!("Skipping GPU preload: {error:#}");
            }
            if !self.pending_preloads.is_empty() {
                shared.wake_render_thread();
            }
        }
        Ok(())
    }

    fn touch_gpu(&mut self, key: &SourceIdentity) {
        self.image_lru.retain(|item| item != key);
        self.image_lru.push_back(key.clone());
    }

    fn evict_gpu_cache(&mut self) {
        self.evict_gpu_cache_for(0);
    }

    fn evict_gpu_cache_for(&mut self, additional: u64) {
        // 主图和副页都可能固定在队列里。最多检查一圈，无法满足的申请由上传方拒绝。
        for _ in 0..self.image_lru.len() {
            if self
                .gpu_cache_bytes
                .saturating_add(self.animation_gpu.bytes())
                .saturating_add(additional)
                <= self.gpu_cache_budget
            {
                break;
            }
            let Some(key) = self.image_lru.pop_front() else {
                break;
            };
            if self.current_image.as_ref() == Some(&key)
                || self.current_companion.as_ref() == Some(&key)
            {
                self.image_lru.push_back(key);
                continue;
            }
            if let Some((_, cost, _, _)) = self.image_cache.remove(&key) {
                self.animation_posters.remove(&key);
                self.gpu_cache_bytes = self.gpu_cache_bytes.saturating_sub(cost);
            }
        }
    }
}

/// GPU 探测快路径那次 `continue` 会连带跳过的本帧工作。八个字段与 `Renderer::run` 尾部的六件事
/// 一一对应（resize、`tiles.pump`、companion 上传、`needs_render` 合并、动画泵、预加载槽），
/// 用具名字段而不是一个 bool，是为了让"漏计哪一件"在代码里就能看出来。
#[derive(Clone, Copy, Debug)]
struct ProbeFrameWork {
    /// 本批次快照的视口宽高。零视口（窗口最小化或尚无图片）时尾部既不会 resize 也不会 Present，
    /// 跳过它不丢画面，因此不算"本帧仍需渲染"。
    viewport: (u32, u32),
    /// Swap Chain 当前绑定的尺寸，用来判定尾部那次 resize 是否真的会发生。
    surface: (u32, u32),
    /// 进入本帧时携带的重绘意图；尾部把它与 `redraw` 合并后决定是否提交这一帧。
    needs_render: bool,
    redraw: bool,
    companion: bool,
    tiles: bool,
    playback: bool,
    queued_preloads: usize,
}

impl ProbeFrameWork {
    /// 这次拒绝是否会把本帧的渲染工作一起跳过——也就是台账担心的"吞帧"是否真的发生。
    fn skips_render_work(self) -> bool {
        let (width, height) = self.viewport;
        width > 0
            && height > 0
            && (self.needs_render
                || self.redraw
                || (width, height) != self.surface
                || self.tiles
                || self.companion
                || self.playback
                || self.queued_preloads > 0)
    }
}

/// 注入开关：让 GPU 探测快路径的代际认领人为失败，用来证明拒绝分支的计数器真的有牙。
/// 它只在 `cfg(test)` 构建里存在，正式 `cargo build --release` 产物里没有这个开关。置位有两条
/// 途径，分别服务两类取证：进程内原子量给单元用例，环境变量给独立桌面上跑的 Release 窗口探针
/// （命令行即可开关，取证不必改代码）。
#[cfg(test)]
pub(crate) static PROBE_CLAIM_FORCE_REJECT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
fn probe_claim_injected() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    static FROM_ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    PROBE_CLAIM_FORCE_REJECT.load(Relaxed)
        || *FROM_ENV.get_or_init(|| {
            matches!(
                std::env::var("PIXSTRIDE_TEST_PROBE_CLAIM_REJECT").as_deref(),
                Ok("1") | Ok("true")
            )
        })
}

/// 本帧是否被要求人为拒绝。生产构建恒为 false，`claim_probe_generation` 里那次短路随之被优化掉；
/// 注入只留这一处实现，取证用例与探针走的就是同一个判断。
fn probe_claim_injection() -> bool {
    #[cfg(test)]
    {
        probe_claim_injected()
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// GPU 探测快路径的代际认领，同时给台账 P1-LIVENESS 供数。三个计数器各管一个问句：
///
/// - `GpuProbeClaimAttempt`：这条快路径本轮走到过几次（分母）。
/// - `GpuProbeClaimRejected`：那次 `continue` 真的被执行了几次（不论本帧有没有活）。
/// - `GpuProbeClaimRejectedWithWork`：其中本帧尾部确实还有渲染工作、因而可能被连带跳过的次数。
///
/// 于是探针报告里的 0 只剩三种读法，且彼此可区分：分母为 0 = 本轮没走到这条快路径；分母非 0 而
/// 两个分子为 0 = 走到了、认领从未失败；`Rejected` 非 0 而 `...WithWork` 为 0 = 失败过，但都落在
/// 零视口或本无待办的帧上，不构成吞帧。任何一种都不需要"计数器没接上"这种解释——注入正对照会把
/// 分母与 `Rejected` 一起顶起来（实测：`PIXSTRIDE_TEST_PROBE_CLAIM_REJECT=1` 跑翻图探针，
/// 30 次尝试全部落进 `Rejected`），`...WithWork` 则由单元用例与全屏探针证明它会跟着走。
///
/// 注入命中时不调用真实的 `claim_image_generation`，免得把 `accepted_image_generation` 水位抬上去；
/// 注入必须与被真实判据拒掉时留下的状态完全一致，否则它测的是另一条路径。
fn claim_probe_generation(shared: &Shared, generation: u64, frame: ProbeFrameWork) -> bool {
    shared.increment(crate::diagnostics::Counter::GpuProbeClaimAttempt);
    let claimed = !probe_claim_injection() && shared.claim_image_generation(generation);
    if !claimed {
        shared.increment(crate::diagnostics::Counter::GpuProbeClaimRejected);
        if frame.skips_render_work() {
            shared.increment(crate::diagnostics::Counter::GpuProbeClaimRejectedWithWork);
        }
    }
    claimed
}

#[cfg(test)]
fn fit_viewport(
    image_width: u32,
    image_height: u32,
    window_width: u32,
    window_height: u32,
    mode: ViewMode,
) -> (f32, f32) {
    let view = ViewTransform::new(
        (image_width, image_height),
        (window_width, window_height),
        mode,
        1.0,
        (0.0, 0.0),
    );
    view.map_or((0.0, 0.0), |v| {
        (
            (f64::from(image_width) * v.scale) as f32,
            (f64::from(image_height) * v.scale) as f32,
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitResult {
    Work,
    FrameReady,
    Animation,
    Deadline,
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if let Some(mut player) = self.playback.take() {
            player.cancel();
            player.worker.shutdown();
            let usage = player.worker.memory_usage();
            let state = player.worker.snapshot();
            if state.worker_started {
                println!(
                    "Animation CPU peak={} current={} credits={} credit_peak={} queued={} produced={} metadata_present={}; GPU payload peak={} current={} (retired resources remain charged)",
                    usage.animation_peak,
                    usage.animation,
                    state.credits,
                    state.credit_peak,
                    state.queued,
                    state.produced,
                    state.metadata.is_some(),
                    self.animation_gpu.peak,
                    self.animation_gpu.bytes()
                );
            }
            if let Some(owner) = &self.animation_owner {
                owner.retire_animation_worker(player.worker);
            }
        }
        // SAFETY: 全部 Context/GPU 资源仍在其所属 Render Thread；先解除绑定，再由字段析构释放 COM。
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }
}

fn create_device() -> Result<(
    ID3D11Device,
    D3D_FEATURE_LEVEL,
    ID3D11DeviceContext,
    D3D_DRIVER_TYPE,
)> {
    match create_device_with_driver(D3D_DRIVER_TYPE_HARDWARE) {
        Ok((device, level, context)) => Ok((device, level, context, D3D_DRIVER_TYPE_HARDWARE)),
        Err(hardware_error) => create_device_with_driver(D3D_DRIVER_TYPE_WARP)
            .map(|(device, level, context)| (device, level, context, D3D_DRIVER_TYPE_WARP))
            .map_err(|warp_error| {
                anyhow!("硬件 D3D11 初始化失败：{hardware_error:#}; WARP 回退失败：{warp_error:#}")
            }),
    }
}

fn driver_type_name(driver_type: D3D_DRIVER_TYPE) -> &'static str {
    if driver_type == D3D_DRIVER_TYPE_WARP {
        "WARP"
    } else {
        "hardware"
    }
}

fn adapter_name(adapter: &IDXGIAdapter) -> Result<String> {
    // SAFETY: `adapter` 是持有中的有效 IDXGIAdapter COM 引用；GetDesc 将描述写入其返回的值类型结构体。
    let desc = unsafe { adapter.GetDesc() }.context("读取 DXGI Adapter 名称失败")?;
    let end = desc
        .Description
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(desc.Description.len());
    Ok(String::from_utf16_lossy(&desc.Description[..end]))
}

fn create_device_with_driver(
    driver: windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE,
) -> Result<(ID3D11Device, D3D_FEATURE_LEVEL, ID3D11DeviceContext)> {
    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    // SAFETY: 调用不接收调用方的输出缓冲区；windows-rs 通过输出槽返回由包装器持有的 COM 接口。Device 和 Immediate Context
    // 在最终所有者 Render Thread 上创建。
    let mut device = None;
    let mut feature_level = D3D_FEATURE_LEVEL(0);
    let mut context = None;
    // SAFETY: Adapter 为 None 表示使用默认适配器，Software 为 HMODULE::default()；输出指针指向有效栈槽。
    // SAFETY: Feature Level 切片在调用期间有效，返回的 COM 接口由当前 Render Thread 立即接管。
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut feature_level),
            Some(&mut context),
        )
    }
    .context("D3D11CreateDevice 调用失败")?;
    let device = device.context("D3D11CreateDevice 未返回 Device")?;
    let context = context.context("D3D11CreateDevice 未返回 Immediate Context")?;
    Ok((device, feature_level, context))
}

pub(super) fn create_sampler(device: &ID3D11Device) -> Result<ID3D11SamplerState> {
    let desc = windows::Win32::Graphics::Direct3D11::D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    };
    let mut sampler = None;
    // SAFETY: `desc` 已完整初始化，输出槽在调用期间有效；返回的 COM 引用转由 Renderer 持有。
    unsafe { device.CreateSamplerState(&desc, Some(&mut sampler)) }
        .context("创建线性采样器失败")?;
    sampler.context("D3D11 未返回 Sampler State")
}

/// 最近邻采样器：与 `create_sampler` 只差 Filter 一项，寻址、Mip 与边框色全部保持一致，
/// 因此 N 键切换出来的画面差异只可能来自取样方式，而不是别的采样参数。
pub(super) fn create_point_sampler(device: &ID3D11Device) -> Result<ID3D11SamplerState> {
    let desc = windows::Win32::Graphics::Direct3D11::D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D11_COMPARISON_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    };
    let mut sampler = None;
    // SAFETY: `desc` 已完整初始化，输出槽在调用期间有效；返回的 COM 引用转由 Renderer 持有。
    unsafe { device.CreateSamplerState(&desc, Some(&mut sampler)) }
        .context("创建最近邻采样器失败")?;
    sampler.context("D3D11 未返回最近邻 Sampler State")
}

fn create_alpha_blend(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: D3D11_BLEND_ONE,
        DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: D3D11_BLEND_ONE,
        DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let mut blend = None;
    // SAFETY: 描述结构体已初始化，只有 RenderTarget[0] 启用标准 premultiplied alpha 混合；输出槽在调用期间有效。
    unsafe { device.CreateBlendState(&desc, Some(&mut blend)) }
        .context("创建透明图片混合状态失败")?;
    blend.context("D3D11 未返回 Blend State")
}

fn create_rasterizer(device: &ID3D11Device) -> Result<ID3D11RasterizerState> {
    let desc = D3D11_RASTERIZER_DESC {
        FillMode: windows::Win32::Graphics::Direct3D11::D3D11_FILL_SOLID,
        CullMode: windows::Win32::Graphics::Direct3D11::D3D11_CULL_NONE,
        FrontCounterClockwise: false.into(),
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        DepthClipEnable: true.into(),
        ScissorEnable: false.into(),
        MultisampleEnable: false.into(),
        AntialiasedLineEnable: false.into(),
    };
    let mut rasterizer = None;
    // SAFETY: `desc` 已完整初始化，输出槽在调用期间有效；函数成功后由 Renderer 持有返回的 COM 引用。
    unsafe { device.CreateRasterizerState(&desc, Some(&mut rasterizer)) }
        .context("创建 Rasterizer State 失败")?;
    rasterizer.context("D3D11 未返回 Rasterizer State")
}

#[cfg(test)]
mod tests {
    use super::fit_viewport;
    use crate::app::ViewMode;

    /// 把注入置位并在用例结束时复位到进入前的值——注入是进程级原子量，不复位会污染同进程的其它用例。
    struct InjectionGuard(bool);

    impl InjectionGuard {
        fn on() -> Self {
            use std::sync::atomic::Ordering::Relaxed;
            Self(super::PROBE_CLAIM_FORCE_REJECT.swap(true, Relaxed))
        }
    }

    impl Drop for InjectionGuard {
        fn drop(&mut self) {
            use std::sync::atomic::Ordering::Relaxed;
            super::PROBE_CLAIM_FORCE_REJECT.store(self.0, Relaxed);
        }
    }

    /// 台账 P1-LIVENESS 的正对照：注入让认领人为失败时，"被拒且本帧仍需渲染"必须立刻非零；
    /// 撤掉注入后同一调用必须重新认领成功、计数不再增长（新开一轮无注入的进程则读到 0，
    /// 那一半证据在 Release 探针回执里）。没有这条用例，计数恒 0 就分不清是分支没走到还是计数没接上。
    #[test]
    fn injected_claim_rejection_moves_the_counter_and_reverts() -> anyhow::Result<()> {
        use super::{ProbeFrameWork, claim_probe_generation};
        use crate::diagnostics::Counter;
        let (shared, _event) = crate::app::tests::test_shared()?;
        shared.resize(1280, 720);
        shared.set_image_generation(7);
        let frame = ProbeFrameWork {
            viewport: (1280, 720),
            surface: (1280, 720),
            needs_render: false,
            redraw: true,
            companion: false,
            tiles: false,
            playback: false,
            queued_preloads: 0,
        };
        // 注入关闭：这一代际必须认领成功，分母 1、两个分子 0 —— 正向那几行断言不是恒真。
        assert!(
            claim_probe_generation(&shared, 7, frame),
            "注入关闭时当前代际应能认领，否则本用例已经在测另一条路径"
        );
        assert_eq!(shared.counter(Counter::GpuProbeClaimAttempt), 1);
        assert_eq!(shared.counter(Counter::GpuProbeClaimRejected), 0);
        assert_eq!(shared.counter(Counter::GpuProbeClaimRejectedWithWork), 0);
        // 注入开启：同一次调用必须被拒，`continue` 分支与被吞掉的帧工作各自 +1。
        let guard = InjectionGuard::on();
        assert!(
            !claim_probe_generation(&shared, 7, frame),
            "注入没有让认领失败，拒绝分支与它的计数器都是死的"
        );
        assert_eq!(shared.counter(Counter::GpuProbeClaimAttempt), 2);
        assert_eq!(shared.counter(Counter::GpuProbeClaimRejected), 1);
        assert_eq!(
            shared.counter(Counter::GpuProbeClaimRejectedWithWork),
            1,
            "拒绝已发生且本帧仍需渲染，计数却没跟上"
        );
        // 注入不得留下副作用：水位没被抬高，撤掉注入后同代际照常认领，两个分子停在 1。
        drop(guard);
        assert!(
            claim_probe_generation(&shared, 7, frame),
            "注入那次被拒的调用偷偷抬了 accepted 水位"
        );
        assert_eq!(shared.counter(Counter::GpuProbeClaimRejected), 1);
        assert_eq!(shared.counter(Counter::GpuProbeClaimRejectedWithWork), 1);
        assert_eq!(shared.counter(Counter::GpuProbeClaimAttempt), 3);
        Ok(())
    }

    /// 计数挂的是"被拒"这个事实，不是注入标志：把代际真的倒退一次（生产里不该出现，
    /// 由 `app::tests::monotonic_generations_make_the_probe_claim_unrejectable` 钉住），
    /// 无注入也必须计到。
    #[test]
    fn a_real_generation_regression_is_counted_without_injection() -> anyhow::Result<()> {
        use super::{ProbeFrameWork, claim_probe_generation};
        use crate::diagnostics::Counter;
        let (shared, _event) = crate::app::tests::test_shared()?;
        shared.resize(1000, 800);
        let frame = ProbeFrameWork {
            viewport: (1000, 800),
            surface: (1000, 800),
            needs_render: true,
            redraw: false,
            companion: false,
            tiles: false,
            playback: false,
            queued_preloads: 0,
        };
        shared.set_image_generation(9);
        assert!(claim_probe_generation(&shared, 9, frame));
        shared.set_image_generation(5);
        assert!(shared.is_image_generation_current(5));
        assert!(
            !claim_probe_generation(&shared, 5, frame),
            "代际倒退后仍认领成功，说明 `accepted` 水位没有承重"
        );
        assert_eq!(shared.counter(Counter::GpuProbeClaimAttempt), 2);
        assert_eq!(shared.counter(Counter::GpuProbeClaimRejected), 1);
        assert_eq!(shared.counter(Counter::GpuProbeClaimRejectedWithWork), 1);
        // 同一个拒绝落在零视口帧上（窗口已最小化或尚无图片）：分支走到了，但那段尾部本来也不会
        // 提交画面，所以只进 `Rejected`，不进 `...WithWork`。少了这一格，分子为 0 就说不清是
        // "从未被拒"还是"被拒但没吞活"。
        let hidden = ProbeFrameWork {
            viewport: (0, 0),
            ..frame
        };
        assert!(!claim_probe_generation(&shared, 5, hidden));
        assert_eq!(shared.counter(Counter::GpuProbeClaimAttempt), 3);
        assert_eq!(shared.counter(Counter::GpuProbeClaimRejected), 2);
        assert_eq!(
            shared.counter(Counter::GpuProbeClaimRejectedWithWork),
            1,
            "零视口的拒绝不该算成被吞掉的帧工作"
        );
        Ok(())
    }

    /// "且本帧仍需渲染"这一半限定必须真的在承重：零视口那次拒绝不算吞帧，非零视口的六件事
    /// 各自单独成立时都要算。把 `skips_render_work` 写成恒真或恒假，这条用例都会红。
    #[test]
    fn only_a_frame_with_tail_work_counts_as_skipped() {
        use super::ProbeFrameWork;
        let idle = ProbeFrameWork {
            viewport: (800, 600),
            surface: (800, 600),
            needs_render: false,
            redraw: false,
            companion: false,
            tiles: false,
            playback: false,
            queued_preloads: 0,
        };
        assert!(
            !idle.skips_render_work(),
            "尾部六件事都无的帧不该算被连带跳过，否则计数会虚高"
        );
        assert!(
            ProbeFrameWork {
                needs_render: true,
                ..idle
            }
            .skips_render_work()
        );
        assert!(
            ProbeFrameWork {
                redraw: true,
                ..idle
            }
            .skips_render_work()
        );
        assert!(
            ProbeFrameWork {
                surface: (800, 599),
                ..idle
            }
            .skips_render_work(),
            "视口与 Swap Chain 尺寸不一致时尾部会 resize，被跳过就是丢画面"
        );
        assert!(
            ProbeFrameWork {
                tiles: true,
                ..idle
            }
            .skips_render_work()
        );
        assert!(
            ProbeFrameWork {
                companion: true,
                ..idle
            }
            .skips_render_work()
        );
        assert!(
            ProbeFrameWork {
                playback: true,
                ..idle
            }
            .skips_render_work()
        );
        assert!(
            ProbeFrameWork {
                queued_preloads: 1,
                ..idle
            }
            .skips_render_work()
        );
        // 零视口（最小化或尚无图片）取消以上全部：那段尾部本来也不会提交画面。
        let hidden = ProbeFrameWork {
            viewport: (0, 0),
            needs_render: true,
            redraw: true,
            companion: true,
            tiles: true,
            playback: true,
            queued_preloads: 2,
            ..idle
        };
        assert!(
            !hidden.skips_render_work(),
            "零视口下跳过尾部不会丢帧，计进分子会夸大问题"
        );
    }

    #[test]
    fn fit_and_native_viewports_preserve_image_aspect_and_pixel_size() {
        assert_eq!(
            fit_viewport(400, 200, 1000, 600, ViewMode::Fit),
            (1000.0, 500.0)
        );
        assert_eq!(
            fit_viewport(400, 200, 1000, 600, ViewMode::NativePixels),
            (400.0, 200.0)
        );
    }

    /// 连续平移撕裂 Present 的状态机：只有能力为真、相邻两帧 sequence 前进且 pan 变化、
    /// 间隔小于阈值时才判为手势；其余（能力关闭、无历史、同帧、pan 未变、间隔过长）一律 vsync。
    #[test]
    fn pan_gesture_active_requires_recent_pan_change() {
        use super::{PAN_GESTURE_GAP, pan_gesture_active};
        use std::time::Instant;
        let base = Instant::now();
        let last = (7u64, (10.0, 20.0), base);
        // 能力关闭时永不撕裂。
        assert!(!pan_gesture_active(
            false,
            Some(last),
            8,
            (11.0, 20.0),
            base + PAN_GESTURE_GAP / 2
        ));
        // 无历史 Present。
        assert!(!pan_gesture_active(true, None, 8, (11.0, 20.0), base));
        // sequence 未前进（同一帧重复）。
        assert!(!pan_gesture_active(
            true,
            Some(last),
            7,
            (11.0, 20.0),
            base + PAN_GESTURE_GAP / 2
        ));
        // pan 未变（缩放或切图）。
        assert!(!pan_gesture_active(
            true,
            Some(last),
            8,
            (10.0, 20.0),
            base + PAN_GESTURE_GAP / 2
        ));
        // 间隔达到阈值（手势已停）。
        assert!(!pan_gesture_active(
            true,
            Some(last),
            8,
            (11.0, 20.0),
            base + PAN_GESTURE_GAP
        ));
        // 唯一命中：能力真、sequence 前进、pan 变化、间隔严格小于阈值。
        assert!(pan_gesture_active(
            true,
            Some(last),
            8,
            (11.0, 20.0),
            base + PAN_GESTURE_GAP / 2
        ));
    }
    /// GPU 回读校验跨 Tile 边界与预乘 Alpha；不依赖人工观察窗口。
    /// 背景与正式路径一致，是先铺满视口的屏幕空间棋盘，再画瓦片：半透明瓦片下面的格子必须逐位命中参考公式。
    /// 第二阶段把视口平移到含 1 像素窄列的区域，验证小层瓦片写进整槽左上角后的裁剪仍然正确。
    #[test]
    #[ignore = "C3 Release GPU 回读，需要硬件或 WARP"]
    fn release_tile_gpu_readback() -> anyhow::Result<()> {
        use super::*;
        use crate::large::{
            stream::tests::{generate, root},
            worker::Request,
        };
        use windows::Win32::Graphics::Direct3D11::*;
        let root = root("readback");
        let source = root.join("own.png");
        generate(&source, 2049, 17)?;
        let (shared, _event) = crate::app::tests::test_shared()?;
        shared.set_image_generation(1);
        shared.resize(1025, 17);
        shared.set_view_mode(ViewMode::NativePixels);
        let snapshot = shared.current_snapshot();
        let (device, _, context, _) = create_device()?;
        let mut tiles = crate::renderer::tiles::Tiles::new(&device, &shared)?;
        tiles.request(Request {
            generation: 1,
            path: source,
            started: Instant::now(),
            settings: Default::default(),
        })?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 1025,
            Height: 17,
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
        let mut shader = None;
        // SAFETY: 描述完整且尺寸很小，所有输出槽均为当前栈帧上的有效 Option。
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut output))?;
            device.CreateRenderTargetView(
                output.as_ref().context("缺少输出纹理")?,
                None,
                Some(&mut target),
            )?;
            device.CreatePixelShader(PIXEL_SHADER, None, Some(&mut shader))?;
        }
        // 棋盘背景按正式绘制路径一起画上去：瓦片的半透明区必须露出屏幕空间格子，而不是探针自造的纯色。
        // 与正式路径一样只需要两个 shader：公式里没有视图量，因此不建常量缓冲。
        let mut background_vs = None;
        let mut background_ps = None;
        // SAFETY: 两个对象都由本测试线程创建并在调用结束前保持存活。
        unsafe {
            device.CreateVertexShader(FULLSCREEN_VERTEX_SHADER, None, Some(&mut background_vs))?;
            device.CreatePixelShader(CHECKER_PIXEL_SHADER, None, Some(&mut background_ps))?;
        }
        let background_vs = background_vs.context("缺少全屏背景 Vertex Shader")?;
        let background_ps = background_ps.context("缺少棋盘 Pixel Shader")?;
        let target: ID3D11RenderTargetView = target.context("缺少渲染目标")?;
        let output: ID3D11Texture2D = output.context("缺少输出纹理")?;
        let sampler = create_sampler(&device)?;
        let blend = create_alpha_blend(&device)?;
        let rasterizer = create_rasterizer(&device)?;
        // SAFETY: Context 和所有绑定资源由测试当前线程独占，数组在调用期间有效。
        unsafe {
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.ClearRenderTargetView(&target, &CHECKER_CLEAR);
            context.OMSetBlendState(&blend, None, u32::MAX);
            context.RSSetState(&rasterizer);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.PSSetShader(shader.as_ref().context("缺少 Pixel Shader")?, None);
            context.PSSetSamplers(0, Some(&[Some(sampler)]));
        }
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..desc
        };
        let mut staging = None;
        // SAFETY: staging 与输出纹理尺寸/格式相同；只由当前测试线程复制和映射。
        unsafe {
            device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
        }
        let staging: ID3D11Texture2D = staging.context("缺少回读纹理")?;
        // 先把该视口需要的瓦片全部写进图集，再清屏重画并逐像素比对；base 是当前视口最左列的原图列号
        //（NativePixels、图像 2049×17、客户区 1025×17、scale 恒为 1，因此 base 就是视图偏移的相反数）。
        // 棋盘不需要任何视图入参：回读期望只由屏幕坐标决定，所以这里没有相位可传。
        let verify_view = |tiles: &mut crate::renderer::tiles::Tiles,
                           view: &RenderSnapshot,
                           base: usize|
         -> anyhow::Result<(usize, usize)> {
            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: 1025.0,
                Height: 17.0,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            loop {
                tiles.pump(&device, &context, &shared, view)?;
                if tiles.complete() {
                    break;
                }
                anyhow::ensure!(Instant::now() < deadline, "Tile GPU 回读等待超时");
                // SAFETY: 测试持有 wake event 到 Tiles 退出；短超时仅用于测试期限，不是正式渲染循环。
                unsafe {
                    windows::Win32::System::Threading::WaitForSingleObject(
                        HANDLE(shared.wake_event() as _),
                        10,
                    );
                }
            }
            // SAFETY: 两个 shader 与 Viewport 由本测试线程持有且在调用期间有效；Draw 在返回前提交。
            unsafe {
                context.RSSetViewports(Some(&[viewport]));
                context.ClearRenderTargetView(&target, &CHECKER_CLEAR);
                context.VSSetShader(&background_vs, None);
                context.PSSetShader(&background_ps, None);
                context.Draw(3, 0);
            }
            tiles.draw(&context, view);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: CopyResource 提交后 Map(READ) 等待 GPU 完成，返回的内存活到配对 Unmap。
            unsafe {
                context.CopyResource(&staging, &output);
                context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            }
            let result = (|| -> anyhow::Result<(usize, usize)> {
                let mut light = 0usize;
                for y in 0..17usize {
                    for x in 0..1025usize {
                        let ox = x + base;
                        let alpha = if (ox + y) % 3 == 0 { 128u32 } else { 255 };
                        let src = [(ox % 256) as u32, y as u32, ((ox + y) % 256) as u32];
                        // SAFETY: x/y 严格小于已映射尺寸，RowPitch 由 D3D11 返回，读取 4 字节不会越过当前行。
                        let actual = unsafe {
                            std::slice::from_raw_parts(
                                (mapped.pData as *const u8)
                                    .add(y * mapped.RowPitch as usize + x * 4),
                                4,
                            )
                        };
                        let cell = crate::checker::byte_at(x as f32 + 0.5, y as f32 + 0.5);
                        light += usize::from(cell == crate::checker::CHECKER_LIGHT_BYTE);
                        // 混合按 0-255 计：premult + 背景字节 × (1 - alpha/255)，与旧探针的 25.5/51/76.5 同尺度。
                        let background = f32::from(cell);
                        for c in 0..3 {
                            let premult = (src[c] * alpha + 127) / 255;
                            // 三通道共用同一档棋盘灰阶；alpha 为 255 时背景不参与，仍要求逐位命中源像素。
                            let expected = (premult as f32
                                + background * (1.0 - alpha as f32 / 255.0))
                                .round() as i16;
                            anyhow::ensure!(
                                (i16::from(actual[c]) - expected).abs() <= 2,
                                "GPU 像素不符 x={x},y={y},c={c}: actual={},expected={expected}",
                                actual[c]
                            );
                        }
                        anyhow::ensure!(actual[3] == 255, "输出 Alpha 不符");
                    }
                }
                Ok((1025 * 17, light))
            })();
            // SAFETY: Map 已成功，且以上读取已结束；无论断言结果如何均配对 Unmap。
            unsafe {
                context.Unmap(&staging, 0);
            }
            result
        };
        let (first, first_light) = verify_view(&mut tiles, &snapshot, 512)?;
        // 平移到包含 1 像素窄列（原图第 2048 列）的区域：该瓦片只有 3×19 个纹素有效，
        // 必须留在整槽左上角自己的 (w+2)×(h+2) 区域内，UV 裁剪错位会立刻体现为像素不符。
        shared.pan_by(-512.0, 0.0);
        let panned = shared.current_snapshot();
        let (second, second_light) = verify_view(&mut tiles, &panned, 1024)?;
        // 两档灰都要出现，否则回读与"只有清屏暗格"无法区分。
        anyhow::ensure!(
            first_light > 0 && first_light < first && second_light > 0 && second_light < second,
            "瓦片路径没有画上棋盘: {first_light}/{first}, {second_light}/{second}"
        );
        // 两个视口平移相差 512 屏幕像素，而回读出来的格色分布必须完全一致：棋盘锚在客户区左上，
        // 不跟视图。这条的判别力有限——512 恰为 2×格宽的整数倍，"相位跟平移"的旧写法在这里同样
        // 得到一致计数；真正能区分两种语义的逐像素证据在
        // `view_tests::release_checker_background_gpu_pixels`，那里用的是非整周期平移量。
        anyhow::ensure!(
            first_light == second_light,
            "同一客户区平移后格色分布改变: {first_light} vs {second_light}"
        );
        // SAFETY: 读取全部结束，ClearState 只释放测试线程自己的绑定。
        unsafe {
            context.ClearState();
        }
        drop(tiles);
        std::fs::remove_dir_all(root)?;
        println!(
            "GPU readback: {first} + {second} pixels over two viewports, \
             tile boundary, narrow-column slice crop, premultiplied alpha and screen-space checker \
             background (light cells {first_light} + {second_light}) passed"
        );
        Ok(())
    }
    /// 超大 **JPEG** 走完整个瓦片路径后的 GPU 回读：恒等、最近邻(N)、水平镜像(H)、90°(R) 四档。
    ///
    /// 判据的参照物是 `decode_wic` 的全幅像素（仓库既定的 oracle），不是测试自己写的像素公式：
    /// JPEG 是有损容器，拿合成公式当期望值会把编解码误差算进瓦片路径的账上。这里的对照问题是
    /// "WIC 条带 → 磁盘金字塔 → 图集 → shader"这条链有没有改变或错位任何一个像素。
    ///
    /// 四档的客户区都**恰好等于该方向下的显示尺寸**（2049×17 原图 ↔ 17×2049 旋转后），所以
    /// NativePixels 的居中结果恒为 offset=(0,0)，期望里不出现任何居中算术；平移一次都不做。
    /// 瓦片边界仍然被覆盖：edge=1024 下原图分成 1024/1024/1 三列，第 1024 与 2048 列各跨一次边界。
    ///
    /// 顺序是刻意的：先构建并落定，再切方向。`Shared::activate_view` 对新选择一律把方向复位成
    /// 恒等（产品规则），先转再激活会把旋转吃掉——`release_tile_rotation_gpu_readback` 记过这个坑。
    #[test]
    #[ignore = "C3 Release GPU 回读：超大 JPEG 瓦片路径 + R/H/N，需要硬件或 WARP"]
    fn release_tile_jpeg_gpu_readback() -> anyhow::Result<()> {
        use super::*;
        use crate::image::{ComMta, SourceIdentity, decode_wic};
        use crate::large::{
            stream::tests::{generate_jpeg, root},
            worker::Request,
        };
        use windows::Win32::Graphics::Direct3D11::*;
        const SOURCE_W: usize = 2049;
        const SOURCE_H: usize = 17;
        let root = root("jpeg-readback");
        let source = root.join("own.jpg");
        generate_jpeg(&source, SOURCE_W as u32, SOURCE_H as u32)?;
        let _com = ComMta::initialize()?;
        let identity = SourceIdentity::read(&source)?;
        let reference = decode_wic(
            &source,
            &identity,
            crate::image::ImageBudget::default(),
            |_, _| {},
            || true,
        )?;
        anyhow::ensure!(
            (reference.width as usize, reference.height as usize) == (SOURCE_W, SOURCE_H),
            "对照解码的几何与夹具不符"
        );
        // JPEG 没有 alpha 通道，解码后恒为 255；这条容差是给 8-bit 混合与纹理往返留的，
        // 不是给编解码误差留的——参照物本身就是解码结果。
        let reference_pixel = |col: usize, row: usize| -> [u8; 4] {
            let at = row * reference.stride as usize + col * 4;
            reference.pixels[at..at + 4].try_into().unwrap()
        };
        let (shared, _event) = crate::app::tests::test_shared()?;
        shared.set_image_generation(1);
        shared.set_view_mode(ViewMode::NativePixels);
        let (device, _, context, _) = create_device()?;
        let mut tiles = crate::renderer::tiles::Tiles::new(&device, &shared)?;
        tiles.request(Request {
            generation: 1,
            path: source,
            started: Instant::now(),
            settings: Default::default(),
        })?;
        let sampler = create_sampler(&device)?;
        let blend = create_alpha_blend(&device)?;
        let rasterizer = create_rasterizer(&device)?;
        let mut background_vs = None;
        let mut background_ps = None;
        // SAFETY: 两个 shader 由本测试线程创建，并在整个探针期间保持存活。
        unsafe {
            device.CreateVertexShader(FULLSCREEN_VERTEX_SHADER, None, Some(&mut background_vs))?;
            device.CreatePixelShader(CHECKER_PIXEL_SHADER, None, Some(&mut background_ps))?;
        }
        let background_vs = background_vs.context("缺少全屏背景 Vertex Shader")?;
        let background_ps = background_ps.context("缺少棋盘 Pixel Shader")?;
        // 每档方向画一次并回读；`map` 给出"屏幕 (x,y) 取自参照图的哪个像素"，全部是定义式，
        // 不调用被测的换算函数，也不含居中偏移。
        let mut probe = |client_w: usize,
                         client_h: usize,
                         label: &str,
                         map: &dyn Fn(usize, usize) -> (usize, usize)|
         -> anyhow::Result<usize> {
            shared.resize(client_w as u32, client_h as u32);
            let view = shared.current_snapshot();
            let deadline = Instant::now() + std::time::Duration::from_secs(30);
            loop {
                tiles.pump(&device, &context, &shared, &view)?;
                if tiles.complete() {
                    break;
                }
                anyhow::ensure!(Instant::now() < deadline, "JPEG 瓦片回读等待{label}超时");
                // SAFETY: 测试持有 wake event 到 Tiles 退出；短超时仅用于测试期限，不是正式渲染循环。
                unsafe {
                    windows::Win32::System::Threading::WaitForSingleObject(
                        HANDLE(shared.wake_event() as _),
                        10,
                    );
                }
            }
            let desc = D3D11_TEXTURE2D_DESC {
                Width: client_w as u32,
                Height: client_h as u32,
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
            let mut staging = None;
            // SAFETY: 描述完整；三个输出槽都是当前栈帧上的有效 Option，尺寸与后续 Map 一致。
            unsafe {
                device.CreateTexture2D(&desc, None, Some(&mut output))?;
                device.CreateRenderTargetView(
                    output.as_ref().context("缺少输出纹理")?,
                    None,
                    Some(&mut target),
                )?;
                device.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        ..desc
                    },
                    None,
                    Some(&mut staging),
                )?;
            }
            let output: ID3D11Texture2D = output.context("缺少输出纹理")?;
            let target: ID3D11RenderTargetView = target.context("缺少渲染目标")?;
            let staging: ID3D11Texture2D = staging.context("缺少回读纹理")?;
            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: client_w as f32,
                Height: client_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            // SAFETY: 绑定资源与 Viewport 由测试线程独占且在调用期间有效；Draw 在返回前提交。
            unsafe {
                context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
                context.ClearRenderTargetView(&target, &CHECKER_CLEAR);
                context.OMSetBlendState(&blend, None, u32::MAX);
                context.RSSetState(&rasterizer);
                context.RSSetViewports(Some(&[viewport]));
                context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                context.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
                context.VSSetShader(&background_vs, None);
                context.PSSetShader(&background_ps, None);
                context.Draw(3, 0);
                tiles.draw(&context, &view);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: CopyResource 提交后 Map(READ) 等待 GPU 完成，返回的内存活到配对 Unmap。
            unsafe {
                context.CopyResource(&staging, &output);
                context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            }
            let result = (|| -> anyhow::Result<usize> {
                let mut light = 0usize;
                let mut edges = 0usize;
                let mut mismatches = Vec::new();
                let mut worst = 0i16;
                let mut bad = 0usize;
                for y in 0..client_h {
                    for x in 0..client_w {
                        let (col, row) = map(x, y);
                        anyhow::ensure!(
                            col < SOURCE_W && row < SOURCE_H,
                            "{label} 的屏幕 ({x},{y}) 映射到画面外的源像素 ({col},{row})"
                        );
                        // 跨瓦片边界的列单独计数，防止"只验了第一块瓦片"也算过。
                        edges += usize::from(col == 1024 || col == 2048 || x == 1024 || x == 2048);
                        let expect = reference_pixel(col, row);
                        // SAFETY: x/y 严格小于已映射尺寸，RowPitch 由 D3D11 返回，读 4 字节不越行。
                        let actual = unsafe {
                            std::slice::from_raw_parts(
                                (mapped.pData as *const u8)
                                    .add(y * mapped.RowPitch as usize + x * 4),
                                4,
                            )
                        };
                        let cell = crate::checker::byte_at(x as f32 + 0.5, y as f32 + 0.5);
                        light += usize::from(cell == crate::checker::CHECKER_LIGHT_BYTE);
                        // 通道顺序：回读纹理是 `DXGI_FORMAT_R8G8B8A8_UNORM`，内存字节序是 R,G,B,A；
                        // 参照的 `decode_wic` 缓冲是 BGRA8。这里显式换一次序，而不是假设两者同为
                        // BGRA ——写错时症状是"红蓝整列对调"，与本像素的差值恰好等于 |R-B|。
                        let want = [expect[2], expect[1], expect[0]];
                        // 参照像素不透明，所以混合式退化为源像素本身；仍按正式路径的公式算，
                        // 免得探针自己造一套"应当等于"的口径。
                        let background = f32::from(cell);
                        for channel in 0..3 {
                            let expected = (f32::from(want[channel])
                                + background * (1.0 - f32::from(expect[3]) / 255.0))
                                .round() as i16;
                            let delta = (i16::from(actual[channel]) - expected).abs();
                            worst = worst.max(delta);
                            if delta > 2 {
                                bad += 1;
                                if mismatches.len() < 10 {
                                    mismatches.push(format!(
                                        "x={x},y={y},c={channel}: 实读={} 应为={expected} 差={delta}（源 {col},{row}）实读={actual:?} 参照={expect:?}",
                                        actual[channel]
                                    ));
                                }
                            }
                        }
                        if actual[3] != 255 {
                            bad += 1;
                            if mismatches.len() < 10 {
                                mismatches.push(format!("x={x},y={y}: alpha={}", actual[3]));
                            }
                        }
                    }
                }
                println!(
                    "{label}: pixels={} light={light} edge_hits={edges} worst_delta={worst} bad_channels={bad}",
                    client_w * client_h,
                );
                anyhow::ensure!(
                    light > 0 && light < client_w * client_h,
                    "{label} 里没有画上棋盘背景: {light}"
                );
                anyhow::ensure!(edges > 0, "{label} 没有覆盖到任何瓦片边界列");
                anyhow::ensure!(
                    mismatches.is_empty(),
                    "{label} 有 {bad} 个通道分量不符，最多列 10 条：\n{}",
                    mismatches.join("\n")
                );
                Ok(edges)
            })();
            // SAFETY: Map 已成功，以上读取已结束；无论断言结果如何均配对 Unmap。
            unsafe {
                context.Unmap(&staging, 0);
            }
            // SAFETY: 本档绑定读取全部结束，ClearState 只释放测试线程自己的绑定。
            unsafe {
                context.ClearState();
            }
            let edges = result?;
            println!(
                "JPEG tile readback {label}: client={client_w}x{client_h} edge_columns={edges} \
                 nearest={} orientation_swaps={}",
                view.nearest,
                view.orientation.swaps_axes()
            );
            Ok(edges)
        };
        // N 档要覆盖"最近邻"这条采样分支：NativePixels 下两种采样落到同一组纹素中心，
        // 所以判据是"切到最近邻后仍逐像素等于参照"，并用 snapshot.nearest 钉住开关确实生效。
        let identity_map = |x: usize, y: usize| (x, y);
        probe(SOURCE_W, SOURCE_H, "identity/bilinear", &identity_map)?;
        anyhow::ensure!(
            shared.toggle_sampling(),
            "toggle_sampling 没有切到最近邻，下面的 N 档判据不成立"
        );
        let view = shared.current_snapshot();
        anyhow::ensure!(view.nearest, "快照里的采样状态不是最近邻");
        let edges_nearest = probe(SOURCE_W, SOURCE_H, "identity/nearest(N)", &identity_map)?;
        shared.toggle_sampling();
        // 方向必须先切再画：H 档的期望是"屏幕 (x,y) 读源图 (W-1-x, y)"，只有镜像已经生效后才成立。
        // `probe` 内部自己 resize 并 settle，所以 `flip_view` 只能放在它前面，不能放在后面。
        shared.flip_view();
        let edges_h = probe(SOURCE_W, SOURCE_H, "mirror(H)", &|x, y| {
            (SOURCE_W - 1 - x, y)
        })?;
        shared.flip_view();
        anyhow::ensure!(
            shared.current_snapshot().orientation
                == crate::view_transform::ViewOrientation::IDENTITY,
            "H 两次应回到恒等，镜像的合成语义变了"
        );
        shared.rotate_view(true);
        let rotated = shared.current_snapshot();
        anyhow::ensure!(
            rotated.orientation.swaps_axes(),
            "rotate_view 没有把方向置成交换轴的那一档，R 档期望不成立"
        );
        let edges_r = probe(SOURCE_H, SOURCE_W, "rotate 90CW(R)", &|x, y| {
            (y, SOURCE_H - 1 - x)
        })?;
        drop(tiles);
        std::fs::remove_dir_all(root)?;
        println!(
            "GPU readback (JPEG tiles): 4 views over {SOURCE_W}x{SOURCE_H} source, tile boundaries \
             at columns 1024/2048, edges = identity-nearest {edges_nearest}, mirror {edges_h}, \
             rotate {edges_r}; reference = decode_wic full frame, tolerance +/-2"
        );
        Ok(())
    }

    /// 超大 **EXIF 方向 JPEG** 走完瓦片路径后的完整 RGBA 逐像素回读。
    ///
    /// 与 `release_tile_jpeg_gpu_readback` 的分工：那边的夹具不带 EXIF，画面转向全部来自用户按键；
    /// 这边把源图原生方向（1 到 8 逐档，见下面的 `for code in 1u16..=8`）带进金字塔，
    /// 再在转正的画面上叠加 R 与 H 的组合。
    /// 判据是"**瓦片路径显示的复合画面** 逐像素等于 **静态路径烘焙后的整帧再按同样的按键转一次**"：
    /// 参照侧把方向写进了像素，瓦片侧靠 `destination` 的符号与实例上的 `swap_uv` 轴序，
    /// 两套实现只在"显示结果相等"这一层才应当相等——所以这里比的是显示，而不是字节序。
    ///
    /// 屏幕 → 参照像素的映射由"每一步按键的定义式"链式回推得到，全程不调用 `ViewOrientation`：
    /// 方向矩阵或复合顺序写反（`base ∘ user`）时，"镜像 + R"那一档会立刻对不上。
    ///
    /// 每档的客户区都恰好等于该组合下的显示尺寸，于是 NativePixels 的居中结果恒为 offset=(0,0)，
    /// 期望里不出现任何居中算术。edge=1024 下 1025×769 的原图分成 1024/1 两列，第 1024 列跨
    /// 瓦片边界，换向后同一道边界落在屏幕上。
    ///
    /// 容差 ±2 的依据与既有回读探针同一条：输出纹理是 R8G8B8A8_UNORM，8-bit 混合与纹理往返各自
    /// 最多带 1 的舍入；NativePixels 下采样落在纹素中心，采样本身不再引入误差。四个通道都比：
    /// JPEG 的 alpha 恒为 255，所以 A 通道在这里断言的是"瓦片链路不会把 alpha 读坏"，
    /// 半透明渐变的像素证据由 `release_tile_rotation_gpu_readback` 的 PNG 夹具负责。
    #[test]
    #[ignore = "C3 Release GPU 回读：超大 EXIF JPEG 的瓦片复合方向（含 R/H 组合），需硬件或 WARP"]
    fn release_tile_exif_orientation_gpu_readback() -> anyhow::Result<()> {
        use super::*;
        use crate::image::{ComMta, SourceIdentity, decode_wic};
        use crate::large::{
            stream::tests::{generate_jpeg_oriented, root},
            worker::Request,
        };
        use windows::Win32::Graphics::Direct3D11::*;

        const SOURCE_W: u32 = 1025;
        const SOURCE_H: u32 = 769;

        /// 一次显示按键。只描述"用户按了什么"，与实现里的方向矩阵无关。
        #[derive(Clone, Copy)]
        enum Key {
            Rotate,
            Mirror,
        }
        /// 按定义式给出按键后的新图尺寸。
        fn after(dims: (usize, usize), key: Key) -> (usize, usize) {
            match key {
                Key::Rotate => (dims.1, dims.0),
                Key::Mirror => dims,
            }
        }
        /// 把最终屏幕坐标回推到参照图坐标：按按键顺序**反向**走，每步用该步之前的尺寸。
        ///
        /// 顺时针 90° 的定义式是 `old(c,r) → new(H-1-r, c)`，其逆即 `new(x,y) = old(y, H-1-x)`；
        /// 水平镜像的定义式是 `new(x,y) = old(W-1-x, y)`，自逆。
        fn screen_to_reference(
            keys: &[Key],
            base: (usize, usize),
            mut x: usize,
            mut y: usize,
        ) -> (usize, usize) {
            let mut dims = vec![base];
            for key in keys {
                dims.push(after(*dims.last().expect("至少含初始尺寸"), *key));
            }
            for (index, key) in keys.iter().enumerate().rev() {
                let (w, h) = dims[index];
                (x, y) = match key {
                    Key::Rotate => (y, h - 1 - x),
                    Key::Mirror => (w - 1 - x, y),
                };
            }
            (x, y)
        }

        let root = root("exif-readback");
        let _com = ComMta::initialize()?;
        let mut lines = Vec::new();
        // 八档全覆盖（异厂商审阅 P5 指出 5/7 是唯一"换轴 **且** 镜像"同时置位的组合，
        // 只测 1/2/3/6/8 会漏掉 destination 符号与 swap_uv 两条标志同真这条分支）。
        for code in 1u16..=8 {
            let source = root.join(format!("exif-{code}.jpg"));
            generate_jpeg_oriented(&source, SOURCE_W, SOURCE_H, code)?;
            let identity = SourceIdentity::read(&source)?;
            let reference = decode_wic(
                &source,
                &identity,
                crate::image::ImageBudget::default(),
                |_, _| {},
                || true,
            )?;
            let base_dims = (reference.width as usize, reference.height as usize);
            // 流式侧报的必须是**原生**几何（方向不进像素也不换宽高），静态侧才是换向后的尺寸。
            let streamed = crate::large::stream::inspect(&source)?;
            anyhow::ensure!(
                (streamed.width as usize, streamed.height as usize)
                    == (SOURCE_W as usize, SOURCE_H as usize),
                "EXIF {code}：条带路径的几何被方向改过了"
            );
            anyhow::ensure!(
                streamed.exif_orientation() == code,
                "EXIF {code}：条带路径没把原生方向带下来"
            );
            let native_dims = (SOURCE_W as usize, SOURCE_H as usize);
            let reference_pixel = |col: usize, row: usize| -> [u8; 4] {
                let at = row * reference.stride as usize + col * 4;
                reference.pixels[at..at + 4]
                    .try_into()
                    .expect("参照像素越界")
            };
            let (shared, _event) = crate::app::tests::test_shared()?;
            shared.set_image_generation(1);
            shared.set_view_mode(ViewMode::NativePixels);
            let (device, _, context, _) = create_device()?;
            let mut tiles = crate::renderer::tiles::Tiles::new(&device, &shared)?;
            tiles.request(Request {
                generation: 1,
                path: source.clone(),
                started: Instant::now(),
                settings: Default::default(),
            })?;
            let sampler = create_sampler(&device)?;
            let blend = create_alpha_blend(&device)?;
            let rasterizer = create_rasterizer(&device)?;
            let mut background_vs = None;
            let mut background_ps = None;
            // SAFETY: 两个 shader 由本测试线程创建，并在整个探针期间保持存活。
            unsafe {
                device.CreateVertexShader(
                    FULLSCREEN_VERTEX_SHADER,
                    None,
                    Some(&mut background_vs),
                )?;
                device.CreatePixelShader(CHECKER_PIXEL_SHADER, None, Some(&mut background_ps))?;
            }
            let background_vs = background_vs.context("缺少全屏背景 Vertex Shader")?;
            let background_ps = background_ps.context("缺少棋盘 Pixel Shader")?;

            let mut probe = |client_w: usize,
                             client_h: usize,
                             label: &str,
                             keys: &[Key]|
             -> anyhow::Result<usize> {
                shared.resize(client_w as u32, client_h as u32);
                let deadline = Instant::now() + std::time::Duration::from_secs(60);
                let mut view = shared.current_snapshot();
                loop {
                    tiles.pump(&device, &context, &shared, &view)?;
                    // 画之前重新取一次快照：`Tiles::pump` 收到 Ready 时会用 `activate_view`
                    // 的结果把方向复位成金字塔自带的原生方向，settling 之前抓的那份还是旧方向，
                    // 拿它去画就等于测"方向没生效"的情形——EXIF 6/8 的第一档实测就是这样错的。
                    view = shared.current_snapshot();
                    if tiles.complete() {
                        break;
                    }
                    anyhow::ensure!(Instant::now() < deadline, "{label} 等待瓦片就绪超时");
                    // SAFETY: 测试持有 wake event 到 Tiles 退出；短超时只用于测试期限。
                    unsafe {
                        windows::Win32::System::Threading::WaitForSingleObject(
                            HANDLE(shared.wake_event() as _),
                            10,
                        );
                    }
                }
                anyhow::ensure!(
                    view.width as usize == client_w && view.height as usize == client_h,
                    "{label}：客户区没有按显示尺寸生效"
                );
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: client_w as u32,
                    Height: client_h as u32,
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
                let mut staging = None;
                // SAFETY: 描述完整；三个输出槽都是当前栈帧上的有效 Option，尺寸与后续 Map 一致。
                unsafe {
                    device.CreateTexture2D(&desc, None, Some(&mut output))?;
                    device.CreateRenderTargetView(
                        output.as_ref().context("缺少输出纹理")?,
                        None,
                        Some(&mut target),
                    )?;
                    device.CreateTexture2D(
                        &D3D11_TEXTURE2D_DESC {
                            Usage: D3D11_USAGE_STAGING,
                            BindFlags: 0,
                            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                            ..desc
                        },
                        None,
                        Some(&mut staging),
                    )?;
                }
                let output: ID3D11Texture2D = output.context("缺少输出纹理")?;
                let target: ID3D11RenderTargetView = target.context("缺少渲染目标")?;
                let staging: ID3D11Texture2D = staging.context("缺少回读纹理")?;
                let viewport = D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: client_w as f32,
                    Height: client_h as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                // SAFETY: 绑定资源与 Viewport 由测试线程独占且在调用期间有效；Draw 在返回前提交。
                unsafe {
                    context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
                    context.ClearRenderTargetView(&target, &CHECKER_CLEAR);
                    context.OMSetBlendState(&blend, None, u32::MAX);
                    context.RSSetState(&rasterizer);
                    context.RSSetViewports(Some(&[viewport]));
                    context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                    context.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
                    context.VSSetShader(&background_vs, None);
                    context.PSSetShader(&background_ps, None);
                    context.Draw(3, 0);
                    tiles.draw(&context, &view);
                }
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                // SAFETY: CopyResource 提交后 Map(READ) 等待 GPU 完成，返回的内存活到配对 Unmap。
                unsafe {
                    context.CopyResource(&staging, &output);
                    context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                }
                let result = (|| -> anyhow::Result<usize> {
                    let mut light = 0usize;
                    let mut edges = 0usize;
                    let mut worst = 0i16;
                    let mut mismatches = Vec::new();
                    for y in 0..client_h {
                        for x in 0..client_w {
                            let (col, row) = screen_to_reference(keys, base_dims, x, y);
                            anyhow::ensure!(
                                col < base_dims.0 && row < base_dims.1,
                                "{label} 的屏幕 ({x},{y}) 映射到画面外的参照像素 ({col},{row})"
                            );
                            // 跨瓦片边界的像素单独计数，防止"只验了第一块瓦片"也算过。edge=1024 下
                            // 原图第 1024 列起是第二块瓦片；换向后那道边界落在**显示图的行**上，
                            // 所以参照侧与屏幕侧的 x/y 都要算进来，否则 5..8 档会误报"没覆盖边界"。
                            edges +=
                                usize::from(col == 1024 || row == 1024 || x == 1024 || y == 1024);
                            let expect = reference_pixel(col, row);
                            // SAFETY: x/y 严格小于已映射尺寸，RowPitch 由 D3D11 返回，读 4 字节不越行。
                            let actual = unsafe {
                                std::slice::from_raw_parts(
                                    (mapped.pData as *const u8)
                                        .add(y * mapped.RowPitch as usize + x * 4),
                                    4,
                                )
                            };
                            let cell = crate::checker::byte_at(x as f32 + 0.5, y as f32 + 0.5);
                            light += usize::from(cell == crate::checker::CHECKER_LIGHT_BYTE);
                            let background = f32::from(cell);
                            // 通道顺序：回读纹理是 R8G8B8A8（内存字节序 R,G,B,A），参照缓冲是
                            // BGRA8。这里显式换序，症状才不是"整列红蓝对调"。
                            let want = [expect[2], expect[1], expect[0], expect[3]];
                            for channel in 0..4 {
                                let expected = (f32::from(want[channel])
                                    + background * (1.0 - f32::from(expect[3]) / 255.0))
                                    .round() as i16;
                                let delta = (i16::from(actual[channel]) - expected).abs();
                                worst = worst.max(delta);
                                if delta > 2 && mismatches.len() < 10 {
                                    mismatches.push(format!(
                                        "x={x},y={y},c={channel}: 实读={} 应为={expected}（参照 {col},{row}）",
                                        actual[channel]
                                    ));
                                }
                            }
                        }
                    }
                    // 像素不符先报，覆盖面与棋盘只是这条判据的前后照：把 edges 放在前面，
                    // 一条真实的错像素会被"没覆盖边界"这句话盖掉。
                    anyhow::ensure!(
                        mismatches.is_empty(),
                        "{label} 有像素不符（最多列 10 条）：\n{}",
                        mismatches.join("\n")
                    );
                    anyhow::ensure!(
                        light > 0 && light < client_w * client_h,
                        "{label} 里没有画上棋盘背景: {light}"
                    );
                    anyhow::ensure!(edges > 0, "{label} 没有覆盖到瓦片边界");
                    println!(
                        "EXIF {code} {label}: client={client_w}x{client_h} pixels={} edge_hits={edges} \
                         worst_delta={worst} swap={}",
                        client_w * client_h,
                        shared.current_snapshot().orientation.swaps_axes(),
                    );
                    Ok(worst as usize)
                })();
                // SAFETY: Map 已成功，读取已结束；无论断言结果如何都配对 Unmap。
                unsafe {
                    context.Unmap(&staging, 0);
                }
                // SAFETY: 本档绑定读取全部结束，ClearState 只释放测试线程自己的绑定。
                unsafe {
                    context.ClearState();
                }
                result
            };

            // 先按原生方向落定金字塔（`activate_view` 会把方向复位成 plan 的原生方向），
            // 再按用户按键：顺序反了按键会被这条产品规则吃掉，既有两条旋转探针记过这个坑。
            let native_worst = probe(base_dims.0, base_dims.1, "native", &[])?;
            lines.push(format!(
                "EXIF {code}+native: display={base_dims:?} worst={native_worst}"
            ));
            let opened = shared.current_snapshot();
            anyhow::ensure!(
                opened.orientation.exif_code() == code,
                "EXIF {code} 的超大 JPEG 打开后停在方向 {}，没有按原生方向显示",
                opened.orientation.exif_code()
            );
            // 组合按键：R、H、以及"H 之后 R"（可交换性抓不到的那一档）。
            let sequences: [(&str, Vec<Key>, (usize, usize)); 3] = [
                ("R", vec![Key::Rotate], after(base_dims, Key::Rotate)),
                ("H", vec![Key::Mirror], base_dims),
                (
                    "H+R",
                    vec![Key::Mirror, Key::Rotate],
                    after(after(base_dims, Key::Mirror), Key::Rotate),
                ),
            ];
            for (label, keys, dims) in sequences {
                // 每次从原生方向起算：先复位（0 键应回到**原生方向**而不是恒等），再按这组键。
                shared.reset_view();
                anyhow::ensure!(
                    shared.current_snapshot().orientation.exif_code() == code,
                    "按 0 之后应回到原生方向 {code}"
                );
                for key in &keys {
                    match key {
                        Key::Rotate => shared.rotate_view(true),
                        Key::Mirror => shared.flip_view(),
                    }
                }
                let snapshot = shared.current_snapshot();
                // 换轴档是相对**原生尺寸**说的：复合方向落在 5..8 才换轴。
                // 参照侧的尺寸是烘焙后的显示尺寸，与原生差一档，不能拿它当基准（EXIF 6+R 的
                // 复合结果是 180°，不换轴，而客户区恰好等于原生尺寸）。
                anyhow::ensure!(
                    snapshot.orientation.swaps_axes() == (dims != native_dims),
                    "{label}：视图矩阵的换轴档与显示尺寸不符（客户区 {dims:?}，原生 {native_dims:?}，\
                     方向 {}）",
                    snapshot.orientation.exif_code()
                );
                let worst = probe(dims.0, dims.1, label, &keys)?;
                lines.push(format!(
                    "EXIF {code}+{label}: display={dims:?} worst={worst}"
                ));
            }
            drop(tiles);
        }
        std::fs::remove_dir_all(root)?;
        println!(
            "GPU readback (EXIF-oriented JPEG tiles): {} views (8 codes x native/R/H/H+R) over \
             {SOURCE_W}x{SOURCE_H} source, reference = decode_wic (baked), tolerance +/-2, per-view: {}",
            lines.len(),
            lines.join(" | ")
        );
        Ok(())
    }

    /// 大图瓦片路径在 90° 方向下的逐像素回读：证明实例上的 `swap_uv` 真的把 uv 轴换对了。
    ///
    /// 客户区取 17×2049，**恰好等于旋转后的显示尺寸**（原图 2049×17）。于是 NativePixels 的
    /// 居中结果就是 offset=(0,0)：屏幕像素 (x,y) 直接等于显示像素 (x,y)，期望值里不必出现
    /// 任何居中算术——写死一个 1016 之类的偏移只会让这条用例在几何改动时以错误的方式红。
    ///
    /// 顺时针 90° 按定义给出 `source col = y`、`source row = 16 - x`（即 `new[r][c] = old[H-1-c][r]`）。
    /// shader 若没有交换 uv 轴，读出来会是轴向转置的混合，症状与 `P3-ORIENT-REPR` 记的
    /// "期望 170 读到 173" 同一族；这条与单图路径的
    /// `interaction_tests::orientation_reaches_the_screen_as_reordered_pixels` 各自独立成立。
    #[test]
    #[ignore = "C3 Release GPU 回读：瓦片路径 90° 方向，需要硬件或 WARP"]
    fn release_tile_rotation_gpu_readback() -> anyhow::Result<()> {
        use super::*;
        use crate::large::{
            stream::tests::{generate, root},
            worker::Request,
        };
        use windows::Win32::Graphics::Direct3D11::*;
        const SOURCE_W: usize = 2049;
        const SOURCE_H: usize = 17;
        const CLIENT_W: usize = SOURCE_H;
        const CLIENT_H: usize = SOURCE_W;
        let root = root("readback-rot");
        let source = root.join("own.png");
        generate(&source, SOURCE_W as u32, SOURCE_H as u32)?;
        let (shared, _event) = crate::app::tests::test_shared()?;
        shared.set_image_generation(1);
        shared.resize(CLIENT_W as u32, CLIENT_H as u32);
        shared.set_view_mode(ViewMode::NativePixels);
        let (device, _, context, _) = create_device()?;
        let mut tiles = crate::renderer::tiles::Tiles::new(&device, &shared)?;
        tiles.request(Request {
            generation: 1,
            path: source,
            started: Instant::now(),
            settings: Default::default(),
        })?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: CLIENT_W as u32,
            Height: CLIENT_H as u32,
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
        // SAFETY: 描述完整且尺寸很小，所有输出槽均为当前栈帧上的有效 Option。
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
        let background_vs = background_vs.context("缺少全屏背景 Vertex Shader")?;
        let background_ps = background_ps.context("缺少棋盘 Pixel Shader")?;
        let target: ID3D11RenderTargetView = target.context("缺少渲染目标")?;
        let output: ID3D11Texture2D = output.context("缺少输出纹理")?;
        let sampler = create_sampler(&device)?;
        let blend = create_alpha_blend(&device)?;
        let rasterizer = create_rasterizer(&device)?;
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..desc
        };
        let mut staging = None;
        // SAFETY: staging 与输出纹理尺寸/格式相同；只由当前测试线程复制和映射。
        unsafe {
            device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
        }
        let staging: ID3D11Texture2D = staging.context("缺少回读纹理")?;
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: CLIENT_W as f32,
            Height: CLIENT_H as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        // 顺序不能反：先把金字塔建好，再按 R。`Shared::activate_view` 对新选择一律把方向复位成
        // 恒等（写在 app.rs 里的产品规则），而 `Tiles::pump` 收到 Ready 时会用它自己激活出来的
        // 快照覆盖传入的视图——先转再激活就会被这条规则吃掉，实测画出来的正是未旋转的 17 行带。
        let settle = |tiles: &mut crate::renderer::tiles::Tiles,
                      view: &RenderSnapshot|
         -> anyhow::Result<()> {
            let deadline = Instant::now() + std::time::Duration::from_secs(20);
            loop {
                tiles.pump(&device, &context, &shared, view)?;
                if tiles.complete() {
                    return Ok(());
                }
                anyhow::ensure!(Instant::now() < deadline, "瓦片旋转回读等待构建超时");
                // SAFETY: 测试持有 wake event 到 Tiles 退出；短超时仅用于测试期限，不是正式渲染循环。
                unsafe {
                    windows::Win32::System::Threading::WaitForSingleObject(
                        HANDLE(shared.wake_event() as _),
                        10,
                    );
                }
            }
        };
        let identity = shared.current_snapshot();
        settle(&mut tiles, &identity)?;
        // 旋转走生产入口（R 键调的同一个函数），不给测试另开一条方向通路。
        shared.rotate_view(true);
        let snapshot = shared.current_snapshot();
        anyhow::ensure!(
            snapshot.orientation.swaps_axes(),
            "rotate_view 没有把方向置成交换轴的那一档，下面所有期望都不成立"
        );
        // 视口序号变了，pump 会按旋转后的方向重算分块并重取缺的瓦片。
        settle(&mut tiles, &snapshot)?;
        // SAFETY: Context 与全部绑定资源由测试线程独占且在本段内有效；Draw 与复制在返回前提交。
        unsafe {
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.ClearRenderTargetView(&target, &CHECKER_CLEAR);
            context.OMSetBlendState(&blend, None, u32::MAX);
            context.RSSetState(&rasterizer);
            context.RSSetViewports(Some(&[viewport]));
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.PSSetSamplers(0, Some(&[Some(sampler)]));
            context.VSSetShader(&background_vs, None);
            context.PSSetShader(&background_ps, None);
            context.Draw(3, 0);
            tiles.draw(&context, &snapshot);
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: CopyResource 提交后 Map(READ) 等待 GPU 完成，返回的内存活到配对 Unmap。
        unsafe {
            context.CopyResource(&staging, &output);
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let result = (|| -> anyhow::Result<(usize, usize, usize)> {
            let mut light = 0usize;
            let mut blended = 0usize;
            for y in 0..CLIENT_H {
                for x in 0..CLIENT_W {
                    // 顺时针 90° 的定义式，不调用被测换算函数。
                    let col = y;
                    let row = SOURCE_H - 1 - x;
                    let alpha = if (col + row) % 3 == 0 { 128u32 } else { 255 };
                    let src = [(col % 256) as u32, row as u32, ((col + row) % 256) as u32];
                    // SAFETY: x/y 严格小于已映射尺寸，RowPitch 由 D3D11 返回，读取 4 字节不会越过当前行。
                    let actual = unsafe {
                        std::slice::from_raw_parts(
                            (mapped.pData as *const u8).add(y * mapped.RowPitch as usize + x * 4),
                            4,
                        )
                    };
                    let cell = crate::checker::byte_at(x as f32 + 0.5, y as f32 + 0.5);
                    light += usize::from(cell == crate::checker::CHECKER_LIGHT_BYTE);
                    blended += usize::from(alpha == 128);
                    let background = f32::from(cell);
                    for c in 0..3 {
                        let premult = (src[c] * alpha + 127) / 255;
                        let expected = (premult as f32 + background * (1.0 - alpha as f32 / 255.0))
                            .round() as i16;
                        anyhow::ensure!(
                            (i16::from(actual[c]) - expected).abs() <= 2,
                            "旋转后的瓦片像素不符 x={x},y={y},c={c}: actual={},expected={expected}（source col={col}, row={row}）",
                            actual[c]
                        );
                    }
                    anyhow::ensure!(
                        actual[3] == 255,
                        "旋转后的输出 Alpha 不符 x={x},y={y}: actual={}",
                        actual[3]
                    );
                }
            }
            Ok((CLIENT_W * CLIENT_H, light, blended))
        })();
        // SAFETY: Map 已成功，以上读取已结束；无论断言结果如何都配对 Unmap。
        unsafe {
            context.Unmap(&staging, 0);
        }
        let (checked, light, blended) = result?;
        anyhow::ensure!(
            light > 0 && light < checked,
            "瓦片旋转回读里没有画上棋盘: {light}/{checked}"
        );
        anyhow::ensure!(
            blended > 0 && blended < checked,
            "样本里没有同时出现半透明与不透明像素，混合与方向的判定退化"
        );
        // SAFETY: 读取全部结束，ClearState 只释放测试线程自己的绑定。
        unsafe {
            context.ClearState();
        }
        drop(tiles);
        std::fs::remove_dir_all(root)?;
        println!(
            "GPU readback (rotated tiles): {checked} pixels source={SOURCE_W}x{SOURCE_H} \
             client={CLIENT_W}x{CLIENT_H} orientation=90CW uv_axis_swap=shader \
             light_cells={light} blended={blended} passed"
        );
        Ok(())
    }
}
