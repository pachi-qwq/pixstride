//! 构造供 User32 同步加载的 Win32 对话框内存模板。

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::{
        DLGPROC, DS_CENTER, DS_MODALFRAME, DS_SETFONT, DialogBoxIndirectParamW, WS_CAPTION,
        WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
    },
};

pub(super) const BUTTON: u16 = 0x0080;
pub(super) const STATIC: u16 = 0x0082;
pub(super) const LISTBOX: u16 = 0x0083;
pub(super) const COMBOBOX: u16 = 0x0085;

pub(super) struct DialogTemplate(Vec<u16>);

impl DialogTemplate {
    pub(super) fn new(title: &str, width: u16, height: u16) -> Self {
        let style = WS_POPUP.0
            | WS_CAPTION.0
            | WS_SYSMENU.0
            | (DS_CENTER | DS_MODALFRAME | DS_SETFONT) as u32;
        let mut words = vec![
            style as u16,
            (style >> 16) as u16,
            0,
            0,
            0,
            0,
            0,
            width,
            height,
            0,
            0,
        ];
        words.extend(title.encode_utf16().chain([0, 9]));
        words.extend("Segoe UI".encode_utf16().chain([0]));
        Self(words)
    }

    pub(super) fn add(&mut self, class: u16, id: u16, label: &str, rect: [u16; 4], style: u32) {
        let words = &mut self.0;
        words[4] += 1;
        // 每个 DLGITEMTEMPLATE 的起始位置需按 DWORD 对齐。
        if words.len() % 2 != 0 {
            words.push(0);
        }
        let style = style | WS_CHILD.0 | WS_VISIBLE.0;
        words.extend([style as u16, (style >> 16) as u16, 0, 0]);
        words.extend(rect);
        words.extend([id, 0xffff, class]);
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

    /// # Safety
    /// init 指向的回调状态须保持有效，直到调用者销毁返回的对话框。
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
