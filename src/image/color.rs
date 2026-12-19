//! 在解码线程内把 WIC 帧的嵌入式 ICC 转成 sRGB，随后才由格式转换器预乘 Alpha。

use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppBGRA, IWICBitmapFrameDecode, IWICColorTransform, IWICImagingFactory,
    WICColorContextProfile,
};

/// 无配置、配置损坏或系统不支持该变换时沿用原像素。只取至多四个上下文，
/// 不从文件指定的计数分配数组。EXIF 色彩空间标记本身不是 ICC。
pub(super) fn to_srgb(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
) -> Option<IWICColorTransform> {
    let mut count = 0;
    // SAFETY: frame 和 factory 同属当前 MTA，首次调用只写 count。
    unsafe { frame.GetColorContexts(&mut [], &mut count) }.ok()?;
    if !(1..=4).contains(&count) {
        return None;
    }
    let mut contexts = [None, None, None, None];
    let slots = &mut contexts[..count as usize];
    for slot in slots.iter_mut() {
        // SAFETY: factory 仍在当前线程持有，空上下文由 slots 持有至变换初始化完成。
        *slot = Some(unsafe { factory.CreateColorContext() }.ok()?);
    }
    // SAFETY: 每个槽位都持有可初始化的上下文，切片长度限制了 WIC 可写的个数。
    unsafe { frame.GetColorContexts(slots, &mut count) }.ok()?;
    for profile in slots.iter().flatten() {
        // SAFETY: profile 来自上面的有效槽位。长度查询只写 bytes，不复制配置内容。
        unsafe {
            let mut bytes = 0;
            // 空切片的指针非空，WIC 可在写出所需长度后返回 WINCODEC_ERR_INSUFFICIENTBUFFER。
            // 调用失败且未写出长度时 bytes 仍为零，同样跳过。
            let _ = profile.GetProfileBytes(&mut [], &mut bytes);
            if profile.GetType().ok()? != WICColorContextProfile
                || !(128..=4 * 1024 * 1024).contains(&bytes)
            {
                continue;
            }
            let target = factory.CreateColorContext().ok()?;
            target.InitializeFromExifColorSpace(1).ok()?;
            let transform = factory.CreateColorTransformer().ok()?;
            transform
                .Initialize(frame, profile, &target, &GUID_WICPixelFormat32bppBGRA)
                .ok()?;
            return Some(transform);
        }
    }
    None
}
