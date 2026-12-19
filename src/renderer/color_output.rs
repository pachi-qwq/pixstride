//! 只在渲染线程查询当前显示器并设置交换链，不改变系统 HDR 设置。
use super::*;
use windows::Win32::Graphics::{
    Dxgi::{
        Common::*, CreateDXGIFactory1, DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT,
        IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3,
    },
    Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
};

/// 峰值为零表示 SDR。Windows 的 SDRWhiteLevel 以 80 nit 的千分之一为单位。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Levels {
    pub(super) peak: f32,
    pub(super) white_scale: f32,
}

impl Levels {
    pub(super) fn hdr(peak: f32, white: Option<u32>) -> Self {
        let peak = if (80.0..=10000.0).contains(&peak) {
            peak
        } else {
            1000.0
        };
        let white_scale = white.filter(|&value| value > 0).unwrap_or(1000) as f32 / 1000.0;
        Self {
            peak,
            white_scale: white_scale.min(peak / 80.0),
        }
    }
}

// DXGI 给出 GDI 源名称，白点查询却要目标的适配器和 ID。克隆模式可能
// 有多个目标，无法唯一确定时采用参考白，避免读取另一块屏幕的设置。
fn sdr_white(name: &[u16; 32]) -> Option<u32> {
    use windows::Win32::Devices::Display::*;
    let (mut n, mut m) = (0, 0);
    let flags = QDC_ONLY_ACTIVE_PATHS;
    // SAFETY: 系统只写入两个独立的计数槽。拓扑在两次调用之间改变时放弃本次查询。
    unsafe { GetDisplayConfigBufferSizes(flags, &mut n, &mut m) }
        .ok()
        .ok()?;
    if !(1..=256).contains(&n) || !(1..=1024).contains(&m) {
        return None;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
    // SAFETY: 两个数组的长度分别与 n、m 一致，查询期间不移动。活动路径查询不接收拓扑 ID。
    unsafe {
        QueryDisplayConfig(
            flags,
            &mut n,
            paths.as_mut_ptr(),
            &mut m,
            modes.as_mut_ptr(),
            None,
        )
    }
    .ok()
    .ok()?;
    let mut found = None;
    for path in &paths[..n as usize] {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: header 是 repr(C) 请求的首字段，类型和大小与整个 source 匹配。
        if unsafe { DisplayConfigGetDeviceInfo(&raw mut source.header) } != 0 {
            continue;
        }
        let same = source
            .viewGdiDeviceName
            .iter()
            .take_while(|&&v| v != 0)
            .eq(name.iter().take_while(|&&v| v != 0));
        if !same {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(path.targetInfo);
    }
    let target = found?;
    let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
            adapterId: target.adapterId,
            id: target.id,
        },
        ..Default::default()
    };
    // SAFETY: 请求类型及长度对应栈上的完整 white 结构，系统同步写回亮度值。
    (unsafe { DisplayConfigGetDeviceInfo(&raw mut white.header) } == 0)
        .then_some(white.SDRWhiteLevel)
}

/// 换屏时重新枚举。旧工厂可能仍保留改变 HDR 设置之前的输出描述，
/// 只枚举渲染设备的适配器也会漏掉另一块显卡连接的显示器。
pub(super) fn display_levels(hwnd: HWND) -> Levels {
    // SAFETY: UI 在线程退出前保留 hwnd。枚举出的工厂、适配器和输出都在本线程释放。
    unsafe { monitor_levels(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) }
}

fn monitor_levels(monitor: windows::Win32::Graphics::Gdi::HMONITOR) -> Levels {
    // SAFETY: monitor 只用于比较，工厂、适配器和输出接口均由本线程持有。
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return Levels::default();
        };
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let mut j = 0;
            while let Ok(output) = adapter.EnumOutputs(j) {
                j += 1;
                let Ok(output) = output.cast::<IDXGIOutput6>() else {
                    continue;
                };
                if let Ok(desc) = output.GetDesc1() {
                    if desc.Monitor == monitor && desc.AttachedToDesktop.as_bool() {
                        return if desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
                            Levels::hdr(desc.MaxLuminance, sdr_white(&desc.DeviceName))
                        } else {
                            Levels::default()
                        };
                    }
                }
            }
        }
    }
    Levels::default()
}

/// active 只描述已成功设置的交换链。新设备从默认 SDR 开始，首次显示高精度图时才查询。
#[derive(Default)]
pub(super) struct Output {
    pub(super) active: bool,
    available: Option<Levels>,
    requested: bool,
}

impl Output {
    pub(super) fn reset_device(&mut self) {
        *self = Self::default();
    }
    pub(super) fn levels(&self) -> Levels {
        if self.active {
            self.available.unwrap_or_default()
        } else {
            Levels::default()
        }
    }

    pub(super) fn needs_resize(
        &mut self,
        high: bool,
        changed: bool,
        detect: impl FnOnce() -> Levels,
    ) -> bool {
        if changed {
            self.available = None;
        }
        self.requested = high && self.available.get_or_insert_with(detect).peak > 0.0;
        self.requested != self.active || (changed && self.active)
    }

    // 调用方已解绑旧的后缓冲并释放 RTV。任何一步不支持 HDR，都先恢复 SDR 再绘制。
    pub(super) fn resize(
        &mut self,
        chain: &IDXGISwapChain2,
        width: u32,
        height: u32,
        flags: DXGI_SWAP_CHAIN_FLAG,
    ) -> Result<()> {
        let resize = |format| {
            // SAFETY: 交换链和上下文由当前线程独占，尺寸非零，沿用创建时的缓冲数量和标志。
            unsafe { chain.ResizeBuffers(0, width, height, format, flags) }
        };
        if self.requested {
            let linear = DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
            let enabled = chain.cast::<IDXGISwapChain3>().and_then(|chain3| {
                resize(DXGI_FORMAT_R16G16B16A16_FLOAT)?;
                // SAFETY: 在更改格式后查询同一交换链的呈现支持，成功时才声明线性 scRGB。
                unsafe {
                    if chain3.CheckColorSpaceSupport(linear)?
                        & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32
                        == 0
                    {
                        return Ok(false);
                    }
                    chain3.SetColorSpace1(linear)?;
                }
                Ok(true)
            });
            if matches!(enabled, Ok(true)) {
                self.active = true;
                return Ok(());
            }
            // 直到下一次显示变更或设备重建才重试，防止平移期间反复重建后缓冲。
            self.available = Some(Levels::default());
            self.requested = false;
        }
        resize(DXGI_FORMAT_R8G8B8A8_UNORM).context("调整 SDR 交换链缓冲区失败")?;
        if self.active {
            let chain3 = chain.cast::<IDXGISwapChain3>()?;
            // SAFETY: 当前线程刚恢复 RGBA8，必须同步恢复 sRGB 输出，不能沿用线性解释。
            unsafe { chain3.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709) }?;
        }
        self.active = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "只读查询活动输出，不创建窗口，不更改设置"]
    fn active_output_reports_color_space_and_white_level() -> Result<()> {
        let mut count = 0;
        // SAFETY: COM 引用在调用线程创建和释放，描述按值返回。只读当前桌面的输出信息。
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>()?;
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let mut j = 0;
                while let Ok(output) = adapter.EnumOutputs(j) {
                    j += 1;
                    let desc = output.cast::<IDXGIOutput6>()?.GetDesc1()?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let levels = monitor_levels(desc.Monitor);
                    println!(
                        "output bpc={} color={:?} max_nits={} white_raw={:?} selected={levels:?}",
                        desc.BitsPerColor,
                        desc.ColorSpace,
                        desc.MaxLuminance,
                        sdr_white(&desc.DeviceName)
                    );
                    assert_eq!(
                        levels.peak > 0.,
                        desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                    );
                    count += 1;
                }
            }
        }
        assert!(count > 0);
        Ok(())
    }

    #[test]
    fn switch_display_and_rebuild_invalidate_cached_hdr_support() {
        let mut out = Output::default();
        assert!(!out.needs_resize(false, false, || panic!("普通图无需枚举")));
        assert!(!out.needs_resize(true, true, Levels::default));
        assert!(!out.needs_resize(true, false, || panic!("不重复枚举")));
        assert!(out.needs_resize(true, true, || Levels::hdr(1000., None)));
        out.active = true;
        assert!(!out.needs_resize(true, false, || panic!("不重复枚举")));
        assert!(out.needs_resize(false, false, || panic!("普通图恢复 SDR")));
        assert!(out.needs_resize(true, true, Levels::default));
        let mut rebuilt = Output::default();
        assert!(rebuilt.needs_resize(true, false, || Levels::hdr(1000., None)));
    }
}
