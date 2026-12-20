//! 检查旧版和外部编辑过的 settings.ini，包括 BOM、换行符、重复键和损坏的行。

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
    // 键名变化会让旧配置无法读取，单测直接检查写出的键名。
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
    let round = Preferences::decode(&encoded);
    assert_eq!(round, dirtied());
}

#[test]
fn a_utf8_bom_must_not_swallow_the_first_key() -> Result<()> {
    let directory = crate::large::stream::tests::root("bom-file-read");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join("settings.ini");
    let plain = concat!(
        "sort=size\r\nremember_window=false\r\nlarge_cache_dir=",
        "E:",
        "\\tiles\\a\u{feff}b\r\n"
    );
    std::fs::write(&path, format!("\u{feff}{plain}"))?;
    let from_disk = Preferences::decode(&std::fs::read_to_string(&path)?);
    std::fs::remove_file(&path)?;
    std::fs::remove_dir(&directory)?;

    assert_eq!(from_disk.sort.key, SortKey::Size);
    assert!(!from_disk.remember_window);
    assert_eq!(from_disk, Preferences::decode(plain));
    assert!(
        from_disk
            .large_cache_dir
            .unwrap()
            .to_string_lossy()
            .contains("a\u{feff}b")
    );
    assert_eq!(
        Preferences::decode("\u{feff}\u{feff}sort=size").sort.key,
        SortKey::Name
    );
    Ok(())
}
