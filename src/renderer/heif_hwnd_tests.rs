//! HEIF 合成图经正式加载器、纹理上传、交换链和 Present 验证。测试本身不改桌面设置。

use super::*;
use std::cell::Cell;
use windows::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const SIZE: (u32, u32) = (512, 64);
const FILES: [&str; 3] = ["pq12.heic", "heif-p3-pq.heic", "heif-p3-pq.avif"];

thread_local! {
    // 消息只在本测试拥有窗口的线程内计数，不在回调里触发重画或重新协商。
    static CHANGES: Cell<(u32,u32)> = const { Cell::new((0,0)) };
}

unsafe extern "system" fn observe(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if matches!(msg, WM_DISPLAYCHANGE | WM_SETTINGCHANGE) {
        let (d, s) = CHANGES.get();
        CHANGES.set((
            d + u32::from(msg == WM_DISPLAYCHANGE),
            s + u32::from(msg == WM_SETTINGCHANGE),
        ));
    }
    // SAFETY: 同一线程保留系统给出的全部参数，继续调用正式窗口过程。
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

fn pump(hwnd: HWND) {
    let mut msg = MSG::default();
    // SAFETY: 仅取本测试线程自有 HWND 的消息，msg 在分派期间有效。
    unsafe {
        while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

// 正式主窗口只在测试线程持有的 WindowContext 存活期间存在。缩小窗口，保留
// 512×64 的交换链缓冲，按原图坐标检查每个色块，不把桌面缩放混入比较。
fn prepare_window(hwnd: HWND, hidden: bool) -> Result<()> {
    // SAFETY: 窗口尚未显示，属于本测试线程。仅摘除本窗口菜单并释放其所有权。
    unsafe {
        let menu = GetMenu(hwnd);
        if !menu.is_invalid() {
            SetMenu(hwnd, None)?;
            DestroyMenu(menu)?;
        }
        SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as isize);
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flags = (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0 as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | flags);
        assert_eq!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & flags, flags);
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            64,
            48,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED,
        )?;
        anyhow::ensure!(
            SetWindowSubclass(hwnd, Some(observe), 1, 0).as_bool(),
            "注册显示通知观察器失败"
        );
        let mut rect = windows::Win32::Foundation::RECT::default();
        GetWindowRect(hwnd, &mut rect)?;
        assert_eq!((rect.right - rect.left, rect.bottom - rect.top), (64, 48));
        if !hidden {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            println!("HEIF visible=true WS_EX_NOACTIVATE SW_SHOWNOACTIVATE size=64x48");
        }
        assert_eq!(IsWindowVisible(hwnd).as_bool(), !hidden);
        assert_ne!(GetForegroundWindow(), hwnd);
    }
    pump(hwnd);
    Ok(())
}

fn pq(code: u16) -> f64 {
    let p = (f64::from(code) / 65535.).powf(32. / 2523.);
    10000. * ((p - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * p)).powf(16384. / 2610.)
}

// 从 RGBA16 的绝对亮度独立计算 scRGB 或 SDR，使用双精度避免 GPU 读数自证。
fn reference([r, g, b]: [f64; 3], peak: f64) -> [f64; 3] {
    let y = 0.2627 * r + 0.678 * g + 0.0593 * b;
    let rgb = [
        1.660491 * r - 0.587641 * g - 0.072850 * b,
        -0.124550 * r + 1.132900 * g - 0.008349 * b,
        -0.018151 * r - 0.100579 * g + 1.118730 * b,
    ];
    if peak > 0. {
        let knee = peak * 0.75;
        let scale = if y > knee && peak < 10000. {
            (peak - (peak - knee).powi(2) / (y + peak - 2. * knee)) / y
        } else {
            1.
        };
        return rgb.map(|v| v * scale);
    }
    rgb.map(|v| {
        let x = (v / (100. + y)).clamp(0., 1.);
        let s = if x <= 0.0031308 {
            12.92 * x
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        };
        (s * 255.).round()
    })
}

fn verify_pixels(file: &str, image: &DecodedImage, bytes: &[u8], peak: f32) {
    let hdr = peak > 0.;
    let step = if hdr { 8 } else { 4 };
    assert_eq!(bytes.len(), 512 * 64 * step);
    assert_eq!(image.stride, 4096);
    let software = file == FILES[0];
    let points = if software {
        [(0, 8), (256, 8), (511, 8), (448, 48)]
    } else {
        [(64, 48), (192, 48), (320, 48), (448, 48)]
    };
    let mut samples = Vec::new();
    for (i, (x, y)) in points.into_iter().enumerate() {
        let index = y * 512 + x;
        let src = &image.pixels[8 * index..][..8];
        let codes = [0, 2, 4].map(|c| u16::from_le_bytes([src[c], src[c + 1]]));
        assert_eq!(&src[6..], &[255, 255]);
        let nits = codes.map(pq);
        if software {
            // 两档高光必须与软件解码夹具逐码一致。两者均无法由 WIC 的
            // 10 位整数按 copy_hdr10 的公式展开得到，拒绝只凭 RGBA16 声称精度。
            if i >= 2 {
                assert_eq!(codes, [[49099; 3], [57613; 3]][i - 2]);
                assert!(!(0..=1023u32).any(|v| (v * 65535 + 511) / 1023 == u32::from(codes[0])));
            }
        } else {
            // P3-D65 合成色块经 XYZ 转换到 BT.2020，沿用解码专项的误差范围。
            let target = [
                [739.64, 44.88, 0.],
                [194.86, 924.05, 17.27],
                [46.68, 12.24, 965.09],
                [981.18; 3],
            ][i];
            for (v, t) in nits.into_iter().zip(target) {
                assert!((v - t).abs() <= 4. + 0.025 * t, "{file} {i}: {nits:?}");
            }
        }
        let expected = reference(nits, f64::from(peak));
        let px = &bytes[index * step..][..step];
        let actual = if hdr {
            assert_eq!(color_tests::half(px, 3), 1.);
            [0, 1, 2].map(|c| f64::from(color_tests::half(px, c)) * 80.)
        } else {
            assert_eq!(px[3], 255);
            [0, 1, 2].map(|c| f64::from(px[c]))
        };
        for (v, t) in actual.into_iter().zip(expected) {
            let tolerance = if hdr { 0.15 + 0.003 * t.abs() } else { 1. };
            assert!(
                (v - t).abs() <= tolerance,
                "{file} ({x},{y}) codes={codes:?} actual={actual:?} expected={expected:?}"
            );
        }
        println!("HEIF {file} ({x},{y}) codes={codes:?} source_nits={nits:.3?} gpu={actual:.4?}");
        samples.push(actual);
    }
    if software {
        assert!(samples.windows(2).all(|p| p[0][0] < p[1][0]));
    } else if hdr {
        assert!(samples[0][1] < 0. && samples[0][2] < 0. && samples[0][0] > samples[3][0]);
    }
}

// 交换链所属工厂在桌面切换后可能仍缓存旧的输出信息。按实际承载窗口的
// HMONITOR 从新工厂取得当前描述，同时记录旧描述，不能拿旧色域判断新帧。
fn current_output(
    chain: &IDXGISwapChain2,
) -> Result<windows::Win32::Graphics::Dxgi::DXGI_OUTPUT_DESC1> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    // SAFETY: 本线程持有交换链和枚举所得 COM 引用，描述按值复制，显示器句柄只用于比较。
    unsafe {
        let cached = chain
            .GetContainingOutput()?
            .cast::<IDXGIOutput6>()?
            .GetDesc1()?;
        let factory = CreateDXGIFactory1::<IDXGIFactory1>()?;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let mut j = 0;
            while let Ok(output) = adapter.EnumOutputs(j) {
                j += 1;
                let desc = output.cast::<IDXGIOutput6>()?.GetDesc1()?;
                if desc.Monitor == cached.Monitor && desc.AttachedToDesktop.as_bool() {
                    println!(
                        "HEIF chain_output={:?} current_output={:?}",
                        cached.ColorSpace, desc.ColorSpace
                    );
                    return Ok(desc);
                }
            }
        }
    }
    bail!("当前活动输出中找不到交换链所在显示器")
}

fn present(
    r: &mut Renderer,
    shared: &Shared,
    file: &str,
    image: &DecodedImage,
    levels: color_output::Levels,
    hidden: bool,
) -> Result<()> {
    let before = shared.metric_samples(Metric::Present);
    let probe = r.hdr_probe.as_mut().unwrap();
    probe.raw = None;
    probe.bytes.clear();
    assert!(!probe.simulate_sdr && probe.inject_at.is_none());
    assert!(matches!(
        r.draw(&shared.current_snapshot(), shared)?,
        DrawOutcome::Presented
    ));
    let probe = r.hdr_probe.as_ref().unwrap();
    let chain = r.swap_chain.as_ref().context("缺失交换链")?;
    // SAFETY: 当前线程持有窗口和交换链，查询仅返回常量及按值复制的描述。
    let (desc, out) = unsafe {
        assert_eq!(chain.GetHwnd()?, r.hwnd);
        assert_eq!(IsWindowVisible(r.hwnd).as_bool(), !hidden);
        assert_ne!(GetForegroundWindow(), r.hwnd);
        (chain.GetDesc1()?, current_output(chain)?)
    };
    if hidden {
        Check::Offscreen(PixelFormat::Rgba16Pq2020).verify_status(r, file)?;
    } else {
        Check::Strict.verify_status(r, file)?;
        let expected = if levels.peak > 0. {
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        } else {
            windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        };
        assert_eq!(out.ColorSpace, expected);
        assert_eq!(color_output::display_levels(r.hwnd), levels);
    }
    assert_eq!(shared.metric_samples(Metric::Present), before + 1);
    assert_eq!(shared.presented_generation(), shared.image_generation());
    assert_eq!(r.output.active, levels.peak > 0.);
    assert_eq!(r.output.levels(), levels);
    assert_eq!((desc.Width, desc.Height), SIZE);
    assert_eq!(
        desc.Format,
        if levels.peak > 0. {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_R8G8B8A8_UNORM
        }
    );
    println!(
        "HEIF frame={} file={file} hidden={hidden} hwnd={:?} chain={:p} color={:?} bpc={} format={:?} levels={levels:?} queries={} raw={:?}",
        r.present_calls,
        r.hwnd,
        chain.as_raw(),
        out.ColorSpace,
        out.BitsPerColor,
        desc.Format,
        probe.queries,
        probe.raw
    );
    verify_pixels(file, image, &probe.bytes, levels.peak);
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Hidden,
    Sdr,
    Hdr,
    Transition,
}

// 仅观察系统广播。测试不设置显示模式，不发送消息，也不替正式窗口调用 invalidate_output。
fn wait_for_change(hwnd: HWND, hdr: bool) -> Result<color_output::Levels> {
    let start = CHANGES.get();
    println!("HEIF_WAIT hdr={hdr} messages={start:?}");
    std::io::Write::flush(&mut std::io::stdout())?;
    let deadline = Instant::now() + Duration::from_secs(9);
    while Instant::now() < deadline {
        pump(hwnd);
        if CHANGES.get() != start {
            let levels = color_output::display_levels(hwnd);
            if (levels.peak > 0.) == hdr {
                let (d, s) = CHANGES.get();
                println!(
                    "HEIF_CHANGE hdr={hdr} WM_DISPLAYCHANGE={} WM_SETTINGCHANGE={}",
                    d - start.0,
                    s - start.1
                );
                return Ok(levels);
            }
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    bail!(
        "等待实际显示切换超时 hdr={hdr} messages={:?}",
        CHANGES.get()
    )
}

fn run(mode: Mode) -> Result<()> {
    let dir = Directory::new()?;
    for file in FILES {
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(file),
            dir.0.join(file),
        )?;
    }
    let (shared, _wake) = crate::app::tests::test_shared()?;
    let loader = ImageLoader::start(ImageBudget::default(), shared.clone())?;
    let hidden = mode == Mode::Hidden;
    // 声明顺序保证 Renderer 先释放，窗口随后销毁，最后才释放窗口过程借用的 Box。
    let mut context = crate::app::tests::window_context(shared.clone());
    context.preferences.remember_window = false;
    let window = tests::ProbeWindow(crate::window::create_main_window(&mut context)?);
    let hwnd = window.0;
    prepare_window(hwnd, hidden)?;
    shared.resize(SIZE.0, SIZE.1);
    shared.set_view_mode(ViewMode::NativePixels);
    let mut r = Renderer::new(hwnd, &shared, Instant::now())?;
    r.resize_resources(SIZE.0, SIZE.1, false, &shared)?;
    r.hdr_probe = Some(Probe::default());
    let chain = r.swap_chain.as_ref().unwrap().as_raw();
    let mut levels = color_output::display_levels(hwnd);
    if !hidden {
        anyhow::ensure!(
            (levels.peak > 0.) == (mode == Mode::Hdr),
            "初始桌面状态不符合用例要求 {levels:?}"
        );
    }
    let stages = match mode {
        Mode::Transition => 3,
        Mode::Hidden => 2,
        _ => 1,
    };
    let mut current = None;
    let mut generation = 0;
    let mut last_view = None;
    for stage in 0..stages {
        let previous = r.hdr_probe.as_ref().unwrap().queries;
        if stage != 0 {
            if hidden {
                levels = color_output::Levels::hdr(600., Some(2500));
                assert!(r.output.needs_resize(true, true, || levels));
                r.resize_resources(SIZE.0, SIZE.1, false, &shared)?;
            } else {
                levels = wait_for_change(hwnd, stage == 1)?;
            }
        }
        // 每轮反向翻图。切换后第一帧保持同一张图、同一纹理和同一选择代际。
        for j in 0..3 {
            let file = FILES[if stage == 1 { 2 - j } else { j }];
            if stage == 0 || j != 0 {
                generation += 1;
                current = Some(upload(
                    &mut r,
                    &shared,
                    &loader,
                    &dir.0.join(file),
                    generation,
                    false,
                    (PixelFormat::Rgba16Pq2020, SIZE),
                )?);
            }
            let image = current.as_ref().unwrap();
            assert!(image.source.path.ends_with(file));
            present(&mut r, &shared, file, image, levels, hidden)?;
            assert_eq!(r.swap_chain.as_ref().unwrap().as_raw(), chain);
            assert_eq!(r.current_image.as_ref(), Some(&image.source));
            let view = r.image_cache[&image.source].0.as_raw();
            if stage != 0 && j == 0 {
                assert_eq!(last_view, Some(view), "模式切换不应重新上传纹理");
            }
            last_view = Some(view);
            if j == 0 && !hidden {
                assert!(
                    r.hdr_probe.as_ref().unwrap().queries > previous,
                    "正式窗口未触发输出重新协商"
                );
            }
        }
        pump(hwnd);
        println!(
            "HEIF_STAGE {stage} hdr={} hidden={hidden} complete",
            levels.peak > 0.
        );
    }
    assert_eq!(r.present_calls, 3 * stages as u64);
    Ok(())
}

#[test]
#[ignore = "隐藏窗口对照，含模拟峰值，不能作为实窗验收"]
fn release_heif_hidden_control() -> Result<()> {
    run(Mode::Hidden)
}

#[test]
#[ignore = "仅获准桌面，不激活窗口，要求系统处于 SDR"]
fn release_heif_sdr() -> Result<()> {
    run(Mode::Sdr)
}

#[test]
#[ignore = "仅获准桌面，不激活窗口，要求系统处于 HDR"]
fn release_heif_hdr() -> Result<()> {
    run(Mode::Hdr)
}

#[test]
#[ignore = "需要外部协调真实 SDR → HDR → SDR 广播，不激活窗口"]
fn release_heif_live_transition() -> Result<()> {
    run(Mode::Transition)
}
