//! 压缩包的 1.0 验收用例：目录审计、资源上限、被改过的成员形状，以及「换一包继续看」这条真实路径。
//!
//! 已有的四条用例覆盖了正常包、单页超长与 CRC 损坏；这里补齐的是**没有现成覆盖的入口**：
//! 条目数量上限、成员名预算、暂存页并发上限、越界页码、加密/异形压缩/软链/纯目录成员、
//! EOCD 谎报、数据区间重叠、非 UTF-8 成员名（国产扫图包常见）与跨包切换。
//! 断言只看外部可观察的结果：错误文案、索引出的成员清单、临时页文件的真实字节，以及临时目录残留。

use super::*;
use crate::image::ComMta;
use crate::image::gif_tests::Directory;
use crate::image::orientation_tests::decode;
use rawzip::path::EntryPath;
use std::io::Write;

/// 本地文件头、中央目录记录与 EOCD 的签名。四个字节在合成载荷里刻意不出现，
/// 便于按签名定位后直接改字段。
const LOCAL: &[u8; 4] = b"PK\x03\x04";
const CENTRAL: &[u8; 4] = b"PK\x01\x02";
const EOCD: &[u8; 4] = b"PK\x05\x06";

/// 一个成员的形状。名字按**原始字节**给出，这样才造得出非 UTF-8 的 GBK 包名。
enum Member<'a> {
    File(&'a [u8], &'a [u8]),
    Dir(&'a [u8]),
}

impl<'a> Member<'a> {
    fn file(name: &'a [u8], data: &'a [u8]) -> Self {
        Self::File(name, data)
    }

    fn dir(name: &'a [u8]) -> Self {
        Self::Dir(name)
    }
}

/// 用 Stored 写出一个最小可用的 ZIP。名字走 `EntryPath::verbatim`，
/// 免得写入器顺手替我们补上 UTF-8 标志位，把要测的形状洗成正常形状。
fn zip_of(members: &[Member<'_>]) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    {
        let mut archive = rawzip::ZipArchiveWriter::new(&mut output);
        for member in members {
            match member {
                Member::File(name, data) => {
                    let (mut file, config) =
                        archive.new_file(EntryPath::verbatim(*name)).start()?;
                    let mut writer = config.wrap(&mut file);
                    writer.write_all(data)?;
                    let (_, descriptor) = writer.finish()?;
                    file.finish(descriptor)?;
                }
                Member::Dir(name) => {
                    archive.new_dir(EntryPath::verbatim(*name)).create()?;
                }
            }
        }
        archive.finish()?;
    }
    Ok(output)
}

/// 第 `nth` 个签名的起始偏移。数量对不上说明夹具本身错了，直接 panic 把问题暴露在断言之前。
fn nth_signature(bytes: &[u8], sig: &[u8; 4], nth: usize) -> usize {
    let mut cursor = 0usize;
    for index in 0..=nth {
        let found = bytes[cursor..]
            .windows(4)
            .position(|window| window == *sig)
            .unwrap_or_else(|| {
                panic!(
                    "夹具里找不到第 {} 个 {:?} 签名（已扫到偏移 {cursor}）",
                    index + 1,
                    std::str::from_utf8(sig).unwrap_or_default()
                )
            });
        if index == nth {
            return cursor + found;
        }
        cursor += found + 1;
    }
    unreachable!()
}

/// 最后一个 EOCD 的起始偏移（载荷里可能混进伪签名，所以从尾部找）。
fn eocd_offset(bytes: &[u8]) -> usize {
    bytes
        .windows(4)
        .rposition(|window| window == *EOCD)
        .expect("夹具没有 EOCD")
}

fn patch_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn patch_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// 给第 `nth` 个成员同时打上加密标志位（本地头 + 中央目录），与真实打包工具的写法一致。
fn mark_encrypted(bytes: &mut [u8], nth: usize) {
    let local = nth_signature(bytes, LOCAL, nth);
    let central = nth_signature(bytes, CENTRAL, nth);
    patch_u16(bytes, local + 6, 1);
    patch_u16(bytes, central + 8, 1);
}

/// 把第 `nth` 个成员声称成 BZIP2（方式 12）——本项目的索引只接收 Stored 与 Deflate。
fn mark_method(bytes: &mut [u8], nth: usize, method: u16) {
    let local = nth_signature(bytes, LOCAL, nth);
    let central = nth_signature(bytes, CENTRAL, nth);
    patch_u16(bytes, local + 8, method);
    patch_u16(bytes, central + 10, method);
}

/// 把第 `nth` 个成员伪装成 Unix 符号链接：中央目录的「制作版本」高字节声明 UNIX，
/// 外部属性塞进 `S_IFLNK | 0777`。`EntryMode::is_symlink` 只认这个组合。
fn mark_symlink(bytes: &mut [u8], nth: usize) {
    let central = nth_signature(bytes, CENTRAL, nth);
    patch_u16(bytes, central + 4, 0x031e);
    patch_u32(bytes, central + 38, 0xA1FF_0000);
}

#[test]
fn entry_count_cap_is_decided_from_the_directory_record_before_any_allocation() -> Result<()> {
    // 三个真成员、把 EOCD 声明的数量抬到上限之外：越界必须在扫描之前就被挡住，
    // 否则几十字节的包就能指挥加载器去预留 20,001 个槽位。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let directory = Directory::new()?;
    let path = directory.0.join("lying-count.zip");
    let mut bytes = zip_of(&[
        Member::file(b"a.webp", small),
        Member::file(b"b.webp", small),
        Member::file(b"c.webp", small),
    ])?;
    let eocd = eocd_offset(&bytes);
    patch_u16(&mut bytes, eocd + 10, MAX_ENTRIES as u16 + 1);
    fs::write(&path, &bytes)?;
    let error = ArchiveReader::open(&path, || true).expect_err("声明条目数超过上限的包必须被拒");
    assert!(error.to_string().contains("20,000"), "{error:#}");

    // 对照：声明数量与记录一致时同一个包正常索引出三页，证明上一条不是「一律拒绝」。
    patch_u16(&mut bytes, eocd + 10, 3);
    fs::write(&path, &bytes)?;
    assert_eq!(ArchiveReader::open(&path, || true)?.entries().len(), 3);
    Ok(())
}

#[test]
fn declared_and_scanned_entry_counts_must_agree_in_both_directions() -> Result<()> {
    // 少报会让后面的记录被无声丢弃（用户看到「12 页」实际只有 11 页），
    // 多报则是伪造的目录尾部。两个方向都得报错。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let directory = Directory::new()?;
    let path = directory.0.join("mismatched-count.zip");
    let members = [
        Member::file(b"a.webp", small),
        Member::file(b"b.webp", small),
        Member::file(b"c.webp", small),
    ];
    let bytes = zip_of(&members)?;
    let eocd = eocd_offset(&bytes);

    let mut under = bytes.clone();
    patch_u16(&mut under, eocd + 10, 2);
    fs::write(&path, &under)?;
    let error = ArchiveReader::open(&path, || true).expect_err("声明 2 条却扫出 3 条时必须拒绝");
    assert!(error.to_string().contains("不符"), "{error:#}");

    let mut over = bytes;
    patch_u16(&mut over, eocd + 10, 4);
    fs::write(&path, &over)?;
    let error = ArchiveReader::open(&path, || true).expect_err("声明 4 条却只扫出 3 条时必须拒绝");
    assert!(error.to_string().contains("不符"), "{error:#}");
    Ok(())
}

#[test]
fn member_name_budget_bounds_the_index() -> Result<()> {
    // 名字预算是索引侧唯一的内存闸：300 条约 16 KiB 的成员名就能越过 4 MiB。
    let long = vec![b'n'; 16 * 1024];
    let mut names = Vec::new();
    for index in 0..300 {
        let mut name = format!("卷{index:03}/").into_bytes();
        name.extend_from_slice(&long);
        name.extend_from_slice(b".webp");
        names.push(name);
    }
    let members: Vec<Member<'_>> = names.iter().map(|name| Member::file(name, b"")).collect();
    let bytes = zip_of(&members)?;
    let directory = Directory::new()?;
    let path = directory.0.join("name-budget.zip");
    fs::write(&path, &bytes)?;
    let error =
        ArchiveReader::open(&path, || true).expect_err("成员名合计越过 4 MiB 时必须拒绝索引");
    assert!(error.to_string().contains("4 MiB"), "{error:#}");
    Ok(())
}

#[test]
fn staged_page_cap_bounds_a_fast_flip_and_recovers_after_a_release() -> Result<()> {
    // 长按翻页会把多页同时钉在临时目录里。上限之内的页要全部可用，
    // 越界要报「稍后重试」而不是继续解包；放掉一页租约后同一页码必须马上能解。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let names: Vec<String> = (0..MAX_STAGED_PAGES + 2)
        .map(|index| format!("p{index:02}.webp"))
        .collect();
    let members: Vec<Member<'_>> = names
        .iter()
        .map(|name| Member::file(name.as_bytes(), small))
        .collect();
    let directory = Directory::new()?;
    let path = directory.0.join("fast-flip.cbz");
    fs::write(&path, zip_of(&members)?)?;

    let archive = ArchiveReader::open(&path, || true)?;
    assert_eq!(archive.entries().len(), MAX_STAGED_PAGES + 2);
    let mut held: Vec<StagedPage> = Vec::new();
    for index in 0..MAX_STAGED_PAGES {
        held.push(archive.stage(index, || true)?);
    }
    let error = archive
        .stage(MAX_STAGED_PAGES, || true)
        .expect_err("暂存页达到上限后下一页必须被拒");
    assert!(error.to_string().contains("稍后重试"), "{error:#}");

    let staged_directory = held[0]
        .path()
        .parent()
        .expect("页文件在暂存目录内")
        .to_owned();
    assert_eq!(fs::read_dir(&staged_directory)?.count(), MAX_STAGED_PAGES);

    held.remove(0);
    let admitted = archive.stage(MAX_STAGED_PAGES, || true)?;
    assert_eq!(fs::read(admitted.path())?, small);
    assert!(
        archive
            .stage(MAX_STAGED_PAGES + 1, || true)
            .expect_err("再次达到上限后应拒绝暂存下一页")
            .to_string()
            .contains("稍后重试")
    );

    drop(admitted);
    drop(held);
    drop(archive);
    assert!(
        !staged_directory.exists(),
        "租约放完后整个暂存目录要一起收掉"
    );
    Ok(())
}

#[test]
fn hostile_member_shapes_are_skipped_and_the_plain_page_still_decodes() -> Result<()> {
    // 加密、异形压缩方式、Unix 软链、纯目录、非图片成员：都不许进索引，更不许被解包成页。
    // 同包里的正常一页仍要能解出来，否则「一个坏成员毁掉整包」会变成用户最常遇到的失败。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let mut bytes = zip_of(&[
        Member::file(b"encrypted.webp", small),
        Member::file(b"bzip2.webp", small),
        Member::file(b"symlink.webp", small),
        Member::file(b"readme.txt", b"hello"),
        Member::dir(b"pages/"),
        Member::file(b"real.webp", small),
    ])?;
    mark_encrypted(&mut bytes, 0);
    mark_method(&mut bytes, 1, 12);
    mark_symlink(&mut bytes, 2);

    let directory = Directory::new()?;
    let path = directory.0.join("hostile.cbz");
    fs::write(&path, &bytes)?;
    let archive = ArchiveReader::open(&path, || true)?;
    assert_eq!(
        archive
            .entries()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["real.webp"],
    );

    let page = archive.stage(0, || true)?;
    assert_eq!(fs::read(page.path())?, small);
    let mode = ComMta::initialize()?;
    let decoded = decode(page.path())?;
    assert_eq!((decoded.width, decoded.height), (16, 16));
    drop(mode);
    drop(page);
    drop(archive);

    // 全是坏形状时不能给出「空压缩包」这种误导成功的路径，也不能 panic。
    let only_hostile = zip_of(&[Member::file(b"encrypted.webp", small)])?;
    let mut only_hostile = only_hostile;
    mark_encrypted(&mut only_hostile, 0);
    let path = directory.0.join("all-hostile.cbz");
    fs::write(&path, &only_hostile)?;
    let error = ArchiveReader::open(&path, || true).expect_err("没有任何可浏览成员时要报错");
    assert!(error.to_string().contains("没有可浏览的图片"), "{error:#}");
    Ok(())
}

#[test]
fn truncated_and_non_zip_inputs_fail_readably() -> Result<()> {
    // 下载中断、被截断的漫画包，和扩展名骗人的非 ZIP 文件：都只能得到一句可读的错误。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let bytes = zip_of(&[
        Member::file(b"a.webp", small),
        Member::file(b"b.webp", small),
    ])?;
    let directory = Directory::new()?;
    let noise: Vec<u8> = (0..4096u32)
        .map(|value| (value.wrapping_mul(37) % 251) as u8)
        .collect();
    let cases = [
        ("empty.zip", Vec::new()),
        ("half.zip", bytes[..bytes.len() / 2].to_vec()),
        ("noise.zip", noise.clone()),
        ("header-only.cbz", bytes[..48].to_vec()),
    ];
    for (name, content) in cases {
        let path = directory.0.join(name);
        fs::write(&path, &content)?;
        let error = match ArchiveReader::open(&path, || true) {
            Ok(_) => panic!("{name}：损坏输入不能假装成功"),
            Err(error) => error,
        };
        let message = format!("{error:#}");
        assert!(
            message.contains("ZIP 中央目录")
                || message.contains("压缩包")
                || message.contains("无法读取"),
            "{name} 的错误文案不可读：{message}"
        );
        assert!(!message.contains("panicked"), "{name}：{message}");
    }
    // 中央目录被清零但 EOCD 还在：同样要在打开阶段报错，不能索引出一堆乱码成员。
    let mut gutted = bytes;
    let central = nth_signature(&gutted, CENTRAL, 0);
    for byte in gutted[central..central + 64].iter_mut() {
        *byte = 0;
    }
    let path = directory.0.join("gutted.zip");
    fs::write(&path, &gutted)?;
    assert!(ArchiveReader::open(&path, || true).is_err());
    Ok(())
}

#[test]
fn out_of_range_pages_are_refused_and_the_archive_stays_usable() -> Result<()> {
    // 页码越界只能报错。这里同时守住「报错后仍能正常取页」——
    // 索引一旦在越界分支被污染，用户就会看到整包打不开。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let directory = Directory::new()?;
    let path = directory.0.join("single-page.cbz");
    fs::write(&path, zip_of(&[Member::file(b"only.webp", small)])?)?;
    let archive = ArchiveReader::open(&path, || true)?;
    for index in [1usize, usize::MAX] {
        let error = archive
            .stage(index, || true)
            .expect_err("越界页码 {index} 不能返回租约");
        assert!(error.to_string().contains("页码超出范围"), "{error:#}");
    }
    let page = archive.stage(0, || true)?;
    assert_eq!(fs::read(page.path())?, small);
    Ok(())
}

#[test]
fn overlapping_member_data_ranges_are_rejected() -> Result<()> {
    // 把第二条中央目录记录指向第一条的本地头：两页的压缩数据区间重叠。
    // 不挡住的话，解出来的第二页会是第一页的字节，却按第二页的 CRC/长度被当成正确结果。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let other = include_bytes!("../../tests/fixtures/formats-webp-lossy-32.webp");
    let mut bytes = zip_of(&[
        Member::file(b"a.webp", small),
        Member::file(b"b.webp", other),
    ])?;
    let first_local = nth_signature(&bytes, LOCAL, 0);
    let second_central = nth_signature(&bytes, CENTRAL, 1);
    patch_u32(&mut bytes, second_central + 42, first_local as u32);
    let directory = Directory::new()?;
    let path = directory.0.join("overlap.cbz");
    fs::write(&path, &bytes)?;
    let error = ArchiveReader::open(&path, || true).expect_err("数据区间重叠的压缩包必须被拒");
    assert!(
        error.to_string().contains("重叠") || error.to_string().contains("本地头损坏"),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn gbk_member_names_index_and_stage_without_faking_them() -> Result<()> {
    // 国产扫图包的成员名常是 GBK 字节。现有口径是 lossy 转码：可以显示替换字符，
    // 但绝不能把乱码伪装成正常中文名，也不能因此解不出真实像素。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let mut name = vec![0xb5, 0xe0, 0xb5, 0xda, 0xd2, 0xbb, 0xbb, 0xb0];
    name.extend_from_slice(b".webp");
    let directory = Directory::new()?;
    let path = directory.0.join("gbk.cbz");
    fs::write(&path, zip_of(&[Member::file(&name, small)])?)?;

    let archive = ArchiveReader::open(&path, || true)?;
    assert_eq!(archive.entries().len(), 1);
    let indexed = &archive.entries()[0].name;
    assert!(indexed.ends_with(".webp"), "{indexed:?}");
    assert!(
        indexed.contains('\u{FFFD}'),
        "非 UTF-8 名字要以替换字符如实呈现：{indexed:?}"
    );

    let page = archive.stage(0, || true)?;
    assert_eq!(
        page.path().extension().and_then(|ext| ext.to_str()),
        Some("webp")
    );
    assert_eq!(fs::read(page.path())?, small);
    let mode = ComMta::initialize()?;
    let decoded = decode(page.path())?;
    assert_eq!((decoded.width, decoded.height), (16, 16));
    drop(mode);
    Ok(())
}

#[test]
fn switching_between_archives_keeps_pages_leases_and_sources_intact() -> Result<()> {
    // 「上一包 → 下一包」这条真实路径：两个包的临时页互不覆盖；上一个包的句柄释放后，
    // 仍在读的旧页不许消失；两个源包一个字节都不许被改写。
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    let large = include_bytes!("../../tests/fixtures/formats-webp-lossy-32.webp");
    let directory = Directory::new()?;
    let first = directory.0.join("first.cbz");
    let second = directory.0.join("second.cbz");
    fs::write(
        &first,
        zip_of(&[
            Member::file(b"p01.webp", small),
            Member::file(b"p02.webp", large),
        ])?,
    )?;
    fs::write(&second, zip_of(&[Member::file(b"only.webp", large)])?)?;
    let first_bytes = fs::read(&first)?;
    let second_bytes = fs::read(&second)?;

    let reader_first = ArchiveReader::open(&first, || true)?;
    let held_page = reader_first.stage(1, || true)?;
    assert_eq!(held_page.path(), reader_first.stage(1, || true)?.path());

    let reader_second = ArchiveReader::open(&second, || true)?;
    let fresh_page = reader_second.stage(0, || true)?;
    assert_ne!(
        held_page.path().parent().expect("页在暂存目录内"),
        fresh_page.path().parent().expect("页在暂存目录内"),
        "两个压缩包必须各自独占一个暂存目录",
    );
    assert_eq!(fs::read(held_page.path())?, large);
    assert_eq!(fs::read(fresh_page.path())?, large);

    let stale_path = held_page.path().to_owned();
    let stale_directory = stale_path.parent().expect("页在暂存目录内").to_owned();
    drop(reader_first);
    assert!(stale_path.is_file(), "上一包的在途页不能随句柄一起消失");
    drop(held_page);
    assert!(
        !stale_directory.exists(),
        "最后一个租约放掉后暂存目录要消失"
    );
    assert_eq!(fs::read(&first)?, first_bytes, "读压缩包不许改写源文件");
    assert_eq!(fs::read(&second)?, second_bytes, "读压缩包不许改写源文件");
    Ok(())
}

#[test]
fn archive_extension_gate_and_loader_page_zero_agree() -> Result<()> {
    // 入口闸门与加载器的固定「从第 0 页开始」是两条独立约定：
    // `is_archive_path` 认 ZIP/CBZ（大小写混写也一样），非压缩包扩展名必须被拒。
    let directory = Directory::new()?;
    let small = include_bytes!("../../tests/fixtures/formats-webp-lossless-alpha-16.webp");
    for (name, accepted) in [
        ("a.cbz", true),
        ("b.ZIP", true),
        ("c.Zip", true),
        ("d.pdf", false),
        ("e.tar", false),
        ("f.rar", false),
    ] {
        assert_eq!(
            is_archive_path(Path::new(name)),
            accepted,
            "{name} 的压缩包判定不符合 1.0 口径",
        );
    }
    // 非压缩包扩展名要在打开之前就被拒，且给出可读原因。
    let path = directory.0.join("not-an-archive.zip.bin");
    fs::write(&path, zip_of(&[Member::file(b"a.webp", small)])?)?;
    assert!(!is_archive_path(&path));
    let error = ArchiveReader::open(&path, || true).expect_err("扩展名不是 ZIP/CBZ 要拒绝");
    assert!(error.to_string().contains("ZIP 或 CBZ"), "{error:#}");
    Ok(())
}
