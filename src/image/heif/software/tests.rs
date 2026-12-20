//! 对照合成图编码前的 RGB 码值，另检查损坏、错误标记和分配前拒绝。
use super::*;

use crate::image::memory;
use std::path::Path;

const SAMPLE: &str = "tests/fixtures/pq12.heic";

fn fixture() -> Vec<u8> {
    std::fs::read(SAMPLE).unwrap()
}

const BYTES: usize = 512 * 64 * 8;

fn nits(pq: u16) -> f64 {
    let p = (f64::from(pq) / 65535.).powf(32. / 2523.);
    10000. * ((p - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * p)).powf(16384. / 2610.)
}

#[test]
fn every_pixel_and_highlights() {
    let pool = memory::CpuMemory::new(4 * 1024 * 1024);
    let (mut out, _charge) =
        memory::allocate(BYTES, pool.reserve(BYTES as u64, false).unwrap()).unwrap();
    assert!(
        copy_pq12(
            Path::new(SAMPLE),
            512,
            64,
            &mut out,
            &mut |len| memory::allocate(len, pool.reserve(len as u64, false)?),
            &|| true
        )
        .unwrap()
    );
    assert_eq!(pool.usage().total, BYTES as u64);
    assert!(pool.usage().peak > BYTES as u64);
    println!("charged peak={}", pool.usage().peak);
    let mut worst = [0; 2];
    let mut original_gate = 0;
    let mut levels = std::collections::BTreeSet::new();
    for (i, pixel) in out.as_chunks::<8>().0.iter().enumerate() {
        let (x, y) = (i % 512, i / 512);
        let rgba = [0, 2, 4, 6].map(|j| u16::from_le_bytes([pixel[j], pixel[j + 1]]));
        assert_eq!(rgba[3], 65535);
        let index = usize::from(y >= 32);
        let source = if y < 32 {
            [x + 256; 3]
        } else {
            [[800, 180, 180], [180, 800, 180], [180, 180, 800], [900; 3]][x / 128]
        };
        for (value, src) in rgba.into_iter().zip(source) {
            let expected = ((4 * src * 65535 + 2047) / 4095) as u16;
            worst[index] = worst[index].max(value.abs_diff(expected));
            original_gate = original_gate.max(value.abs_diff((src * 65535 / 1023) as u16));
        }
        if y == 8 {
            levels.insert(rgba[0]);
        }
        if (y == 8 && matches!(x, 0 | 256 | 511)) || (y == 48 && x % 128 == 64) {
            println!("({x},{y}) RGBA16={rgba:?} PQ R={:.4} nit", nits(rgba[0]));
        }
    }
    println!(
        "pixels=32768 levels={} maximum error gray/bars={worst:?} legacy maximum={original_gate}",
        levels.len()
    );
    assert_eq!(levels.len(), 512);
    assert_eq!(worst[0], 0);
    assert!(worst[1] <= 32);
    assert!(original_gate <= 4 * 65);
}

#[test]
fn refuses_truncation_and_wrong_properties() {
    let data = fixture();
    for n in 0..data.len() {
        assert!(Plan::inspect(&data[..n], BYTES).is_err(), "长度 {n}");
    }
    // 改变同一合成样本的主图、偏移、位深、原色、传递函数、范围、属性关联和切片长度。
    for offset in [
        0x97, 0x5c, 0xc1, 0xc2, 0x12b, 0x12d, 0x12f, 0x130, 0x152, 0x16b, 0x177,
    ] {
        let mut bad = data.clone();
        bad[offset] ^= 1;
        assert!(Plan::inspect(&bad, BYTES).is_err(), "偏移 {offset:x}");
    }
}

#[test]
fn checks_budgets_before_writing() {
    let mut data = fixture();
    for cap in [BYTES / 2, BYTES - 1] {
        assert!(matches!(Plan::inspect(&data, cap), Err(Error::Limit)));
    }
    let plan = Plan::inspect(&data, BYTES).unwrap();
    let mut dst = vec![0x55; BYTES];
    assert_eq!(
        plan.decode_limited(&mut dst[1..], u64::MAX),
        Err(Error::Limit)
    );
    assert_eq!(plan.decode_limited(&mut dst, 1), Err(Error::Limit));
    // 容器声称宽度只有 256，实际 SPS 宽度仍为 512。
    data[0x13f] = 1;
    let forged = Plan::inspect(&data, BYTES).unwrap();
    assert_eq!(forged.dimensions(), (256, 64));
    assert_eq!(
        forged.decode_limited(&mut dst[..BYTES / 2], u64::MAX),
        Err(Error::Unsupported)
    );
    data[0x140..0x145].copy_from_slice(&[0, 0, 0, 0, 128]);
    let forged = Plan::inspect(&data, BYTES).unwrap();
    assert_eq!(forged.dimensions(), (256, 128));
    assert_eq!(
        forged.decode_limited(&mut dst, u64::MAX),
        Err(Error::Unsupported)
    );
    assert!(dst.iter().all(|&b| b == 0x55));
    data.resize(MAX_INPUT + 1, 0);
    assert!(matches!(Plan::inspect(&data, BYTES), Err(Error::Limit)));
}

#[test]
fn refuses_unavailable_pool_and_cancellation() {
    let mut dst = vec![0x55; BYTES];
    let pool = memory::CpuMemory::new(8192);
    let mut allocate = |len| memory::allocate(len, pool.reserve(len as u64, false)?);
    assert!(
        copy_pq12(Path::new(SAMPLE), 512, 64, &mut dst, &mut allocate, &|| {
            true
        })
        .is_err()
    );
    assert_eq!(pool.usage().total, 0);
    assert!(
        copy_pq12(Path::new(SAMPLE), 512, 64, &mut dst, &mut allocate, &|| {
            false
        })
        .is_err()
    );
    assert!(
        !copy_pq12(
            Path::new(SAMPLE),
            256,
            128,
            &mut dst,
            &mut allocate,
            &|| true
        )
        .unwrap()
    );
    assert!(
        !copy_pq12(
            Path::new("tests/fixtures/pq10.heic"),
            512,
            64,
            &mut dst,
            &mut allocate,
            &|| true
        )
        .unwrap()
    );
    assert!(dst.iter().all(|&x| x == 0x55));
}

#[test]
fn accepts_complete_wavefront_but_not_tiles() {
    let mut data = fixture();
    let plan = Plan::inspect(&data, BYTES).unwrap();
    let pps = plan.0.sets[2];
    let offset = data.windows(pps.len()).position(|x| x == pps).unwrap();
    let slice = data.len() - plan.0.slice.len();
    let mut expected = vec![0; BYTES];
    plan.decode_limited(&mut expected, u64::MAX).unwrap();

    // 自制图仅有一行 CTB，启用 WPP 后入口偏移数量仍为 0。
    // 原来的字节对齐位改作 ue(0)，下一位设为新的对齐位，切片数据不变。
    data[offset + 4] |= 0x02;
    assert_eq!(data[slice + 4], 0xb8);
    data[slice + 4] = 0xbc;
    let mut out = vec![0x55; BYTES];
    Plan::inspect(&data, BYTES)
        .unwrap()
        .decode_limited(&mut out, u64::MAX)
        .unwrap();
    assert_eq!(out, expected);

    for flags in [0x04, 0x06] {
        data[offset + 4] = (data[offset + 4] & !0x06) | flags;
        out.fill(0x55);
        assert_eq!(
            Plan::inspect(&data, BYTES)
                .unwrap()
                .decode_limited(&mut out, u64::MAX),
            Err(Error::Unsupported)
        );
        assert!(out.iter().all(|&v| v == 0x55));
    }
}

#[test]
fn exact_pool_limit_and_last_cancel_release_charges() {
    let f = fixture().len();
    let limit = BYTES + 2 * (BYTES * 2 + 512 * 1024) + 5 * f;
    for (available, cancel) in [(limit - 1, false), (limit, false), (limit, true)] {
        let pool = memory::CpuMemory::new(available as u64);
        let (mut dst, charge) =
            memory::allocate(BYTES, pool.reserve(BYTES as u64, false).unwrap()).unwrap();
        let calls = std::cell::Cell::new(0);
        let result = copy_pq12(
            Path::new(SAMPLE),
            512,
            64,
            &mut dst,
            &mut |len| memory::allocate(len, pool.reserve(len as u64, false)?),
            &|| {
                calls.set(calls.get() + 1);
                !cancel || calls.get() < 3
            },
        );
        if available < limit {
            assert!(result.is_err());
            assert!(dst.iter().all(|&v| v == 0));
        } else {
            assert_eq!(pool.usage().peak, limit as u64);
            if cancel {
                assert!(
                    result
                        .unwrap_err()
                        .downcast_ref::<crate::image::DecodeCancelled>()
                        .is_some()
                );
            } else {
                assert!(result.unwrap());
            }
        }
        assert_eq!(pool.usage().total, BYTES as u64);
        drop(dst);
        drop(charge);
        assert_eq!(pool.usage().total, 0);
    }
}

/// 容器和 SPS 同时改为 96 行，原来的切片在第一行 CTB 后正常终止。
/// 仅检查尺寸和解码错误时，后 32 行会被补成中灰并错误地返回成功。
#[test]
fn rejects_missing_ctb_row_before_writing() {
    let mut data = fixture();
    // 自制图的高度 64 和 96 的 Exp-Golomb 码等长，无需调整 NAL 长度。
    data[0xfc] = 0x06;
    data[0x144] = 96;
    let mut dst = vec![0x55; 512 * 96 * 8];
    let plan = Plan::inspect(&data, dst.len()).unwrap();
    assert_eq!(plan.dimensions(), (512, 96));
    assert_eq!(plan.decode_limited(&mut dst, u64::MAX), Err(Error::Decode));
    assert!(dst.iter().all(|&b| b == 0x55));
}
