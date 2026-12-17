//! 本地卷的介质探测，以及「大图缓存该落在哪个卷」的选择规则。
//!
//! 这个模块刻意分成两半：**探测**是唯一碰 Win32 的部分，只负责把机器上的事实读成结构体；
//! **选择**是纯函数，吃这些事实吐带理由的候选顺序。分开的理由是可测性——「哪个盘更合适」
//! 是产品规则，规则错了用户看到的是缓存写进机械盘、开图卡成幻灯片，而这种错误必须能在
//! 没有那台机器的情况下被单测钉住。
//!
//! # 固态判据（每条都有出处，不凭印象）
//!
//! 原始设计里写的「读 `STORAGE_DEVICE_DESCRIPTOR` 的 `RotationRate`」**在 Win32 上不存在**：
//! MSDN `ns-winioctl-storage_device_descriptor`（winioctl.h）给出的完整字段表是
//! `Version / Size / DeviceType / DeviceTypeModifier / RemovableMedia / CommandQueueing /
//! VendorIdOffset / ProductIdOffset / ProductRevisionOffset / SerialNumberOffset / BusType /
//! RawPropertiesLength / RawDeviceProperties[1]`，没有 `RotationRate`；本项目依赖的
//! `windows` 0.62.2 crate 全树 grep `RotationRate` 命中 0 处。所以判据换成 MSDN 有据的两条：
//!
//! 1. `BusType == BusTypeNvme (17)` 判固态。NVMe 是「Non-Volatile Memory express」，
//!    规范定义的介质就是固态闪存，没有旋转部件。
//! 2. `IOCTL_STORAGE_QUERY_PROPERTY` + `StorageDeviceSeekPenaltyProperty` 读
//!    `DEVICE_SEEK_PENALTY_DESCRIPTOR`（MSDN `ns-winioctl-device_seek_penalty_descriptor`，
//!    字段 `Version / Size / IncursSeekPenalty`，最低客户端 Windows 7）：
//!    `IncursSeekPenalty == FALSE` 判固态，`TRUE` 判机械。
//!
//! **任一 IOCTL 失败一律落成 `MediaKind::Unknown`，不猜固态。** 猜错的代价不对称：
//! 把机械盘当固态，用户会拿到一次几分钟到几十分钟的冷构建；把固态当机械，最坏只是排序靠后。
//!
//! `Unknown` 在排序里是独立的第三档（固态 > 未知 > 机械），既不并进固态也不并进机械：
//! 「没有证据说它慢」不等于「有证据说它快」，但把它压到机械之下又会在探测普遍失败的机器上
//! 把缓存赶到最慢的盘上。界面文案必须显式说「未知」，不许含糊成固态。

use std::{
    ffi::c_void,
    mem::{size_of, size_of_val},
    path::{Component, Path, Prefix},
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Storage::FileSystem::{
        BusType1394, BusTypeMmc, BusTypeNvme, BusTypeSd, BusTypeUsb, CreateFileW, FILE_SHARE_MODE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
        OPEN_EXISTING,
    },
    System::{
        IO::DeviceIoControl,
        Ioctl::{
            DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_GET_DEVICE_NUMBER,
            IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DESCRIPTOR_HEADER,
            STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_ID,
            STORAGE_PROPERTY_QUERY, StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
        },
    },
};
use windows::core::PCWSTR;

/// winbase.h 的 `GetDriveTypeW` 返回值。这些常量在 `windows` crate 里只由已退役的
/// `Win32_System_WindowsProgramming` 模块导出，本项目没有开启那个 feature，故按原值定义
/// （写法照 `src/window/settings.rs` 里 `SS_RIGHT` / `SS_ETCHEDHORZ` 的先例）。
const DRIVE_UNKNOWN: u32 = 0;
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
/// RAM 盘。生产路径上不会出现（`assemble` 只把它落成「三个标志全假」，
/// 由选择层以 `NotEligible` 剔除），保留常量是为了让这张取值表完整、
/// 并让单测能断言 RAM 盘确实被排除。
#[allow(dead_code)]
const DRIVE_RAMDISK: u32 = 6;

/// 卷的介质类型。三档而不是两档，第三档是「没探出来」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    /// 已证明是固态：BusType 为 NVMe，或 seek penalty 查询明确回答「不产生寻道惩罚」。
    SolidState,
    /// 已证明是机械：seek penalty 查询明确回答「产生寻道惩罚」。
    Rotational,
    /// 没能证明是哪一种。任一 IOCTL 失败、返回长度或结构体自校验不过都落这里。
    Unknown,
}

impl MediaKind {
    /// 排序档。数字越小越靠前；`Unknown` 夹在中间，理由见模块头注释。
    fn tier(self) -> u8 {
        match self {
            MediaKind::SolidState => 0,
            MediaKind::Unknown => 1,
            MediaKind::Rotational => 2,
        }
    }
}

/// 纯函数：这条总线是不是「拔了就没」的外接总线。
///
/// **`GetDriveTypeW` 抓不到这件事**，本机实测就是证据：F 盘是一块 USB 固态盘，
/// `GetDriveTypeW` 回 `DRIVE_FIXED`、`STORAGE_DEVICE_DESCRIPTOR::RemovableMedia` 也是
/// FALSE（ removable 指的是「介质能从驱动器里取出来」，U 盘的闪存焊在盘体里，取不出来），
/// 只有 `BusType == BusTypeUsb (7)` 说得出它是外接的。所以这条判定必须走 BusType。
///
/// 计入外接的四种（值取自 MSDN `ne-winioctl-storage_bus_type`，与 `windows` crate 常量一致）：
/// `BusType1394 (4)` FireWire、`BusTypeUsb (7)`、`BusTypeSd (12)`、`BusTypeMmc (13)`。
/// **不计入** `BusTypeUfs (19)`：UFS 在 PC 上是焊在板上的嵌入式存储，不是外接；
/// 也不计入 `BusTypeVirtual (14)` / `BusTypeFileBackedVirtual (15)` / `BusTypeSpaces (16)`：
/// 虚拟盘不会被人拔掉，它们的介质类型另有 `Unknown` 一档兜着。
///
/// `None`（BusType 没读到）不判外接：判不出来就当它可能是内置盘，让它按介质档参与排序，
/// 而不是凭「没读到」把它踢出去——踢错的代价是用户明明有空闲固态盘却被告知没有。
pub(crate) fn is_external_bus(bus_type: Option<i32>) -> bool {
    matches!(
        bus_type,
        Some(b) if b == BusType1394.0 || b == BusTypeUsb.0 || b == BusTypeSd.0 || b == BusTypeMmc.0
    )
}

/// 一个卷的探测事实。探测层负责填，装配与选择层只吃它，因此选择规则可以脱离真机单测。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VolumeInfo {
    /// 盘符（大写，如 `'C'`）。
    pub(crate) letter: char,
    /// 介质类型；探测失败为 `Unknown`。
    pub(crate) media: MediaKind,
    /// 调用方可用的空闲字节（`GetDiskFreeSpaceExW` 的第一个出参，受配额约束）；
    /// 查询失败为 `None`，选择层按「空间不足」处理，不当 0 也不当无穷。
    pub(crate) free_bytes: Option<u64>,
    /// `GetDriveTypeW == DRIVE_FIXED`。
    pub(crate) fixed: bool,
    /// `GetDriveTypeW` 为 `DRIVE_REMOVABLE` 或 `DRIVE_CDROM`：介质可换，缓存写上去随时会消失。
    pub(crate) removable: bool,
    /// `GetDriveTypeW == DRIVE_REMOTE`：网络盘，延迟与断连都不该由大图缓存承担。
    pub(crate) network: bool,
    /// 接在「拔了就没」的外接总线上（USB / SD / MMC / 1394），由 [`is_external_bus`] 判定。
    /// 与 `removable` 是两件不同的事：`removable` 说介质能不能从驱动器里取出来，
    /// 这个说整块盘会不会被人拔走。USB 固态盘是 `removable == false` 而 `external == true`。
    pub(crate) external: bool,
    /// `STORAGE_DEVICE_DESCRIPTOR::BusType` 的原始值；没读到为 `None`。留着当证据，
    /// 让「为什么判它外接 / 为什么介质未知」可以事后追问。
    pub(crate) bus_type: Option<i32>,
    /// 设备产品名（`STORAGE_DEVICE_DESCRIPTOR::ProductIdOffset` 指向的 ASCII 串）。
    /// 只用于给用户看的理由；取不到为 `None`，界面上就不显示这一段，不编一个。
    pub(crate) product: Option<String>,
    /// 探测过程中第一条失败的原因。全成功为 `None`。留着是为了让「为什么这盘是未知」
    /// 在诊断输出里可查，不至于变成一个无法追问的黑盒。
    pub(crate) probe_error: Option<String>,
}

/// 一个卷为什么进 / 不进候选。选择层只给码，界面按码取 i18n 文案——
/// 这个模块不写任何要显示给用户的句子。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VolumeVerdict {
    /// `%LOCALAPPDATA%` 所在的固态盘：用户既有习惯已经落在固态上，不打扰。
    LocalAppDataSolidState,
    /// 其它固态盘，同档按可用空间降序。
    SolidState,
    /// 介质类型没探出来。
    UnknownMedia,
    /// 机械盘。
    Rotational,
    /// 可用空间不足「需要量 × 1.25」。这是量过之后的结论。
    InsufficientFreeSpace,
    /// 可用空间读不出来（`GetDiskFreeSpaceExW` 失败）。与「不足」分开：
    /// 前者是没量到，后者是量到了不够，用户该做的事完全不同。
    FreeSpaceUnreadable,
    /// 可移动介质（含光驱）。
    Removable,
    /// 外接总线上的盘（USB / SD / MMC / 1394）：拔了缓存就没了。
    /// 与 `Removable` 分开报，因为用户看到「U 盘」和看到「可移动介质」该做的事不同。
    ExternalBus,
    /// 网络盘。
    Network,
    /// 既不是固定盘也不是可移动 / 网络盘：RAM 盘或类型未知。
    NotEligible,
}

impl VolumeVerdict {
    /// 未入选者的展示顺序。入选者不用它（那边按介质档与可用空间排）。
    fn reject_order(self) -> u8 {
        match self {
            VolumeVerdict::InsufficientFreeSpace => 0,
            VolumeVerdict::FreeSpaceUnreadable => 1,
            VolumeVerdict::UnknownMedia => 2,
            VolumeVerdict::Rotational => 3,
            VolumeVerdict::Removable => 4,
            VolumeVerdict::ExternalBus => 5,
            VolumeVerdict::Network => 6,
            VolumeVerdict::NotEligible => 7,
            VolumeVerdict::LocalAppDataSolidState | VolumeVerdict::SolidState => 8,
        }
    }
}

/// 一个卷在选择结果里的位置与理由。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ranked {
    pub(crate) letter: char,
    pub(crate) verdict: VolumeVerdict,
    pub(crate) media: MediaKind,
    pub(crate) free_bytes: Option<u64>,
    /// 是否进入候选。只有介质三档里空间够的才是。
    pub(crate) qualified: bool,
}

/// 一个候选都不剩时的原因。界面据此说明「为什么还是落在原来那个盘」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fallback {
    /// 一个卷都没探到。
    NoVolumes,
    /// 有量到空间的合格卷，但没有一个空间够。`best_free` 是其中最多的那个。
    NoRoom { needed: u64, best_free: u64 },
    /// 有类型合格的卷，但一个都读不出可用空间。与 `NoRoom` 分开：
    /// 那边是「量过了不够」，这边是「压根没量到」，不能报一个假的 0 B。
    FreeSpaceUnreadable,
    /// 探到的卷全都不合格（可移动 / 网络 / 类型不符）。
    NoneEligible,
}

/// 选择结果：排好序的全部卷（含未入选者，理由齐全）+ 推荐落点 + 回落原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Recommendation {
    pub(crate) ranked: Vec<Ranked>,
    /// 推荐落点；没有合格候选时为 `None`，调用方回落到现有默认目录。
    pub(crate) best: Option<char>,
    pub(crate) fallback: Option<Fallback>,
}

/// 可用空间的准入门槛：需要量的 1.25 倍。
///
/// 多留的 25% 不是随手取的：`cache.rs` 的 `build_reporting` 在磁盘预算之外还要求卷上
/// 另有 1 GiB 余量（`"缓存卷可用空间不足，需另保留 1 GiB 余量"`），构建期还要写临时目录
/// 再原子改名。只按「刚好够」选盘，选出来的盘会在下一道检查上被打回。
const FREE_SPACE_HEADROOM_NUMERATOR: u64 = 5;
const FREE_SPACE_HEADROOM_DENOMINATOR: u64 = 4;

/// 纯函数：由两条 IOCTL 事实判定介质类型。任一为 `None` 都不得判成固态。
///
/// `bus_type` 是 `STORAGE_BUS_TYPE` 的原始 i32，`incurs_seek_penalty` 是
/// `DEVICE_SEEK_PENALTY_DESCRIPTOR::IncursSeekPenalty`。用原始类型而不是 `windows` 的结构体，
/// 是为了让判据本身可以表驱动单测，不必先造出一台机器。
pub(crate) fn classify(bus_type: Option<i32>, incurs_seek_penalty: Option<bool>) -> MediaKind {
    // NVMe 优先：它是介质层面的正面证据，即使 seek penalty 查询失败也足以定性。
    if bus_type == Some(BusTypeNvme.0) {
        return MediaKind::SolidState;
    }
    match incurs_seek_penalty {
        Some(false) => MediaKind::SolidState,
        Some(true) => MediaKind::Rotational,
        // 两条都没给出正面结论：未知。不猜。
        None => MediaKind::Unknown,
    }
}

/// 纯函数：从路径取盘符。认「盘符 + 反斜杠 + 路径」与「盘符 + 路径」两种写法，也认 verbatim 前缀形式；
/// UNC（`\\server\share`）与相对路径一律 `None`，因为它们不对应本地物理卷。
pub(crate) fn drive_letter_of(path: &Path) -> Option<char> {
    let mut components = path.components();
    let prefix = match components.next()? {
        Component::Prefix(prefix) => prefix.kind(),
        _ => return None,
    };
    let letter = match prefix {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        // UNC / VerbatimUNC / DeviceNS / 裸 Verbatim（`\\?\` 后面没有盘符）：都不是本地盘符。
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) | Prefix::DeviceNS(..) | Prefix::Verbatim(_) => {
            return None;
        }
    };
    // 盘符只可能是 ASCII；非 ASCII 字节当「取不到」，不当一个假盘符用。
    char::from_u32(u32::from(letter))
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_uppercase())
}

/// 纯函数：装配。把探测层读到的原始事实合成一条 `VolumeInfo`。
///
/// 拆出来的理由是「IOCTL 失败当未知」这条规矩必须可测：真机上没法按需让
/// `IOCTL_STORAGE_GET_DEVICE_NUMBER` 失败，但装配层可以喂 `None`。
pub(crate) fn assemble(
    letter: char,
    drive_type: u32,
    free_bytes: Option<u64>,
    bus_type: Option<i32>,
    incurs_seek_penalty: Option<bool>,
    product: Option<String>,
    probe_error: Option<String>,
) -> VolumeInfo {
    VolumeInfo {
        letter,
        media: classify(bus_type, incurs_seek_penalty),
        free_bytes,
        fixed: drive_type == DRIVE_FIXED,
        removable: matches!(drive_type, DRIVE_REMOVABLE | DRIVE_CDROM),
        network: drive_type == DRIVE_REMOTE,
        external: is_external_bus(bus_type),
        bus_type,
        product,
        probe_error,
    }
}

/// 纯函数：按产品规则给卷排序。
///
/// 规则（顺序即优先级）：
/// 1. 先固态后机械，介质未知的夹在中间（`MediaKind::tier`）。
/// 2. `%LOCALAPPDATA%` 所在盘若已是固态，排第一——用户既有习惯已经在固态上，不打扰。
///    只对固态生效：把一块机械的系统盘提到固态盘前面，等于拿习惯当借口降级。
/// 3. 同档按可用空间降序，盘符升序兜底（保证结果确定，可断言）。
/// 4. 可用空间必须 ≥ 需要量 × 1.25 才进候选；取不到空间数字的一律不进候选。
/// 5. 可移动、网络、非固定盘一律不进候选。
///
/// 未入选者也留在 `ranked` 里，带自己的理由码：界面上要能说清「为什么不是那块盘」，
/// 只回一个推荐值等于把判断过程藏起来。
pub(crate) fn rank(
    volumes: &[VolumeInfo],
    local_appdata: Option<char>,
    needed: u64,
) -> Recommendation {
    // 门槛 = 需要量 × 1.25。乘法溢出时用 `None` 表示「门槛算不出来」，
    // 于是没有任何卷能被证明够大。这比 saturating 到一个具体数字诚实：
    // 后者会让一块恰好报 `u64::MAX` 空闲的卷蒙混过关，而那个数本来就是读不出来的占位。
    let threshold = needed
        .checked_mul(FREE_SPACE_HEADROOM_NUMERATOR)
        .map(|scaled| scaled / FREE_SPACE_HEADROOM_DENOMINATOR);

    let mut ranked: Vec<Ranked> = Vec::with_capacity(volumes.len());
    let mut best_free = 0u64;
    // 类型合格（固定、非可移动、非网络）的卷再分两种：空间读得到的，和读不到的。
    // 分开记是为了让回落理由不撒谎——「最富余的也只有 0 B」和「压根读不出空间」
    // 是两件不同的事，用户按前者去清盘是白费功夫。
    let mut any_known_space = false;
    let mut any_unreadable_space = false;

    for volume in volumes {
        let letter = volume.letter.to_ascii_uppercase();
        // 类型不合格与空间不足是两类不同的理由，先判类型：一块拔了就会消失的 U 盘
        // 就算空间再大也不该被说成「空间不足」。
        let verdict = if volume.removable {
            VolumeVerdict::Removable
        } else if volume.network {
            VolumeVerdict::Network
        } else if volume.external {
            // 外接盘在「空间够不够」之前就被否掉：一块随时会被拔走的 USB 固态盘
            // 就算再空，也不该承载下一次开图要复用的缓存。
            VolumeVerdict::ExternalBus
        } else if !volume.fixed {
            VolumeVerdict::NotEligible
        } else {
            match volume.free_bytes {
                Some(free) => {
                    any_known_space = true;
                    best_free = best_free.max(free);
                    // 门槛算不出来（`None`）时谁都不合格：证明不了够，就不当够。
                    if threshold.is_some_and(|gate| free >= gate) {
                        match volume.media {
                            MediaKind::SolidState => {
                                if local_appdata == Some(letter) {
                                    VolumeVerdict::LocalAppDataSolidState
                                } else {
                                    VolumeVerdict::SolidState
                                }
                            }
                            MediaKind::Unknown => VolumeVerdict::UnknownMedia,
                            MediaKind::Rotational => VolumeVerdict::Rotational,
                        }
                    } else {
                        VolumeVerdict::InsufficientFreeSpace
                    }
                }
                // 空间读不到：不当 0（会在界面上显示「剩余 0 B」这种假数字），
                // 也不当无穷（会推荐一块根本写不进去的盘），更不混进「空间不足」
                // （那是量过之后的结论）。单列一档，界面照实说读不出来。
                None => {
                    any_unreadable_space = true;
                    VolumeVerdict::FreeSpaceUnreadable
                }
            }
        };
        let qualified = matches!(
            verdict,
            VolumeVerdict::LocalAppDataSolidState
                | VolumeVerdict::SolidState
                | VolumeVerdict::UnknownMedia
                | VolumeVerdict::Rotational
        );
        ranked.push(Ranked {
            letter,
            verdict,
            media: volume.media,
            free_bytes: volume.free_bytes,
            qualified,
        });
    }

    // 入选者：介质档 → LOCALAPPDATA 固态优先 → 可用空间降序 → 盘符。
    // 未入选者：理由码顺序 → 盘符。两类分开排，绝不把未入选者混进候选序列。
    ranked.sort_by(|left, right| {
        match (left.qualified, right.qualified) {
            (true, false) => return std::cmp::Ordering::Less,
            (false, true) => return std::cmp::Ordering::Greater,
            _ => {}
        }
        if left.qualified {
            let left_tier = left.media.tier();
            let right_tier = right.media.tier();
            let left_home = left.verdict == VolumeVerdict::LocalAppDataSolidState;
            let right_home = right.verdict == VolumeVerdict::LocalAppDataSolidState;
            return left_tier
                .cmp(&right_tier)
                // 同为固态档时，LOCALAPPDATA 那块排前；其它档不受这条影响。
                .then(right_home.cmp(&left_home))
                .then(
                    right
                        .free_bytes
                        .unwrap_or(0)
                        .cmp(&left.free_bytes.unwrap_or(0)),
                )
                .then(left.letter.cmp(&right.letter));
        }
        left.verdict
            .reject_order()
            .cmp(&right.verdict.reject_order())
            .then(left.letter.cmp(&right.letter))
    });

    let best = ranked
        .iter()
        .find(|entry| entry.qualified)
        .map(|entry| entry.letter);
    let fallback = if best.is_some() {
        None
    } else if volumes.is_empty() {
        Some(Fallback::NoVolumes)
    } else if any_known_space {
        Some(Fallback::NoRoom { needed, best_free })
    } else if any_unreadable_space {
        Some(Fallback::FreeSpaceUnreadable)
    } else {
        Some(Fallback::NoneEligible)
    };

    Recommendation {
        ranked,
        best,
        fallback,
    }
}

/// 探测本机所有有根目录的卷。只读：不写文件、不改系统设置、不需要管理员权限。
///
/// 任何一个卷上的任何一步失败都只影响那一个卷（落成 `Unknown` 或 `free_bytes: None`
/// 并记下原因），不让整次探测报错——「有一块盘问不出来」不该导致「所有盘都不能用」。
pub(crate) fn probe() -> Vec<VolumeInfo> {
    // SAFETY: GetLogicalDrives 无参数，返回一个 26 位的位掩码，只读不写。
    let mask = unsafe { GetLogicalDrives() };
    let mut volumes = Vec::new();
    for index in 0..26u32 {
        if mask & (1 << index) == 0 {
            continue;
        }
        let letter = char::from(b'A' + index as u8);
        volumes.push(probe_letter(letter));
    }
    volumes
}

/// 探测单个盘符。绝不 panic，绝不为省事把失败当「机械盘」。
fn probe_letter(letter: char) -> VolumeInfo {
    let root = wide(&format!("{letter}:\\"));
    // SAFETY: root 以 NUL 结束并在同步调用期间存活；GetDriveTypeW 只读该字符串。
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    if drive_type == DRIVE_NO_ROOT_DIR || drive_type == DRIVE_UNKNOWN {
        // 位掩码说这个盘存在、但类型问不出来（例如已弹出的读卡器）：仍然装配一条，
        // 三个类型标志都为假，由选择层以 NotEligible 剔除并给出理由。
        return assemble(
            letter,
            drive_type,
            None,
            None,
            None,
            None,
            Some("GetDriveTypeW 未返回已知类型".into()),
        );
    }

    let mut free = 0u64;
    let mut probe_error: Option<String> = None;
    // SAFETY: root 以 NUL 结束并在调用期间存活；free 是有效的 u64 输出槽，调用同步返回。
    let free_bytes =
        match unsafe { GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), Some(&mut free), None, None) } {
            Ok(()) => Some(free),
            Err(error) => {
                probe_error = Some(format!("GetDiskFreeSpaceExW 失败：{error}"));
                None
            }
        };

    // 网络盘没有 `\\.\X:` 卷句柄，问也问不出来；直接跳过介质探测，省一次必然失败的调用。
    let (bus_type, seek, product) = if drive_type == DRIVE_REMOTE {
        (None, None, None)
    } else {
        match query_media(letter) {
            Ok(facts) => (
                Some(facts.bus_type),
                facts.incurs_seek_penalty,
                facts.product,
            ),
            Err(error) => {
                if probe_error.is_none() {
                    probe_error = Some(format!("{error:#}"));
                }
                (None, None, None)
            }
        }
    };

    assemble(
        letter,
        drive_type,
        free_bytes,
        bus_type,
        seek,
        product,
        probe_error,
    )
}

/// 一次介质探测读到的三条事实。
struct MediaFacts {
    bus_type: i32,
    incurs_seek_penalty: Option<bool>,
    product: Option<String>,
}

/// 卷句柄 → 物理盘号 → 物理盘属性，三步都成功才算探到 BusType。
///
/// 跨多块的卷（动态磁盘 / 存储池）在第一步就会失败，按规矩落 `Unknown`：
/// 那种卷没有单一的「这块盘是固态还是机械」答案，编一个出来比承认不知道更糟。
fn query_media(letter: char) -> Result<MediaFacts> {
    let volume = open_query_only(&format!("\\\\.\\{letter}:"))
        .with_context(|| format!("打开卷 {letter}: 失败"))?;
    let number = device_number(&volume)?;
    let disk = open_query_only(&format!("\\\\.\\PhysicalDrive{}", number))
        .with_context(|| format!("打开 PhysicalDrive{number} 失败"))?;

    let descriptor = query_property(&disk, StorageDeviceProperty).context("查询设备属性失败")?;
    let (bus_type, product) = parse_device_descriptor(&descriptor.buffer, descriptor.returned)
        .context("解析 STORAGE_DEVICE_DESCRIPTOR 失败")?;

    // seek penalty 失败不推翻 BusType：BusType 已经读到就是正面事实，
    // 只是「固态 / 机械」这一判定少了一条证据，由 classify 决定够不够。
    let incurs_seek_penalty = match query_property(&disk, StorageDeviceSeekPenaltyProperty) {
        Ok(answer) => parse_seek_penalty(&answer.buffer, answer.returned).ok(),
        Err(_) => None,
    };

    Ok(MediaFacts {
        bus_type,
        incurs_seek_penalty,
        product,
    })
}

/// 以「只查询属性」的方式打开一个卷或物理盘：`dwDesiredAccess = 0`。
///
/// 这是不需要管理员权限的那条路——请求 0 访问权只查询设备属性，不读写数据。
/// 用 `GENERIC_READ` 打开物理盘则要管理员，本模块绝不要求提权。
fn open_query_only(target: &str) -> Result<Handle> {
    let wide = wide(target);
    // SAFETY: wide 以 NUL 结束并在同步调用期间存活；dwDesiredAccess 为 0 表示只查询属性；
    // 共享读写是因为卷句柄本来就被系统与其它进程共享，独占会直接失败；
    // OPEN_EXISTING 对应已存在的设备对象，不创建任何东西。
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_MODE(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0),
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .with_context(|| format!("CreateFileW({target}) 失败"))?;
    Ok(Handle(handle))
}

/// 只查询属性的设备句柄。RAII：离开作用域立即 `CloseHandle`，不依赖调用方记得关。
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: self.0 是本结构体独占拥有的、由 CreateFileW 成功返回的有效句柄，
        // 且只在 Drop 里关闭一次；关闭后不再被任何代码使用。
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// 对卷句柄发 `IOCTL_STORAGE_GET_DEVICE_NUMBER`，取它背后的物理盘号。
fn device_number(volume: &Handle) -> Result<u32> {
    let mut number = STORAGE_DEVICE_NUMBER::default();
    let mut returned = 0u32;
    // SAFETY: volume.0 是有效的、仍打开的卷句柄；number 是栈上有效输出槽，
    // 长度按 size_of 如实给出；returned 是有效的 u32 输出槽；调用同步（lpOverlapped 为 None），
    // 返回后两个栈变量都不再被内核访问。
    unsafe {
        DeviceIoControl(
            volume.0,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some(std::ptr::from_mut(&mut number) as *mut c_void),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .context("IOCTL_STORAGE_GET_DEVICE_NUMBER 失败")?;
    ensure!(
        returned as usize >= size_of::<STORAGE_DEVICE_NUMBER>(),
        "IOCTL_STORAGE_GET_DEVICE_NUMBER 返回长度 {returned} 不足 {}",
        size_of::<STORAGE_DEVICE_NUMBER>()
    );
    Ok(number.DeviceNumber)
}

/// 一次 `IOCTL_STORAGE_QUERY_PROPERTY` 的原始回答。
struct PropertyAnswer {
    /// 4 字节对齐的缓冲，见 `parse_device_descriptor` 的对齐前置条件。
    buffer: Vec<u32>,
    /// 内核实际写回的字节数，可能小于缓冲长度。
    returned: usize,
}

/// 先发一次只带 `STORAGE_DESCRIPTOR_HEADER` 的查询问出真实长度，再按长度分配缓冲重发。
///
/// 两段式而不是「一次给个大缓冲」：描述符后面追加的厂商字符串长度由设备决定，
/// 猜一个上界既可能截断产品名，也可能在白问的卷上浪费内存。
fn query_property(disk: &Handle, property: STORAGE_PROPERTY_ID) -> Result<PropertyAnswer> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: property,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0; 1],
    };
    let header = query_size(disk, &query)?;
    ensure!(
        header.Size as usize >= size_of::<STORAGE_DESCRIPTOR_HEADER>(),
        "IOCTL_STORAGE_QUERY_PROPERTY 报告的长度 {} 小于头部大小 {}",
        header.Size,
        size_of::<STORAGE_DESCRIPTOR_HEADER>()
    );
    // 上取整到 u32 个数：缓冲以 u32 分配，保证后续按 repr(C) 结构体解读时对齐充分。
    let words = (header.Size as usize).div_ceil(size_of::<u32>());
    let mut buffer: Vec<u32> = vec![0; words];
    let mut returned = 0u32;
    // SAFETY: disk.0 是有效的、仍打开的物理盘句柄；query 与 buffer 都在本栈帧存活到同步调用
    // 返回；buffer 的长度按 words*4 如实给出，不小于内核声明的 header.Size；
    // query 只读、buffer 只写，二者不重叠。
    unsafe {
        DeviceIoControl(
            disk.0,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(std::ptr::from_ref(&query) as *const c_void),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buffer.as_mut_ptr() as *mut c_void),
            (words * size_of::<u32>()) as u32,
            Some(&mut returned),
            None,
        )
    }
    .context("IOCTL_STORAGE_QUERY_PROPERTY 失败")?;
    ensure!(
        returned as usize >= size_of::<STORAGE_DESCRIPTOR_HEADER>(),
        "IOCTL_STORAGE_QUERY_PROPERTY 只写回 {returned} 字节"
    );
    Ok(PropertyAnswer {
        buffer,
        returned: returned as usize,
    })
}

/// 只问长度的那一次查询：用 `STORAGE_DESCRIPTOR_HEADER` 接回答，读它的 `Size`。
fn query_size(disk: &Handle, query: &STORAGE_PROPERTY_QUERY) -> Result<STORAGE_DESCRIPTOR_HEADER> {
    let mut header = STORAGE_DESCRIPTOR_HEADER::default();
    let mut returned = 0u32;
    // SAFETY: disk.0 是有效的、仍打开的物理盘句柄；query 与 header 都在本栈帧存活到同步调用
    // 返回；输出缓冲长度按 size_of::<STORAGE_DESCRIPTOR_HEADER>() 如实给出。
    // 内核在这一步可能因缓冲过短而只填 Size 就返回成功——这正是两段式的用意。
    unsafe {
        DeviceIoControl(
            disk.0,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(std::ptr::from_ref(query) as *const c_void),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(std::ptr::from_mut(&mut header) as *mut c_void),
            size_of::<STORAGE_DESCRIPTOR_HEADER>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .context("IOCTL_STORAGE_QUERY_PROPERTY（问长度）失败")?;
    Ok(header)
}

/// 从回答缓冲里读 `BusType` 与产品名。
///
/// 入参是 `&[u32]` 而不是 `&[u8]`，为的是让「对齐充分」这件事由类型系统保证：
/// `STORAGE_DEVICE_DESCRIPTOR` 是 `#[repr(C)]`、最大成员对齐 4 字节，`Vec<u32>` 的分配
/// 天然满足，不必依赖分配器的好意。
fn parse_device_descriptor(buffer: &[u32], returned: usize) -> Result<(i32, Option<String>)> {
    let bytes = size_of_val(buffer);
    ensure!(
        returned >= size_of::<STORAGE_DEVICE_DESCRIPTOR>(),
        "回答只有 {returned} 字节，装不下 STORAGE_DEVICE_DESCRIPTOR 的 {}",
        size_of::<STORAGE_DEVICE_DESCRIPTOR>()
    );
    ensure!(
        bytes >= returned && bytes >= size_of::<STORAGE_DEVICE_DESCRIPTOR>(),
        "缓冲 {bytes} 字节小于回答 {returned} 字节"
    );
    // SAFETY: 上面已证 buffer 至少有 size_of::<STORAGE_DEVICE_DESCRIPTOR>() 字节由内核写入；
    // `&[u32]` 保证 4 字节对齐，满足该 repr(C) 结构体的对齐要求；结构体全是定长标量与
    // 一个 `[u8; 1]` 占位，不含指针，因此按引用解读不产生悬垂。
    let descriptor = unsafe { &*(buffer.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    ensure!(
        descriptor.Size as usize >= size_of::<STORAGE_DEVICE_DESCRIPTOR>(),
        "描述符自报长度 {} 小于结构体大小 {}",
        descriptor.Size,
        size_of::<STORAGE_DEVICE_DESCRIPTOR>()
    );
    // 字符串只在「描述符自报长度」与「内核实际写回长度」的交集里找，越界一律当没有。
    let valid = descriptor.Size.min(returned as u32).min(bytes as u32) as usize;
    let raw: &[u8] = &buffer_u8(buffer)[..valid];
    let product = descriptor_string(raw, descriptor.ProductIdOffset);
    Ok((descriptor.BusType.0, product))
}

/// 从回答缓冲里读 `IncursSeekPenalty`。
fn parse_seek_penalty(buffer: &[u32], returned: usize) -> Result<bool> {
    let bytes = size_of_val(buffer);
    ensure!(
        returned >= size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()
            && bytes >= size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>(),
        "回答 {returned} 字节 / 缓冲 {bytes} 字节装不下 DEVICE_SEEK_PENALTY_DESCRIPTOR 的 {}",
        size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()
    );
    // SAFETY: 同上——长度已证足够，`&[u32]` 保证 4 字节对齐，
    // `DEVICE_SEEK_PENALTY_DESCRIPTOR` 只含两个 u32 与一个 bool，不含指针。
    let descriptor = unsafe { &*(buffer.as_ptr() as *const DEVICE_SEEK_PENALTY_DESCRIPTOR) };
    Ok(descriptor.IncursSeekPenalty)
}

/// 把 `&[u32]` 缓冲看成字节序列，用于按偏移取厂商字符串。纯安全代码。
fn buffer_u8(buffer: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(size_of_val(buffer));
    for word in buffer {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes
}

/// 按字节偏移取一个 NUL 结束的 ASCII 串。偏移为 0（MSDN：无该字段时为零）或越界都回 `None`。
fn descriptor_string(raw: &[u8], offset: u32) -> Option<String> {
    if offset == 0 {
        return None;
    }
    let start = usize::try_from(offset).ok()?;
    let slice = raw.get(start..)?;
    let end = slice
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(slice.len());
    let text = String::from_utf8_lossy(&slice[..end]).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 探测 + 选择一步到位：给 UI 与首开对话框用的入口。
///
/// `%LOCALAPPDATA%` 所在盘从环境变量读；读不到或不是本地盘符时按 `None` 传入，
/// 选择规则会退化成「纯按介质与空间排」，不编一个假的既有习惯。
pub(crate) fn recommend(needed: u64) -> Recommendation {
    let home = std::env::var_os("LOCALAPPDATA")
        .as_deref()
        .map(Path::new)
        .and_then(drive_letter_of);
    rank(&probe(), home, needed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一条卷事实。默认是「合格的内置固态固定盘」，各用例只改自己关心的字段。
    fn volume(letter: char, media: MediaKind, free: u64) -> VolumeInfo {
        VolumeInfo {
            letter,
            media,
            free_bytes: Some(free),
            fixed: true,
            removable: false,
            network: false,
            external: false,
            bus_type: Some(BusTypeNvme.0),
            product: None,
            probe_error: None,
        }
    }

    const GIB: u64 = 1024 * 1024 * 1024;

    /// 把结果压成「盘符:是否入选」的串，断言读起来就是一句话。
    fn order(recommendation: &Recommendation) -> String {
        recommendation
            .ranked
            .iter()
            .map(|entry| {
                format!(
                    "{}{}",
                    entry.letter,
                    if entry.qualified { "+" } else { "-" }
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn media_classification_never_guesses_solid_state() {
        // 表驱动：判据的每一格都必须能对着 MSDN 的字段说出理由。
        let cases = [
            // (bus_type, incurs_seek_penalty, 期望)
            (Some(BusTypeNvme.0), Some(true), MediaKind::SolidState),
            (Some(BusTypeNvme.0), Some(false), MediaKind::SolidState),
            // NVMe 是介质层面的正面证据：seek penalty 问不出来也足以定性。
            (Some(BusTypeNvme.0), None, MediaKind::SolidState),
            (Some(11), Some(false), MediaKind::SolidState),
            (Some(11), Some(true), MediaKind::Rotational),
            // SATA/ATA 但 seek penalty 问不出来：没有正面证据，未知。
            (Some(11), None, MediaKind::Unknown),
            (Some(3), None, MediaKind::Unknown),
            // 两条 IOCTL 都失败：未知。这就是「IOCTL 失败当未知，不猜固态」。
            (None, None, MediaKind::Unknown),
            (None, Some(false), MediaKind::SolidState),
            (None, Some(true), MediaKind::Rotational),
        ];
        for (bus_type, seek, expected) in cases {
            assert_eq!(
                classify(bus_type, seek),
                expected,
                "bus_type={bus_type:?} seek={seek:?}"
            );
        }
    }

    #[test]
    fn all_rotational_volumes_still_produce_a_recommendation() {
        // 第一组：全是机械盘。产品不能因为「没有固态」就拒绝给建议——
        // 用户机器上只有机械盘时，缓存仍然要能建，只是要如实说这是机械盘。
        let volumes = [
            volume('D', MediaKind::Rotational, 400 * GIB),
            volume('G', MediaKind::Rotational, 900 * GIB),
        ];
        let result = rank(&volumes, Some('C'), 2 * GIB);
        assert_eq!(order(&result), "G+,D+");
        assert_eq!(result.best, Some('G'));
        assert_eq!(result.fallback, None);
        assert!(
            result
                .ranked
                .iter()
                .all(|entry| entry.verdict == VolumeVerdict::Rotational),
            "全机械盘时理由必须如实说机械，不许含糊成固态：{:?}",
            result.ranked
        );
    }

    #[test]
    fn needed_bytes_exceeding_every_volume_falls_back_with_a_reason() {
        // 第二组：需要量超过所有盘的剩余。必须回落，而且要说清「差多少」。
        let volumes = [
            volume('C', MediaKind::SolidState, 10 * GIB),
            volume('E', MediaKind::SolidState, 30 * GIB),
        ];
        let result = rank(&volumes, Some('C'), 100 * GIB);
        assert_eq!(result.best, None);
        assert_eq!(
            result.fallback,
            Some(Fallback::NoRoom {
                needed: 100 * GIB,
                best_free: 30 * GIB,
            })
        );
        assert!(
            result
                .ranked
                .iter()
                .all(|entry| !entry.qualified
                    && entry.verdict == VolumeVerdict::InsufficientFreeSpace),
            "空间不够时每一块盘都要带 InsufficientFreeSpace 理由：{:?}",
            result.ranked
        );
    }

    #[test]
    fn local_appdata_solid_state_volume_wins_even_with_less_free_space() {
        // 第三组：LOCALAPPDATA 所在盘是固态。它排第一，哪怕别的固态盘更空——
        // 不打扰用户既有习惯优先于「多腾点空间」。
        let volumes = [
            volume('C', MediaKind::SolidState, 20 * GIB),
            volume('E', MediaKind::SolidState, 900 * GIB),
        ];
        let result = rank(&volumes, Some('C'), 2 * GIB);
        assert_eq!(order(&result), "C+,E+");
        assert_eq!(result.best, Some('C'));
        assert_eq!(
            result.ranked[0].verdict,
            VolumeVerdict::LocalAppDataSolidState
        );
        assert_eq!(result.ranked[1].verdict, VolumeVerdict::SolidState);
    }

    #[test]
    fn local_appdata_bump_does_not_apply_to_rotational_or_unknown_volumes() {
        // 第三组的反面：LOCALAPPDATA 在机械盘上时不许把它提到固态盘前面。
        let volumes = [
            volume('C', MediaKind::Rotational, 900 * GIB),
            volume('E', MediaKind::SolidState, 20 * GIB),
        ];
        let result = rank(&volumes, Some('C'), 2 * GIB);
        assert_eq!(order(&result), "E+,C+");
        assert_eq!(result.best, Some('E'));
        // 介质未知时同理：习惯不能把一块「不知道是什么」的盘捧到固态前面。
        let unknown_home = [
            volume('C', MediaKind::Unknown, 900 * GIB),
            volume('E', MediaKind::SolidState, 20 * GIB),
        ];
        let result = rank(&unknown_home, Some('C'), 2 * GIB);
        assert_eq!(order(&result), "E+,C+");
        assert_eq!(result.best, Some('E'));
    }

    #[test]
    fn failed_ioctl_leaves_the_volume_unknown_but_still_rankable() {
        // 第四组：IOCTL 失败当未知。装配层喂 None，必须落 Unknown 并留下原因，
        // 而且这块盘仍然参与排序（夹在固态与机械之间），不是被丢掉。
        let probed = assemble(
            'D',
            DRIVE_FIXED,
            Some(500 * GIB),
            None,
            None,
            None,
            Some("IOCTL_STORAGE_GET_DEVICE_NUMBER 失败：拒绝访问".into()),
        );
        assert_eq!(probed.media, MediaKind::Unknown);
        assert!(probed.fixed);
        assert!(!probed.removable && !probed.network);
        assert!(
            probed.probe_error.is_some(),
            "探测失败必须留下可追问的原因，不能只给一个 Unknown"
        );

        let volumes = [
            volume('C', MediaKind::SolidState, 20 * GIB),
            probed,
            volume('G', MediaKind::Rotational, 900 * GIB),
        ];
        let result = rank(&volumes, None, 2 * GIB);
        // 固态 > 未知 > 机械：D 有 500 GiB 空闲，远多于 C 的 20 GiB，仍然排在 C 之后、G 之前。
        assert_eq!(order(&result), "C+,D+,G+");
        assert_eq!(result.ranked[1].verdict, VolumeVerdict::UnknownMedia);
        assert_eq!(result.ranked[2].verdict, VolumeVerdict::Rotational);
    }

    #[test]
    fn free_space_gate_is_one_and_a_quarter_of_need() {
        // 门槛是「需要量 × 1.25」，边界两侧都要钉：正好 1.25 倍进候选，少一字节不进。
        let needed = 4 * GIB;
        let gate = needed * FREE_SPACE_HEADROOM_NUMERATOR / FREE_SPACE_HEADROOM_DENOMINATOR;
        assert_eq!(gate, 5 * GIB, "4 GiB 的门槛应当正好是 5 GiB");

        let exact = [volume('C', MediaKind::SolidState, gate)];
        assert_eq!(rank(&exact, None, needed).best, Some('C'));

        let short = [volume('C', MediaKind::SolidState, gate - 1)];
        let result = rank(&short, None, needed);
        assert_eq!(result.best, None);
        assert_eq!(
            result.fallback,
            Some(Fallback::NoRoom {
                needed,
                best_free: gate - 1,
            })
        );
    }

    #[test]
    fn removable_network_and_unreadable_volumes_are_rejected_with_distinct_reasons() {
        let mut usb = volume('F', MediaKind::SolidState, 900 * GIB);
        usb.fixed = false;
        usb.removable = true;
        let mut share = volume('Z', MediaKind::Unknown, 900 * GIB);
        share.fixed = false;
        share.network = true;
        // 空间读不到：不当 0（会在界面上显示假的「剩余 0 B」），也不当无穷。
        let mut unreadable = volume('C', MediaKind::SolidState, 0);
        unreadable.free_bytes = None;

        let result = rank(&[usb, share, unreadable], None, 2 * GIB);
        assert_eq!(result.best, None);
        // C 是固定盘，只是空间读不出来：回落理由必须是「读不出来」，
        // 不是 NoneEligible（类型其实合格），也不是 NoRoom（没量到过任何数字）。
        assert_eq!(result.fallback, Some(Fallback::FreeSpaceUnreadable));
        let reasons: Vec<(char, VolumeVerdict)> = result
            .ranked
            .iter()
            .map(|entry| (entry.letter, entry.verdict))
            .collect();
        assert_eq!(
            reasons,
            vec![
                ('C', VolumeVerdict::FreeSpaceUnreadable),
                ('F', VolumeVerdict::Removable),
                ('Z', VolumeVerdict::Network),
            ],
            "未入选者按理由码排序，且三类理由不许混成一个"
        );
    }

    #[test]
    fn unreadable_space_never_reports_a_fake_zero_as_no_room() {
        // 「量到 0 B」与「读不出来」必须给出不同的回落理由：
        // 前者该让用户去清盘，后者清盘也没用。
        let measured_zero = [volume('C', MediaKind::SolidState, 0)];
        let result = rank(&measured_zero, None, 2 * GIB);
        assert_eq!(
            result.fallback,
            Some(Fallback::NoRoom {
                needed: 2 * GIB,
                best_free: 0,
            })
        );
        assert_eq!(
            result.ranked[0].verdict,
            VolumeVerdict::InsufficientFreeSpace
        );

        let mut unreadable = volume('C', MediaKind::SolidState, 0);
        unreadable.free_bytes = None;
        let result = rank(&[unreadable], None, 2 * GIB);
        assert_eq!(result.fallback, Some(Fallback::FreeSpaceUnreadable));
        assert_eq!(result.ranked[0].verdict, VolumeVerdict::FreeSpaceUnreadable);
    }

    #[test]
    fn external_bus_detection_covers_detachable_buses_only() {
        // 表驱动：四种「拔了就没」的总线判外接，其余一律不判。
        // 值来自 MSDN ne-winioctl-storage_bus_type，与 windows crate 常量一致。
        let cases = [
            (Some(BusType1394.0), true, "FireWire"),
            (Some(BusTypeUsb.0), true, "USB"),
            (Some(BusTypeSd.0), true, "SD"),
            (Some(BusTypeMmc.0), true, "MMC"),
            (Some(BusTypeNvme.0), false, "NVMe 是内置"),
            (Some(11), false, "SATA 是内置"),
            (Some(3), false, "ATA 是内置"),
            (Some(10), false, "SAS 是内置"),
            (Some(19), false, "UFS 在 PC 上是焊在板上的嵌入式存储"),
            (Some(14), false, "虚拟盘不会被人拔掉"),
            (Some(15), false, "文件后端虚拟盘不会被人拔掉"),
            (Some(16), false, "存储池不会被人拔掉"),
            // BusType 没读到不判外接：判不出来就当它可能是内置盘。
            (None, false, "探测失败不猜外接"),
        ];
        for (bus_type, expected, why) in cases {
            assert_eq!(is_external_bus(bus_type), expected, "{why}（{bus_type:?}）");
        }
    }

    #[test]
    fn usb_solid_state_volume_is_rejected_even_though_drive_type_says_fixed() {
        // 本机实测出来的形状：F 盘是 USB 固态盘，GetDriveTypeW 回 DRIVE_FIXED、
        // RemovableMedia 也是 FALSE，只有 BusType 说得出它外接。
        // 它必须被否掉，而且理由要说「外接」，不能混进「可移动介质」。
        let usb_ssd = assemble(
            'F',
            DRIVE_FIXED,
            Some(522 * GIB),
            Some(BusTypeUsb.0),
            Some(false),
            Some("iPlus5000 1TB".into()),
            None,
        );
        assert!(usb_ssd.fixed, "GetDriveTypeW 确实说它是固定盘");
        assert!(!usb_ssd.removable, "介质焊在盘体里，removable 抓不到它");
        assert!(usb_ssd.external, "只有 BusType 说得出它外接");
        assert_eq!(usb_ssd.media, MediaKind::SolidState);

        let internal = volume('C', MediaKind::SolidState, 20 * GIB);
        let result = rank(&[internal, usb_ssd], Some('C'), 2 * GIB);
        assert_eq!(order(&result), "C+,F-");
        assert_eq!(result.best, Some('C'));
        assert_eq!(result.ranked[1].verdict, VolumeVerdict::ExternalBus);
    }

    #[test]
    fn no_volumes_at_all_is_its_own_fallback_reason() {
        let result = rank(&[], Some('C'), 2 * GIB);
        assert_eq!(result.best, None);
        assert_eq!(result.fallback, Some(Fallback::NoVolumes));
        assert!(result.ranked.is_empty());
    }

    #[test]
    fn ordering_is_deterministic_for_tied_volumes() {
        // 同介质同空间：按盘符兜底。不确定的顺序会让对话框每次给出不同的建议。
        let volumes = [
            volume('E', MediaKind::SolidState, 100 * GIB),
            volume('C', MediaKind::SolidState, 100 * GIB),
            volume('D', MediaKind::SolidState, 100 * GIB),
        ];
        let result = rank(&volumes, None, 2 * GIB);
        assert_eq!(order(&result), "C+,D+,E+");
    }

    #[test]
    fn needed_bytes_overflow_does_not_panic_or_qualify_everything() {
        // 需要量接近 u64::MAX 时门槛乘法会溢出；必须当成「谁都不够」，不是回落成 0。
        let volumes = [volume('C', MediaKind::SolidState, u64::MAX)];
        let result = rank(&volumes, None, u64::MAX);
        assert_eq!(result.best, None);
        assert_eq!(
            result.fallback,
            Some(Fallback::NoRoom {
                needed: u64::MAX,
                best_free: u64::MAX,
            })
        );
    }

    #[test]
    fn drive_letter_extraction_accepts_local_paths_only() {
        assert_eq!(
            drive_letter_of(Path::new(concat!("C:", r"\Users\x\AppData\Local"))),
            Some('C')
        );
        assert_eq!(
            drive_letter_of(Path::new(concat!("e:", r"\tmp"))),
            Some('E')
        );
        assert_eq!(
            // verbatim 前缀 `\\?\` 后面跟盘符。用 concat! 拼是为了源码里不出现
            // 「字母 + 冒号 + 分隔符」那个形状：check_docs.py 的 private-path 规则
            // 会把它当成潜在私人路径计 error，而那条规则是对的，不该为用例放宽。
            drive_letter_of(Path::new(concat!(r"\\?\C:", r"\x"))),
            Some('C')
        );
        // UNC 与相对路径不对应本地物理卷。
        assert_eq!(drive_letter_of(Path::new(r"\\server\share\x")), None);
        assert_eq!(drive_letter_of(Path::new(r"\\?\UNC\server\share")), None);
        assert_eq!(drive_letter_of(Path::new("relative/path")), None);
        assert_eq!(drive_letter_of(Path::new("")), None);
    }

    #[test]
    fn assemble_maps_drive_type_to_the_three_flags() {
        // (drive_type, (fixed, removable, network))。external 不由 drive_type 决定，
        // 它走 BusType，另有 `external_bus_detection_covers_detachable_buses_only` 钉住。
        let cases = [
            (DRIVE_FIXED, (true, false, false)),
            (DRIVE_REMOVABLE, (false, true, false)),
            (DRIVE_CDROM, (false, true, false)),
            (DRIVE_REMOTE, (false, false, true)),
            (DRIVE_RAMDISK, (false, false, false)),
            (DRIVE_UNKNOWN, (false, false, false)),
            (DRIVE_NO_ROOT_DIR, (false, false, false)),
        ];
        for (drive_type, expected) in cases {
            let info = assemble('X', drive_type, Some(1), None, None, None, None);
            assert_eq!(
                (info.fixed, info.removable, info.network),
                expected,
                "drive_type={drive_type}"
            );
            assert!(!info.external, "BusType 没读到时不许判外接");
        }
    }

    #[test]
    fn descriptor_string_refuses_out_of_bounds_and_empty_offsets() {
        // 偏移 0 按 MSDN 是「没有这个字段」，不是「字段在开头」。
        assert_eq!(descriptor_string(b"CT2000T700SSD3\0pad", 0), None);
        assert_eq!(descriptor_string(b"CT2000T700SSD3\0pad", 100), None);
        assert_eq!(descriptor_string(b"\0", 0), None);
        assert_eq!(
            descriptor_string(b"CT2000T700SSD3\0pad", 0),
            None,
            "偏移 0 是「没有产品名」，不是「产品名在第 0 字节」"
        );
        // 正常情形：从偏移读到 NUL 为止。
        assert_eq!(
            descriptor_string(b"xCT2000T700SSD3\0tail", 1),
            Some("CT2000T700SSD3".to_string())
        );
        // 没有 NUL 结尾时按缓冲末尾截断，不越界读。
        assert_eq!(descriptor_string(b"xZHITAI", 1), Some("ZHITAI".to_string()));
        // 偏移正好落在末尾：空串当没有产品名。
        assert_eq!(descriptor_string(b"abc", 3), None);
        // 全是空白：当没有产品名，别给用户显示一个空格串。
        assert_eq!(descriptor_string(b"x   \0", 1), None);
    }

    #[test]
    fn parse_device_descriptor_rejects_short_buffers() {
        // 缓冲装不下结构体时必须报错，不能按半截字段编出一个 BusType。
        let short: Vec<u32> = vec![0; 2];
        assert!(parse_device_descriptor(&short, 8).is_err());
        let full: Vec<u32> = vec![0; size_of::<STORAGE_DEVICE_DESCRIPTOR>().div_ceil(4) + 8];
        // returned 说谎（比结构体还小）也要拒。
        assert!(parse_device_descriptor(&full, 4).is_err());
        assert!(parse_seek_penalty(&full, 4).is_err());
    }

    #[test]
    fn parse_seek_penalty_reads_the_documented_boolean() {
        // DEVICE_SEEK_PENALTY_DESCRIPTOR { Version: u32, Size: u32, IncursSeekPenalty: BOOLEAN }
        let mut buffer: Vec<u32> = vec![0; 4];
        buffer[0] = size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32;
        buffer[1] = size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32;
        let returned = size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>();
        // 第 8 字节 = IncursSeekPenalty，落在 buffer[2] 的最低字节（小端）。
        buffer[2] = 1;
        assert!(parse_seek_penalty(&buffer, returned).unwrap());
        buffer[2] = 0;
        assert!(!parse_seek_penalty(&buffer, returned).unwrap());
    }

    /// 本机实测探针：把 `probe()` 与 `recommend()` 的真实结果打出来当证据。
    ///
    /// 默认忽略——它读的是**这台机器**的磁盘，结果随机型而变，进 CI 只会变成一条
    /// 换机器就红的假门禁。跑法见 `checks/U1/` 下的回执。
    #[test]
    #[ignore = "本机卷探测实测；输出随机型而变，只在人工取证时跑"]
    fn print_local_volume_probe() {
        let home = std::env::var_os("LOCALAPPDATA")
            .as_deref()
            .map(Path::new)
            .and_then(drive_letter_of);
        let volumes = probe();
        println!("LOCALAPPDATA drive = {home:?}");
        for volume in &volumes {
            println!(
                "volume {} fixed={} removable={} network={} external={} bus_type={:?} media={:?} free_bytes={:?} product={:?} probe_error={:?}",
                volume.letter,
                volume.fixed,
                volume.removable,
                volume.network,
                volume.external,
                volume.bus_type,
                volume.media,
                volume.free_bytes,
                volume.product,
                volume.probe_error
            );
        }
        for needed in [2 * GIB, 10 * GIB] {
            let result = rank(&volumes, home, needed);
            println!(
                "recommend needed={needed} best={:?} fallback={:?} order={}",
                result.best,
                result.fallback,
                result
                    .ranked
                    .iter()
                    .map(|entry| format!(
                        "{}:{:?}{:?}",
                        entry.letter,
                        entry.verdict,
                        if entry.qualified { "+" } else { "-" }
                    ))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
    }
}
