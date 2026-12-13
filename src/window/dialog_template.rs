//! 构造供 User32 同步加载的 Win32 对话框内存模板。

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM},
    Graphics::Gdi::{DEFAULT_CHARSET, LOGFONTW},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::SystemParametersInfoForDpi,
        WindowsAndMessaging::{
            DLGPROC, DS_CENTER, DS_MODALFRAME, DS_SETFONT, DialogBoxIndirectParamW,
            NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN,
            WS_POPUP, WS_SYSMENU, WS_VISIBLE,
        },
    },
};

/// 控件类原子。1 型（`0x00XX`）是 User32 内置类，直接写进模板的 `atom` 字段，
/// 不必也不能给 `WNDCLASS` 名字。
pub(super) const BUTTON: u16 = 0x0080;
/// 编辑框。跳转列表的筛选输入用它，样式里要带 `ES_AUTOHSCROLL`，长文件名才不会把内容挤没。
pub(super) const EDIT: u16 = 0x0081;
pub(super) const STATIC: u16 = 0x0082;
pub(super) const LISTBOX: u16 = 0x0083;
pub(super) const COMBOBOX: u16 = 0x0085;

pub(super) struct DialogTemplate(Vec<u16>);

impl DialogTemplate {
    pub(super) fn new(title: &str, width: u16, height: u16) -> Self {
        Self::with_font(title, width, height, &system_message_font())
    }

    fn with_font(title: &str, width: u16, height: u16, font: &LOGFONTW) -> Self {
        let style = WS_POPUP.0
            | WS_CAPTION.0
            | WS_SYSMENU.0
            | (DS_CENTER | DS_MODALFRAME | DS_SETFONT) as u32;
        // DIALOGEX 保留系统字体的斜体与字符集。User32 自动以正常字重显示。
        let mut words = vec![1, 0xffff, 0, 0, 0, 0, style as u16, (style >> 16) as u16];
        words.extend([0, 0, 0, width, height, 0, 0]);
        words.extend(title.encode_utf16().chain([0]));
        words.extend([
            points_at_96_dpi(font.lfHeight),
            0,
            u16::from(font.lfItalic) | (u16::from(font.lfCharSet.0) << 8),
        ]);
        words.extend(
            font.lfFaceName
                .into_iter()
                .take_while(|&unit| unit != 0)
                .chain([0]),
        );
        Self(words)
    }

    /// 给对话框本身补上 `WS_CLIPCHILDREN`。
    ///
    /// 为什么要有这一条：容器窗口整窗重画时（`InvalidateRect(dialog, None, TRUE)`）会用类背景刷
    /// 擦一遍客户区。不带这一位，擦除范围**包含子窗口所占的那块**，而子窗口只有自己被标脏时
    /// 才会重画——于是自绘的标签条先画好、再被父窗口的擦除刷掉，屏幕上只剩一片与底色相同的空白
    /// （设置窗口实拍：五个标签一个字都不见，但控件矩形与命中都正常）。
    /// 主窗口的画布反馈层此前是同一个病（提交 23f69cf），这条是那一处的对话框版本。
    pub(super) fn clip_children(mut self) -> Self {
        let bits = WS_CLIPCHILDREN.0;
        // 模板头里 style 占第 7、8 个字（低 16 位、高 16 位），与 `with_font` 写入的顺序一致。
        self.0[6] |= (bits & 0xFFFF) as u16;
        self.0[7] |= ((bits >> 16) & 0xFFFF) as u16;
        self
    }

    pub(super) fn add(&mut self, class: u16, id: u16, label: &str, rect: [u16; 4], style: u32) {
        let words = &mut self.0;
        words[8] += 1;
        // DIALOGEX 每个控件记录的起始位置须按 DWORD 对齐。
        if words.len() % 2 != 0 {
            words.push(0);
        }
        let style = style | WS_CHILD.0 | WS_VISIBLE.0;
        words.extend([0, 0, 0, 0, style as u16, (style >> 16) as u16]);
        words.extend(rect);
        let high_id = if id == u16::MAX { u16::MAX } else { 0 };
        words.extend([id, high_id, 0xffff, class]);
        words.extend(label.encode_utf16().chain([0, 0]));
    }

    /// # Safety
    /// owner 必须属于当前 UI 线程。init 所引用的状态必须保持有效，直至回调全部结束。
    pub(super) unsafe fn run(self, owner: HWND, callback: DLGPROC, init: LPARAM) -> Result<isize> {
        // SAFETY: 查询当前进程模块句柄，不读取调用方缓冲区。
        let module = unsafe { GetModuleHandleW(None) }.context("无法获取对话框模块")?;
        let aligned = self.into_aligned_words();
        // SAFETY: aligned 的起始地址与每个控件均按 DWORD 对齐；缓冲在模态调用返回前有效。
        // 调用方保证 owner 属于此 UI 线程，且 init 引用的状态在回调结束前有效。
        let result = unsafe {
            DialogBoxIndirectParamW(
                Some(HINSTANCE(module.0)),
                aligned.as_ptr().cast(),
                Some(owner),
                callback,
                init,
            )
        };
        if result == -1 {
            return Err(std::io::Error::last_os_error()).context("无法打开设置对话框");
        }
        Ok(result)
    }
    fn into_aligned_words(self) -> Vec<u32> {
        self.0
            .chunks(2)
            .map(|word| u32::from(word[0]) | (u32::from(*word.get(1).unwrap_or(&0)) << 16))
            .collect()
    }

    /// 以**非模态**方式创建对话框：建完立即返回，消息由调用方的消息泵分发。
    ///
    /// 设置窗口与图片信息用它——模态会把看图本身挡住，用户就没法一边翻图一边看信息。
    /// 代价是调用方必须在消息泵里对它的消息先走一次 `IsDialogMessageW`，否则 Tab 键
    /// 会在窗口和主窗口之间乱跳；见 `src/app.rs` 的消息循环。
    ///
    /// # Safety
    /// owner 必须属于当前 UI 线程；`init` 指向的状态必须活过该窗口的整个生命期
    /// （惯例是在 `WM_DESTROY` 里把它交还栈上所有者）。
    pub(crate) unsafe fn create_modeless(
        self,
        owner: HWND,
        callback: DLGPROC,
        init: LPARAM,
    ) -> Result<HWND> {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateDialogIndirectParamW, SW_SHOW, ShowWindow,
        };

        // SAFETY: 查询当前进程模块句柄，不读调用方内存。
        let module = unsafe { GetModuleHandleW(None) }.context("无法获取对话框模块")?;
        let aligned = self.into_aligned_words();
        // SAFETY: 模板按 DWORD 对齐且在本调用返回前有效；owner 与回调归属由上文 Safety 约定。
        let dialog = unsafe {
            CreateDialogIndirectParamW(
                Some(HINSTANCE(module.0)),
                aligned.as_ptr().cast(),
                Some(owner),
                callback,
                init,
            )
        }
        .context("无法创建设置窗口")?;
        // SAFETY: 刚创建的窗口属于当前线程；SW_SHOW 不带激活语义之外的副作用。
        // ShowWindow 回的是「调用之前是否可见」，不是失败码：窗口是上一行刚创建成功的非模态
        // 对话框，此前必然不可见，没有可上报的错误，因此显式丢掉返回值。
        let _ = unsafe { ShowWindow(dialog, SW_SHOW) };
        Ok(dialog)
    }

    #[cfg(test)]
    pub(super) unsafe fn create_hidden(self, callback: DLGPROC, init: LPARAM) -> Result<HWND> {
        use windows::Win32::UI::WindowsAndMessaging::CreateDialogIndirectParamW;

        // SAFETY: 查询当前进程模块句柄，不读取调用方缓冲区。
        let module = unsafe { GetModuleHandleW(None) }?;
        let aligned = self.into_aligned_words();
        // SAFETY: 资源模板按 DWORD 对齐且在创建返回前有效。回调状态及 HWND 由调用方持有。
        let dialog = unsafe {
            CreateDialogIndirectParamW(
                Some(HINSTANCE(module.0)),
                aligned.as_ptr().cast(),
                None,
                callback,
                init,
            )
        }?;
        Ok(dialog)
    }
}

fn points_at_96_dpi(height: i32) -> u16 {
    let points = (u64::from(height.unsigned_abs()) * 72 + 48) / 96;
    u16::try_from(points).unwrap_or(u16::MAX).max(1)
}

fn system_message_font() -> LOGFONTW {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: metrics 是同步调用的可写结构，大小与 cbSize 一致。取 96 DPI 逻辑字体，
    // 由 User32 把模板中的点数换成目标窗口实际 DPI 下的像素，避免重复缩放。
    let available = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some(&mut metrics as *mut NONCLIENTMETRICSW as *mut std::ffi::c_void),
            0,
            96,
        )
    };
    if available.is_ok()
        && metrics.lfMessageFont.lfHeight != 0
        && metrics.lfMessageFont.lfFaceName[0] != 0
    {
        return metrics.lfMessageFont;
    }
    let mut fallback = LOGFONTW {
        lfHeight: -12,
        lfWeight: 400,
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    for (destination, unit) in fallback
        .lfFaceName
        .iter_mut()
        .zip("Segoe UI".encode_utf16())
    {
        *destination = unit;
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Graphics::Gdi::{GetObjectW, HGDIOBJ},
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                DestroyWindow, GetDlgItem, IsWindowVisible, SendMessageW, WM_GETFONT,
            },
        },
    };

    #[test]
    fn hidden_dialog_controls_use_system_font_and_scale_points_once() -> Result<()> {
        struct HiddenDialog(HWND);

        impl Drop for HiddenDialog {
            fn drop(&mut self) {
                // SAFETY: 当前测试线程创建并持有此隐藏对话框。
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        fn verify(mut template: DialogTemplate, expected: LOGFONTW) -> Result<()> {
            template.add(STATIC, 42, "像素 Pixel", [10, 10, 70, 20], 0);
            // SAFETY: 模板创建为隐藏窗口，无回调或 init 状态；测试线程负责销毁。
            let dialog = HiddenDialog(unsafe { template.create_hidden(None, LPARAM(0)) }?);
            // SAFETY: HWND 由当前测试线程持有，查询不会改变其可见性。
            assert!(!unsafe { IsWindowVisible(dialog.0) }.as_bool());
            // SAFETY: 对话框包含刚创建的静态控件 42。
            let control = unsafe { GetDlgItem(Some(dialog.0), 42) }?;
            // SAFETY: 控件 HWND 有效，WM_GETFONT 不读写消息参数缓冲区。
            let font = unsafe { SendMessageW(control, WM_GETFONT, None, None) }.0;
            assert_ne!(font, 0);
            let mut actual = LOGFONTW::default();
            let size = std::mem::size_of::<LOGFONTW>() as i32;
            // SAFETY: 字体由活动控件持有。actual 在读取时仍是长度为 size 的可写结构。
            let written = unsafe {
                GetObjectW(
                    HGDIOBJ(font as *mut _),
                    size,
                    Some(&mut actual as *mut LOGFONTW as *mut std::ffi::c_void),
                )
            };
            assert_eq!(written, size);
            // SAFETY: 查询本测试线程的控件 DPI，不修改窗口或系统设置。
            let dpi = unsafe { GetDpiForWindow(control) };
            assert_ne!(dpi, 0);
            let pixels = (u32::from(points_at_96_dpi(expected.lfHeight)) * dpi + 36) / 72;
            assert_eq!(actual.lfHeight, -(pixels as i32));
            assert_eq!(actual.lfWeight, 400);
            assert_eq!(actual.lfItalic, expected.lfItalic);
            assert_eq!(
                actual.lfFaceName.split(|&unit| unit == 0).next(),
                expected.lfFaceName.split(|&unit| unit == 0).next(),
            );
            println!("dialog dpi={dpi}, font={}px", -actual.lfHeight);
            Ok(())
        }

        let system = system_message_font();
        verify(DialogTemplate::new("字体检查", 116, 40), system)?;
        let larger = LOGFONTW {
            lfHeight: -20,
            lfItalic: 1,
            ..system
        };
        verify(
            DialogTemplate::with_font("字体检查", 116, 40, &larger),
            larger,
        )?;
        Ok(())
    }
}
