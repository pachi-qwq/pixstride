//! 相机原始像素交给 Windows RAW 解码器显影，方向由查看器统一处理。

use anyhow::{Result, ensure};
use std::path::Path;
use windows::{
    Win32::Graphics::Imaging::IWICBitmapFrameDecode,
    core::{GUID, HRESULT},
};

pub(crate) const EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "nef", "nrw", "arw", "raf", "rw2", "orf", "pef",
];

// Microsoft Raw Image Decoder 通过此容器标识返回显影帧。通用 TIFF 解码器可能只返回内嵌首页。
const RAW_CONTAINER: GUID = GUID::from_u128(0xfe99ce60_f19c_433c_a3ae_00acefa9ca21);

pub(crate) fn is_camera_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| EXTENSIONS.iter().any(|item| ext.eq_ignore_ascii_case(item)))
}

pub(crate) fn preview_label() -> &'static str {
    if crate::i18n::current_locale() == crate::i18n::Locale::En {
        "Embedded RAW preview"
    } else {
        "RAW 内嵌预览"
    }
}

pub(crate) fn preview_failure() -> &'static str {
    if crate::i18n::current_locale() == crate::i18n::Locale::En {
        "Full RAW development failed. Showing embedded preview."
    } else {
        "完整显影失败，当前显示 RAW 内嵌预览"
    }
}

fn codec_hint() -> &'static str {
    if crate::i18n::current_locale() == crate::i18n::Locale::En {
        "Full RAW development requires the Microsoft Raw Image Extension and a supported camera"
    } else {
        "完整显影需要 Microsoft Raw Image Extension，并且该扩展须支持此机型"
    }
}

pub(super) fn open_hint(code: HRESULT) -> &'static str {
    match code.0 as u32 {
        0x88982f50 | 0x88982f8b | 0x80040154 | 0x88982f07 => codec_hint(),
        _ => super::wic_open_hint(code),
    }
}

pub(super) fn require_sensor_decoder(container: GUID) -> Result<()> {
    ensure!(container == RAW_CONTAINER, "{}", codec_hint());
    Ok(())
}

pub(super) fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
    // SAFETY: frame 与返回的元数据接口始终在解码线程所属的 MTA 内使用。
    unsafe { frame.GetMetadataQueryReader() }
        .ok()
        .and_then(|reader| super::gif::integer(&reader, "/ifd/{ushort=274}").ok())
        .filter(|value| (1..=8).contains(value))
        .unwrap_or(1) as u16
}

mod preview;
pub(super) use preview::embedded;

#[cfg(test)]
pub(crate) mod tests;
