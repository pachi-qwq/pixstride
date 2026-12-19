//! 配置文件被外部工具改过之后的验收用例（升级与损坏输入）。
//!
//! 既有覆盖把每个键的「坏值回默认」都钉了一遍，但都是**我们自己写出去的那份文本**的变体。
//! 真实用户会拿记事本 / PowerShell / 别的编辑器去改 `%LOCALAPPDATA%\Pixstride\settings.ini`，
//! 于是带 BOM、CRLF、重复键、行内空白、一整行垃圾、超长行这些形状从没被测过。
//! 这里只喂文本给 `decode`，不碰磁盘与注册表：断言的是「读进去的偏好仍然是一套可用值」，
//! 而不是某个具体回退档位——回退到哪一档是各键自己的既有契约，另有既有用例钉着。

use super::*;
use std::time::{Duration, Instant};

/// 一套「每个键都离开了默认值」的偏好，供往返与键集对照使用。
fn dirtied() -> Preferences {
    Preferences {
        remember_window: false,
        startup_view: ViewMode::NativePixels,
        nearest: true,
        confirm_recycle: true,
        sort: SortOrder {
            key: SortKey::Extension,
            reverse: true,
        },
        language: LanguageChoice::ZhCn,
        boundary: BoundaryMode::Stay,
        info_file_default: InfoFileDefault::Collapsed,
        jump_window: Some(JumpWindow {
            width: 700,
            height: 520,
        }),
        large_cache_dir: Some(PathBuf::from(concat!("E:", r"\pixstride-tiles"))),
        large_cache_gib: 8,
        cache_expiry: CacheExpiry::Days(30),
        ask_before_large_cache: false,
    }
}

#[test]
fn editors_that_write_crlf_and_spaces_still_load_every_key() {
    // CRLF、行首行尾空格、空行、只有换行的段落，都是记事本与 PowerShell 改配置后的常见形状。
    let text = concat!(
        "\r\n",
        "sort = size\r\n",
        "sort_reverse=true \r\n",
        "  language = zh-CN\r\n",
        "\r\n",
        "boundary=wrap\r\n",
        "info_file_default =expanded\r\n",
        "large_cache_gib = 4 \r\n",
        "cache_expiry=30d\r\n",
        "ask_before_large_cache = false\r\n",
        "jump_window= 680x520\r\n",
        "remember_window=false\r\n",
        "startup_native_pixels = true\r\n",
        "nearest_sampling=true\r\n",
        "confirm_recycle=true\r\n",
    );
    let loaded = Preferences::decode(text);
    assert_eq!(loaded.sort.key, SortKey::Size, "带空格的 sort 没读出来");
    assert!(loaded.sort.reverse);
    assert_eq!(loaded.language, LanguageChoice::ZhCn);
    assert_eq!(loaded.boundary, BoundaryMode::Wrap);
    assert_eq!(loaded.info_file_default, InfoFileDefault::Expanded);
    assert_eq!(loaded.large_cache_gib, 4);
    assert_eq!(loaded.cache_expiry, CacheExpiry::Days(30));
    assert!(!loaded.ask_before_large_cache);
    assert_eq!(
        loaded.jump_window,
        Some(JumpWindow {
            width: 680,
            height: 520
        })
    );
    assert!(!loaded.remember_window);
    assert_eq!(loaded.startup_view, ViewMode::NativePixels);
    assert!(loaded.nearest);
    assert!(loaded.confirm_recycle);
}

#[test]
fn the_last_writing_wins_and_garbage_lines_are_dropped_without_losing_the_rest() {
    // 手改配置最常出现的是「同一个键写了两遍」和「粘进来一段不像配置的东西」。
    // 前者按后写的算（与逐行覆盖一致），后者必须整行忽略且不影响同一份文件里的其它键。
    let text = [
        "# 这是注释行",
        "sort=size",
        "sort=name",
        "没有等号的一行",
        "=novalue",
        "unknown_key_from_a_future_version=42",
        "language=ja-JP",
        "language=en",
        "large_cache_gib=99",
        "large_cache_gib=2",
        "[section]",
        "boundary=wrap",
        "",
    ]
    .join("\n");
    let loaded = Preferences::decode(&text);
    assert_eq!(loaded.sort.key, SortKey::Name, "同名键没有按后写的生效");
    assert_eq!(
        loaded.language,
        LanguageChoice::En,
        "同名键没有按后写的生效"
    );
    assert_eq!(loaded.large_cache_gib, 2, "越界值覆盖了后面的合法值");
    assert_eq!(
        loaded.boundary,
        BoundaryMode::Wrap,
        "垃圾行影响了后续键的读取"
    );
    // 值里带 `=` 也只能按第一个 `=` 切：路径与将来可能的字符串键都靠这条口径。
    let line = format!("large_cache_dir={}", concat!("E:", r"\tiles\a=b"));
    assert_eq!(
        Preferences::decode(&line).large_cache_dir,
        Some(PathBuf::from(concat!("E:", r"\tiles\a=b"))),
        "值里的 `=` 被当成键值分隔符了：{line}",
    );
}

#[test]
fn hostile_and_oversized_values_never_produce_an_invalid_preference() {
    // 每个键喂一轮恶意值：不许 panic，也不许交出「枚举之外」的状态。
    let long_line = "x".repeat(4096);
    // 盘符走 `concat!` 拼接（仓库既有写法），避免测试源码里出现可直接定位本机用户的绝对路径。
    let quoted = format!("\"{}\"", concat!("E:", r"\tiles"));
    let junk = [
        "",
        "   ",
        "0",
        "-1",
        "999999999999999999999999",
        "1e9",
        "TRUE",
        "Name",
        "WRAP",
        "null",
        "undefined",
        "NaN",
        "\u{0}",
        "\u{7}",
        quoted.as_str(),
        "..\\..\\windows",
        "C:",
        "relative/path",
        "\\\\?\\UNC\\share\\dir",
        long_line.as_str(),
    ];
    let keys = [
        "sort",
        "sort_reverse",
        "language",
        "boundary",
        "info_file_default",
        "large_cache_gib",
        "cache_expiry",
        "ask_before_large_cache",
        "jump_window",
        "large_cache_dir",
        "remember_window",
        "startup_native_pixels",
        "nearest_sampling",
        "confirm_recycle",
    ];
    for key in keys {
        for value in &junk {
            let line = format!("{key}={value}");
            let loaded = Preferences::decode(&line);
            // 状态合法性：三档枚举、上限区间、目录要么没设要么绝对路径、尺寸要么没记要么正数。
            assert!(
                BoundaryMode::VALUES
                    .iter()
                    .any(|(_, k)| *k == loaded.boundary.key()),
                "{key}={value} 交出了不在表内的 boundary：{:?}",
                loaded.boundary
            );
            assert!(
                InfoFileDefault::VALUES
                    .iter()
                    .any(|(_, k)| *k == loaded.info_file_default.key()),
                "{key}={value} 交出了不在表内的 info_file_default"
            );
            assert!(
                LARGE_CACHE_GIB_RANGE.contains(&loaded.large_cache_gib),
                "{key}={value} 把上限读成了 {}",
                loaded.large_cache_gib
            );
            if let Some(dir) = &loaded.large_cache_dir {
                assert!(dir.is_absolute(), "{key}={value} 交出了相对路径：{dir:?}");
            }
            if let Some(size) = loaded.jump_window {
                assert!(
                    size.width > 0 && size.height > 0,
                    "{key}={value} 交出了非正尺寸：{size:?}"
                );
            }
        }
    }
}

#[test]
fn a_junk_flood_still_decodes_quickly_and_returns_to_the_defaults() {
    // 被脚本或复制粘贴写坏的配置：几十万行垃圾不能拖慢启动，也不能污染默认值。
    let mut text = String::new();
    for index in 0..200_000u32 {
        text.push_str(&format!("key-{index}=<value>  \r\n"));
    }
    text.push_str("language=en\n");
    let started = Instant::now();
    let loaded = Preferences::decode(&text);
    let elapsed = started.elapsed();
    assert_eq!(loaded.language, LanguageChoice::En);
    assert_eq!(loaded.boundary, BoundaryMode::Ask);
    assert_eq!(loaded.cache_expiry, CacheExpiry::Days(90));
    assert!(
        elapsed < Duration::from_secs(5),
        "解析一份被写坏的配置花了 {elapsed:?}，会拖慢启动"
    );
}

#[test]
fn every_field_the_struct_persists_has_a_pinned_key_in_the_file() {
    // 键名是对用户的契约：改名等于丢配置。这里把「哪个字段落在哪个键上」这张表钉死，
    // 将来加字段忘了持久化、或者顺手改了键名，这条用例会先红。
    let encoded = dirtied().encode();
    let written: Vec<&str> = encoded
        .lines()
        .filter_map(|line| line.split_once('=').map(|(key, _)| key))
        .collect();
    let expected = [
        "sort",
        "sort_reverse",
        "language",
        "boundary",
        "info_file_default",
        "large_cache_gib",
        "cache_expiry",
        "ask_before_large_cache",
        "jump_window",
        "large_cache_dir",
        "remember_window",
        "startup_native_pixels",
        "nearest_sampling",
        "confirm_recycle",
    ];
    assert_eq!(written, expected, "settings.ini 的键集或键序发生了变化");
    // 每个 PrefField 都要能在文件里找到自己的落点（`startup_view` 走 startup_native_pixels 那一档）。
    for field in PrefField::ALL {
        let key = match field {
            PrefField::StartupView => "startup_native_pixels",
            PrefField::Nearest => "nearest_sampling",
            PrefField::Sort => "sort",
            other => other.name(),
        };
        assert!(
            written.contains(&key),
            "{:?} 字段没有对应的落盘键，改它重启就没了",
            field.name()
        );
    }
    // 写出去的东西必须读得回来：这条是「新版本读自己写出的配置」的最小闭环。
    let round = Preferences::decode(&encoded);
    assert_eq!(round, dirtied());
}

/// BOM 过的 settings.ini：首行键必须照常读出来，且只剥掉开头的那一个 U+FEFF。
///
/// 触发路径真实存在——Windows PowerShell 5.1 的 `Set-Content -Encoding UTF8` 默认在文件首写 BOM，
/// 用户照着论坛帖子脚本改配置就会踩到。`str::trim` 不把 U+FEFF 算作空白，所以剥离必须由
/// `decode` 自己做，而且只能剥**一个**：多剥会把用户数据当成编码标记。
#[test]
fn a_utf8_bom_must_not_swallow_the_first_key() -> Result<()> {
    // 1. 纯字符串口径：首行不再被丢。
    let text = format!("\u{FEFF}{}\n", "sort=size");
    let loaded = Preferences::decode(&text);
    assert_eq!(
        loaded.sort.key,
        SortKey::Size,
        "带 BOM 的配置第一行被丢掉了：读到 {:?}",
        loaded.sort.key
    );

    // 2. 实测读文件这一条路：写进磁盘、按 `load`/`save_change` 相同的 `fs::read_to_string`
    //    取回、再交给 `decode`。（`user_state_dir()` 在 cfg(test) 下恒为 None，所以目录解析
    //    这一段在测试里点不到；这里覆盖的是「磁盘字节 → 偏好」的全部逻辑。）
    let directory = crate::large::stream::tests::root("bom-file-read");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join("settings.ini");
    let with_bom = "\u{FEFF}sort=size\r\nlanguage=zh-CN\r\nboundary=wrap\r\nlarge_cache_gib=4\r\n\
                    cache_expiry=30d\r\nask_before_large_cache=false\r\njump_window=680x520\r\n\
                    remember_window=false\r\nnearest_sampling=true\r\n";
    std::fs::write(&path, with_bom)?;
    let from_disk = Preferences::decode(&std::fs::read_to_string(&path)?);
    assert_eq!(from_disk.sort.key, SortKey::Size, "首行 sort 仍然被吃掉");
    assert!(!from_disk.sort.reverse, "样本没写 sort_reverse，应保持默认");
    assert_eq!(from_disk.language, LanguageChoice::ZhCn);
    assert_eq!(from_disk.boundary, BoundaryMode::Wrap);
    assert_eq!(from_disk.large_cache_gib, 4);
    assert_eq!(from_disk.cache_expiry, CacheExpiry::Days(30));
    assert!(!from_disk.ask_before_large_cache);
    assert_eq!(
        from_disk.jump_window,
        Some(JumpWindow {
            width: 680,
            height: 520
        })
    );
    assert!(!from_disk.remember_window);
    assert!(from_disk.nearest);

    // 3. 不带 BOM 的普通配置逐键不变：剥离不能顺手改动任何其它读取结果。
    assert_eq!(
        Preferences::decode(with_bom.strip_prefix('\u{FEFF}').expect("样本自带 BOM")),
        from_disk,
        "带 BOM 与不带 BOM 的同一份配置读出了不同结果"
    );
    let plain = dirtied();
    assert_eq!(
        Preferences::decode(&plain.encode()),
        plain,
        "无 BOM 的往返被改动"
    );

    // 4. 只剥开头一个：第二个 FEFF 属于文本内容，键名照旧应当读不出来。
    assert_eq!(
        Preferences::decode("\u{FEFF}\u{FEFF}sort=size").sort.key,
        SortKey::Name,
        "第二个 U+FEFF 也被剥掉了，剥得比约定更多"
    );

    // 5. 文本中间的 FEFF 不得被误剥：它出现在路径值里时要原样保留。
    let mid = format!("sort=size\nlarge_cache_dir={}x", concat!("E:", r"\tiles\"))
        .replace("tiles\\", "tiles\u{FEFF}\\");
    let decoded = Preferences::decode(&mid);
    assert_eq!(decoded.sort.key, SortKey::Size, "首行不受中间 FEFF 影响");
    let kept = decoded
        .large_cache_dir
        .expect("中间带 FEFF 的路径应当被保留");
    assert!(
        kept.to_string_lossy().contains('\u{FEFF}'),
        "值中间的 U+FEFF 被误剥：{kept:?}"
    );
    assert!(
        mid.lines()
            .nth(1)
            .expect("样本有第二行")
            .contains('\u{FEFF}')
    );

    std::fs::remove_dir_all(&directory)?;
    Ok(())
}

#[test]
fn utf16_bytes_are_not_mistaken_for_a_readable_settings_file() {
    // 钉住本次修复的边界：UTF-16LE 写出的 settings.ini 不是合法 UTF-8，
    // `fs::read_to_string` 会直接失败，剥一个首字符救不了它。
    // 也就是说「BOM 容忍」不等于「任意编码都吃得下」，这条要能被后来人看见。
    let utf16: Vec<u8> = "\u{FEFF}sort=size"
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    assert!(
        String::from_utf8(utf16).is_err(),
        "UTF-16LE 字节不该被当成合法 UTF-8"
    );
}
