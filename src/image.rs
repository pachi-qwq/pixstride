//! 定义图片像素契约、WIC 解码和普通图片的资源预算。

pub(crate) mod animation;
pub(crate) mod archive;
mod cache;
mod color;
#[cfg(test)]
mod color_tests;
#[cfg(test)]
pub(crate) mod dib_tests;
pub(crate) mod exif;
#[cfg(test)]
pub(crate) mod formats_tests;
mod gainmap;
mod gif;
#[cfg(test)]
pub(crate) mod gif_tests;
mod heif;
pub(crate) mod memory;
pub(crate) mod navigation;
#[cfg(test)]
pub(crate) mod orientation_tests;
pub(crate) mod raw;
#[cfg(test)]
mod recycle_share_tests;
mod static_formats;
pub(crate) mod tiff;
pub(crate) mod worker;

use std::{
    cell::RefCell,
    ffi::OsStr,
    fs::{self, OpenOptions},
    hash::Hash,
    io::{Read, Seek, SeekFrom},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use windows::{
    Win32::{
        Foundation::GENERIC_READ,
        Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder,
            IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
            WICDecodeMetadataCacheOnDemand,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
    },
    core::PCWSTR,
};

#[cfg(test)]
use windows::Win32::Graphics::Imaging::{
    WICBitmapTransformFlipHorizontal, WICBitmapTransformFlipVertical, WICBitmapTransformOptions,
    WICBitmapTransformRotate0, WICBitmapTransformRotate90, WICBitmapTransformRotate180,
    WICBitmapTransformRotate270,
};

const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

thread_local! {
    // 同一 MTA 线程内复用 WIC Imaging Factory，避免每张图重复 CoCreateInstance；
    // ComMta::drop 会在 CoUninitialize 之前释放此引用。
    static WIC_FACTORY: RefCell<Option<IWICImagingFactory>> = const { RefCell::new(None) };
}

pub(crate) fn wic_factory() -> Result<IWICImagingFactory> {
    WIC_FACTORY.with(|slot| {
        if let Some(factory) = slot.borrow().as_ref() {
            return Ok(factory.clone());
        }
        // SAFETY: 当前线程已初始化 MTA；返回的进程内 COM Factory 由线程局部缓存持有，
        // 并在 ComMta::drop 调用 CoUninitialize 之前释放。
        let factory: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .context("创建 WIC Imaging Factory 失败")?;
        *slot.borrow_mut() = Some(factory.clone());
        Ok(factory)
    })
}

/// 普通图片的资源限制。默认值是可调整的工程初值，不代表格式或 WIC 的理论上限。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ImageBudget {
    pub(crate) max_dimension: u32,
    pub(crate) max_decoded_bytes: u64,
    pub(crate) cpu_cache_bytes: u64,
    pub(crate) gpu_cache_bytes: u64,
}

impl Default for ImageBudget {
    fn default() -> Self {
        Self {
            max_dimension: 16_384,
            max_decoded_bytes: 256 * 1024 * 1024,
            cpu_cache_bytes: 512 * 1024 * 1024,
            gpu_cache_bytes: 512 * 1024 * 1024,
        }
    }
}

/// 像素按行紧密排列。两种位深都在编码空间内预乘 Alpha。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PixelFormat {
    Bgra8Premultiplied,
    Rgba16Srgb,
    Rgba16Pq2020,
    Rgba16Hlg2020,
    Rgba16DisplayP3,
}

/// 缓存内容的固定语义；GIF poster 不与原始局部帧或未来动画帧共用身份。
///
/// WebP 动画帧同样有独立语义：`WebPAnimationV1` 只描述动画流水线输出的整幅合成画布，
/// 与静态单帧 WebP 的 `Static` 互不冒充——一帧 WebP 绝不能顶着 GIF 的标签进缓存或被渲染侧接受。
///
/// `ApngAnimationV1` 只描述 APNG Session 的合成画布。WIC 交付的 PNG 默认图仍使用
/// `Static` 缓存身份，动画帧数和时长由 `AnimationPoster` 携带。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ImageContent {
    Static,
    RawPreview,
    TiffPage(tiff::Page),
    GifPosterV1,
    GifAnimationV1,
    WebPAnimationV1,
    ApngAnimationV1,
}

/// 由路径、长度、修改时间和固定输出语义组成的内存缓存键。
///
/// 它能识别常见的替换和修改，但元数据相同的原位内容更改仍可能碰撞；后续若实测需要，
/// 可增加内容摘要。键用于缓存，不宣称是不可伪造的文件身份。
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct SourceIdentity {
    pub(crate) path: PathBuf,
    pub(crate) length: u64,
    modified_nanos: Option<u128>,
    pub(crate) content: ImageContent,
}

impl SourceIdentity {
    pub(crate) fn tiff_page(&self) -> Option<tiff::Page> {
        match self.content {
            ImageContent::TiffPage(page) => Some(page),
            _ => None,
        }
    }

    /// 比较同一文件修订，允许 Poster 与动画两种内容语义在显式交接处核对。
    pub(crate) fn same_revision(&self, other: &Self) -> bool {
        self.path == other.path
            && self.length == other.length
            && self.modified_nanos == other.modified_nanos
    }
    pub(crate) fn read(path: &Path) -> Result<Self> {
        // PNG 可能被路由到大图路径；先查属性，避免 canonicalize 的句柄访问先触发云端取回。
        // 复用同一次 metadata 结果，不给有效 PNG 的 GPU 快速路径增加第二次元数据查询。
        // `.apng` 与 `.png` 是同一个容器（APNG 只是 PNG 的动画扩展），属性检查一并覆盖。
        let png_metadata = if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("apng"))
        {
            let metadata = fs::metadata(path)
                .with_context(|| format!("无法读取 PNG 属性：{}", path.display()))?;
            crate::large::cache::check_local_attributes(metadata.file_attributes())?;
            Some(metadata)
        } else {
            None
        };
        let canonical = fs::canonicalize(path)
            .with_context(|| format!("无法解析图片路径：{}", path.display()))?;
        let metadata = match png_metadata {
            Some(metadata) => metadata,
            None => fs::metadata(&canonical)
                .with_context(|| format!("无法读取图片信息：{}", canonical.display()))?,
        };
        if !metadata.is_file() {
            bail!("所选路径不是文件：{}", canonical.display());
        }
        let modified_nanos = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos());
        Ok(Self {
            path: canonical,
            length: metadata.len(),
            modified_nanos,
            content: if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
            {
                ImageContent::GifPosterV1
            } else {
                // `.apng` 与 `.webp` 一样入口是 `Static`：动画标签由各自的动画解码器
                // 在开 Session 时翻上去（`apng::identity` / `webp::identity`），
                // 静态单帧显示与缓存身份因此不受动画功能影响。
                ImageContent::Static
            },
        })
    }
}

/// WIC 解码后的、可在线程间安全传递的拥有型像素数据。
///
/// 像素顺序和位深见 PixelFormat，`stride` 是每行字节数；数据不包含 WIC COM 接口，
/// 因而可以通过 `Arc` 交给渲染线程。GPU 纹理沿用相同的字节顺序。
#[derive(Debug)]
pub(crate) struct DecodedImage {
    pub(crate) source: SourceIdentity,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: PixelFormat,
    pub(crate) stride: u32,
    pub(crate) pixels: Vec<u8>,
    pub(crate) animation_poster: Option<AnimationPoster>,
    // 正式解码始终持有票据；None 只供 cfg(test) 手工构造的极小像素 Fixture。
    pub(crate) _charge: Option<memory::Charge>,
}

/// 随 Poster 缓存保留的动画元数据，避免单帧图启动动画线程或在 UI 重新读文件。
///
/// 容器中立：GIF 从 `gif.rs` 的结构预检填充，动画 WebP 从
/// `animation::webp::poster_info` 填充。渲染侧只用 `frames > 1` 决定是否起播，
/// 不再假设这是 GIF 专属。
#[derive(Clone, Copy, Debug)]
pub(crate) struct AnimationPoster {
    pub(crate) frames: u32,
    pub(crate) delay_cs: u16,
}

/// CF_DIB 负载开头 `BITMAPINFOHEADER` 的固定长度。DIB 没有 BMP 文件头，也没有文件偏移字段。
pub(crate) const DIB_HEADER_BYTES: usize = 40;

/// 源文件守卫句柄的共享位：`FILE_SHARE_READ(1) | FILE_SHARE_DELETE(4)`。
/// 拒绝改内容（不放 WRITE），但必须放 DELETE：活句柄缺 DELETE 位时，播放窗口里按 Delete
/// 连"同卷改名进回收站"都会被系统拒绝（P7 人工验收实测，`recycle_share_tests` 里正反
/// 两条对照钉着）。内容一致性不受影响——删除挂起期间句柄读到的仍是同一份字节。
pub(crate) const SOURCE_SHARE_MODE: u32 = 1 | 4;

/// 大图路径的源句柄共享位：历史上就额外放开了 WRITE（扫描与别的读者共存），只补 DELETE。
pub(crate) const SOURCE_SHARE_MODE_RW: u32 = 1 | 2 | 4;

/// 把已解码画面打包成剪贴板 `CF_DIB` 负载：40 字节头 + 像素，无调色板、无 AND 掩码。
///
/// 三个决定都有代价，写清楚：
///
/// - `biHeight` 取**正值**，即"行序自下而上"的正统方向。解码缓冲是自上而下的，所以这里
///   必须逐行倒置搬运。P6 曾取负高度（字节原样搬），人工验收换来的是"画图能贴、QQ 拒收"：
///   top-down 的兼容风险摊在接收端各家解析器上，而主流查看器（IrfanView/ShareX）交出的
///   都是 bottom-up——剪贴板是对外契约，正统方向是成本最低的确定性。
/// - 行宽 `width * 4` 天然 4 字节对齐，因此不需要补 pad，高精度行先转为 BGRA8。
/// - alpha 保留解码端的**预乘**语义。Windows 并未规定 32bpp CF_DIB 的 alpha 该怎么解释，
///   反预乘要引入有损除法；需要同质 alpha 契约的接收端走同一次复制里的 `"PNG"` 负载
///   （见 `build_png`），忽略 alpha 的 GDI 接收端则不受影响。完全透明像素仍是 `[0,0,0,0]`。
///
/// 缓冲长度与表头不符时（只可能来自 cfg(test) 手工构造的极小 Fixture）按表头补齐或截断，
/// 让返回值永远自洽，而不是叫接收端读到半张图。
pub(crate) fn build_dib(image: &DecodedImage) -> Vec<u8> {
    let row_bytes = image.width as usize * 4;
    let payload_bytes = row_bytes.saturating_mul(image.height as usize);
    let mut out = Vec::with_capacity(DIB_HEADER_BYTES + payload_bytes);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(image.width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(image.height as i32).to_le_bytes()); // biHeight：正 = 自下而上
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&windows::Win32::Graphics::Gdi::BI_RGB.0.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage：BI_RGB 允许为 0
    out.extend_from_slice(&0u32.to_le_bytes()); // biXPelsPerMeter（没有物理分辨率承诺）
    out.extend_from_slice(&0u32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    // bottom-up 复制：负载第 0 行是源图最底行。短缓冲逐行补零、多给的尾巴丢弃，
    // 与旧实现"整段搬运再 truncate/resize"在缺失/多余语义上等价。
    for row in (0..image.height as usize).rev() {
        let bytes = image.sdr_row(row);
        let take = bytes.len();
        out.extend_from_slice(&bytes);
        if take < row_bytes {
            out.resize(out.len() + (row_bytes - take), 0);
        }
    }
    out.truncate(DIB_HEADER_BYTES + payload_bytes);
    out
}

/// 把已解码画面编成**直通 alpha** 的 RGBA PNG，供剪贴板注册格式 `"PNG"` 使用。
///
/// PNG 规范只允许直通 alpha，而像素是预乘的，这里做还原：`alpha = 0` 归 `[0,0,0,0]`，
/// 其余 `(c * 255 + a / 2) / a` 四舍五入并钳位。不透明像素是恒等变换；半透明边缘的
/// 舍入损耗是格式要求，不是本函数的选择。Chromium 系应用（新版 QQ / 微信 / Discord）
/// 粘贴图像时优先读这个格式。长度语义与 `build_dib` 同一套：缺行补零、尾巴丢弃。
pub(crate) fn build_png(image: &DecodedImage) -> Result<Vec<u8>> {
    let width = image.width as usize;
    let height = image.height as usize;
    // PNG 是直通 alpha：先整幅还原（BGRA 预乘 → RGBA 直通），再一次性编码。
    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        let row = image.sdr_row(y);
        for x in 0..width {
            let offset = x * 4;
            let quad = row.get(offset..offset + 4).unwrap_or([0; 4].as_slice());
            let (blue, green, red, alpha) = (quad[0], quad[1], quad[2], quad[3]);
            let (straight_b, straight_g, straight_r) = if alpha == 0 {
                (0u8, 0u8, 0u8)
            } else {
                let unpremultiply = |channel: u8| -> u8 {
                    (u32::from(channel) * 255 + u32::from(alpha) / 2)
                        .div_euclid(u32::from(alpha))
                        .min(255) as u8
                };
                (
                    unpremultiply(blue),
                    unpremultiply(green),
                    unpremultiply(red),
                )
            };
            let out = (y * width + x) * 4;
            rgba[out] = straight_r;
            rgba[out + 1] = straight_g;
            rgba[out + 2] = straight_b;
            rgba[out + 3] = alpha;
        }
    }
    let mut buffer = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut buffer, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgba)?;
    }
    Ok(buffer)
}

/// 离开一个阶段时立即记录耗时；`?` 提前返回也保留失败路径的样本。
struct StageTimer<'a> {
    started: Instant,
    record: &'a dyn Fn(crate::diagnostics::Metric, Duration),
    metric: crate::diagnostics::Metric,
}

impl Drop for StageTimer<'_> {
    fn drop(&mut self) {
        (self.record)(self.metric, self.started.elapsed());
    }
}

/// 解码阶段之间发现选择已过期或正在退出；它不是损坏图片或资源不足错误。
#[derive(Debug)]
pub(crate) struct DecodeCancelled;

/// 可由源修订与固定预算重复确定的拒绝；临时读取或解码错误不使用此类型。
#[derive(Clone, Debug)]
pub(crate) enum BudgetRejection {
    Dimension { width: u32, height: u32, limit: u32 },
    DecodedBytes { bytes: u64, limit: u64 },
}

impl std::fmt::Display for BudgetRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dimension {
                width,
                height,
                limit,
            } => write!(
                f,
                "图片尺寸 {width}×{height} 超过单张纹理边长上限 {limit}；该格式不在普通单纹理路径内"
            ),
            Self::DecodedBytes { bytes, limit } => write!(
                f,
                "图片解码需要 {bytes} 字节，超过当前单图 CPU 预算 {limit} 字节"
            ),
        }
    }
}

impl std::error::Error for BudgetRejection {}

impl std::fmt::Display for DecodeCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("图片任务已过期或正在退出")
    }
}

impl std::error::Error for DecodeCancelled {}

/// 只在 WIC 调用之间合作式退出，不尝试终止正在执行的 COM 调用。
pub(crate) fn check_decode_current(is_current: &impl Fn() -> bool) -> Result<()> {
    if is_current() {
        Ok(())
    } else {
        Err(DecodeCancelled.into())
    }
}

impl DecodedImage {
    pub(crate) fn byte_cost(&self) -> u64 {
        self.pixels.len() as u64
    }
}

/// 计算紧密排列的 BGRA8 缓冲区布局，并在分配前拒绝超限图片。
pub(crate) fn checked_layout(
    width: u32,
    height: u32,
    budget: ImageBudget,
) -> Result<(u32, usize, u64)> {
    checked_pixel_layout(width, height, budget, 4)
}

fn checked_pixel_layout(
    width: u32,
    height: u32,
    budget: ImageBudget,
    bytes_per_pixel: u64,
) -> Result<(u32, usize, u64)> {
    if width == 0 || height == 0 {
        bail!("图片尺寸不能为零");
    }
    if width > budget.max_dimension || height > budget.max_dimension {
        return Err(BudgetRejection::Dimension {
            width,
            height,
            limit: budget.max_dimension,
        }
        .into());
    }
    let stride = u64::from(width)
        .checked_mul(bytes_per_pixel)
        .context("图片行跨度计算溢出")?;
    let bytes = stride
        .checked_mul(u64::from(height))
        .context("图片像素缓冲区大小计算溢出")?;
    if bytes > budget.max_decoded_bytes {
        return Err(BudgetRejection::DecodedBytes {
            bytes,
            limit: budget.max_decoded_bytes,
        }
        .into());
    }
    let stride = u32::try_from(stride).context("图片行跨度超过 WIC 支持范围")?;
    let allocation = usize::try_from(bytes).context("图片缓冲区超过当前进程地址范围")?;
    if allocation > u32::MAX as usize {
        bail!("图片缓冲区超过 WIC CopyPixels 的 32-bit 长度上限");
    }
    Ok((stride, allocation, bytes))
}

/// 把 WIC 打不开文件的 HRESULT 翻译成用户能行动的中文提示。
///
/// 只映射已确认含义的错误码：找不到编解码组件与文件本身损坏是两件事，前者应装系统图像扩展，
/// 后者重存或换文件。未知码保留原始 HRESULT 交给调用方显示，不做猜测性归因。
///
/// 码值逐个对过 Windows SDK 10.0.26100.0 的 `winerror.h` 原文（不是照抄名字）：
/// `WINCODEC_ERR_COMPONENTNOTFOUND 0x88982F50`（60654 行）、
/// `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE 0x88982F8B`（60780 行）、
/// `WINCODEC_ERR_BADIMAGE 0x88982F60`（"the image is unrecognized"）、
/// `WINCODEC_ERR_BADHEADER 0x88982F61`。
/// 早期版本这里把 `0x88982F51` 写成 `WINCODEC_ERR_WRONGHEADER`——那个符号在 SDK 里**不存在**，
/// `0x88982F51` 实为 `WINCODEC_ERR_IMAGESIZEOUTOFRANGE`（尺寸越界），归到"文件损坏"会把
/// "图太大 WIC 不支持"误报成"文件坏了"；头损坏该认的是 `0x88982F61 BADHEADER`，现已改用。
///
/// `0x88982F8B` 单独成一句而不是并进"缺组件"：CI 的 `windows-latest` 没装 HEIF/AVIF 商店包时
/// 回的就是这个码（与 WebP 缺组件同码，见 `animation::webp` 的三码说明），但按 SDK 语义它是
/// "组件初始化失败"，装了组件却起不来也会回它。本机装了组件、走不到这条分支，所以没有证据把
/// 原因锁死成"没装"。文案因此两种可能都摆出来，动作（装或重装）对两边都成立，不替用户下结论。
pub(crate) fn wic_open_hint(code: windows::core::HRESULT) -> &'static str {
    const WINCODEC_ERR_COMPONENTNOTFOUND: i32 = 0x8898_2F50u32 as i32;
    const WINCODEC_ERR_COMPONENTINITIALIZEFAILURE: i32 = 0x8898_2F8Bu32 as i32;
    const WINCODEC_ERR_BADIMAGE: i32 = 0x8898_2F60u32 as i32;
    const WINCODEC_ERR_BADHEADER: i32 = 0x8898_2F61u32 as i32;
    const REGDB_E_CLASSNOTREG: i32 = 0x8004_0154u32 as i32;
    let en = crate::i18n::current_locale() == crate::i18n::Locale::En;
    match code.0 {
        WINCODEC_ERR_COMPONENTNOTFOUND | REGDB_E_CLASSNOTREG => {
            if en {
                "Missing system codec for this image format. Install the matching image extension in Settings > Apps > Optional features or Microsoft Store"
            } else {
                "系统缺少解码该图片格式的组件，可在「设置 > 应用 > 可选功能」或 Microsoft Store 安装对应图像扩展"
            }
        }
        WINCODEC_ERR_COMPONENTINITIALIZEFAILURE => {
            if en {
                "The image codec for this format is installed but failed to start. Repair or reinstall it in Settings > Apps > Optional features or Microsoft Store"
            } else {
                "该图片格式的解码组件未能启动（可能没有安装，也可能已安装但启动失败），可在「设置 > 应用 > 可选功能」或 Microsoft Store 安装或重装对应图像扩展"
            }
        }
        WINCODEC_ERR_BADIMAGE | WINCODEC_ERR_BADHEADER => {
            if en {
                "Image header or pixel data is corrupted and cannot be decoded"
            } else {
                "图片文件头或数据损坏，无法按该格式解析"
            }
        }
        _ => {
            if en {
                "WIC could not open the image"
            } else {
                "WIC 无法打开图片"
            }
        }
    }
}

/// 在 ICO 容器的多帧里挑像素面积最大的一帧作为主图。
///
/// 帧数、帧尺寸读不到时退回第 0 帧；这不改变解码语义，只是主帧选择的容错方向。
/// 帧枚举上限 64：合法 ICO 远少于此，超限说明容器异常，不再为它继续读元数据。
fn widest_ico_frame(decoder: &IWICBitmapDecoder) -> Result<u32> {
    // SAFETY: decoder 由当前 MTA 线程持有；返回值是 COM 输出的 u32，不借用接口内存。
    let Ok(count) = (unsafe { decoder.GetFrameCount() }) else {
        return Ok(0);
    };
    if count == 0 {
        return Ok(0);
    }
    let mut best = 0u32;
    let mut best_area = 0u64;
    for index in 0..count.min(64) {
        // SAFETY: index 小于上面读到的 GetFrameCount。
        let Ok(frame) = (unsafe { decoder.GetFrame(index) }) else {
            continue;
        };
        let (mut width, mut height) = (0u32, 0u32);
        // SAFETY: frame 在本轮循环内有效，两个输出槽是 u32。
        if unsafe { frame.GetSize(&mut width, &mut height) }.is_err() {
            continue;
        }
        let area = u64::from(width) * u64::from(height);
        if area > best_area {
            best_area = area;
            best = index;
        }
    }
    Ok(best)
}

/// 可声明为 Windows 文件关联候选的格式，解码无需安装可选的 WIC 扩展。
pub(crate) const ASSOCIATION_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "bmp", "gif", "webp", "apng", "ico", "cur", "tif", "tiff",
];

/// 文件选择器、目录和压缩包共用的图片扩展名。
pub(crate) fn browsable_extensions() -> impl Iterator<Item = &'static str> {
    ASSOCIATION_EXTENSIONS
        .iter()
        .chain(["avif", "heic", "heif", "qoi", "tga", "svg", "jxl"].iter())
        .chain(raw::EXTENSIONS.iter())
        .copied()
}

pub(crate) const ARCHIVE_EXTENSIONS: &[&str] = &["zip", "cbz"];

/// 文件选择器与搜索也接受压缩包，包内仍只列图片。
pub(crate) fn openable_extensions() -> impl Iterator<Item = &'static str> {
    browsable_extensions().chain(ARCHIVE_EXTENSIONS.iter().copied())
}

pub(crate) fn is_supported_path(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            browsable_extensions().any(|supported| extension.eq_ignore_ascii_case(supported))
        })
}

/// 在线程内初始化 MTA，并确保该线程退出前调用 `CoUninitialize`。
pub(crate) struct ComMta;

impl ComMta {
    pub(crate) fn initialize() -> Result<Self> {
        // SAFETY: 仅在专用解码线程调用，线程尚未创建其他 COM apartment；调用成功后由 Drop 配对清理。
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .context("初始化 WIC 解码线程的 COM MTA 失败")?;
        Ok(Self)
    }
}

impl Drop for ComMta {
    fn drop(&mut self) {
        // 先释放本线程缓存的 WIC Factory COM 引用，再调用 CoUninitialize。
        WIC_FACTORY.with(|slot| {
            let _ = slot.borrow_mut().take();
        });
        // SAFETY: 此 guard 只在 CoInitializeEx 成功后创建，并在同一线程析构。
        unsafe { CoUninitialize() };
    }
}

/// 使用当前线程的 WIC MTA 解码静态图或经有界预检的 GIF poster。
///
/// `identity` 是调用者在后台读取的源修订；完成后再次校验，变化则返回错误。
/// `record` 同步接收阶段耗时，包括提前失败的阶段；不得阻塞或写入大量日志。
/// `is_current` 在同步 WIC 调用之间检查选择是否仍有效；不能抢占正在阻塞的调用。
#[cfg(test)]
pub(crate) fn decode_wic(
    path: &Path,
    identity: &SourceIdentity,
    budget: ImageBudget,
    record: impl Fn(crate::diagnostics::Metric, Duration),
    is_current: impl Fn() -> bool,
) -> Result<DecodedImage> {
    let pool = memory::CpuMemory::new(budget.cpu_cache_bytes);
    decode_wic_reserved(path, identity, budget, record, is_current, &mut |len| {
        memory::allocate(len, pool.reserve(len as u64, false)?)
    })
}

/// 正式 Worker 从同一 CPU 池分配像素；回调只在分配点运行，可先淘汰自己的 LRU 条目。
pub(crate) fn decode_wic_reserved(
    path: &Path,
    identity: &SourceIdentity,
    budget: ImageBudget,
    record: impl Fn(crate::diagnostics::Metric, Duration),
    is_current: impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<DecodedImage> {
    use crate::diagnostics::Metric;
    let timer = |metric| StageTimer {
        started: Instant::now(),
        record: &record,
        metric,
    };
    let _total_timer = timer(Metric::ImageDecodeTotal);
    check_decode_current(&is_current)?;
    if !is_supported_path(path) {
        bail!("不支持的图片扩展名：{}", path.display());
    }
    if identity.content == ImageContent::Static
        && let Some(decoded) = static_formats::decode(identity, budget, &is_current, allocate)?
    {
        return Ok(decoded);
    }
    let identity = identity.clone();
    // 24-bit 无压缩 BMP 走零 COM 快速路径；PNG 实测 WIC 更快，其余格式统一由 WIC 解码。
    if identity.content == ImageContent::Static
        && identity
            .path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("bmp"))
        && let Some(decoded) =
            try_decode_bmp_fast(&identity, budget, &record, &is_current, allocate)?
    {
        return Ok(decoded);
    }
    // WebP 走纯 Rust 内置解码，不经过 WIC：windows-latest 没有微软商店 WebP Image Extension，
    // WIC 对 WebP 报 HRESULT 0x88982F8B，会让静态与动图 WebP 在 CI 上红掉。这里把**真** WebP
    // 完全从 WIC 路径上摘下来，poster 元数据也在内置解码内部用纯 Rust 结构探测补齐。
    // 判据是容器 magic 而不是只看扩展名（P6 收尾审阅 F1）：顶着 `.webp` 名字实为
    // PNG/JPEG/GIF 的字节流仍然走下面的内容嗅探路径，守住 development.md「按内容而不是
    // 按名字解码」的政策——只按扩展名拦截会让这类文件从"能看"退化成"报错"。
    if identity.content == ImageContent::Static
        && identity
            .path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("webp"))
        && webp_container_magic(&identity)?
    {
        return decode_webp_builtin_reserved(&identity, budget, &record, &is_current, allocate);
    }
    let tiff_name = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("tiff") || e.eq_ignore_ascii_case("tif"));
    if tiff_name && tiff::has_big_header(&identity.path) {
        return tiff::decode_big(&identity, budget, is_current, allocate);
    }
    let gif = if identity.content == ImageContent::GifPosterV1 {
        let started = Instant::now();
        let result = gif::check_file(&identity.path, budget, &is_current);
        record(Metric::GifStructure, started.elapsed());
        Some(result?)
    } else {
        None
    };
    let wide_path = wide_nul(&identity.path);
    let open_timer = timer(Metric::WicOpen);
    let factory_timer = timer(Metric::WicFactoryCreation);
    let factory = wic_factory()?;
    drop(factory_timer);
    check_decode_current(&is_current)?;
    let decoder_timer = timer(Metric::WicDecoderOpen);
    // SAFETY: UTF-16 路径以 NUL 结尾且在 WIC 调用期间保持有效；只读打开文件，元数据按需读取。
    let opened = unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR(wide_path.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
    };
    let camera_raw = raw::is_camera_path(path);
    let opened = if camera_raw {
        raw::select_sensor_decoder(&factory, &identity.path, opened)
    } else {
        opened
    };
    let decoder = match opened {
        Ok(decoder) => decoder,
        Err(error) => {
            if !tiff_name && gif.is_none() && tiff::has_big_header(&identity.path) {
                return tiff::decode_big(&identity, budget, is_current, allocate);
            }
            // 保留原始 HRESULT：缺组件、文件损坏与权限问题对用户是三件事，只有已知码才翻译成
            // 中文建议，未知码不猜语义。错误链同时带上路径，便于状态栏与日志复用同一句文案。
            let code = error.code();
            return Err(anyhow::Error::new(error).context(format!(
                "{}：{}（HRESULT 0x{:08X}）",
                if camera_raw {
                    raw::open_hint(code)
                } else {
                    wic_open_hint(code)
                },
                identity.path.display(),
                code.0 as u32
            )));
        }
    };
    drop(decoder_timer);
    check_decode_current(&is_current)?;
    // SAFETY: 当前线程拥有 decoder，返回 GUID 不借用 COM 内存。
    let container = unsafe { decoder.GetContainerFormat() }?;
    if camera_raw {
        // SAFETY: decoder 属于当前 MTA，CLSID 按值返回。
        let clsid = unsafe { decoder.GetDecoderInfo()?.GetCLSID()? };
        raw::require_sensor_decoder(container, clsid)?;
    }
    if let Some(gif) = gif {
        anyhow::ensure!(
            container == windows::Win32::Graphics::Imaging::GUID_ContainerFormatGif,
            "GIF 扩展名与容器不符"
        );
        drop(open_timer);
        return gif::decode_poster(
            (&factory, &decoder),
            &identity,
            &gif,
            budget,
            &record,
            &is_current,
            allocate,
        );
    }
    anyhow::ensure!(
        container != windows::Win32::Graphics::Imaging::GUID_ContainerFormatGif,
        "GIF 内容需要使用 .gif 入口，已拒绝未预检的局部帧"
    );
    // 动画 WebP 仍然走这条静态单帧路径（WIC 的第 0 帧就是合成好的首帧，与改动前显示的内容相同），
    // 只是额外把"多少帧、首帧多久"作为 poster 元数据带下去，渲染侧才知道要不要起动画 Session。
    // 探测只看容器头，不建帧表、不改 `SourceIdentity` 的 `Static` 标签，因此缓存身份不变。
    let animation_poster = if container
        == windows::Win32::Graphics::Imaging::GUID_ContainerFormatPng
        && animation::is_png_entry(&identity.path)
    {
        animation::apng_poster(&identity.path)
    } else if container == windows::Win32::Graphics::Imaging::GUID_ContainerFormatWebp {
        animation::webp_poster(&identity.path)
    } else {
        None
    };
    let frame_timer = timer(Metric::WicFrameMetadata);
    let get_frame_timer = timer(Metric::WicGetFrame);
    // ICO/ANI 一个容器里带多种尺寸，WIC 的第 0 帧不保证是最大那张，直接取会用 16px 缩略图当主图。
    let primary = if container == windows::Win32::Graphics::Imaging::GUID_ContainerFormatIco {
        widest_ico_frame(&decoder)?
    } else if let Some(page) = identity.tiff_page().filter(|page| page.index != 0) {
        anyhow::ensure!(
            container == windows::Win32::Graphics::Imaging::GUID_ContainerFormatTiff,
            "所选文件已不是 TIFF"
        );
        // SAFETY: 解码器归当前 MTA 线程所有，取帧前确认页号有效。
        let frames = unsafe { decoder.GetFrameCount() }?;
        anyhow::ensure!(page.index < frames, "TIFF 页码越界");
        page.index
    } else {
        0
    };
    // SAFETY: 页号来自已校验的目录或默认首页，帧和解码器均由本线程持有。
    let frame = unsafe { decoder.GetFrame(primary) }.context("读取图片帧失败")?;
    drop(get_frame_timer);
    check_decode_current(&is_current)?;
    // 先检查原始尺寸；旋转不改变总像素字节，也不会改变两个边长均须合规的结论。
    let source_budget_timer = timer(Metric::ImageSourceBudget);
    let (mut source_width, mut source_height) = (0, 0);
    // SAFETY: 两个输出槽是有效 u32，frame 始终由当前 MTA 线程持有。
    unsafe { frame.GetSize(&mut source_width, &mut source_height) }
        .context("读取图片原始尺寸失败")?;
    use windows::Win32::Graphics::Imaging as wic;
    let native_png = if container == wic::GUID_ContainerFormatPng && animation_poster.is_none() {
        // SAFETY: 当前线程持有解码帧，返回的格式 GUID 按值复制。
        Some(unsafe { frame.GetPixelFormat() }?)
    } else {
        None
    };
    let native_16 = native_png.is_some_and(|native| {
        [
            wic::GUID_WICPixelFormat48bppRGB,
            wic::GUID_WICPixelFormat64bppRGBA,
            wic::GUID_WICPixelFormat16bppGray,
        ]
        .contains(&native)
    });
    let base_format = if native_16 {
        PixelFormat::Rgba16Srgb
    } else {
        PixelFormat::Bgra8Premultiplied
    };
    // 先按原始位深检查预算。普通 PNG 只有在识别出宽色域后才改按八字节检查。
    let base_layout = checked_pixel_layout(
        source_width,
        source_height,
        budget,
        if native_16 { 8 } else { 4 },
    )?;
    let cicp = if native_png.is_some() {
        color::cicp_format(&identity.path, base_format)?
    } else {
        None
    };
    let heif_hdr = if container == wic::GUID_ContainerFormatHeif {
        heif::hdr_transform(&frame, &identity.path)?
    } else {
        None
    };
    let profile = if animation_poster.is_none() && cicp.is_none() && heif_hdr.is_none() {
        color::embedded_profile(&factory, &frame)
    } else {
        None
    };
    let format = if heif_hdr.is_some() {
        PixelFormat::Rgba16Pq2020
    } else if native_png.is_some() && profile.as_ref().is_some_and(color::Profile::display_p3) {
        PixelFormat::Rgba16DisplayP3
    } else {
        cicp.unwrap_or(base_format)
    };
    let (output, bytes) = if format == PixelFormat::Bgra8Premultiplied {
        (GUID_WICPixelFormat32bppPBGRA, 4)
    } else {
        (wic::GUID_WICPixelFormat64bppPRGBA, 8)
    };
    let (source_stride, buffer_len, _) = if !native_16 && bytes == 8 {
        checked_pixel_layout(source_width, source_height, budget, bytes)?
    } else {
        base_layout
    };
    drop(source_budget_timer);
    let exif_timer = timer(Metric::WicExif);
    let mut gain_map = None;
    let orientation = if container == windows::Win32::Graphics::Imaging::GUID_ContainerFormatJpeg {
        jpeg_header(&identity.path, |header| {
            gain_map = gainmap::locate(header, identity.length);
        })
    } else if camera_raw {
        raw::orientation(&frame)
    } else if container == windows::Win32::Graphics::Imaging::GUID_ContainerFormatTiff {
        // WIC 已经读到帧，附加方向信息读取失败时仍可显示原始像素。
        fs::File::open(&identity.path)
            .ok()
            .and_then(|mut file| tiff::Directory::read(&mut file, identity.tiff_page()).ok())
            .map_or(1, |dir| dir.orientation())
    } else {
        1
    };
    drop(exif_timer);
    drop(frame_timer);
    drop(open_timer);
    check_decode_current(&is_current)?;

    let layout_timer = timer(Metric::ImageLayout);
    let (width, height) = if (5..=8).contains(&orientation) {
        (source_height, source_width)
    } else {
        (source_width, source_height)
    };
    let (stride, _, _) = checked_pixel_layout(width, height, budget, bytes)?;
    drop(layout_timer);
    check_decode_current(&is_current)?;

    let conversion_timer = timer(Metric::PixelFormatConversion);
    let converted = if format == base_format {
        profile
            .as_ref()
            .and_then(|p| p.to_srgb(&factory, &frame, native_16))
    } else {
        None
    };
    // 转换器与上游色彩变换都在当前解码线程内存活到 CopyPixels 返回。
    let source: &windows::Win32::Graphics::Imaging::IWICBitmapSource = match &converted {
        Some(transform) => transform,
        None => &frame,
    };
    let gray = native_png == Some(wic::GUID_WICPixelFormat16bppGray) && converted.is_none();
    let converter;
    let pixels_source: &wic::IWICBitmapSource = if gray || heif_hdr.is_some() {
        source
    } else {
        // SAFETY: Factory 与 source 属于当前 MTA 线程；始终按原始方向顺序解码，
        // 避开 IWICBitmapFlipRotator 对流式 JPEG 90/270° 旋转触发的 O(W*H*W) 重复解码。
        converter = unsafe { factory.CreateFormatConverter() }
            .context("创建 WIC Pixel Format Converter 失败")?;
        // SAFETY: source 在转换器初始化期间有效；输出 GUID 指向静态常量，palette=None 表示真彩色转换。
        unsafe {
            converter.Initialize(
                source,
                &output,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
        }
        .context("转换为预乘 Alpha 像素失败")?;
        &converter
    };
    drop(conversion_timer);
    check_decode_current(&is_current)?;

    let allocation_timer = timer(Metric::PixelAllocation);
    let (mut pixels, mut charge) = allocate(buffer_len)?;
    drop(allocation_timer);
    check_decode_current(&is_current)?;
    let copy_timer = timer(Metric::WicCopyPixels);
    if let Some(hdr) = heif_hdr {
        match hdr {
            heif::HdrSource::Hdr10 { transform, hevc12 } => {
                if let Err(wic_error) =
                    heif::copy_hdr10(&transform, source_width, source_height, &mut pixels, hevc12)
                {
                    // WIC 识别了这类 HEVC 帧，却在读取像素时拒绝该编码。损坏文件、
                    // 缺组件和其他 WIC 错误继续走原错误路径。
                    if !hevc12
                        || wic_error
                            .downcast_ref::<windows::core::Error>()
                            .is_none_or(|error| error.code().0 as u32 != heif::MF_E_INVALID_FORMAT)
                    {
                        return Err(wic_error);
                    }
                    check_decode_current(&is_current)?;
                    if identity != SourceIdentity::read(&identity.path)? {
                        bail!("图片在解码期间发生变化，已丢弃本次结果");
                    }
                    if !heif::software::copy_pq12(
                        &identity.path,
                        source_width,
                        source_height,
                        &mut pixels,
                        allocate,
                        &is_current,
                    )? {
                        return Err(wic_error);
                    }
                }
            }
            heif::HdrSource::P3PqScRgb => heif::copy_p3_pq(&frame, source_stride, &mut pixels)?,
        }
    } else {
        // WIC 将 Gray16 转为预乘 RGBA16 时会改变最低位。原生灰度先写入缓冲前四分之一，
        // 再从末尾向前扩展，不会覆盖尚未读取的样本，也无需额外的整图分配。
        let divisor = if gray { 4 } else { 1 };
        // SAFETY: Gray16 每像素两字节，其余格式按目标跨度写入。切片长度等于传入跨度乘以原始高度。
        unsafe {
            pixels_source.CopyPixels(
                std::ptr::null(),
                source_stride / divisor,
                &mut pixels[..buffer_len / divisor as usize],
            )
        }
        .context("WIC 解码图片像素失败")?;
        if gray {
            for i in (0..buffer_len / 8).rev() {
                let (lo, hi) = (pixels[2 * i], pixels[2 * i + 1]);
                pixels[i * 8..i * 8 + 8].copy_from_slice(&[lo, hi, lo, hi, lo, hi, 255, 255]);
            }
        }
    }
    if orientation != 1 {
        let (rotated, new_charge) = apply_orientation_bgra(
            pixels,
            charge,
            source_width as usize,
            source_height as usize,
            orientation,
            allocate,
        )?;
        pixels = rotated;
        charge = new_charge;
    }
    drop(copy_timer);
    check_decode_current(&is_current)?;

    let mut image = DecodedImage {
        source: identity,
        width,
        height,
        format,
        stride,
        pixels,
        animation_poster,
        _charge: Some(charge),
    };
    if let Some(region) = gain_map {
        // 附图损坏或超过预算时仍可看 SDR 主图。取消请求与源文件变化仍需向上报告。
        let _ = gainmap::reconstruct(
            &mut image,
            region,
            orientation,
            budget,
            &is_current,
            allocate,
        );
        check_decode_current(&is_current)?;
    }
    let identity = &image.source;
    let verification_timer = timer(Metric::SourceIdentityVerify);
    let after = SourceIdentity::read(&identity.path)?;
    drop(verification_timer);
    check_decode_current(&is_current)?;
    if !identity.same_revision(&after) || (identity.tiff_page().is_none() && *identity != after) {
        bail!("图片在解码期间发生变化，已丢弃本次结果");
    }
    Ok(image)
}

pub(crate) fn wide_nul(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// 纯 Rust 有界解析 JPEG APP1 EXIF 方向（Tag 274），避免 WIC COM 元数据查询长尾。
pub(crate) fn parse_jpeg_exif_orientation(path: &Path) -> u16 {
    jpeg_header(path, |_| {})
}

// 增益图目录与 EXIF 共用一次有界读取，普通 JPEG 不额外打开文件。
fn jpeg_header(path: &Path, inspect: impl FnOnce(&[u8])) -> u16 {
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
    else {
        return 1;
    };
    let mut header = [0u8; 64 * 1024];
    let mut len = 0usize;
    while len < header.len() {
        match file.read(&mut header[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(_) => return 1,
        }
    }
    inspect(&header[..len]);
    parse_jpeg_exif_orientation_bytes(&header[..len])
}

fn parse_jpeg_exif_orientation_bytes(data: &[u8]) -> u16 {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return 1;
    }
    let mut i = 2usize;
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            return 1;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            return 1;
        }
        let marker = data[i];
        i += 1;
        // SOS (0xDA) 或 EOI (0xD9) 之后进入压缩扫描数据。
        if marker == 0xDA || marker == 0xD9 {
            return 1;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if i + 2 > data.len() {
            return 1;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            return 1;
        }
        let payload = &data[i + 2..i + seg_len];
        if marker == 0xE1 && payload.len() >= 14 && &payload[..6] == b"Exif\0\0" {
            let tiff = &payload[6..];
            let le = match &tiff[..2] {
                b"II" => true,
                b"MM" => false,
                _ => return 1,
            };
            let rd16 = |off: usize| -> Option<u16> {
                let s: [u8; 2] = tiff.get(off..off + 2)?.try_into().ok()?;
                Some(if le {
                    u16::from_le_bytes(s)
                } else {
                    u16::from_be_bytes(s)
                })
            };
            let rd32 = |off: usize| -> Option<u32> {
                let s: [u8; 4] = tiff.get(off..off + 4)?.try_into().ok()?;
                Some(if le {
                    u32::from_le_bytes(s)
                } else {
                    u32::from_be_bytes(s)
                })
            };
            if rd16(2) != Some(42) {
                return 1;
            }
            let Some(ifd) = rd32(4).map(|v| v as usize) else {
                return 1;
            };
            let Some(entries) = rd16(ifd).map(usize::from) else {
                return 1;
            };
            for idx in 0..entries.min(256) {
                let entry = ifd + 2 + idx * 12;
                if rd16(entry) == Some(274) {
                    if rd16(entry + 2) == Some(3)
                        && rd32(entry + 4) == Some(1)
                        && let Some(value) = rd16(entry + 8)
                        && (1..=8).contains(&value)
                    {
                        return value;
                    }
                    return 1;
                }
            }
            return 1;
        }
        i += seg_len;
    }
    1
}

/// 在内存中使用 32×32 缓存分块完成 EXIF 2..=8 变换，逐像素等价于 orientation_tests oracle。
fn apply_orientation_bgra(
    mut pixels: Vec<u8>,
    charge: memory::Charge,
    w: usize,
    h: usize,
    orientation: u16,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<(Vec<u8>, memory::Charge)> {
    match orientation {
        2 => {
            let row_bytes = w * 4;
            for y in 0..h {
                let row = &mut pixels[y * row_bytes..(y + 1) * row_bytes];
                let mut l = 0;
                let mut r = w.saturating_sub(1);
                while l < r {
                    let lo = l * 4;
                    let ro = r * 4;
                    for c in 0..4 {
                        row.swap(lo + c, ro + c);
                    }
                    l += 1;
                    r -= 1;
                }
            }
            Ok((pixels, charge))
        }
        3 => {
            let count = w * h;
            let mut l = 0;
            let mut r = count.saturating_sub(1);
            while l < r {
                let lo = l * 4;
                let ro = r * 4;
                for c in 0..4 {
                    pixels.swap(lo + c, ro + c);
                }
                l += 1;
                r -= 1;
            }
            Ok((pixels, charge))
        }
        4 => {
            let row_bytes = w * 4;
            let mut top = 0;
            let mut bottom = h.saturating_sub(1);
            while top < bottom {
                let (upper, lower) = pixels.split_at_mut(bottom * row_bytes);
                let upper_row = &mut upper[top * row_bytes..(top + 1) * row_bytes];
                let lower_row = &mut lower[..row_bytes];
                upper_row.swap_with_slice(lower_row);
                top += 1;
                bottom -= 1;
            }
            Ok((pixels, charge))
        }
        5..=8 => {
            let len = pixels.len();
            let (mut out, out_charge) = match allocate(len) {
                Ok(pair) => pair,
                Err(_) => {
                    // 共同池余量刚好容不下一份临时缓冲时，仅在函数作用域内做有界临时转置再交回原票据。
                    let mut tmp = Vec::new();
                    tmp.try_reserve_exact(len)
                        .context("EXIF 旋转缓冲区分配失败")?;
                    tmp.resize(len, 0);
                    transpose_blocked_bgra(&pixels, &mut tmp, w, h, orientation);
                    pixels.copy_from_slice(&tmp);
                    return Ok((pixels, charge));
                }
            };
            transpose_blocked_bgra(&pixels, &mut out, w, h, orientation);
            drop(pixels);
            drop(charge);
            Ok((out, out_charge))
        }
        _ => Ok((pixels, charge)),
    }
}

fn transpose_blocked_bgra(src: &[u8], dst: &mut [u8], w: usize, h: usize, orientation: u16) {
    const BLOCK: usize = 32;
    let ow = h;
    // 将分支外提并按 4 字节像素读写，消除内层分支和逐字节切片复制开销。
    let src_px: &[[u8; 4]] = bytemuck_pixels(src);
    let dst_px: &mut [[u8; 4]] = bytemuck_pixels_mut(dst);
    match orientation {
        5 => {
            for by in (0..h).step_by(BLOCK) {
                let y_end = (by + BLOCK).min(h);
                for bx in (0..w).step_by(BLOCK) {
                    let x_end = (bx + BLOCK).min(w);
                    for y in by..y_end {
                        let s_row = &src_px[y * w..y * w + w];
                        for x in bx..x_end {
                            dst_px[x * ow + y] = s_row[x];
                        }
                    }
                }
            }
        }
        6 => {
            for by in (0..h).step_by(BLOCK) {
                let y_end = (by + BLOCK).min(h);
                for bx in (0..w).step_by(BLOCK) {
                    let x_end = (bx + BLOCK).min(w);
                    for y in by..y_end {
                        let dx = h - 1 - y;
                        let s_row = &src_px[y * w..y * w + w];
                        for x in bx..x_end {
                            dst_px[x * ow + dx] = s_row[x];
                        }
                    }
                }
            }
        }
        7 => {
            for by in (0..h).step_by(BLOCK) {
                let y_end = (by + BLOCK).min(h);
                for bx in (0..w).step_by(BLOCK) {
                    let x_end = (bx + BLOCK).min(w);
                    for y in by..y_end {
                        let dx = h - 1 - y;
                        let s_row = &src_px[y * w..y * w + w];
                        for x in bx..x_end {
                            dst_px[(w - 1 - x) * ow + dx] = s_row[x];
                        }
                    }
                }
            }
        }
        8 => {
            for by in (0..h).step_by(BLOCK) {
                let y_end = (by + BLOCK).min(h);
                for bx in (0..w).step_by(BLOCK) {
                    let x_end = (bx + BLOCK).min(w);
                    for y in by..y_end {
                        let s_row = &src_px[y * w..y * w + w];
                        for x in bx..x_end {
                            dst_px[(w - 1 - x) * ow + y] = s_row[x];
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

#[inline(always)]
fn bytemuck_pixels(bytes: &[u8]) -> &[[u8; 4]] {
    assert_eq!(bytes.len() % 4, 0);
    // SAFETY: [u8; 4] 对齐为 1 且无填充字节，bytes 长度已断言为 4 的倍数，借用生命周期与 bytes 一致。
    unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<[u8; 4]>(), bytes.len() / 4) }
}

#[inline(always)]
fn bytemuck_pixels_mut(bytes: &mut [u8]) -> &mut [[u8; 4]] {
    assert_eq!(bytes.len() % 4, 0);
    // SAFETY: [u8; 4] 对齐为 1 且无填充字节，bytes 独占可变且长度为 4 的倍数，生命周期与 bytes 一致。
    unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<[u8; 4]>(), bytes.len() / 4) }
}

/// 直通样本 → 预乘 PBGRA（全站像素契约）。image-webp 交回的是直通 Rgba8/Rgb8，
/// 通道顺序是 RGBA，alpha 未预乘；这里换成 PBGRA 并做 `(c * a + 127) / 255` 的预乘，
/// 公式与 `large::stream::premultiply_channel`、`apng::convert_into` 逐位一致。
pub(crate) fn straight_to_premultiplied_bgra(straight: &[u8], samples: usize, out: &mut [u8]) {
    debug_assert_eq!(out.len() % 4, 0);
    debug_assert_eq!(straight.len() % samples, 0);
    debug_assert_eq!(straight.len() / samples * 4, out.len());
    for (from, to) in straight
        .chunks_exact(samples)
        .zip(out.as_chunks_mut::<4>().0)
    {
        let (red, green, blue, alpha) = match samples {
            4 => (from[0], from[1], from[2], from[3]),
            3 => (from[0], from[1], from[2], 255),
            _ => unreachable!("WebP 直通样本只可能是 3 或 4 通道"),
        };
        to[0] = premultiply_channel_pixels(blue, alpha);
        to[1] = premultiply_channel_pixels(green, alpha);
        to[2] = premultiply_channel_pixels(red, alpha);
        to[3] = alpha;
    }
}

#[inline(always)]
fn premultiply_channel_pixels(value: u8, alpha: u8) -> u8 {
    // 与 `(value * alpha + 127) / 255` 对所有 0..=255 组合逐位一致，避免每像素整数除法。
    let scaled = u32::from(value) * u32::from(alpha) + 127;
    ((scaled + 1 + (scaled >> 8)) >> 8) as u8
}

/// 文件头 12 字节是否为 `RIFF????WEBP`。用于 `.webp` 拦截点的容器确认（P6 审阅 F1）：
/// 真 WebP 走内置解码，错名文件（PNG/JPEG/GIF 顶着 .webp）回落到内容嗅探路径。
/// 只读 12 字节，不整读；长度已知的文件先按 `identity.length` 短路。
fn webp_container_magic(identity: &SourceIdentity) -> Result<bool> {
    if identity.length < 12 {
        return Ok(false);
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(&identity.path)?;
    let mut head = [0u8; 12];
    if file.read_exact(&mut head).is_err() {
        return Ok(false);
    }
    Ok(&head[0..4] == b"RIFF" && &head[8..12] == b"WEBP")
}

/// 纯 Rust 解码静态 WebP 与动画 WebP 的 poster 首帧，不经过 WIC 的 WebP 扩展。
///
/// 存在理由是 CI：windows-latest 没有微软商店 WebP Image Extension，WIC 对 WebP 报
/// HRESULT 0x88982F8B。本函数让静态与动图 WebP 的开箱即用不再依赖系统扩展。
/// 输出仍是全站契约的 Bgra8Premultiplied；poster 元数据仍由 `animation::webp_poster`
/// 的纯 Rust 结构探测给出（那条路径本来就不碰 WIC）。
///
/// 只在 `.webp` 扩展名 + **WebP 容器 magic** + `Static` 标签上被调用（见
/// `decode_wic_reserved` 的拦截点），真 WebP 失败直接报中文错误、不回退 WIC——
/// 回退只会把 CI 上同一个 0x88982F8B 再报一遍；错名文件则在拦截点前就被放走。
///
/// 阶段计时的口径与既有的零 COM BMP 快速路径一致（那里同样借用 `WicOpen`/`WicCopyPixels`
/// 这两个时段名，见 `try_decode_bmp_fast`）：描述的是"打开/取像素"这一阶段，而不是断言
/// 调用过 COM。真正表示"没创建 WIC 对象"的判据是这里**不记** `WicFactoryCreation`、
/// `WicDecoderOpen`、`WicGetFrame` 三项，`all_ten_webp_fixtures_decode_without_touching_wic`
/// 钉的正是这三项。总耗时由调用方 `decode_wic_reserved` 的 `ImageDecodeTotal` 计一次，
/// 本函数不再重复记录（重复会让同一次解码出现两个总耗时样本）。
fn decode_webp_builtin_reserved(
    identity: &SourceIdentity,
    budget: ImageBudget,
    record: &impl Fn(crate::diagnostics::Metric, Duration),
    is_current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<DecodedImage> {
    use crate::diagnostics::Metric;
    check_decode_current(is_current)?;
    let open_started = Instant::now();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(&identity.path)
        .with_context(|| format!("无法读取 WebP 文件：{}", identity.path.display()))?;
    // image-webp 需要 BufRead + Seek，且做大量小读；BufReader 正好满足，不整读进内存。
    let reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut decoder = image_webp::WebPDecoder::new(reader)
        .map_err(|error| anyhow::anyhow!("WebP 内置解码失败：{error}"))?;
    record(Metric::WicOpen, open_started.elapsed());
    check_decode_current(is_current)?;
    let (width, height) = decoder.dimensions();
    let (stride, allocation, _) = checked_layout(width, height, budget)?;
    check_decode_current(is_current)?;

    // poster 探测（纯 Rust，不碰 WIC）：动画 WebP 的首帧显示仍带"多少帧、首帧多久"。
    let poster_started = Instant::now();
    let animation_poster = animation::webp_poster(&identity.path);
    record(Metric::WicFrameMetadata, poster_started.elapsed());
    check_decode_current(is_current)?;

    let samples = if decoder.has_alpha() { 4 } else { 3 };
    let straight_len = usize::try_from(u64::from(width) * u64::from(height))
        .ok()
        .and_then(|pixels| pixels.checked_mul(samples))
        .context("WebP 直通缓冲大小溢出")?;
    let alloc_started = Instant::now();
    // 直通缓冲是解码器的内部临时缓冲，与 WIC CopyPixels 的内部缓冲同性质：大小 ≤ 4 通道的
    // 最终缓冲，已由 `checked_layout` 预算约束，因此不额外计入产品像素账本。
    let mut straight = vec![0u8; straight_len];
    let (mut pixels, charge) = allocate(allocation)?;
    record(Metric::PixelAllocation, alloc_started.elapsed());
    check_decode_current(is_current)?;

    let copy_started = Instant::now();
    decoder
        .read_image(&mut straight)
        .map_err(|error| anyhow::anyhow!("WebP 内置解码失败：{error}"))?;
    straight_to_premultiplied_bgra(&straight, samples, &mut pixels);
    drop(straight);
    record(Metric::WicCopyPixels, copy_started.elapsed());
    check_decode_current(is_current)?;

    let verify_started = Instant::now();
    let after = SourceIdentity::read(&identity.path)?;
    record(Metric::SourceIdentityVerify, verify_started.elapsed());
    check_decode_current(is_current)?;
    if *identity != after {
        bail!("图片在解码期间发生变化，已丢弃本次结果");
    }
    Ok(DecodedImage {
        source: identity.clone(),
        width,
        height,
        format: PixelFormat::Bgra8Premultiplied,
        stride,
        pixels,
        animation_poster,
        _charge: Some(charge),
    })
}

/// 零 COM 快速解码 24-bit 无压缩 BI_RGB BMP；其余变体返回 Ok(None) 回退 WIC。
fn try_decode_bmp_fast(
    identity: &SourceIdentity,
    budget: ImageBudget,
    record: &impl Fn(crate::diagnostics::Metric, Duration),
    is_current: &impl Fn() -> bool,
    allocate: &mut impl FnMut(usize) -> Result<(Vec<u8>, memory::Charge)>,
) -> Result<Option<DecodedImage>> {
    use crate::diagnostics::Metric;
    if identity.length < 54 || identity.length > budget.max_decoded_bytes {
        return Ok(None);
    }
    let open_started = Instant::now();
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(&identity.path)?;
    let mut hdr = [0u8; 54];
    if file.read_exact(&mut hdr).is_err() || &hdr[0..2] != b"BM" {
        return Ok(None);
    }
    let pixel_offset = u32::from_le_bytes(hdr[10..14].try_into()?) as u64;
    let dib_size = u32::from_le_bytes(hdr[14..18].try_into()?);
    let raw_w = i32::from_le_bytes(hdr[18..22].try_into()?);
    let raw_h = i32::from_le_bytes(hdr[22..26].try_into()?);
    let planes = u16::from_le_bytes(hdr[26..28].try_into()?);
    let bpp = u16::from_le_bytes(hdr[28..30].try_into()?);
    let compression = u32::from_le_bytes(hdr[30..34].try_into()?);
    if dib_size < 40 || planes != 1 || bpp != 24 || compression != 0 || raw_w <= 0 || raw_h == 0 {
        return Ok(None);
    }
    let top_down = raw_h < 0;
    let width = raw_w as u32;
    let height = raw_h.unsigned_abs();
    let (stride, buffer_len, _) = checked_layout(width, height, budget)?;
    let src_row_bytes = (width as usize * 3).div_ceil(4) * 4;
    let Some(needed_end) = (src_row_bytes as u64)
        .checked_mul(u64::from(height))
        .and_then(|n| n.checked_add(pixel_offset))
    else {
        return Ok(None);
    };
    if needed_end > identity.length {
        return Ok(None);
    }
    record(Metric::WicOpen, open_started.elapsed());
    check_decode_current(is_current)?;

    let alloc_started = Instant::now();
    let (mut pixels, charge) = allocate(buffer_len)?;
    record(Metric::PixelAllocation, alloc_started.elapsed());
    check_decode_current(is_current)?;

    let copy_started = Instant::now();
    if pixel_offset != 54 {
        file.seek(SeekFrom::Start(pixel_offset))?;
    }
    // 使用固定 256 KiB 分带读取缓冲，避免为整个 BMP 额外分配并清零大块原始缓冲。
    let chunk_rows = (256 * 1024 / src_row_bytes).clamp(1, height as usize);
    let mut strip = vec![0u8; chunk_rows * src_row_bytes];
    let dst_row_bytes = stride as usize;
    let w_bytes = width as usize * 3;
    let mut file_y = 0usize;
    while file_y < height as usize {
        check_decode_current(is_current)?;
        let rows = (height as usize - file_y).min(chunk_rows);
        let bytes = rows * src_row_bytes;
        if file.read_exact(&mut strip[..bytes]).is_err() {
            return Ok(None);
        }
        for r in 0..rows {
            let y = file_y + r;
            let dst_y = if top_down { y } else { height as usize - 1 - y };
            let src = &strip[r * src_row_bytes..r * src_row_bytes + w_bytes];
            let dst = &mut pixels[dst_y * dst_row_bytes..(dst_y + 1) * dst_row_bytes];
            for (s, d) in src
                .as_chunks::<3>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<4>().0)
            {
                d[0] = s[0];
                d[1] = s[1];
                d[2] = s[2];
                d[3] = 255;
            }
        }
        file_y += rows;
    }
    record(Metric::WicCopyPixels, copy_started.elapsed());
    check_decode_current(is_current)?;

    let verify_started = Instant::now();
    let after = SourceIdentity::read(&identity.path)?;
    record(Metric::SourceIdentityVerify, verify_started.elapsed());
    check_decode_current(is_current)?;
    if *identity != after {
        bail!("图片在解码期间发生变化，已丢弃本次结果");
    }
    Ok(Some(DecodedImage {
        source: identity.clone(),
        width,
        height,
        format: PixelFormat::Bgra8Premultiplied,
        stride,
        pixels,
        animation_poster: None,
        _charge: Some(charge),
    }))
}

#[cfg(test)]
fn orientation_transform(value: u16) -> WICBitmapTransformOptions {
    match value {
        2 => WICBitmapTransformFlipHorizontal,
        3 => WICBitmapTransformRotate180,
        4 => WICBitmapTransformFlipVertical,
        5 => WICBitmapTransformOptions(
            // 像素实验确认此组合先翻转后旋转，EXIF 5 对应主对角线转置。
            WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0,
        ),
        6 => WICBitmapTransformRotate90,
        7 => WICBitmapTransformOptions(
            WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0,
        ),
        8 => WICBitmapTransformRotate270,
        _ => WICBitmapTransformRotate0,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CLSID_WICImagingFactory, ComMta, IWICImagingFactory, ImageBudget, PixelFormat,
        SourceIdentity, checked_layout, decode_wic, is_supported_path, orientation_transform,
        straight_to_premultiplied_bgra, wic_open_hint, wide_nul,
    };
    use anyhow::{Context, Result};
    use std::path::{Path, PathBuf};
    use windows::Win32::Graphics::Imaging::{
        WICBitmapTransformFlipHorizontal, WICBitmapTransformRotate0, WICBitmapTransformRotate90,
    };

    #[test]
    fn straight_to_premultiplied_bgra_applies_premultiplication() {
        // WebP 夹具全是二进制 alpha（0/255），预乘恒等，变异检验里"不预乘"会等价存活；
        // 这里用半透明像素钉住直通→预乘的换算本身，让那条路径有独立的牙。
        // 直通 RGBA (red=200, green=100, blue=50, alpha=128) → PBGRA 预乘。
        let straight = [200, 100, 50, 128, 255, 255, 255, 255];
        let mut out = [0u8; 8];
        straight_to_premultiplied_bgra(&straight, 4, &mut out);
        // 预乘公式 (c * a + 127) / 255：
        // blue=50 → (50*128+127)/255 = (6400+127)/255 = 25（6527/255 = 25.6 → 25）
        // green=100 → (100*128+127)/255 = (12800+127)/255 = 50（12927/255 = 50.69 → 50）
        // red=200 → (200*128+127)/255 = (25600+127)/255 = 100（25727/255 = 100.89 → 100）
        assert_eq!(&out[..4], &[25, 50, 100, 128], "预乘 PBGRA 通道序不对");
        assert_eq!(&out[4..], &[255, 255, 255, 255], "不透明像素必须原样");
    }

    #[test]
    fn straight_to_premultiplied_bgra_handles_rgb_without_alpha() {
        // 无 alpha 的 RGB（samples=3）按不透明处理，三通道原样进 BGRA。
        let straight = [200, 100, 50, 10, 20, 30];
        let mut out = [0u8; 8];
        straight_to_premultiplied_bgra(&straight, 3, &mut out);
        assert_eq!(&out[..4], &[50, 100, 200, 255], "RGB → BGRA 通道序与 alpha");
        assert_eq!(&out[4..], &[30, 20, 10, 255]);
    }

    /// 命名规则定死：同一 pid/tick 下 64 个序号必须互不相同（与 navigation 同款闸）。
    #[test]
    fn unique_test_dir_names_are_unique_within_one_clock_tick() {
        let names: std::collections::HashSet<_> = (0..64)
            .map(|seq| unique_test_dir_name("pixstride-img", 4242, 7_777, seq))
            .collect();
        assert_eq!(names.len(), 64, "同一 pid/tick 下目录名必须互不相同");
    }

    /// 与 `image::navigation::TestDirectory` 同一教训：墙钟按 100ns（甚至更粗）前进，
    /// pid 又拦不住同进程并发的两条用例，`create_dir(...).unwrap()` 会在同一 tick
    /// 撞出 `AlreadyExists (os error 183)`。加进程内序号与碰撞重试（2026-12-19）。
    static NEXT_UNIQUE_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    const UNIQUE_DIR_RETRY_BUDGET: u32 = 64;

    fn unique_test_dir_name(prefix: &str, pid: u32, tick: u128, seq: u64) -> String {
        format!("{prefix}-{pid}-{tick}-{seq}")
    }

    fn unique_test_dir(prefix: &str) -> PathBuf {
        let root = std::env::var_os("PIXSTRIDE_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        std::fs::create_dir_all(&root).unwrap();
        for _ in 0..UNIQUE_DIR_RETRY_BUDGET {
            let seq = NEXT_UNIQUE_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tick = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = root.join(unique_test_dir_name(prefix, std::process::id(), tick, seq));
            match std::fs::create_dir(&path) {
                Ok(()) => return path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("无法创建独占测试目录 {path:?}：{error}"),
            }
        }
        panic!("测试目录连续 {UNIQUE_DIR_RETRY_BUDGET} 次独占创建都撞到已存在路径");
    }

    /// 对自行生成的 JPEG 比较原尺寸与解码器原生缩小，不读取用户图片。
    #[test]
    #[ignore = "显式运行的 Release JPEG 解码诊断"]
    fn release_jpeg_native_scale_probe() -> Result<()> {
        use std::time::Instant;
        use windows::Win32::{
            Foundation::GENERIC_WRITE,
            Graphics::Imaging::{
                GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
                GUID_WICPixelFormat32bppBGRA, IWICBitmapSourceTransform, WICBitmapEncoderNoCache,
            },
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        };
        use windows::core::{Interface, PCWSTR};
        let root = unique_test_dir("pixstride-jpeg-native");
        let path = root.join("generated.jpg");
        let thread_path = path.clone();
        std::thread::spawn(move || -> Result<()> {
            let _com = ComMta::initialize()?;
            // SAFETY: 此测试线程已初始化 MTA；所有 WIC 对象在该线程创建和释放。
            let factory: IWICImagingFactory =
                unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
            let wide = wide_nul(&thread_path);
            {
                // SAFETY: 路径以 NUL 结尾且始终存活；输出位于测试独占目录，非用户原图。
                let stream = unsafe { factory.CreateStream()? };
                // SAFETY: UTF-16 缓冲区有效；此测试独占新文件的写入。
                unsafe { stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0) }?;
                // SAFETY: JPEG GUID 是静态常量；编码接口只在当前 MTA 使用。
                let encoder =
                    unsafe { factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()) }?;
                // SAFETY: 流活到 Commit，编码器尚未初始化。
                unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }?;
                let (mut frame, mut options) = (None, None);
                // SAFETY: 输出槽是可写的栈变量，编码器在当前线程存活。
                unsafe { encoder.CreateNewFrame(&mut frame, &mut options) }?;
                let frame = frame.context("JPEG 编码器未返回帧")?;
                // SAFETY: 帧只在当前 MTA 使用，默认属性有效。
                unsafe { frame.Initialize(None) }?;
                // SAFETY: 固定的 4096×3072 测试图，尺寸不超过当前预算。
                unsafe { frame.SetSize(4096, 3072) }?;
                let mut format = GUID_WICPixelFormat24bppBGR;
                // SAFETY: format 是可写 GUID，成功后检查实际格式以保证行布局。
                unsafe { frame.SetPixelFormat(&mut format) }?;
                assert_eq!(format, GUID_WICPixelFormat24bppBGR);
                let mut row = vec![0u8; 4096 * 3];
                let mut seed = 1u32;
                for _ in 0..3072 {
                    for value in &mut row {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        *value = seed as u8;
                    }
                    // SAFETY: 单行 BGR24 切片恰好有 4096×3 字节，stride 与帧宽一致。
                    unsafe { frame.WritePixels(1, 4096 * 3, &row) }?;
                }
                // SAFETY: 顺序提交帧和编码器，流在作用域退出前保持存活。
                unsafe {
                    frame.Commit()?;
                    encoder.Commit()?;
                }
            }
            let identity = SourceIdentity::read(&thread_path)?;
            for round in 0..8 {
                let full_started = Instant::now();
                let full = decode_wic(
                    &thread_path,
                    &identity,
                    ImageBudget::default(),
                    |_, _| {},
                    || true,
                )?;
                let full_time = full_started.elapsed();
                drop(full);
                let reduced_started = Instant::now();
                // SAFETY: 路径有效且只读；Decoder 与 Frame 都归当前 MTA 线程所有。
                let decoder = unsafe {
                    factory.CreateDecoderFromFilename(
                        PCWSTR(wide.as_ptr()),
                        None,
                        super::GENERIC_READ,
                        super::WICDecodeMetadataCacheOnDemand,
                    )
                }?;
                // SAFETY: 测试文件有一帧；接口保留到像素复制完成。
                let frame = unsafe { decoder.GetFrame(0) }?;
                let transform: IWICBitmapSourceTransform = frame.cast()?;
                let (mut width, mut height) = (1024, 768);
                let mut format = GUID_WICPixelFormat32bppBGRA;
                // SAFETY: 两个尺寸与 GUID 输出槽有效，返回值直接用于 CopyPixels。
                unsafe {
                    transform.GetClosestSize(&mut width, &mut height)?;
                    transform.GetClosestPixelFormat(&mut format)?;
                }
                assert_eq!(format, GUID_WICPixelFormat32bppBGRA);
                // SAFETY: 变换选项来自静态 WIC 常量，无外部指针。
                assert!(
                    unsafe { transform.DoesSupportTransform(WICBitmapTransformRotate0) }?.as_bool()
                );
                let (stride, allocation, _) =
                    checked_layout(width, height, ImageBudget::default())?;
                let mut pixels = vec![0u8; allocation];
                // SAFETY: 尺寸和格式已协商，切片长度为 stride×height，输出为 BGRA8；只读取整个测试图。
                unsafe {
                    transform.CopyPixels(
                        std::ptr::null(),
                        width,
                        height,
                        &format,
                        WICBitmapTransformRotate0,
                        stride,
                        &mut pixels,
                    )
                }?;
                println!(
                    "jpeg-scale round={round} full_us={} reduced_us={} reduced={}x{} bytes={}",
                    full_time.as_micros(),
                    reduced_started.elapsed().as_micros(),
                    width,
                    height,
                    pixels.len()
                );
                assert!(
                    pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|pixel| pixel[3] == 255)
                );
            }
            Ok(())
        })
        .join()
        .unwrap()?;
        Ok(())
    }

    fn write_test_bmp(path: &Path) {
        let mut bmp = vec![0u8; 62];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&62u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&2i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&1i32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[34..38].copy_from_slice(&8u32.to_le_bytes());
        bmp[54..62].copy_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        std::fs::write(path, bmp).unwrap();
    }

    #[test]
    fn wic_open_hint_maps_each_verified_hresult_to_its_own_action() {
        // 三个分组必须有各自的文案，否则"缺组件"与"文件损坏"在用户那里长成同一句话。
        let missing = wic_open_hint(windows::core::HRESULT(0x8898_2F50u32 as i32)); // COMPONENTNOTFOUND
        assert!(
            missing.contains("缺少解码"),
            "缺组件应指向装扩展：{missing}"
        );
        assert!(missing.contains("Microsoft Store"));
        // REGDB_E_CLASSNOTREG 与 COMPONENTNOTFOUND 同一处置。
        assert_eq!(
            wic_open_hint(windows::core::HRESULT(0x8004_0154u32 as i32)),
            missing
        );
        let corrupt = wic_open_hint(windows::core::HRESULT(0x8898_2F60u32 as i32)); // BADIMAGE
        assert!(corrupt.contains("损坏"), "坏图像应指向重存：{corrupt}");
        assert_ne!(corrupt, missing, "缺组件与文件损坏是两件事，不能共用一句话");
        // 头损坏用的是 BADHEADER 0x88982F61（SDK 里没有 WRONGHEADER 这个符号）。
        assert_eq!(
            wic_open_hint(windows::core::HRESULT(0x8898_2F61u32 as i32)),
            corrupt
        );
        // 0x88982F51 是 IMAGESIZEOUTOFRANGE，不是"头损坏"：它落进未知码，交给调用方显示原值，
        // 而不是被误报成"文件坏了"。
        assert_eq!(
            wic_open_hint(windows::core::HRESULT(0x8898_2F51u32 as i32)),
            "WIC 无法打开图片",
            "尺寸越界不该被归因成文件损坏"
        );
        // 0x88982F8B = COMPONENTINITIALIZEFAILURE，CI 上没装 HEIF/AVIF 商店包时回的就是它。
        // 它必须有自己的一句：既不能和"缺组件"同一句（本机无证据排除"装了但起不来"），
        // 也不能退回通用文案（那样用户拿不到任何可做的动作）。
        let init_failure = wic_open_hint(windows::core::HRESULT(0x8898_2F8Bu32 as i32));
        assert!(
            init_failure.contains("未能启动"),
            "组件初始化失败应说明是没启动起来：{init_failure}"
        );
        assert!(
            init_failure.contains("安装或重装"),
            "给出的动作要对\"没装\"和\"装了起不来\"两种原因都成立：{init_failure}"
        );
        assert!(init_failure.contains("Microsoft Store"));
        assert_ne!(
            init_failure, missing,
            "两种原因不同，不能共用\"缺组件\"那一句"
        );
        assert_ne!(init_failure, corrupt, "组件问题不该被报成文件损坏");
        assert_ne!(
            init_failure, "WIC 无法打开图片",
            "已知码不该落回没有动作的通用文案"
        );
        crate::i18n::with_locale(crate::i18n::Locale::En, || {
            for code in [
                0x8898_2F50u32,
                0x8004_0154,
                0x8898_2F60,
                0x8898_2F51,
                0x8898_2F8B,
            ] {
                let text = wic_open_hint(windows::core::HRESULT(code as i32));
                assert!(
                    text.is_ascii() && !text.is_empty(),
                    "英文界面下 WIC 提示不应混入中文：{text:?}"
                );
            }
            assert_ne!(
                wic_open_hint(windows::core::HRESULT(0x8898_2F8Bu32 as i32)),
                wic_open_hint(windows::core::HRESULT(0x8898_2F50u32 as i32)),
                "英文界面下两个码也各自一句"
            );
        });
    }

    #[test]
    fn computes_checked_bgra_layout() {
        let (stride, length, bytes) = checked_layout(3, 2, ImageBudget::default()).unwrap();
        assert_eq!((stride, length, bytes), (12, 24, 24));
    }

    #[test]
    fn rejects_zero_overflow_budget_and_d3d_texture_dimensions() {
        let budget = ImageBudget::default();
        assert!(checked_layout(0, 1, budget).is_err());
        assert!(checked_layout(u32::MAX, u32::MAX, budget).is_err());
        assert!(checked_layout(16_385, 1, budget).is_err());
        assert!(checked_layout(9000, 9000, budget).is_err());
    }

    #[test]
    fn accepts_static_and_gif_poster_extensions_case_insensitively() {
        for name in [
            "photo.JPG",
            "image.jpeg",
            "image.PnG",
            "scan.bmp",
            "poster.GiF",
            "vector.SvG",
        ] {
            assert!(is_supported_path(Path::new(name)));
        }
        for name in ["camera.raw", "vector.svgz", "text.png.exe"] {
            assert!(!is_supported_path(Path::new(name)));
        }
    }

    #[test]
    fn maps_exif_orientation_to_wic_transform() {
        assert_eq!(orientation_transform(1), WICBitmapTransformRotate0);
        assert_eq!(
            orientation_transform(2).0,
            WICBitmapTransformFlipHorizontal.0
        );
        assert_eq!(orientation_transform(6), WICBitmapTransformRotate90);
    }

    #[test]
    fn wic_decodes_generated_bmp_to_premultiplied_bgra() {
        let root = unique_test_dir("pixstride-wic-bmp");
        let path = root.join("测试.bmp");
        write_test_bmp(&path);

        let thread_path = path.clone();
        let decoded = std::thread::spawn(move || {
            let _com = ComMta::initialize()?;
            let identity = SourceIdentity::read(&thread_path)?;
            decode_wic(
                &thread_path,
                &identity,
                ImageBudget::default(),
                |_, _| {},
                || true,
            )
        })
        .join()
        .unwrap()
        .unwrap();
        assert_eq!((decoded.width, decoded.height, decoded.stride), (2, 1, 8));
        assert_eq!(decoded.pixels, [0, 0, 255, 255, 0, 255, 0, 255]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wic_returns_an_error_for_truncated_image_data() {
        let root = unique_test_dir("pixstride-wic-truncated");
        let path = root.join("broken.jpg");
        std::fs::write(&path, [0xff, 0xd8, 0xff, 0x00]).unwrap();

        let thread_path = path.clone();
        let result = std::thread::spawn(move || {
            let _com = ComMta::initialize()?;
            let identity = SourceIdentity::read(&thread_path)?;
            decode_wic(
                &thread_path,
                &identity,
                ImageBudget::default(),
                |_, _| {},
                || true,
            )
        })
        .join()
        .unwrap();
        assert!(result.is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn source_budget_rejection_precedes_exif_and_pixel_allocation() {
        use crate::diagnostics::Metric;
        let root = unique_test_dir("pixstride-budget-preflight");
        let path = root.join("small.bmp");
        write_test_bmp(&path);
        std::thread::spawn(move || {
            let _com = ComMta::initialize().unwrap();
            let identity = SourceIdentity::read(&path).unwrap();
            let stages = std::cell::RefCell::new(Vec::new());
            let budget = ImageBudget {
                max_decoded_bytes: 4,
                ..ImageBudget::default()
            };
            let error = decode_wic(
                &path,
                &identity,
                budget,
                |metric, _| stages.borrow_mut().push(metric),
                || true,
            )
            .unwrap_err();
            assert!(error.is::<super::BudgetRejection>());
            let stages = stages.into_inner();
            assert!(
                stages
                    .iter()
                    .any(|metric| matches!(metric, Metric::ImageSourceBudget))
            );
            assert!(!stages.iter().any(|metric| matches!(
                metric,
                Metric::WicExif | Metric::PixelAllocation | Metric::WicCopyPixels
            )));
        })
        .join()
        .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn failed_wic_open_still_records_total_and_stage_timing() {
        use crate::diagnostics::Metric;
        let root = unique_test_dir("pixstride-wic-failed-timing");
        let path = root.join("broken.jpg");
        std::fs::write(&path, [0xff, 0xd8]).unwrap();
        let metrics = std::thread::spawn(move || {
            let _com = ComMta::initialize().unwrap();
            let identity = SourceIdentity::read(&path).unwrap();
            let metrics = std::cell::RefCell::new(Vec::new());
            let result = decode_wic(
                &path,
                &identity,
                ImageBudget::default(),
                |metric, _| metrics.borrow_mut().push(metric),
                || true,
            );
            assert!(result.is_err());
            metrics.into_inner()
        })
        .join()
        .unwrap();
        assert!(
            metrics
                .iter()
                .any(|metric| matches!(metric, Metric::WicOpen))
        );
        assert!(
            metrics
                .iter()
                .any(|metric| matches!(metric, Metric::ImageDecodeTotal))
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn source_revision_changes_after_replacement_and_deleted_file_is_rejected() {
        let root = unique_test_dir("pixstride-source-revision");
        let path = root.join("sample.bmp");
        std::fs::write(&path, [1, 2]).unwrap();
        let old = SourceIdentity::read(&path).unwrap();
        std::fs::write(&path, [1, 2, 3]).unwrap();
        assert_ne!(SourceIdentity::read(&path).unwrap(), old);
        std::fs::remove_file(&path).unwrap();
        assert!(SourceIdentity::read(&path).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stale_request_is_cancelled_before_opening_wic() {
        let identity = SourceIdentity::read(Path::new("Cargo.toml")).unwrap();
        let stages = std::cell::RefCell::new(Vec::new());
        let result = decode_wic(
            Path::new("unused.jpg"),
            &identity,
            ImageBudget::default(),
            |metric, _| stages.borrow_mut().push(metric),
            || false,
        );
        assert!(result.unwrap_err().is::<super::DecodeCancelled>());
        assert!(
            !stages
                .borrow()
                .iter()
                .any(|metric| matches!(metric, crate::diagnostics::Metric::WicOpen))
        );
    }

    #[test]
    fn stale_request_after_wic_open_skips_allocation_and_copy_pixels() {
        use crate::diagnostics::Metric;
        let root = unique_test_dir("pixstride-wic-cancel-open");
        let path = root.join("test.bmp");
        write_test_bmp(&path);
        std::thread::spawn(move || {
            let _com = ComMta::initialize().unwrap();
            let identity = SourceIdentity::read(&path).unwrap();
            let active = std::cell::Cell::new(true);
            let stages = std::cell::RefCell::new(Vec::new());
            let result = decode_wic(
                &path,
                &identity,
                ImageBudget::default(),
                |metric, _| {
                    if matches!(metric, Metric::WicOpen) {
                        active.set(false);
                    }
                    stages.borrow_mut().push(metric);
                },
                || active.get(),
            );
            assert!(result.unwrap_err().is::<super::DecodeCancelled>());
            assert!(
                !stages.borrow().iter().any(|metric| matches!(
                    metric,
                    Metric::PixelAllocation | Metric::WicCopyPixels
                ))
            );
        })
        .join()
        .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wic_round_trips_generated_jpeg_and_png_samples() {
        use windows::{
            Win32::{
                Foundation::GENERIC_WRITE,
                Graphics::Imaging::{
                    GUID_ContainerFormatJpeg, GUID_ContainerFormatPng,
                    GUID_WICPixelFormat32bppBGRA, WICBitmapEncoderNoCache,
                },
                System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            },
            core::PCWSTR,
        };

        let root = unique_test_dir("pixstride-wic-formats");
        let thread_root = root.clone();
        std::thread::spawn(move || -> Result<()> {
            let _com = ComMta::initialize()?;
            // SAFETY: 测试线程已初始化 MTA，Factory 与编码器/流对象均只在该线程创建和释放。
            let factory: IWICImagingFactory =
                unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }?;
            for (extension, container) in [
                ("jpg", &GUID_ContainerFormatJpeg),
                ("png", &GUID_ContainerFormatPng),
            ] {
                let path = thread_root.join(format!("sample.{extension}"));
                let wide = wide_nul(&path);
                // SAFETY: 路径以 NUL 结尾且在编码器写入期间保持有效；文件位于测试专用临时目录。
                let stream = unsafe { factory.CreateStream()? };
                unsafe { stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0) }?;
                // SAFETY: container 是 WIC 提供的静态 GUID；Encoder 在当前 MTA 中使用。
                let encoder = unsafe { factory.CreateEncoder(container, std::ptr::null()) }?;
                // SAFETY: stream 在 encoder Commit 前保持存活，NoCache 不保留调用方像素缓冲区。
                unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }?;
                let (mut frame, mut options) = (None, None);
                // SAFETY: 两个输出槽为有效栈地址，返回接口由当前线程持有。
                unsafe { encoder.CreateNewFrame(&mut frame, &mut options) }?;
                let frame = frame.context("WIC 编码器未返回 Frame")?;
                // SAFETY: None 使用编码器默认属性；Frame 与 Encoder 属于同一 apartment。
                unsafe { frame.Initialize(None) }?;
                // SAFETY: 尺寸为测试内固定的小型 2×1 图，Format GUID 可由 Frame 修改为实际编码格式。
                unsafe { frame.SetSize(2, 1) }?;
                let mut format = GUID_WICPixelFormat32bppBGRA;
                // SAFETY: format 是可写 GUID 槽，帧只在当前 MTA 线程使用。
                unsafe { frame.SetPixelFormat(&mut format) }?;
                let pixels = if extension == "png" {
                    [0, 0, 255, 128, 0, 255, 0, 255]
                } else {
                    [0, 0, 255, 255, 0, 255, 0, 255]
                };
                // SAFETY: 两像素 BGRA 行长为 8 字节，slice 长度和 stride 均匹配 2×1 图像。
                unsafe { frame.WritePixels(1, 8, &pixels) }?;
                // SAFETY: 编码器和 Frame 均已初始化，Commit 按顺序完成文件写入。
                unsafe {
                    frame.Commit()?;
                    encoder.Commit()?;
                }
            }
            for extension in ["jpg", "png"] {
                let path = thread_root.join(format!("sample.{extension}"));
                let identity = SourceIdentity::read(&path)?;
                let decoded =
                    decode_wic(&path, &identity, ImageBudget::default(), |_, _| {}, || true)?;
                assert_eq!((decoded.width, decoded.height), (2, 1));
                assert_eq!(decoded.format, PixelFormat::Bgra8Premultiplied);
                assert_eq!(decoded.pixels.len(), 8);
                if extension == "png" {
                    assert_eq!(decoded.pixels[3], 128);
                    assert!(decoded.pixels[2] <= decoded.pixels[3]);
                }
            }
            Ok(())
        })
        .join()
        .unwrap()
        .unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
}
