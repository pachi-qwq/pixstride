//! 只在专用测试进程移除自己的 WARP 设备，观察静止窗口能否自行重建并补画。
use super::*;
use crate::diagnostics::Counter;
use std::cell::RefCell;
use std::time::Duration;
use windows::Win32::Graphics::{
    Direct3D11on12::{D3D11On12CreateDevice, ID3D11On12Device2},
    Direct3D12::{D3D12_COMMAND_QUEUE_DESC, D3D12CreateDevice, ID3D12CommandQueue, ID3D12Device5},
    Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_DEVICE_REMOVED, IDXGIAdapter1,
        IDXGIFactory4,
    },
};

thread_local! {
    // 仅此测试的专用线程启用。其他线程仍使用正常的设备选择，不回读像素。
    static FAIL_REBUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FRAMES: RefCell<Option<Vec<Vec<u8>>>> = const { RefCell::new(None) };
}

pub(super) fn active() -> bool {
    FRAMES.with_borrow(Option::is_some)
}

pub(super) fn capture(renderer: &Renderer) -> Result<()> {
    FRAMES.with_borrow_mut(|frames| {
        if let Some(frames) = frames {
            let limit = if renderer.playback.is_some() { 4 } else { 3 };
            anyhow::ensure!(frames.len() < limit, "空闲窗口意外持续出帧");
            frames.push(renderer.target_pixels()?);
        }
        Ok(())
    })
}

/// 首个设备使用 D3D11On12，移除后只允许重建为原生 D3D11 WARP。
pub(super) fn create(
    stage: BuildStage,
) -> Result<(
    ID3D11Device,
    D3D_FEATURE_LEVEL,
    ID3D11DeviceContext,
    D3D_DRIVER_TYPE,
)> {
    if !stage.records_cold_start() {
        anyhow::ensure!(!FAIL_REBUILD.get(), "测试拒绝创建设备");
        let (device, level, context) = create_device_with_driver(D3D_DRIVER_TYPE_WARP)?;
        return Ok((device, level, context, D3D_DRIVER_TYPE_WARP));
    }
    // SAFETY: 工厂与适配器由本线程持有，枚举 WARP 后再次核对软件标志，不枚举硬件设备。
    let adapter: IDXGIAdapter1 = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
        let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter()?;
        anyhow::ensure!(adapter.GetDesc1()?.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0);
        adapter
    };
    let mut base: Option<ID3D12Device5> = None;
    // SAFETY: adapter 是已核实的 WARP，输出写入有效的本地 COM 槽。
    unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut base)? };
    let base = base.context("未获得 WARP D3D12 设备")?;
    let (mut device, mut context) = (None, None);
    let mut level = D3D_FEATURE_LEVEL(0);
    // SAFETY: 直接队列由同一 WARP 设备创建，接口数组与输出槽活过调用，返回的上下文仅在本线程使用。
    unsafe {
        let queue: ID3D12CommandQueue =
            base.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())?;
        D3D11On12CreateDevice(
            &base,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT.0,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            Some(&[Some(queue.cast()?)]),
            0,
            Some(&mut device),
            Some(&mut context),
            Some(&mut level),
        )?;
    }
    Ok((
        device.context("缺少 D3D11 设备")?,
        level,
        context.context("缺少立即上下文")?,
        D3D_DRIVER_TYPE_WARP,
    ))
}

fn wait_until(ready: impl Fn() -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        anyhow::ensure!(Instant::now() < deadline, "等待超时");
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[test]
#[ignore = "独立进程，隐藏窗口，仅移除 WARP 软件设备。以 --exact 单独运行"]
fn idle_warp_removal_redraws_same_window() -> Result<()> {
    isolated(Case::Idle)
}

#[test]
#[ignore = "独立进程，隐藏窗口，移除 WARP 后按同代际缓存答复恢复静态图片"]
fn idle_warp_removal_restores_static_pixels() -> Result<()> {
    isolated(Case::Still)
}

#[test]
#[ignore = "独立进程，隐藏窗口，移除 WARP 后模拟创建新设备失败"]
fn idle_warp_removal_stops_after_failed_rebuilds() -> Result<()> {
    isolated(Case::Fail)
}

#[test]
#[ignore = "独立进程，隐藏窗口，零尺寸期间移除 WARP，恢复原尺寸后检查重画"]
fn idle_warp_removal_restores_same_size_after_minimize() -> Result<()> {
    isolated(Case::Minimized)
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Idle,
    Minimized,
    Still,
    Fail,
}

fn isolated(case: Case) -> Result<()> {
    anyhow::ensure!(std::env::args().any(|a| a == "--exact"), "须单独运行本测试");
    anyhow::ensure!(
        device_lost::seam_frame().is_none(),
        "不能注入 Present 返回值"
    );
    std::thread::spawn(move || run_idle(case))
        .join()
        .map_err(|_| anyhow!("测试渲染线程异常"))?
}

fn run_idle(case: Case) -> Result<()> {
    let still = case == Case::Still;
    FAIL_REBUILD.set(case == Case::Fail);
    FRAMES.set(Some(Vec::new()));
    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.resize(64, 64);
    let dir = crate::image::gif_tests::Directory::new()?;
    let expected: Vec<_> = (0..4096)
        .flat_map(|i| {
            let v = (i % 64) as u8;
            [v * 3, (i / 64) as u8 * 3, 255 - v * 2, 255]
        })
        .collect();
    let cached = if still {
        let path = dir.0.join("device.qoi");
        std::fs::write(&path, qoi::encode_to_vec(&expected, 64, 64)?)?;
        let image = Arc::new(crate::image::decode_wic(
            &path,
            &SourceIdentity::read(&path)?,
            ImageBudget::default(),
            |_, _| {},
            || true,
        )?);
        shared.set_image_generation(1);
        shared.set_image(1, Arc::clone(&image), Instant::now(), false);
        Some(image)
    } else {
        None
    };
    let window = tests::ProbeWindow::new()?;
    let mut renderer = Renderer::new(window.0, &shared, Instant::now())?;
    renderer.resize_resources(64, 64, false, &shared)?;
    let on12 = renderer.device.cast::<ID3D11On12Device2>()?;
    // SAFETY: 只取本窗口 D3D11On12 使用的底层设备，返回独立持有的线程安全 COM 引用。
    let base: ID3D12Device5 = unsafe { on12.GetD3D12Device()? };
    let original = shared.current_snapshot();
    let (run, observed) = std::thread::scope(|scope| {
        let owner = &shared;
        let observer = scope.spawn(move || {
            let result = (|| -> Result<()> {
                let presents = || owner.metric_samples(Metric::Present);
                wait_until(|| presents() == 1).context("首帧未提交")?;
                std::thread::sleep(Duration::from_millis(100));
                anyhow::ensure!(
                    presents() == 1 && owner.counter(Counter::DeviceLostRebuildAttempt) == 0
                );
                if case == Case::Minimized {
                    // 只更新 Shared 客户区快照，不操作桌面上的实际窗口。
                    owner.resize(0, 0);
                }
                // SAFETY: 本进程只运行此测试。base 来自上面指定的 WARP，接口允许跨线程调用。
                unsafe {
                    base.GetDeviceRemovedReason()?;
                    base.RemoveDevice();
                    let reason = base
                        .GetDeviceRemovedReason()
                        .err()
                        .context("移除后设备仍可用")?
                        .code();
                    anyhow::ensure!(reason == DXGI_ERROR_DEVICE_REMOVED);
                    println!(
                        "WARP RemoveDevice reason={} idle_presents=1",
                        device_lost::hex(reason)
                    );
                }
                if case == Case::Fail {
                    return wait_until(|| owner.counter(Counter::DeviceLostBudgetExhausted) == 1);
                }
                if case == Case::Minimized {
                    wait_until(|| owner.counter(Counter::DeviceLostRebuildSucceeded) == 1)?;
                    anyhow::ensure!(presents() == 1 && owner.current_snapshot().width == 0);
                    owner.resize(64, 64);
                }
                wait_until(|| presents() >= 2).context("设备已移除，未收到无输入补帧")?;
                if let Some(image) = cached {
                    // 本探针没有 UI 消息循环。仅在收到同一代际和源文件的 Miss 后，
                    // 模拟 CPU 缓存命中，经正式 set_image 接口送回原图，不发送用户输入。
                    let Some(GpuProbeReply::Miss(request)) = owner.take_gpu_probe_reply() else {
                        bail!("静态图片未请求重新上传");
                    };
                    anyhow::ensure!(request.generation == 1 && request.identity == image.source);
                    owner.set_image(request.generation, image, request.requested_at, true);
                    wait_until(|| presents() >= 3).context("原图没有在新设备上显示")?;
                }
                Ok(())
            })();
            owner.request_shutdown();
            result
        });
        let run = renderer.run(&shared);
        (run, observer.join())
    });
    assert_eq!(renderer.present_seam_fired, 0);
    if case != Case::Fail && run.is_ok() {
        assert_eq!(renderer.rebuild_budget.attempts(), 0);
    }
    let observed = observed.map_err(|_| anyhow!("设备观察线程异常"))?;
    if case == Case::Fail {
        observed?;
        let message = run.unwrap_err().to_string();
        assert!(
            message.contains("测试拒绝创建设备")
                && message.contains("设备移除通知")
                && message.contains("0x887A0005")
        );
        assert!(!message.contains("Present"));
        assert_eq!(shared.counter(Counter::DeviceLostRebuildAttempt), 3);
        assert_eq!(shared.counter(Counter::DeviceLostRebuildFailed), 3);
        assert_eq!(shared.counter(Counter::DeviceLostRebuildSucceeded), 0);
        assert_eq!(shared.counter(Counter::DeviceLostBudgetExhausted), 1);
        assert_eq!(shared.metric_samples(Metric::Present), 1);
        println!(
            "failed_rebuild simulated_create_failure=true attempts=3 exhausted=1 recovered=0 presents=1"
        );
        return Ok(());
    }
    run?;
    observed?;
    assert_eq!(shared.counter(Counter::DeviceLostRebuildAttempt), 1);
    assert_eq!(shared.counter(Counter::DeviceLostRebuildSucceeded), 1);
    assert_eq!(shared.counter(Counter::DeviceLostRebuildFailed), 0);
    assert_eq!(
        shared.metric_samples(Metric::Present),
        if still { 3 } else { 2 }
    );
    if case == Case::Idle {
        assert_eq!(shared.current_snapshot().sequence, original.sequence);
    }
    assert!(renderer.removal_event.is_some());
    let chain = renderer.swap_chain.as_ref().context("缺少重建后的交换链")?;
    // SAFETY: 渲染器与交换链仍由当前线程持有，隐藏窗口尚未销毁。
    unsafe {
        assert_eq!(chain.GetHwnd()?, window.0);
        renderer.device.GetDeviceRemovedReason()?;
        assert_eq!(
            on12.cast::<ID3D11Device>()?
                .GetDeviceRemovedReason()
                .unwrap_err()
                .code(),
            DXGI_ERROR_DEVICE_REMOVED
        );
    }
    let frames = FRAMES.take().unwrap();
    if still {
        assert_eq!(frames.len(), 3);
        assert!(
            frames[0] == expected && frames[2] == expected,
            "恢复前后图片必须与编码前的全部 RGBA 像素一致"
        );
        assert_ne!(frames[1].get(..4), expected.get(..4));
        println!(
            "static_recovery same_hwnd=true presents=3 cache_reply=1 generation=1 pixels_per_frame=4096 byte_errors=0"
        );
        return Ok(());
    }
    assert_eq!(frames.len(), 2);
    let expected: Vec<_> = (0..4096)
        .flat_map(|i| {
            let v = crate::checker::byte_at_cell(
                (i % 64) as f32 + 0.5,
                (i / 64) as f32 + 0.5,
                original.checker_cell_px,
            );
            [v, v, v, 255]
        })
        .collect();
    assert!(
        expected
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] != expected[0])
    );
    for frame in &frames {
        assert_eq!(frame.len(), expected.len());
        assert_eq!(
            frame.iter().zip(&expected).filter(|(a, b)| a != b).count(),
            0
        );
    }
    if case == Case::Minimized {
        println!(
            "restore_same_size same_hwnd=true presents=2 zero_size_rebuild=1 restored=64x64 pixels_per_frame=4096 byte_errors=0"
        );
        return Ok(());
    }
    println!(
        "idle_recovery same_hwnd=true presents=2 attempts=1 failed=0 seam=0 new_input=0 pixels_per_frame=4096 byte_errors=0"
    );
    Ok(())
}

/// 每项独立运行。指定的软件设备在测试线程创建，窗口始终隐藏。
fn with_device(test: impl FnOnce(&mut Renderer, &Arc<Shared>) -> Result<()>) -> Result<()> {
    anyhow::ensure!(std::env::args().any(|a| a == "--exact"));
    anyhow::ensure!(device_lost::seam_frame().is_none());
    FRAMES.set(Some(Vec::new()));
    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.resize(64, 64);
    let window = tests::ProbeWindow::new()?;
    let mut renderer = Renderer::new(window.0, &shared, Instant::now())?;
    renderer.resize_resources(64, 64, false, &shared)?;
    test(&mut renderer, &shared)
}

fn remove_and_wait(renderer: &Renderer) -> Result<()> {
    use windows::Win32::System::Threading::WaitForSingleObject;
    let on12 = renderer.device.cast::<ID3D11On12Device2>()?;
    let event = renderer
        .removal_event
        .as_ref()
        .context("缺少设备移除通知")?;
    // SAFETY: 仅操作当前测试线程创建的 WARP 设备。渲染器在等待结束前持有事件。
    unsafe {
        let base: ID3D12Device5 = on12.GetD3D12Device()?;
        base.GetDeviceRemovedReason()?;
        base.RemoveDevice();
        assert_eq!(WaitForSingleObject(*event.handle, 5000), WAIT_OBJECT_0);
        assert_eq!(
            renderer.device.GetDeviceRemovedReason().unwrap_err().code(),
            DXGI_ERROR_DEVICE_REMOVED
        );
    }
    Ok(())
}

#[test]
#[ignore = "独立进程，隐藏 WARP 窗口，在首个预览到达渲染线程之前移除设备"]
fn removal_reissues_tile_before_first_preview() -> Result<()> {
    use crate::large::worker::{CacheSettings, Request};
    anyhow::ensure!(std::env::var_os("PIXSTRIDE_TILE_CACHE").is_none());
    let dir = crate::image::gif_tests::Directory::new()?;
    let path = dir.0.join("tiles.png");
    let mut png = png::Encoder::new(std::fs::File::create(&path)?, 64, 64);
    png.set_color(png::ColorType::Rgb);
    png.write_header()?
        .write_image_data(&[25, 80, 150].repeat(4096))?;
    with_device(|r, shared| {
        shared.set_image_generation(7);
        let request = Request {
            generation: 7,
            path,
            page: None,
            started: Instant::now(),
            settings: CacheSettings {
                dir: Some(dir.0.join("cache")),
                ..Default::default()
            },
        };
        r.large_request = Some(LargeRequestRecord::from_request(&request));
        let mut tiles = crate::renderer::tiles::Tiles::new(&r.device, shared)?;
        tiles.request(request)?;
        // 暂不调用 pump，确保旧 Worker 即便已产出数据，渲染线程也未取得任何预览。
        assert!(!tiles.active());
        r.tiles = Some(tiles);
        remove_and_wait(r)?;
        let snapshot = shared.current_snapshot();
        r.recover_from_device_loss(shared, &snapshot, None, DXGI_ERROR_DEVICE_REMOVED)?;
        let tiles = r.tiles.as_mut().context("首个预览之前丢失了构建请求")?;
        let start = Instant::now();
        loop {
            if let Some(generation) = tiles.pump(&r.device, &r.context, shared, &snapshot)? {
                assert_eq!(generation, 7);
                break;
            }
            if let Some(GpuProbeReply::LargeError { message, .. }) = shared.take_gpu_probe_reply() {
                bail!("瓦片构建失败 {message}");
            }
            anyhow::ensure!(
                start.elapsed() < Duration::from_secs(5),
                "重发后没有正式场景"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(tiles.scene_ready());
        shared.set_image_generation(8);
        r.recover_from_device_loss(shared, &snapshot, None, DXGI_ERROR_DEVICE_REMOVED)?;
        assert!(r.tiles.is_none(), "旧代际不能再启动构建");
        println!("tile_recovery preview_before=false ready_generation=7 stale_reissued=false");
        Ok(())
    })
}

#[test]
#[ignore = "独立进程，隐藏 WARP 窗口，关闭和设备移除同时就绪"]
fn shutdown_preempts_pending_removal() -> Result<()> {
    with_device(|r, shared| {
        remove_and_wait(r)?;
        // SAFETY: 首次等待消费了自动复位事件。恢复其已通知状态，渲染器仍持有同一个事件。
        unsafe {
            windows::Win32::System::Threading::SetEvent(*r.removal_event.as_ref().unwrap().handle)?
        };
        shared.request_shutdown();
        r.run(shared)?;
        assert_eq!(shared.counter(Counter::DeviceLostRebuildAttempt), 0);
        assert_eq!(shared.metric_samples(Metric::Present), 0);
        println!("shutdown_and_removal attempts=0 presents=0");
        Ok(())
    })
}

#[test]
#[ignore = "独立进程，隐藏 WARP 窗口，连续重建却没有成功提交"]
fn repeated_loss_before_present_exhausts_budget() -> Result<()> {
    with_device(|r, shared| {
        let snapshot = shared.current_snapshot();
        // 状态对照直接调用恢复入口，模拟每次新设备都在首次成功提交前再度失效。
        let mut recover =
            || r.recover_from_device_loss(shared, &snapshot, None, DXGI_ERROR_DEVICE_REMOVED);
        for _ in 0..3 {
            recover()?;
        }
        let fourth = recover();
        assert_eq!(shared.counter(Counter::DeviceLostRebuildAttempt), 3);
        assert_eq!(shared.counter(Counter::DeviceLostRebuildSucceeded), 3);
        assert_eq!(shared.counter(Counter::DeviceLostBudgetExhausted), 1);
        assert_eq!(shared.metric_samples(Metric::Present), 0);
        assert!(fourth.is_err());
        println!("no_present attempts=3 constructed=3 exhausted=1 presents=0");
        Ok(())
    })
}

#[test]
#[ignore = "独立进程，隐藏 WARP 窗口，延迟答复后检查 GIF 第二帧"]
fn removal_restarts_gif_after_delayed_reply() -> Result<()> {
    use crate::image::{
        ComMta,
        animation::{AnimationWorker, fixture},
        memory::CpuMemory,
    };
    let _com = ComMta::initialize()?;
    let dir = crate::image::gif_tests::Directory::new()?;
    let path = dir.0.join("device.gif");
    let mut frames = fixture::repeated([64, 64], 2, false);
    for frame in &mut frames {
        frame.delay = 100;
    }
    fixture::write(&path, [64, 64], &frames, None)?;
    let poster = Arc::new(crate::image::gif_tests::decode(&path)?);
    with_device(|r, shared| {
        let memory = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
        r.playback = Some(animation::Player::new(AnimationWorker::new(memory)));
        shared.set_image_generation(9);
        shared.set_image(9, Arc::clone(&poster), Instant::now(), false);
        let on12 = r.device.cast::<ID3D11On12Device2>()?;
        // SAFETY: 只取得此测试创建的 WARP 引用，D3D12 设备允许跨线程调用。
        let base: ID3D12Device5 = unsafe { on12.GetD3D12Device()? };
        let (run, observed) = std::thread::scope(|scope| {
            let observer = scope.spawn(move || {
                let result = (|| -> Result<()> {
                    wait_until(|| shared.counter(Counter::AnimationStarted) == 1)?;
                    anyhow::ensure!(shared.metric_samples(Metric::Present) == 1);
                    // SAFETY: 只移除测试进程的 WARP 设备，渲染线程持有上层接口。
                    unsafe { base.RemoveDevice() };
                    wait_until(|| shared.metric_samples(Metric::Present) >= 2)?;
                    let Some(GpuProbeReply::Miss(request)) = shared.take_gpu_probe_reply() else {
                        bail!("未请求补图");
                    };
                    anyhow::ensure!(request.generation == 9 && request.identity == poster.source);
                    // 等待无图补帧之后的动画处理结束，再从独立线程回复同代际的首帧。
                    wait_until(|| !shared.animation_control().2.available)?;
                    std::thread::sleep(Duration::from_millis(100));
                    anyhow::ensure!(shared.counter(Counter::AnimationPresented) == 0);
                    shared.set_image(9, poster, request.requested_at, true);
                    wait_until(|| shared.metric_samples(Metric::Present) >= 3)?;
                    let advanced = wait_until(|| shared.counter(Counter::AnimationPresented) >= 1);
                    println!(
                        "delayed_gif generation=9 starts={} animated_presents={} total_presents={}",
                        shared.counter(Counter::AnimationStarted),
                        shared.counter(Counter::AnimationPresented),
                        shared.metric_samples(Metric::Present)
                    );
                    advanced.context("异步补图后动画停在首帧")
                })();
                shared.request_shutdown();
                result
            });
            (r.run(shared), observer.join())
        });
        run?;
        observed.map_err(|_| anyhow!("观察线程异常"))??;
        assert_eq!(shared.counter(Counter::DeviceLostRebuildSucceeded), 1);
        assert_eq!(shared.counter(Counter::AnimationStarted), 2);
        let frames = FRAMES.take().unwrap();
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0], [255, 0, 0, 255].repeat(4096));
        assert_eq!(frames[2], frames[0]);
        assert_eq!(frames[3], [0, 255, 0, 255].repeat(4096));
        Ok(())
    })
}
