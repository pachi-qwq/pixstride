//! 纯 Rust 读取图片里的 EXIF 拍摄参数，供「图片信息」界面显示。
//!
//! 只交付原始值，不做单位换算、不做显示格式化（时间按 `2006:01:02 14:32:00` 原样返回，
//! 曝光时间是秒而不是 `1/125` 字符串），怎么说人话由界面侧决定。零外部依赖、零 `unsafe`：
//! 所有解析都走切片、`chunks_exact` 与 `from_le_bytes`/`from_be_bytes`。
//!
//! 本模块与 `src/image.rs` 的 `parse_jpeg_exif_orientation` **并存**而不是取代它：那条路径为解码
//! 服务，只要标签 274，且必须对任何输入给出确定答案（读不到就是方向 1，不能向上抛错）；本模块要的
//! 是尽量完整的拍摄记录，并且必须把"没有记录"与"记录不可信"区分开交给界面。
//!
//! 容器由魔术字节判定，不看扩展名（与 `src/large/stream.rs` 一致）：JPEG 的 APP1 `Exif\0\0`、
//! 裸 TIFF（II/MM 双字节序）、PNG 的 `eXIf` 块。WebP/GIF/BMP/ICO 一律 `NoRecord`——本模块没有为
//! 它们写解析代码，不假装支持。
//!
//! 三条边界（与 `src/large/stream.rs::inspect_tiff`、`src/image.rs` 的 JPEG 段扫描同风格）：
//! - 读取有界：JPEG 段表只扫头部 `JPEG_HEAD_SCAN_BYTES`；裸 TIFF 按需前缀增长到
//!   `TIFF_READ_MAX_BYTES` 为止，够不到的字段按缺失处理，绝不为了"也许在后面"读穿整个文件。
//! - 偏移有界：IFD 偏移、条目表长度、外部数据偏移、下一 IFD 指针，一律先确认落在范围内再取切片。
//! - 规模有界：IFD 条目数、单字段长度各有上限；有理数分母为 0 视为该字段缺失（不做除法）。
//!
//! 语义分工要写清楚：**目录树**坏掉（TIFF 头非法、IFD 偏移越界、条目数超限、条目表截断、被声明
//! 存在的子 IFD 找不到、受支持标签上出现 TIFF 6.0 之外的类型代码）说明整条记录不可信 →
//! `Invalid(原因)`；**单个字段**坏掉（类型与该标签不符、声明长度超限、值偏移越界、分母为 0、
//! 时间串不成形）只丢这个字段，其余照常返回。这样一份 Make 偏移被改坏的图仍能给出机身、镜头与
//! 曝光，而一张目录表本身是伪造的图不会被拼成"看起来可信"的记录。

use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};

use anyhow::{Context, Result, bail};

use super::FILE_FLAG_SEQUENTIAL_SCAN;

/// JPEG 段表扫描预算。EXIF/ICC/XMP 加上若干量化表与 Huffman 表通常远小于 100 KiB；给到 256 KiB
/// 是为了容纳"元数据段排在 DQT/DHT 之后"以及带大预览图的多段 APP1，同时守住不为"也许在后面"
/// 把熵编码流读进内存的底线。`stream.rs` 找 SOF 用 128 KiB，本模块要找的段可能更靠后，故放宽一倍。
const JPEG_HEAD_SCAN_BYTES: usize = 256 * 1024;
/// 裸 TIFF 文件的前缀读取上限，与 `stream.rs` 的单批解码预算 `DECODE_BATCH_BYTES` 同量级：超过它
/// 就不再为元数据继续读文件。够不到的偏移一律按"读不到"处理（字段缺失），不当成文件损坏。
const TIFF_READ_MAX_BYTES: usize = 16 * 1024 * 1024;
/// 前缀缓冲每次增长的粒度，避免为一串相邻字段反复小读。
const TIFF_WINDOW_STEP_BYTES: usize = 256 * 1024;
/// 单个 IFD 条目数上限：合法目录只有几十个标签，取值与风格同 `stream.rs::TIFF_MAX_IFD_ENTRIES`，
/// 超出即视为被篡改成 DoS 载荷。
const MAX_IFD_ENTRIES: usize = 512;
/// 单个字段声明长度上限（ASCII 字符串与数值数组共用）。超限的字段直接丢弃，而不是截断展示——
/// 截断会把 "Canon EOS R5" 的后半段悄悄吃掉，读出来反而更像假数据。
const MAX_FIELD_BYTES: usize = 4 * 1024;
/// PNG `eXIf` 块长度上限：EXIF 块理论上可到 4 GiB，但拍摄参数块不会超过预览缩略图，超过上限就
/// 不把整块读进内存。
const PNG_EXIF_CHUNK_MAX: usize = 128 * 1024;
/// PNG 一次遍历允许跳过的块数预算，防止被异常块链拖成死循环。
const PNG_CHUNK_SCAN_MAX: usize = 4096;
/// `Exif\0\0` 标识；6 字节，后面紧跟 TIFF 块，IFD 偏移一律以 TIFF 块首为原点计算。
const EXIF_IDENTIFIER: &[u8] = b"Exif\0\0";
/// TIFF 头部版本号。42 = Classic TIFF，43 = BigTIFF（本模块不读，见 `ExifInvalid::BigTiffUnsupported`）。
const TIFF_VERSION_CLASSIC: u16 = 42;
const TIFF_VERSION_BIG: u16 = 43;

const TAG_IMAGE_DESCRIPTION: u16 = 270;
const TAG_MAKE: u16 = 271;
const TAG_MODEL: u16 = 272;
const TAG_ORIENTATION: u16 = 274;
const TAG_X_RESOLUTION: u16 = 282;
const TAG_Y_RESOLUTION: u16 = 283;
const TAG_RESOLUTION_UNIT: u16 = 296;
const TAG_SOFTWARE: u16 = 305;
const TAG_DATE_TIME: u16 = 306;
const TAG_ARTIST: u16 = 315;
const TAG_EXPOSURE_TIME: u16 = 33434;
const TAG_F_NUMBER: u16 = 33437;
const TAG_EXIF_IFD: u16 = 34665;
const TAG_GPS_IFD: u16 = 34853;
const TAG_EXPOSURE_PROGRAM: u16 = 34850;
const TAG_ISO: u16 = 34855;
const TAG_SENSITIVITY_TYPE: u16 = 34864;
const TAG_STANDARD_OUTPUT_SENSITIVITY: u16 = 34865;
const TAG_RECOMMENDED_EXPOSURE_INDEX: u16 = 34866;
const TAG_ISO_SPEED: u16 = 34867;
const TAG_DATE_TIME_ORIGINAL: u16 = 36867;
const TAG_DATE_TIME_DIGITIZED: u16 = 36868;
const TAG_BRIGHTNESS: u16 = 37379;
const TAG_METERING_MODE: u16 = 37383;
const TAG_EXPOSURE_BIAS: u16 = 37380;
const TAG_FLASH: u16 = 37385;
const TAG_FOCAL_LENGTH: u16 = 37386;
const TAG_COLOR_SPACE: u16 = 40961;
const TAG_WHITE_BALANCE: u16 = 41987;
const TAG_FOCAL_LENGTH_IN_35MM: u16 = 41989;
const TAG_LENS_MAKE: u16 = 42035;
const TAG_LENS_MODEL: u16 = 42036;

const TAG_GPS_LATITUDE_REF: u16 = 1;
const TAG_GPS_LATITUDE: u16 = 2;
const TAG_GPS_LONGITUDE_REF: u16 = 3;
const TAG_GPS_LONGITUDE: u16 = 4;
const TAG_GPS_ALTITUDE_REF: u16 = 5;
const TAG_GPS_ALTITUDE: u16 = 6;
const TAG_GPS_TIME_STAMP: u16 = 7;
const TAG_GPS_IMAGE_DIRECTION: u16 = 17;
const TAG_GPS_MAP_DATUM: u16 = 18;
const TAG_GPS_DATE_STAMP: u16 = 29;

/// TIFF 6.0 字段类型代码里本模块会用到的几个。
const TYPE_BYTE: u16 = 1;
const TYPE_ASCII: u16 = 2;
const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;
const TYPE_RATIONAL: u16 = 5;
const TYPE_UNDEFINED: u16 = 7;
const TYPE_SRATIONAL: u16 = 10;

/// 受支持标签集合。读条目表时用它决定"这条目的类型代码是否必须可解释"（见 `read_dir`）：
/// 只有本模块要读的标签才参与判死，厂商私有标签里的垃圾类型不牵连整条记录。
const NEEDED_TAGS: &[u16] = &[
    TAG_IMAGE_DESCRIPTION,
    TAG_MAKE,
    TAG_MODEL,
    TAG_ORIENTATION,
    TAG_X_RESOLUTION,
    TAG_Y_RESOLUTION,
    TAG_RESOLUTION_UNIT,
    TAG_SOFTWARE,
    TAG_DATE_TIME,
    TAG_ARTIST,
    TAG_EXIF_IFD,
    TAG_GPS_IFD,
    TAG_EXPOSURE_PROGRAM,
    TAG_EXPOSURE_TIME,
    TAG_F_NUMBER,
    TAG_ISO,
    TAG_SENSITIVITY_TYPE,
    TAG_STANDARD_OUTPUT_SENSITIVITY,
    TAG_RECOMMENDED_EXPOSURE_INDEX,
    TAG_ISO_SPEED,
    TAG_DATE_TIME_ORIGINAL,
    TAG_DATE_TIME_DIGITIZED,
    TAG_BRIGHTNESS,
    TAG_EXPOSURE_BIAS,
    TAG_METERING_MODE,
    TAG_FLASH,
    TAG_FOCAL_LENGTH,
    TAG_COLOR_SPACE,
    TAG_FOCAL_LENGTH_IN_35MM,
    TAG_LENS_MAKE,
    TAG_LENS_MODEL,
    TAG_GPS_ALTITUDE_REF,
];

/// EXIF 记录不可信的具体原因：分类到界面能直接分辨"没有"与"坏了哪一种"，可枚举、可断言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExifInvalid {
    /// 找到以 `Exif\0\0` 开头的 APP1 段，但段里剩下的字节连最小 TIFF 头都放不下。
    App1WithoutTiff,
    /// TIFF 字节序标记不是 II/MM，或版本号不是 42。
    BadTiffHeader,
    /// 版本号 43 的 BigTIFF：偏移宽度与目录布局都不同，本模块只读 Classic TIFF。
    BigTiffUnsupported,
    /// IFD 起始偏移落在缓冲区（或读取预算）之外。
    IfdOffsetOutOfScope,
    /// 单个 IFD 声明的条目数超过 `MAX_IFD_ENTRIES`。
    EntryCountExceeded,
    /// 条目表或下一 IFD 指针在缓冲区内被截断。
    Truncated,
    /// 受支持标签上出现 TIFF 6.0 类型代码 1..=12 之外的值——这张目录表不是 TIFF。
    UnsupportedType,
    /// IFD0 声明了 Exif 子 IFD 指针（34665），但指针不可用或其位置没有目录。
    ExifIfdPointerBroken,
    /// IFD0 声明了 GPS 子 IFD 指针（34853），但指针不可用或其位置没有目录。
    GpsIfdPointerBroken,
    /// PNG `eXIf` 块声明长度超过 `PNG_EXIF_CHUNK_MAX`。
    MetadataBlockOversize,
}

impl ExifInvalid {
    /// 诊断短标签。界面侧可自行决定怎么说，这里只保证原因可枚举、可区分。
    // 与 `read_exif` 同理：界面接线前非测试构建里没有调用方。
    #[allow(dead_code)]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::App1WithoutTiff => "APP1 声称有 EXIF，但里面没有 TIFF",
            Self::BadTiffHeader => "TIFF 头非法",
            Self::BigTiffUnsupported => "BigTIFF 暂不支持",
            Self::IfdOffsetOutOfScope => "IFD 偏移越界",
            Self::EntryCountExceeded => "IFD 条目数超限",
            Self::Truncated => "EXIF 记录被截断",
            Self::UnsupportedType => "出现不受支持的 TIFF 类型代码",
            Self::ExifIfdPointerBroken => "Exif 子 IFD 指针损坏",
            Self::GpsIfdPointerBroken => "GPS 子 IFD 指针损坏",
            Self::MetadataBlockOversize => "EXIF 元数据块超出长度上限",
        }
    }
}

/// 读取结果。三态而不是"错误 + 空值"：这张图没有 EXIF 是正常状态，不该在界面上表现为失败。
/// 只派生 `PartialEq`——`Exif` 带浮点字段，`Eq` 本来就不成立。
// 契约要求 `Present(Exif)` 内联整条记录（约 648 字节）而不是套一层 Box：这条记录每张图读一次、
// 只在切图时随界面渲染移动，为省一次堆分配而把消费侧写成 `Present(&exif)` 不值。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ExifRead {
    /// 至少解析出一个受支持字段。
    Present(Exif),
    /// 容器里没有 EXIF/TIFF 元数据块；或块结构完好但没有任何受支持字段命中。都不是错误。
    NoRecord,
    /// 有元数据块但记录不可信，带可诊断的原因。
    Invalid(ExifInvalid),
}

/// 一条 EXIF 记录里的原始拍摄参数；全部 `Option`，缺失即 `None`，不做任何格式化。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Exif {
    /// 36867 DateTimeOriginal，形如 `2006:01:02 14:32:00`，原样保留。
    pub(crate) capture_time: Option<String>,
    /// 36868 DateTimeDigitized。
    pub(crate) digitized_time: Option<String>,
    /// 306 DateTime（IFD0 的文件修改时间）。
    pub(crate) time: Option<String>,
    /// 271 Make。
    pub(crate) make: Option<String>,
    /// 272 Model。
    pub(crate) model: Option<String>,
    /// 305 Software。
    pub(crate) software: Option<String>,
    /// 315 Artist。
    pub(crate) artist: Option<String>,
    /// 270 ImageDescription。
    pub(crate) image_description: Option<String>,
    /// 42035 LensMake。
    pub(crate) lens_make: Option<String>,
    /// 42036 LensModel。
    pub(crate) lens_model: Option<String>,
    /// 37386 FocalLength，毫米。
    pub(crate) focal_length_mm: Option<f64>,
    /// 41989 FocalLengthIn35mmFilm，毫米等效焦距（EXIF 里就是整数）。
    pub(crate) focal_length_in_35mm: Option<u32>,
    /// 33437 FNumber。
    pub(crate) f_number: Option<f64>,
    /// 33434 ExposureTime，秒；长曝光会 > 1，常见的是 1/125 这类小数。
    pub(crate) exposure_time_seconds: Option<f64>,
    /// 37380 ExposureBiasValue，EV。SRATIONAL，0.0 与负值都是有效读数。
    pub(crate) exposure_bias_ev: Option<f64>,
    /// 34855 ISOSpeedRatings；缺失时按 `iso_speed` 的注释回退。
    pub(crate) iso: Option<u32>,
    /// 41987 WhiteBalance。
    pub(crate) white_balance: Option<u32>,
    /// 37385 Flash 位标志原值。
    pub(crate) flash: Option<u32>,
    /// 37383 MeteringMode。
    pub(crate) metering_mode: Option<u32>,
    /// 34850 ExposureProgram。
    pub(crate) exposure_program: Option<u32>,
    /// 37379 BrightnessValue，SRATIONAL（APEX 亮度）。
    pub(crate) brightness_ev: Option<f64>,
    /// 274 Orientation，仅 1..=8，越界当缺失。
    pub(crate) orientation: Option<u8>,
    /// 40961 ColorSpace（1 = sRGB，2 = AdobeRGB，0xFFFF = 未标定）。
    pub(crate) color_space: Option<u32>,
    /// 282 XResolution。
    pub(crate) x_resolution: Option<f64>,
    /// 283 YResolution。
    pub(crate) y_resolution: Option<f64>,
    /// 296 ResolutionUnit。
    pub(crate) resolution_unit: Option<u32>,
    /// GPS 子 IFD。
    pub(crate) gps: Option<Gps>,
}

impl Exif {
    /// 一个受支持字段都没命中。调用方据此把"结构完好但空无一物"归入 `NoRecord`：界面要回答的是
    /// "有没有可展示的拍摄信息"，而不是"有没有一个字节为 0 的 TIFF 块"。
    fn is_empty(&self) -> bool {
        let Self {
            capture_time,
            digitized_time,
            time,
            make,
            model,
            software,
            artist,
            image_description,
            lens_make,
            lens_model,
            focal_length_mm,
            focal_length_in_35mm,
            f_number,
            exposure_time_seconds,
            exposure_bias_ev,
            iso,
            white_balance,
            flash,
            metering_mode,
            exposure_program,
            brightness_ev,
            orientation,
            color_space,
            x_resolution,
            y_resolution,
            resolution_unit,
            gps,
        } = self;
        // 逐字段判空：新增字段时必须在这里补一行，否则会被"看不见"地漏掉（解构会先编译失败）。
        capture_time.is_none()
            && digitized_time.is_none()
            && time.is_none()
            && make.is_none()
            && model.is_none()
            && software.is_none()
            && artist.is_none()
            && image_description.is_none()
            && lens_make.is_none()
            && lens_model.is_none()
            && focal_length_mm.is_none()
            && focal_length_in_35mm.is_none()
            && f_number.is_none()
            && exposure_time_seconds.is_none()
            && exposure_bias_ev.is_none()
            && iso.is_none()
            && white_balance.is_none()
            && flash.is_none()
            && metering_mode.is_none()
            && exposure_program.is_none()
            && brightness_ev.is_none()
            && orientation.is_none()
            && color_space.is_none()
            && x_resolution.is_none()
            && y_resolution.is_none()
            && resolution_unit.is_none()
            && gps.is_none()
    }
}

/// GPS 子 IFD 的原始值。经纬度按 EXIF 的度/分/秒三段分开给出（合成十进制度是显示层的事），
/// 引用方向与海拔参照保留单字符。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Gps {
    /// 2 GPSLatitude 第 1 段（度）。
    pub(crate) lat_deg: Option<f64>,
    /// 2 GPSLatitude 第 2 段（分）。
    pub(crate) lat_min: Option<f64>,
    /// 2 GPSLatitude 第 3 段（秒）。
    pub(crate) lat_sec: Option<f64>,
    /// 1 GPSLatitudeRef，`N` 或 `S`。
    pub(crate) lat_ref: Option<char>,
    /// 4 GPSLongitude 第 1 段（度）。
    pub(crate) lon_deg: Option<f64>,
    /// 4 GPSLongitude 第 2 段（分）。
    pub(crate) lon_min: Option<f64>,
    /// 4 GPSLongitude 第 3 段（秒）。
    pub(crate) lon_sec: Option<f64>,
    /// 3 GPSLongitudeRef，`E` 或 `W`。
    pub(crate) lon_ref: Option<char>,
    /// 6 GPSAltitude，米。
    pub(crate) altitude_m: Option<f64>,
    /// 5 GPSAltitudeRef 原值，`'0'` = 海平面以上，`'1'` = 以下。规范类型是 BYTE，但确有写手写成
    /// ASCII `"0"`/`"1"`，两种都收并归一成同一个数字字符；语义（正负号）留给界面解释。
    pub(crate) alt_ref: Option<char>,
    /// 17 GPSImgDirection，度。
    pub(crate) direction_deg: Option<f64>,
    /// 7 GPSTimeStamp 的时/分/秒三段原始有理数。
    pub(crate) timestamp: Option<[f64; 3]>,
    /// 29 GPSDateStamp，`2006:01:02` 形态。
    pub(crate) date: Option<String>,
    /// 18 GPSMapDatum。
    pub(crate) map_datum: Option<String>,
}

impl Gps {
    fn is_empty(&self) -> bool {
        let Self {
            lat_deg,
            lat_min,
            lat_sec,
            lat_ref,
            lon_deg,
            lon_min,
            lon_sec,
            lon_ref,
            altitude_m,
            alt_ref,
            direction_deg,
            timestamp,
            date,
            map_datum,
        } = self;
        lat_deg.is_none()
            && lat_min.is_none()
            && lat_sec.is_none()
            && lat_ref.is_none()
            && lon_deg.is_none()
            && lon_min.is_none()
            && lon_sec.is_none()
            && lon_ref.is_none()
            && altitude_m.is_none()
            && alt_ref.is_none()
            && direction_deg.is_none()
            && timestamp.is_none()
            && date.is_none()
            && map_datum.is_none()
    }
}

/// 读取一张图片的 EXIF 拍摄参数。任何 IO 失败都走 `Err`——读不动文件不是"这张图没有 EXIF"，
/// 更不能塞进 `Invalid` 让界面把磁盘问题报成"记录损坏"。
// 界面接线在下一个提交：本模块按契约先交付读取侧，所以此刻非测试构建里没有调用方。
// 只在这一层压 dead_code，模块内部的辅助函数仍受死代码检查保护。
#[allow(dead_code)]
pub(crate) fn read_exif(path: &Path) -> Result<ExifRead> {
    // 与 `src/image.rs` 的解码路径同一个提示位：元数据是顺序扫一遍的头，不需要系统提前读。
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
        .with_context(|| format!("打开图片读取 EXIF 失败：{}", path.display()))?;
    let length = file
        .metadata()
        .with_context(|| format!("读取图片长度失败：{}", path.display()))?
        .len();
    let magic = read_head(&mut file, 8)?;
    if magic.len() >= 3 && magic[..3] == [0xFF, 0xD8, 0xFF] {
        return jpeg_record(&mut file, length);
    }
    if magic.len() == 8 && magic[..8] == *b"\x89PNG\r\n\x1a\n" {
        return png_record(&mut file, length);
    }
    if magic.len() >= 2 && (magic[..2] == *b"II" || magic[..2] == *b"MM") {
        // 裸 TIFF 要把句柄交给按需增长的窗口，因此这里移交所有权而不是借用。
        return tiff_record(file, length);
    }
    // WebP/GIF/BMP/ICO/AVIF 等：本模块没有对应的容器解析，明确交付"没有记录"。
    Ok(ExifRead::NoRecord)
}

/// 从文件开头最多读 `want` 字节；文件更短就返回实际读到的部分（不报错，由调用方按长度判断）。
fn read_head(file: &mut File, want: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; want];
    let mut got = 0usize;
    while got < want {
        match file.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(step) => got += step,
            Err(error) => return Err(error).context("读取图片头部失败"),
        }
    }
    buf.truncate(got);
    Ok(buf)
}

/// JPEG：扫段表找 APP1 + `Exif\0\0`。SOS（0xDA）之后进入熵编码数据，不再找；EOI 同样终止扫描。
///
/// 多段 APP1（厂商预览图、XMP、大 EXIF 分片）逐段试过去，取**第一个带 TIFF 头**的；只见过
/// `Exif\0\0` 但每段头部都不可信的，取第一个失败原因报 `Invalid`。注意：不拼接"后一段 APP1 继续
/// 前一段 TIFF"的老式分片写法——那要求跨段重建偏移空间，本模块按段独立解析（模块注释已声明）。
fn jpeg_record(file: &mut File, length: u64) -> Result<ExifRead> {
    let want =
        usize::try_from(length.min(JPEG_HEAD_SCAN_BYTES as u64)).unwrap_or(JPEG_HEAD_SCAN_BYTES);
    file.seek(SeekFrom::Start(0))?;
    let head = read_head(file, want)?;
    if head.len() < 4 || head[0] != 0xFF || head[1] != 0xD8 {
        // 签名都不对：没有可信的段表可走。
        return Ok(ExifRead::NoRecord);
    }
    let mut at = 2usize;
    let mut first_failure: Option<ExifInvalid> = None;
    // 段数预算按"每段至少 2 字节"给，防止被零长度段拖成死循环（与 stream.rs 同一手法）。
    for _ in 0..head.len() / 2 + 1 {
        while at < head.len() && head[at] != 0xFF {
            at += 1;
        }
        while at < head.len() && head[at] == 0xFF {
            at += 1;
        }
        if at >= head.len() {
            break;
        }
        let marker = head[at];
        at += 1;
        // SOS 与 EOI 之后不会再有元数据段；独立标记（RSTn、SOI、EOI、TEM）没有长度字段。
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if at + 2 > head.len() {
            break;
        }
        let size = usize::from(u16::from_be_bytes([head[at], head[at + 1]]));
        if size < 2 {
            break;
        }
        // 段体不含长度字段自身的 2 字节。
        let body = match at.checked_add(2) {
            Some(body) => body,
            None => break,
        };
        let end = match body.checked_add(size - 2) {
            Some(end) if end <= head.len() => end,
            _ => break,
        };
        if marker == 0xE1 && size - 2 > EXIF_IDENTIFIER.len() {
            let payload = &head[body..end];
            if payload.starts_with(EXIF_IDENTIFIER) {
                let block = &payload[EXIF_IDENTIFIER.len()..];
                if block.len() < 8 {
                    // 标识后面空了：先记原因，后面的 APP1 段可能才是真正的那份。
                    if first_failure.is_none() {
                        first_failure = Some(ExifInvalid::App1WithoutTiff);
                    }
                } else {
                    match record_from_bytes(block)? {
                        ExifRead::Present(exif) => return Ok(ExifRead::Present(exif)),
                        ExifRead::Invalid(reason) => {
                            if first_failure.is_none() {
                                first_failure = Some(reason);
                            }
                        }
                        // 结构完好但没有受支持字段：继续找下一段，别急着交 NoRecord。
                        ExifRead::NoRecord => {}
                    }
                }
            }
        }
        at = end;
    }
    Ok(match first_failure {
        Some(reason) => ExifRead::Invalid(reason),
        None => ExifRead::NoRecord,
    })
}

/// PNG：沿块链找 `eXIf`。块头先读，命中就只读那一块，其余块（含 IDAT）用 seek 跳过，
/// 因此超大 PNG 也只读几十到几百字节。本模块刻意不校验块 CRC——校验属于解码路径的职责，
/// 元数据读取只需要块类型与长度可信。
fn png_record(file: &mut File, length: u64) -> Result<ExifRead> {
    // 8 字节签名之后才是第一个块头；块头 = 4 字节长度 + 4 字节类型，块尾 = 4 字节 CRC。
    let mut at = 8u64;
    let mut header = [0u8; 8];
    for _ in 0..PNG_CHUNK_SCAN_MAX {
        let data_at = match at.checked_add(8) {
            Some(next) if next <= length => next,
            _ => break,
        };
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut header)?;
        let size = u64::from(u32::from_be_bytes([
            header[0], header[1], header[2], header[3],
        ]));
        let kind = [header[4], header[5], header[6], header[7]];
        // 块数据与其 CRC 都得落在文件长度之内，否则块链不可信：停止遍历而不是报错。
        let Some(data_end) = data_at.checked_add(size) else {
            break;
        };
        let Some(next) = data_end.checked_add(4) else {
            break;
        };
        if next > length {
            break;
        }
        if kind == *b"IEND" {
            break;
        }
        if kind == *b"eXIf" {
            if size > PNG_EXIF_CHUNK_MAX as u64 {
                return Ok(ExifRead::Invalid(ExifInvalid::MetadataBlockOversize));
            }
            let mut block = vec![0u8; size as usize];
            file.seek(SeekFrom::Start(data_at))?;
            file.read_exact(&mut block)
                .context("读取 PNG eXIf 块失败")?;
            return record_from_bytes(&block);
        }
        at = next;
    }
    Ok(ExifRead::NoRecord)
}

/// 裸 TIFF：整个文件就是一个 TIFF 块，从偏移 0 开始按需前缀增长读取。
fn tiff_record(file: File, length: u64) -> Result<ExifRead> {
    let cap =
        usize::try_from(length.min(TIFF_READ_MAX_BYTES as u64)).unwrap_or(TIFF_READ_MAX_BYTES);
    // 版本号与字节序由 `header` 判；这里只保证 8 字节头读得回来，读不回来就是文件被截断。
    if cap < 8 {
        return Ok(ExifRead::Invalid(ExifInvalid::Truncated));
    }
    let window = FileWindow {
        file,
        buf: Vec::new(),
        cap,
        io_failed: false,
    };
    let mut tiff = Tiff::file(window);
    let outcome = parse_stream(&mut tiff)?;
    // 前缀增长途中撞到真实 IO 错误时按契约上报 Err，而不是"没有记录"。
    if tiff.io_failed() {
        bail!("读取 TIFF 元数据期间文件读取失败");
    }
    Ok(outcome)
}

/// 从一段独立的 TIFF 字节（JPEG APP1 载荷或 PNG `eXIf` 块）解析记录。
fn record_from_bytes(bytes: &[u8]) -> Result<ExifRead> {
    if bytes.len() < 8 {
        return Ok(ExifRead::Invalid(ExifInvalid::App1WithoutTiff));
    }
    parse_stream(&mut Tiff::mem(bytes.to_vec()))
}

/// 公共流程：TIFF 头 → IFD0 → Exif 子 IFD → GPS 子 IFD。
///
/// 只跟这三张目录。**不跟 next-IFD 指针**：JPEG 里那是 IFD1，装的是缩略图（513/514 的偏移与长度，
/// 外加缩略图自己的 Make/Model/Orientation），一旦并进来主记录就会出现"两个机身型号"或"把缩略图
/// 的方向当原图方向"。同样不跟 Interoperability 子 IFD。
fn parse_stream(tiff: &mut Tiff) -> Result<ExifRead> {
    let root_at = match tiff.header() {
        Ok(at) => at,
        Err(reason) => return Ok(ExifRead::Invalid(reason)),
    };
    let mut root = match tiff.read_dir(root_at) {
        Ok(dir) => dir,
        Err(reason) => return Ok(ExifRead::Invalid(reason)),
    };
    let mut exif = Exif::default();
    read_ifd0(tiff, &mut root, &mut exif);
    // 子 IFD 指针坏了按 Invalid 交付（见模块注释的语义分工）：指针是"这张目录存在"的断言。
    let exif_at = match tiff.sub_ifd(&mut root, TAG_EXIF_IFD, ExifInvalid::ExifIfdPointerBroken) {
        Ok(at) => at,
        Err(reason) => return Ok(ExifRead::Invalid(reason)),
    };
    if let Some(at) = exif_at {
        let mut sub = match tiff.read_dir(at) {
            Ok(dir) => dir,
            Err(reason) => return Ok(ExifRead::Invalid(reason)),
        };
        read_exif_ifd(tiff, &mut sub, &mut exif);
    }
    let gps_at = match tiff.sub_ifd(&mut root, TAG_GPS_IFD, ExifInvalid::GpsIfdPointerBroken) {
        Ok(at) => at,
        Err(reason) => return Ok(ExifRead::Invalid(reason)),
    };
    if let Some(at) = gps_at {
        let mut sub = match tiff.read_dir(at) {
            Ok(dir) => dir,
            Err(reason) => return Ok(ExifRead::Invalid(reason)),
        };
        let gps = read_gps(tiff, &mut sub);
        // 空 GPS 目录不值得为记录"续命"：没有字段的 GPS 一律不挂上去。
        if !gps.is_empty() {
            exif.gps = Some(gps);
        }
    }
    if exif.is_empty() {
        return Ok(ExifRead::NoRecord);
    }
    Ok(ExifRead::Present(exif))
}

/// IFD0：机身标识、时间、方向与分辨率。
fn read_ifd0(tiff: &mut Tiff, dir: &mut Dir, out: &mut Exif) {
    out.time = dir.time(tiff, TAG_DATE_TIME);
    out.make = dir.text(tiff, TAG_MAKE);
    out.model = dir.text(tiff, TAG_MODEL);
    out.software = dir.text(tiff, TAG_SOFTWARE);
    out.artist = dir.text(tiff, TAG_ARTIST);
    out.image_description = dir.text(tiff, TAG_IMAGE_DESCRIPTION);
    out.orientation = dir.orientation(tiff, TAG_ORIENTATION);
    out.x_resolution = dir.rational(tiff, TAG_X_RESOLUTION);
    out.y_resolution = dir.rational(tiff, TAG_Y_RESOLUTION);
    out.resolution_unit = dir.number(tiff, TAG_RESOLUTION_UNIT);
    // 40961 ColorSpace 规范位置在 Exif 子 IFD，但确有写手放在 IFD0；两处都读，子 IFD 只在
    // IFD0 没给的时候补，避免后读的默认值覆盖先读到的真值。
    out.color_space = dir.number(tiff, TAG_COLOR_SPACE);
}

/// Exif 子 IFD：曝光三角、焦距、镜头、ISO 与拍摄时间。
fn read_exif_ifd(tiff: &mut Tiff, dir: &mut Dir, out: &mut Exif) {
    out.capture_time = dir.time(tiff, TAG_DATE_TIME_ORIGINAL);
    out.digitized_time = dir.time(tiff, TAG_DATE_TIME_DIGITIZED);
    out.exposure_time_seconds = dir.rational(tiff, TAG_EXPOSURE_TIME);
    out.f_number = dir.rational(tiff, TAG_F_NUMBER);
    out.focal_length_mm = dir.rational(tiff, TAG_FOCAL_LENGTH);
    out.focal_length_in_35mm = dir.number(tiff, TAG_FOCAL_LENGTH_IN_35MM);
    out.exposure_bias_ev = dir.srational(tiff, TAG_EXPOSURE_BIAS);
    out.brightness_ev = dir.srational(tiff, TAG_BRIGHTNESS);
    out.white_balance = dir.number(tiff, TAG_WHITE_BALANCE);
    out.flash = dir.number(tiff, TAG_FLASH);
    out.metering_mode = dir.number(tiff, TAG_METERING_MODE);
    out.exposure_program = dir.number(tiff, TAG_EXPOSURE_PROGRAM);
    out.lens_make = dir.text(tiff, TAG_LENS_MAKE);
    out.lens_model = dir.text(tiff, TAG_LENS_MODEL);
    if out.color_space.is_none() {
        out.color_space = dir.number(tiff, TAG_COLOR_SPACE);
    }
    out.iso = iso_speed(tiff, dir);
}

/// ISO 取值口径。
///
/// 首选 34855 ISOSpeedRatings（EXIF 2.1 起就存在的那条，规范类型 SHORT，部分写手给 LONG，两种都
/// 接受）。缺失时按 34864 SensitivityType 指向的口径回退：CIPA DC-008 里 2 = Standard Output
/// Sensitivity → 取 34865，3 = Recommended Exposure Index → 取 34866，4 = ISO Speed → 取 34867；
/// exiftool 与 exifread 的取值表整体比 CIPA 小 1（把 1 记成 SOS），所以 1 同样落到 34865——两种
/// 编号在此收敛到同一个标签。SensitivityType 缺失或取值超出规范时按 34865 → 34866 → 34867 兜底。
fn iso_speed(tiff: &mut Tiff, dir: &mut Dir) -> Option<u32> {
    if let Some(iso) = dir.number(tiff, TAG_ISO) {
        return Some(iso);
    }
    let order: &[u16] = match dir.number(tiff, TAG_SENSITIVITY_TYPE) {
        Some(1) | Some(2) => &[
            TAG_STANDARD_OUTPUT_SENSITIVITY,
            TAG_RECOMMENDED_EXPOSURE_INDEX,
            TAG_ISO_SPEED,
        ],
        Some(3) => &[
            TAG_RECOMMENDED_EXPOSURE_INDEX,
            TAG_STANDARD_OUTPUT_SENSITIVITY,
            TAG_ISO_SPEED,
        ],
        Some(4) => &[
            TAG_ISO_SPEED,
            TAG_STANDARD_OUTPUT_SENSITIVITY,
            TAG_RECOMMENDED_EXPOSURE_INDEX,
        ],
        _ => &[
            TAG_STANDARD_OUTPUT_SENSITIVITY,
            TAG_RECOMMENDED_EXPOSURE_INDEX,
            TAG_ISO_SPEED,
        ],
    };
    order.iter().find_map(|tag| dir.number(tiff, *tag))
}

/// GPS 子 IFD：标签 1..=6 是必做项，7/17/18/29 属于"解析到就给"。
fn read_gps(tiff: &mut Tiff, dir: &mut Dir) -> Gps {
    // 度/分/秒来自同一个有理数数组：任一段读不到就整组缺失，这里用 map 拆而不是逐段回填。
    let latitude = dir.rational3(tiff, TAG_GPS_LATITUDE);
    let longitude = dir.rational3(tiff, TAG_GPS_LONGITUDE);
    Gps {
        lat_deg: latitude.map(|value| value[0]),
        lat_min: latitude.map(|value| value[1]),
        lat_sec: latitude.map(|value| value[2]),
        lat_ref: dir.char_ref(tiff, TAG_GPS_LATITUDE_REF),
        lon_deg: longitude.map(|value| value[0]),
        lon_min: longitude.map(|value| value[1]),
        lon_sec: longitude.map(|value| value[2]),
        lon_ref: dir.char_ref(tiff, TAG_GPS_LONGITUDE_REF),
        altitude_m: dir.rational(tiff, TAG_GPS_ALTITUDE),
        alt_ref: dir.altitude_ref(tiff, TAG_GPS_ALTITUDE_REF),
        direction_deg: dir.rational(tiff, TAG_GPS_IMAGE_DIRECTION),
        timestamp: dir.rational3(tiff, TAG_GPS_TIME_STAMP),
        date: dir.text(tiff, TAG_GPS_DATE_STAMP),
        map_datum: dir.text(tiff, TAG_GPS_MAP_DATUM),
    }
}

/// 裸 TIFF 的按需前缀窗口：只在要读到更大偏移时才向文件多要字节，总量封顶 `cap`。
struct FileWindow {
    file: File,
    buf: Vec<u8>,
    cap: usize,
    /// 增长途中撞到真实 IO 错误（区别于"超出预算"）；调用方据此上报 Err。
    io_failed: bool,
}

impl FileWindow {
    /// 把缓冲区扩到至少覆盖 `end` 字节；够不到（超出预算或超出文件）返回 false。
    fn cover(&mut self, end: usize) -> bool {
        if end <= self.buf.len() {
            return true;
        }
        if end > self.cap {
            return false;
        }
        // 一次多要一步的粒度，但绝不超过 cap。
        let target = self
            .buf
            .len()
            .saturating_add(TIFF_WINDOW_STEP_BYTES)
            .max(end)
            .min(self.cap);
        let mut chunk = vec![0u8; target - self.buf.len()];
        // 游标显式定位到"已读长度"，这样窗口增长与调用方对同一 File 的 seek 不耦合。
        if self
            .file
            .seek(SeekFrom::Start(self.buf.len() as u64))
            .is_err()
            || self.file.read_exact(&mut chunk).is_err()
        {
            self.io_failed = true;
            // 之后任何扩读都直接判"够不到"，不再重复撞同一个错误。
            self.cap = self.buf.len();
            return false;
        }
        self.buf.extend_from_slice(&chunk);
        end <= self.buf.len()
    }
}

/// TIFF 块的字节来源：已在内存里的一段（JPEG APP1 / PNG `eXIf`），或裸 TIFF 文件的窗口。
enum Source {
    Mem(Vec<u8>),
    File(FileWindow),
}

/// TIFF 读取器：持有字节来源与字节序；所有取值方法都在内部做完边界校验，越界只返回 None。
struct Tiff {
    source: Source,
    little: bool,
}

/// 一张目录（IFD）的条目表。条目里的值是原始字节副本，因此不再依赖字节来源。
struct Dir {
    entries: Vec<Entry>,
    /// 与 `entries` 等长的值缓存：偏移式取值要回到来源再读一次，缓存下来避免重复读与重复扩窗。
    /// 缓存对同一条目只按一种形态取一次值——本模块里每个标签到字段的映射是固定的，
    /// 重复读同一个标签（例如 ColorSpace 兜底）用的也是同样的长度。
    values: Vec<Option<Vec<u8>>>,
}

/// 一条 IFD 条目。`value` 是那 4 个原始字节：总量 ≤ 4 时是内联值，否则是外部数据的偏移。
#[derive(Clone, Copy)]
struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    value: [u8; 4],
}

/// 一个 TIFF 字段类型的字节宽度；类型代码不在 TIFF 6.0 的 1..=12 之内返回 None。
fn type_bytes(kind: u16) -> Option<usize> {
    match kind {
        TYPE_BYTE | TYPE_ASCII | 6 | TYPE_UNDEFINED => Some(1),
        8 | TYPE_SHORT => Some(2),
        9 | TYPE_LONG | 11 => Some(4),
        12 | TYPE_RATIONAL | TYPE_SRATIONAL => Some(8),
        _ => None,
    }
}

/// 宽松校验字符串是否形如 `YYYY:MM:DD HH:MM:SS`：长度 19、分隔符在位、其余都是 ASCII 数字。
/// 不校验月份/秒的取值范围——那是写手的数据质量问题，界面按原样显示比替它编一个值更诚实。
fn looks_like_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 19 {
        return false;
    }
    for (at, expected) in [(4, b':'), (7, b':'), (10, b' '), (13, b':'), (16, b':')] {
        if bytes[at] != expected {
            return false;
        }
    }
    bytes
        .iter()
        .enumerate()
        .all(|(at, byte)| matches!(at, 4 | 7 | 10 | 13 | 16) || byte.is_ascii_digit())
}

/// 解码文本字段：裁掉尾部 NUL 与 CRLF，去首尾空白，非法字节按 lossy UTF-8。
fn decode_text(bytes: &[u8]) -> Option<String> {
    let trimmed = trim_trailing_nul(bytes);
    if trimmed.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(trimmed);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// 只裁尾部 NUL 与 CR/LF（EXIF 字符串按规范以 NUL 结尾）。
fn trim_trailing_nul(mut bytes: &[u8]) -> &[u8] {
    while let Some((last, rest)) = bytes.split_last() {
        if matches!(last, 0x00 | b'\r' | b'\n') {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// 按字节序解一对 (分子, 分母) 并相除；`signed` 对应 SRATIONAL。分母为 0 → None（不做除零）。
fn ratio_from_bytes(little: bool, bytes: &[u8], signed: bool) -> Option<f64> {
    let num: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
    let den: [u8; 4] = bytes.get(4..8)?.try_into().ok()?;
    let (num, den) = if signed {
        let num = if little {
            i32::from_le_bytes(num)
        } else {
            i32::from_be_bytes(num)
        };
        let den = if little {
            i32::from_le_bytes(den)
        } else {
            i32::from_be_bytes(den)
        };
        (f64::from(num), f64::from(den))
    } else {
        let num = if little {
            u32::from_le_bytes(num)
        } else {
            u32::from_be_bytes(num)
        };
        let den = if little {
            u32::from_le_bytes(den)
        } else {
            u32::from_be_bytes(den)
        };
        (f64::from(num), f64::from(den))
    };
    (den != 0.0).then_some(num / den)
}

impl Tiff {
    fn mem(bytes: Vec<u8>) -> Self {
        Self {
            source: Source::Mem(bytes),
            little: true,
        }
    }

    fn file(window: FileWindow) -> Self {
        Self {
            source: Source::File(window),
            little: true,
        }
    }

    fn io_failed(&self) -> bool {
        matches!(
            self.source,
            Source::File(FileWindow {
                io_failed: true,
                ..
            })
        )
    }

    /// 确保 `end` 之前的字节可读；false 表示超出来源范围（不是错误）。
    fn cover(&mut self, end: usize) -> bool {
        match &mut self.source {
            Source::Mem(bytes) => end <= bytes.len(),
            Source::File(window) => window.cover(end),
        }
    }

    /// 原始字节副本：先做加法溢出检查，再做范围检查，任何输入都不越界。
    fn raw(&mut self, at: usize, len: usize) -> Option<Vec<u8>> {
        let end = at.checked_add(len)?;
        if !self.cover(end) {
            return None;
        }
        let slice = match &self.source {
            Source::Mem(bytes) => bytes.get(at..end)?,
            Source::File(window) => window.buf.get(at..end)?,
        };
        Some(slice.to_vec())
    }

    fn u16_at(&mut self, at: usize) -> Option<u16> {
        let bytes: [u8; 2] = self.raw(at, 2)?.try_into().ok()?;
        Some(if self.little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    }

    fn u32_at(&mut self, at: usize) -> Option<u32> {
        let bytes: [u8; 4] = self.raw(at, 4)?.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    /// 把条目里那 4 个原始字节按字节序解释成 u32（外部数据的偏移）。
    fn word32(&self, bytes: [u8; 4]) -> u32 {
        if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    }

    fn word16_of(&self, bytes: [u8; 4]) -> Option<u16> {
        let pair: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
        Some(if self.little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    }

    /// 把 `want` 字节按本文件的字节序解释成一个无符号整数（只接受 SHORT 的 2 字节与 LONG 的 4 字节）。
    fn uint(&self, bytes: &[u8]) -> Option<u32> {
        if bytes.len() == 2 {
            let pair: [u8; 2] = bytes.try_into().ok()?;
            return Some(u32::from(if self.little {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }));
        }
        let four: [u8; 4] = bytes.try_into().ok()?;
        Some(self.word32(four))
    }

    /// 读 TIFF 头，返回 IFD0 偏移。失败以 `Invalid` 原因交付——"有块但块不可信"是本模块的正常
    /// 返回值，不是 Rust 错误（IO 错误才走 `Err`）。
    fn header(&mut self) -> Result<usize, ExifInvalid> {
        if !self.cover(8) {
            return Err(ExifInvalid::Truncated);
        }
        let magic = self.raw(0, 2).unwrap_or_default();
        self.little = match magic.as_slice() {
            b"II" => true,
            b"MM" => false,
            _ => return Err(ExifInvalid::BadTiffHeader),
        };
        let version = self.u16_at(2).ok_or(ExifInvalid::Truncated)?;
        if version == TIFF_VERSION_BIG {
            return Err(ExifInvalid::BigTiffUnsupported);
        }
        if version != TIFF_VERSION_CLASSIC {
            return Err(ExifInvalid::BadTiffHeader);
        }
        let root = self.u32_at(4).ok_or(ExifInvalid::Truncated)?;
        usize::try_from(root).map_err(|_| ExifInvalid::IfdOffsetOutOfScope)
    }

    /// 读一张目录的条目表：条目数、条目表长度与下一 IFD 指针全部先校验再取。
    fn read_dir(&mut self, start: usize) -> Result<Dir, ExifInvalid> {
        let table_at = start
            .checked_add(2)
            .ok_or(ExifInvalid::IfdOffsetOutOfScope)?;
        if !self.cover(table_at) {
            return Err(ExifInvalid::IfdOffsetOutOfScope);
        }
        let count = usize::from(self.u16_at(start).ok_or(ExifInvalid::Truncated)?);
        if count > MAX_IFD_ENTRIES {
            return Err(ExifInvalid::EntryCountExceeded);
        }
        let table_len = count
            .checked_mul(12)
            .ok_or(ExifInvalid::EntryCountExceeded)?;
        let end = table_at
            .checked_add(table_len)
            .ok_or(ExifInvalid::Truncated)?;
        // TIFF 6.0 要求"条目表 + 下一 IFD 指针"整体落在块内；指针这 4 字节读不到就是表被截断。
        if !self.cover(end.checked_add(4).ok_or(ExifInvalid::Truncated)?) {
            return Err(ExifInvalid::Truncated);
        }
        let mut entries = Vec::with_capacity(count);
        for step in 0..count {
            let at = table_at + step * 12;
            let tag = self.u16_at(at).ok_or(ExifInvalid::Truncated)?;
            let kind = self.u16_at(at + 2).ok_or(ExifInvalid::Truncated)?;
            let count = self.u32_at(at + 4).ok_or(ExifInvalid::Truncated)?;
            let value: [u8; 4] = self
                .raw(at + 8, 4)
                .ok_or(ExifInvalid::Truncated)?
                .try_into()
                .unwrap_or([0; 4]);
            // 只对"这个标签我要读"的条目校验类型代码：出现 TIFF 6.0 之外的值说明这张表不是 TIFF，
            // 整条记录不可信。不关心的标签（MakerNote、厂商扩展）不牵连判决，免得一份好端端的
            // 机身信息被私有块里的垃圾一起判死。
            if NEEDED_TAGS.contains(&tag) && type_bytes(kind).is_none() {
                return Err(ExifInvalid::UnsupportedType);
            }
            entries.push(Entry {
                tag,
                kind,
                count,
                value,
            });
        }
        let values = vec![None; entries.len()];
        Ok(Dir { entries, values })
    }

    /// 取一条目录指针（Exif 子 IFD / GPS 子 IFD）指向的位置。
    ///
    /// 指针标签是文件对"某张目录存在于某处"的断言，断言为假属于目录树坏掉 → `Invalid`；
    /// 而**没有**该指针（大多数无 GPS 的图）是正常情况 → `Ok(None)`。
    fn sub_ifd(
        &mut self,
        dir: &mut Dir,
        tag: u16,
        broken: ExifInvalid,
    ) -> Result<Option<usize>, ExifInvalid> {
        let Some(idx) = dir.index(tag) else {
            return Ok(None);
        };
        let entry = dir.entries[idx];
        // 指针的规范类型是 LONG；SHORT 在少数写手里也见过，两者都能表达偏移，一起接受。
        if !matches!(entry.kind, TYPE_LONG | TYPE_SHORT) || entry.count != 1 {
            return Err(broken);
        }
        let offset = if entry.kind == TYPE_SHORT {
            u32::from(self.word16_of(entry.value).ok_or(broken)?)
        } else {
            self.word32(entry.value)
        };
        let offset = usize::try_from(offset).map_err(|_| broken)?;
        // 偏移 0 落在 TIFF 头上而不可能是目录；越界同样判坏。
        if offset == 0 || !self.cover(offset.checked_add(2).ok_or(broken)?) {
            return Err(broken);
        }
        Ok(Some(offset))
    }

    /// 取一个条目值的前 `want` 字节（`want = None` 表示要全部）。
    /// 声明长度超过 `MAX_FIELD_BYTES`、数量与期望不符、外部偏移越界一律 None——只丢这个字段。
    fn entry_bytes(
        &mut self,
        kind: u16,
        count: u32,
        value: [u8; 4],
        want: Option<usize>,
    ) -> Option<Vec<u8>> {
        let unit = type_bytes(kind)?;
        let items = usize::try_from(count).ok()?;
        let total = unit.checked_mul(items)?;
        if total > MAX_FIELD_BYTES {
            return None;
        }
        let take = match want {
            Some(want) if want <= total => want,
            Some(_) => return None,
            None => total,
        };
        // 规范：总量 ≤ 4 字节时值就写在那 4 个字节里，否则那 4 个字节是外部数据的偏移。
        if total <= 4 {
            return Some(value.get(..take)?.to_vec());
        }
        let offset = usize::try_from(self.word32(value)).ok()?;
        self.raw(offset, take)
    }
}

impl Dir {
    /// 第一次出现该标签的条目下标。EXIF 规范要求标签不重复；重复时按"首个为准"，与主流读取器
    /// 一致，也让同一标签不会被计成两个值。
    fn index(&self, tag: u16) -> Option<usize> {
        self.entries.iter().position(|entry| entry.tag == tag)
    }

    /// 取条目值字节并缓存。缓存按条目下标存放，同一条目在本模块里只按一种形态读。
    fn payload_at(&mut self, tiff: &mut Tiff, idx: usize, want: Option<usize>) -> Option<&Vec<u8>> {
        if self.values[idx].is_none() {
            let entry = self.entries[idx];
            self.values[idx] = tiff.entry_bytes(entry.kind, entry.count, entry.value, want);
        }
        self.values[idx].as_ref()
    }

    /// 文本字段。接受 ASCII(2)，同时接受 BYTE(1)/UNDEFINED(7)：部分手机把镜头名写成裸字节，
    /// 值语义完全相同，按 lossy UTF-8 解码即可，不必为此丢掉字段。类型不符 → 该字段缺失。
    fn text(&mut self, tiff: &mut Tiff, tag: u16) -> Option<String> {
        let idx = self.index(tag)?;
        if !matches!(
            self.entries[idx].kind,
            TYPE_ASCII | TYPE_BYTE | TYPE_UNDEFINED
        ) {
            return None;
        }
        let bytes = self.payload_at(tiff, idx, None)?;
        decode_text(bytes)
    }

    /// 时间字段：先按文本解，再校验形状；不成形的当缺失，而不是让整条记录失效。
    fn time(&mut self, tiff: &mut Tiff, tag: u16) -> Option<String> {
        let text = self.text(tiff, tag)?;
        looks_like_timestamp(&text).then_some(text)
    }

    /// 整数字段：SHORT 或 LONG，取第一个值。类型与期望不符（例如把 RATIONAL 放在该给 SHORT 的
    /// 位置上）→ 该字段缺失。**选"丢字段"而不是"判死整块"**：单个标签写错类型是写手 bug，
    /// 不影响同一目录里其它标签的可读性；只有目录表结构本身不可信时才走 `Invalid`。
    fn number(&mut self, tiff: &mut Tiff, tag: u16) -> Option<u32> {
        let idx = self.index(tag)?;
        let want = match self.entries[idx].kind {
            TYPE_SHORT => 2,
            TYPE_LONG => 4,
            _ => return None,
        };
        let bytes = self.payload_at(tiff, idx, Some(want))?.clone();
        tiff.uint(&bytes)
    }

    /// 方向：只接受 1..=8，0 与 9 以上（含厂商自造值）当缺失，免得界面把"未定义"渲染成某个旋转。
    fn orientation(&mut self, tiff: &mut Tiff, tag: u16) -> Option<u8> {
        u8::try_from(self.number(tiff, tag)?)
            .ok()
            .filter(|value| (1..=8).contains(value))
    }

    /// 无符号有理数（RATIONAL，取第一段）。
    fn rational(&mut self, tiff: &mut Tiff, tag: u16) -> Option<f64> {
        let idx = self.index(tag)?;
        if self.entries[idx].kind != TYPE_RATIONAL {
            return None;
        }
        let bytes = self.payload_at(tiff, idx, Some(8))?.clone();
        ratio_from_bytes(tiff.little, &bytes, false)
    }

    /// 有符号有理数（SRATIONAL）。0/1 得到 0.0 并保留——曝光补偿 0 EV 是有效读数，
    /// 不能被"0 当空值"的常见偷懒吃掉。
    fn srational(&mut self, tiff: &mut Tiff, tag: u16) -> Option<f64> {
        let idx = self.index(tag)?;
        if self.entries[idx].kind != TYPE_SRATIONAL {
            return None;
        }
        let bytes = self.payload_at(tiff, idx, Some(8))?.clone();
        ratio_from_bytes(tiff.little, &bytes, true)
    }

    /// 三个有理数（GPS 度/分/秒、GPS 时间戳）。任一段分母为 0 则整组缺失：只给一半的坐标
    /// 比不给更容易被界面拼成错误位置。
    fn rational3(&mut self, tiff: &mut Tiff, tag: u16) -> Option<[f64; 3]> {
        let idx = self.index(tag)?;
        if self.entries[idx].kind != TYPE_RATIONAL {
            return None;
        }
        let bytes = self.payload_at(tiff, idx, Some(24))?.clone();
        let mut out = [0.0; 3];
        for (slot, chunk) in out.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *slot = ratio_from_bytes(tiff.little, chunk, false)?;
        }
        Some(out)
    }

    /// 单字符引用字段（GPSLatitudeRef / GPSLongitudeRef）：取第一个非空白字符。
    fn char_ref(&mut self, tiff: &mut Tiff, tag: u16) -> Option<char> {
        self.text(tiff, tag)?.chars().next()
    }

    /// GPS 海拔参照：规范是 BYTE 0/1，也有写手给 ASCII `"0"`/`"1"`，两种都归一成数字字符。
    /// 其它取值（>1）不在规范内，当缺失。
    fn altitude_ref(&mut self, tiff: &mut Tiff, tag: u16) -> Option<char> {
        let idx = self.index(tag)?;
        let entry = self.entries[idx];
        if entry.count != 1 {
            return None;
        }
        let raw = match entry.kind {
            TYPE_BYTE | TYPE_UNDEFINED => self
                .payload_at(tiff, idx, Some(1))?
                .first()
                .copied()
                .filter(|value| *value <= 1),
            TYPE_ASCII => self
                .payload_at(tiff, idx, Some(1))?
                .first()
                .copied()
                .filter(|value| matches!(value, b'0' | b'1'))
                .map(|value| value - b'0'),
            _ => None,
        }?;
        char::from_u32(u32::from(b'0' + raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一条目录条目：`Value` 决定它的值以什么形态落在 12 字节里。
    #[derive(Clone)]
    enum Value {
        /// 直接写进 value 字段的 4 字节（内联值）。
        Inline([u8; 4]),
        /// 外部数据块，value 字段由 `Doc` 分配偏移。
        Blob(Vec<u8>),
        /// value 字段写死一个偏移，用来造"越界/伪造指针"。
        Offset(u32),
        /// value 字段写另一个目录的偏移（子 IFD 指针）。
        SubDir(usize),
    }

    #[derive(Clone)]
    struct Ent {
        tag: u16,
        kind: u16,
        count: u32,
        value: Value,
    }

    fn ent(tag: u16, kind: u16, count: u32, value: Value) -> Ent {
        Ent {
            tag,
            kind,
            count,
            value,
        }
    }

    fn inline(tag: u16, kind: u16, count: u32, value: [u8; 4]) -> Ent {
        ent(tag, kind, count, Value::Inline(value))
    }

    /// 一份程序化生成的 TIFF 块：`dirs[0]` 是 IFD0，其余目录由条目里的 `SubDir` 指过去。
    #[derive(Clone)]
    struct Doc {
        le: bool,
        version: u16,
        /// `Some` 时改写头部的 IFD0 偏移，用来造"目录越界"。
        root: Option<u32>,
        dirs: Vec<Vec<Ent>>,
    }

    impl Doc {
        fn new(le: bool) -> Self {
            Self {
                le,
                version: TIFF_VERSION_CLASSIC,
                root: None,
                dirs: vec![Vec::new()],
            }
        }

        fn push(&mut self, idx: usize, entry: Ent) {
            while self.dirs.len() <= idx {
                self.dirs.push(Vec::new());
            }
            self.dirs[idx].push(entry);
        }

        fn word16(&self, value: u16) -> [u8; 2] {
            if self.le {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            }
        }

        fn word32(&self, value: u32) -> [u8; 4] {
            if self.le {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            }
        }

        /// 条目的值是否需要外部数据块（声明总量 > 4 字节才需要）。
        fn needs_blob(&self, entry: &Ent) -> bool {
            match &entry.value {
                Value::Blob(data) => data.len() > 4,
                _ => false,
            }
        }

        /// IFD0 里"下一 IFD 指针"那 4 字节的位置，供缩略图目录测试改写。
        fn root_next_at(&self) -> usize {
            8 + 2 + 12 * self.dirs[0].len()
        }

        /// 布局：8 字节头 → 各目录（按 dirs 顺序）→ 各外部数据块（按目录、条目顺序，2 字节对齐）。
        fn bytes(&self) -> Vec<u8> {
            let mut offsets = vec![0usize; self.dirs.len()];
            let mut at = 8usize;
            for (idx, dir) in self.dirs.iter().enumerate() {
                offsets[idx] = at;
                at += 2 + 12 * dir.len() + 4;
            }
            // 先给每个外部块定偏移，算出总尺寸，再定点写入。
            let mut cursors = Vec::new();
            let mut blob_at = at;
            for dir in &self.dirs {
                let mut per_entry = Vec::new();
                for entry in dir {
                    if self.needs_blob(entry) {
                        per_entry.push(Some(blob_at));
                        if let Value::Blob(data) = &entry.value {
                            blob_at += data.len();
                        }
                        // 与真实写手一致，把外部数据按 2 字节对齐。
                        blob_at += blob_at & 1;
                    } else {
                        per_entry.push(None);
                    }
                }
                cursors.push(per_entry);
            }
            let mut out = vec![0u8; blob_at];
            out[0..2].copy_from_slice(if self.le { b"II" } else { b"MM" });
            out[2..4].copy_from_slice(&self.word16(self.version));
            let root = self
                .root
                .unwrap_or(u32::try_from(offsets[0]).unwrap_or(u32::MAX));
            out[4..8].copy_from_slice(&self.word32(root));
            for (dir_idx, dir) in self.dirs.iter().enumerate() {
                let start = offsets[dir_idx];
                write_at(
                    &mut out,
                    start,
                    &self.word16(u16::try_from(dir.len()).unwrap_or(u16::MAX)),
                );
                for (entry_idx, entry) in dir.iter().enumerate() {
                    let at = start + 2 + entry_idx * 12;
                    write_at(&mut out, at, &self.word16(entry.tag));
                    write_at(&mut out, at + 2, &self.word16(entry.kind));
                    write_at(&mut out, at + 4, &self.word32(entry.count));
                    match &entry.value {
                        Value::Inline(bytes) => write_at(&mut out, at + 8, bytes),
                        Value::Blob(data) => match cursors[dir_idx][entry_idx] {
                            Some(offset) => {
                                write_at(
                                    &mut out,
                                    at + 8,
                                    &self.word32(u32::try_from(offset).unwrap_or(u32::MAX)),
                                );
                                write_at(&mut out, offset, data);
                            }
                            // 内联：右侧补零。
                            None => {
                                let mut padded = [0u8; 4];
                                padded[..data.len().min(4)]
                                    .copy_from_slice(&data[..data.len().min(4)]);
                                write_at(&mut out, at + 8, &padded);
                            }
                        },
                        Value::Offset(offset) => write_at(&mut out, at + 8, &self.word32(*offset)),
                        Value::SubDir(target) => write_at(
                            &mut out,
                            at + 8,
                            &self.word32(u32::try_from(offsets[*target]).unwrap_or(u32::MAX)),
                        ),
                    }
                }
                write_at(&mut out, start + 2 + dir.len() * 12, &self.word32(0));
            }
            out
        }
    }

    /// 只在目标区间仍在缓冲区里时写入——夹具刻意造出的越界写法不该让测试自身 panic。
    fn write_at(out: &mut [u8], at: usize, bytes: &[u8]) {
        if let Some(slot) = out.get_mut(at..at.saturating_add(bytes.len())) {
            slot.copy_from_slice(bytes);
        }
    }

    /// ASCII 文本条目：尾部 NUL 计入长度，规范就是这么写的。
    fn ascii(tag: u16, text: &str) -> Ent {
        let mut data = text.as_bytes().to_vec();
        data.push(0);
        ent(tag, TYPE_ASCII, data.len() as u32, Value::Blob(data))
    }

    fn short(tag: u16, value: u16, le: bool) -> Ent {
        let bytes = if le {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        inline(tag, TYPE_SHORT, 1, [bytes[0], bytes[1], 0, 0])
    }

    fn long(tag: u16, value: u32, le: bool) -> Ent {
        let bytes = if le {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        inline(tag, TYPE_LONG, 1, bytes)
    }

    fn byte_entry(tag: u16, value: u8) -> Ent {
        inline(tag, TYPE_BYTE, 1, [value, 0, 0, 0])
    }

    fn rational(tag: u16, num: u32, den: u32, le: bool) -> Ent {
        ent(tag, TYPE_RATIONAL, 1, Value::Blob(pair(num, den, le)))
    }

    fn srational(tag: u16, num: i32, den: i32, le: bool) -> Ent {
        ent(
            tag,
            TYPE_SRATIONAL,
            1,
            Value::Blob(pair_signed(num, den, le)),
        )
    }

    fn rationals3(tag: u16, values: [(u32, u32); 3], le: bool) -> Ent {
        let mut data = Vec::new();
        for (num, den) in values {
            data.extend_from_slice(&pair(num, den, le));
        }
        ent(tag, TYPE_RATIONAL, 3, Value::Blob(data))
    }

    fn pair(num: u32, den: u32, le: bool) -> Vec<u8> {
        let (a, b) = if le {
            (num.to_le_bytes(), den.to_le_bytes())
        } else {
            (num.to_be_bytes(), den.to_be_bytes())
        };
        [&a[..], &b[..]].concat()
    }

    fn pair_signed(num: i32, den: i32, le: bool) -> Vec<u8> {
        let (a, b) = if le {
            (num.to_le_bytes(), den.to_le_bytes())
        } else {
            (num.to_be_bytes(), den.to_be_bytes())
        };
        [&a[..], &b[..]].concat()
    }

    /// 把若干 TIFF 块各包成一段 APP1：SOI + (APP1 + 段长 + 块)* + SOS + EOI。
    fn jpeg(blocks: &[&[u8]]) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        for block in blocks {
            out.push(0xFF);
            out.push(0xE1);
            out.extend_from_slice(
                &u16::try_from(block.len() + 2)
                    .expect("夹具段长")
                    .to_be_bytes(),
            );
            out.extend_from_slice(block);
        }
        out.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xFF, 0xD9,
        ]);
        out
    }

    /// 给 TIFF 块加上 `Exif\0\0` 标识。
    fn app1(tiff: &[u8]) -> Vec<u8> {
        [EXIF_IDENTIFIER, tiff].concat()
    }

    /// 最小可判定为 JPEG 的夹具：SOI + APP0(JFIF) + SOS + EOI，段表里没有任何 EXIF。
    fn jpeg_without_exif() -> Vec<u8> {
        let body = b"JFIF\0\x01\x02";
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE0];
        out.extend_from_slice(&u16::try_from(body.len() + 2).expect("段长").to_be_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xFF, 0xD9,
        ]);
        out
    }

    /// 由块列表拼一个 PNG（CRC 字段填 0：本模块不校验 CRC，见 `png_record` 注释）。
    fn png_with(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for &(kind, data) in chunks {
            out.extend_from_slice(&u32::try_from(data.len()).expect("块长").to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&0u32.to_be_bytes());
        }
        out
    }

    fn png(tiff: &[u8]) -> Vec<u8> {
        png_with(&[
            (b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 2, 8, 2, 0, 0, 0]),
            (b"eXIf", tiff),
            (b"IEND", &[]),
        ])
    }

    /// 测试目录：尊重仓库的 `PIXSTRIDE_TEST_ROOT`，用完即删。
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Result<Self> {
            // 独占命名统一走 `scratch_root`（理由见 `image::formats_tests::Scratch`）。
            Ok(Self(crate::large::stream::tests::scratch_root(&format!(
                "pixstride-exif-{name}"
            ))))
        }

        fn read(&self, name: &str, bytes: &[u8]) -> Result<ExifRead> {
            // 同一次调用里复用文件名：每次 write 都整体覆盖，读到的是刚写进去的那份。
            let path = self.0.join(name);
            std::fs::write(&path, bytes)?;
            read_exif(&path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 一份"全字段"文档：IFD0 + Exif 子 IFD + GPS 子 IFD。
    fn full_doc(le: bool) -> Doc {
        let mut doc = Doc::new(le);
        doc.push(0, ascii(TAG_DATE_TIME, "2006:01:02 14:32:00"));
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        doc.push(0, ascii(TAG_MODEL, "EOS R5"));
        doc.push(0, ascii(TAG_SOFTWARE, "Darktable 4.6"));
        doc.push(0, ascii(TAG_ARTIST, "Patch"));
        doc.push(0, ascii(TAG_IMAGE_DESCRIPTION, "测试样张"));
        doc.push(0, short(TAG_ORIENTATION, 6, le));
        doc.push(0, rational(TAG_X_RESOLUTION, 72, 1, le));
        doc.push(0, rational(TAG_Y_RESOLUTION, 300, 1, le));
        doc.push(0, short(TAG_RESOLUTION_UNIT, 2, le));
        doc.push(0, ent(TAG_EXIF_IFD, TYPE_LONG, 1, Value::SubDir(1)));
        doc.push(0, ent(TAG_GPS_IFD, TYPE_LONG, 1, Value::SubDir(2)));
        doc.push(1, ascii(TAG_DATE_TIME_ORIGINAL, "2006:01:02 14:32:00"));
        doc.push(1, ascii(TAG_DATE_TIME_DIGITIZED, "2006:01:03 09:00:00"));
        doc.push(1, rational(TAG_EXPOSURE_TIME, 1, 125, le));
        doc.push(1, rational(TAG_F_NUMBER, 28, 10, le));
        doc.push(1, rational(TAG_FOCAL_LENGTH, 85, 1, le));
        doc.push(1, short(TAG_FOCAL_LENGTH_IN_35MM, 135, le));
        doc.push(1, srational(TAG_EXPOSURE_BIAS, 0, 1, le));
        doc.push(1, srational(TAG_BRIGHTNESS, 178, 10, le));
        doc.push(1, short(TAG_ISO, 400, le));
        doc.push(1, short(TAG_WHITE_BALANCE, 1, le));
        doc.push(1, short(TAG_FLASH, 16, le));
        doc.push(1, short(TAG_METERING_MODE, 5, le));
        doc.push(1, short(TAG_EXPOSURE_PROGRAM, 1, le));
        doc.push(1, short(TAG_COLOR_SPACE, 1, le));
        doc.push(1, ascii(TAG_LENS_MAKE, "Canon Inc."));
        doc.push(1, ascii(TAG_LENS_MODEL, "RF85mm F1.2 L DS"));
        doc.push(2, ascii(TAG_GPS_LATITUDE_REF, "N"));
        doc.push(
            2,
            rationals3(TAG_GPS_LATITUDE, [(31, 1), (59, 1), (3000, 100)], le),
        );
        doc.push(2, ascii(TAG_GPS_LONGITUDE_REF, "E"));
        doc.push(
            2,
            rationals3(TAG_GPS_LONGITUDE, [(121, 1), (30, 1), (0, 1)], le),
        );
        doc.push(2, byte_entry(TAG_GPS_ALTITUDE_REF, 1));
        doc.push(2, rational(TAG_GPS_ALTITUDE, 100, 2, le));
        doc.push(
            2,
            rationals3(TAG_GPS_TIME_STAMP, [(14, 1), (32, 1), (0, 1)], le),
        );
        doc.push(2, rational(TAG_GPS_IMAGE_DIRECTION, 123, 4, le));
        doc.push(2, ascii(TAG_GPS_MAP_DATUM, "WGS-84"));
        doc.push(2, ascii(TAG_GPS_DATE_STAMP, "2006:01:02"));
        doc
    }

    #[test]
    fn reads_every_supported_field_from_a_full_sample() -> Result<()> {
        let probe = TempDir::new("full")?;
        let ExifRead::Present(exif) =
            probe.read("full.jpg", &jpeg(&[&app1(&full_doc(true).bytes())]))?
        else {
            panic!("全字段样本应解析成功");
        };
        // IFD0
        assert_eq!(exif.time.as_deref(), Some("2006:01:02 14:32:00"));
        assert_eq!(exif.make.as_deref(), Some("Canon"));
        assert_eq!(exif.model.as_deref(), Some("EOS R5"));
        assert_eq!(exif.software.as_deref(), Some("Darktable 4.6"));
        assert_eq!(exif.artist.as_deref(), Some("Patch"));
        assert_eq!(exif.image_description.as_deref(), Some("测试样张"));
        assert_eq!(exif.orientation, Some(6));
        assert_eq!(exif.x_resolution, Some(72.0));
        assert_eq!(exif.y_resolution, Some(300.0));
        assert_eq!(exif.resolution_unit, Some(2));
        // Exif 子 IFD
        assert_eq!(exif.capture_time.as_deref(), Some("2006:01:02 14:32:00"));
        assert_eq!(exif.digitized_time.as_deref(), Some("2006:01:03 09:00:00"));
        assert_eq!(exif.exposure_time_seconds, Some(1.0 / 125.0));
        assert_eq!(exif.f_number, Some(28.0 / 10.0));
        assert_eq!(exif.focal_length_mm, Some(85.0));
        assert_eq!(exif.focal_length_in_35mm, Some(135));
        // 0 EV 必须是 Some(0.0)，不能和"没有值"混为一谈。
        assert_eq!(exif.exposure_bias_ev, Some(0.0));
        assert_eq!(exif.brightness_ev, Some(178.0 / 10.0));
        assert_eq!(exif.iso, Some(400));
        assert_eq!(exif.white_balance, Some(1));
        assert_eq!(exif.flash, Some(16));
        assert_eq!(exif.metering_mode, Some(5));
        assert_eq!(exif.exposure_program, Some(1));
        assert_eq!(exif.color_space, Some(1));
        assert_eq!(exif.lens_make.as_deref(), Some("Canon Inc."));
        assert_eq!(exif.lens_model.as_deref(), Some("RF85mm F1.2 L DS"));
        // GPS 子 IFD
        let gps = exif.gps.expect("GPS 子 IFD 应解析出来");
        assert_eq!(gps.lat_ref, Some('N'));
        assert_eq!(gps.lon_ref, Some('E'));
        assert_eq!(
            (gps.lat_deg, gps.lat_min, gps.lat_sec),
            (Some(31.0), Some(59.0), Some(30.0))
        );
        assert_eq!(
            (gps.lon_deg, gps.lon_min, gps.lon_sec),
            (Some(121.0), Some(30.0), Some(0.0))
        );
        assert_eq!(gps.alt_ref, Some('1'));
        assert_eq!(gps.altitude_m, Some(50.0));
        assert_eq!(gps.direction_deg, Some(123.0 / 4.0));
        assert_eq!(gps.timestamp, Some([14.0, 32.0, 0.0]));
        assert_eq!(gps.date.as_deref(), Some("2006:01:02"));
        assert_eq!(gps.map_datum.as_deref(), Some("WGS-84"));
        Ok(())
    }

    #[test]
    fn reads_a_minimal_record_with_only_make_and_model() -> Result<()> {
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "NIKON CORPORATION"));
        doc.push(0, ascii(TAG_MODEL, "NIKON Z 6"));
        let probe = TempDir::new("mini")?;
        let ExifRead::Present(exif) = probe.read("mini.jpg", &jpeg(&[&app1(&doc.bytes())]))? else {
            panic!("只有 Make/Model 也应算 Present");
        };
        assert_eq!(exif.make.as_deref(), Some("NIKON CORPORATION"));
        assert_eq!(exif.model.as_deref(), Some("NIKON Z 6"));
        // 曝光三角与其余字段一律缺失，不能被造出来。
        assert_eq!(exif.exposure_time_seconds, None);
        assert_eq!(exif.f_number, None);
        assert_eq!(exif.iso, None);
        assert_eq!(exif.focal_length_mm, None);
        assert_eq!(exif.focal_length_in_35mm, None);
        assert_eq!(exif.exposure_bias_ev, None);
        assert_eq!(exif.capture_time, None);
        assert_eq!(exif.orientation, None);
        assert_eq!(exif.color_space, None);
        assert_eq!(exif.lens_model, None);
        assert!(exif.gps.is_none());
        Ok(())
    }

    #[test]
    fn reports_no_record_for_jpeg_without_app1() -> Result<()> {
        let probe = TempDir::new("plain")?;
        assert_eq!(
            probe.read("plain.jpg", &jpeg_without_exif())?,
            ExifRead::NoRecord
        );
        Ok(())
    }

    #[test]
    fn reports_no_record_when_the_block_carries_no_supported_tag() -> Result<()> {
        let mut doc = Doc::new(true);
        // 256/257 是 TIFF 图像尺寸，不属于本模块的拍摄参数集合。
        doc.push(0, short(256, 640, true));
        doc.push(0, short(257, 480, true));
        let probe = TempDir::new("empty")?;
        assert_eq!(
            probe.read("empty.jpg", &jpeg(&[&app1(&doc.bytes())]))?,
            ExifRead::NoRecord
        );
        Ok(())
    }

    /// XMP 段排在前面时，继续往后找带 TIFF 头的 APP1，而不是在第一段就放弃。
    #[test]
    fn keeps_scanning_app1_segments_until_it_finds_a_tiff_header() -> Result<()> {
        let xmp: &[u8] = b"http://ns.adobe.com/xap/1.0/\0<xmp/>";
        let out = jpeg(&[xmp, &app1(&full_doc(true).bytes())]);
        let probe = TempDir::new("multi")?;
        let ExifRead::Present(exif) = probe.read("multi.jpg", &out)? else {
            panic!("XMP 之后的 EXIF 段应被找到");
        };
        assert_eq!(exif.make.as_deref(), Some("Canon"));
        Ok(())
    }

    #[test]
    fn stops_searching_after_the_start_of_scan_marker() -> Result<()> {
        // SOS 之后再塞一段 EXIF：按规范不该被读到，扫描数据里出现 0xFFE1 只是压缩流的内容。
        let block = app1(&full_doc(true).bytes());
        let mut out = vec![
            0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x3F, 0x00,
        ];
        out.push(0xFF);
        out.push(0xE1);
        out.extend_from_slice(&u16::try_from(block.len() + 2)?.to_be_bytes());
        out.extend_from_slice(&block);
        out.extend_from_slice(&[0xFF, 0xD9]);
        let probe = TempDir::new("late")?;
        assert_eq!(probe.read("late.jpg", &out)?, ExifRead::NoRecord);
        Ok(())
    }

    #[test]
    fn rejects_app1_that_carries_no_tiff_payload() -> Result<()> {
        // `Exif\0\0` 之后只剩 2 字节，放不下 8 字节 TIFF 头。
        let block = [EXIF_IDENTIFIER, b"II"].concat();
        let probe = TempDir::new("tiny")?;
        assert_eq!(
            probe.read("tiny.jpg", &jpeg(&[&block]))?,
            ExifRead::Invalid(ExifInvalid::App1WithoutTiff)
        );
        Ok(())
    }

    #[test]
    fn rejects_bad_tiff_magic_and_version() -> Result<()> {
        let probe = TempDir::new("magic")?;
        let mut doc = full_doc(true);
        doc.version = 99;
        assert_eq!(
            probe.read("badver.jpg", &jpeg(&[&app1(&doc.bytes())]))?,
            ExifRead::Invalid(ExifInvalid::BadTiffHeader)
        );
        // 字节序标记写成 "XI"：既不是 II 也不是 MM。
        let mut junk = full_doc(true).bytes();
        junk[0] = b'X';
        assert_eq!(
            probe.read("badmagic.jpg", &jpeg(&[&app1(&junk)]))?,
            ExifRead::Invalid(ExifInvalid::BadTiffHeader)
        );
        // BigTIFF 版本号 43 单独给原因，界面能提示"暂不支持"而不是"文件损坏"。
        let mut big = full_doc(true);
        big.version = TIFF_VERSION_BIG;
        assert_eq!(
            probe.read("big.jpg", &jpeg(&[&app1(&big.bytes())]))?,
            ExifRead::Invalid(ExifInvalid::BigTiffUnsupported)
        );
        Ok(())
    }

    #[test]
    fn rejects_ifd_offset_out_of_scope() -> Result<()> {
        let mut doc = full_doc(true);
        doc.root = Some(1_000_000);
        let probe = TempDir::new("farroot")?;
        assert_eq!(
            probe.read("farroot.jpg", &jpeg(&[&app1(&doc.bytes())]))?,
            ExifRead::Invalid(ExifInvalid::IfdOffsetOutOfScope)
        );
        Ok(())
    }

    #[test]
    fn rejects_excessive_entry_count() -> Result<()> {
        // 手写一段：IFD0 声明 513 条，超过 MAX_IFD_ENTRIES = 512。
        let mut tiff = vec![0u8; 8 + 2 + 12 * 513 + 4];
        tiff[0..2].copy_from_slice(b"II");
        tiff[2..4].copy_from_slice(&42u16.to_le_bytes());
        tiff[4..8].copy_from_slice(&8u32.to_le_bytes());
        tiff[8..10].copy_from_slice(&513u16.to_le_bytes());
        let probe = TempDir::new("many")?;
        assert_eq!(
            probe.read("many.jpg", &jpeg(&[&app1(&tiff)]))?,
            ExifRead::Invalid(ExifInvalid::EntryCountExceeded)
        );
        Ok(())
    }

    #[test]
    fn rejects_truncated_entry_table() -> Result<()> {
        // 完整块造好后砍掉后半段：条目数还在，条目表已经不够。
        let full = full_doc(true).bytes();
        assert!(full.len() > 64);
        let cut = full[..40].to_vec();
        let probe = TempDir::new("cut")?;
        assert_eq!(
            probe.read("cut.jpg", &jpeg(&[&app1(&cut)]))?,
            ExifRead::Invalid(ExifInvalid::Truncated)
        );
        Ok(())
    }

    #[test]
    fn rejects_broken_sub_ifd_pointers() -> Result<()> {
        let probe = TempDir::new("ptr")?;
        // Exif 子 IFD 指针指向块外。
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        doc.push(0, long(TAG_EXIF_IFD, 90_000, true));
        assert_eq!(
            probe.read("badexif.jpg", &jpeg(&[&app1(&doc.bytes())]))?,
            ExifRead::Invalid(ExifInvalid::ExifIfdPointerBroken)
        );
        // GPS 子 IFD 指针指向块外。
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        doc.push(0, long(TAG_GPS_IFD, 90_000, true));
        assert_eq!(
            probe.read("badgps.jpg", &jpeg(&[&app1(&doc.bytes())]))?,
            ExifRead::Invalid(ExifInvalid::GpsIfdPointerBroken)
        );
        // 指针类型写成 ASCII：不是可信的偏移表达。
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        doc.push(
            0,
            ent(TAG_EXIF_IFD, TYPE_ASCII, 1, Value::Inline([8, 0, 0, 0])),
        );
        assert_eq!(
            probe.read("wrongptr.jpg", &jpeg(&[&app1(&doc.bytes())]))?,
            ExifRead::Invalid(ExifInvalid::ExifIfdPointerBroken)
        );
        Ok(())
    }

    #[test]
    fn rejects_nonsense_type_code_on_a_needed_tag() -> Result<()> {
        let probe = TempDir::new("type")?;
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        // 类型代码 999 不在 TIFF 6.0 的 1..=12 之内，且落在受支持标签 Model 上。
        doc.push(0, ent(TAG_MODEL, 999, 1, Value::Inline([0; 4])));
        assert_eq!(
            probe.read("badtype.jpg", &jpeg(&[&app1(&doc.bytes())]))?,
            ExifRead::Invalid(ExifInvalid::UnsupportedType)
        );
        // 同样的垃圾类型落在本模块不关心的标签（Interlace 34857）上：不牵连整条记录。
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        doc.push(0, ent(34857, 999, 1, Value::Inline([0; 4])));
        let ExifRead::Present(exif) = probe.read("junk.jpg", &jpeg(&[&app1(&doc.bytes())]))? else {
            panic!("无关标签的类型垃圾不应判死整条记录");
        };
        assert_eq!(exif.make.as_deref(), Some("Canon"));
        Ok(())
    }

    #[test]
    fn big_endian_and_little_endian_agree() -> Result<()> {
        let probe = TempDir::new("endian")?;
        let le = probe.read("le.jpg", &jpeg(&[&app1(&full_doc(true).bytes())]))?;
        let be = probe.read("be.jpg", &jpeg(&[&app1(&full_doc(false).bytes())]))?;
        let (ExifRead::Present(a), ExifRead::Present(b)) = (&le, &be) else {
            panic!("两种字节序都应解析成功：{le:?} / {be:?}");
        };
        assert_eq!(a, b);
        // 往返一致之外，再钉住大端样本自身的几个值，防止两边同时错到一处。
        assert_eq!(b.make.as_deref(), Some("Canon"));
        assert_eq!(b.exposure_bias_ev, Some(0.0));
        assert_eq!(b.gps.as_ref().and_then(|gps| gps.lat_deg), Some(31.0));
        assert_eq!(b.iso, Some(400));
        Ok(())
    }

    #[test]
    fn keeps_zero_and_negative_exposure_bias() -> Result<()> {
        let probe = TempDir::new("ev")?;
        for (name, num, den, expected) in [
            ("zero", 0, 1, 0.0),
            ("neg23", -2, 3, -2.0 / 3.0),
            ("pos13", 1, 3, 1.0 / 3.0),
            ("neg4", -4, 1, -4.0),
        ] {
            let mut doc = Doc::new(true);
            doc.push(0, ascii(TAG_MAKE, "Canon"));
            doc.push(0, ent(TAG_EXIF_IFD, TYPE_LONG, 1, Value::SubDir(1)));
            doc.push(1, srational(TAG_EXPOSURE_BIAS, num, den, true));
            let ExifRead::Present(exif) =
                probe.read(&format!("{name}.jpg"), &jpeg(&[&app1(&doc.bytes())]))?
            else {
                panic!("{name} 应解析成功");
            };
            assert_eq!(exif.exposure_bias_ev, Some(expected), "{name}");
        }
        Ok(())
    }

    #[test]
    fn decodes_each_value_type_and_drops_type_mismatches() -> Result<()> {
        // 类型覆盖：ASCII / BYTE / UNDEFINED / SHORT / LONG / RATIONAL（无符号）/ SRATIONAL（有符号）。
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Sony"));
        doc.push(0, ent(TAG_MODEL, TYPE_BYTE, 4, Value::Inline(*b"ZVE1")));
        doc.push(
            0,
            ent(
                TAG_SOFTWARE,
                TYPE_UNDEFINED,
                5,
                Value::Blob(b"gmic\0".to_vec()),
            ),
        );
        doc.push(0, short(TAG_ORIENTATION, 3, true));
        doc.push(0, long(TAG_COLOR_SPACE, 0xFFFF, true));
        doc.push(0, rational(TAG_X_RESOLUTION, 300, 2, true));
        doc.push(0, ent(TAG_EXIF_IFD, TYPE_LONG, 1, Value::SubDir(1)));
        // 有符号：SRATIONAL -3/2 = -1.5，负号必须保留。
        doc.push(1, srational(TAG_EXPOSURE_BIAS, -3, 2, true));
        // 类型与期望不符：FNumber 该是 RATIONAL，这里给 SHORT —— 该字段缺失，其余照常。
        doc.push(1, short(TAG_F_NUMBER, 28, true));
        // 数量多于期望：FocalLength 给 2 段 RATIONAL，本模块取第一段。
        let mut two = pair(50, 1, true);
        two.extend_from_slice(&pair(1, 2, true));
        doc.push(1, ent(TAG_FOCAL_LENGTH, TYPE_RATIONAL, 2, Value::Blob(two)));
        let probe = TempDir::new("types")?;
        let ExifRead::Present(exif) = probe.read("types.jpg", &jpeg(&[&app1(&doc.bytes())]))?
        else {
            panic!("混合类型样本应解析成功");
        };
        assert_eq!(exif.make.as_deref(), Some("Sony"));
        assert_eq!(exif.model.as_deref(), Some("ZVE1"));
        assert_eq!(exif.software.as_deref(), Some("gmic"));
        assert_eq!(exif.orientation, Some(3));
        assert_eq!(exif.color_space, Some(0xFFFF));
        assert_eq!(exif.x_resolution, Some(150.0));
        assert_eq!(exif.exposure_bias_ev, Some(-1.5));
        assert_eq!(
            exif.f_number, None,
            "SHORT 放在 RATIONAL 位上应判该字段缺失"
        );
        assert_eq!(exif.focal_length_mm, Some(50.0));
        Ok(())
    }

    /// 分母为 0 的有理数：该字段缺失，整条记录仍可用（除零必须挡住）。
    #[test]
    fn treats_zero_denominator_as_missing_field() -> Result<()> {
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        doc.push(0, ent(TAG_EXIF_IFD, TYPE_LONG, 1, Value::SubDir(1)));
        doc.push(1, rational(TAG_EXPOSURE_TIME, 1, 0, true));
        doc.push(1, rational(TAG_F_NUMBER, 28, 10, true));
        let probe = TempDir::new("zerodiv")?;
        let ExifRead::Present(exif) = probe.read("zero.jpg", &jpeg(&[&app1(&doc.bytes())]))? else {
            panic!("分母为 0 只该吃掉一个字段");
        };
        assert_eq!(exif.exposure_time_seconds, None);
        assert_eq!(exif.f_number, Some(28.0 / 10.0));
        Ok(())
    }

    /// 否证对照：Make 的偏移写到块外，只丢 Make，其余字段照读；同时证明"越界照读"没有发生。
    #[test]
    fn drops_only_the_field_with_an_out_of_range_offset() -> Result<()> {
        let mut doc = Doc::new(true);
        doc.push(0, ent(TAG_MAKE, TYPE_ASCII, 6, Value::Offset(0x00FF_0000)));
        doc.push(0, ascii(TAG_MODEL, "EOS R5"));
        doc.push(0, short(TAG_ORIENTATION, 8, true));
        let probe = TempDir::new("offset")?;
        let ExifRead::Present(exif) = probe.read("offset.jpg", &jpeg(&[&app1(&doc.bytes())]))?
        else {
            panic!("单字段越界不该判死整条记录");
        };
        assert_eq!(exif.make, None, "越界偏移的字段必须被丢弃");
        assert_eq!(exif.model.as_deref(), Some("EOS R5"));
        assert_eq!(exif.orientation, Some(8));
        Ok(())
    }

    /// 时间串不成形（长度不对、长度对但分隔符错、长度对但数字位是字母）只丢该字段。
    #[test]
    fn drops_malformed_timestamps_but_keeps_the_record() -> Result<()> {
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        doc.push(0, ascii(TAG_DATE_TIME, "2006-01-02 14:32"));
        doc.push(0, ent(TAG_EXIF_IFD, TYPE_LONG, 1, Value::SubDir(1)));
        // 长度正好 19，但分隔符与数字位都不对。
        doc.push(
            1,
            ent(
                TAG_DATE_TIME_ORIGINAL,
                TYPE_ASCII,
                19,
                Value::Blob(b"AAAA:BB:CC D:00:00".to_vec()),
            ),
        );
        // 长度正好 19，分隔符全对，但月份位置是字母。
        doc.push(
            1,
            ent(
                TAG_DATE_TIME_DIGITIZED,
                TYPE_ASCII,
                19,
                Value::Blob(b"2006:0X:02 14:32:00".to_vec()),
            ),
        );
        let probe = TempDir::new("stamp")?;
        let ExifRead::Present(exif) = probe.read("stamp.jpg", &jpeg(&[&app1(&doc.bytes())]))?
        else {
            panic!("坏时间串不该判死记录");
        };
        assert_eq!(exif.time, None);
        assert_eq!(exif.capture_time, None);
        assert_eq!(exif.digitized_time, None);
        assert_eq!(exif.make.as_deref(), Some("Canon"));
        Ok(())
    }

    /// next-IFD 指向的缩略图目录（IFD1）绝不能并进主记录。
    #[test]
    fn ignores_the_thumbnail_ifd_behind_the_next_ifd_pointer() -> Result<()> {
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        doc.push(0, ascii(TAG_MODEL, "EOS R5"));
        doc.push(0, short(TAG_ORIENTATION, 1, true));
        let mut thumb = Doc::new(true);
        thumb.push(0, ascii(TAG_MAKE, "THUMBNAIL-MAKE"));
        thumb.push(0, ascii(TAG_MODEL, "THUMBNAIL-MODEL"));
        thumb.push(0, short(TAG_ORIENTATION, 6, true));
        thumb.push(0, short(TAG_ISO, 6400, true));
        let mut tiff = doc.bytes();
        let offset = u32::try_from(tiff.len())?;
        tiff.extend_from_slice(&thumb.bytes());
        // 把 IFD0 的 next-IFD 指针改写成缩略图目录的位置。
        write_at(&mut tiff, doc.root_next_at(), &offset.to_le_bytes());
        let probe = TempDir::new("thumb")?;
        let ExifRead::Present(exif) = probe.read("thumb.jpg", &jpeg(&[&app1(&tiff)]))? else {
            panic!("主目录仍应解析成功");
        };
        assert_eq!(exif.make.as_deref(), Some("Canon"));
        assert_eq!(exif.model.as_deref(), Some("EOS R5"));
        assert_eq!(exif.orientation, Some(1), "缩略图目录的字段不得并进来");
        assert_eq!(exif.iso, None);
        Ok(())
    }

    #[test]
    fn reads_bare_tiff_files_in_both_byte_orders() -> Result<()> {
        let probe = TempDir::new("bare")?;
        for le in [true, false] {
            let name = if le { "bare_le.tif" } else { "bare_be.tif" };
            let ExifRead::Present(exif) = probe.read(name, &full_doc(le).bytes())? else {
                panic!("裸 TIFF（{name}）应解析成功");
            };
            assert_eq!(exif.make.as_deref(), Some("Canon"), "{name}");
            assert_eq!(exif.iso, Some(400), "{name}");
            assert_eq!(
                exif.lens_model.as_deref(),
                Some("RF85mm F1.2 L DS"),
                "{name}"
            );
            assert_eq!(
                exif.gps.as_ref().and_then(|gps| gps.lon_ref),
                Some('E'),
                "{name}"
            );
        }
        Ok(())
    }

    #[test]
    fn reads_png_exif_chunk() -> Result<()> {
        let probe = TempDir::new("png")?;
        let ExifRead::Present(exif) = probe.read("shot.png", &png(&full_doc(true).bytes()))? else {
            panic!("PNG eXIf 块应解析成功");
        };
        assert_eq!(exif.make.as_deref(), Some("Canon"));
        assert_eq!(exif.focal_length_mm, Some(85.0));
        assert_eq!(
            exif.gps.as_ref().and_then(|gps| gps.map_datum.as_deref()),
            Some("WGS-84")
        );
        Ok(())
    }

    #[test]
    fn reports_no_record_for_png_without_exif_chunk() -> Result<()> {
        let probe = TempDir::new("pngplain")?;
        let plain = png_with(&[
            (b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 2, 8, 2, 0, 0, 0]),
            (b"IDAT", &[1, 2, 3, 4]),
            (b"IEND", &[]),
        ]);
        assert_eq!(probe.read("plain.png", &plain)?, ExifRead::NoRecord);
        Ok(())
    }

    #[test]
    fn rejects_oversize_png_exif_chunk() -> Result<()> {
        // 声明 128 KiB 以上的 eXIf 块：不把整块读进内存，直接给可诊断的原因。
        let fat = vec![0u8; PNG_EXIF_CHUNK_MAX + 1];
        let probe = TempDir::new("pngfat")?;
        assert_eq!(
            probe.read("fat.png", &png(&fat))?,
            ExifRead::Invalid(ExifInvalid::MetadataBlockOversize)
        );
        Ok(())
    }

    #[test]
    fn reports_no_record_for_unsupported_containers() -> Result<()> {
        let probe = TempDir::new("other")?;
        let webp = [
            b"RIFF".as_slice(),
            &48u32.to_le_bytes(),
            b"WEBPVP8 ".as_slice(),
        ]
        .concat();
        assert_eq!(probe.read("shot.webp", &webp)?, ExifRead::NoRecord);
        assert_eq!(
            probe.read("shot.gif", b"GIF89a\x01\0\x01\0")?,
            ExifRead::NoRecord
        );
        assert_eq!(
            probe.read("shot.bmp", b"BM\x00\x00\x00\x00\x36\x00")?,
            ExifRead::NoRecord
        );
        assert_eq!(
            probe.read("shot.ico", &[0, 0, 1, 0, 1, 0])?,
            ExifRead::NoRecord
        );
        // 空文件同样只报"没有记录"。
        assert_eq!(probe.read("empty.bin", b"")?, ExifRead::NoRecord);
        Ok(())
    }

    /// IO 失败走 Err：不能把"文件不存在"报成"记录损坏"。
    #[test]
    fn surfaces_io_failures_as_errors() {
        let missing = std::path::Path::new("\\\\一定不存在的主机\\_share\\pixstride-exif.jpg");
        let outcome = read_exif(missing);
        assert!(outcome.is_err(), "IO 失败必须是 Err：{outcome:?}");
    }

    /// 确定性 fuzz：对合法夹具做固定步长表上的单字节翻转（`xor 0xFF`，不用随机数），断言
    /// `read_exif` 只返回 Ok/Err、从不 panic——任何 panic 都会让这条用例直接失败。
    #[test]
    fn never_panics_on_single_byte_corruptions() -> Result<()> {
        let samples: Vec<(&str, Vec<u8>)> = vec![
            ("fuzz.jpg", jpeg(&[&app1(&full_doc(true).bytes())])),
            ("fuzzbe.jpg", jpeg(&[&app1(&full_doc(false).bytes())])),
            ("fuzz.tif", full_doc(false).bytes()),
            ("fuzz.png", png(&full_doc(true).bytes())),
            (
                "fuzzmulti.jpg",
                jpeg(&[
                    b"http://ns.adobe.com/xap/1.0/\0<x/>" as &[u8],
                    &app1(&full_doc(true).bytes()),
                ]),
            ),
        ];
        let probe = TempDir::new("fuzz")?;
        let mut flips = 0usize;
        let mut outcomes = std::collections::BTreeMap::<&'static str, usize>::new();
        for (name, base) in &samples {
            for step in [1usize, 7, 43, 257, 1531] {
                let mut cursor = 0usize;
                while cursor < base.len() {
                    let mut mutated = base.clone();
                    mutated[cursor] ^= 0xFF;
                    let outcome = match probe.read(name, &mutated) {
                        Ok(ExifRead::Present(_)) => "present",
                        Ok(ExifRead::NoRecord) => "no-record",
                        Ok(ExifRead::Invalid(reason)) => reason.label(),
                        Err(_) => "io-error",
                    };
                    *outcomes.entry(outcome).or_insert(0) += 1;
                    flips += 1;
                    cursor = cursor.saturating_add(step);
                }
            }
        }
        assert!(flips > 1_000, "翻转样本应足够多，实际 {flips}");
        // 翻转必须打出多种结局，否则这条 fuzz 没有牙；同时必须出现至少一次成功解析，
        // 证明翻到的不是"整块本来就废"的位置。
        assert!(
            outcomes.len() >= 3,
            "确定性翻转应打出多种结局：{outcomes:?}"
        );
        assert!(
            outcomes.get("present").copied().unwrap_or(0) > 0,
            "部分翻转后仍应能解析：{outcomes:?}"
        );
        Ok(())
    }

    /// 超过上限的声明长度（字符串 4 KiB 以上）只丢该字段，不吞内存也不报错。
    #[test]
    fn refuses_oversized_declared_field_lengths() -> Result<()> {
        let mut doc = Doc::new(true);
        doc.push(0, ascii(TAG_MAKE, "Canon"));
        // 声明 100 KiB 的 Model，但缓冲区里只放得下很少的字节。
        doc.push(0, ent(TAG_MODEL, TYPE_ASCII, 100 * 1024, Value::Offset(64)));
        let probe = TempDir::new("long")?;
        let ExifRead::Present(exif) = probe.read("long.jpg", &jpeg(&[&app1(&doc.bytes())]))? else {
            panic!("超长声明长度只该丢掉该字段");
        };
        assert_eq!(exif.model, None);
        assert_eq!(exif.make.as_deref(), Some("Canon"));
        Ok(())
    }

    /// 同 tick 独占性：32 线程栅栏同刻建 TempDir，路径两两不同；Drop 负责删目录。
    #[test]
    fn temp_dirs_are_exclusive_under_one_clock_tick() {
        const THREADS: usize = 32;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    TempDir::new("race").map(|dir| dir.0.clone())
                })
            })
            .collect();
        let paths: Vec<std::path::PathBuf> = handles
            .into_iter()
            .map(|h| h.join().unwrap().unwrap())
            .collect();
        let distinct: std::collections::HashSet<&std::path::PathBuf> = paths.iter().collect();
        assert_eq!(
            distinct.len(),
            paths.len(),
            "同刻申请的 TempDir 出现共享目录"
        );
    }
}
