//! WebP 动画的确定性回归与显式测量。
//!
//! 夹具是仓库内提交的合成文件（`tests/fixtures/` 下八份动图加两份静态 WebP），由同目录的
//! `make_webp.py` 用 Pillow 12.3.0 生成，内容为本项目原创。测试不读取任何用户图片，
//! 也不打印绝对路径。期望像素表**全部按夹具的构造过程手写**（见 `oracle`），不从被测合成器
//! 反推；WIC 自己的合成结果只在 `webp_compositor_matches_wic_canvas` 里当第二实现交叉核对。

use super::compose::CanvasBackground;
use super::tests::{next, stop, wait_state};
use super::webp;
use super::*;
use crate::image::ImageBudget;
use crate::image::gif_tests::Directory;
use std::path::PathBuf;

pub(crate) fn fixture(name: &str) -> PathBuf {
    PathBuf::from("tests/fixtures").join(name)
}

/// PBGRA 常量，与 `make_webp.py` 里的色块一一对应。
const R: [u8; 4] = [0, 0, 255, 255];
const G: [u8; 4] = [0, 255, 0, 255];
const B: [u8; 4] = [255, 0, 0, 255];
const Y: [u8; 4] = [0, 255, 255, 255];
const K: [u8; 4] = [0, 0, 0, 0];
/// webp-anim-dispose.webp 的 ANIM 背景色（PBGRA 序，即 RGB 30,20,10）。
const N: [u8; 4] = [10, 20, 30, 255];

/// 手工期望表：每行一个字符串，一个字符一个像素，与 `fixture::oracle()` 的 GIF 风格一致。
/// `pub(crate)` 让渲染侧的 WebP GPU 探针能复用同一张表，而不是抄第二份真相源。
pub(crate) fn oracle(rows: &[&str]) -> Vec<u8> {
    rows.iter()
        .flat_map(|row| row.chars())
        .flat_map(|c| match c {
            'R' => R,
            'G' => G,
            'B' => B,
            'Y' => Y,
            'k' => K,
            'N' => N,
            other => panic!("期望表里出现未知字符 {other}"),
        })
        .collect()
}

fn letter(p: &[u8]) -> char {
    for (color, mark) in [(R, 'R'), (G, 'G'), (B, 'B'), (Y, 'Y'), (K, 'k'), (N, 'N')] {
        if p == &color[..] {
            return mark;
        }
    }
    '?'
}

/// 只在断言消息里调用，把整幅画布打成可读行，方便定位是哪一个像素错。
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

/// 最小自实现的 SHA-256：本仓库不许加依赖，`crc32fast` 又太弱，不足以钉住夹具字节。
/// 正确性由 `sha256_matches_known_vectors` 用公开测试向量钉住。
/// `pub(super)` 是给 APNG 那套"测试内生成的夹具"复用的——同一条不许加依赖的理由，
/// 而不是再造第二份实现。
pub(super) fn sha256(bytes: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = bytes.to_vec();
    let bits = (bytes.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (word, source) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes([source[0], source[1], source[2], source[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            // t1 = h + Σ1(e) + Ch(e,f,g) + K[i] + W[i]（起点是 h，不是 a，写错就只有尾部两字不同）。
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 夹具名 → (字节数, sha256)。与 `python -B tests/fixtures/make_webp.py --check` 同步；
/// 十份一份不少，静态那两份也曾被漏掉过（decision.tsv 的 P4-REVIEW-FIXTURE-DEBT），
/// 所以这里连同 `webp_fixture_table_covers_every_committed_webp` 一起钉住覆盖面。
const COMMITTED: [(&str, u64, &str); 10] = [
    (
        "formats-webp-lossy-32.webp",
        144,
        "6125e8a906355972e997946050e8fb4cb9ab73b01ff1977b46666992da86e992",
    ),
    (
        "formats-webp-lossless-alpha-16.webp",
        288,
        "3dd4672bd4c378cdf4207cda4c67f67e34f4272ff90166bc0f1228cc2751abe4",
    ),
    (
        "webp-anim-basic.webp",
        188,
        "0e2a77a41d3ad6f96021e1d109be219d16e46b5be7868e736f4088e26f421d05",
    ),
    (
        "webp-anim-alpha.webp",
        142,
        "ea1806c61611c0be912914f5f280c8c1a4d8f9d6f624a8d55b5f5909136d0004",
    ),
    (
        "webp-anim-overwrite.webp",
        142,
        "215fb098c29bf911c153df68fe415a99ef1f13df0c9f6361ede15f8998bd12f6",
    ),
    (
        "webp-anim-dispose.webp",
        188,
        "cb788c475372b97ef197f79c433eef42571585f6943b21c1453a90b6bdb3d6fd",
    ),
    (
        "webp-anim-single.webp",
        92,
        "c3f78341991ca95dda2b0ad0e7045be8f770101afdcbdcd012e62c7eb0117051",
    ),
    (
        "webp-anim-slow.webp",
        236,
        "14964f80818fa31ab2ec3e14475b39058e8aad6111eb5062078b7ba2e0b85c36",
    ),
    (
        "webp-anim-medium.webp",
        6124,
        "7561685b6e0db823f8cf379a59d55914c93c328ddb634b3abc2364f6325da3eb",
    ),
    (
        "webp-anim-large.webp",
        236,
        "432e0609574f20a19b3237e15693b3e034109f26fe1cd0ddb01192e486ba1f63",
    ),
];

#[test]
fn sha256_matches_known_vectors() {
    // 先证明这段 SHA-256 自己是对的，再让它去钉夹具。
    assert_eq!(
        hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(&sha256(&[b'a'; 1000])),
        "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
    );
}

#[test]
fn webp_fixtures_are_committed_and_byte_stable() {
    for (name, size, digest) in COMMITTED {
        let path = fixture(name);
        let bytes =
            std::fs::read(&path).unwrap_or_else(|e| panic!("缺少合成 WebP 夹具 {name}：{e}"));
        assert_eq!(bytes.len() as u64, size, "{name} 字节数与提交记录不符");
        assert_eq!(
            hex(&sha256(&bytes)),
            digest,
            "{name} 内容已漂移，请用 python -B tests/fixtures/make_webp.py 重新生成并同步期望表"
        );
    }
}

#[test]
fn webp_fixture_table_covers_every_committed_webp() {
    // 上一轮的债就是"有字节没方法，也没有人发现漏了"：这里让漏钉变成红，
    // 而不是靠后来的人恰好去比目录和表。目录里的 .webp 与 COMMITTED 必须互为全集。
    let pinned: std::collections::BTreeSet<&str> =
        COMMITTED.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(pinned.len(), COMMITTED.len(), "COMMITTED 里有重名夹具");
    let mut on_disk: Vec<String> = std::fs::read_dir("tests/fixtures")
        .expect("tests/fixtures 必须存在")
        .map(|entry| {
            entry
                .expect("目录项可读")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.ends_with(".webp"))
        .collect();
    on_disk.sort();
    let missing: Vec<&str> = on_disk
        .iter()
        .filter(|name| !pinned.contains(name.as_str()))
        .map(String::as_str)
        .collect();
    assert!(
        missing.is_empty(),
        "tests/fixtures 里有未钉摘要的 WebP 夹具 {missing:?}：请补进 COMMITTED，\
         并确认 make_webp.py 能重新生成它（python -B tests/fixtures/make_webp.py --check）"
    );
    let stale: Vec<&str> = pinned
        .iter()
        .filter(|name| !on_disk.iter().any(|disk| disk == *name))
        .copied()
        .collect();
    assert!(
        stale.is_empty(),
        "COMMITTED 钉了磁盘上不存在的夹具 {stale:?}"
    );
}

/// 把夹具拷进临时目录后改字节，用于损坏与越界样本。
fn mutated(
    name: &str,
    dir: &Directory,
    target: &str,
    patch: impl Fn(&mut Vec<u8>),
) -> Result<PathBuf> {
    let path = dir.0.join(target);
    let mut bytes = std::fs::read(fixture(name))?;
    patch(&mut bytes);
    std::fs::write(&path, &bytes)?;
    Ok(path)
}

/// `webp-anim-basic.webp` 里第 0 个 ANMF 帧头的起点：
/// RIFF 头 12 + VP8X 块 18（4cc+ 长度 + 10）+ ANIM 块 14（4cc + 长度 + 6）+ ANMF 块头 8。
const ANMF0: usize = 12 + 18 + 14 + 8;

/// 顺序消费一整个 Session。每帧校验完就释放，绝不把多帧同时抓在手里：
/// 帧本身持有 Credit，同时持有超过两份会让生产者卡在额度上，那就不是被测流水线的行为了。
fn play(
    worker: &mut AnimationWorker,
    path: PathBuf,
    passes: u32,
    background: RestoreBackground,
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
    // 确定性预填（P7 收口后 main push CI 修复，2026-12-12）：旧形状把 `credit_peak==2`
    // 寄托在"生产者在消费者 drop 当前帧之前抢到下一张 Credit"的调度运气上——本机恒赢，
    // windows-latest 连红两次（fa0e3ca 的 main run 48931239808 两个 attempt，408 行读到 1）。
    // Credit 与帧 Arc 同寿：消费未启动时两帧必然同时躺在队列里、两次申领必然重叠，
    // peak=2 从概率变成构造保证；队列深度 2 本就是流水线合法稳态（下面的 queued_peak≤2
    // 钉的就是这个上界），且这里没有从队列里"抓帧在手上"，不违背本函数的消费契约。
    // 单帧会话等不到 produced==2，由 Completed 分支放行，play 不会死等。
    wait_state(worker, |s| s.produced == 2 || s.phase == Phase::Completed);
    loop {
        let frame = next(worker, key)?;
        check(produced, &frame);
        produced += 1;
        drop(frame);
        queued_peak = queued_peak.max(worker.snapshot().queued);
        assert!(queued_peak <= 2, "队列深度不得超过两份 Credit");
        let frames = worker
            .snapshot()
            .metadata
            .map(|m| m.frames)
            .unwrap_or_default();
        if produced >= frames * passes {
            break;
        }
    }
    wait_state(worker, |s| s.phase == Phase::Completed);
    Ok(produced)
}

/// 缺组件的判定必须是**确定性**的，不能只在真的没装扩展的机器上才成立——那正好是 CI，
/// 而 CI 上没人能解释"为什么这条没跑"。windows-latest 报的原始码是 0x88982F8B，
/// 所以这条用例直接就是"内置解码能不能在 CI 上救活那 7 条"的判据。
#[test]
fn webp_wic_absence_recognizes_the_ci_hresult_and_not_a_corrupt_file() {
    // 0x88982F8B = WINCODEC_ERR_COMPONENTINITIALIZEFAILURE（PR #14 的 rust 回执原文）。
    assert_eq!(
        webp::webp_wic_from_hresult(0x8898_2F8Bu32 as i32),
        webp::WebpWic::MissingCodec { code: 0x8898_2F8B },
        "windows-latest 实际返回的码必须被判成缺组件，否则真 CI 上仍然抛错而不是降级"
    );
    // 0x88982F50 = WINCODEC_ERR_COMPONENTNOTFOUND，0x80040154 = REGDB_E_CLASSNOTREG。
    assert!(matches!(
        webp::webp_wic_from_hresult(0x8898_2F50u32 as i32),
        webp::WebpWic::MissingCodec { .. }
    ));
    assert!(matches!(
        webp::webp_wic_from_hresult(0x8004_0154u32 as i32),
        webp::WebpWic::MissingCodec { .. }
    ));
    // 0x88982F60 = WINCODEC_ERR_BADIMAGE：文件本身坏了，不能算成"环境没扩展"，
    // 否则交叉核对会因为一个坏文件而静默消失。
    assert_eq!(
        webp::webp_wic_from_hresult(0x8898_2F60u32 as i32),
        webp::WebpWic::Other { code: 0x8898_2F60 },
        "损坏文件必须落在 Other，不能被读成缺组件"
    );
    // 只钉这张**码→结论**的映射表：它环境无关，所以同一条判据在 CI（缺组件）与本机（有扩展）
    // 上给出同样的结论。"本机探测到什么"不在这里断言——那会把环境当契约（P4-BASELINE-RED 记过
    // 这个形状）；探测结果由 `webp_compositor_matches_wic_canvas` 与
    // `all_ten_webp_fixtures_decode_without_touching_wic` 各自消费，两条都能在没有扩展时通过。
}

#[test]
fn webp_animation_pixels_metadata_and_loop_boundary() -> Result<()> {
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    // 期望表逐行手写在夹具的构造上：第 0 帧整幅红；第 1 帧在像素 (2,0) 叠 2x2 绿；
    // 第 2 帧在像素 (0,2) 叠 2x2 蓝并 dispose=1；第二轮画布先清空。
    let reference = [
        oracle(&["RRRR", "RRRR", "RRRR", "RRRR"]),
        oracle(&["RRGG", "RRGG", "RRRR", "RRRR"]),
        oracle(&["RRGG", "RRGG", "BBRR", "BBRR"]),
    ];
    let delays = [10u16, 20, 15];
    let produced = play(
        &mut worker,
        fixture("webp-anim-basic.webp"),
        2,
        RestoreBackground::Transparent,
        |ordinal, frame| {
            let index = ordinal % 3;
            assert_eq!(
                frame.pixels(),
                &reference[usize::try_from(index).unwrap()][..],
                "ordinal={ordinal} 画布={}",
                grid(frame.pixels(), 4)
            );
            assert_eq!(frame.delay_cs, delays[usize::try_from(index).unwrap()]);
            assert_eq!(frame.ordinal, u64::from(ordinal));
            assert_eq!(frame.frame_index, index);
            assert_eq!(frame.pass, ordinal / 3);
            assert_eq!(
                frame.metadata.source.content,
                crate::image::ImageContent::WebPAnimationV1,
                "WebP 帧绝不能顶 GIF 标签"
            );
            assert_ne!(
                frame.metadata.source.content,
                crate::image::ImageContent::GifAnimationV1
            );
            assert_eq!((frame.metadata.width, frame.metadata.height), (4, 4));
            assert_eq!(frame.metadata.frames, 3);
            assert_eq!(frame.metadata.raw_loop, Some(0), "ANIM loop=0 即无限");
            assert_eq!(frame.metadata.logical_background, Some(K));
            assert_eq!(
                frame.pixels().len(),
                4 * 4 * 4,
                "每帧字节数必须等于整幅画布"
            );
        },
    )?;
    assert_eq!(produced, 6, "两轮 × 3 帧");
    assert_eq!(worker.snapshot().credit_peak, 2);
    assert_eq!(worker.snapshot().credits, 0);
    assert_eq!(worker.snapshot().produced, 6);
    assert_eq!(pool.usage().animation, 0);
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn webp_blending_follows_container_bit() -> Result<()> {
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    // blending=0：第 1 帧左半边是 alpha 0，source-over 必须让底下的红透出来。
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        fixture("webp-anim-alpha.webp"),
        1,
        RestoreBackground::Transparent,
        |ordinal, frame| {
            if ordinal == 0 {
                assert_eq!(frame.pixels(), &oracle(&["RRRR", "RRRR"])[..]);
            } else {
                assert_eq!(
                    frame.pixels(),
                    &oracle(&["RRGG", "RRGG"])[..],
                    "blending=0 写成覆盖的话左半边会变透明；实际 {}",
                    grid(frame.pixels(), 4)
                );
            }
        },
    )?;
    stop(&mut worker)?;
    // blending=1：同一张图，帧矩形直接盖上去，透明像素连底下的红一起擦掉。
    let mut worker = AnimationWorker::new(pool.clone());
    play(
        &mut worker,
        fixture("webp-anim-overwrite.webp"),
        1,
        RestoreBackground::Transparent,
        |ordinal, frame| {
            assert_eq!(frame.delay_cs, if ordinal == 0 { 1 } else { 3 });
            if ordinal == 1 {
                assert_eq!(
                    frame.pixels(),
                    &oracle(&["kkGG", "kkGG"])[..],
                    "blending=1 应直接覆盖；实际 {}",
                    grid(frame.pixels(), 4)
                );
            }
            assert_eq!(frame.metadata.raw_loop, Some(1));
        },
    )?;
    stop(&mut worker)?;
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn webp_disposal_uses_explicit_background_not_viewer_background() -> Result<()> {
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    for mode in [
        RestoreBackground::Transparent,
        RestoreBackground::LogicalScreen,
    ] {
        let mut worker = AnimationWorker::new(pool.clone());
        let expected = if matches!(mode, RestoreBackground::Transparent) {
            ["kkBB", "kkBB"]
        } else {
            ["NNBB", "NNBB"]
        };
        play(
            &mut worker,
            fixture("webp-anim-dispose.webp"),
            1,
            mode,
            |ordinal, frame| {
                match ordinal {
                    0 => assert_eq!(frame.pixels(), &oracle(&["RRRR", "RRRR"])[..]),
                    1 => assert_eq!(frame.pixels(), &oracle(&["GGRR", "GGRR"])[..]),
                    _ => assert_eq!(
                        frame.pixels(),
                        &oracle(&expected)[..],
                        "disposal 恢复背景写错的话第 2 帧左边仍是绿；实际 {}",
                        grid(frame.pixels(), 4)
                    ),
                }
                assert_eq!(frame.metadata.logical_background, Some(N));
            },
        )?;
        stop(&mut worker)?;
    }
    assert_eq!(pool.usage().total, 0);
    assert_eq!(pool.usage().animation, 0);
    Ok(())
}

/// 交叉核对：本模块的合成器 vs 本机 WIC 动画解码器自己合成的画布。
/// 透明背景模式下必须逐像素相同；ANIM 背景不透明时只有被 dispose 的矩形不同，
/// 那个差异恰好是"本仓库按容器背景色恢复、本机 WIC 一律恢复透明"的证据（见 webp.rs 模块头）。
#[test]
fn webp_compositor_matches_wic_canvas() -> Result<()> {
    let _com = crate::image::ComMta::initialize()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    for name in [
        "webp-anim-basic.webp",
        "webp-anim-alpha.webp",
        "webp-anim-overwrite.webp",
        "webp-anim-single.webp",
    ] {
        let mut decoder = webp::Decoder::open(&fixture(name), &pool, &|| true)?;
        let canvas = (decoder.metadata.width, decoder.metadata.height);
        let mut composer =
            webp::Composer::new(&pool, canvas.0, canvas.1, CanvasBackground::Viewer)?;
        for index in 0..decoder.metadata.frames {
            let layer = decoder.frame(index, &pool, &|| true)?;
            assert_eq!(
                layer.pixels.data.len(),
                usize::try_from(layer.rect[2] * layer.rect[3] * 4).unwrap(),
                "{name} 帧 {index}：交回来的必须是帧矩形自己的像素，不是整幅画布"
            );
            composer.apply(&layer, &|| true)?;
            // WIC 交叉核对只在**本机装了 WebP 扩展**时执行；CI 的 windows-latest 没有扩展，
            // 这里显式区分：核心合成器正确性由上方手写参考表 100% 覆盖，WIC 是第二实现。
            match decoder.wic_canvas(index, &pool)? {
                Some(reference) => {
                    assert_eq!(
                        reference.len(),
                        composer.pixels().len(),
                        "{name} 帧 {index}：WIC 画布与本模块画布尺寸不同"
                    );
                    assert_eq!(
                        composer.pixels(),
                        &reference[..],
                        "{name} 帧 {index}：本模块 {} vs WIC {}",
                        grid(composer.pixels(), canvas.0),
                        grid(&reference, canvas.0)
                    );
                }
                None => {
                    eprintln!(
                        "WEBP WIC cross-check skipped for {name} frame {index}: {:?}",
                        decoder.wic_availability()
                    );
                }
            }
        }
    }
    let mut decoder = webp::Decoder::open(&fixture("webp-anim-dispose.webp"), &pool, &|| true)?;
    let mut composer = webp::Composer::new(
        &pool,
        decoder.metadata.width,
        decoder.metadata.height,
        CanvasBackground::Solid(decoder.metadata.logical_background.unwrap()),
    )?;
    let mut differing = 0;
    let mut checked = false;
    for index in 0..decoder.metadata.frames {
        let layer = decoder.frame(index, &pool, &|| true)?;
        composer.apply(&layer, &|| true)?;
        if let Some(reference) = decoder.wic_canvas(index, &pool)? {
            checked = true;
            let mine = composer.pixels();
            for i in 0..mine.len() / 4 {
                if mine[i * 4..i * 4 + 4] != reference[i * 4..i * 4 + 4] {
                    differing += 1;
                }
            }
        }
    }
    if checked {
        // 只有第 2 帧里被恢复的 2x2 矩形不同（WIC 填透明，本模块填 ANIM 背景色）。
        assert_eq!(differing, 4, "差异应只落在被 dispose 的 2x2 矩形上");
    }
    Ok(())
}

#[test]
fn webp_frame_stepping_forward_and_backward_matches_reference() -> Result<()> {
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let path = fixture("webp-anim-basic.webp");
    let reference = [
        oracle(&["RRRR", "RRRR", "RRRR", "RRRR"]),
        oracle(&["RRGG", "RRGG", "RRRR", "RRRR"]),
        oracle(&["RRGG", "RRGG", "BBRR", "BBRR"]),
    ];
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
    // 后退一格：WebP 与 GIF 一样重新合成到目标帧，不缓存历史画布（额度模型见 webp.rs）。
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
fn static_webp_never_enters_the_animation_pipeline() -> Result<()> {
    let _com = crate::image::ComMta::initialize()?;
    for name in [
        "formats-webp-lossy-32.webp",
        "formats-webp-lossless-alpha-16.webp",
    ] {
        let path = fixture(name);
        // 1) 结构探测：真·静态 WebP 不含 ANIM/ANMF，静态路径因此不会拿到动画 poster 元数据。
        assert!(
            webp::poster_info(&path).is_none(),
            "{name} 不该被判成动画 WebP"
        );
        // 2) 即使有人硬把它交给动画 Session，也只会得到明确错误，不会当成动画播。
        let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
        let mut worker = AnimationWorker::new(pool.clone());
        worker.start(Request {
            path: path.clone(),
            selection_generation: 1,
            passes: Some(std::num::NonZeroU32::new(1).unwrap()),
            background: RestoreBackground::Transparent,
        })?;
        let failed = wait_state(&worker, |s| s.phase == Phase::Failed);
        let error = failed.error.clone().unwrap_or_default();
        assert!(
            error.contains("单帧") || error.contains("静态"),
            "{name} 的错误应当说明静态图不进动画流水线，实际：{error}"
        );
        stop(&mut worker)?;
        assert_eq!(pool.usage().total, 0, "{name} 失败后不留像素");
        // 3) 静态路径本身仍然只出单帧图，内容标签保持 Static（缓存身份不变）。
        let decoded = crate::image::gif_tests::decode(&path)?;
        assert_eq!(decoded.source.content, crate::image::ImageContent::Static);
        assert!(decoded.width > 0 && decoded.height > 0, "静态图仍要出单帧");
        assert!(
            decoded.animation_poster.is_none(),
            "静态 WebP 不带动画 poster 元数据"
        );
    }
    // 反向确认：动画夹具的 poster 探测给出 >1 帧，首帧时长来自 ANMF。
    let info = webp::poster_info(&fixture("webp-anim-basic.webp")).context("动画夹具应被识别")?;
    assert_eq!((info.size, info.frames), ([4u32, 4u32], 3));
    // poster 路径也要给出首帧时长（静态解码路径用它起播），但不建帧表。
    assert_eq!(info.poster_delay_cs, Some(10));
    assert!(info.table.is_empty(), "轻量探测不建帧表");
    Ok(())
}

#[test]
fn corrupted_webp_animations_fail_in_plain_chinese_without_panicking() -> Result<()> {
    let dir = Directory::new()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let cases: Vec<(&str, PathBuf, &str)> = vec![
        (
            "截断",
            mutated("webp-anim-basic.webp", &dir, "trunc.webp", |bytes| {
                bytes.truncate(60);
            })?,
            "截断",
        ),
        (
            // 只裁**最后一个** ANMF（at 140，payload 148 起：16 字节帧头 + 24 字节 VP8L body）：
            // length 40→16、文件截到 164、RIFF 尺寸改 156，容器 framing 才能保持成立
            // （裁中间帧会让扫描器把下一帧 body 当块标签，报的是顺序错而不是短位流）。
            // inspect 的 length>=16 放行后 body 为 0 字节，修复前 `decoded_frame` 对空 probe
            // 做 `&probe[..4]` 直接 panic（P6 收尾审阅 F3）；现在必须先过长度判据、出中文错误。
            "空帧位流",
            mutated("webp-anim-basic.webp", &dir, "emptybody.webp", |bytes| {
                bytes[144..148].copy_from_slice(&16u32.to_le_bytes());
                bytes.truncate(164);
                bytes[4..8].copy_from_slice(&156u32.to_le_bytes());
            })?,
            "过短",
        ),
        (
            "帧越出画布",
            mutated("webp-anim-basic.webp", &dir, "oob.webp", |bytes| {
                // 第 0 帧的 Frame Width Minus One（帧头 +6..+9）改成 0xFFFFFE → 帧宽远超画布 4。
                bytes[ANMF0 + 6] = 0xFE;
                bytes[ANMF0 + 7] = 0xFF;
                bytes[ANMF0 + 8] = 0xFF;
            })?,
            "越出画布",
        ),
        (
            "0 帧",
            mutated("webp-anim-basic.webp", &dir, "zeroframe.webp", |bytes| {
                let keep = 12 + 18 + 14; // 只留 RIFF + VP8X + ANIM
                bytes.truncate(keep);
                bytes[4..8].copy_from_slice(&u32::try_from(keep - 8).unwrap().to_le_bytes());
            })?,
            "0 帧",
        ),
        (
            "画布大到乘法溢出",
            mutated("webp-anim-basic.webp", &dir, "huge.webp", |bytes| {
                // VP8X 画布改成 0xFFFFF+1 见方（payload 从第 20 字节起，两个尺寸字段各 3 字节）。
                for at in [24usize, 27] {
                    bytes[at] = 0xFF;
                    bytes[at + 1] = 0xFF;
                    bytes[at + 2] = 0x0F;
                }
            })?,
            "溢出",
        ),
        (
            "画布大到超预算",
            mutated("webp-anim-basic.webp", &dir, "budget.webp", |bytes| {
                // 16384x16384：单边仍在上限内，但 1 GiB 解码缓冲超过单图 CPU 预算。
                for at in [24usize, 27] {
                    bytes[at] = 0xFF;
                    bytes[at + 1] = 0x3F;
                    bytes[at + 2] = 0x00;
                }
            })?,
            "预算",
        ),
        (
            "空文件",
            {
                let path = dir.0.join("empty.webp");
                std::fs::write(&path, b"")?;
                path
            },
            "截断",
        ),
        (
            "非 WebP 内容顶着 .webp",
            {
                let path = dir.0.join("liar.webp");
                std::fs::write(&path, b"GIF89a not a webp at all")?;
                path
            },
            "RIFF",
        ),
    ];
    for (label, path, needle) in cases {
        let mut worker = AnimationWorker::new(pool.clone());
        let started = worker.start(Request {
            path,
            selection_generation: 1,
            passes: Some(std::num::NonZeroU32::new(1).unwrap()),
            background: RestoreBackground::Transparent,
        });
        match started {
            Ok(_) => {
                let snapshot = wait_state(&worker, |s| {
                    matches!(s.phase, Phase::Failed | Phase::Completed)
                });
                assert_eq!(snapshot.phase, Phase::Failed, "{label} 不应被当成动画接受");
                let error = snapshot.error.clone().unwrap_or_default();
                assert!(
                    error.contains(needle),
                    "{label} 的错误文案应包含「{needle}」，实际：{error}"
                );
                assert!(
                    error.chars().any(|c| ('一'..='鿿').contains(&c)),
                    "{label} 的错误必须是中文说明：{error}"
                );
                stop(&mut worker)?;
            }
            Err(error) => assert!(
                format!("{error:#}").contains(needle),
                "{label} 的启动错误应包含「{needle}」，实际：{error:#}"
            ),
        }
        assert_eq!(pool.usage().animation, 0, "{label} 失败后不留动画像素");
        assert_eq!(pool.usage().total, 0, "{label} 失败后不留像素");
    }
    Ok(())
}

/// P6 收尾审阅 F2：帧位流的暂存窗口（源缓冲 bytes 与拼装 riff 同时在世）必须进记账与准入模型。
/// 两半判据缺一不可：
/// (a) basic 夹具（4×4 画布）旧模型 worst 仅 3×64+64=256 字节，新模型再加暂存窗口
///     2×(16 MiB+30)=33,554,492，总计 33,554,748。**恰好 32 MiB 的子额度必须拒绝**——
///     这证明暂存进了准入，不是只写在注释里；把 `staging_window` 从 `worst_pixels` 里删掉，本半红。
/// (b) 默认额度下三帧完整播放、结束归零——证明新模型没有把正常文件误杀。
#[test]
fn staging_window_participates_in_admission_and_normal_pool_still_plays() -> Result<()> {
    let _com = crate::image::ComMta::initialize()?;
    let path = fixture("webp-anim-basic.webp");
    // (a) 32 MiB：够旧模型一万倍，不够新模型 332 字节。
    let tight = CpuMemory::new(32 * 1024 * 1024);
    assert!(
        tight.animation_limit() < 33_554_748,
        "夹具尺寸变了：暂存窗口判据需要重算"
    );
    let mut worker = AnimationWorker::new(tight.clone());
    let started = worker.start(Request {
        path: path.clone(),
        selection_generation: 1,
        passes: Some(std::num::NonZeroU32::new(1).unwrap()),
        background: RestoreBackground::Transparent,
    });
    match started {
        Ok(_) => {
            let snap = wait_state(&worker, |s| {
                matches!(s.phase, Phase::Failed | Phase::Completed)
            });
            assert_eq!(
                snap.phase,
                Phase::Failed,
                "32 MiB 子额度不该放进带暂存窗口的动画"
            );
            assert!(
                snap.error.clone().unwrap_or_default().contains("子额度"),
                "错误必须点名预算子额度，实际：{:?}",
                snap.error
            );
            stop(&mut worker)?;
        }
        Err(error) => assert!(
            format!("{error:#}").contains("子额度"),
            "同步拒绝的错误也应点名子额度，实际：{error:#}"
        ),
    }
    assert_eq!(tight.usage().total, 0, "拒绝后不留像素");
    // (b) 默认额度：三帧全播，动画账结束归零。
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    let mut worker = AnimationWorker::new(pool.clone());
    let key = worker.start(Request {
        path,
        selection_generation: 1,
        passes: Some(std::num::NonZeroU32::new(1).unwrap()),
        background: RestoreBackground::Transparent,
    })?;
    let mut worst = 0u64;
    for ordinal in 0..3u64 {
        let frame = next(&worker, key)?;
        assert_eq!(frame.ordinal, ordinal);
        worst = frame.metadata.worst_pixels;
        drop(frame);
    }
    wait_state(&worker, |s| s.phase == Phase::Completed);
    // 最坏值本身也要钉死：4×4 画布=64 字节、max_patch=64，暂存窗口 2×(16 MiB+30)。
    // 删掉 `+ staging_window` 这一项，本断言红——(a) 的拒绝判据同样红，两处互不冗余。
    assert_eq!(
        worst,
        64 * 3 + 64 + (16 * 1024 * 1024 + 12 + 18) * 2,
        "准入模型必须把暂存窗口计进最坏工作集"
    );
    stop(&mut worker)?;
    assert_eq!(pool.usage().animation, 0, "帧释放后暂存与像素都须归账");
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

/// 十份夹具全部走内置纯 Rust 解码，且**静态路径一次 WIC 对象都不创建**——这条判据不依赖本机
/// 是否装了 WebP 扩展，所以在 CI（无扩展）与本机（有扩展）上都给出同样的结论，是"脱离系统扩展"
/// 这件事的可证明形式，而不是靠开关模拟。
///
/// 观测点是阶段计时：真 WIC 路径必然记 `WicFactoryCreation`、`WicDecoderOpen`、`WicGetFrame`
/// （`decode_wic_reserved` 里无条件 record），内置路径一个都不记。
#[test]
fn all_ten_webp_fixtures_decode_without_touching_wic() -> Result<()> {
    let _com = crate::image::ComMta::initialize()?;
    let statics = [
        ("formats-webp-lossy-32.webp", 32u32, 32u32),
        ("formats-webp-lossless-alpha-16.webp", 16, 16),
    ];
    for (name, width, height) in statics {
        let path = fixture(name);
        let stages = std::cell::RefCell::new(Vec::new());
        let identity = crate::image::SourceIdentity::read(&path)?;
        let decoded = crate::image::decode_wic(
            &path,
            &identity,
            ImageBudget::default(),
            |metric, _| stages.borrow_mut().push(metric),
            || true,
        )
        .unwrap_or_else(|error| panic!("{name} 内置静态解码失败：{error:#}"));
        assert_eq!(
            (decoded.width, decoded.height),
            (width, height),
            "{name} 尺寸"
        );
        assert_eq!(
            decoded.format,
            crate::image::PixelFormat::Bgra8Premultiplied
        );
        assert_eq!(decoded.pixels.len(), (width * height * 4) as usize);
        let stages = stages.into_inner();
        assert!(
            !stages.iter().any(|stage| matches!(
                stage,
                crate::diagnostics::Metric::WicFactoryCreation
                    | crate::diagnostics::Metric::WicDecoderOpen
                    | crate::diagnostics::Metric::WicGetFrame
            )),
            "{name} 静态解码创建了 WIC 对象（记到 {stages:?}），说明没走内置路径"
        );
    }

    // 八份动图：容器探测 + Session 打开 + 逐帧位流解码，全部纯 Rust。
    let animated = [
        "webp-anim-basic.webp",
        "webp-anim-alpha.webp",
        "webp-anim-overwrite.webp",
        "webp-anim-dispose.webp",
        "webp-anim-single.webp",
        "webp-anim-slow.webp",
        "webp-anim-medium.webp",
        "webp-anim-large.webp",
    ];
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    for name in animated {
        let info =
            webp::poster_info(&fixture(name)).unwrap_or_else(|| panic!("{name} 未被识别为动画"));
        assert!(info.frames > 0, "{name} 帧数为零");
        let mut decoder = webp::Decoder::open(&fixture(name), &pool, &|| true)?;
        assert_eq!(
            decoder.metadata.frames, info.frames,
            "{name} 帧数与探测不符"
        );
        for index in 0..decoder.metadata.frames {
            let layer = decoder.frame(index, &pool, &|| true)?;
            assert_eq!(
                layer.pixels.data.len(),
                usize::try_from(layer.rect[2] * layer.rect[3] * 4)?,
                "{name} 帧 {index} 必须是帧矩形自己的像素"
            );
        }
        // WIC 交叉核对只在装了扩展的机器上给出 Some；这里只要求"没有扩展也能解出全部帧"，
        // 上面逐帧成功就是那条证据。
        drop(decoder);
        assert_eq!(pool.usage().total, 0, "{name} 退出后不留像素");
    }
    Ok(())
}

/// 把 `webp.rs` 模块头那四条实测重新跑一遍并打印出来：WIC 的动画解码器给的是**已合成的整幅
/// 画布**，而本模块要的输入是**帧自己的矩形**。这条探针是那段注释的证据来源，改 WIC 或换机器时
/// 先跑它，别动合成器。
#[test]
#[ignore = "测量本机 WIC 对动画 WebP 的帧交代方式（帧数、逐帧尺寸、是否已先合成、disposal 填什么）"]
fn release_webp_wic_frame_shape() -> Result<()> {
    let _com = crate::image::ComMta::initialize()?;
    let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
    for name in ["webp-anim-basic.webp", "webp-anim-dispose.webp"] {
        let path = fixture(name);
        let info = webp::poster_info(&path).context("夹具应被识别为动画 WebP")?;
        let mut decoder = webp::Decoder::open(&path, &pool, &|| true)?;
        println!(
            "WEBP SHAPE {name} canvas={:?} container_frames={} wic_frames={} anmf_bg={:?}",
            info.size,
            info.frames,
            decoder.wic_frame_count().unwrap_or(0),
            info.background,
        );
        let canvas = (decoder.metadata.width, decoder.metadata.height);
        for index in 0..decoder.metadata.frames {
            // 本模块自己解出来的帧矩形像素（内置纯 Rust 解码）。
            let layer = decoder.frame(index, &pool, &|| true)?;
            println!(
                "  frame {index}: anmf_rect={:?} raw_len={} wic_size={:?}",
                layer.rect,
                layer.pixels.data.len(),
                canvas,
            );
            // WIC 动画解码器交回的整幅画布（已合成）。没有 WebP 扩展时（CI）跳过这段实测。
            if let Some(wic) = decoder.wic_canvas(index, &pool)? {
                println!(
                    "  frame {index} wic_grid={} raw_grid={}",
                    grid(&wic, canvas.0),
                    grid(&layer.pixels.data, layer.rect[2]),
                );
                assert_eq!(
                    wic.len(),
                    usize::try_from(canvas.0 * canvas.1 * 4)?,
                    "WIC 交回的是画布尺寸而不是帧尺寸"
                );
            } else {
                println!("  frame {index} wic_grid=unavailable(no WebP Image Extension)");
            }
        }
    }
    assert_eq!(pool.usage().total, 0, "探针退出后不留像素");
    Ok(())
}

#[test]
#[ignore = "测量动画 WebP 的每帧字节、队列深度、credit_peak 与 CPU 峰值（medium 512x256x128、large 2048x1024x4）"]
fn release_webp_animation_memory() -> Result<()> {
    for name in ["webp-anim-medium.webp", "webp-anim-large.webp"] {
        let path = fixture(name);
        crate::image::gif_tests::memory(&format!("{name}-before"))?;
        let pool = CpuMemory::new(ImageBudget::default().cpu_cache_bytes);
        let mut worker = AnimationWorker::new(pool.clone());
        let key = worker.start(Request {
            path,
            selection_generation: 1,
            passes: Some(std::num::NonZeroU32::new(1).unwrap()),
            background: RestoreBackground::Transparent,
        })?;
        wait_state(&worker, |s| s.produced == 2);
        let queued_at_two = worker.snapshot().queued;
        let count = worker.snapshot().metadata.context("缺少元数据")?.frames;
        let worst = worker
            .snapshot()
            .metadata
            .map(|m| m.worst_pixels)
            .unwrap_or_default();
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
        assert_eq!(usage.animation, 0);
        let shutdown = stop(&mut worker)?;
        crate::image::gif_tests::memory(&format!("{name}-after"))?;
        println!(
            "WEBP MEMORY case={name} frames={count} frame_bytes={frame_bytes} worst_pixels={worst} \
             credits_peak={credits_peak} queued_peak={queued_peak} credit_peak={} \
             application_cpu_peak={} animation_peak={} final_bytes={} final_credits={} shutdown_us={}",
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
