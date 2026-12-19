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
            anyhow::ensure!(frames.len() < 3, "空闲窗口意外持续出帧");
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
