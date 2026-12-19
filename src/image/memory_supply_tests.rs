//! 低内存与并发计费的验收用例。
//!
//! 既有两条用例证明了「最后一个持有者才归还」和「动画子额度是总额度的一部分」，
//! 但用户真会遇到的三种失败形状还没有被钉住：
//! 小额度池（动画子额度会被总额度夹住）、分配在**记账之后**才失败
//! （票据若没随 `Result` 一起回滚，池子会被永久啃掉一块，越缺内存越开不出图），
//! 以及多个 Worker 同时抢最后一块额度时的不超卖。峰值水位也没人核对过，
//! 而诊断面板上报给用户的正是这两个数字。

use super::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn a_small_pool_clamps_the_animation_subquota_instead_of_inventing_budget() -> Result<()> {
    // 总额度小于 ANIMATION_LIMIT 时，动画子额度只能等于总额度：
    // 否则「子额度」会变成第二份内存，实际用量翻倍。
    let pool = CpuMemory::new(64);
    assert_eq!(pool.animation_limit(), 64);
    let animation = pool.reserve(64, true)?;
    assert_eq!(pool.usage().animation, 64);
    assert_eq!(pool.usage().total, 64);
    // 子额度用满以后，普通额度也不能再从动画这一份里借。
    assert!(pool.reserve(1, true).is_err());
    drop(animation);
    assert_eq!(pool.usage().total, 0);
    let ordinary = pool.reserve(40, false)?;
    assert!(
        pool.reserve(25, true).is_err(),
        "动画只能再用剩下的 24 字节"
    );
    assert_eq!(pool.usage().animation, 0);
    drop(ordinary);
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn absurd_and_empty_requests_leave_the_ledger_untouched() -> Result<()> {
    // u64 上溢、零字节请求这两档都不许改动账本，也不许 panic。
    let pool = CpuMemory::new(1024);
    assert!(pool.reserve(u64::MAX, false).is_err());
    assert!(pool.reserve(u64::MAX, true).is_err());
    assert_eq!((pool.usage().total, pool.usage().animation), (0, 0));
    let nothing = pool.reserve(0, true)?;
    assert_eq!((pool.usage().total, pool.usage().animation), (0, 0));
    drop(nothing);
    assert_eq!((pool.usage().total, pool.usage().animation), (0, 0));
    assert_eq!((pool.usage().peak, pool.usage().animation_peak), (0, 0));
    // 刚好用满、再多一字节就拒：边界是 <=，不是 <。
    let full = pool.reserve(1024, false)?;
    assert!(pool.reserve(1, false).is_err());
    assert_eq!(pool.usage().total, 1024);
    drop(full);
    assert_eq!(pool.usage().total, 0);
    Ok(())
}

#[test]
fn an_allocation_that_fails_after_the_charge_returns_the_reservation() -> Result<()> {
    // 真实低内存路径：账本先记上，`Vec` 的 `try_reserve_exact` 才失败。
    // 票据必须随 `Err` 一起回滚，否则每次分配失败都永久扣掉一块额度。
    let pool = CpuMemory::new(usize::MAX as u64);
    let requested = 1usize << 55; // 32 PiB：任何真实机器都拿不到，只用来触发分配失败。
    let charge = pool.reserve(requested as u64, false)?;
    assert_eq!(pool.usage().total, requested as u64);
    let error = allocate(requested, charge).expect_err("这么大的像素缓冲不可能分配成功");
    assert!(
        format!("{error:#}").contains("alloc"),
        "分配失败要交出真实的分配器错误：{error:#}"
    );
    assert_eq!(pool.usage().total, 0, "分配失败后额度必须原样归还");
    // 归还之后池子仍然可用：没有留下「记账未回滚」的空洞。
    let next = pool.reserve(4096, false)?;
    let (pixels, _charge) = allocate(4096, next)?;
    assert_eq!(pixels.len(), 4096);
    assert_eq!(pool.usage().total, 4096);
    Ok(())
}

#[test]
fn mismatched_charge_is_refused_before_any_pixels_are_handed_out() -> Result<()> {
    // `allocate` 只接受与票据同数的请求：错配会让账本与真实存活量分叉。
    let pool = CpuMemory::new(4096);
    let charge = pool.reserve(1024, false)?;
    let error = allocate(2048, charge).expect_err("票据与请求字节数不符必须被拒");
    assert!(error.to_string().contains("不符"), "{error:#}");
    assert_eq!(pool.usage().total, 0, "被拒的票据同样完成归还");
    Ok(())
}

#[test]
fn concurrent_workers_cannot_oversubscribe_the_last_of_the_pool() -> Result<()> {
    // 动画 MTA、WIC Worker、Tile Worker 共用同一个池子。8 条线程同刻抢 5 份 1 MiB 额度：
    // 成功数必须正好等于容量，账本必须一分不差，也不许 panic 或死锁。
    const MIB: u64 = 1024 * 1024;
    let pool = CpuMemory::new(5 * MIB);
    let threads = 8usize;
    let barrier = Arc::new(std::sync::Barrier::new(threads));
    let granted = Arc::new(AtomicUsize::new(0));
    let refused = Arc::new(AtomicUsize::new(0));
    // 关键设计：抢到的票据要**一直握着**，直到 8 条线程都试过为止。
    // 若各线程抢完就放手，后跑的线程看到的是已归还的额度，8 笔全成功也合规——
    // 那样这条用例测的就不是"同时持有下的不超卖"了。
    let held: Arc<Mutex<Vec<Charge>>> = Arc::new(Mutex::new(Vec::new()));
    let settled = Arc::new(std::sync::Barrier::new(threads));
    let mut handles = Vec::new();
    for _ in 0..threads {
        let pool = pool.clone();
        let barrier = Arc::clone(&barrier);
        let settled = Arc::clone(&settled);
        let granted = Arc::clone(&granted);
        let refused = Arc::clone(&refused);
        let held = Arc::clone(&held);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            match pool.reserve(MIB, false) {
                Ok(charge) => {
                    held.lock().unwrap_or_else(|e| e.into_inner()).push(charge);
                    granted.fetch_add(1, Ordering::SeqCst);
                }
                Err(_) => {
                    refused.fetch_add(1, Ordering::SeqCst);
                }
            }
            // 所有线程都给出结论之后再松手。
            settled.wait();
        }));
    }
    for handle in handles {
        handle.join().expect("计费线程不许 panic");
    }
    let successes = granted.load(Ordering::SeqCst);
    assert_eq!(
        successes + refused.load(Ordering::SeqCst),
        threads,
        "每条线程都要有结论"
    );
    assert_eq!(successes, 5, "并发同时持有下，成功数必须正好等于额度容量");
    assert_eq!(
        pool.usage().total,
        5 * MIB,
        "账本必须与真实持有的票据一一对应"
    );
    assert_eq!(pool.usage().peak, 5 * MIB, "峰值水位要记到真实发生过的高点");
    held.lock().unwrap_or_else(|e| e.into_inner()).clear();
    assert_eq!(pool.usage().total, 0, "全部票据释放后账本归零");
    Ok(())
}

#[test]
fn peak_water_marks_survive_release_for_the_diagnostics_panel() -> Result<()> {
    // 诊断面板报的是「历史峰值」，不是当前用量；若释放时被清零，
    // 用户就看到一次内存压力被完全抹掉。
    let pool = CpuMemory::new(1000);
    let big = pool.reserve(900, false)?;
    // 总额度只剩 100，动画子额度再大也只能记到 100：这一笔若成功就说明子额度被当成了额外额度。
    let animation = pool.reserve(100, true)?;
    assert!(pool.reserve(1, true).is_err());
    assert_eq!(pool.usage().total, 1000);
    assert_eq!(pool.usage().animation, 100);
    drop(big);
    drop(animation);
    assert_eq!(pool.usage().total, 0);
    assert_eq!(pool.usage().peak, 1000, "总额度峰值在释放后仍要留在账上");
    assert_eq!(pool.usage().animation_peak, 100, "动画峰值同理");

    // 峰值只随成功记账上涨，拒绝记录不改动任何水位。
    assert!(pool.reserve(2000, false).is_err());
    assert_eq!(pool.usage().peak, 1000);
    assert_eq!(pool.usage().animation_peak, 100);
    Ok(())
}
