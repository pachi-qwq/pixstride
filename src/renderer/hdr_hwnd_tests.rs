//! 仅供隔离桌面显式执行。严格版显示窗口但不激活，离屏版保持隐藏。两者均在 Present 前读回后缓冲。

use super::*;
use crate::image::{
    gif_tests::Directory,
    worker::{ImageLoader, LoaderMessage},
};
use std::{path::Path, time::Duration};
use windows::Win32::Graphics::Dxgi::{
    Common::{DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_R16G16B16A16_FLOAT},
    DXGI_ERROR_DEVICE_REMOVED, IDXGIOutput6,
};

#[derive(Default)]
pub(super) struct Probe {
    pub(super) queries: u32,
    pub(super) simulate_sdr: bool,
    pub(super) inject_at: Option<u64>,
    pub(super) bytes: Vec<u8>,
    pub(super) raw: Option<HRESULT>,
}

const WIDTH: u32 = 64;
const HEIGHT: u32 = 32;

fn fixture(path: &Path, hdr: bool) -> Result<()> {
    let mut enc = png::Encoder::new(std::fs::File::create(path)?, WIDTH, HEIGHT);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(if hdr {
        png::BitDepth::Sixteen
    } else {
        png::BitDepth::Eight
    });
    let mut writer = enc.write_header()?;
    if hdr {
        writer.write_chunk(png::chunk::cICP, &[9, 16, 0, 1])?;
    }
    let mut row = Vec::new();
    for x in 0..WIDTH {
        if hdr {
            // 四条等宽竖带，依次是 0、100、1000 和 10000 nit。
            let v = [0u16, 33297, 49271, 65535][x as usize / 16];
            row.extend([v, v, v, 65535].into_iter().flat_map(u16::to_be_bytes));
        } else {
            row.extend_from_slice(&[17, 91, 203, 255]);
        }
    }
    writer.write_image_data(&row.repeat(HEIGHT as usize))?;
    writer.finish()?;
    Ok(())
}

// 手动消费 UI 消息，避免运行窗口消息循环。文件身份、WIC、CPU 缓存和 GPU 上传走正式代码。
fn upload(
    r: &mut Renderer,
    shared: &Shared,
    loader: &ImageLoader,
    path: &Path,
    generation: u64,
    restore: bool,
) -> Result<()> {
    if restore {
        let Some(GpuProbeReply::Miss(selection)) = shared.take_gpu_probe_reply() else {
            bail!("重建没有请求重新上传当前图片")
        };
        assert_eq!(selection.generation, generation);
        assert_eq!(selection.path, path);
        loader.request_decode(selection);
    } else {
        shared.set_image_generation(generation);
        loader.request_open(generation, path.into(), Instant::now(), Default::default());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        anyhow::ensure!(Instant::now() < deadline, "等待解码超时");
        match loader.try_receive() {
            Some(LoaderMessage::IdentityResolved {
                generation: g,
                path: p,
                requested_at,
                preloads,
                result,
            }) if g == generation => {
                assert_eq!(p, path);
                loader.request_decode(ResolvedSelection {
                    generation,
                    path: p,
                    requested_at,
                    preloads,
                    identity: result.map_err(anyhow::Error::msg)?,
                });
            }
            Some(LoaderMessage::Current {
                generation: g,
                path: p,
                requested_at,
                result,
                raw_mismatch,
            }) if g == generation => {
                assert!(raw_mismatch.is_none());
                assert_eq!(p, path);
                let (image, hit) = result.map_err(anyhow::Error::msg)?;
                if restore {
                    assert!(hit, "重建后没有命中当前图的 CPU 缓存");
                }
                assert_eq!(
                    image.format,
                    if generation == 1 {
                        PixelFormat::Rgba16Pq2020
                    } else {
                        PixelFormat::Bgra8Premultiplied
                    }
                );
                shared.set_image(generation, image, requested_at, hit);
                let (accepted, image, _) =
                    shared.take_pending().image.context("未收到待上传图片")?;
                assert_eq!(accepted, generation);
                assert!(shared.can_present_image_generation(generation));
                r.upload_image(image, true, shared)?;
                r.selection_generation = Some(generation);
                shared
                    .activate_view(generation, (WIDTH, HEIGHT), ViewOrientation::IDENTITY)
                    .context("激活图片失败")?;
                return Ok(());
            }
            Some(LoaderMessage::Large { .. }) => bail!("测试小图误入大图路径"),
            Some(LoaderMessage::Fatal(error)) => bail!("{error}"),
            _ => std::thread::sleep(Duration::from_millis(2)),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Check {
    Strict,
    Offscreen,
}

impl Check {
    fn verify_status(self, r: &Renderer, label: &str) -> Result<()> {
        use windows::Win32::Foundation::{DXGI_STATUS_OCCLUDED, S_OK};
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        let probe = r.hdr_probe.as_ref().unwrap();
        if self == Self::Strict {
            assert_eq!(probe.raw, Some(HRESULT(0)), "{label} Present 没有返回 S_OK");
            return Ok(());
        }
        // SAFETY: ProbeWindow 由本线程持有，析构晚于 Renderer。这里只查询 HWND 可见性。
        let visible = unsafe { IsWindowVisible(r.hwnd) }.as_bool();
        let raw = probe.raw.context("未记录本帧的 Present 返回码")?;
        let status = match raw {
            S_OK => "S_OK",
            DXGI_STATUS_OCCLUDED => "DXGI_STATUS_OCCLUDED",
            _ => bail!("{label} 离屏 Present 返回意外状态 {raw:?}"),
        };
        println!(
            "HDR_HWND_OFFSCREEN {label} visible={visible} raw={} {status} scanout=unverified",
            device_lost::hex(raw)
        );
        assert!(!visible, "离屏探针的 HWND 应保持隐藏");
        Ok(())
    }
}

fn verify_present(
    check: Check,
    r: &mut Renderer,
    shared: &Shared,
    label: &str,
    expected: color_output::Levels,
) -> Result<()> {
    let before = shared.metric_samples(Metric::Present);
    let generation = shared.image_generation();
    let probe = r.hdr_probe.as_mut().unwrap();
    probe.bytes.clear();
    probe.raw = None;
    assert!(matches!(
        r.draw(&shared.current_snapshot(), shared)?,
        DrawOutcome::Presented
    ));
    let probe = r.hdr_probe.as_ref().unwrap();
    check.verify_status(r, label)?;
    assert_eq!(shared.metric_samples(Metric::Present), before + 1);
    assert_eq!(shared.presented_generation(), generation);
    assert_eq!(r.output.levels(), expected);
    let chain = r.swap_chain.as_ref().context("缺失 HWND 交换链")?;
    // SAFETY: 当前线程持有交换链和窗口。查询不保留后缓冲，不会影响后续重建。
    let desc = unsafe {
        assert_eq!(chain.GetHwnd()?, r.hwnd);
        chain.GetDesc1()?
    };
    let fp = expected.peak > 0.;
    assert_eq!((desc.Width, desc.Height), (WIDTH, HEIGHT));
    assert_eq!(
        desc.Format,
        if fp {
            DXGI_FORMAT_R16G16B16A16_FLOAT
        } else {
            DXGI_FORMAT_R8G8B8A8_UNORM
        }
    );
    let bpp = if fp { 8 } else { 4 };
    assert_eq!(probe.bytes.len(), (WIDTH * HEIGHT) as usize * bpp);
    let mut samples = Vec::new();
    for stripe in 0..4 {
        let offset = (WIDTH as usize * 16 + 16 * stripe + 8) * bpp;
        let pixel = &probe.bytes[offset..offset + bpp];
        if generation == 2 {
            assert_eq!(pixel, [17, 91, 203, 255]);
            samples.push(f32::from(pixel[0]));
        } else if fp {
            let source = [0., 100., 1000., 10000.][stripe];
            let peak = expected.peak;
            let knee = 0.75 * peak;
            let nits = if source <= knee || peak >= 10000. {
                source
            } else {
                peak - (peak - knee).powi(2) / (source + peak - 2. * knee)
            };
            for c in 0..3 {
                let actual = color_tests::half(pixel, c) * 80.;
                assert!(
                    (actual - nits).abs() <= 0.5 + 0.003 * nits,
                    "{label} {stripe} {actual} / {nits}"
                );
            }
            assert_eq!(color_tests::half(pixel, 3), 1.);
            samples.push(color_tests::half(pixel, 0) * 80.);
        } else {
            let value = [0, 188, 245, 254][stripe];
            assert!(
                pixel[..3].iter().all(|x| x.abs_diff(value) <= 1),
                "{label} {pixel:?}"
            );
            assert_eq!(pixel[3], 255);
            samples.push(f32::from(pixel[0]));
        }
    }
    let tag = if check == Check::Offscreen {
        "HDR_HWND_OFFSCREEN"
    } else {
        "HDR_HWND"
    };
    println!(
        "{tag} {label} format={:?} levels={expected:?} queries={} present={} samples={samples:?}",
        desc.Format, probe.queries, r.present_calls
    );
    Ok(())
}

#[test]
#[ignore = "仅限隔离桌面，显示 HWND 但不激活，严格要求每次原始 Present 返回 S_OK"]
fn release_hdr_hwnd_recovery() -> Result<()> {
    run_recovery(Check::Strict)
}

/// 隐藏窗口可能返回遮挡状态。这里只证明 Present 前的像素和设备重建，不能证明上屏。
#[test]
#[ignore = "仅隔离桌面，隐藏 HWND 离屏读回，允许遮挡，不能证明上屏"]
fn release_hdr_hwnd_offscreen_recovery() -> Result<()> {
    run_recovery(Check::Offscreen)
}

// 仅给当前交换链提供模拟的显示参数。即使桌面处于 SDR，也要实际切换 FP16
// 与 RGBA8，并检查两种后缓冲。下次显示失效或重建设备后须重新查询真实输出。
fn offscreen_hdr(r: &mut Renderer, shared: &Shared, label: &str) -> Result<()> {
    let levels = color_output::Levels::hdr(600., Some(2500));
    assert!(r.output.needs_resize(true, true, || levels));
    r.resize_resources(WIDTH, HEIGHT, false, shared)?;
    verify_present(Check::Offscreen, r, shared, label, levels)
}

fn run_recovery(check: Check) -> Result<()> {
    let dir = Directory::new()?;
    let hdr = dir.0.join("hdr.png");
    let ordinary = dir.0.join("ordinary.png");
    fixture(&hdr, true)?;
    fixture(&ordinary, false)?;
    // 设备重建用 SourceIdentity 的规范路径重发请求。首次打开沿用同一种路径表示，
    // 便于逐字核对两次交付的文件名；普通路径在 UI 层的匹配另验。
    let hdr = hdr.canonicalize()?;
    let ordinary = ordinary.canonicalize()?;
    let (shared, _wake) = crate::app::tests::test_shared()?;
    shared.resize(WIDTH, HEIGHT);
    shared.set_view_mode(ViewMode::NativePixels);
    let loader = ImageLoader::start(ImageBudget::default(), shared.clone())?;
    let window = tests::ProbeWindow::new()?;
    if check == Check::Strict {
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, SW_SHOWNOACTIVATE, ShowWindow,
        };
        // 仅限隔离桌面。隐藏的 HWND 可能收到 DXGI_STATUS_OCCLUDED，严格版仍要求 S_OK。
        // SAFETY: 当前测试线程持有刚创建的 HWND，窗口在 Renderer 之后销毁。只显示自己的
        // 窗口且不激活。ShowWindow 返回之前的可见状态，调用后另查当前状态。
        let visible = unsafe {
            let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
            IsWindowVisible(window.0).as_bool()
        };
        assert!(visible, "严格版探针窗口未显示");
        println!("HDR_HWND visible={visible} show=SW_SHOWNOACTIVATE");
    }
    let mut r = Renderer::new(window.0, &shared, Instant::now())?;
    r.resize_resources(WIDTH, HEIGHT, false, &shared)?;
    r.hdr_probe = Some(Probe::default());
    upload(&mut r, &shared, &loader, &hdr, 1, false)?;
    // SAFETY: 只对当前测试线程持有的交换链读取输出描述，COM 引用在重建前释放。
    let desc = unsafe {
        r.swap_chain
            .as_ref()
            .unwrap()
            .GetContainingOutput()?
            .cast::<IDXGIOutput6>()?
            .GetDesc1()?
    };
    let real = color_output::display_levels(window.0);
    assert_eq!(
        real.peak > 0.,
        desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    );
    println!(
        "HDR_HWND system={:?} bpc={} peak={} selected={real:?}",
        desc.ColorSpace, desc.BitsPerColor, desc.MaxLuminance
    );
    verify_present(check, &mut r, &shared, "open", real)?;
    if check == Check::Offscreen {
        offscreen_hdr(&mut r, &shared, "forced-hdr")?;
    }

    // 与 WM_DISPLAYCHANGE 走同一个失效入口。模拟值只作用于本 Renderer。
    r.hdr_probe.as_mut().unwrap().simulate_sdr = true;
    shared.invalidate_output();
    verify_present(check, &mut r, &shared, "simulated-sdr", Default::default())?;
    r.hdr_probe.as_mut().unwrap().simulate_sdr = false;
    shared.invalidate_output();
    verify_present(check, &mut r, &shared, "display-restored", real)?;
    assert_eq!(r.hdr_probe.as_ref().unwrap().queries, 3);

    // 保留旧设备的引用以比较 COM 身份，不保留交换链或后缓冲引用。
    let old_device = if check == Check::Offscreen {
        offscreen_hdr(&mut r, &shared, "before-reset-hdr")?;
        Some(r.device.clone())
    } else {
        None
    };
    let snapshot = shared.current_snapshot();
    let before = shared.metric_samples(Metric::Present);
    let probe = r.hdr_probe.as_mut().unwrap();
    probe.raw = None;
    probe.inject_at = Some(r.present_calls + 1);
    let DrawOutcome::DeviceLost {
        present,
        device_reason,
    } = r.draw(&snapshot, &shared)?
    else {
        bail!("未触发设备重建")
    };
    check.verify_status(&r, "before-injection")?;
    assert_eq!(present, DXGI_ERROR_DEVICE_REMOVED);
    assert_eq!(r.present_seam_fired, 1);
    assert_eq!(shared.metric_samples(Metric::Present), before);
    r.recover_from_device_loss(&shared, &snapshot, present, device_reason)?;
    if let Some(old) = old_device {
        assert_ne!(old, r.device, "恢复后仍在使用旧 D3D11 设备");
        println!("HDR_HWND_OFFSCREEN injected=DXGI_ERROR_DEVICE_REMOVED device_replaced=true");
    }
    assert!(r.image_cache.is_empty());
    assert_eq!(r.output.levels(), Default::default());
    upload(&mut r, &shared, &loader, &hdr, 1, true)?;
    verify_present(check, &mut r, &shared, "device-restored", real)?;
    assert_eq!(r.hdr_probe.as_ref().unwrap().queries, 4);
    if check == Check::Offscreen {
        offscreen_hdr(&mut r, &shared, "after-reset-hdr")?;
    }
    upload(&mut r, &shared, &loader, &ordinary, 2, false)?;
    verify_present(check, &mut r, &shared, "ordinary", Default::default())?;
    assert_eq!(r.hdr_probe.as_ref().unwrap().queries, 4);
    assert_eq!(
        r.present_calls,
        if check == Check::Offscreen { 9 } else { 6 }
    );
    Ok(())
}
