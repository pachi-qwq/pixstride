//! 只在渲染线程查询当前显示器并设置交换链，不改变系统 HDR 设置。
use super::*;
use windows::Win32::Graphics::{
    Dxgi::{
        Common::*, CreateDXGIFactory1, DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT,
        IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3,
    },
    Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
};

/// 换屏时重新枚举。旧工厂可能仍保留改变 HDR 设置之前的输出描述，
/// 只枚举渲染设备的适配器也会漏掉另一块显卡连接的显示器。
pub(super) fn hdr_enabled(hwnd: HWND) -> bool {
    // SAFETY: UI 在线程退出前保留 hwnd。枚举出的工厂、适配器和输出都在本线程释放。
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return false;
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
                        return desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                    }
                }
            }
        }
    }
    false
}

/// active 只描述已成功设置的交换链。新设备从默认 SDR 开始，首次显示高精度图时才查询。
#[derive(Default)]
pub(super) struct Output {
    pub(super) active: bool,
    available: Option<bool>,
    requested: bool,
}

impl Output {
    pub(super) fn needs_resize(
        &mut self,
        high: bool,
        changed: bool,
        detect: impl FnOnce() -> bool,
    ) -> bool {
        if changed {
            self.available = None;
        }
        self.requested = high && *self.available.get_or_insert_with(detect);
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
            self.available = Some(false);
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
    fn switch_display_and_rebuild_invalidate_cached_hdr_support() {
        let mut out = Output::default();
        assert!(!out.needs_resize(false, false, || panic!("普通图无需枚举")));
        assert!(!out.needs_resize(true, true, || false));
        assert!(!out.needs_resize(true, false, || panic!("不重复枚举")));
        assert!(out.needs_resize(true, true, || true));
        out.active = true;
        assert!(!out.needs_resize(true, false, || panic!("不重复枚举")));
        assert!(out.needs_resize(false, false, || panic!("普通图恢复 SDR")));
        assert!(out.needs_resize(true, true, || false));
        let mut rebuilt = Output::default();
        assert!(rebuilt.needs_resize(true, false, || true));
    }
}
