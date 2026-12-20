//! 相机原始像素交给 Windows RAW 解码器显影，方向由查看器统一处理。

use anyhow::{Result, ensure};
use std::path::Path;
use windows::{
    Win32::{
        Foundation::GENERIC_READ,
        Graphics::Imaging::{
            IWICBitmapDecoder, IWICBitmapDecoderInfo, IWICBitmapFrameDecode, IWICImagingFactory,
            WICDecodeMetadataCacheOnDemand,
        },
    },
    core::{GUID, HRESULT, Interface, PCWSTR},
};

pub(crate) const EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "nef", "nrw", "arw", "raf", "rw2", "orf", "pef",
];

// Microsoft Raw Image Decoder 通过此容器标识返回显影帧。通用 TIFF 解码器可能只返回内嵌首页。
const RAW_CONTAINER: GUID = GUID::from_u128(0xfe99ce60_f19c_433c_a3ae_00acefa9ca21);

// RAWDecoder.CRAWWICDecoder 在 Microsoft Raw Image Extension 中的 CLSID。
const MICROSOFT_RAW_DECODER: GUID = GUID::from_u128(0x41945702_8302_44a6_9445_ac98e8afa086);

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

/// 只有容器能明确排除相机 RAW 时才建议更正扩展名。通用 TIFF 解码器也可能读到 RAW 首页。
#[derive(Debug, Clone, Copy)]
pub(crate) enum ExtensionMismatch {
    Png,
    Jpeg,
}

impl std::fmt::Display for ExtensionMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (format, extension) = match self {
            Self::Png => ("PNG", ".png"),
            Self::Jpeg => ("JPEG", ".jpg"),
        };
        if crate::i18n::current_locale() == crate::i18n::Locale::En {
            write!(
                f,
                "The file contains a {format} image. Change the extension to {extension} and open it again."
            )
        } else {
            write!(
                f,
                "文件内容为 {format}，请将扩展名改为 {extension} 后重新打开"
            )
        }
    }
}

impl std::error::Error for ExtensionMismatch {}

/// 默认 WIC 解码器可能把 DNG 的内嵌图当作第 0 帧。此时按 CLSID 重开 RAW 解码器。
pub(super) fn select_sensor_decoder(
    factory: &IWICImagingFactory,
    path: &Path,
    opened: windows::core::Result<IWICBitmapDecoder>,
) -> windows::core::Result<IWICBitmapDecoder> {
    // SAFETY: 所有接口均在创建它们的 MTA 使用，只读流的 UTF-16 路径以 NUL 结尾并活到打开完成。
    unsafe {
        if opened.as_ref().is_ok_and(|decoder| {
            let Ok(container) = decoder.GetContainerFormat() else {
                return false;
            };
            // 已识别出的误名栅格图保留原解码器，以便提示正确的扩展名。
            if container == windows::Win32::Graphics::Imaging::GUID_ContainerFormatPng
                || container == windows::Win32::Graphics::Imaging::GUID_ContainerFormatJpeg
            {
                return true;
            }
            container == RAW_CONTAINER
                && decoder
                    .GetDecoderInfo()
                    .and_then(|info| info.GetCLSID())
                    .is_ok_and(|clsid| clsid == MICROSOFT_RAW_DECODER)
        }) {
            return opened;
        }
        let retry: windows::core::Result<_> = (|| {
            let info = factory
                .CreateComponentInfo(&MICROSOFT_RAW_DECODER)?
                .cast::<IWICBitmapDecoderInfo>()?;
            let decoder = info.CreateInstance()?;
            let stream = factory.CreateStream()?;
            let wide = super::wide_nul(path);
            stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_READ.0)?;
            decoder.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
            Ok(decoder)
        })();
        // 打开失败时保留默认路径的 HRESULT 或容器，由调用方给出原有错误。
        retry.or(opened)
    }
}

pub(super) fn require_sensor_decoder(container: GUID, clsid: GUID) -> Result<()> {
    use windows::Win32::Graphics::Imaging::{GUID_ContainerFormatJpeg, GUID_ContainerFormatPng};
    if container == GUID_ContainerFormatPng {
        return Err(ExtensionMismatch::Png.into());
    }
    if container == GUID_ContainerFormatJpeg {
        return Err(ExtensionMismatch::Jpeg.into());
    }
    ensure!(
        container == RAW_CONTAINER && clsid == MICROSOFT_RAW_DECODER,
        "{}",
        codec_hint()
    );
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
