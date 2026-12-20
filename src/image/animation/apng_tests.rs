//! APNG 动画的确定性回归与显式测量。
//!
//! 夹具**全部在测试内生成**（`apng_fixture`），`tests/fixtures/` 里不会多出一个 `.apng`：
//! APNG 的位流就是 zlib + 块结构，仓库依赖的 `png` crate 自己能确定性地写出来，再引一条外部
//! 生成路径只会造出第二个真相源（这与 `make_webp.py` 的存在理由不同，理由写在 `apng_fixture` 头部）。
//! 期望像素表**全部按夹具的构造过程手写**（见 `oracle`），一个字符一个像素，不从被测合成器反推。

use super::apng;
use super::apng_fixture;
use super::tests::{next, stop, wait_state};
use super::webp_tests::{hex, sha256};
use super::*;
use crate::image::ImageBudget;
use crate::image::gif_tests::Directory;
use std::path::PathBuf;

/// 预乘 PBGRA 期望常量。`raw()` 里的源像素是直通 RGBA，PNG 存的就是直通值，
/// 两者通道顺序与 alpha 语义都不同——半透明那格（`M`）必须按预乘算，见下方推导。
const R: [u8; 4] = [0, 0, 255, 255];
const G: [u8; 4] = [0, 255, 0, 255];
const B: [u8; 4] = [255, 0, 0, 255];
const Y: [u8; 4] = [0, 255, 255, 255];
/// 全透明黑。APNG 的 DISPOSE_OP_BACKGROUND 写的就是这个值，与 bKGD 无关。
const K: [u8; 4] = [0, 0, 0, 0];
/// 半透明绿的叠合结果。源 `h` 是直通 (0,255,0,128)，预乘后 PBGRA = [0,128,0,128]；
/// source-over 的逐通道算法是 `out = src + (dst × (255 - src.a) + 127) / 255`，这里 keep = 127。
/// 叠在不透明红 `[0,0,255,255]` 上：B = 0 + (255×127+127)/255 = 127，G = 128 + 0 = 128，
/// R = 0 + 0 = 0，A = 128 + 127 = 255 → `M` = [0,128,127,255]。
const M: [u8; 4] = [0, 128, 127, 255];
/// 同一个 `h` 叠在不透明蓝 `[255,0,0,255]` 上：B = 0 + 127 = 127，G = 128，R = 0，A = 255
/// → `P` = [127,128,0,255]。
const P: [u8; 4] = [127, 128, 0, 255];
/// `opaque-background` 夹具的 bKGD（RGB 10,20,30）换算成 PBGRA，仅作记录用。
const N: [u8; 4] = [30, 20, 10, 255];

/// 手写期望表：一行字符串一个画布行，一个字符一个像素，与 `fixture::oracle()` 同一惯例。
pub(crate) fn oracle(rows: &[&str]) -> Vec<u8> {
    rows.iter()
        .flat_map(|row| row.chars())
        .flat_map(|c| match c {
            'R' => R,
            'G' => G,
            'B' => B,
            'Y' => Y,
            'k' => K,
            'M' => M,
            'P' => P,
            'N' => N,
            other => panic!("期望表里出现未知字符 {other}"),
        })
        .collect()
}

fn letter(pixel: &[u8]) -> char {
    for (color, mark) in [
        (R, 'R'),
        (G, 'G'),
        (B, 'B'),
        (Y, 'Y'),
        (K, 'k'),
        (M, 'M'),
        (P, 'P'),
        (N, 'N'),
    ] {
        if pixel == &color[..] {
            return mark;
        }
    }
    '?'
}

/// 只在断言消息里调用：把整幅画布打成 `行/行` 形式，方便定位是哪一个像素错。
fn grid(pixels: &[u8], width: u32) -> String {
    pixels
        .chunks_exact(4 * width as usize)
        .map(|row| {
            row.as_chunks::<4>()
                .0
                .iter()
                // `as_chunks` 交出的是 `&[u8; 4]`，在调用点上按未尺寸强制转成 `&[u8]`。
                .map(|pixel| letter(pixel))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// 夹具名 → (字节数, SHA-256)。对象是**测试内生成**的字节，不是磁盘上的提交文件；
/// 与 `apng_fixture::NAMES` 互为全集由覆盖用例钉住，`png` crate 换了压缩实现会让这里变红。
const GENERATED: [(&str, u64, &str); 30] = [
    (
        "idat-frame0",
        294,
        "1e6474fd1b43e6b177610510dc4b560ede9d9686496e187cfa53ae48ee661b0c",
    ),
    (
        "separate-default",
        262,
        "8716cb8d0e1193486a9ea7064324454deae31c8340515beeb06a55401a1b57d7",
    ),
    (
        "dispose-previous",
        346,
        "2e364c7a3332cdaaf91a9e8decaec5bbc71e06390ef885b360cb091071a21fd6",
    ),
    (
        "first-previous",
        239,
        "9fb1cd69522aae16272a30885862e309f9335826aaf29b80678ffea9adb28513",
    ),
    (
        "single-frame",
        137,
        "5bd89f3ee4b21a2a4b2b56a6365b3b8e41e0691823fe35b90f98e0f2937f23d4",
    ),
    // loop-0 与 idat-frame0 摘要相同：同一份帧内容，只有 acTL 的 num_plays 不同（这里同为 0）。
    (
        "loop-0",
        294,
        "1e6474fd1b43e6b177610510dc4b560ede9d9686496e187cfa53ae48ee661b0c",
    ),
    (
        "loop-1",
        294,
        "a0dc4525de16607b8c2e6168aa5bf253af63fe052544a0c6d116c349b90af3de",
    ),
    (
        "loop-2",
        294,
        "0313ce2f18bd152683a0ca6a75d9a998070657445c826727d014be23b43030e4",
    ),
    (
        "loop-70000",
        294,
        "87dc90a48053cb67f48aa61f3a49dcb5e49620a8f27f65b12229aea8111784b8",
    ),
    (
        "delays",
        351,
        "26533c6fa8a6de13bb58a1e478cbd1ae06c799662fc7af90652baf58e97f4530",
    ),
    (
        "blend-alpha",
        282,
        "9f6b6ad1dd3a8111b3405548009a25bc679a56697f0a18cc5edc929716da2400",
    ),
    (
        "opaque-background",
        292,
        "7bcb7ab1f034f9cac92c9ad15af2d3bdbffcc8968960012e880717631832a04d",
    ),
    (
        "grayscale-frames",
        279,
        "b95cc54519bd27e11e9d2ea5a4ad8abc121eeb053cb441b6c665ac058602b2b4",
    ),
    (
        "indexed-frames",
        326,
        "a784f19a922b5a173276a3d491286e0ed661b794e325d7448968f51b0de8e4ed",
    ),
    (
        "depth16-frames",
        288,
        "6fdcca16d5a2a5f348feea7be6cda44b76de7f111188f379f2de19da2e79dbf0",
    ),
    (
        "large-rectangles",
        975,
        "4db2569da0570135d34a681398204915113106ad35894e8ff9b7e9f17f01fcff",
    ),
    (
        "medium",
        72_094,
        "f8827a48f7a0c38aaef143c37a42519fcf6552e5e5e9bfd021a5e289ef74afad",
    ),
    (
        "medium-previous",
        72_094,
        "4d532545f87a3cf43c78279054ac1d4d08528d9d317fdb023606417cfbd6c716",
    ),
    (
        "large",
        42_689,
        "012d0fd04ece2a87f95c8aa09bf9f9f4fd06810693e749496b9558e5b9aff6be",
    ),
    (
        "bad-actl-after-idat",
        294,
        "2ddfb75754f14a8796f722e57ca6d1d8a98676f565a7c3dbb0aff2668131da75",
    ),
    (
        "bad-frames-mismatch",
        294,
        "2783b174207c30bf9282fb8ceccc125ca3d9aea299f5bc3e8856089979c211e2",
    ),
    (
        "bad-seq-gap",
        294,
        "290a1c05c69486707c686dedecf51f8ea0418569d6fb41278ef3a9877aeecf44",
    ),
    (
        "bad-rect-oob",
        294,
        "3ef43a7e053ef67570d0f2d670a77d24307cdcb255bc6eb96d9b4285590848bd",
    ),
    (
        "bad-num-frames-zero",
        294,
        "8a56458e38af7b56fca0ebba2c3eb6123ee1ae00a0d860bf96852935883ff268",
    ),
    (
        "bad-num-frames-huge",
        294,
        "a03ef7377a7a935f2d84619028e4e3fb4efe3992a294737174f91c3120189948",
    ),
    (
        "bad-num-plays-huge",
        294,
        "c7635aceb7735b4558895841d0d7b6e700ea384ccd7a124141da6bc07092e36f",
    ),
    (
        "interlaced",
        294,
        "9eaa6e0e86d159d40be22408c74be6799b40787897a0a14ab82474f3e8327903",
    ),
    (
        "text-between-fdat",
        358,
        "ba8f88f241cc50f5f373fbf5a65a27bbd125d787f8b9b023654ede758605bad6",
    ),
    (
        "text-after-fctl",
        326,
        "16a72e784c75d5ed3ea1e144f2efa900a2a74356632a3415c1fb60662dbdad78",
    ),
    (
        "dropped-fctl",
        217,
        "8fe041f8721232d25f29c458cb591684ac945f6426e75ea545240f89d6191cd0",
    ),
];

#[test]
fn apng_generated_table_covers_every_fixture() {
    // 与 `webp_fixture_table_covers_every_committed_webp` 同一形状，但对象是生成器的名字集合：
    // 清单与生成器互为全集，漏钉一条就是红灯，不等后来的人恰好去比两张表。
    let pinned: std::collections::BTreeSet<&str> =
        GENERATED.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(pinned.len(), GENERATED.len(), "GENERATED 里有重名夹具");
    let declared: std::collections::BTreeSet<&str> = apng_fixture::NAMES.into_iter().collect();
    let missing: Vec<&str> = declared
        .iter()
        .copied()
        .filter(|n| !pinned.contains(n))
        .collect();
    assert!(
        missing.is_empty(),
        "生成器会造但这些字节没进清单的夹具 {missing:?}：请补进 GENERATED"
    );
    let stale: Vec<&str> = pinned
        .iter()
        .copied()
        .filter(|n| !declared.contains(n))
        .collect();
    assert!(
        stale.is_empty(),
        "GENERATED 钉了生成器不认识的夹具 {stale:?}"
    );
}

#[test]
fn apng_fixtures_are_deterministic_and_pinned() {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN apng_fixtures_are_deterministic_and_pinned\n",
    );
    // 同一段生成代码跑两次必须逐字节相同，再拿字节数与 SHA-256 钉住每条夹具。
    for (name, bytes, digest) in GENERATED {
        let first =
            apng_fixture::bytes(name).unwrap_or_else(|error| panic!("{name} 生成失败：{error:#}"));
        let second = apng_fixture::bytes(name).expect("第二次生成不应失败");
        assert_eq!(
            first, second,
            "{name} 不是确定性生成的：同一份代码两次产出不同字节"
        );
        assert_eq!(first.len() as u64, bytes, "{name} 字节数与清单不符");
        assert!(
            !digest.is_empty(),
            "{name} 的 SHA-256 还没进清单，钉不住字节"
        );
        assert_eq!(
            hex(&sha256(&first)),
            digest,
            "{name} 内容已漂移：`png` 依赖或生成代码变过，请复核期望表与用例"
        );
    }
}

#[test]
fn apng_materialized_fixture_names_match_the_manifest() -> Result<()> {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"BEGIN apng_materialized_fixture_names_match_the_manifest\n",
    );
    // 探针落盘路径的自检：目录里的文件名必须全部来自清单，且清单里每条都能落盘。
    let dir = Directory::new()?;
    for (name, _, _) in GENERATED {
        let path = dir.0.join(format!("{name}.apng"));
        apng_fixture::write(&path, name)?;
    }
    let mut on_disk: Vec<String> = std::fs::read_dir(&dir.0)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".apng"))
        .collect();
    on_disk.sort();
    let mut expected: Vec<String> = GENERATED
        .iter()
        .map(|(name, _, _)| format!("{name}.apng"))
        .collect();
    expected.sort();
    assert_eq!(
        on_disk, expected,
        "落盘的夹具集合与清单不符（清单顺序即期望顺序）"
    );
    Ok(())
}

/// 顺序消费一整个 Session。每帧校验完就释放：帧本身持有 Credit，同时抓多帧会让生产者卡在
/// 额度上，那就不是被测流水线的行为了（与 `webp_tests::play` 同一判据）。
fn play(
    worker: &mut AnimationWorker,
    path: PathBuf,
    passes: u32,
    background: RestoreBackground,
    frames: u32,
    mut check: impl FnMut(u32, &FrameOutput),
) -> Result<u32> {
    let key = worker.start(Request {
        path,
        selection_generation: 1,
        passes: std::num::NonZeroU32::new(passes),
        background,
    })?;
    let mut produced = 0;
    let mut queued_peak = 0;
    loop {
        let frame = next(worker, key)?;
        check(produced, &frame);
        produced += 1;
        drop(frame);
        queued_peak = queued_peak.max(worker.snapshot().queued);
        assert!(queued_peak <= 2, "队列深度不得超过两份 Credit");
        if produced >= frames * passes {
            break;
        }
    }
    wait_state(worker, |s| s.phase == Phase::Completed);
    Ok(produced)
}

fn fixture(dir: &Directory, name: &str) -> Result<PathBuf> {
    let path = dir.0.join(format!("{name}.apng"));
    apng_fixture::write(&path, name)?;
    Ok(path)
}

/// 每条输出都必须带 APNG 自己的标签、整幅画布长度与正确的轮次号。
fn expect_frame(
    ordinal: u32,
    frame: &FrameOutput,
    width: u32,
    height: u32,
    frames: u32,
    rows: &[&str],
) {
    assert_eq!(
        frame.metadata.source.content,
        crate::image::ImageContent::ApngAnimationV1,
        "APNG 帧必须带自己的内容标签"
    );
    assert_eq!(
        frame.pixels(),
        &oracle(rows)[..],
        "ordinal={ordinal} 画布={}，期望 {}",
        grid(frame.pixels(), width),
        rows.join("|"),
    );
    assert_eq!(
        frame.pixels().len(),
        (width * height * 4) as usize,
        "每帧必须是整幅画布"
    );
    assert_eq!(frame.frame_index, ordinal % frames, "帧序号与轮内下标不符");
    assert_eq!(frame.pass, ordinal / frames, "轮次不符");
    assert_eq!(frame.ordinal, u64::from(ordinal), "ordinal 必须连续");
}

#[test]
fn apng_idat_is_first_frame_and_disposes_to_transparent_black() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "idat-frame0")?;
    // Table 3：IDAT 之前有 fcTL ⇒ IDAT 就是第 0 帧，帧数 == acTL.num_frames。
    let info = apng::poster_info(&path).context("IDAT 即第 0 帧的排布应被识别为动画")?;
    assert_eq!((info.size, info.frames), ([4u32, 3u32], 3));
    assert!(info.idat_is_first_frame, "fcTL 在 IDAT 之前");
    assert_eq!(info.poster_delay_cs, Some(10));
    assert!(info.table.is_empty(), "轻量探测不建帧表");
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let produced = play(
        &mut worker,
        path.clone(),
        2,
        RestoreBackground::Transparent,
        3,
        |ordinal, frame| match ordinal {
            0 | 3 => expect_frame(ordinal, frame, 4, 3, 3, &["RRRR", "RRRR", "RRRR"]),
            1 | 4 => expect_frame(ordinal, frame, 4, 3, 3, &["RGGR", "RGGR", "RRRR"]),
            2 | 5 => expect_frame(ordinal, frame, 4, 3, 3, &["RkkR", "BBBR", "BYBR"]),
            other => panic!("不该产出第 {other} 帧"),
        },
    )?;
    assert_eq!(produced, 6);
    // 延迟：den=0 即百分秒；三条都来自夹具的 num 字段。
    let mut decoder = apng::Decoder::open(&path, &pool, &|| true)?;
    assert_eq!(decoder.metadata.raw_loop, Some(0));
    assert_eq!(
        decoder.metadata.worst_pixels,
        3 * 4 * 3 * 4 + 4 * 3 * 4,
        "无 PREVIOUS 帧时 max_restore 计 0"
    );
    for index in 0..3 {
        let layer = decoder.frame(index, &pool, &|| true)?;
        let at = index as usize;
        assert_eq!(layer.delay_cs, [10, 20, 15][at]);
        assert!(!layer.over, "三条帧都写 blend_op=0（SOURCE）");
        assert_eq!(layer.dispose, [0u8, 1, 0][at]);
    }
    stop(&mut worker)?;
    assert_eq!(worker.snapshot().credits, 0);
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

/// Table 4 的默认图**不是**动画帧（规范 §4.9.1："Otherwise, the static image is not part of
/// the animation."），所以发布的帧数就等于 acTL 声明的 fcTL 个数。
///
/// 这条判据是本轮由参考合成器交叉核对撞出来的（异厂商审阅 B2）：第一版实现把 `png` crate 多交回
/// 的那张默认图当成第 0 帧发布，于是每一轮播放都会先闪一下默认图（默认图与第 0 帧不同的文件上
/// 肉眼可见），且 `Metadata.frames` 比 acTL 多一个，轮次算术跟着偏。
/// 静态首帧仍然显示默认图，但那走的是 WIC 的 PNG 路径（`apng_static_path_shows_the_default_image…`），
/// 两件事互不依赖。
#[test]
fn apng_separate_default_image_is_not_an_animation_frame() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "separate-default")?;
    let info = apng::poster_info(&path).context("IDAT 不入序列的排布应被识别为动画")?;
    assert_eq!(
        (info.size, info.frames),
        ([4u32, 3u32], 2),
        "Table 4 的发布帧数必须等于 acTL 的 num_frames，默认图不占名额"
    );
    assert!(!info.idat_is_first_frame);
    assert_eq!(info.declared_frames, 2, "acTL 只数受 fcTL 控制的帧");
    // poster 元数据描述的仍是那张默认图：它没有 fcTL，所以时长 0（下限归播放时钟）。
    assert_eq!(info.poster_delay_cs, Some(0));
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path,
        1,
        RestoreBackground::Transparent,
        2,
        |ordinal, frame| match ordinal {
            // 第 0 帧就是第一个 fcTL 那帧（整幅红），默认图（黄）不得出现在任何发布帧上。
            0 => expect_frame(ordinal, frame, 4, 3, 2, &["RRRR", "RRRR", "RRRR"]),
            1 => expect_frame(ordinal, frame, 4, 3, 2, &["RRRR", "RRGG", "RRGG"]),
            other => panic!("不该产出第 {other} 帧"),
        },
    )?;
    assert_eq!(
        worker.snapshot().metadata.map(|m| m.raw_loop),
        Some(Some(2))
    );
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn apng_dispose_previous_restores_the_region_only() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "dispose-previous")?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path.clone(),
        1,
        RestoreBackground::Transparent,
        4,
        |ordinal, frame| match ordinal {
            0 => expect_frame(ordinal, frame, 4, 2, 4, &["RRRR", "RRRR"]),
            1 => expect_frame(ordinal, frame, 4, 2, 4, &["RGGR", "RGGR"]),
            2 => expect_frame(ordinal, frame, 4, 2, 4, &["RRRR", "BBBR"]),
            // OVER 叠合之后再回退：presented 的一帧里被叠的两个像素是 `M`/`P`，
            // 它之后的恢复必须把底下的红与蓝原样拿回来。
            3 => expect_frame(ordinal, frame, 4, 2, 4, &["RMMR", "BPPR"]),
            other => panic!("不该产出第 {other} 帧"),
        },
    )?;
    // 存在 DISPOSE_OP_PREVIOUS 帧 ⇒ 恢复快照按一整幅画布进预算：
    // 3×canvas(96) + max_patch(32) + max_restore(32) = 160，画布本身 4×2×4 = 32 字节。
    let worst = worker.snapshot().metadata.map(|m| m.worst_pixels).unwrap();
    assert_eq!(worst, 32 * 5, "3×canvas + max_patch + max_restore");
    // 后退到第 1 帧也要走同一条恢复链：新控制器上 seek 会带着 start=1 起播，
    // 第 0 帧只合成不发布，画布状态必须与顺序解码的第 1 帧逐像素相同。
    stop(&mut worker)?;
    let mut worker = AnimationWorker::new(pool.clone());
    let key = worker.seek(
        Request {
            path,
            selection_generation: 1,
            passes: std::num::NonZeroU32::new(1),
            background: RestoreBackground::Transparent,
        },
        1,
    )?;
    let frame = next(&worker, key)?;
    assert_eq!(frame.frame_index, 1);
    assert_eq!(frame.ordinal, 1);
    assert_eq!(frame.pixels(), &oracle(&["RGGR", "RGGR"])[..]);
    drop(frame);
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0, "失败或结束后都不留像素");
    Ok(())
}

#[test]
fn apng_first_fctl_with_previous_disposes_to_background() -> Result<()> {
    let dir = Directory::new()?;
    // Table 4 + 首个 fcTL 写 DISPOSE_OP_PREVIOUS：默认图那帧不受 fcTL 控制，所以"该帧绘制之前"
    // 的快照根本没有——按决策当 BACKGROUND 处理，也就是清成全透明黑，而不是回退到默认图。
    // 这条夹具刻意用 Table 4：在 Table 3 里首帧的"绘制之前"就是全零画布，两种读法结果相同，
    // 断言区分不出实现走的是哪条路。
    let path = fixture(&dir, "first-previous")?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path.clone(),
        1,
        RestoreBackground::Transparent,
        2,
        |ordinal, frame| match ordinal {
            // 动画第 0 帧 = 第一个 fcTL 那帧（红）。默认图（黄）不是动画帧，不得出现在任何发布帧上。
            // 首个受控帧写 PREVIOUS：它"绘制之前"没有快照 ⇒ 按决策当 BACKGROUND 处理。
            0 => expect_frame(ordinal, frame, 4, 2, 2, &["RRRR", "RRRR"]),
            // 它之后的恢复必须是**全透明黑**，既不是黄色（默认图）也不是红色（上一帧）。
            1 => expect_frame(ordinal, frame, 4, 2, 2, &["GGkk", "GGkk"]),
            other => panic!("不该产出第 {other} 帧"),
        },
    )?;
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn apng_dispose_background_ignores_the_file_background() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "opaque-background")?;
    // 同一份字节在两种 RestoreBackground 下必须逐像素相同：APNG 的 BACKGROUND 是
    // "全透明黑"，不吃 CanvasBackground::pixel()，也不吃 bKGD。GIF 的 disposal 2 在同样两种
    // 模式下会分别得到 [0,0,0,0] 与文件底色，这里正是与它相反的那一格。
    for mode in [
        RestoreBackground::Transparent,
        RestoreBackground::LogicalScreen,
    ] {
        let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
        let mut worker = AnimationWorker::new(pool.clone());
        play(
            &mut worker,
            path.clone(),
            1,
            mode,
            3,
            |ordinal, frame| match ordinal {
                0 => expect_frame(ordinal, frame, 4, 2, 3, &["RRRR", "RRRR"]),
                1 => expect_frame(ordinal, frame, 4, 2, 3, &["GGRR", "GGRR"]),
                2 => expect_frame(ordinal, frame, 4, 2, 3, &["kkBB", "kkBB"]),
                other => panic!("不该产出第 {other} 帧"),
            },
        )?;
        // bKGD 只作为文件自述的底色进元数据，不参与上面任何一次恢复。
        let metadata = worker.snapshot().metadata.context("缺少元数据")?;
        assert_eq!(metadata.logical_background, Some(N), "RGB 10,20,30 → PBGRA");
        stop(&mut worker)?;
        assert_eq!(pool.usage().total, 0, "{mode:?} 之后不留像素");
    }
    Ok(())
}

#[test]
fn apng_blend_op_source_is_the_default_and_over_blends() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "blend-alpha")?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path.clone(),
        1,
        RestoreBackground::Transparent,
        3,
        |ordinal, frame| match ordinal {
            // 第 1 帧 blend_op=OVER：alpha 128 的绿盖在红上得到 `M`，全透明的部分把底下的红留着。
            0 => expect_frame(ordinal, frame, 4, 2, 3, &["RRRR", "RRRR"]),
            1 => expect_frame(ordinal, frame, 4, 2, 3, &["MMRR", "MMRR"]),
            // 第 2 帧 blend_op=SOURCE：透明像素连底下的 `M` 一起擦掉——与 WebP 的默认方向相反。
            2 => expect_frame(ordinal, frame, 4, 2, 3, &["kRRR", "kRRR"]),
            other => panic!("不该产出第 {other} 帧"),
        },
    )?;
    let mut decoder = apng::Decoder::open(&path, &pool, &|| true)?;
    let ops: Result<Vec<(bool, u8)>> = (0..3)
        .map(|index| {
            decoder
                .frame(index, &pool, &|| true)
                .map(|layer| (layer.over, layer.dispose))
        })
        .collect();
    assert_eq!(
        ops?,
        vec![(false, 0), (true, 0), (false, 0)],
        "blend/dispose 必须逐帧按 fcTL 取值"
    );
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

/// 颜色类型 0（灰度）源：EXPAND+ALPHA 后是灰度+alpha（samples==2），`convert_into` 把灰度值
/// 复制到 RGB 三通道、alpha 取第二通道。bKGD 走 `logical_background` 的 gray 分支。
#[test]
fn apng_grayscale_source_expands_to_rgb_and_logical_background() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "grayscale-frames")?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    // 手算期望（PBGRA 预乘后）：灰度 R=255→[255,255,255,255]、G=100→[100,100,100,255]、
    // B=50→[50,50,50,255]、Y=200→[200,200,200,255]。
    let gray = |v: u8| [v, v, v, 255];
    let reference = [
        [gray(255), gray(255), gray(100), gray(100)].concat(),
        [gray(50), gray(50), gray(50), gray(50)].concat(),
        [gray(200), gray(200), gray(200), gray(200)].concat(),
    ];
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path.clone(),
        1,
        RestoreBackground::Transparent,
        3,
        |ordinal, frame| {
            assert_eq!(
                frame.pixels(),
                &reference[ordinal as usize][..],
                "灰度帧 ordinal={ordinal} 画布={}",
                grid(frame.pixels(), 2)
            );
        },
    )?;
    let metadata = worker.snapshot().metadata.context("缺少元数据")?;
    // bKGD 灰度 128 → PBGRA [128,128,128,255]。
    assert_eq!(metadata.logical_background, Some([128, 128, 128, 255]));
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

/// 颜色类型 3（索引色 + PLTE/tRNS）源：EXPAND 后是 RGBA（samples==4），tRNS 给透明索引 alpha。
/// bKGD 走 `logical_background` 的 indexed 分支（1 字节调色板索引）。
#[test]
fn apng_indexed_source_expands_through_plte_and_trns() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "indexed-frames")?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    // 调色板 [R, G, B, Y, 不透明绿, 透明黑]，tRNS 只给索引 5 一个 0。
    // 手算期望：R=[0,0,255,255] G=[0,255,0,255] B=[255,0,0,255] Y=[0,255,255,255] k=[0,0,0,0]。
    let reference = [
        oracle(&["RR", "GG"]),
        oracle(&["BB", "YY"]),
        oracle(&["kk", "kk"]),
    ];
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path.clone(),
        1,
        RestoreBackground::Transparent,
        3,
        |ordinal, frame| {
            assert_eq!(
                frame.pixels(),
                &reference[ordinal as usize][..],
                "索引帧 ordinal={ordinal} 画布={}",
                grid(frame.pixels(), 2)
            );
        },
    )?;
    let metadata = worker.snapshot().metadata.context("缺少元数据")?;
    // bKGD 索引 0（红色）→ PBGRA [0,0,255,255]。
    assert_eq!(metadata.logical_background, Some([0, 0, 255, 255]));
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

/// 16-bit 源（颜色类型 6，位深 16）：STRIP_16 降到 8-bit 后再 EXPAND 成 RGBA。
/// 半透明绿 h（alpha 128）必须走预乘，全透明 k 走全零。
#[test]
fn apng_16bit_source_strips_to_eight_and_premultiplies() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "depth16-frames")?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    // 手算期望（预乘 PBGRA）：三帧都是 SOURCE 覆盖，期望直接是直通像素的预乘。
    // h 是 alpha 128 的半透明绿 → 预乘 [0,128,0,128]。
    let reference = [
        oracle(&["RR", "GG"]),
        // h 直通 (0,255,0,128) 预乘 → [0,128,0,128]。
        [
            [0, 128, 0, 128],
            [0, 128, 0, 128],
            [255, 0, 0, 255],
            [255, 0, 0, 255],
        ]
        .concat(),
        oracle(&["kk", "kk"]),
    ];
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path.clone(),
        1,
        RestoreBackground::Transparent,
        3,
        |ordinal, frame| {
            assert_eq!(
                frame.pixels(),
                &reference[ordinal as usize][..],
                "16-bit 帧 ordinal={ordinal} 画布={}",
                grid(frame.pixels(), 2)
            );
        },
    )?;
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn apng_delays_follow_the_module_rule_not_webp_rounding() -> Result<()> {
    // 决策 4 的四档：den=0（num 即百分秒）、num=0、正常分数四舍五入、溢出夹到 u16::MAX。
    assert_eq!(apng::centiseconds(25, 0), 25, "den=0 按 100 处理");
    assert_eq!(apng::centiseconds(0, 0), 0, "num=0 记 0，下限交给播放时钟");
    assert_eq!(apng::centiseconds(0, 30), 0, "num=0 与分母无关");
    assert_eq!(
        apng::centiseconds(1, 3),
        33,
        "1/3 秒 → 33 百分秒（四舍五入）"
    );
    assert_eq!(
        apng::centiseconds(2, 3),
        67,
        "2/3 秒 → 67，不是向上取整的 67 之外的值"
    );
    assert_eq!(apng::centiseconds(1, 30), 3, "WebP 的向上取整会给出 4");
    assert_eq!(
        apng::centiseconds(1, 1000),
        0,
        "1 ms → 0.1 百分秒，四舍五入到 0"
    );
    assert_eq!(
        apng::centiseconds(65_535, 1),
        u16::MAX,
        "6 553 500 百分秒夹到上限"
    );
    assert_eq!(apng::centiseconds(65_535, 65_535), 100, "1 秒");
    let dir = Directory::new()?;
    let path = fixture(&dir, "delays")?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path.clone(),
        1,
        RestoreBackground::Transparent,
        4,
        |ordinal, frame| {
            assert_eq!(frame.delay_cs, [25, 0, 33, 65_535][ordinal as usize]);
        },
    )?;
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn apng_loop_count_is_u32_and_not_clamped() -> Result<()> {
    let dir = Directory::new()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    for (name, expected) in [
        ("loop-0", Some(0u32)),
        ("loop-1", Some(1)),
        ("loop-2", Some(2)),
        ("loop-70000", Some(70_000)),
    ] {
        let path = fixture(&dir, name)?;
        let mut worker = AnimationWorker::new(pool.clone());
        let frames = 3;
        let seen = std::cell::RefCell::new(None);
        play(
            &mut worker,
            path,
            1,
            RestoreBackground::Transparent,
            frames,
            |_, frame| {
                seen.replace(frame.metadata.raw_loop);
            },
        )?;
        assert_eq!(
            seen.into_inner(),
            expected,
            "{name}：acTL num_plays 必须原样进元数据（70000 不许夹成 65535）"
        );
        stop(&mut worker)?;
    }
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn apng_single_frame_container_and_static_png_stay_out() -> Result<()> {
    let dir = Directory::new()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    // 单帧 acTL：Session 能开，只交一帧，标签仍是 APNG（渲染侧靠 frames > 1 决定不起播）。
    let animated = fixture(&dir, "single-frame")?;
    let info = apng::poster_info(&animated).context("单帧 APNG 也是动画容器")?;
    assert_eq!(info.frames, 1);
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        animated,
        1,
        RestoreBackground::Transparent,
        1,
        |_, frame| {
            assert_eq!(
                frame.metadata.source.content,
                crate::image::ImageContent::ApngAnimationV1
            );
            assert_eq!(frame.delay_cs, 7);
        },
    )?;
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);

    // 静态 PNG 的三段式：结构探测为 None → 硬塞动画 Session 得到明确中文错误 →
    // 静态路径仍出单帧且标签 `Static`。
    let still = dir.0.join("plain.png");
    let mut encoder = png::Encoder::new(std::fs::File::create(&still)?, 2, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&[
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ])?;
    writer.finish()?;
    assert!(
        apng::poster_info(&still).is_none(),
        "不含 acTL 的 PNG 不该被判定为动画"
    );
    let mut worker = AnimationWorker::new(pool.clone());
    worker.start(Request {
        path: still.clone(),
        selection_generation: 1,
        passes: std::num::NonZeroU32::new(1),
        background: RestoreBackground::Transparent,
    })?;
    let failed = wait_state(&worker, |s| s.phase == Phase::Failed);
    let error = failed.error.clone().unwrap_or_default();
    assert!(error.contains("acTL"), "静态 PNG 的动画错误：{error}");
    stop(&mut worker)?;
    assert_eq!(pool.usage().animation, 0, "静态 PNG 失败后不留动画像素");
    assert_eq!(pool.usage().total, 0, "静态 PNG 失败后不留像素");
    let _com = crate::image::ComMta::initialize()?;
    let decoded = crate::image::gif_tests::decode(&still)?;
    assert_eq!(decoded.source.content, crate::image::ImageContent::Static);
    assert!(decoded.width > 0 && decoded.height > 0);
    assert!(
        decoded.animation_poster.is_none(),
        "静态 PNG 不带动画 poster 元数据"
    );
    Ok(())
}

#[test]
fn apng_static_path_shows_the_default_image_and_offers_a_poster() -> Result<()> {
    // 动画 Session 之前的那一步也得成立：`.apng` 的静态首帧由既有 WIC PNG 路径解出，
    // 本模块只额外提供 poster 元数据。这里钉的是"本机 WIC 不会因为 acTL/fcTL/fdAT 打不开
    // 这张 PNG"，以及 poster 元数据与 Session 元数据的帧数一致（渲染侧靠这条起播）。
    let _com = crate::image::ComMta::initialize()?;
    let dir = Directory::new()?;
    for (name, first) in [
        // Table 3：IDAT 就是第 0 帧，所以静态图上屏的内容与动画第 0 帧相同。
        ("idat-frame0", R),
        // Table 4：IDAT 是默认图（黄），动画第 0 帧才是红——静态首帧必须显示默认图。
        ("separate-default", Y),
    ] {
        let path = fixture(&dir, name)?;
        let decoded = crate::image::gif_tests::decode(&path)?;
        assert_eq!(decoded.source.content, crate::image::ImageContent::Static);
        assert_eq!([decoded.width, decoded.height], [4, 3], "画布尺寸来自 IHDR");
        let poster = decoded
            .animation_poster
            .context(".apng 应带 poster 元数据")?;
        let info = apng::poster_info(&path).context("结构探测应识别为动画")?;
        assert_eq!(
            poster.frames, info.frames,
            "poster 与 Session 的帧数必须一致"
        );
        assert_eq!(poster.delay_cs, info.poster_delay_cs.unwrap_or(0));
        assert_eq!(
            &decoded.pixels[..4],
            &first[..],
            "{name} 的静态首帧不是默认图"
        );
    }
    Ok(())
}

#[test]
fn apng_png_suffix_plays_both_default_image_layouts() -> Result<()> {
    let _com = crate::image::ComMta::initialize()?;
    let dir = Directory::new()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let mut previous = None;
    for (generation, (name, default, expected)) in [
        ("idat-frame0", R, &["RRRR", "RRRR", "RRRR"][..]),
        ("separate-default", Y, &["RRRR", "RRRR", "RRRR"][..]),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.0.join(format!("{name}.PNG"));
        apng_fixture::write(&path, name)?;
        let decoded = crate::image::gif_tests::decode(&path)?;
        let poster = decoded
            .animation_poster
            .context("PNG 应带动画 poster 元数据")?;
        assert_eq!(decoded.source.content, crate::image::ImageContent::Static);
        assert_eq!(&decoded.pixels[..4], &default);
        assert_eq!(decoded.pixels.len(), 4 * 3 * 4);
        let info = apng::poster_info(&path).context("应识别为动画")?;
        assert_eq!(poster.frames, info.frames);
        assert_eq!(poster.delay_cs, info.poster_delay_cs.unwrap_or(0));

        let key = worker.start(Request {
            path,
            selection_generation: generation as u64 + 1,
            passes: std::num::NonZeroU32::new(1),
            background: RestoreBackground::Transparent,
        })?;
        if let Some(old) = previous.replace(key) {
            assert!(worker.poll(old).1.is_none(), "换图后不能取出旧动画帧");
        }
        let first = next(&worker, key)?;
        assert_eq!(first.metadata.source.path, decoded.source.path);
        expect_frame(0, &first, 4, 3, poster.frames, expected);
        drop(first);
    }
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn corrupted_apng_animations_fail_in_plain_chinese_without_panicking() -> Result<()> {
    let dir = Directory::new()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let cases: Vec<(&str, &str)> = vec![
        ("bad-actl-after-idat", "acTL"),
        ("bad-frames-mismatch", "fcTL"),
        ("bad-seq-gap", "序列号"),
        ("bad-rect-oob", "越出画布"),
        ("bad-num-frames-zero", "num_frames"),
        ("bad-num-frames-huge", "num_frames"),
        ("bad-num-plays-huge", "num_plays"),
        ("interlaced", "隔行"),
        ("dropped-fctl", "fcTL"),
    ];
    for (name, needle) in cases {
        for extension in ["apng", "png"] {
            let path = dir.0.join(format!("{name}.{extension}"));
            apng_fixture::write(&path, name)?;
            assert!(apng::poster_info(&path).is_none());
            let mut worker = AnimationWorker::new(pool.clone());
            let started = worker.start(Request {
                path,
                selection_generation: 1,
                passes: std::num::NonZeroU32::new(1),
                background: RestoreBackground::Transparent,
            });
            match started {
                Ok(_) => {
                    let snapshot = wait_state(&worker, |s| {
                        matches!(s.phase, Phase::Failed | Phase::Completed)
                    });
                    assert_eq!(snapshot.phase, Phase::Failed, "{name} 不应被当成合法动画");
                    let error = snapshot.error.clone().unwrap_or_default();
                    assert!(
                        error.contains(needle),
                        "{name} 的错误文案应包含「{needle}」，实际：{error}"
                    );
                    assert!(
                        error.chars().any(|c| ('一'..='鿿').contains(&c)),
                        "{name} 的错误必须是中文说明：{error}"
                    );
                    stop(&mut worker)?;
                }
                // 少数排布（比如整份文件都不成块）在 start 之前就报错，同样必须是中文主干。
                Err(error) => assert!(
                    format!("{error:#}").contains(needle),
                    "{name} 的启动错误应包含「{needle}」，实际：{error:#}"
                ),
            }
            assert_eq!(pool.usage().animation, 0, "{name} 失败后不留动画像素");
            assert_eq!(pool.usage().total, 0, "{name} 失败后不留像素");
        }
    }
    // 空文件与"非 PNG 内容顶着 .apng"也要走同一条中文错误。
    for (name, bytes, needle) in [
        ("empty.apng", Vec::new(), "截断"),
        ("liar.apng", b"GIF89a not an apng at all".to_vec(), "签名"),
    ] {
        let path = dir.0.join(name);
        std::fs::write(&path, &bytes)?;
        let mut worker = AnimationWorker::new(pool.clone());
        worker.start(Request {
            path,
            selection_generation: 1,
            passes: std::num::NonZeroU32::new(1),
            background: RestoreBackground::Transparent,
        })?;
        let snapshot = wait_state(&worker, |s| {
            matches!(s.phase, Phase::Failed | Phase::Completed)
        });
        assert_eq!(snapshot.phase, Phase::Failed, "{name} 不应被当成动画");
        let error = snapshot.error.clone().unwrap_or_default();
        assert!(
            error.contains(needle),
            "{name} 的错误应包含「{needle}」，实际：{error}"
        );
        stop(&mut worker)?;
        assert_eq!(pool.usage().total, 0, "{name} 失败后不留像素");
    }
    Ok(())
}

/// 决策 2 第一条补严的落点：`png` crate 在 acTL 越界取值上会**静默忽略 acTL**，把动画当静态图
/// 解；规范要求报错，本模块跟规范。这里同时给出两边的证据：同一份字节，依赖自己认为不是动画。
#[test]
fn apng_rejects_actl_that_the_dependency_would_ignore() -> Result<()> {
    let dir = Directory::new()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    for name in [
        "bad-num-frames-zero",
        "bad-num-frames-huge",
        "bad-num-plays-huge",
    ] {
        let path = fixture(&dir, name)?;
        // 证据一：依赖的态度——acTL 被忽略，文件在它眼里就是一张静态 PNG。
        let file = std::fs::File::open(&path)?;
        let decoder = png::Decoder::new(std::io::BufReader::new(file));
        let reader = decoder
            .read_info()
            .context("依赖应能把同一份字节当静态图解开")?;
        assert!(
            reader.info().animation_control.is_none(),
            "{name}：`png` 0.18.1 在这里忽略 acTL，本模块不许跟着忽略"
        );
        drop(reader);
        // 证据二：本模块的态度——结构预检直接拒绝，并且不留下任何像素。
        assert!(
            apng::poster_info(&path).is_none(),
            "{name} 不该被探测成动画"
        );
        let mut worker = AnimationWorker::new(pool.clone());
        worker.start(Request {
            path,
            selection_generation: 1,
            passes: std::num::NonZeroU32::new(1),
            background: RestoreBackground::Transparent,
        })?;
        let failed = wait_state(&worker, |s| s.phase == Phase::Failed);
        let error = failed.error.clone().unwrap_or_default();
        assert!(
            error.contains("acTL"),
            "{name} 的错误应点名 acTL，实际：{error}"
        );
        stop(&mut worker)?;
        assert_eq!(pool.usage().total, 0);
    }
    Ok(())
}

/// 决策 2 第二格的实测结论。地图记的是"fcTL 之间插一个 tEXt 会让 crate 对 fdAT 报
/// `UnexpectedRestartOfDataChunkSequence`"，也就是依赖比规范严；两种排布都试过之后：
/// **这条不复现**——在 png 0.18.1 上，无论 `ignore_text_chunk` 开或关，tEXt 插在 fdAT 序列
/// 中间或插在 fcTL 与其 fdAT 之间都能正常解出全部帧。于是本仓库的落点是"与规范一致"：
/// 结构预检不因为 ancillary 块的位置拒绝文件，也不为迁就依赖去重排块（那会造出第二套容器解析）。
#[test]
fn apng_text_chunk_between_frame_data_follows_the_dependency() -> Result<()> {
    let dir = Directory::new()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let pristine = apng_fixture::bytes("idat-frame0")?;
    for name in ["text-between-fdat", "text-after-fctl"] {
        let path = fixture(&dir, name)?;
        // 结构预检：不拒绝（规范不约束 ancillary 块的位置）。
        let info = apng::poster_info(&path)
            .unwrap_or_else(|| panic!("{name}：合法排布不该被结构预检拒绝"));
        assert_eq!(info.frames, 3);
        // 解码：与未修改的夹具逐字节相同，包括被拆断的那一帧。
        let mut clean = apng::Decoder::open(&dir.0.join("pristine.apng"), &pool, &|| true)
            .or_else(|_| {
                std::fs::write(dir.0.join("pristine.apng"), &pristine)?;
                apng::Decoder::open(&dir.0.join("pristine.apng"), &pool, &|| true)
            })?;
        let mut patched = apng::Decoder::open(&path, &pool, &|| true)?;
        for index in 0..3 {
            let left = clean.frame(index, &pool, &|| true)?;
            let right = patched.frame(index, &pool, &|| true)?;
            assert_eq!(left.rect, right.rect, "{name} 第 {index} 帧矩形");
            assert_eq!(
                left.pixels.data, right.pixels.data,
                "{name} 第 {index} 帧像素与被拆断的排布有关"
            );
        }
        assert_eq!(pool.usage().total, 0, "{name} 不留像素");
    }
    Ok(())
}

#[test]
fn apng_frame_stepping_forward_and_backward_matches_reference() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "idat-frame0")?;
    let reference = [
        oracle(&["RRRR", "RRRR", "RRRR"]),
        oracle(&["RGGR", "RGGR", "RRRR"]),
        oracle(&["RkkR", "BBBR", "BYBR"]),
    ];
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let key = worker.start(Request {
        path: path.clone(),
        selection_generation: 1,
        passes: None,
        background: RestoreBackground::Transparent,
    })?;
    let first = next(&worker, key)?;
    assert_eq!(first.pixels(), &reference[0][..]);
    let second = next(&worker, key)?;
    assert_eq!(second.pixels(), &reference[1][..]);
    drop((first, second));
    // 暂停后前进一格：`.` 只放行一帧，不攒队列。
    assert!(worker.pause(key, true));
    wait_state(&worker, |s| s.phase == Phase::Paused);
    assert!(worker.allow_step(key));
    let stepped = next(&worker, key)?;
    assert_eq!(stepped.frame_index, 2);
    assert_eq!(
        stepped.pixels(),
        &reference[2][..],
        "步进前进的画布={}",
        grid(stepped.pixels(), 4)
    );
    let snapshot = worker.snapshot();
    assert!(snapshot.queued <= 1, "暂停中一次步进只交一帧：{snapshot:?}");
    assert_eq!(snapshot.credit_peak, 2);
    drop(stepped);
    // 后退一格：APNG 与 GIF/WebP 一样重新合成到目标帧，不缓存历史画布。
    // 这条路同时验证帧流的回退——`png` 的 Reader 是单向的，索引倒退要重开流。
    worker.cancel();
    wait_state(&worker, |s| s.phase == Phase::Idle);
    let back = worker.seek(
        Request {
            path,
            selection_generation: 1,
            passes: None,
            background: RestoreBackground::Transparent,
        },
        1,
    )?;
    let frame = next(&worker, back)?;
    assert_eq!(frame.frame_index, 1);
    assert_eq!(frame.ordinal, 1);
    assert_eq!(
        frame.pixels(),
        &reference[1][..],
        "后退重启的画布必须与顺序解码的第 1 帧逐像素相同，实际 {}",
        grid(frame.pixels(), 4)
    );
    assert_eq!(worker.snapshot().credit_peak, 2);
    drop(frame);
    stop(&mut worker)?;
    assert_eq!(worker.snapshot().credits, 0);
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn apng_reset_between_passes_restarts_the_canvas_and_the_stream() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "dispose-previous")?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    // 两轮：第二轮必须从"画布归零 + 流重开"开始，否则第二遍的像素会把第一遍的残留算进来。
    let third = std::cell::RefCell::new(Vec::new());
    play(
        &mut worker,
        path,
        2,
        RestoreBackground::Transparent,
        4,
        |ordinal, frame| {
            if ordinal % 4 == 0 {
                third.borrow_mut().push(frame.pixels().to_vec());
            }
        },
    )?;
    let starts = third.borrow();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0], starts[1], "每轮第 0 帧必须逐字节相同");
    assert_eq!(starts[0], oracle(&["RRRR", "RRRR"]));
    drop(starts);
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

/// 内存探针用的样本尺寸与 GIF/WebP 那两条对齐：medium 512×256×64 帧、large 2048×1024×4 帧。
/// `medium` 与 `medium-previous` 是同一画布、同一帧数、同一颜色的两份字节，
/// 差别只在有没有 DISPOSE_OP_PREVIOUS，于是 `release_apng_animation_memory` 能把
/// "恢复快照到底进不进预算"量成一对可比读数，而不是各测各的样本。
#[test]
#[ignore = "测量 APNG 动画的每帧字节、队列深度、credit_peak 与 CPU 峰值（含/不含 DISPOSE_OP_PREVIOUS 各一次）"]
fn release_apng_animation_memory() -> Result<()> {
    // P6 收尾审阅 F9：medium 与 medium-previous 的 animation_peak 差额必须恰好一整幅画布，
    // 这条断言要落在代码里而不是只活在 verify_pr.ps1 的 Require-Pattern 字面量里——
    // 直接跑本探针的人（以及未来改夹具的人）也得当场知道"PREVIOUS 快照进了预算"被证伪会怎样。
    let mut peaks: Vec<(String, u64)> = Vec::new();
    for name in ["medium", "medium-previous", "large"] {
        let path = apng_fixture::case_file(name)?;
        crate::image::gif_tests::memory(&format!("apng-{name}-before"))?;
        let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
        let mut worker = AnimationWorker::new(pool.clone());
        let key = worker.start(Request {
            path,
            selection_generation: 1,
            passes: std::num::NonZeroU32::new(1),
            background: RestoreBackground::Transparent,
        })?;
        wait_state(&worker, |s| s.produced == 2);
        let queued_at_two = worker.snapshot().queued;
        let metadata = worker.snapshot().metadata.context("缺少元数据")?;
        let count = metadata.frames;
        let worst = metadata.worst_pixels;
        let mut frame_bytes = 0;
        let mut credits_peak = 0;
        let mut queued_peak = queued_at_two;
        for ordinal in 0..count {
            let frame = next(&worker, key)?;
            assert_eq!(frame.ordinal, u64::from(ordinal));
            frame_bytes = frame.pixels().len();
            assert_eq!(
                frame_bytes,
                (frame.metadata.width * frame.metadata.height * 4) as usize,
                "每帧必须是整幅画布"
            );
            drop(frame);
            let snapshot = worker.snapshot();
            credits_peak = credits_peak.max(snapshot.credits);
            queued_peak = queued_peak.max(snapshot.queued);
        }
        wait_state(&worker, |s| s.phase == Phase::Completed);
        let usage = pool.usage();
        assert_eq!(usage.animation, 0, "播完一轮不留动画像素");
        let shutdown = stop(&mut worker)?;
        crate::image::gif_tests::memory(&format!("apng-{name}-after"))?;
        println!(
            "APNG MEMORY case={name} canvas={}x{} frames={count} frame_bytes={frame_bytes} \
             worst_pixels={worst} credits_peak={credits_peak} queued_peak={queued_peak} \
             credit_peak={} application_cpu_peak={} animation_peak={} final_bytes={} \
             final_credits={} shutdown_us={}",
            metadata.width,
            metadata.height,
            worker.snapshot().credit_peak,
            usage.peak,
            usage.animation_peak,
            pool.usage().total,
            worker.snapshot().credits,
            shutdown.as_micros(),
        );
        peaks.push((name.to_string(), usage.animation_peak));
    }
    let read = |want: &str| -> u64 {
        peaks
            .iter()
            .find(|(n, _)| n == want)
            .map(|(_, p)| *p)
            .unwrap_or_else(|| panic!("缺 {want} 样本"))
    };
    let canvas_bytes: u64 = 512 * 256 * 4;
    assert_eq!(
        read("medium-previous") - read("medium"),
        canvas_bytes,
        "DISPOSE_OP_PREVIOUS 的恢复快照必须恰好多占一整幅画布（{} 字节）；\
         差额不对说明快照要么没进预算、要么被算了两次",
        canvas_bytes
    );
    Ok(())
}

/// 参考合成器：与生产实现**不共享任何解析或合成代码**的第二套实现，逐帧交叉核对。
///
/// 为什么需要它（异厂商审阅 P5-B2 的旗标）：WebP 那一侧有 WIC 当第二实现
/// （`webp_compositor_matches_wic_canvas`），而 APNG 没有可用的第二实现——WIC 只能解出默认图，
/// 合成语义在 Windows 上无处可借。手写期望表能防"代码漂移"，防不了"语义写错"，
/// 因为期望表与实现出自同一份理解。这里补的正是那一层：
/// 块由本函数自己走（只看类型与长度），fcTL 的矩形与两个 op 由本函数按规范的字段表自己读，
/// 叠合按 #blend-op-values / #dispose-op-values 的**直白文本**在直通 alpha 域里做
/// （教科书 source-over，分母是合成 alpha），最后整幅一次性转预乘再与生产输出比。
///
/// 两条边界要说清，别把它当成比它更强的东西：
/// 1. 它能抓"我们把 op 选择、矩形位置、混合公式、回退范围写错了"，
///    抓不了"我们对规范的理解本身错了"——两边会一起错。那一层靠规范条款锚点与夹具的声明表对照
///    （本用例同时断言 fcTL 读回来的值与声明表一致，所以"编码器写错 op"这类也会被抓住）。
/// 2. 比较容差 ±1/通道，因为生产在**预乘域**逐步合成、本参考在**直通域**合成后再预乘一次，
///    两条舍入路径不同；这不是放宽——精确相等的期望在这里本来就是错的。
#[test]
fn apng_reference_compositor_matches_the_pipeline() -> Result<()> {
    /// 块走查的结果：(画布尺寸, bKGD, 每个 fcTL 的 [x,y,w,h,dispose,blend], 默认图是否入序列之外)。
    type Walked = ([u32; 2], Option<[u8; 4]>, Vec<[u32; 6]>, bool);

    /// 从文件里自己走一遍块表，返回 `Walked`。
    ///
    /// 最后一位由**块序**判定而不是由夹具声明：规范 Table 3 是"第一个 fcTL 出现在 IDAT 之前"
    /// （此时 IDAT 就是第 0 帧，占一个 fcTL 名额），Table 4 是 IDAT 先出现（此时它是给
    /// 不懂 APNG 的查看器看的默认图，**不占** fcTL 名额）。所以两种排布的 fcTL 个数差一个，
    /// 用例第一版把这条写死了，跑 Table 4 就报"2 个 fcTL 对 3 帧声明"。
    fn read_chunks(bytes: &[u8]) -> Result<Walked> {
        anyhow::ensure!(&bytes[..8] == b"\x89PNG\r\n\x1a\n", "PNG 签名不对");
        let mut size = [0u32; 2];
        let mut bkgd = None;
        let mut records = Vec::new();
        let mut saw_idat = false;
        let mut default_outside = false;
        // 块边界用 CRC32 定，不按"奇数长度补一字节"的假设硬走：
        // 实测本机 `png` 0.18.1 写出的 IHDR 之后**没有**补位字节（补位假设会把下一个块的
        // 类型读成 "acTL" 中间偏一格，第一次跑就报"块长度越界"）。
        // 所以这里对每个块试两种排布，取 CRC 真正对得上的那个——判定由文件自身给出，不靠猜。
        let mut at = 8usize;
        while at + 8 <= bytes.len() {
            let len = u32::from_be_bytes(bytes[at..at + 4].try_into()?) as usize;
            let kind = &bytes[at + 4..at + 8];
            let body = at + 8;
            anyhow::ensure!(body + len + 4 <= bytes.len(), "块长度越界");
            let data = &bytes[body..body + len];
            let crc_at = |pad: usize| -> bool {
                let at_crc = body + len + pad;
                if at_crc + 4 > bytes.len() {
                    return false;
                }
                let stored = (u32::from(bytes[at_crc]) << 24)
                    | (u32::from(bytes[at_crc + 1]) << 16)
                    | (u32::from(bytes[at_crc + 2]) << 8)
                    | u32::from(bytes[at_crc + 3]);
                let mut hasher = crc32fast::Hasher::new();
                hasher.update(kind);
                hasher.update(data);
                stored == hasher.finalize()
            };
            let pad = if crc_at(if len % 2 == 1 { 1 } else { 0 }) {
                if len % 2 == 1 { 1 } else { 0 }
            } else if crc_at(0) {
                0
            } else if crc_at(1) {
                1
            } else {
                anyhow::bail!(
                    "{} 块的 CRC 在补位 0 与 1 两种排布下都对不上",
                    String::from_utf8_lossy(kind)
                );
            };
            match kind {
                b"IHDR" => {
                    size = [
                        u32::from_be_bytes(data[0..4].try_into()?),
                        u32::from_be_bytes(data[4..8].try_into()?),
                    ];
                }
                // bKGD 对颜色类型 2/6 是 6 字节 RGB；本轮夹具都是带 alpha 的真彩，
                // 初值取那个不透明色（规范说 bKGD 只用于填画布，不是恢复动作的参照）。
                b"bKGD" if len == 6 => {
                    bkgd = Some([data[0], data[2], data[4], 255]);
                }
                b"IDAT" => {
                    // 第一个 fcTL 之前出现 IDAT ⇒ Table 4：默认图不入帧序列。
                    if records.is_empty() {
                        default_outside = true;
                    }
                    saw_idat = true;
                }
                b"fcTL" => {
                    // 规范字段表（png-3 #fcTL-structure）：sequence_number(0..4)、width(4..8)、
                    // height(8..12)、x_offset(12..16)、y_offset(16..20)、delay_num(20..22)、
                    // delay_den(22..24)、dispose_op(24)、blend_op(25)。
                    // 这里按 [x, y, width, height, dispose, blend] 存，与夹具声明表的 rect 同序。
                    records.push([
                        u32::from_be_bytes(data[12..16].try_into()?),
                        u32::from_be_bytes(data[16..20].try_into()?),
                        u32::from_be_bytes(data[4..8].try_into()?),
                        u32::from_be_bytes(data[8..12].try_into()?),
                        u32::from(data[24]),
                        u32::from(data[25]),
                    ]);
                }
                _ => {}
            }
            at = body + len + pad + 4;
        }
        // `saw_idat` 只用于把"有没有 IDAT"这条也变成断言：动画容器必须有默认图像素段。
        anyhow::ensure!(saw_idat, "APNG 夹具里没有 IDAT，块走查不可信");
        Ok((size, bkgd, records, default_outside))
    }

    /// 直通 alpha 的 source-over（png-3 #blend-op-values 的第二种变体，按文本直写）。
    fn over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
        let sa = src[3] as u32;
        let da = dst[3] as u32;
        let num = sa * 255 + da * (255 - sa);
        if num == 0 {
            return [0, 0, 0, 0];
        }
        let mut out = [0u8; 4];
        for channel in 0..3 {
            let v = src[channel] as u32 * sa * 255 + dst[channel] as u32 * da * (255 - sa);
            out[channel] = (((v + num / 2) / num).min(255)) as u8;
        }
        out[3] = ((num + 127) / 255).min(255) as u8;
        out
    }

    let dir = Directory::new()?;
    for name in [
        "idat-frame0",
        "separate-default",
        "dispose-previous",
        "first-previous",
        "blend-alpha",
    ] {
        let declared = apng_fixture::frames_of(name).context("参考用例缺夹具")?;
        let path = fixture(&dir, name)?;
        let bytes = std::fs::read(&path)?;
        let (size, bkgd, records, default_outside) = read_chunks(&bytes)?;
        // Table 4 时声明表的第一帧是默认图，它没有 fcTL，所以对照从第二项开始。
        let offset = usize::from(default_outside);
        anyhow::ensure!(
            records.len() + offset == declared.len(),
            "{name}：文件里的 fcTL 有 {} 个（默认图入序列={}），声明表给了 {} 帧",
            records.len(),
            !default_outside,
            declared.len()
        );
        // 声明与落盘一致（编码器把 op 写错会在这里红，而不是两边一起错）。
        for (record, frame) in records.iter().zip(&declared[offset..]) {
            anyhow::ensure!(
                [record[0], record[1], record[2], record[3]] == frame.rect
                    && record[4] == u32::from(frame.dispose)
                    && record[5] == u32::from(frame.blend),
                "{name}：fcTL 读回 {:?}，与声明 {:?} 不符",
                record,
                frame.rect
            );
        }

        // 参考合成：画布是直通 RGBA，初值按规范取 bKGD 或全透明黑。
        let (w, h) = (size[0] as usize, size[1] as usize);
        let mut canvas = vec![0u8; w * h * 4];
        if let Some(color) = bkgd {
            for pixel in canvas.as_chunks_mut::<4>().0 {
                pixel.copy_from_slice(&color);
            }
        }
        let mut expected: Vec<Vec<u8>> = Vec::new();
        for (index, (record, frame)) in records.iter().zip(&declared[offset..]).enumerate() {
            let [x, y, fw, fh] = [
                record[0] as usize,
                record[1] as usize,
                record[2] as usize,
                record[3] as usize,
            ];
            let dispose = record[4] as u8;
            let blend = record[5] as u8;
            // PREVIOUS 要回退到"本帧绘制之前"，所以快照必须在画之前取；
            // 第一个受控帧没有"之前"，规范让它按 BACKGROUND 走（不拍快照）。
            let snapshot = if dispose == 2 && index > 0 {
                let mut saved = vec![0u8; fw * fh * 4];
                for row in 0..fh {
                    let dst = ((y + row) * w + x) * 4;
                    saved[row * fw * 4..][..fw * 4].copy_from_slice(&canvas[dst..dst + fw * 4]);
                }
                Some(saved)
            } else {
                None
            };
            let rows = frame.grid;
            for row in 0..fh {
                for col in 0..fw {
                    let letter = rows[row % rows.len()]
                        .chars()
                        .nth(col % rows[0].len())
                        .unwrap();
                    let src = apng_fixture::raw(letter);
                    let at = ((y + row) * w + x + col) * 4;
                    let dst = [canvas[at], canvas[at + 1], canvas[at + 2], canvas[at + 3]];
                    // blend_op：0 SOURCE 连 alpha 一起覆盖，1 OVER 按 alpha 合成。
                    let mixed = if blend == 1 { over(src, dst) } else { src };
                    canvas[at..at + 4].copy_from_slice(&mixed);
                }
            }
            // 展示的就是"画完之后、处置之前"的这块画面。
            let mut shown = Vec::with_capacity(canvas.len());
            for pixel in canvas.as_chunks::<4>().0 {
                // 直通过渡到预乘（全站像素契约），与本模块末尾的那次换算同式。
                let a = pixel[3] as u16;
                shown.push(((pixel[2] as u16 * a + 127) / 255) as u8);
                shown.push(((pixel[1] as u16 * a + 127) / 255) as u8);
                shown.push(((pixel[0] as u16 * a + 127) / 255) as u8);
                shown.push(pixel[3]);
            }
            expected.push(shown);
            match dispose {
                1 | 2 if snapshot.is_none() => {
                    for row in 0..fh {
                        let at = ((y + row) * w + x) * 4;
                        for pixel in canvas[at..at + fw * 4].as_chunks_mut::<4>().0 {
                            pixel.copy_from_slice(&[0, 0, 0, 0]);
                        }
                    }
                }
                2 => {
                    let saved = snapshot.unwrap();
                    for row in 0..fh {
                        let at = ((y + row) * w + x) * 4;
                        canvas[at..at + fw * 4].copy_from_slice(&saved[row * fw * 4..][..fw * 4]);
                    }
                }
                _ => {}
            }
        }

        // 生产输出逐帧对照：允许 ±1/通道（两条舍入路径不同），alpha 与颜色同一容差。
        let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
        let mut worker = AnimationWorker::new(pool.clone());
        let mut ordinal = 0u32;
        play(
            &mut worker,
            path,
            1,
            RestoreBackground::Transparent,
            records.len() as u32,
            |seen, frame| {
                let got = frame.pixels();
                let want = &expected[seen as usize];
                assert_eq!(got.len(), want.len(), "{name} 第 {seen} 帧长度不同");
                let mut worst = 0i32;
                for (g, e) in got.iter().zip(want.iter()) {
                    let delta = (*g as i32 - *e as i32).abs();
                    if delta > worst {
                        worst = delta;
                    }
                }
                assert!(
                    worst <= 1,
                    "{name} 第 {seen} 帧与参考合成器最大偏差 {worst}（允许 1）：\n生产 {}\n参考 {}",
                    grid8(got, size[0]),
                    grid8(want, size[0])
                );
                ordinal = ordinal.max(seen + 1);
            },
        )?;
        stop(&mut worker)?;
        assert_eq!(ordinal, records.len() as u32, "{name}：对照的帧数不足");
        assert_eq!(pool.usage().total, 0, "{name}：跑完不留像素");
        println!("APNG 参考合成器 {name}: frames={} 最大偏差<=1", ordinal);
    }
    Ok(())
}

/// 把 PBGRA 画布打成可读行，只用于断言消息（不参与判定）。
fn grid8(pixels: &[u8], width: u32) -> String {
    pixels
        .chunks_exact(4 * width as usize)
        .map(|row| {
            row.as_chunks::<4>()
                .0
                .iter()
                .map(|p| format!("[{},{},{},{}]", p[0], p[1], p[2], p[3]))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" / ")
}
