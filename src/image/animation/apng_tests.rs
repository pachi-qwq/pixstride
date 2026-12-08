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
        .map(|row| row.chunks_exact(4).map(letter).collect::<String>())
        .collect::<Vec<_>>()
        .join("/")
}

/// 夹具名 → (字节数, SHA-256)。对象是**测试内生成**的字节，不是磁盘上的提交文件；
/// 与 `apng_fixture::NAMES` 互为全集由覆盖用例钉住，`png` crate 换了压缩实现会让这里变红。
const GENERATED: [(&str, u64, &str); 26] = [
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

#[test]
fn apng_separate_default_image_adds_one_frame() -> Result<()> {
    let dir = Directory::new()?;
    let path = fixture(&dir, "separate-default")?;
    // Table 4：IDAT 不入动画序列 ⇒ 它是给非动画查看器的默认图，帧数 = num_frames + 1，
    // 而且它没有 fcTL，因此时长 0（下限归播放时钟）。
    let info = apng::poster_info(&path).context("IDAT 不入序列的排布应被识别为动画")?;
    assert_eq!((info.size, info.frames), ([4u32, 3u32], 3));
    assert!(!info.idat_is_first_frame);
    assert_eq!(info.declared_frames, 2, "acTL 只数受 fcTL 控制的帧");
    assert_eq!(info.poster_delay_cs, Some(0));
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        path,
        1,
        RestoreBackground::Transparent,
        3,
        |ordinal, frame| match ordinal {
            0 => expect_frame(ordinal, frame, 4, 3, 3, &["YYYY", "YYYY", "YYYY"]),
            1 => expect_frame(ordinal, frame, 4, 3, 3, &["RRRR", "RRRR", "RRRR"]),
            2 => expect_frame(ordinal, frame, 4, 3, 3, &["RRRR", "RRGG", "RRGG"]),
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
        3,
        |ordinal, frame| match ordinal {
            0 => expect_frame(ordinal, frame, 4, 2, 3, &["YYYY", "YYYY"]),
            // 第 1 帧（首个受控帧）presented 时仍是红；它之后的恢复必须是透明而不是黄。
            1 => expect_frame(ordinal, frame, 4, 2, 3, &["RRRR", "RRRR"]),
            2 => expect_frame(ordinal, frame, 4, 2, 3, &["GGkk", "GGkk"]),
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
    assert!(
        error.contains("只接受") && error.contains("入口"),
        "静态 PNG 的错误应说明入口规则，实际：{error}"
    );
    assert!(
        error.contains(".apng"),
        "错误要写清三条入口扩展名，实际：{error}"
    );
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
fn apng_png_suffix_container_is_not_sniffed() -> Result<()> {
    // 决策 1 的边界：把一份合法 APNG 改名成 `.png`，它必须按 PNG 的后向兼容定义显示成
    // 静态默认图——结构探测不看内容、动画 Session 直接拒绝入口、静态路径照旧出单帧。
    let _com = crate::image::ComMta::initialize()?;
    let dir = Directory::new()?;
    let path = dir.0.join("renamed.png");
    apng_fixture::write(&path, "idat-frame0")?;
    assert!(
        apng::poster_info(&path).is_some(),
        "同一份字节的内容确实是动画（这条只证明下面的判定来自扩展名而不是内容）"
    );
    let decoded = crate::image::gif_tests::decode(&path)?;
    assert_eq!(decoded.source.content, crate::image::ImageContent::Static);
    assert!(
        decoded.animation_poster.is_none(),
        ".png 后缀的 APNG 不带动画 poster 元数据：不嗅探是刻意的范围边界"
    );
    assert_eq!(
        decoded.pixels.len(),
        4 * 3 * 4,
        "显示的是默认图（整幅 4×3）"
    );
    assert_eq!(&decoded.pixels[..4], &R[..], "默认图第 0 个像素是红");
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
        let path = fixture(&dir, name)?;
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
    }
    Ok(())
}
