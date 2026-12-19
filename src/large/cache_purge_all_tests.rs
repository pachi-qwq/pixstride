//! 「清空缓存」按钮与缓存占用读数的端到端用例。
//!
//! 既有覆盖只测了按时间清理（`purge_expired`）与恢复路径（`recovery_tests`）；设置页那颗
//! 「清空缓存」走的是 `purge_all`，之前一条用例都没有。这里补的是用户真会遇到的形状：
//! 刚建的缓存也要删掉、上次崩溃留下的半成品要跟着清、归属不明的一律不碰、
//! 正被活动 Reader 占用的那条按「保留」计入而不是让整次清空报错，
//! 以及清空后同一张图还能重建并在第二次命中。

use super::*;
use crate::large::stream::tests::{generate, root};

/// 造一条能证明归属的自有缓存：目录名合规 + `owner` 内容等于 MAGIC。
/// 不写 index/pixels 的真实格式，因为 `purge_all` 只认归属，不校验内容。
fn owned_entry(root: &Path, name: &str, pixels: usize, index: usize) -> Result<PathBuf> {
    let directory = root.join(name);
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("owner"), MAGIC)?;
    fs::write(directory.join("pixels.bin"), vec![0u8; pixels])?;
    fs::write(directory.join("index.bin"), vec![0u8; index])?;
    Ok(directory)
}

#[test]
fn purge_all_clears_every_owned_entry_regardless_of_age() -> Result<()> {
    let root = root("purge-all-owned");
    let cache_root = root.join("tiles");
    fs::create_dir_all(&cache_root)?;

    // 三条自有缓存：刚建的、昨天的、上次崩溃留下的半成品。按时间清理由它们都还没到期，
    // 「清空缓存」不看时间，三条都要走。
    let fresh = owned_entry(&cache_root, "cache-fresh", 4096, 1024)?;
    let recent = owned_entry(&cache_root, "cache-recent", 2048, 512)?;
    let partial = owned_entry(&cache_root, ".build-crashed", 1024, 256)?;

    // 四类归属不明的成员：一个都不许动，也不许计入保留数。
    let foreign = cache_root.join("someone-elses-folder");
    fs::create_dir_all(&foreign)?;
    fs::write(foreign.join("pixels.bin"), vec![0u8; 8192])?;
    let no_owner = owned_entry(&cache_root, "cache-no-owner", 8192, 2048)?;
    fs::remove_file(no_owner.join("owner"))?;
    let wrong_name = cache_root.join("tiles-legacy");
    fs::create_dir_all(&wrong_name)?;
    fs::write(wrong_name.join("owner"), MAGIC)?;
    fs::write(wrong_name.join("pixels.bin"), vec![0u8; 8192])?;
    // 根目录下的散装文件（名字看着也像我们的）：不是目录，不算成员。
    fs::write(cache_root.join("cache-stray.bin"), b"stray")?;

    let usage_before = usage(&cache_root)?;
    assert_eq!(usage_before.entries, 3, "占用读数与清理共用同一套归属判定");
    assert_eq!(usage_before.bytes, 4096 + 1024 + 2048 + 512 + 1024 + 256);

    let report = purge_all(&cache_root)?;
    assert_eq!(report.removed_entries, 3);
    assert_eq!(report.removed_bytes, usage_before.bytes);
    assert_eq!(
        report.retained_entries, 0,
        "归属不明的成员不该被算成「看过并保留」"
    );
    assert_eq!(report.retained_bytes, 0);

    assert!(!fresh.exists() && !recent.exists() && !partial.exists());
    assert!(foreign.exists(), "外来目录被删了——这是安全性质");
    assert!(no_owner.exists(), "证明不了归属的目录被删了");
    assert!(wrong_name.exists(), "命名不合规的目录被删了");
    assert_eq!(fs::read(cache_root.join("cache-stray.bin"))?, b"stray");

    // 清空之后占用读数归零，再点一次是空操作（幂等）。
    let usage_after = usage(&cache_root)?;
    assert_eq!(usage_after, CacheUsage::default());
    assert_eq!(purge_all(&cache_root)?, PurgeReport::default());
    assert!(
        cache_root.exists(),
        "清空只删成员，不把用户的缓存根目录一起删掉"
    );

    cleanup_root(root)?;
    Ok(())
}

#[test]
fn purge_all_keeps_an_entry_held_by_an_active_reader_and_still_finishes() -> Result<()> {
    // 真实场景：大图正显示着，用户去设置页点「清空缓存」。
    // 正被占用的那条必须按「保留」计入并继续清其余条目，而不是让整次清空失败。
    let test = root("purge-all-busy");
    let image = test.join("held.png");
    let cache_root = test.join("tiles");
    generate(&image, 33, 17)?;
    let (held, report) = build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
    assert!(!report.cache_hit);
    let held_directory = held.directory.clone();
    owned_entry(&cache_root, "cache-extra", 2048, 512)?;
    owned_entry(&cache_root, ".build-extra", 1024, 256)?;

    let summary = purge_all(&cache_root)?;
    assert_eq!(
        summary.retained_entries, 1,
        "占用中的那条要按保留计入，而不是报错或假装删掉了"
    );
    assert_eq!(
        summary.retained_bytes,
        held.plan.bytes + fs::metadata(held_directory.join("index.bin"))?.len()
    );
    assert_eq!(summary.removed_entries, 2, "其余自有条目照常清掉");
    assert!(held_directory.join("owner").exists() && held_directory.join("pixels.bin").is_file());
    assert!(!cache_root.join("cache-extra").exists());
    assert!(!cache_root.join(".build-extra").exists());
    // 保留不等于坏数据：正被读的那条仍能逐块读回真实像素。
    for id in 0..held.plan.tiles.len() {
        held.read_tile(id)?;
    }

    // 租约放掉后再点一次，缓存真正清空。
    drop(held);
    assert_eq!(purge_all(&cache_root)?.removed_entries, 1);
    assert_eq!(usage(&cache_root)?, CacheUsage::default());

    cleanup_root(test)?;
    Ok(())
}

#[test]
fn purge_all_on_a_missing_root_creates_nothing_and_reports_nothing() -> Result<()> {
    // 用户从没打开过大图时，设置页的「清空缓存」也会跑到这条路径。
    let root = root("purge-all-missing").join("not-created");
    let report = purge_all(&root)?;
    assert_eq!(report, PurgeReport::default());
    assert!(!root.exists(), "清空不该顺手把缓存根目录建出来");
    assert_eq!(usage(&root)?, CacheUsage::default());
    Ok(())
}

#[test]
fn image_cache_rebuilds_after_a_purge_and_hits_on_the_next_open() -> Result<()> {
    // 清空 → 重新打开同一张图 → 必须重建（而不是命中已删的幽灵路径），
    // 再打开一次要命中新缓存。这条链是「清空缓存」唯一的用户可见验收点。
    let test = root("purge-all-rebuild");
    let image = test.join("source.png");
    let cache_root = test.join("tiles");
    generate(&image, 400, 260)?;

    let (first, first_report) =
        build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
    assert!(!first_report.cache_hit);
    let first_directory = first.directory.clone();
    drop(first);
    assert!(first_directory.exists());

    assert_eq!(purge_all(&cache_root)?.removed_entries, 1);
    assert!(!first_directory.exists(), "删掉的目录不能还留在盘上");

    let (second, second_report) =
        build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
    assert!(!second_report.cache_hit, "清空之后不许谎报命中");
    let second_directory = second.directory.clone();
    assert!(second_directory.exists(), "重建要真正把缓存落盘");
    for id in 0..second.plan.tiles.len() {
        second.read_tile(id)?;
    }
    drop(second);

    let (third, third_report) =
        build_or_open(&image, &cache_root, CacheBudget::default(), || true)?;
    assert!(
        third_report.cache_hit,
        "重建出来的缓存必须能被下一次打开复用"
    );
    assert_eq!(third.directory, second_directory);
    drop(third);

    cleanup_root(test)?;
    Ok(())
}
