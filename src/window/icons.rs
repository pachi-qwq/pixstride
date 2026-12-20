//! 构建脚本和窗口共用的 RT_GROUP_ICON 编号。资源号也供 Windows 文件关联按负值引用。

pub(crate) const APP: u16 = 101;
pub(crate) const IMAGE: u16 = 102;
pub(crate) const JPEG: u16 = 103;
pub(crate) const PNG: u16 = 104;
pub(crate) const GIF: u16 = 105;
pub(crate) const WEBP: u16 = 106;
pub(crate) const BMP: u16 = 107;
pub(crate) const TIFF: u16 = 108;
pub(crate) const APNG: u16 = 109;

// Shell 按编号枚举图标组，第一组必须是程序图标，每种文件类型占用独立编号。
const _: () = assert!(
    APP < IMAGE
        && IMAGE < JPEG
        && JPEG < PNG
        && PNG < GIF
        && GIF < WEBP
        && WEBP < BMP
        && BMP < TIFF
        && TIFF < APNG
);
